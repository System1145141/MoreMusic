//! Settings screen: sections on the left, editable rows on the right.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthChar;

use crate::state::{AppState, SettingKind, SettingsSection, TextEdit, clamp_index, scroll_window};
use crate::widgets::{self, text};

use super::{hsplit, pane, vsplit_bottom};

/// Render the inline editor's buffer with a reverse-video caret at
/// `edit.cursor`, windowed around the cursor when it is wider than `room`.
fn edit_spans(edit: &TextEdit, room: usize, theme: &crate::theme::Theme) -> Vec<Span<'static>> {
    let room = room.max(1);
    let chars: Vec<char> = edit.buffer.chars().collect();
    let cursor = edit.cursor.min(chars.len());
    let caret_col: usize = chars[..cursor]
        .iter()
        .map(|ch| UnicodeWidthChar::width(*ch).unwrap_or(0))
        .sum();
    let mut start = 0;
    let mut skipped = 0;
    while caret_col.saturating_sub(skipped) >= room && start < cursor {
        skipped += UnicodeWidthChar::width(chars[start]).unwrap_or(0);
        start += 1;
    }
    let before: String = chars[start..cursor].iter().collect();
    let before_width = caret_col.saturating_sub(skipped);
    let caret = chars.get(cursor).copied().unwrap_or(' ');
    let caret_width = UnicodeWidthChar::width(caret).unwrap_or(0).max(1);
    let after_room = room.saturating_sub(before_width + caret_width);
    let rest: String = chars[cursor + usize::from(cursor < chars.len())..]
        .iter()
        .collect();
    let after = text::truncate_hard(&rest, after_room);
    let base = Style::default()
        .fg(theme.highlight_fg)
        .add_modifier(Modifier::BOLD);
    let caret_style = Style::default()
        .fg(theme.highlight_bg)
        .bg(theme.highlight_fg);
    vec![
        Span::styled(before, base),
        Span::styled(caret.to_string(), caret_style),
        Span::styled(after, base),
    ]
}

