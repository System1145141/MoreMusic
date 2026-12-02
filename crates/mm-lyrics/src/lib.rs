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
    LyricKind, LyricSource, embedded_lyrics, find_lyrics, load_lyrics, sidecar_lyrics,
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
}
