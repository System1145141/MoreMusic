//! Online screen: ranks, playlists, recommendations, daily, FM, artists,
//! albums, account and detail panes.

use mm_core::{SortKey, Track};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{
    AppState, DetailFocus, DetailKind, OnlineDetail, OnlineTab, PurchasedKind, RecommendKind,
    clamp_index, online_strip_tabs, scroll_window,
};
use crate::widgets::{self, text, track_list};

use super::{hsplit, pane, vsplit, vsplit_bottom};

/// Split the online body into its list and detail panes using the saved drag
/// position. Both the renderer and the mouse hit map call this.
pub(crate) fn split_panes(area: Rect, saved: Option<u16>) -> (Rect, Rect) {
    hsplit(area, crate::state::online_split_left(area.width, saved))
}

/// Layout rectangles of the online screen, shared by the renderer and mouse map.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OnlineLayout {
    pub head: Rect,
    pub tabs: Rect,
    pub sub: Option<Rect>,
    pub body: Rect,
    pub foot: Rect,
}

/// Compute the online screen layout for a tab (the secondary strip only exists
/// on the 推荐 tab).
pub(crate) fn layout(area: Rect, tab: OnlineTab) -> OnlineLayout {
    let (head, rest) = vsplit(area, 1);
    let (tabs, rest) = vsplit(rest, 1);
    let has_sub = matches!(tab, OnlineTab::Recommend | OnlineTab::Purchased);
    let (sub, rest) = if has_sub && rest.height > 0 {
        let (sub, rest) = vsplit(rest, 1);
        (Some(sub), rest)
    } else {
        (None, rest)
    };
    let (body, foot) = vsplit_bottom(rest, 1);
    OnlineLayout {
        head,
        tabs,
        sub,
        body,
        foot,
    }
}

/// Draw the online screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let lay = layout(area, state.online.tab);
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
        lay.head,
    );
    let strip_tabs = online_strip_tabs(state.online.tab, lay.tabs.width);
    let titles: Vec<&str> = strip_tabs
        .iter()
        .map(|i| OnlineTab::ALL[*i].title())
        .collect();
    let active = strip_tabs
        .iter()
        .position(|i| OnlineTab::ALL[*i] == state.online.tab)
        .unwrap_or(0);
    let _ = widgets::tabs::render(frame, lay.tabs, &titles, active, &theme);
    if let Some(sub) = lay.sub {
        if state.online.tab == OnlineTab::Purchased {
            let subtitles = [PurchasedKind::Songs.title(), PurchasedKind::Albums.title()];
            let sub_active = match state.online.purchased_kind {
                PurchasedKind::Songs => 0,
                PurchasedKind::Albums => 1,
            };
            let _ = widgets::tabs::render(frame, sub, &subtitles, sub_active, &theme);
        } else {
            let subtitles = [
                RecommendKind::Playlists.title(),
                RecommendKind::Songs.title(),
            ];
            let sub_active = match state.online.recommend_kind {
                RecommendKind::Playlists => 0,
                RecommendKind::Songs => 1,
            };
            let _ = widgets::tabs::render(frame, sub, &subtitles, sub_active, &theme);
        }
    }
    if let Some(detail) = state.online.detail.as_ref() {
        let (list_area, detail_area) = split_panes(lay.body, state.online.split_left);
        render_tab(frame, list_area, state);
        render_detail(frame, detail_area, state, detail);
    } else {
        render_tab(frame, lay.body, state);
    }
    let has_track = context_track(state).is_some();
    let mut hints = vec![
        widgets::Hint {
            key: "Tab",
            label: "切换",
        },
        widgets::Hint {
            key: "Enter",
            label: "打开/播放",
        },
    ];
    if state.online.tab == OnlineTab::Recommend && state.online.detail.is_none() {
        hints.push(widgets::Hint {
            key: "w",
            label: "歌单/歌曲",
        });
    }
    if state.online.tab == OnlineTab::Purchased && state.online.detail.is_none() {
        hints.push(widgets::Hint {
            key: "w",
            label: "单曲/专辑",
        });
    }
    if matches!(
        state.online.tab,
        OnlineTab::Cloud | OnlineTab::Purchased | OnlineTab::FreeListen
    ) && state.online.detail.is_none()
    {
        hints.push(widgets::Hint {
            key: "n/p",
            label: "翻页",
        });
    }
    if has_track {
        hints.extend([
            widgets::Hint {
                key: "e",
                label: "入队",
            },
            widgets::Hint {
                key: "h",
                label: "红心",
            },
            widgets::Hint {
                key: "c",
                label: "评论",
            },
            widgets::Hint {
                key: "v",
                label: "MV",
            },
        ]);
    }
    if state.online.tab == OnlineTab::Fm && state.online.fm.active {
        hints.push(widgets::Hint {
            key: "n",
            label: "下一首",
        });
        hints.push(widgets::Hint {
            key: "x",
            label: "垃圾箱",
        });
    }
    if state.online.tab == OnlineTab::Brush && state.online.brush.active {
        hints.push(widgets::Hint {
            key: "n",
            label: "下一首",
        });
        hints.push(widgets::Hint {
            key: "x",
            label: "跳过",
        });
    }
    hints.push(widgets::Hint {
        key: "r",
        label: "刷新",
    });
    hints.push(widgets::Hint {
        key: "Esc",
        label: "返回",
    });
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), lay.foot);
}

