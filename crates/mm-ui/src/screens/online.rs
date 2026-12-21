//! Online screen: ranks, playlists, albums, account and detail panes.

use mm_core::{SortKey, Track};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, OnlineTab, clamp_index, scroll_window};
use crate::widgets::{self, text, track_list};

use super::{hsplit, pane, vsplit, vsplit_bottom};

/// Split the online body into its list and detail panes using the saved drag
/// position. Both the renderer and the mouse hit map call this.
pub(crate) fn split_panes(area: Rect, saved: Option<u16>) -> (Rect, Rect) {
    hsplit(area, crate::state::online_split_left(area.width, saved))
}

/// Draw the online screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (head, rest) = vsplit(area, 1);
    let (tab_row, rest) = vsplit(rest, 1);
    let (body, foot) = vsplit_bottom(rest, 1);
    let account = if state.online.account.logged_in {
        state
            .online
            .account
            .nickname
            .clone()
            .unwrap_or_else(|| "已登录".to_string())
    } else {
        "未登录".to_string()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {} ", state.provider_name),
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.accent_alt)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" 账号 {account}"), theme.dim_style()),
            Span::styled(
                match state.online.message.as_deref() {
                    Some(message) if !message.is_empty() => format!("   {message}"),
                    _ => String::new(),
                },
                theme.dim_style(),
            ),
        ])),
        head,
    );
    let titles: Vec<&str> = OnlineTab::ALL.iter().map(|tab| tab.title()).collect();
    let active = OnlineTab::ALL
        .iter()
        .position(|tab| *tab == state.online.tab)
        .unwrap_or(0);
    let _ = widgets::tabs::render(frame, tab_row, &titles, active, &theme);
    if let Some(detail) = state.online.detail.as_ref() {
        let (list_area, detail_area) = split_panes(body, state.online.split_left);
        render_tab(frame, list_area, state);
        render_detail(frame, detail_area, state, detail);
    } else {
        render_tab(frame, body, state);
    }
    let hints = [
        widgets::Hint {
            key: "Tab",
            label: "切换",
        },
        widgets::Hint {
            key: "Enter",
            label: "打开/播放",
        },
        widgets::Hint {
            key: "s",
            label: "搜索",
        },
        widgets::Hint {
            key: "r",
            label: "刷新",
        },
        widgets::Hint {
            key: "Esc",
            label: "返回",
        },
    ];
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), foot);
}

