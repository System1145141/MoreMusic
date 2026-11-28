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

    /// Index of the line active at `position_ms`, using binary search.
    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        let pos = position_ms as i64 + self.offset_ms as i64;
        let pos = pos.max(0) as u64;
        let idx = self.lines.partition_point(|l| l.start_ms <= pos);
        if idx == 0 { None } else { Some(idx - 1) }
    }

    /// The line active at `position_ms`.
    pub fn active_line(&self, position_ms: u64) -> Option<&LyricLine> {
        self.active_index(position_ms).map(|i| &self.lines[i])
    }
}
