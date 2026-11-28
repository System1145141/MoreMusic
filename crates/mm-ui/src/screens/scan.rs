//! Scan screen: progress of the library walk plus the configured roots.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::AppState;
use crate::widgets::{self, text};

use super::{pane, vsplit_bottom};

/// Draw the scan screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (top, foot) = vsplit_bottom(area, 1.min(area.height));
    let inner = pane(frame, top, "扫描音乐库", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        widget_hint(frame, foot, &theme);
        return;
    }
    let (progress_area, roots_area) =
        super::vsplit(inner, (inner.height / 2).max(6).min(inner.height));
    widgets::scan::render(
        frame,
        progress_area,
        state.scan.as_ref(),
        &theme,
        state.tick,
    );
    let roots_inner = pane(frame, roots_area, "扫描目录", false, &theme);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for root in state.config.library.roots.iter() {
        if lines.len() >= usize::from(roots_inner.height) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled("▸ ", Style::default().fg(theme.accent)),
            Span::styled(
                text::truncate(
                    &root.to_string_lossy(),
                    usize::from(roots_inner.width.saturating_sub(3)),
                ),
                Style::default().fg(theme.fg),
            ),
        ]));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "还没有配置音乐目录 · 在设置 → 音乐库中添加",
            theme.dim_style(),
        )));
    }
    let extensions = state.config.library.extensions.join(" ");
    lines.push(Line::from(Span::styled(
        format!("扩展名: {extensions}"),
        theme.dim_style(),
    )));
    frame.render_widget(Paragraph::new(lines), roots_inner);
    widget_hint(frame, foot, &theme);
}

fn widget_hint(frame: &mut Frame, area: Rect, theme: &crate::theme::Theme) {
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "扫描由 mm-app 驱动 · Esc 返回",
            theme.dim_style(),
        ))),
        area,
    );
}
