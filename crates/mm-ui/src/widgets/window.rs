//! Floating tool window chrome: clear, border, title, close button, content.
//!
//! The six sidebar tools render their existing screen bodies inside these
//! frames, stacked bottom-to-top; the focused window is always the last entry
//! in `AppState::windows`.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::screens;
use crate::state::AppState;

/// Draw every open tool window, bottom-to-top.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 || state.windows.is_empty() {
        return;
    }
    let order = state.windows.clone();
    for screen in order {
        let rect = state.window_rect(screen);
        if rect.width < 2 || rect.height < 2 {
            continue;
        }
        let focused = state.window_focused(screen);
        let theme = state.theme;
        frame.render_widget(Clear, rect);
        let title = format!(" {} {} ", screen.icon(), screen.title());
        let block = theme.block(title, focused);
        let inner = block.inner(rect);
        frame.render_widget(Paragraph::new("").block(block).style(theme.base()), rect);
        let close = crate::window::close_rect(rect);
        if close.width > 0 {
            let style = if focused {
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.dim).bg(theme.bg)
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(" ✕ ", style)))
                    .style(Style::default().bg(theme.bg)),
                close,
            );
        }
        if inner.width > 0 && inner.height > 0 {
            screens::render_window(frame, inner, screen, state);
        }
    }
}
