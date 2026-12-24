//! LRC/KRC parsing, word timings, offsets, 简繁 conversion and sidecar discovery.
//!
//! Entry points for the rest of the workspace:
//!
//! * [parse_lrc] / [parse_krc] turn lyric text into a [mm_core::Lyrics] document.
//! * [find_lyrics] / [load_lyrics] decide between embedded tags and sidecar files
//!   and apply the configured script variant and offset.
//! * [offset_lines] applies a timing offset, [set_script] converts 简/繁 in place.
//! * [LyricsView] holds the untouched document and re-derives the view whenever
//!   the lyric settings change.
#![forbid(unsafe_code)]

pub mod krc;
pub mod lrc;
pub mod script;
pub mod sidecar;
pub mod view;

mod base64;
mod hanzi_table;

use mm_core::{Lyrics, ScriptVariant};

pub use krc::{KRC_KEY, decrypt_krc, encrypt_krc, parse_krc, parse_krc_bytes};
pub use lrc::{TRAILING_LINE_MS, parse_lrc};
pub use script::{convert, to_simplified, to_traditional};
pub use sidecar::{
    LyricKind, LyricSource, choose_source, embedded_lyrics, find_lyrics, load_lyrics,
    sidecar_lyrics, sidecar_source,
};
pub use view::{LyricsView, apply_settings, converted};

/// Crate identity, useful in --selftest output.
pub const CRATE: &str = "mm-lyrics";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Shift every timestamp of the document by ms milliseconds.
///
/// Positive values delay the lyrics, negative values make them appear earlier. The
/// document-level offset (Lyrics::offset_ms) is left untouched, so the user setting in
/// LyricsSettings::offset_ms can be applied separately (positive = earlier, matching
/// mm-core's lookup) by assigning it to that field.
pub fn offset_lines(lyrics: &mut Lyrics, ms: i64) {
    lrc::shift_lines(&mut lyrics.lines, ms);
}

/// Convert every line, word and translation in place; returns true when anything changed.
pub fn set_script(lyrics: &mut Lyrics, variant: ScriptVariant) -> bool {
    let mut changed = false;
    for line in lyrics.lines.iter_mut() {
        let text = script::convert(&line.text, variant);
        if !matches!(text, std::borrow::Cow::Borrowed(_)) {
            line.text = text.into_owned();
            changed = true;
        }
        for word in line.words.iter_mut() {
            let text = script::convert(&word.text, variant);
            if !matches!(text, std::borrow::Cow::Borrowed(_)) {
                word.text = text.into_owned();
                changed = true;
            }
        }
        if let Some(translation) = line.translation.as_mut() {
            let text = script::convert(translation, variant);
            if !matches!(text, std::borrow::Cow::Borrowed(_)) {
                *translation = text.into_owned();
                changed = true;
            }
        }
    }
    lyrics.script = variant;
    changed
}

/// Flatten the document for copying/exporting: one line per lyric line, with the
/// translation appended after two spaces when present.
pub fn to_plain_text(lyrics: &Lyrics) -> String {
    let mut out = String::new();
    for line in &lyrics.lines {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line.text);
        if let Some(translation) = line.translation.as_deref()
            && !translation.is_empty()
        {
            out.push_str("  ");
            out.push_str(translation);
        }
    }
    out
}

/// True when at least one line carries timing (a start offset or word timings).
///
/// A line counts as timed when it starts after zero, when it has a known duration,
/// or when it carries per-word timings. A document that is only plain text — no
/// stamps anywhere — has none of those and reports false.
pub fn has_timing(lyrics: &Lyrics) -> bool {
    lyrics
        .lines
        .iter()
        .any(|line| line.start_ms > 0 || line.end_ms > line.start_ms || !line.words.is_empty())
}

/// Parse a provider payload into a lyric document. KRC wins; LRC is the fallback.
///
/// Returns `None` when both are empty or parse to nothing.
pub fn parse_online(krc: Option<&str>, lrc: Option<&str>) -> Option<Lyrics> {
    sidecar::parse_provider(krc, lrc)
}