/// Selected track when the current screen context points at a playable online
/// row (shared by render hints and key handling decisions).
pub fn context_track(state: &AppState) -> Option<mm_core::RemoteTrack> {
    if let Some(detail) = state.online.detail.as_ref() {
        if detail.album_focused() {
            return None;
        }
        return detail.selected().cloned();
    }
    if state.online.tab == OnlineTab::Fm && state.online.fm.active {
        return state.online.fm.current.clone();
    }
    if state.online.tab == OnlineTab::Brush && state.online.brush.active {
        return state.online.brush.current.clone();
    }
    state.online.selected_track()
}

fn track_from_remote(remote: &mm_core::RemoteTrack) -> Track {
    Track {
        source: mm_core::SourceKind::Remote,
        remote_id: Some(remote.id.clone()),
        title: remote.title.clone(),
        artist: remote.artist.clone(),
        album: remote.album.clone(),
        duration_ms: remote.duration_ms,
        ..Track::default()
    }
}

fn playing_remote_id(state: &AppState) -> Option<&str> {
    state
        .now
        .track
        .as_ref()
        .filter(|track| track.source == mm_core::SourceKind::Remote)
        .and_then(|track| track.remote_id.as_deref())
}

fn track_row_for(
    state: &AppState,
    index: usize,
    remote: &mm_core::RemoteTrack,
    width: u16,
    selected: bool,
) -> Line<'static> {
    let theme = state.theme;
    let playing = playing_remote_id(state) == Some(remote.id.as_str());
    let meta = format!("{} · {}", remote.artist, text::duration(remote.duration_ms));
    let liked = Some((
        state.online.is_liked(&remote.id),
        state.online.is_like_pending(&remote.id),
    ));
    let _ = index;
    track_list::plain_remote_row(
        &remote.title,
        &meta,
        width,
        &theme,
        selected,
        playing,
        liked,
    )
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
    let title = match state.online.tab {
        OnlineTab::Recommend => {
            format!("推荐 · {}", state.online.recommend_kind.title())
        }
        OnlineTab::Fm if state.online.fm.active => "私人 FM · 播放中".to_string(),
        OnlineTab::Brush if state.online.brush.active => "刷歌 · 推荐流播放中".to_string(),
        OnlineTab::Purchased => format!("已购 · {}", state.online.purchased_kind.title()),
        OnlineTab::Cloud => format!(
            "云盘 · 第 {} 页（{} 首）",
            state.online.cloud_page.max(1),
            state.online.cloud_total
        ),
        OnlineTab::FreeListen => {
            format!("免费听 · 第 {} 页", state.online.free_listen_page.max(1))
        }
        other => other.title().to_string(),
    };
    let inner = pane(frame, area, &title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let visible = usize::from(inner.height);
    let width = inner.width;
    match state.online.tab {
        OnlineTab::Recommend if state.online.recommend_kind == RecommendKind::Songs => {
            render_track_list(frame, inner, state, &state.online.recommend_songs);
            return;
        }
        OnlineTab::Daily => {
            render_track_list(frame, inner, state, &state.online.daily_songs);
            return;
        }
        OnlineTab::Fm => {
            render_fm(frame, inner, state);
            return;
        }
        OnlineTab::Cloud => {
            render_track_list(frame, inner, state, &state.online.cloud_songs);
            return;
        }
        OnlineTab::FreeListen => {
            render_track_list(frame, inner, state, &state.online.free_listen_songs);
            return;
        }
        OnlineTab::Purchased if state.online.purchased_kind == PurchasedKind::Songs => {
            render_track_list(frame, inner, state, &state.online.purchased_songs);
            return;
        }
        OnlineTab::Brush => {
            render_brush(frame, inner, state);
            return;
        }
        _ => {}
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
        OnlineTab::Recommend => state
            .online
            .recommend_playlists
            .iter()
            .map(|list| {
                (
                    list.name.clone(),
                    format!("{} · {} 曲", list.creator, list.count),
                )
            })
            .collect(),
        OnlineTab::Artists => state
            .online
            .artists
            .iter()
            .map(|artist| {
                let mut meta = String::new();
                if artist.song_count > 0 {
                    meta.push_str(&format!("{} 首 · ", artist.song_count));
                }
                if artist.album_count > 0 {
                    meta.push_str(&format!("{} 专辑 · ", artist.album_count));
                }
                meta.push_str(&format!("粉丝 {}", artist.fans_count));
                (artist.name.clone(), meta)
            })
            .collect(),
        OnlineTab::Albums => state
            .online
            .albums
            .iter()
            .map(|album| {
                let mut meta = album.artist.clone();
                if let Some(date) = album.release_date.as_deref() {
                    let day = date.split_whitespace().next().unwrap_or(date);
                    if !day.is_empty() {
                        meta.push_str(&format!(" · {day}"));
                    }
                }
                if album.track_count > 0 {
                    meta.push_str(&format!(" · {} 首", album.track_count));
                }
                (album.name.clone(), meta)
            })
            .collect(),
        OnlineTab::Purchased => state
            .online
            .purchased_albums
            .iter()
            .map(|album| {
                let meta = if album.track_count > 0 {
                    format!("{} · {} 首", album.artist, album.track_count)
                } else {
                    album.artist.clone()
                };
                (album.name.clone(), meta)
            })
            .collect(),
        OnlineTab::Account
        | OnlineTab::Daily
        | OnlineTab::Fm
        | OnlineTab::Cloud
        | OnlineTab::FreeListen
        | OnlineTab::Brush => Vec::new(),
    };
    if rows.is_empty() {
        let hint = empty_hint(state);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, theme.dim_style()))),
            inner,
        );
        return;
    }
    let selection = state.online.selection.min(rows.len() - 1);
    let offset = scroll_window(0, selection, visible, rows.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, (name, meta)) in rows.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let meta_width = text::width(meta).min(usize::from(width) / 2);
        let room = usize::from(width)
            .saturating_sub(meta_width)
            .saturating_sub(2);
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

