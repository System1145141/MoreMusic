//! Modal dialog (confirmations, errors, share codes).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthChar;

use crate::state::{DialogState, TextEdit};
use crate::theme::Theme;
use crate::widgets::{self, text};

/// Message rows a dialog grows to before the rest is clipped.
const MAX_MESSAGE_ROWS: u16 = 6;
/// Option rows a chooser dialog shows before the list scrolls.
const MAX_OPTION_ROWS: usize = 8;

/// Row layout of one dialog.
///
/// The renderer and the mouse hit map both use this, so a click always lands on
/// the button or field that is drawn there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The modal rectangle, border included.
    pub rect: Rect,
    /// The area inside the border.
    pub inner: Rect,
    /// Where the (wrapped) message text goes.
    pub message: Rect,
    /// Selectable option rows, when the dialog is a chooser.
    pub options: Rect,
    /// The text field, when the dialog asks for input.
    pub input: Option<Rect>,
    /// The key hint row above the buttons.
    pub hint: Rect,
    /// The button row at the bottom.
    pub buttons: Rect,
}

/// Number of rows `message` needs when wrapped at `width` cells.
fn wrapped_rows(message: &str, width: usize) -> u16 {
    if width == 0 {
        return 1;
    }
    let rows: usize = message
        .lines()
        .map(|line| text::width(line).div_ceil(width).max(1))
        .sum();
    rows.max(1).min(usize::from(u16::MAX)) as u16
}

/// Lay out one dialog inside `area`.
pub fn layout(area: Rect, dialog: &DialogState) -> Layout {
    let width = (area.width * 3 / 4).clamp(24, 76).min(area.width.max(1));
    let message_rows = wrapped_rows(&dialog.message, usize::from(width.saturating_sub(2)))
        .clamp(1, MAX_MESSAGE_ROWS);
    let input_rows = if dialog.input.is_some() { 2 } else { 0 };
    let option_rows = if dialog.options.is_empty() {
        0
    } else {
        dialog.options.len().min(MAX_OPTION_ROWS) as u16
    };
    let height = (message_rows + option_rows + input_rows + 4).min(area.height);
    let rect = widgets::modal(area, width, height);
    let inner = Block::bordered().inner(rect);
    if inner.width == 0 || inner.height == 0 {
        return Layout {
            rect,
            inner,
            message: inner,
            options: inner,
            input: None,
            hint: inner,
            buttons: inner,
        };
    }
    let buttons = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    let hint = Rect::new(
        inner.x,
        inner.bottom().saturating_sub(2).max(inner.y),
        inner.width,
        1,
    );
    let input = if dialog.input.is_some() && inner.height >= 4 {
        let y = inner.bottom().saturating_sub(3).max(inner.y);
        Some(Rect::new(inner.x, y, inner.width, 1))
    } else {
        None
    };
    let lower = input.map(|field| field.y).unwrap_or(hint.y);
    let (options, message_bottom) = if option_rows > 0 {
        let h = option_rows.min(lower.saturating_sub(inner.y));
        let options = Rect::new(inner.x, lower.saturating_sub(h), inner.width, h);
        (options, options.y)
    } else {
        (Rect::new(inner.x, lower, inner.width, 0), lower)
    };
    let message = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        message_bottom.saturating_sub(inner.y),
    );
    Layout {
        rect,
        inner,
        message,
        options,
        input,
        hint,
        buttons,
    }
}

/// First visible option and how many rows fit in the chooser list.
fn option_window(dialog: &DialogState) -> (usize, usize) {
    let total = dialog.options.len();
    let visible = total.min(MAX_OPTION_ROWS);
    if visible == 0 {
        return (0, 0);
    }
    let max_start = total.saturating_sub(visible);
    let start = dialog.option.saturating_sub(visible / 2).min(max_start);
    (start, visible)
}

/// One-click rectangles for the chooser's option rows, in original order.
pub fn option_rects(area: Rect, dialog: &DialogState) -> Vec<(usize, Rect)> {
    let row = layout(area, dialog).options;
    if row.height == 0 || row.width == 0 {
        return Vec::new();
    }
    let (start, visible) = option_window(dialog);
    (0..visible)
        .map(|offset| {
            (
                start + offset,
                Rect::new(row.x, row.y + offset as u16, row.width, 1),
            )
        })
        .collect()
}

/// The modal rectangle occupied by this dialog.
pub fn rect(area: Rect, dialog: &DialogState) -> Rect {
    layout(area, dialog).rect
}

