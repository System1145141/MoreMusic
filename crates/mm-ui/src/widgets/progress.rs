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

/// The cells occupied by the bar itself (excluding position and duration labels).
pub fn bar_rect(area: Rect, now: &NowPlaying) -> Rect {
    let position = text::duration(now.position_ms);
    let duration = text::duration(now.duration_ms);
    let label_w = usize::from(area.width.min(60));
    let side = (position.len() + duration.len() + 3).min(label_w);
    let width = area.width.saturating_sub(side as u16 + 2).max(1);
    let x = if area.width >= 24 {
        area.x
            .saturating_add(position.len() as u16)
            .saturating_add(1)
    } else {
        area.x
    };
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
    if area.width >= 24 {
        spans.push(Span::styled(position, theme.dim_style()));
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
    if area.width >= 24 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(duration, theme.dim_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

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
}