fn empty_hint(state: &AppState) -> String {
    match state.online.tab {
        OnlineTab::Playlists if !state.online.account.logged_in => {
            "登录后可获取账号歌单 · U 打开账号页".to_string()
        }
        OnlineTab::Playlists => "账号还没有歌单 · 按 r 重新获取".to_string(),
        OnlineTab::Recommend if state.online.loading => "正在加载推荐…".to_string(),
        OnlineTab::Recommend => "暂无推荐 · 按 r 刷新".to_string(),
        OnlineTab::Daily if state.online.loading => "正在加载每日推荐…".to_string(),
        OnlineTab::Daily => "暂无每日推荐 · 按 r 加载".to_string(),
        OnlineTab::Artists if state.online.loading => "正在加载歌手列表…".to_string(),
        OnlineTab::Artists => "暂无歌手 · 按 r 加载".to_string(),
        OnlineTab::Albums if state.online.loading => "正在加载推荐专辑…".to_string(),
        OnlineTab::Albums => "暂无专辑 · 按 r 加载".to_string(),
        OnlineTab::Fm if state.online.loading => "正在获取 FM 歌曲…".to_string(),
        OnlineTab::Fm if !state.online.fm.active => {
            "私人 FM 未开始 · 按 r 或 Enter 开始（独立播放来源）".to_string()
        }
        OnlineTab::Cloud if state.online.loading => "正在加载云盘歌曲…".to_string(),
        OnlineTab::Cloud if !state.online.account.logged_in => {
            "云盘需要登录酷狗账号 · 按 U 打开账号页登录或导入 token".to_string()
        }
        OnlineTab::Cloud => "云盘列表为空 · 按 r 重新获取".to_string(),
        OnlineTab::Purchased if state.online.loading => "正在加载已购内容…".to_string(),
        OnlineTab::Purchased if !state.online.account.logged_in => {
            "已购歌曲/专辑需要登录 · 按 U 打开账号页".to_string()
        }
        OnlineTab::Purchased => "已购列表为空 · 按 w 切换单曲/专辑，r 刷新".to_string(),
        OnlineTab::FreeListen if state.online.loading => "正在加载免费听推荐…".to_string(),
        OnlineTab::FreeListen => "暂无免费听推荐 · 按 r 加载".to_string(),
        OnlineTab::Brush if state.online.loading => "正在获取刷歌推荐…".to_string(),
        OnlineTab::Brush if !state.online.brush.active => {
            "刷歌（首页推荐流）未开始 · 按 Enter 或 r 开始（独立来源，不污染普通队列）".to_string()
        }
        _ => "暂无数据 · 按 r 刷新或 s 搜索".to_string(),
    }
}

