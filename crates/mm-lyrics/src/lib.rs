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

pub mod filter;
pub mod krc;
pub mod lrc;
pub mod script;
pub mod sidecar;
pub mod view;

mod base64;
mod hanzi_table;

use mm_core::{Lyrics, ScriptVariant};

pub use filter::{MAX_FILTER_PATTERN_CHARS, compile_filter_regex, filter_lines, filter_lyrics};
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

/// Convert every line, word, translation and romanization in place; returns true when anything changed.
///
/// Karaoke word timings are kept when they still cover the converted line text;
/// if a phrase conversion changes character count so the words no longer cover
/// the line, `words` is cleared for that line to avoid misaligned highlights.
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
        if !line.words.is_empty() {
            let covered: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
            if covered != line.text.chars().count() {
                line.words.clear();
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
        if let Some(romanization) = line.romanization.as_mut() {
            let text = script::convert(romanization, variant);
            if !matches!(text, std::borrow::Cow::Borrowed(_)) {
                *romanization = text.into_owned();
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

/// Format the document as copyable plain text.
///
/// Each lyric line is followed by its translation and/or romanization on
/// separate lines (indented with two spaces) when requested and non-empty.
/// The visible document (already script-converted, filtered and offset by the
/// caller) is used verbatim; original source characters are never lost because
/// the caller keeps the untouched document for re-derivation.
pub fn format_plain_text_with(
    lyrics: &Lyrics,
    include_translation: bool,
    include_romanization: bool,
) -> String {
    let mut out = String::new();
    for line in &lyrics.lines {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line.text);
        if include_translation
            && let Some(t) = line.translation.as_deref()
            && !t.trim().is_empty()
        {
            out.push('\n');
            out.push_str("  ");
            out.push_str(t);
        }
        if include_romanization
            && let Some(r) = line.romanization.as_deref()
            && !r.trim().is_empty()
        {
            out.push('\n');
            out.push_str("  ");
            out.push_str(r);
        }
    }
    out
}

/// Format the visible document as standard LRC text (M5-05 export).
///
/// FIX-07:
/// * `offset_ms` is written as `[offset:{-offset_ms}]` (the parser bakes a
///   positive tag into later line times, so the sign is negated) while line
///   times stay untouched; when `|offset_ms| > 120_000` (beyond the parser
///   clamp) the shift is baked into the line times and no tag is written.
/// * Translations stay plain same-timestamp lines (standard LRC compatible);
///   only a translation starting with a reserved marker is escaped as `[tr]…`.
/// * Romanization uses the documented `[ro]…` extension.
/// * Main text starting with `[ro]`/`[tr]`/`[tx]` is escaped as `[tx]…`.
/// * Word-level timings are intentionally not exported (portable standard LRC).
pub fn export_lrc_text(
    lyrics: &Lyrics,
    include_translation: bool,
    include_romanization: bool,
) -> String {
    fn stamp(ms: u64) -> String {
        let minutes = ms / 60_000;
        let seconds = (ms % 60_000) / 1_000;
        let centis = (ms % 1_000) / 10;
        format!("[{minutes:02}:{seconds:02}.{centis:02}]")
    }
    fn has_reserved_prefix(text: &str) -> bool {
        text.starts_with("[ro]") || text.starts_with("[tr]") || text.starts_with("[tx]")
    }
    let offset = lyrics.offset_ms;
    let bake_offset = offset.unsigned_abs() > 120_000;
    let mut out = String::new();
    if offset != 0 && !bake_offset {
        out.push_str(&format!("[offset:{}]\n", -(offset as i64)));
    }
    for line in &lyrics.lines {
        let start_ms = if bake_offset {
            (line.start_ms as i64 - offset as i64).max(0) as u64
        } else {
            line.start_ms
        };
        let tag = stamp(start_ms);
        out.push_str(&tag);
        if has_reserved_prefix(&line.text) {
            out.push_str("[tx]");
        }
        out.push_str(&line.text);
        out.push('\n');
        if include_translation
            && let Some(t) = line.translation.as_deref()
            && !t.trim().is_empty()
        {
            out.push_str(&tag);
            if has_reserved_prefix(t) {
                out.push_str("[tr]");
            }
            out.push_str(t);
            out.push('\n');
        }
        if include_romanization
            && let Some(r) = line.romanization.as_deref()
            && !r.trim().is_empty()
        {
            out.push_str(&tag);
            out.push_str("[ro]");
            out.push_str(r);
            out.push('\n');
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

#[cfg(test)]
mod export_tests {
    use super::*;

    fn sample() -> Lyrics {
        let mut doc = parse_lrc("[00:01.00]第一句\n[00:04.50]第二句\n");
        doc.lines[0].translation = Some("line one".to_string());
        doc.lines[0].romanization = Some("di yi ju".to_string());
        doc.lines[1].translation = Some("line two".to_string());
        doc
    }

    #[test]
    fn plain_text_includes_optional_translation_and_romanization() {
        let doc = sample();
        let plain = format_plain_text_with(&doc, true, true);
        assert_eq!(plain, "第一句\n  line one\n  di yi ju\n第二句\n  line two");
        let main_only = format_plain_text_with(&doc, false, false);
        assert_eq!(main_only, "第一句\n第二句");
        assert_eq!(
            to_plain_text(&doc),
            "第一句  line one\n第二句  line two",
            "existing same-line format stays for compatibility"
        );
    }

    #[test]
    fn lrc_export_round_trips_text_and_translation() {
        let doc = sample();
        let lrc = export_lrc_text(&doc, true, false);
        assert!(lrc.contains("[00:01.00]第一句"));
        assert!(lrc.contains("[00:04.50]第二句"));
        assert!(lrc.contains("[00:01.00]line one"));
        assert!(
            !lrc.contains("di yi ju"),
            "romanization excluded when disabled"
        );
        let parsed = parse_lrc(&lrc);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, 1_000);
        assert_eq!(parsed.lines[0].text, "第一句");
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("line one"));
        assert_eq!(parsed.lines[1].start_ms, 4_500);
        assert_eq!(parsed.lines[1].translation.as_deref(), Some("line two"));
        // Standard LRC compatibility: a plain translation line carries no [tr].
        assert!(lrc.contains("[00:01.00]line one"));
        assert!(!lrc.contains("[tr]"));
        let with_roman = parse_lrc(&export_lrc_text(&doc, true, true));
        // FIX-07: translation and romanization round-trip independently.
        assert_eq!(with_roman.lines[0].translation.as_deref(), Some("line one"));
        assert_eq!(
            with_roman.lines[0].romanization.as_deref(),
            Some("di yi ju")
        );
    }

    #[test]
    fn lrc_export_round_trips_offsets_and_clamps() {
        for offset in [5_000, -5_000, 60_000, -60_000, 120_000, -120_000, 0] {
            let mut doc = parse_lrc("[02:10.00]第一句\n[02:15.00]第二句\n");
            doc.lines[0].translation = Some("line one".to_string());
            doc.lines[0].romanization = Some("di yi ju".to_string());
            doc.offset_ms = offset;
            let lrc = export_lrc_text(&doc, true, true);
            if offset == 0 {
                assert!(!lrc.contains("[offset:"));
            } else {
                assert!(
                    lrc.contains(&format!("[offset:{}]", -offset)),
                    "offset {offset} tag missing: {lrc}"
                );
            }
            let parsed = parse_lrc(&lrc);
            assert_eq!(parsed.lines.len(), 2, "offset {offset}");
            assert_eq!(parsed.lines[0].text, "第一句");
            assert_eq!(parsed.lines[0].translation.as_deref(), Some("line one"));
            assert_eq!(parsed.lines[0].romanization.as_deref(), Some("di yi ju"));
            // Re-imported times are baked: line time == original - offset.
            let want = (130_000i64 - offset as i64).max(0) as u64;
            assert_eq!(parsed.lines[0].start_ms, want, "offset {offset}");
            // The re-imported document displays at the same timeline: at the
            // playback position where the original view activates line 0, the
            // parsed document activates it too.
            let pos = want;
            assert_eq!(parsed.active_index(pos), Some(0), "offset {offset}");
            if pos > 0 {
                assert_eq!(parsed.active_index(pos - 1), None, "offset {offset}");
            }
        }
        // Beyond the ±120 s parser clamp the offset is baked into line times
        // and no offset tag is emitted.
        let mut doc = parse_lrc("[05:00.00]a\n[05:10.00]b\n");
        doc.offset_ms = 200_000;
        let lrc = export_lrc_text(&doc, true, false);
        assert!(!lrc.contains("[offset:"), "{lrc}");
        let parsed = parse_lrc(&lrc);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].start_ms, 100_000);
        assert_eq!(parsed.lines[1].start_ms, 110_000);
    }

    #[test]
    fn lrc_export_escapes_reserved_prefixes_and_round_trips_them() {
        let mut doc = Lyrics {
            lines: vec![
                mm_core::LyricLine {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: "[ro]literal main".to_string(),
                    translation: Some("[tr]literal trans".to_string()),
                    romanization: Some("[ro]literal roman".to_string()),
                    ..mm_core::LyricLine::default()
                },
                mm_core::LyricLine {
                    start_ms: 2_000,
                    end_ms: 3_000,
                    text: "plain".to_string(),
                    translation: Some("[tx]trans looks like text".to_string()),
                    romanization: None,
                    ..mm_core::LyricLine::default()
                },
            ],
            ..Lyrics::default()
        };
        let lrc = export_lrc_text(&doc, true, true);
        assert!(lrc.contains("[00:01.00][tx][ro]literal main"), "{lrc}");
        assert!(lrc.contains("[00:01.00][tr][tr]literal trans"), "{lrc}");
        assert!(lrc.contains("[00:01.00][ro][ro]literal roman"), "{lrc}");
        let parsed = parse_lrc(&lrc);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].text, "[ro]literal main");
        assert_eq!(
            parsed.lines[0].translation.as_deref(),
            Some("[tr]literal trans")
        );
        assert_eq!(
            parsed.lines[0].romanization.as_deref(),
            Some("[ro]literal roman")
        );
        assert_eq!(parsed.lines[1].text, "plain");
        assert_eq!(
            parsed.lines[1].translation.as_deref(),
            Some("[tx]trans looks like text")
        );
        assert_eq!(parsed.lines[1].romanization, None);
        // A plain translation that does not start with a marker stays unescaped.
        doc.lines[0].translation = Some("ordinary".to_string());
        let lrc = export_lrc_text(&doc, true, false);
        assert!(lrc.contains("[00:01.00]ordinary"));
    }

    #[test]
    fn lrc_parse_keeps_translation_and_romanization_independent() {
        let doc = "[00:01.00]主歌词\n\
                   [00:01.00]translation one\n\
                   [00:01.00][tr]translation two\n\
                   [00:01.00][ro]romaji one\n\
                   [00:01.00][ro]romaji two\n\
                   [00:02.00][tx][ro]literal\n";
        let parsed = parse_lrc(doc);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].text, "主歌词");
        assert_eq!(
            parsed.lines[0].translation.as_deref(),
            Some("translation one / translation two")
        );
        assert_eq!(
            parsed.lines[0].romanization.as_deref(),
            Some("romaji one / romaji two")
        );
        assert_eq!(parsed.lines[1].text, "[ro]literal");
        assert_eq!(parsed.lines[1].translation, None);
        assert_eq!(parsed.lines[1].romanization, None);
    }
}
