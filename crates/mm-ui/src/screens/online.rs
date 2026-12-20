//! Online screen: ranks, playlists, albums, account and detail panes.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, OnlineTab, scroll_window};
use crate::widgets::{self, text};

use super::{hsplit_pct, pane, vsplit, vsplit_bottom};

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
        let (list_area, detail_area) = hsplit_pct(body, 46);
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
    if rest.height == 0 || detail.tracks.is_empty() {
        return;
    }
    let visible = usize::from(rest.height);
    let selection = detail.selection.min(detail.tracks.len() - 1);
    let offset = scroll_window(detail.offset, selection, visible, detail.tracks.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, remote) in detail.tracks.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let room = usize::from(rest.width.saturating_sub(10));
        lines.push(
            Line::from(vec![
                Span::styled(format!("{:>3} ", index + 1), theme.dim_style()),
                Span::styled(
                    text::truncate(&remote.title, room),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
                Span::styled(
                    format!("  {}", text::duration(remote.duration_ms)),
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
    frame.render_widget(Paragraph::new(lines), rest);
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