/// Write `<stem>.krc` and `<stem>.lrc` next to `audio`.
///
/// The KRC file is written as an encrypted payload, so the normal sidecar lookup can
/// read it back; the LRC file is written as plain UTF-8. An existing file is never
/// overwritten and a failed write is skipped rather than propagated, which keeps a
/// read-only or full disk from breaking playback. Directories are not created.
/// Returns the paths actually written.
pub fn save_alongside(
    audio: &std::path::Path,
    krc: Option<&str>,
    lrc: Option<&str>,
) -> Vec<std::path::PathBuf> {
    sidecar::write_alongside(audio, krc, lrc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Lyrics {
        parse_lrc("[00:01.00]第一句\n[00:03.00]第二句\n[00:05.00]第三句\n")
    }

    #[test]
    fn offset_shifts_every_line() {
        let mut lyrics = sample();
        offset_lines(&mut lyrics, 500);
        assert_eq!(lyrics.lines[0].start_ms, 1_500);
        assert_eq!(lyrics.lines[2].start_ms, 5_500);
        offset_lines(&mut lyrics, -2_000);
        assert_eq!(lyrics.lines[0].start_ms, 0);
        assert_eq!(lyrics.lines[2].start_ms, 3_500);
    }

    #[test]
    fn offset_is_applied_to_a_100_line_document() {
        let mut text = String::new();
        for i in 0..100 {
            text.push_str(&format!("[{:02}:{:02}.00]第{}行\n", i / 60, i % 60, i));
        }
        let mut lyrics = parse_lrc(&text);
        assert_eq!(lyrics.lines.len(), 100);
        assert_eq!(lyrics.active_index(0), Some(0));
        assert_eq!(
            lyrics.active_line(59_500).map(|l| l.text.as_str()),
            Some("第59行")
        );
        assert_eq!(
            lyrics.active_line(42_100).map(|l| l.text.as_str()),
            Some("第42行")
        );
        assert!(lyrics.active_index(99_000).is_some());
        offset_lines(&mut lyrics, -1_000);
        assert_eq!(lyrics.lines[0].start_ms, 0);
        assert_eq!(
            lyrics.active_line(41_100).map(|l| l.text.as_str()),
            Some("第42行")
        );
    }

    #[test]
    fn set_script_converts_and_keeps_lengths() {
        let mut lyrics = parse_lrc("[00:01.00]我们都说国语");
        let before = lyrics.lines[0].text.chars().count();
        assert!(set_script(&mut lyrics, ScriptVariant::Traditional));
        assert_eq!(lyrics.lines[0].text, "我們都說國語");
        assert_eq!(lyrics.lines[0].text.chars().count(), before);
        assert_eq!(lyrics.script, ScriptVariant::Traditional);
    }

    #[test]
    fn plain_text_includes_translations() {
        let lyrics = parse_krc("[00:01,000]<0,400,0>Hello\n");
        assert_eq!(to_plain_text(&lyrics), "Hello");
    }

    #[test]
    fn untimed_document_has_no_timing() {
        use mm_core::LyricLine;

        let lyrics = Lyrics {
            lines: vec![
                LyricLine {
                    text: "just words".to_string(),
                    ..LyricLine::default()
                },
                LyricLine {
                    text: "no stamps at all".to_string(),
                    ..LyricLine::default()
                },
            ],
            format: "txt".to_string(),
            offset_ms: 0,
            script: ScriptVariant::Original,
        };
        assert!(!has_timing(&lyrics));
        assert!(!has_timing(&Lyrics::default()));
    }

    #[test]
    fn lrc_stamps_count_as_timing() {
        assert!(has_timing(&sample()));
    }

    #[test]
    fn krc_word_timings_count_as_timing() {
        let lyrics = parse_krc("[00:00,000]<0,300,0>Hello<300,200,0> world\n");
        assert_eq!(lyrics.lines[0].start_ms, 0, "the line starts at zero");
        assert_eq!(lyrics.lines[0].words.len(), 2);
        assert!(has_timing(&lyrics));
    }

    #[test]
    fn parse_online_prefers_krc() {
        let lyrics = parse_online(
            Some("[00:02,000]<0,300,0>from krc\n"),
            Some("[00:01.00]from lrc\n"),
        )
        .expect("lyrics");
        assert_eq!(lyrics.format, "krc");
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "from krc");
        assert_eq!(lyrics.lines[0].words.len(), 1);
    }

    #[test]
    fn parse_online_falls_back_to_lrc() {
        for blank in [None, Some(""), Some("   \n\t")] {
            let lyrics = parse_online(blank, Some("[00:01.00]from lrc\n")).expect("lyrics");
            assert_eq!(lyrics.format, "lrc");
            assert_eq!(lyrics.lines[0].text, "from lrc");
        }
        // An unparsable KRC payload also falls through instead of winning empty.
        let lyrics =
            parse_online(Some("not a krc document"), Some("[00:01.00]from lrc\n")).expect("lyrics");
        assert_eq!(lyrics.format, "lrc");
    }

    #[test]
    fn parse_online_needs_at_least_one_source() {
        assert!(parse_online(None, None).is_none());
        assert!(parse_online(Some(""), Some("  ")).is_none());
        assert!(parse_online(Some("\n\n"), None).is_none());
    }

    #[test]
    fn save_alongside_writes_both_files_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("song.mp3");
        std::fs::write(&audio, b"not really audio").expect("audio");

        let krc = "[00:01,000]<0,300,0>word\n";
        let lrc = "[00:01.00]word\n";
        let written = save_alongside(&audio, Some(krc), Some(lrc));
        assert_eq!(written.len(), 2);
        let expected_krc = dir.path().join("song.krc");
        let expected_lrc = dir.path().join("song.lrc");
        assert!(written.contains(&expected_krc));
        assert!(written.contains(&expected_lrc));

        // The KRC file is encrypted and reads back through the sidecar path.
        let raw = std::fs::read(&expected_krc).expect("krc bytes");
        assert_eq!(&raw[..4], b"krc1");
        let source = sidecar::sidecar_lyrics(&audio).expect("sidecar");
        assert_eq!(source.0, expected_krc);
        assert_eq!(source.2, krc);

        let second = save_alongside(&audio, Some(krc), Some(lrc));
        assert!(second.is_empty(), "existing files must not be rewritten");
        assert_eq!(std::fs::read(&expected_krc).expect("krc bytes"), raw);
        assert_eq!(
            std::fs::read_to_string(&expected_lrc).expect("lrc"),
            lrc,
            "the lrc file keeps its original contents"
        );
    }

    #[test]
    fn save_alongside_lrc_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("no-ext");
        std::fs::write(&audio, b"x").expect("audio");

        let written = save_alongside(&audio, None, Some("[00:01.00]only lrc\n"));
        assert_eq!(written, vec![dir.path().join("no-ext.lrc")]);
        assert!(!dir.path().join("no-ext.krc").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("no-ext.lrc")).expect("lrc"),
            "[00:01.00]only lrc\n"
        );
    }

    #[test]
    fn save_alongside_skips_blank_input_and_never_creates_dirs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("song.flac");
        std::fs::write(&audio, b"x").expect("audio");

        assert!(save_alongside(&audio, None, Some("   ")).is_empty());
        assert!(save_alongside(&audio, Some(""), None).is_empty());
        assert!(save_alongside(&audio, None, None).is_empty());

        let missing = dir.path().join("gone").join("song.flac");
        assert!(save_alongside(&missing, Some("[00:01,000]<0,10,0>x\n"), None).is_empty());
        assert!(!dir.path().join("gone").exists());
    }

    #[test]
    fn save_alongside_keeps_dots_in_the_stem() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("01. intro.mp3");
        std::fs::write(&audio, b"x").expect("audio");

        let written = save_alongside(&audio, None, Some("[00:01.00]hi\n"));
        assert_eq!(written, vec![dir.path().join("01. intro.lrc")]);
    }

    #[test]
    fn save_alongside_sees_upper_case_files_it_can_read_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio = dir.path().join("song.flac");
        std::fs::write(&audio, b"x").expect("audio");

        // Is this filesystem case-sensitive? (Windows and default macOS: no.)
        std::fs::write(dir.path().join("Probe.x"), b"p").expect("probe");
        let case_sensitive = !dir.path().join("probe.x").exists();

        // The reader accepts `.KRC`/`.LRC`, so those must block a write too.
        let krc = "[00:01,000]<0,300,0>word\n";
        let upper_krc = crate::encrypt_krc(krc);
        std::fs::write(dir.path().join("song.KRC"), &upper_krc).expect("upper krc");
        let upper_lrc = "[00:01.00]word\n";
        std::fs::write(dir.path().join("song.LRC"), upper_lrc).expect("upper lrc");

        let written = save_alongside(
            &audio,
            Some("[00:09,000]<0,300,0>x\n"),
            Some("[00:09.00]x\n"),
        );
        assert!(
            written.is_empty(),
            "upper-case sidecars must block the write"
        );
        assert_eq!(
            std::fs::read(dir.path().join("song.KRC")).expect("upper krc bytes"),
            upper_krc,
            "the existing file is untouched"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("song.LRC")).expect("upper lrc"),
            upper_lrc
        );
        if case_sensitive {
            assert!(!dir.path().join("song.krc").exists());
            assert!(!dir.path().join("song.lrc").exists());
        }
    }
}