/// Draw the settings screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (side, main) = hsplit(area, 22.min(area.width));
    let inner = pane(frame, side, "设置", false, &theme);
    if inner.width > 0 && inner.height > 0 {
        let mut lines: Vec<Line<'static>> = Vec::new();
        for (index, section) in SettingsSection::ALL.iter().enumerate() {
            let selected = *section == state.settings.section;
            lines.push(
                Line::from(Span::styled(
                    format!(" {}. {}", index + 1, section.title()),
                    Style::default()
                        .fg(if selected {
                            theme.highlight_fg
                        } else {
                            theme.fg
                        })
                        .add_modifier(if selected {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ))
                .style(if selected {
                    theme.row_style(true)
                } else {
                    Style::default()
                }),
            );
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }
    let (rows_area, foot) = vsplit_bottom(main, 1.min(main.height));
    let title = state.settings.section.title().to_string();
    let inner = pane(frame, rows_area, &title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    // Reserve the last inner line for the focused row's hint: several rows
    // state important behaviour there (pitch-changing speed, shared-only
    // exclusive mode, hidden/unwired switches). On tiny panes keep the rows.
    let (list_area, hint_area) = if inner.height >= 3 {
        vsplit_bottom(inner, 1)
    } else {
        (inner, Rect::default())
    };
    let items = &state.settings.items;
    let visible = usize::from(list_area.height);
    let selection = clamp_index(state.settings.row, items.len());
    let offset = scroll_window(0, selection, visible, items.len());
    let label_w = 16u16.min(inner.width / 2).max(8);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, item) in items.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let editing = state
            .settings
            .editing
            .as_ref()
            .map(|edit| edit.key.as_ref() == Some(&item.key))
            .unwrap_or(false);
        let value_style = match item.kind {
            SettingKind::Info => theme.dim_style(),
            SettingKind::Action => Style::default().fg(theme.accent_alt),
            SettingKind::Toggle => {
                if item.value == "开启" {
                    Style::default().fg(theme.success)
                } else {
                    theme.dim_style()
                }
            }
            _ => Style::default().fg(theme.accent),
        };
        let room = usize::from(inner.width.saturating_sub(label_w).saturating_sub(2));
        let mut spans = vec![Span::styled(
            text::pad_right(
                &text::truncate(&item.label, usize::from(label_w)),
                usize::from(label_w),
            ),
            Style::default().fg(theme.fg),
        )];
        if editing && let Some(edit) = state.settings.editing.as_ref() {
            spans.extend(edit_spans(edit, room, &theme));
        } else {
            spans.push(Span::styled(
                text::truncate(&item.value, room),
                if selected {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    value_style
                },
            ));
        }
        lines.push(Line::from(spans).style(if selected {
            theme.row_style(true)
        } else {
            Style::default()
        }));
    }
    frame.render_widget(Paragraph::new(lines), list_area);
    if hint_area.width > 0 && hint_area.height > 0 {
        let hint = items
            .get(selection)
            .map(|item| item.hint.clone())
            .unwrap_or_default();
        let room = usize::from(hint_area.width).saturating_sub(2);
        let line = Line::from(Span::styled(
            format!(" {}", text::truncate(&hint, room)),
            theme.dim_style(),
        ));
        frame.render_widget(Paragraph::new(line), hint_area);
    }
    let hints = [
        widgets::Hint {
            key: "↑↓",
            label: "选择",
        },
        widgets::Hint {
            key: "←/→",
            label: "调整",
        },
        widgets::Hint {
            key: "Enter",
            label: "编辑",
        },
        widgets::Hint {
            key: "Tab",
            label: "下一节",
        },
        widgets::Hint {
            key: "1-8",
            label: "分区",
        },
        widgets::Hint {
            key: "s",
            label: "保存",
        },
    ];
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), foot);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AppState, SettingsSection};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn inline_editor_draws_the_caret_at_the_cursor() {
        let mut state = AppState::demo();
        state.screen = crate::state::Screen::Settings;
        state.settings.section = SettingsSection::Library;
        state.settings.row = 0;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        assert!(
            state
                .settings
                .current()
                .is_some_and(|item| matches!(item.kind, crate::state::SettingKind::Text)),
            "row 0 of Library must be the 音乐目录 text field"
        );
        state.settings.begin_edit();
        let edit = state.settings.editing.as_mut().expect("editor");
        edit.buffer = "abc".to_string();
        edit.cursor = 1;

        let width = 100u16;
        let height = 24u16;
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let theme = state.theme;
        // inner.x = 22 (sidebar) + 1 (border); label_w = 16 for this width.
        let value_x = 23 + 16;
        let row_y = 1;
        let before = buffer.cell((value_x, row_y)).expect("first char cell");
        assert_eq!(before.symbol(), "a");
        assert_ne!(before.bg, theme.highlight_fg);
        let caret = buffer.cell((value_x + 1, row_y)).expect("caret cell");
        assert_eq!(
            caret.bg, theme.highlight_fg,
            "the reverse-video caret must sit on the character at the cursor"
        );
        assert_eq!(caret.symbol(), "b");
    }

    fn screen_text(terminal: &Terminal<TestBackend>, width: u16, height: u16) -> String {
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                if let Some(cell) = buffer.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn focused_row_hint_is_drawn_in_the_settings_pane() {
        let mut state = AppState::demo();
        state.screen = crate::state::Screen::Settings;
        state.settings.section = SettingsSection::Playback;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        state.settings.row = state
            .settings
            .items
            .iter()
            .position(|item| item.key == crate::action::SettingsKey::Speed)
            .expect("speed row");
        let (width, height) = (120u16, 30u16);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        let text = screen_text(&terminal, width, height);
        // Wide characters occupy two cells (the second is a blank symbol), so
        // compare after dropping whitespace.
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            compact.contains("不变调变速"),
            "speed hint must be visible: {text}"
        );

        state.settings.section = SettingsSection::Audio;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        state.settings.row = state
            .settings
            .items
            .iter()
            .position(|item| item.key == crate::action::SettingsKey::Exclusive)
            .expect("exclusive row");
        // Fresh terminal so no stale wide-char cells from the previous draw.
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &mut state))
            .expect("draw");
        let text = screen_text(&terminal, width, height);
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        if cfg!(windows) {
            assert!(
                compact.contains("WASAPI独占") && compact.contains("回退共享"),
                "exclusive hint must describe the real exclusive mode: {text}"
            );
        } else if cfg!(target_os = "linux") {
            assert!(
                compact.contains("ALSAhw独占") && compact.contains("回退共享"),
                "Linux exclusive hint must describe ALSA hw with shared fallback: {text}"
            );
        } else {
            assert!(
                compact.contains("仅共享输出"),
                "other platforms stay shared-only: {text}"
            );
        }
    }

    #[test]
    fn every_cover_mode_renders_the_settings_screen() {
        let (width, height) = (100u16, 26u16);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        for mode in mm_core::COVER_MODES {
            let mut state = AppState::demo();
            state.screen = crate::state::Screen::Settings;
            state.apply_cover_mode(mode);
            state.settings.section = SettingsSection::Ui;
            state
                .settings
                .rebuild(&state.config.clone(), &state.config.keys);
            state.settings.row = state
                .settings
                .items
                .iter()
                .position(|item| item.key == crate::action::SettingsKey::CoverMode)
                .expect("cover-mode row");
            terminal
                .draw(|frame| render(frame, frame.area(), &mut state))
                .expect("draw");
            assert_eq!(state.cover_mode, mode);
            assert_eq!(state.config.ui.cover_mode, mode);
        }
    }
}
