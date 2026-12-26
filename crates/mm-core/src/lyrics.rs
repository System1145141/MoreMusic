//! Lyrics data model shared between the parser, the provider and the UI.

use crate::types::ScriptVariant;

/// One word inside a word-level lyric line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricWord {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// One lyric line, with optional word timings (KRC) and translation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricLine {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub words: Vec<LyricWord>,
    pub translation: Option<String>,
    /// Romanization / 音译 sub-line (KRC language type 0 or enhanced LRC).
    pub romanization: Option<String>,
}

impl LyricLine {
    /// Progress through this line, 0.0..=1.0.
    pub fn progress(&self, position_ms: u64) -> f32 {
        if self.end_ms <= self.start_ms {
            return if position_ms >= self.start_ms {
                1.0
            } else {
                0.0
            };
        }
        let span = (self.end_ms - self.start_ms) as f32;
        (((position_ms as f32) - (self.start_ms as f32)) / span).clamp(0.0, 1.0)
    }

    /// Per-character highlight width for karaoke rendering.
    pub fn highlight_chars(&self, position_ms: u64) -> usize {
        if self.words.is_empty() {
            let frac = self.progress(position_ms) as f64;
            return (self.text.chars().count() as f64 * frac).round() as usize;
        }
        let mut count = 0usize;
        for w in &self.words {
            if position_ms >= w.start_ms {
                count += w.text.chars().count();
            }
        }
        count.min(self.text.chars().count())
    }
}

/// A full lyric document.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    /// "lrc", "krc", "txt" or "embedded".
    pub format: String,
    pub offset_ms: i32,
    pub script: ScriptVariant,
}

impl Lyrics {
    /// True when there is nothing to display.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Playback position with the user's lyric offset applied (clamped at 0).
    ///
    /// Both line selection ([`Lyrics::active_index`]) and karaoke highlight
    /// must use this same adjusted clock; otherwise adjusting the offset moves
    /// the active line but leaves the highlight a full offset behind.
    pub fn adjusted_position(&self, position_ms: u64) -> u64 {
        (position_ms as i64 + self.offset_ms as i64).max(0) as u64
    }

    /// Index of the line active at `position_ms`, using binary search.
    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        let pos = self.adjusted_position(position_ms);
        let idx = self.lines.partition_point(|l| l.start_ms <= pos);
        if idx == 0 { None } else { Some(idx - 1) }
    }

    /// The line active at `position_ms`.
    pub fn active_line(&self, position_ms: u64) -> Option<&LyricLine> {
        self.active_index(position_ms).map(|i| &self.lines[i])
    }
}

/// Playback seek position (ms) for activating a lyric line under `total_offset_ms`.
///
/// The display clock is `position + offset` ([`Lyrics::adjusted_position`]), so a
/// positive offset shows lines early: activating a line whose displayed start is
/// `line_start_ms` must seek to `line_start_ms - total_offset_ms`. The result is
/// clamped to `[0, duration_ms]`; `duration_ms == 0` only clamps at zero (FIX-06).
pub fn seek_ms_for_line(line_start_ms: u64, total_offset_ms: i32, duration_ms: u64) -> u64 {
    let raw = line_start_ms as i64 - total_offset_ms as i64;
    let max = if duration_ms == 0 {
        i64::MAX
    } else {
        duration_ms as i64
    };
    raw.clamp(0, max) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_ms_for_line_applies_total_offset_and_clamps() {
        // Positive offset shows the line earlier -> seek earlier.
        assert_eq!(seek_ms_for_line(30_000, 20_000, 180_000), 10_000);
        // Negative offset shows the line later -> seek later.
        assert_eq!(seek_ms_for_line(30_000, -20_000, 180_000), 50_000);
        // Zero offset keeps the line start.
        assert_eq!(seek_ms_for_line(30_000, 0, 180_000), 30_000);
        // Offset larger than the line start clamps to zero.
        assert_eq!(seek_ms_for_line(5_000, 20_000, 180_000), 0);
        // Beyond the track duration clamps to the duration.
        assert_eq!(seek_ms_for_line(175_000, -20_000, 180_000), 180_000);
        // Unknown duration only clamps at zero.
        assert_eq!(seek_ms_for_line(5_000, 20_000, 0), 0);
        assert_eq!(seek_ms_for_line(30_000, -20_000, 0), 50_000);
        // Combined global + per-track offsets are already summed by the caller.
        assert_eq!(seek_ms_for_line(40_000, 15_000, 0), 25_000);
    }

    #[test]
    fn adjusted_position_shifts_both_ways_and_clamps() {
        let mut lyrics = Lyrics {
            lines: vec![LyricLine {
                start_ms: 1_000,
                end_ms: 2_000,
                text: "line".to_string(),
                ..LyricLine::default()
            }],
            offset_ms: 300,
            ..Lyrics::default()
        };
        assert_eq!(lyrics.adjusted_position(1_000), 1_300);
        assert_eq!(
            lyrics.active_index(700),
            Some(0),
            "+offset makes the line early"
        );
        assert_eq!(lyrics.adjusted_position(100), 400);
        lyrics.offset_ms = -500;
        assert_eq!(lyrics.adjusted_position(100), 0, "clamped at zero");
        assert_eq!(lyrics.adjusted_position(1_200), 700);
        assert_eq!(lyrics.active_index(1_200), None, "-offset delays the line");
    }
}