fn render_tab(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    if area.width == 0 || area.height == 0 {
        return;
    }
    if state.online.tab == OnlineTab::Account {
        render_account(frame, area, state);
        return;
    }
    let title = state.online.tab.title();
    let inner = pane(frame, area, title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let rows: Vec<(String, String)> = match state.online.tab {
        OnlineTab::Ranks => state
            .online
            .ranks
            .iter()
            .map(|rank| (rank.name.clone(), rank.update_frequency.clone()))
            .collect(),
        OnlineTab::Playlists => state
            .online
            .playlists
            .iter()
            .map(|list| {
                // A list response carries no tracks; fall back to the loaded
                // count only when the server did not report one.
                let count = if list.count > 0 {
                    list.count
                } else {
                    list.tracks.len() as u64
                };
                (
                    list.name.clone(),
                    format!("{} · {} 曲", list.creator, count),
                )
            })
            .collect(),
        OnlineTab::Albums => state
            .online
            .albums
            .iter()
            .map(|album| {
                (
                    album.name.clone(),
                    format!("{} · {} 曲", album.artist, album.tracks.len()),
                )
            })
            .collect(),
        OnlineTab::Account => Vec::new(),
    };
    if rows.is_empty() {
        let hint = match state.online.tab {
            OnlineTab::Playlists if !state.online.account.logged_in => {
                "登录后可获取账号歌单 · U 打开账号页"
            }
            OnlineTab::Playlists => "账号还没有歌单 · 按 r 重新获取",
            _ => "暂无数据 · 按 r 刷新或 s 搜索",
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, theme.dim_style()))),
            inner,
        );
        return;
    }
    let visible = usize::from(inner.height);
    let selection = state.online.selection.min(rows.len() - 1);
    let offset = scroll_window(0, selection, visible, rows.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, (name, meta)) in rows.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let room = usize::from(inner.width.saturating_sub(20));
        lines.push(
            Line::from(vec![
                Span::styled(
                    text::truncate(name, room),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
                Span::styled(format!("  {meta}"), theme.dim_style()),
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

fn render_detail(
    frame: &mut Frame,
    area: Rect,
    state: &AppState,
    detail: &crate::state::OnlineDetail,
) {
    let theme = state.theme;
    let inner = pane(frame, area, "详情", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (head, rest) = vsplit(inner, 3.min(inner.height));
    let lines = vec![
        Line::from(Span::styled(
            text::truncate(&detail.title, usize::from(inner.width)),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            text::truncate(&detail.subtitle, usize::from(inner.width)),
            Style::default().fg(theme.fg),
        )),
        Line::from(Span::styled(
            text::truncate(&detail.description, usize::from(inner.width)),
            theme.dim_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), head);
    if rest.height == 0 {
        return;
    }
    if detail.tracks.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled("暂无歌曲", theme.dim_style())))
                .alignment(ratatui::layout::Alignment::Center),
            rest,
        );
        return;
    }
    // Use the same table as the 我喜欢 screen. Keep both metadata columns on
    // ordinary terminal widths instead of dropping the album when the detail
    // pane is narrower than a full library list.
    let cols = if rest.width >= 30 {
        track_list::Columns::default()
    } else {
        track_list::Columns::minimal()
    };
    let header_area = Rect {
        height: 1.min(rest.height),
        ..rest
    };
    frame.render_widget(
        Paragraph::new(track_list::header(
            rest.width,
            &cols,
            SortKey::Title,
            false,
            &theme,
        )),
        header_area,
    );
    let rows = Rect {
        y: rest.y.saturating_add(1),
        height: rest.height.saturating_sub(1),
        ..rest
    };
    if rows.height == 0 {
        return;
    }
    let visible = usize::from(rows.height);
    let selection = clamp_index(detail.selection, detail.tracks.len());
    let offset = scroll_window(detail.offset, selection, visible, detail.tracks.len());
    let playing_remote = state
        .now
        .track
        .as_ref()
        .filter(|track| track.source == mm_core::SourceKind::Remote)
        .and_then(|track| track.remote_id.as_deref());
    for (index, remote) in detail.tracks.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let track = Track {
            source: mm_core::SourceKind::Remote,
            remote_id: Some(remote.id.clone()),
            title: remote.title.clone(),
            artist: remote.artist.clone(),
            album: remote.album.clone(),
            duration_ms: remote.duration_ms,
            ..Track::default()
        };
        let line = track_list::row(
            index + 1,
            &track,
            rows.width,
            &cols,
            &theme,
            playing_remote == Some(remote.id.as_str()),
            selected,
        );
        let rect = Rect {
            y: rows.y + (index - offset) as u16,
            height: 1,
            ..rows
        };
        frame.render_widget(
            Paragraph::new(line).style(if selected {
                theme.row_style(true)
            } else {
                theme.base()
            }),
            rect,
        );
    }
}

fn render_account(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let inner = pane(frame, area, "账号", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let account = &state.online.account;
    let rows = vec![
        ("服务", state.provider_name.clone()),
        (
            "状态",
            if account.logged_in {
                "已登录".to_string()
            } else {
                "未登录".to_string()
            },
        ),
        (
            "昵称",
            account.nickname.clone().unwrap_or_else(|| "—".to_string()),
        ),
        (
            "会员",
            if account.vip {
                "是".to_string()
            } else {
                "否".to_string()
            },
        ),
    ];
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, value) in rows {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled(format!("{label:<8}"), theme.dim_style()),
            Span::styled(value, Style::default().fg(theme.fg)),
        ]));
    }
    lines.push(Line::from(Span::styled(
        "登录状态由 mm-app 通过 MusicProvider 维护",
        theme.dim_style(),
    )));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]

    use super::*;
    use crate::state::{DetailKind, OnlineDetail, Screen};
    use mm_core::RemoteTrack;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn playlist_detail() -> OnlineDetail {
        let mut detail = OnlineDetail::new(DetailKind::Playlist, "华语精选", "System114514 · 2 首");
        detail.tracks = vec![
            RemoteTrack {
                id: "hash-1".to_string(),
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                album: "叶惠美".to_string(),
                duration_ms: 269_000,
                ..RemoteTrack::default()
            },
            RemoteTrack {
                id: "hash-2".to_string(),
                title: "富士山下".to_string(),
                artist: "陈奕迅".to_string(),
                album: "What's Going On...?".to_string(),
                duration_ms: 259_000,
                ..RemoteTrack::default()
            },
        ];
        detail
    }

    fn draw(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| crate::render(frame, state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                let symbol = buffer[(x, y)].symbol();
                if symbol != " " {
                    out.push_str(symbol);
                }
            }
        }
        out
    }

    #[test]
    fn playlist_detail_uses_the_track_table_with_artist_and_album() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.screen = Screen::Online;
        state.online.tab = OnlineTab::Playlists;
        state.online.detail = Some(playlist_detail());

        for (width, height) in [(120u16, 40u16), (160, 48)] {
            let text = draw(&mut state, width, height);
            for expected in ["艺术家", "专辑", "周杰伦", "叶惠美", "陈奕迅"] {
                assert!(
                    text.contains(expected),
                    "missing {expected} at {width}x{height}"
                );
            }
        }
    }
}
