//! Search screen: local library hits and categorized online provider hits.

use mm_core::{SearchCategory, SearchHit};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, SearchTab, scroll_window};
use crate::widgets::{self, text, track_list};

use super::{pane, vsplit, vsplit_bottom};

/// Layout rectangles of the search screen, shared by renderer and mouse map.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SearchLayout {
    pub head: Rect,
    pub tabs: Rect,
    pub categories: Option<Rect>,
    pub body: Rect,
    pub foot: Rect,
}

/// Compute the search layout; the category strip exists only on the online tab.
pub(crate) fn layout(area: Rect, tab: SearchTab) -> SearchLayout {
    let (head, rest) = vsplit(area, 1);
    let (tabs, rest) = vsplit(rest, 1);
    let (categories, rest) = if tab == SearchTab::Online && rest.height > 0 {
        let (row, rest) = vsplit(rest, 1);
        (Some(row), rest)
    } else {
        (None, rest)
    };
    let (body, foot) = vsplit_bottom(rest, 1);
    SearchLayout {
        head,
        tabs,
        categories,
        body,
        foot,
    }
}

/// Draw the search screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let lay = layout(area, state.search.tab);
    let caret = if state.search.editing { "█" } else { "" };
    let query = if state.search.query.is_empty() {
        if state.search.editing {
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
        let breakdown = if state.search.category == SearchCategory::All
            && !state.search.category_totals.is_empty()
        {
            let parts: Vec<String> = state
                .search
                .category_totals
                .iter()
                .map(|(category, total)| format!("{} {}", category.title(), total))
                .collect();
            format!("（各类合计：{}；每类最多 4 条）", parts.join(" · "))
        } else {
            String::new()
        };
        format!(
            "{} · 共 {} 项{} · 第 {} 页{}",
            state.search.category.title(),
            state.search.total,
            breakdown,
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
        lay.head,
    );
    let titles = [SearchTab::Local.title(), SearchTab::Online.title()];
    let active = if state.search.tab == SearchTab::Local {
        0
    } else {
        1
    };
    let _ = widgets::tabs::render(frame, lay.tabs, &titles, active, &theme);
    if let Some(row) = lay.categories {
        let categories: Vec<&str> = SearchCategory::ALL.iter().map(|c| c.title()).collect();
        let current = SearchCategory::ALL
            .iter()
            .position(|c| *c == state.search.category)
            .unwrap_or(0);
        let _ = widgets::tabs::render(frame, row, &categories, current, &theme);
    }
    match state.search.tab {
        SearchTab::Local => {
            let cols = track_list::Columns::for_width(lay.body.width);
            let playing = state.now.track.as_ref().map(|track| track.id.0);
            let title = format!("本地结果 ({})", state.search.results.len());
            let offset = track_list::render(
                frame,
                lay.body,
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
            render_online(frame, lay.body, state);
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
            label: "打开/播放",
        },
    ];
    let favorite;
    if state.search.tab == SearchTab::Online {
        hints.push(widgets::Hint {
            key: "←→",
            label: "分类",
        });
        hints.push(widgets::Hint {
            key: "n/p",
            label: "翻页",
        });
    } else if !state.search.editing {
        favorite = state.key_label_for("favorite");
        hints.extend([
            widgets::Hint {
                key: &favorite,
                label: "收藏",
            },
            widgets::Hint {
                key: "z/Z",
                label: "评分",
            },
            widgets::Hint {
                key: "a/A",
                label: "入队/插播",
            },
        ]);
    }
    hints.push(widgets::Hint {
        key: "Esc",
        label: "返回",
    });
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), lay.foot);
}

fn render_online(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let title = format!("在线结果 · {}", state.search.category.title());
    let inner = pane(frame, area, &title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.search.online.is_empty() {
        let message = if state.search.loading {
            "正在搜索…".to_string()
        } else if let Some(message) = state
            .online
            .message
            .as_deref()
            .filter(|message| !message.is_empty())
        {
            message.to_string()
        } else {
            "没有在线结果 · 输入关键词后回车".to_string()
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
    let playing = state
        .now
        .track
        .as_ref()
        .filter(|track| track.source == mm_core::SourceKind::Remote)
        .and_then(|track| track.remote_id.as_deref());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, hit) in state
        .search
        .online
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
    {
        let selected = index == selection;
        let (title, meta, playing_here, liked) = match hit {
            SearchHit::Track(remote) => {
                let meta = format!(
                    "{} · {} · {}",
                    remote.artist,
                    text::duration(remote.duration_ms),
                    remote
                        .qualities
                        .iter()
                        .map(|q| q.label())
                        .collect::<Vec<_>>()
                        .join("/")
                );
                (
                    format!("[单曲] {}", remote.title),
                    meta,
                    playing == Some(remote.id.as_str()),
                    Some((
                        state.online.is_liked(&remote.id),
                        state.online.is_like_pending(&remote.id),
                    )),
                )
            }
            other => (
                format!("[{}] {}", other.kind_label(), other.title()),
                other.subtitle(),
                false,
                None,
            ),
        };
        lines.push(track_list::plain_remote_row(
            &title,
            &meta,
            inner.width,
            &theme,
            selected,
            playing_here,
            liked,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The selected online hit, used by key handling.
pub fn selected_hit(state: &AppState) -> Option<&SearchHit> {
    state.search.online.get(state.search.selection)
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

    fn compact(text: &str) -> String {
        text.chars().filter(|ch| !ch.is_whitespace()).collect()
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

    #[test]
    fn online_tab_shows_all_search_categories_and_current_header() {
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        state.search.category = SearchCategory::Playlist;
        let text = compact(&draw(&mut state));
        for label in ["综合", "单曲", "歌单", "专辑", "歌手", "MV"] {
            assert!(text.contains(label), "missing category {label}: {text}");
        }
        assert!(text.contains("在线结果·歌单"));
    }

    #[test]
    fn mixed_search_hits_render_type_labels_and_titles() {
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        state.search.category = SearchCategory::All;
        state.search.online = vec![
            SearchHit::Track(mm_core::RemoteTrack {
                id: "t1".to_string(),
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                duration_ms: 269_000,
                ..mm_core::RemoteTrack::default()
            }),
            SearchHit::Playlist(mm_core::PlaylistDetail {
                id: "p1".to_string(),
                name: "华语精选".to_string(),
                creator: "乐迷".to_string(),
                count: 12,
                ..mm_core::PlaylistDetail::default()
            }),
            SearchHit::Artist(mm_core::ArtistSummary {
                id: "a1".to_string(),
                name: "周杰伦".to_string(),
                song_count: 100,
                ..mm_core::ArtistSummary::default()
            }),
        ];
        let text = compact(&draw(&mut state));
        assert!(text.contains("[单曲]晴天"), "{text}");
        assert!(text.contains("[歌单]华语精选"));
        assert!(text.contains("[歌手]周杰伦"));
    }
}