/// One-click rectangles for the dialog's buttons, in order.
pub fn button_rects(area: Rect, dialog: &DialogState) -> Vec<(usize, Rect)> {
    let row = layout(area, dialog).buttons;
    if row.height == 0 || row.width == 0 {
        return Vec::new();
    }
    let count = dialog.button_count().max(1);
    let labels: Vec<String> = (0..count)
        .map(|i| {
            dialog
                .buttons
                .get(i)
                .cloned()
                .unwrap_or_else(|| "确定".to_string())
        })
        .collect();
    let widths: Vec<u16> = labels
        .iter()
        .map(|label| (text::width(label) as u16).saturating_add(2))
        .collect();
    let total = widths.iter().sum::<u16>() + 2 * (count.saturating_sub(1) as u16);
    let mut x = row.x + row.width.saturating_sub(total) / 2;
    let mut out = Vec::new();
    for (index, width) in widths.into_iter().enumerate() {
        let visible = width.min(row.right().saturating_sub(x));
        if visible > 0 {
            out.push((index, Rect::new(x, row.y, visible, 1)));
        }
        x = x.saturating_add(width).saturating_add(2);
    }
    out
}

/// The text field row, when the dialog asks for input.
pub fn input_rect(area: Rect, dialog: &DialogState) -> Option<Rect> {
    layout(area, dialog).input
}

fn char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

/// Render the edit buffer with a reverse-video caret at `input.cursor`.
///
/// The terminal cursor is hidden, so the caret has to be a cell: the buffer is
/// windowed around the cursor when it is wider than the field.
fn field_spans(input: &TextEdit, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let room = room.max(1);
    let chars: Vec<char> = input.buffer.chars().collect();
    let cursor = input.cursor.min(chars.len());
    let caret_col: usize = chars[..cursor].iter().map(|ch| char_width(*ch)).sum();
    let mut start = 0;
    let mut skipped = 0;
    while caret_col.saturating_sub(skipped) >= room && start < cursor {
        skipped += char_width(chars[start]);
        start += 1;
    }
    let before: String = chars[start..cursor].iter().collect();
    let before_width = caret_col.saturating_sub(skipped);
    let caret = chars.get(cursor).copied().unwrap_or(' ');
    let caret_width = char_width(caret).max(1);
    let after_room = room.saturating_sub(before_width + caret_width);
    let after: String = text::truncate_hard(
        &chars[cursor + usize::from(cursor < chars.len())..]
            .iter()
            .collect::<String>(),
        after_room,
    );
    let after_width = text::width(&after);
    let pad = room.saturating_sub(before_width + caret_width + after_width);
    let base = Style::default().fg(theme.fg).bg(theme.highlight_bg);
    let caret_style = Style::default()
        .fg(theme.highlight_bg)
        .bg(theme.highlight_fg);
    vec![
        Span::styled(before, base),
        Span::styled(caret.to_string(), caret_style),
        Span::styled(after, base),
        Span::styled(" ".repeat(pad), base),
    ]
}

