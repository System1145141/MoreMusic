//! Settings-derived view of a lyric document (script conversion + offset).
//!
//! Two problems drove this module:
//!
//! * the 简/繁 conversion table was reachable but nothing called it on the
//!   loading path, so the setting changed nothing on screen;
//! * conversion in place is one-way — converting 繁 → 简 and then back to
//!   "original" cannot restore the original characters. [LyricsView] keeps the
//!   untouched document and re-derives the view, so a setting change is always
//!   exact.
//!
//! Offsets are different: [Lyrics::offset_ms] is applied by
//! `Lyrics::active_index` at lookup time, so [LyricsView::set_offset_ms] takes
//! effect on the next frame without touching a single line.

use mm_core::{LyricLine, Lyrics, LyricsSettings, ScriptVariant};

/// Convert a copy of `lyrics`: [Lyrics::lines] and their words, translations and romanizations.
pub fn converted(lyrics: &Lyrics, variant: ScriptVariant) -> Lyrics {
    let mut out = lyrics.clone();
    crate::set_script(&mut out, variant);
    out
}

/// Apply `settings` to an already parsed document.
///
/// Returns true when the visible text changed. The offset is always written, and
/// because it is read by `Lyrics::active_index` it takes effect immediately.
pub fn apply_settings(lyrics: &mut Lyrics, settings: &LyricsSettings) -> bool {
    lyrics.offset_ms = settings.offset_ms;
    if lyrics.script == settings.script {
        return false;
    }
    crate::set_script(lyrics, settings.script)
}

/// A lyric document plus the view derived from [LyricsSettings].
///
/// ```no_run
/// # use mm_core::{Lyrics, LyricsSettings, ScriptVariant};
/// # use mm_lyrics::LyricsView;
/// let mut settings = LyricsSettings::default();
/// let mut view = LyricsView::new(Lyrics::default());
/// settings.script = ScriptVariant::Traditional;
/// view.apply(&settings);       // recomputed from the untouched document
/// view.set_offset_ms(300);     // instant: no lines are touched
/// ```
#[derive(Debug, Clone)]
pub struct LyricsView {
    /// The document exactly as parsed (never converted in place).
    original: Lyrics,
    /// `original` with the current settings applied.
    view: Lyrics,
    /// Settings the view was derived from.
    settings: LyricsSettings,
}

impl LyricsView {
    /// Wrap a parsed document; the view starts identical to it.
    pub fn new(lyrics: Lyrics) -> Self {
        Self::with_settings(lyrics, &LyricsSettings::default())
    }

    /// Wrap a parsed document and derive the view with `settings`.
    pub fn with_settings(lyrics: Lyrics, settings: &LyricsSettings) -> Self {
        let mut view = lyrics.clone();
        apply_settings(&mut view, settings);
        Self {
            original: lyrics,
            view,
            settings: settings.clone(),
        }
    }

    /// Recompute the whole view (script + offset) from the untouched document.
    ///
    /// Returns true when the visible text changed; call it whenever
    /// `lyrics.script` / `lyrics.offsetMs` change in the config.
    pub fn apply(&mut self, settings: &LyricsSettings) -> bool {
        let mut view = self.original.clone();
        apply_settings(&mut view, settings);
        let text_changed = view.lines != self.view.lines || view.script != self.view.script;
        self.view = view;
        self.settings = settings.clone();
        text_changed
    }

    /// Change only the script variant and recompute from the original.
    pub fn set_script(&mut self, variant: ScriptVariant) -> bool {
        let mut settings = self.settings.clone();
        settings.script = variant;
        self.apply(&settings)
    }

    /// Set the global offset. Instant: [Lyrics::offset_ms] is read per lookup,
    /// so nothing is re-parsed or re-bucketed.
    pub fn set_offset_ms(&mut self, ms: i32) {
        self.settings.offset_ms = ms;
        self.view.offset_ms = ms;
    }

    /// Offset of the current view, in milliseconds.
    pub fn offset_ms(&self) -> i32 {
        self.view.offset_ms
    }

