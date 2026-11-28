//! Lyrics screen: centred lines with karaoke highlighting and translation.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, clamp_index};
use crate::widgets::text;

use super::pane;

/// Draw the lyrics screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let width = area.width.min(76);
    let x = area.x + (area.width - width) / 2;
    let column = Rect::new(x, area.y, width, area.height);
    let inner = pane(frame, column, "歌词", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.lyrics.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "暂无歌词 · 按 l 返回播放页",
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    }
    let total = state.lyrics.lines.len();
    let cursor = clamp_index(state.lyrics_selection, total);
    let position = state.now.position_ms;
    let active = state.lyrics.active_index(position);
    let per_line = if state.show_translation { 2 } else { 1 };
    let visible_lines = usize::from(inner.height) / per_line;
    let half = visible_lines / 2;
    let first = cursor.saturating_sub(half);
    let last = (first + visible_lines).min(total);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for index in first..last {
        let Some(line) = state.lyrics.lines.get(index) else {
            continue;
        };
        let is_cursor = index == cursor;
        let is_active = Some(index) == active;
        let mut spans: Vec<Span<'static>> = Vec::new();
        if is_active {
            let highlighted = line.highlight_chars(position);
            for (char_index, ch) in line.text.chars().enumerate() {
                let style = if char_index < highlighted {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                spans.push(Span::styled(ch.to_string(), style));
            }
        } else {
            let style = if is_cursor {
                Style::default()
                    .fg(theme.accent_alt)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.dim_style()
            };
            spans.push(Span::styled(line.text.clone(), style));
        }
        let row = Line::from(spans).alignment(ratatui::layout::Alignment::Center);
        lines.push(if is_cursor {
            row.style(theme.row_style(true))
        } else {
            row
        });
        if state.show_translation {
            let translation = line.translation.clone().unwrap_or_default();
            let _ = is_active;
            lines.push(
                Line::from(Span::styled(
                    text::truncate(&translation, usize::from(inner.width)),
                    theme.dim_style(),
                ))
                .alignment(ratatui::layout::Alignment::Center),
            );
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    let footer = "j/k 选择  Enter 跳转  t 翻译  Esc 返回";
    let y = inner.bottom().saturating_sub(1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, theme.dim_style())))
            .alignment(ratatui::layout::Alignment::Center),
        Rect::new(inner.x, y, inner.width, 1),
    );
}
