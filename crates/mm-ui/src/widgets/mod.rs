//! Reusable widgets. Every widget draws inside a Rect and never touches I/O.

pub mod cast;
pub mod cover;
pub mod dialog;
pub mod eq_panel;
pub mod help;
pub mod lyrics_search;
pub mod now_playing;
pub mod online_modal;
pub mod player_bar;
pub mod playlist_import;
pub mod progress;
pub mod qr;
pub(crate) mod scan_report;
pub mod sidebar;
pub mod spectrum;
pub mod status_bar;
pub mod tabs;
pub mod tag_editor;
pub mod text;
pub mod track_list;
pub mod window;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Block;

use crate::theme::Theme;

pub use cover::CoverState;
pub use spectrum::{BAR_COUNT, bar_levels, curve_points, freq_to_x, gain_to_y};

/// A bordered panel with the theme's border colours.
pub fn panel<'a, T>(theme: &Theme, title: T, focused: bool) -> Block<'a>
where
    T: Into<ratatui::text::Line<'a>>,
{
    theme.block(title, focused)
}

/// The content rectangle inside a bordered panel.
pub fn inner(area: Rect) -> Rect {
    Block::bordered().inner(area)
}

/// Split an area into a fixed number of equal rows.
pub fn rows(area: Rect, n: u16) -> Vec<Rect> {
    if n == 0 {
        return Vec::new();
    }
    Layout::vertical(vec![Constraint::Length(1); usize::from(n)])
        .split(area)
        .to_vec()
}

/// Split an area into "header, body, footer" rows with the given heights.
pub fn split_v(area: Rect, lengths: &[u16]) -> Vec<Rect> {
    let constraints: Vec<Constraint> = lengths.iter().map(|l| Constraint::Length(*l)).collect();
    Layout::vertical(constraints).split(area).to_vec()
}

/// Split an area into columns with the given percentage widths.
pub fn split_h(area: Rect, percents: &[u16]) -> Vec<Rect> {
    let constraints: Vec<Constraint> = percents
        .iter()
        .map(|p| Constraint::Percentage(*p))
        .collect();
    Layout::horizontal(constraints).split(area).to_vec()
}

/// A rectangle of the given size centred inside area (clamped to fit).
pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    Rect::new(x, y, w, h)
}

/// A centred modal taking at most 80 percent of the width.
pub fn modal(area: Rect, width: u16, height: u16) -> Rect {
    let max_w = area.width.saturating_sub(4).max(10);
    let max_h = area.height.saturating_sub(2).max(5);
    centered(area, width.min(max_w), height.min(max_h))
}

/// Write a single cell, silently ignoring coordinates outside the buffer.
pub fn put(buf: &mut Buffer, x: u16, y: u16, ch: char, style: Style) {
    if x >= buf.area.right() || y >= buf.area.bottom() {
        return;
    }
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_char(ch);
        cell.set_style(style);
    }
}

/// Write text into a buffer row, clipped to the buffer width.
pub fn put_str(buf: &mut Buffer, x: u16, y: u16, text: &str, style: Style) {
    if y >= buf.area.bottom() || x >= buf.area.right() {
        return;
    }
    let max = usize::from(buf.area.right().saturating_sub(x));
    buf.set_stringn(x, y, text, max, style);
}

/// One key/label hint pair, e.g. ("空格", "播放/暂停").
pub struct Hint<'a> {
    /// Key name.
    pub key: &'a str,
    /// What it does.
    pub label: &'static str,
}

/// Render hints as spans with the key in the accent colour.
pub fn hint_spans(hints: &[Hint<'_>], theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, hint) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme.dim_style()));
        }
        spans.push(Span::styled(
            hint.key.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {}", hint.label), theme.dim_style()));
    }
    spans
}
