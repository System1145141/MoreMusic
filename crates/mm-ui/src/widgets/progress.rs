//! Playback progress bar.

use mm_core::NowPlaying;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;
use crate::widgets::text;

/// Characters used by the bar.
pub const FILLED: char = '━';
/// The unfilled part of the bar.
pub const EMPTY: char = '─';
/// The position knob.
pub const KNOB: char = '●';

/// Build the bar's text for a given width.
///
/// Returns (filled cells, knob column, total cells) so tests can assert the
/// mapping without rendering.
pub fn bar_geometry(width: u16, ratio: f64) -> (u16, u16) {
    if width == 0 {
        return (0, 0);
    }
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = ((f64::from(width) * clamped).round() as u16).min(width);
    (filled, width)
}

/// Width reserved for each time label.
///
/// Both labels get the duration's width: the position label grows while a track
/// plays (`0:03` → `10:03`), and reserving a fixed column keeps the bar — and
/// therefore its hit rectangle — from shifting under the pointer.
pub fn label_width(now: &NowPlaying) -> u16 {
    (text::width(&text::duration(now.duration_ms)) as u16).max(1)
}

/// True when there is room for the time labels beside the bar.
fn has_labels(area: Rect) -> bool {
    area.width >= 24
}

/// The cells occupied by the bar itself (excluding position and duration labels).
pub fn bar_rect(area: Rect, now: &NowPlaying) -> Rect {
    if area.width == 0 {
        return Rect::new(area.x, area.y, 0, 1);
    }
    if !has_labels(area) {
        return Rect::new(area.x, area.y, area.width, 1);
    }
    let label = label_width(now);
    let x = area.x.saturating_add(label).saturating_add(1);
    let width = area
        .width
        .saturating_sub(label.saturating_mul(2) + 2)
        .max(1);
    Rect::new(
        x,
        area.y,
        width.min(area.right().saturating_sub(x)).max(1),
        1,
    )
}

/// Draw position, bar and duration on one row.
pub fn render(frame: &mut Frame, area: Rect, now: &NowPlaying, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let position = text::duration(now.position_ms);
    let duration = text::duration(now.duration_ms);
    let bar = bar_rect(area, now);
    let (filled, total) = bar_geometry(bar.width, now.progress());

    let mut spans: Vec<Span<'static>> = Vec::new();
    if has_labels(area) {
        // Right-aligned in the reserved column so the bar always starts at `bar.x`.
        spans.push(Span::styled(
            text::pad_left(&position, usize::from(label_width(now))),
            theme.dim_style(),
        ));
        spans.push(Span::raw(" "));
    }
    spans.push(Span::styled(
        FILLED.to_string().repeat(usize::from(filled)),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        EMPTY
            .to_string()
            .repeat(usize::from(total.saturating_sub(filled))),
        theme.dim_style(),
    ));
    if has_labels(area) {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(duration, theme.dim_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn at(position_ms: u64, duration_ms: u64) -> NowPlaying {
        let mut now = NowPlaying::default();
        now.position_ms = position_ms;
        now.duration_ms = duration_ms;
        now
    }

    #[test]
    fn bar_geometry_clamps() {
        assert_eq!(bar_geometry(10, 0.0), (0, 10));
        assert_eq!(bar_geometry(10, 0.5), (5, 10));
        assert_eq!(bar_geometry(10, 1.0), (10, 10));
        assert_eq!(bar_geometry(10, 3.0), (10, 10));
        assert_eq!(bar_geometry(0, 0.5), (0, 0));
    }

    #[test]
    fn progress_of_now_playing() {
        let mut now = NowPlaying::default();
        now.position_ms = 25_000;
        now.duration_ms = 100_000;
        assert!((now.progress() - 0.25).abs() < 1e-9);
        assert_eq!(bar_geometry(40, now.progress()), (10, 40));
        now.duration_ms = 0;
        assert_eq!(now.progress(), 0.0);
    }

    #[test]
    fn bar_rect_is_stable_while_the_position_label_grows() {
        let area = Rect::new(0, 7, 80, 1);
        let early = bar_rect(area, &at(3_000, 3_600_000));
        let late = bar_rect(area, &at(603_000, 3_600_000));
        assert_eq!(
            early, late,
            "the bar must not shift when 0:03 becomes 10:03"
        );
        let label = label_width(&at(0, 3_600_000));
        assert_eq!(early.x, label + 1);
        // The labels and the bar fill the row exactly.
        assert_eq!(early.right() + 1 + label, area.right());
    }

    #[test]
    fn bar_rect_without_labels_uses_the_whole_row() {
        let area = Rect::new(2, 3, 20, 1);
        assert_eq!(bar_rect(area, &at(0, 90_000)), Rect::new(2, 3, 20, 1));
    }
}
