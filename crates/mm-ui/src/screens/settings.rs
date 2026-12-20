//! Settings screen: sections on the left, editable rows on the right.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, SettingKind, SettingsSection, clamp_index, scroll_window};
use crate::widgets::{self, text};

use super::{hsplit, pane, vsplit_bottom};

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
    let items = &state.settings.items;
    let visible = usize::from(inner.height);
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
        let value = if editing {
            match state.settings.editing.as_ref() {
                Some(edit) => format!("{}█", edit.buffer),
                None => item.value.clone(),
            }
        } else {
            item.value.clone()
        };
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
        lines.push(
            Line::from(vec![
                Span::styled(
                    text::pad_right(
                        &text::truncate(&item.label, usize::from(label_w)),
                        usize::from(label_w),
                    ),
                    Style::default().fg(theme.fg),
                ),
                Span::styled(
                    text::truncate(&value, room),
                    if selected {
                        Style::default()
                            .fg(theme.highlight_fg)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        value_style
                    },
                ),
            ])
            .style(if selected {
                theme.row_style(true)
            } else {
                Style::default()
            }),
        );
    }
    frame.render_widget(Paragraph::new(lines), inner);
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