    /// Nudge the offset by `delta` (per-track fine tuning from the settings or
    /// the player screen). Instant, like [LyricsView::set_offset_ms].
    pub fn nudge_offset_ms(&mut self, delta: i32) {
        let next = self.view.offset_ms.saturating_add(delta);
        self.set_offset_ms(next);
    }

    /// The document as parsed, before script conversion.
    pub fn original(&self) -> &Lyrics {
        &self.original
    }

    /// The document as it should be rendered.
    pub fn view(&self) -> &Lyrics {
        &self.view
    }

    /// Lines of the view.
    pub fn lines(&self) -> &[LyricLine] {
        &self.view.lines
    }

    /// Settings the view was derived from.
    pub fn settings(&self) -> &LyricsSettings {
        &self.settings
    }

    /// Line index active at `position_ms` (takes the offset into account).
    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        self.view.active_index(position_ms)
    }

    /// The line active at `position_ms`.
    pub fn active_line(&self, position_ms: u64) -> Option<&LyricLine> {
        self.view.active_line(position_ms)
    }

    /// True when there is nothing to render.
    pub fn is_empty(&self) -> bool {
        self.view.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_lrc;

    fn document() -> Lyrics {
        parse_lrc("[00:01.00]我们都说国语\n[00:03.00]后来才知道\n")
    }

    #[test]
    fn converted_returns_a_new_document() {
        let lyrics = document();
        let traditional = converted(&lyrics, ScriptVariant::Traditional);
        assert_eq!(traditional.lines[0].text, "我們都說國語");
        // The input is untouched.
        assert_eq!(lyrics.lines[0].text, "我们都说国语");
        assert_eq!(lyrics.script, ScriptVariant::Original);
        assert_eq!(traditional.script, ScriptVariant::Traditional);
    }

    #[test]
    fn converted_converts_translation_and_romanization_and_restores() {
        let mut lyrics =
            parse_lrc("[00:01.00]<00:01.00>软件<00:01.40>网络\n[00:03.00]作曲：测试\n");
        lyrics.lines[0].translation = Some("软件与网络".to_string());
        lyrics.lines[0].romanization = Some("ruan jian yu wang luo".to_string());
        let tw = converted(&lyrics, ScriptVariant::TraditionalTw);
        assert_eq!(tw.lines[0].text, "軟件網絡");
        assert_eq!(tw.lines[0].translation.as_deref(), Some("軟件與網絡"));
        let variants = converted(&lyrics, ScriptVariant::TraditionalVariants);
        assert_eq!(variants.lines[0].text, "軟件網絡");
        assert_eq!(variants.lines[0].translation.as_deref(), Some("軟件與網絡"));
        assert_eq!(
            tw.lines[0].romanization.as_deref(),
            Some("ruan jian yu wang luo"),
            "ASCII romanization is unchanged by script conversion"
        );
        // Word timings stay aligned when character count is preserved.
        assert_eq!(tw.lines[0].words.len(), 2);
        assert_eq!(tw.lines[0].highlight_chars(1_500), 4);
        assert_eq!(tw.lines[0].start_ms, 1_000);

        // Original leaves a converted copy untouched; LyricsView keeps the
        // untouched source document and restores it exactly.
        let back = converted(&tw, ScriptVariant::Original);
        assert_eq!(back.lines, tw.lines);
        assert_eq!(back.script, ScriptVariant::Original);
        let mut view = LyricsView::with_settings(
            lyrics.clone(),
            &LyricsSettings {
                script: ScriptVariant::TraditionalTw,
                ..LyricsSettings::default()
            },
        );
        assert_eq!(view.lines()[0].text, "軟件網絡");
        assert!(view.set_script(ScriptVariant::Original));
        assert_eq!(view.lines()[0].text, "软件网络");
        assert_eq!(view.lines()[0].translation.as_deref(), Some("软件与网络"));
        assert_eq!(
            view.lines()[0].romanization.as_deref(),
            Some("ruan jian yu wang luo")
        );
    }

    #[test]
    fn phrase_length_change_clears_words_without_panicking() {
        // Word spans that no longer cover the line text (for example after a
        // phrase conversion changes the character count) are dropped so the
        // highlight falls back to line progress over the converted text.
        let mut lyrics = parse_lrc("[00:01.00]<00:01.00>内存与网络\n");
        lyrics.lines[0].words = vec![mm_core::LyricWord {
            start_ms: 1_000,
            end_ms: 1_500,
            text: "内存".to_string(),
        }];
        assert_eq!(lyrics.lines[0].text.chars().count(), 5);
        let tw = converted(&lyrics, ScriptVariant::TraditionalTw);
        assert_eq!(tw.lines[0].text, "內存與網絡");
        assert!(
            tw.lines[0].words.is_empty(),
            "mismatched spans must be cleared"
        );
        // Falls back to progress-based highlight using line timestamps.
        assert_eq!(tw.lines[0].highlight_chars(tw.lines[0].end_ms), 5);
        assert_eq!(tw.lines[0].highlight_chars(tw.lines[0].start_ms), 0);

        // Matching spans survive conversion and keep karaoke highlighting.
        let timed = parse_lrc("[00:01.00]<00:01.00>内存<00:01.50>网络\n");
        assert_eq!(timed.lines[0].words.len(), 2);
        let tw = converted(&timed, ScriptVariant::TraditionalTw);
        assert_eq!(tw.lines[0].text, "內存網絡");
        assert_eq!(tw.lines[0].words.len(), 2);
        assert_eq!(tw.lines[0].highlight_chars(1_200), 2);
        assert_eq!(tw.lines[0].highlight_chars(1_600), 4);
    }

    #[test]
    fn apply_settings_writes_script_and_offset() {
        let mut lyrics = document();
        let settings = LyricsSettings {
            script: ScriptVariant::Traditional,
            offset_ms: 250,
            ..LyricsSettings::default()
        };
        assert!(apply_settings(&mut lyrics, &settings));
        assert_eq!(lyrics.lines[0].text, "我們都說國語");
        assert_eq!(lyrics.offset_ms, 250);
        // Applying twice is a no-op.
        assert!(!apply_settings(&mut lyrics, &settings));
        // The offset took effect without moving any timestamp.
        assert_eq!(lyrics.lines[0].start_ms, 1_000);
        assert_eq!(lyrics.active_index(750), Some(0));
        assert_eq!(lyrics.active_index(700), None);
    }

    #[test]
    fn view_recomputes_from_the_original_document() {
        let mut view = LyricsView::new(document());
        assert_eq!(view.lines()[0].text, "我们都说国语");

        assert!(view.set_script(ScriptVariant::Traditional));
        assert_eq!(view.lines()[0].text, "我們都說國語");
        // Going back to the original restores the exact source characters.
        assert!(view.set_script(ScriptVariant::Original));
        assert_eq!(view.lines()[0].text, "我们都说国语");
        assert_eq!(view.original().lines[0].text, "我们都说国语");

        // And a full settings change re-derives everything at once.
        let settings = LyricsSettings {
            script: ScriptVariant::Traditional,
            offset_ms: 500,
            ..LyricsSettings::default()
        };
        assert!(view.apply(&settings));
        assert_eq!(view.lines()[1].text, "後來才知道");
        assert_eq!(view.offset_ms(), 500);
        assert_eq!(view.settings().offset_ms, 500);
    }

    #[test]
    fn offset_changes_are_instant_and_never_move_lines() {
        let mut view = LyricsView::new(document());
        let before: Vec<u64> = view.lines().iter().map(|line| line.start_ms).collect();
        view.set_offset_ms(400);
        assert_eq!(view.active_index(600), Some(0));
        view.nudge_offset_ms(-150);
        assert_eq!(view.offset_ms(), 250);
        let after: Vec<u64> = view.lines().iter().map(|line| line.start_ms).collect();
        assert_eq!(before, after, "offset must not rewrite timestamps");
        view.set_offset_ms(0);
        assert_eq!(view.active_index(600), None);
    }
}
