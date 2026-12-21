//! Search screen: local library hits and online provider hits.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, SearchTab, scroll_window};
use crate::widgets::{self, text, track_list};

use super::{pane, vsplit, vsplit_bottom};

/// Draw the search screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (query_row, rest) = vsplit(area, 1);
    let (tab_row, rest) = vsplit(rest, 1);
    let (body, foot) = vsplit_bottom(rest, 1);
    let caret = if state.search.editing { "█" } else { "" };
    let query = if state.search.query.is_empty() {
        if state.search.editing {
            // An empty box being edited still needs a visible caret.
            format!("{caret} 输入关键词，回车搜索")
        } else {
            "输入关键词，回车搜索".to_string()
        }
    } else {
        format!("{}{caret}", state.search.query)
    };
    let summary = if state.search.tab == SearchTab::Local {
        if state.search.truncated {
            format!("仅显示前 {} 条，继续输入可缩小范围", state.search.total)
        } else {
            format!("共 {} 项", state.search.total)
        }
    } else {
        format!(
            "共 {} 项 · 第 {} 页{}",
            state.search.total,
            state.search.page.max(1),
            if state.search.loading {
                " · 加载中"
            } else {
                ""
            }
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " 搜索 ",
                Style::default()
                    .fg(theme.accent_alt)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(query, Style::default().fg(theme.fg)),
            Span::styled(format!("   {summary}"), theme.dim_style()),
        ])),
        query_row,
    );
    let titles = [SearchTab::Local.title(), SearchTab::Online.title()];
    let active = if state.search.tab == SearchTab::Local {
        0
    } else {
        1
    };
    let _ = widgets::tabs::render(frame, tab_row, &titles, active, &theme);
    match state.search.tab {
        SearchTab::Local => {
            let cols = track_list::Columns::for_width(body.width);
            let playing = state.now.track.as_ref().map(|track| track.id.0);
            let title = format!("本地结果 ({})", state.search.results.len());
            let offset = track_list::render(
                frame,
                body,
                &state.search.results,
                state.search.selection,
                state.search.offset,
                &theme,
                &cols,
                mm_core::SortKey::Title,
                false,
                playing,
                &title,
                true,
            );
            state.search.offset = offset;
        }
        SearchTab::Online => {
            render_online(frame, body, state);
        }
    }
    let mut hints = vec![
        widgets::Hint {
            key: "/",
            label: "编辑",
        },
        widgets::Hint {
            key: "Tab",
            label: "切换来源",
        },
        widgets::Hint {
            key: "Enter",
            label: "播放",
        },
    ];
    if state.search.tab == SearchTab::Online {
        hints.push(widgets::Hint {
            key: "n",
            label: "下一页",
        });
        hints.push(widgets::Hint {
            key: "p",
            label: "上一页",
        });
    }
    hints.push(widgets::Hint {
        key: "Esc",
        label: "返回",
    });
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), foot);
}

fn render_online(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let inner = pane(frame, area, "在线结果", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.search.online.is_empty() {
        let message = if state.search.loading {
            "正在搜索…"
        } else {
            "没有在线结果 · 输入关键词后回车"
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, theme.dim_style()))),
            inner,
        );
        return;
    }
    let visible = usize::from(inner.height);
    let selection = state.search.selection.min(state.search.online.len() - 1);
    let offset = scroll_window(0, selection, visible, state.search.online.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, remote) in state
        .search
        .online
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
    {
        let selected = index == selection;
        let room = usize::from(inner.width.saturating_sub(24));
        let quality: String = remote
            .qualities
            .iter()
            .map(|q| q.label())
            .collect::<Vec<_>>()
            .join("/");
        lines.push(
            Line::from(vec![
                Span::styled(
                    text::truncate(&format!("{} — {}", remote.artist, remote.title), room),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
                Span::styled(
                    format!("  {}  {quality}", text::duration(remote.duration_ms)),
                    theme.dim_style(),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Screen;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(state: &mut AppState) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..24 {
            for x in 0..80 {
                out.push_str(buffer[(x, y)].symbol());
            }
        }
        out
    }

    #[test]
    fn an_empty_query_being_edited_still_shows_the_caret() {
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.query.clear();
        state.search.editing = false;
        assert!(!draw(&mut state).contains('█'));
        state.search.editing = true;
        let editing = draw(&mut state);
        assert!(
            editing.contains('█'),
            "editing an empty search box must still show a caret: {editing}"
        );
    }
}
