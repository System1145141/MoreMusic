//! Modal dialog (confirmations, errors, share codes).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::state::DialogState;
use crate::theme::Theme;
use crate::widgets::{self, text};

/// Buttons laid out right-aligned inside the dialog.
pub fn render(frame: &mut Frame, area: Rect, dialog: &DialogState, theme: &Theme) {
    let width = (area.width * 3 / 4).clamp(24, 76);
    let input_rows = if dialog.input.is_some() { 3 } else { 0 };
    let height = (6 + input_rows).min(area.height);
    let rect = widgets::modal(area, width, height);
    frame.render_widget(Clear, rect);
    let focused = dialog.is_confirm();
    let block = theme.block(dialog.title.as_str(), focused);
    let inner = block.inner(rect);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), rect);

    let lines: Vec<&str> = dialog.message.lines().take(4).collect();
    let mut y = inner.y;
    for line in lines {
        if y >= inner.bottom() {
            break;
        }
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                line.to_string(),
                Style::default().fg(theme.fg),
            )))
            .wrap(Wrap { trim: true }),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    if let Some(input) = &dialog.input
        && y + 1 < inner.bottom() {
            let field = Rect::new(inner.x, y + 1, inner.width, 1);
            let label = if input.label.is_empty() {
                "内容"
            } else {
                input.label.as_str()
            };
            let mut spans = vec![Span::styled(format!("{label}: "), theme.dim_style())];
            let body = text::truncate(
                &input.buffer,
                usize::from(inner.width.saturating_sub(label.chars().count() as u16 + 3)),
            );
            spans.push(Span::styled(
                body,
                Style::default().fg(theme.fg).bg(theme.highlight_bg),
            ));
            frame.render_widget(Paragraph::new(Line::from(spans)), field);
        }
    let buttons = dialog.button_count().max(1);
    let mut spans: Vec<Span<'static>> = Vec::new();
    for i in 0..buttons {
        let label = dialog
            .buttons
            .get(i)
            .cloned()
            .unwrap_or_else(|| "确定".to_string());
        let active = i == dialog.focus;
        let style = if active {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.dim_style()
        };
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(format!(" {label} "), style));
    }
    let row = inner.bottom().saturating_sub(1);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
        Rect::new(inner.x, row, inner.width, 1),
    );
    if dialog.input.is_none() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Tab 切换  Enter 确定  Esc 取消",
                theme.dim_style(),
            )))
            .alignment(Alignment::Center),
            Rect::new(inner.x, row.saturating_sub(1), inner.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DialogState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(dialog: &DialogState, width: u16, height: u16) -> String {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), dialog, &theme))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|c| c.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn quit_dialog_renders_buttons() {
        let dialog = DialogState::quit();
        let text = draw(&dialog, 80, 24);
        assert!(text.contains("退出"));
        assert!(text.contains("取消"));
    }

    #[test]
    fn error_dialog_wraps_message() {
        let dialog = DialogState::error("解码器不支持该文件格式，请换一个文件。");
        let text = draw(&dialog, 60, 16);
        assert!(text.contains("出错了"));
        assert!(text.contains("解码器"));
        assert!(text.contains("好"));
    }

    #[test]
    fn share_code_dialog_edits_buffer() {
        let dialog = DialogState::share_code(true);
        let text = draw(&dialog, 80, 24);
        assert!(text.contains("导入"));
    }
}