/// Buttons laid out right-aligned inside the dialog.
pub fn render(frame: &mut Frame, area: Rect, dialog: &DialogState, theme: &Theme) {
    let laid = layout(area, dialog);
    frame.render_widget(Clear, laid.rect);
    let focused = dialog.is_confirm();
    let block = theme.block(dialog.title.as_str(), focused);
    frame.render_widget(
        Paragraph::new("").block(block).style(theme.base()),
        laid.rect,
    );

    if laid.message.height > 0 && laid.message.width > 0 {
        let body: Vec<Line<'static>> = dialog
            .message
            .lines()
            .map(|line| {
                Line::from(Span::styled(
                    line.to_string(),
                    Style::default().fg(theme.fg),
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(body).wrap(Wrap { trim: true }), laid.message);
    }

    if laid.options.height > 0 && laid.options.width > 0 {
        let (start, visible) = option_window(dialog);
        let mut lines: Vec<Line<'static>> = Vec::new();
        for offset in 0..visible {
            let index = start + offset;
            let Some(name) = dialog.options.get(index) else {
                break;
            };
            let selected = index == dialog.option;
            let marker = if selected { "› " } else { "  " };
            let style = if selected {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg)
            };
            lines.push(Line::from(Span::styled(
                format!(
                    "{marker}{}",
                    text::truncate(name, usize::from(laid.options.width.saturating_sub(2)))
                ),
                style,
            )));
        }
        frame.render_widget(Paragraph::new(lines), laid.options);
    }

    if let (Some(input), Some(field)) = (&dialog.input, laid.input) {
        let label = if input.label.is_empty() {
            "内容"
        } else {
            input.label.as_str()
        };
        let prefix = format!("{label}: ");
        let room = usize::from(field.width).saturating_sub(text::width(&prefix));
        let mut spans = vec![Span::styled(prefix, theme.dim_style())];
        spans.extend(field_spans(input, room, theme));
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
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
        laid.buttons,
    );
    // The hint is always shown: in input mode Left/Right/Home/End work too.
    let hint = if dialog.options.is_empty() {
        "Tab 切换  Enter 确定  Esc 取消"
    } else {
        "↑↓ 选择  Tab 切换  Enter 确定  Esc 取消"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hint, theme.dim_style())))
            .alignment(Alignment::Center),
        laid.hint,
    );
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

    fn input_dialog(text: &str, cursor: usize) -> DialogState {
        let mut dialog = DialogState::share_code(true);
        let mut edit = TextEdit::new(None, "分享码", text);
        edit.cursor = cursor;
        dialog.input = Some(edit);
        dialog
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

    #[test]
    fn wrapped_message_lines_are_all_drawn() {
        let long = "第一步：打开设置。第二步：选择音频输出。第三步：确认设备支持该采样率。第四步：重新播放以验证；如果仍然失败，请换一个文件。";
        let dialog = DialogState::error(long);
        let text = draw(&dialog, 60, 24);
        for needle in ["第一步", "第四步", "换一个文件"] {
            assert!(
                text.contains(needle),
                "wrapped message dropped {needle}: {text}"
            );
        }
    }

    #[test]
    fn dialog_grows_with_the_wrapped_message_and_then_clamps() {
        let area = Rect::new(0, 0, 60, 40);
        let short = layout(area, &DialogState::quit());
        let long = layout(area, &DialogState::error("很长的说明。".repeat(40)));
        assert!(long.message.height > short.message.height);
        assert_eq!(long.message.height, MAX_MESSAGE_ROWS);
        // Everything stays inside the frame.
        assert!(long.rect.bottom() <= area.bottom());
        assert!(long.input.is_none());
        assert_eq!(long.hint.bottom(), long.buttons.y);
    }

    #[test]
    fn input_field_caret_follows_the_cursor() {
        let theme = Theme::dark();
        let dialog = input_dialog("宽字符ab", 2);
        let laid = layout(Rect::new(0, 0, 80, 24), &dialog);
        let field = laid.input.expect("input row");
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &dialog, &theme))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let prefix = text::width("分享码: ") as u16;
        let caret_x = field.x + prefix + 4; // 宽(2) + 字(2) before the caret
        let cell = buffer.cell((caret_x, field.y)).expect("caret cell");
        assert_eq!(
            cell.bg, theme.highlight_fg,
            "expected the reverse-video caret at x={caret_x}"
        );

        // Moving the caret moves the highlight.
        let dialog = input_dialog("宽字符ab", 4);
        terminal
            .draw(|frame| render(frame, frame.area(), &dialog, &theme))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let moved = buffer.cell((caret_x + 3, field.y)).expect("caret cell");
        assert_eq!(moved.bg, theme.highlight_fg);
        assert_ne!(
            buffer.cell((caret_x, field.y)).unwrap().bg,
            theme.highlight_fg
        );
    }

    #[test]
    fn input_mode_still_shows_the_key_hint() {
        let dialog = input_dialog("abc", 0);
        let text = draw(&dialog, 80, 24);
        assert!(
            text.contains("Tab"),
            "hint row missing in input mode: {text}"
        );
        assert!(text.contains("Enter"));
    }

    #[test]
    fn chooser_renders_options_and_click_rows() {
        let target = mm_core::TrackTarget::of(&crate::AppState::demo().library.tracks[0]).unwrap();
        let mut dialog =
            DialogState::pick_playlist(target, &[(3, "喜欢".to_string()), (7, "夜跑".to_string())]);
        dialog.option = 1;
        let text = draw(&dialog, 80, 24);
        assert!(text.contains("加入播放列表"), "{text}");
        assert!(text.contains("喜欢") && text.contains("夜跑"), "{text}");
        assert!(text.contains("选择"), "{text}");

        let area = Rect::new(0, 0, 80, 24);
        let laid = layout(area, &dialog);
        let rects = option_rects(area, &dialog);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].1.y, laid.options.y);
        assert_eq!(rects[1].1.y, laid.options.y + 1);
        assert!(laid.options.bottom() <= laid.hint.y);
        assert!(laid.hint.bottom() <= laid.buttons.y);
    }

    #[test]
    fn folder_dialog_keeps_its_input_and_prefilled_text() {
        let dialog = DialogState::add_library_root("/home/me/Music", 5);
        assert_eq!(dialog.kind, crate::state::DialogKind::AddLibraryRoot);
        assert_eq!(
            dialog.input.as_ref().map(|edit| edit.buffer.as_str()),
            Some("/home/me/Music")
        );
        let text = draw(&dialog, 80, 24);
        assert!(text.contains("音乐目录"), "{text}");
        assert!(text.contains("短于5秒"), "{text}");
        assert!(text.contains("保存并扫描"), "{text}");
    }

    #[test]
    fn input_rect_and_buttons_do_not_overlap_the_message() {
        let area = Rect::new(0, 0, 80, 24);
        let dialog = input_dialog("abc", 0);
        let laid = layout(area, &dialog);
        let input = laid.input.expect("input row");
        assert_eq!(input.y, laid.hint.y.saturating_sub(1));
        assert!(laid.message.bottom() <= input.y);
        assert!(laid.buttons.y > laid.hint.y);
        assert_eq!(button_rects(area, &dialog)[0].1.y, laid.buttons.y);
        assert_eq!(input_rect(area, &dialog), Some(input));
    }
}
