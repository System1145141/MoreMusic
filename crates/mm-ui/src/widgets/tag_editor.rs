//! Single-file tag editor modal (v0.3.0 M3-05).

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthChar;

use crate::state::{TagEditorState, TextEdit};
use crate::theme::Theme;
use crate::widgets::{self, text};

/// Display cells reserved for a field label ("专辑艺术家" is 10 cells wide).
const LABEL_CELLS: usize = 12;

/// Row layout shared by the renderer and the mouse hit map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The modal rectangle, border included.
    pub rect: Rect,
    /// Area inside the border.
    pub inner: Rect,
    /// Visible field rows: `(field index, rect)`.
    pub rows: Vec<(usize, Rect)>,
    /// Hint / error row above the buttons.
    pub hint: Rect,
    /// Button row at the bottom (保存 / 取消).
    pub buttons: Rect,
}

/// First visible field row and how many fit.
fn row_window(editor: &TagEditorState, visible: usize) -> usize {
    let total = editor.rows.len();
    if visible == 0 || total <= visible {
        return 0;
    }
    let focus = editor.focus.min(total - 1);
    let max_start = total - visible;
    focus.saturating_sub(visible / 2).min(max_start)
}

/// Lay out the modal inside `area`.
pub fn layout(area: Rect, editor: &TagEditorState) -> Layout {
    let width = (area.width * 5 / 6).clamp(40, 76).min(area.width.max(1));
    let needed = editor.rows.len() as u16 + 4;
    let rect = widgets::modal(area, width, needed);
    let inner = Block::bordered().inner(rect);
    if inner.width == 0 || inner.height == 0 {
        return Layout {
            rect,
            inner,
            rows: Vec::new(),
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
    let available = inner.height.saturating_sub(2) as usize;
    let visible = editor.rows.len().min(available);
    let start = row_window(editor, visible);
    let rows = (0..visible)
        .map(|offset| {
            (
                start + offset,
                Rect::new(inner.x, inner.y + offset as u16, inner.width, 1),
            )
        })
        .collect();
    Layout {
        rect,
        inner,
        rows,
        hint,
        buttons,
    }
}

/// One-click rectangles for the visible field rows.
pub fn row_rects(area: Rect, editor: &TagEditorState) -> Vec<(usize, Rect)> {
    layout(area, editor).rows
}

/// One-click rectangles for the two buttons: `(0, 保存)` and `(1, 取消)`.
pub fn button_rects(area: Rect, editor: &TagEditorState) -> Vec<(usize, Rect)> {
    let row = layout(area, editor).buttons;
    if row.height == 0 || row.width == 0 {
        return Vec::new();
    }
    let labels = [" 保存 ", " 取消 "];
    let widths: Vec<u16> = labels
        .iter()
        .map(|label| (text::width(label) as u16).max(1))
        .collect();
    let total = widths.iter().sum::<u16>() + 2;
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

/// The modal rectangle occupied by the editor.
pub fn rect(area: Rect, editor: &TagEditorState) -> Rect {
    layout(area, editor).rect
}

fn char_width(ch: char) -> usize {
    UnicodeWidthChar::width(ch).unwrap_or(0)
}

/// Render an edit buffer with a reverse-video caret at `edit.cursor`.
fn field_spans(edit: &TextEdit, room: usize, theme: &Theme) -> Vec<Span<'static>> {
    let room = room.max(1);
    let chars: Vec<char> = edit.buffer.chars().collect();
    let cursor = edit.cursor.min(chars.len());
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

/// Pad a label to [`LABEL_CELLS`] display cells.
fn labelled(label: &str) -> String {
    let width = text::width(label);
    let pad = LABEL_CELLS.saturating_sub(width);
    format!("{label}{}", " ".repeat(pad))
}

/// Draw the modal.
pub fn render(frame: &mut Frame, area: Rect, editor: &TagEditorState, theme: &Theme) {
    render_with_area(frame, area, editor, theme, true);
}

/// Draw the modal and (for widget tests) return its layout.
pub fn render_with_area(
    frame: &mut Frame,
    area: Rect,
    editor: &TagEditorState,
    theme: &Theme,
    _clear: bool,
) -> Layout {
    let laid = layout(area, editor);
    frame.render_widget(Clear, laid.rect);
    let title = format!("编辑标签 · {}", editor.track_title);
    let block: Block = theme.block(title.as_str(), true);
    frame.render_widget(
        Paragraph::new("").block(block).style(theme.base()),
        laid.rect,
    );

    let editing_row = editor.editing.then_some(editor.focus);
    for (index, rect) in &laid.rows {
        let Some(row) = editor.rows.get(*index) else {
            continue;
        };
        let focused = *index == editor.focus;
        let prefix = format!("{} · ", if focused { "›" } else { " " });
        let label = labelled(row.label);
        let prefix_width = text::width(&prefix) + text::width(&label) + 2;
        let room = usize::from(rect.width).saturating_sub(prefix_width);
        let marker_style = if focused {
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            theme.dim_style()
        };
        let value = if editing_row == Some(*index) {
            let base = Style::default().fg(theme.fg).bg(theme.highlight_bg);
            let mut spans = vec![
                Span::styled(prefix, marker_style),
                Span::styled(label, base),
            ];
            spans.push(Span::styled(": ", base));
            spans.extend(field_spans(&row.edit, room, theme));
            spans
        } else {
            let shown = if row.edit.buffer.is_empty() {
                "（空）".to_string()
            } else {
                text::truncate(&row.edit.buffer, room)
            };
            let value_style = if focused {
                Style::default()
                    .fg(theme.highlight_fg)
                    .bg(theme.highlight_bg)
                    .add_modifier(Modifier::BOLD)
            } else if row.edit.buffer.is_empty() {
                theme.dim_style()
            } else {
                Style::default().fg(theme.fg)
            };
            vec![
                Span::styled(prefix, marker_style),
                Span::styled(
                    label,
                    if focused {
                        value_style
                    } else {
                        theme.dim_style()
                    },
                ),
                Span::styled(
                    ": ",
                    if focused {
                        value_style
                    } else {
                        theme.dim_style()
                    },
                ),
                Span::styled(format!("{shown:<room$}"), value_style),
            ]
        };
        frame.render_widget(Paragraph::new(Line::from(value)), *rect);
    }

    let buttons: Vec<(&str, bool)> = vec![
        (" 保存 ", editor.focus == editor.save_row()),
        (" 取消 ", editor.focus == editor.cancel_row()),
    ];
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, (label, active)) in buttons.into_iter().enumerate() {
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
        spans.push(Span::styled(label, style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
        laid.buttons,
    );

    let hint_line = if let Some(error) = editor.error.as_ref() {
        Line::from(Span::styled(
            text::truncate(error, usize::from(laid.hint.width)),
            Style::default().fg(theme.error),
        ))
    } else if editor.editing {
        Line::from(Span::styled(
            "输入文本  Enter 完成  Esc 撤销编辑",
            theme.dim_style(),
        ))
    } else if let Some(row) = editor.current_row() {
        Line::from(Span::styled(
            text::truncate(row.hint, usize::from(laid.hint.width)),
            theme.dim_style(),
        ))
    } else if editor.focus == editor.save_row() {
        Line::from(Span::styled(
            "Enter 保存（写回文件并刷新曲库）",
            theme.dim_style(),
        ))
    } else {
        Line::from(Span::styled("Enter 或 Esc 取消编辑", theme.dim_style()))
    };
    frame.render_widget(
        Paragraph::new(hint_line).alignment(Alignment::Center),
        laid.hint,
    );
    laid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::TagEditorState;
    use mm_core::Track;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn track() -> Track {
        let mut track = Track::local("/music/晴天.flac");
        track.id = mm_core::TrackId(7);
        track.title = "晴天".to_string();
        track.artist = "周杰伦".to_string();
        track.album = "叶惠美".to_string();
        track.track_no = Some(3);
        track.year = Some(2003);
        track.genre = Some("Pop".to_string());
        track
    }

    fn draw(editor: &TagEditorState, width: u16, height: u16) -> String {
        let theme = Theme::dark();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), editor, &theme))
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
    fn tag_editor_draws_fields_and_buttons_at_80x24() {
        let editor = TagEditorState::for_track(&track());
        let text = draw(&editor, 80, 24);
        for needle in [
            "编辑标签",
            "晴天",
            "标题",
            "歌手",
            "周杰伦",
            "专辑",
            "叶惠美",
            "音轨号",
            "年份",
            "流派",
            "封面",
            "内嵌歌词",
            "保存",
            "取消",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
    }

    #[test]
    fn editing_row_shows_the_hint_and_error_replaces_it() {
        let mut editor = TagEditorState::for_track(&track());
        editor.focus = 0;
        editor.begin_edit();
        editor.rows[0].edit.clear();
        let text = draw(&editor, 80, 24);
        assert!(text.contains("Enter完成"), "{text}");
        assert!(text.contains("撤销编辑"), "{text}");
        editor.error = Some("标题不能为空".to_string());
        let text = draw(&editor, 80, 24);
        assert!(text.contains("标题不能为空"), "{text}");
    }

    #[test]
    fn layout_and_hit_rectangles_stay_inside_the_modal() {
        let editor = TagEditorState::for_track(&track());
        let area = Rect::new(0, 0, 80, 24);
        let laid = layout(area, &editor);
        assert!(laid.rect.right() <= area.right());
        assert!(laid.rect.bottom() <= area.bottom());
        assert_eq!(laid.rows.len(), editor.rows.len());
        for (_, rect) in row_rects(area, &editor) {
            assert!(rect.x >= laid.rect.x && rect.right() <= laid.rect.right());
        }
        let buttons = button_rects(area, &editor);
        assert_eq!(buttons.len(), 2);
        for (_, rect) in buttons {
            assert_eq!(rect.y, laid.buttons.y);
        }
    }

    #[test]
    fn submission_validates_numeric_fields_and_cover_markers() {
        let mut editor = TagEditorState::for_track(&track());
        editor.rows[0].edit = TextEdit::new(None, "标题", " 新标题 ");
        editor.rows[4].edit = TextEdit::new(None, "音轨号", "0");
        assert!(editor.submission().unwrap_err().contains("音轨号"));
        editor.rows[4].edit = TextEdit::new(None, "音轨号", "4");
        editor.rows[5].edit = TextEdit::new(None, "年份", "abc");
        assert!(editor.submission().unwrap_err().contains("年份"));
        editor.rows[5].edit = TextEdit::new(None, "年份", "");
        editor.rows[7].edit = TextEdit::new(None, "封面", "-");
        editor.rows[8].edit = TextEdit::new(None, "内嵌歌词", "新的歌词");
        let sub = editor.submission().expect("valid");
        assert_eq!(sub.title, "新标题");
        assert_eq!(sub.track_no, Some(4));
        assert_eq!(sub.year, None);
        assert_eq!(sub.cover, crate::action::EditCover::Remove);
        assert_eq!(
            sub.lyrics,
            crate::action::EditLyrics::Set("新的歌词".to_string())
        );
        editor.rows[7].edit = TextEdit::new(None, "封面", "/tmp/a.png");
        editor.rows[8].edit = TextEdit::new(None, "内嵌歌词", "-");
        let sub = editor.submission().expect("valid");
        assert_eq!(
            sub.cover,
            crate::action::EditCover::File(std::path::PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(sub.lyrics, crate::action::EditLyrics::Clear);
        editor.rows[0].edit = TextEdit::new(None, "标题", "   ");
        assert!(editor.submission().unwrap_err().contains("标题"));
    }
}