fn render_track_list(
    frame: &mut Frame,
    inner: Rect,
    state: &AppState,
    tracks: &[mm_core::RemoteTrack],
) {
    let theme = state.theme;
    if tracks.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                empty_hint(state),
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    }
    let visible = usize::from(inner.height);
    let selection = state.online.selection.min(tracks.len() - 1);
    let offset = scroll_window(0, selection, visible, tracks.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, remote) in tracks.iter().enumerate().skip(offset).take(visible) {
        lines.push(track_row_for(
            state,
            index,
            remote,
            inner.width,
            index == selection,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_fm(frame: &mut Frame, inner: Rect, state: &AppState) {
    let theme = state.theme;
    if let Some(message) = state.online.fm.message.as_deref()
        && state.online.fm.current.is_none()
        && !message.is_empty()
    {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, theme.dim_style()))),
            inner,
        );
        return;
    }
    let Some(current) = state.online.fm.current.as_ref() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                empty_hint(state),
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    };
    let mut lines = vec![track_row_for(state, 0, current, inner.width, true)];
    if let Some(message) = state.online.fm.message.as_deref()
        && !message.is_empty()
        && inner.height > 1
    {
        lines.push(Line::from(Span::styled(
            text::truncate(message, usize::from(inner.width)),
            theme.dim_style(),
        )));
    }
    lines.push(Line::from(Span::styled(
        "n 下一首 · x 不喜欢(垃圾箱) · h 喜欢 · Esc 退出 FM 回原队列",
        theme.dim_style(),
    )));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_brush(frame: &mut Frame, inner: Rect, state: &AppState) {
    let theme = state.theme;
    if let Some(message) = state.online.brush.message.as_deref()
        && state.online.brush.current.is_none()
        && !message.is_empty()
    {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(message, theme.dim_style()))),
            inner,
        );
        return;
    }
    let Some(current) = state.online.brush.current.as_ref() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                empty_hint(state),
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    };
    let mut lines = vec![track_row_for(state, 0, current, inner.width, true)];
    if let Some(message) = state.online.brush.message.as_deref()
        && !message.is_empty()
        && inner.height > 1
    {
        lines.push(Line::from(Span::styled(
            text::truncate(message, usize::from(inner.width)),
            theme.dim_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_detail(frame: &mut Frame, area: Rect, state: &AppState, detail: &OnlineDetail) {
    let theme = state.theme;
    let title = match detail.kind {
        DetailKind::Artist => format!("歌手 · {}", detail.title),
        DetailKind::Album => format!("专辑 · {}", detail.title),
        DetailKind::Playlist => format!("歌单 · {}", detail.title),
        DetailKind::Rank => format!("榜单 · {}", detail.title),
        DetailKind::Search => "详情".to_string(),
    };
    let inner = pane(frame, area, &title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (head, rest) = vsplit(inner, 3.min(inner.height));
    let description = if detail.kind == DetailKind::Artist && !detail.albums.is_empty() {
        let (current, other) = match detail.focus {
            DetailFocus::Tracks => ("热门歌曲", "专辑列表"),
            DetailFocus::Albums => ("专辑列表", "热门歌曲"),
        };
        format!("{} · Tab 切换: {current}/{other}", detail.description)
    } else {
        detail.description.clone()
    };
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
            text::truncate(&description, usize::from(inner.width)),
            theme.dim_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), head);
    if rest.height == 0 {
        return;
    }
    let albums_focus = detail.album_focused();
    if albums_focus {
        render_artist_albums(frame, rest, state, detail);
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
    let cols = if rest.width >= 30 {
        track_list::Columns::default()
    } else {
        track_list::Columns::minimal()
    };
    let header_area = Rect {
        height: 1.min(rest.height),
        ..rest
    };
    let header_title = if detail.kind == DetailKind::Artist && !detail.albums.is_empty() {
        "热门歌曲"
    } else {
        "曲目"
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {header_title}"),
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ))),
        header_area,
    );
    // Draw the proper column header on the same row when space allows; the
    // online table stays compatible with the library table geometry below it.
    if rest.width >= 34 {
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
    }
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
    let playing_remote = playing_remote_id(state);
    for (index, remote) in detail.tracks.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let track = track_from_remote(remote);
        let line = track_list::online_row(
            index + 1,
            &track,
            rows.width,
            &cols,
            &theme,
            playing_remote == Some(remote.id.as_str()),
            selected,
            state.online.is_liked(&remote.id),
            state.online.is_like_pending(&remote.id),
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

fn render_artist_albums(frame: &mut Frame, rest: Rect, state: &AppState, detail: &OnlineDetail) {
    let theme = state.theme;
    let header_area = Rect {
        height: 1.min(rest.height),
        ..rest
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            " 专辑列表 · Tab 返回热门歌曲 · Enter 打开专辑",
            Style::default().fg(theme.dim).add_modifier(Modifier::BOLD),
        ))),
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
    let selection = clamp_index(detail.album_selection, detail.albums.len());
    let offset = scroll_window(detail.album_offset, selection, visible, detail.albums.len());
    let mut lines = Vec::new();
    for (index, album) in detail.albums.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let meta = match album.release_date.as_deref() {
            Some(date) if !date.is_empty() => {
                format!(
                    "  {} · {}",
                    album.artist,
                    date.split_whitespace().next().unwrap_or(date)
                )
            }
            _ => format!("  {}", album.artist),
        };
        let meta_width = text::width(&meta).min(usize::from(rows.width) / 2);
        let room = usize::from(rows.width)
            .saturating_sub(meta_width)
            .saturating_sub(1);
        lines.push(
            Line::from(vec![
                Span::styled(
                    text::pad_right(&text::truncate(&album.name, room), room),
                    Style::default().fg(if selected {
                        theme.highlight_fg
                    } else {
                        theme.fg
                    }),
                ),
                Span::styled(meta, theme.dim_style()),
            ])
            .style(if selected {
                theme.row_style(true)
            } else {
                Style::default()
            }),
        );
    }
    frame.render_widget(Paragraph::new(lines), rows);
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
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Playlists;
        state.online.detail = Some(playlist_detail());

        for (width, height) in [(120u16, 40u16), (160, 48)] {
            let text = draw(&mut state, width, height);
            for expected in ["艺术家", "专辑", "周杰伦", "叶惠美", "陈奕迅"] {
                assert!(
                    text.contains(expected),
                    "missing {expected} at {width}x{height}: {text}"
                );
            }
        }
    }

    #[test]
    fn online_tabs_fit_at_80x24_with_sidebar_and_all_sections_visible() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.navigate(Screen::Online);
        let text = draw(&mut state, 80, 24);
        for expected in ["排行榜", "我的歌单", "推荐"] {
            assert!(text.contains(expected), "missing tab {expected}: {text}");
        }
        assert!(!crate::online_strip_tabs(OnlineTab::Brush, 50).is_empty());
        for tab in OnlineTab::ALL {
            state.online.tab = tab;
            let rendered = draw(&mut state, 80, 24);
            assert!(rendered.contains(tab.title().replace(' ', "").as_str()));
        }
    }

    #[test]
    fn recommend_tab_renders_sub_tabs_and_toggles_to_songs() {
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Recommend;
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("推荐歌单"));
        assert!(text.contains("推荐歌曲"));
        state.online.recommend_kind = RecommendKind::Songs;
        state.online.recommend_songs = vec![RemoteTrack {
            id: "t1".to_string(),
            title: "新歌".to_string(),
            artist: "歌手".to_string(),
            duration_ms: 90_000,
            ..RemoteTrack::default()
        }];
        state.online.liked_ids.insert("t1".to_string());
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("新歌"));
        assert!(text.contains('♥'));
    }

    #[test]
    fn artist_detail_renders_albums_focus_and_heart_markers() {
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        let mut detail = OnlineDetail::new(DetailKind::Artist, "周杰伦", "1904 首 · 49 专辑");
        detail.description = "华语流行".to_string();
        detail.tracks = vec![RemoteTrack {
            id: "track-1".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            album: "叶惠美".to_string(),
            duration_ms: 269_000,
            ..RemoteTrack::default()
        }];
        detail.albums = vec![mm_core::AlbumSummary {
            id: "960399".to_string(),
            name: "魔杰座".to_string(),
            artist: "周杰伦".to_string(),
            release_date: Some("2008-10-15".to_string()),
            ..mm_core::AlbumSummary::default()
        }];
        detail.kind = DetailKind::Artist;
        detail.selection = 0;
        state.online.detail = Some(detail);
        state.online.liked_ids.insert("track-1".to_string());
        let text = draw(&mut state, 120, 36);
        assert!(text.contains("晴天"));
        assert!(text.contains('♥'));
        let detail = state.online.detail.as_mut().expect("detail");
        detail.toggle_focus();
        let text = draw(&mut state, 120, 36);
        assert!(text.contains("魔杰座"));
        assert!(text.contains("专辑列表"));
    }

    #[test]
    fn fm_tab_shows_idle_hint_and_current_track_without_touching_queue() {
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Fm;
        let idle = draw(&mut state, 80, 24);
        assert!(idle.contains("私人FM未开始"), "{idle}");
        state.online.fm.active = true;
        state.online.fm.current = Some(RemoteTrack {
            id: "fm-1".to_string(),
            title: "FM 当前曲".to_string(),
            artist: "电台".to_string(),
            duration_ms: 200_000,
            ..RemoteTrack::default()
        });
        let playing = draw(&mut state, 80, 24);
        assert!(playing.contains("FM当前曲"), "{playing}");
        assert!(playing.contains("垃圾箱"));
    }
}
