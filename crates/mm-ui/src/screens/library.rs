//! Library screen: seven tabs with a details pane.

use mm_core::Track;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, LibraryTab, Screen, clamp_index, scroll_window};
use crate::widgets::{self, text, track_list};

use super::{hsplit_pct, pane};

/// Draw the library screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let body = if state.screen == Screen::Library {
        let titles: Vec<&str> = LibraryTab::LOCAL.iter().map(|tab| tab.title()).collect();
        let active = LibraryTab::LOCAL
            .iter()
            .position(|tab| *tab == state.library.local_tab)
            .unwrap_or(0);
        widgets::tabs::render(frame, area, &titles, active, &theme)
    } else {
        area
    };
    if body.width == 0 || body.height == 0 {
        return;
    }
    let tab = state.library.tab;
    match tab {
        LibraryTab::Tracks => render_tracks(frame, body, state),
        LibraryTab::Favorites | LibraryTab::History => render_collection(frame, body, state, tab),
        LibraryTab::Playlists if state.library.playlist_open.is_some() => {
            render_playlist_open(frame, body, state)
        }
        _ => render_grouped(frame, body, state),
    }
}

/// The tracks of one open local playlist, with the same table + detail layout
/// as favourites and history.
fn render_playlist_open(frame: &mut Frame, area: Rect, state: &mut AppState) {
    let theme = state.theme;
    let (list_area, detail_area) = if area.width >= 108 {
        let (left, right) = hsplit_pct(area, 70);
        (left, Some(right))
    } else {
        (area, None)
    };
    let Some(open) = state.library.playlist_open.as_ref() else {
        return;
    };
    let cols = track_list::Columns::for_width(list_area.width);
    let playing = state.now.track.as_ref().map(|track| track.id.0);
    let title = format!("{} ({})", open.name, open.tracks.len());
    let offset = track_list::render_with_empty(
        frame,
        list_area,
        &open.tracks,
        state.library.selection,
        state.library.offset,
        &theme,
        &cols,
        mm_core::SortKey::Title,
        false,
        playing,
        &title,
        true,
        "歌单还没有曲目 · 在曲目上按 p 加入歌单",
    );
    state.library.offset = offset;
    if let Some(detail) = detail_area {
        render_detail(frame, detail, state);
    }
}

/// Favourites and history reuse the track table with their own empty hint.
fn render_collection(frame: &mut Frame, area: Rect, state: &mut AppState, tab: LibraryTab) {
    let theme = state.theme;
    let (list_area, detail_area) = if area.width >= 108 {
        let (left, right) = hsplit_pct(area, 70);
        (left, Some(right))
    } else {
        (area, None)
    };
    let (tracks, title, empty): (&[Track], String, String) = match tab {
        LibraryTab::History => (
            state.library.history.as_slice(),
            format!("历史 ({})", state.library.history.len()),
            "还没有播放记录 · 播放过的歌曲会出现在这里".to_string(),
        ),
        _ => {
            let empty = if state.library.liked_loading {
                "正在加载「我喜欢」歌单…".to_string()
            } else if let Some(message) = state.library.liked_message.as_ref() {
                message.clone()
            } else {
                "「我喜欢」歌单还没有歌曲".to_string()
            };
            (
                state.library.liked_tracks.as_slice(),
                format!("我喜欢 ({})", state.library.liked_tracks.len()),
                empty,
            )
        }
    };
    let cols = track_list::Columns::for_width(list_area.width);
    let playing = state.now.track.as_ref().map(|track| track.id.0);
    let offset = track_list::render_with_empty(
        frame,
        list_area,
        tracks,
        state.library.selection,
        state.library.offset,
        &theme,
        &cols,
        mm_core::SortKey::Title,
        false,
        playing,
        &title,
        true,
        &empty,
    );
    state.library.offset = offset;
    if let Some(detail) = detail_area {
        render_detail(frame, detail, state);
    }
}

fn render_tracks(frame: &mut Frame, area: Rect, state: &mut AppState) {
    let theme = state.theme;
    let (list_area, detail_area) = if area.width >= 108 {
        let (left, right) = hsplit_pct(area, 70);
        (left, Some(right))
    } else {
        (area, None)
    };
    let filtered: Vec<Track>;
    let filtering = !state.library.filter.trim().is_empty();
    let tracks: &[Track] = if filtering {
        filtered = state.library.filtered().cloned().collect();
        &filtered
    } else {
        &state.library.tracks
    };
    let mode = if state.library.unsupported_only {
        " · 仅格式不支持"
    } else {
        ""
    };
    let title = if filtering {
        format!(
            "曲目 · 筛选 {} · {} 命中{mode}",
            state.library.filter.trim(),
            tracks.len()
        )
    } else {
        format!("曲目 ({}){mode}", tracks.len())
    };
    let cols = track_list::Columns::for_width(list_area.width);
    let playing = state.now.track.as_ref().map(|track| track.id.0);
    let rescan = state.key_label_for("rescan");
    let empty_hint = if state.config.library.roots.is_empty() {
        format!("还没有音乐 · 按 {rescan} 添加音乐目录并扫描")
    } else {
        format!("暂无曲目 · 按 {rescan} 重新扫描音乐库")
    };
    let offset = track_list::render_with_empty(
        frame,
        list_area,
        tracks,
        state.library.selection,
        state.library.offset,
        &theme,
        &cols,
        state.library.sort,
        state.library.sort_desc,
        playing,
        &title,
        true,
        &empty_hint,
    );
    state.library.offset = offset;
    if let Some(detail) = detail_area {
        render_detail(frame, detail, state);
    }
}

fn render_detail(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let inner = pane(frame, area, "曲目详情", false, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(track) = state.library.selected_track() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "没有选中的曲目",
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    };
    // Label column is 10 display cells (pad_right counts terminal width, not
    // Rust chars); CJK labels used to overflow by several cells and clip values.
    let room = usize::from(inner.width.saturating_sub(10));
    let stars = format!(
        "{}{}",
        "★".repeat(usize::from(track.rating)),
        "☆".repeat(usize::from(5u8.saturating_sub(track.rating)))
    );
    let quality = match (track.sample_rate, track.bitrate_kbps) {
        (Some(rate), Some(kbps)) => format!("{} Hz · {} kbps", rate, kbps),
        (Some(rate), None) => format!("{} Hz", rate),
        (None, Some(kbps)) => format!("{} kbps", kbps),
        (None, None) => "未知".to_string(),
    };
    let displayed_path = match track.playback_path() {
        Some(path) if track.is_virtual() => {
            let end = track
                .segment_end_ms
                .map(mm_core::format_duration_ms)
                .unwrap_or_else(|| "末尾".to_string());
            format!(
                "{} [CUE {}–{}]",
                path.to_string_lossy(),
                mm_core::format_duration_ms(track.segment_start_ms),
                end
            )
        }
        Some(path) => path.to_string_lossy().to_string(),
        None => "（在线）".to_string(),
    };
    let rows: Vec<(&str, String)> = vec![
        ("标题", text::truncate(&track.title, room)),
        ("艺术家", text::truncate(&track.artist, room)),
        ("专辑", text::truncate(&track.album, room)),
        ("专辑艺术家", text::truncate(&track.album_artist, room)),
        (
            "年份",
            track
                .year
                .map(|y| y.to_string())
                .unwrap_or_else(|| "—".into()),
        ),
        ("流派", track.genre.clone().unwrap_or_else(|| "—".into())),
        ("时长", text::duration(track.duration_ms)),
        ("音质", quality),
        (
            "格式",
            match &track.format {
                Some(format) if mm_core::formats::track_is_unsupported_format(track) => {
                    let reason = mm_core::formats::unsupported_reason(format)
                        .unwrap_or("当前版本不支持解码");
                    format!("{format}（格式不支持：{reason}）")
                }
                Some(format) => format.clone(),
                None if mm_core::formats::track_is_unsupported_format(track) => {
                    "（格式不支持）".to_string()
                }
                None => "—".into(),
            },
        ),
        ("播放次数", track.play_count.to_string()),
        ("评分", stars),
        ("路径", text::truncate(&displayed_path, room)),
    ];
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, value) in rows {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled(text::pad_right(label, 10), theme.dim_style()),
            Span::styled(value, Style::default().fg(theme.fg)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_grouped(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let (title, rows): (&str, Vec<(String, String)>) = match state.library.tab {
        LibraryTab::Albums => (
            "专辑",
            state
                .library
                .albums()
                .into_iter()
                .map(|album| {
                    (
                        format!("{} — {}", album.name, album.artist),
                        format!(
                            "{} 曲 · {}",
                            album.track_count,
                            text::duration(album.duration_ms)
                        ),
                    )
                })
                .collect(),
        ),
        LibraryTab::Artists => (
            "艺术家",
            state
                .library
                .artists()
                .into_iter()
                .map(|artist| {
                    (
                        artist.name,
                        format!("{} 张专辑 · {} 曲", artist.album_count, artist.track_count),
                    )
                })
                .collect(),
        ),
        LibraryTab::Playlists => (
            "播放列表",
            state
                .library
                .playlists
                .iter()
                .map(|list| (list.name.clone(), format!("{} 曲", list.track_count)))
                .collect(),
        ),
        LibraryTab::Folders => (
            "文件夹",
            state
                .library
                .folders()
                .into_iter()
                .map(|folder| (folder.path, format!("{} 曲", folder.track_count)))
                .collect(),
        ),
        LibraryTab::Tracks => ("曲目", Vec::new()),
        LibraryTab::Favorites => ("收藏", Vec::new()),
        LibraryTab::History => ("历史", Vec::new()),
    };
    let inner = pane(frame, area, title, true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let header = Rect::new(inner.x, inner.y, inner.width, 1.min(inner.height));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!("共 {} 项", rows.len()), theme.dim_style()),
            Span::styled("   Enter 打开   Esc 返回", theme.dim_style()),
        ])),
        header,
    );
    let body = Rect::new(
        inner.x,
        inner.y + header.height,
        inner.width,
        inner.height.saturating_sub(header.height),
    );
    if rows.is_empty() || body.height == 0 {
        let rescan = state.key_label_for("rescan");
        let message = if state.config.library.roots.is_empty() {
            format!("还没有音乐 · 按 {rescan} 添加音乐目录并扫描")
        } else {
            format!("暂无内容 · 按 {rescan} 重新扫描音乐库")
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&message, usize::from(body.width)),
                theme.dim_style(),
            ))),
            body,
        );
        return;
    }
    let visible = usize::from(body.height);
    let selection = clamp_index(state.library.selection, rows.len());
    let offset = scroll_window(0, selection, visible, rows.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, (name, meta)) in rows.iter().enumerate().skip(offset).take(visible) {
        let selected = index == selection;
        let room = usize::from(body.width.saturating_sub(20));
        lines.push(
            Line::from(vec![
                Span::styled(
                    text::truncate(name, room),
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
    frame.render_widget(Paragraph::new(lines), body);
}
#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]

    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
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
    fn favorites_tab_lists_liked_playlist_and_empty_hint() {
        let mut state = AppState::demo();
        state.library.tab = LibraryTab::Favorites;
        state.library.liked_tracks = state.library.tracks.iter().take(2).cloned().collect();
        let first = state.library.liked_tracks[0].title.replace(' ', "");
        for (width, height) in [(80u16, 24u16), (160, 48)] {
            let text = draw(&mut state, width, height);
            assert!(
                text.contains("我喜欢"),
                "missing tab title at {width}x{height}"
            );
            assert!(
                text.contains(&first),
                "missing liked track {first} at {width}x{height}"
            );
        }
        state.library.liked_tracks.clear();
        state.library.liked_message = Some("登录酷狗账号后显示「我喜欢」歌单".to_string());
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("登录酷狗账号后显示"));
    }

    #[test]
    fn history_tab_lists_history_and_empty_hint() {
        let mut state = AppState::demo();
        state.library.tab = LibraryTab::History;
        state.library.history = state.library.tracks.iter().rev().take(3).cloned().collect();
        let first = state.library.history[0].title.replace(' ', "");
        for (width, height) in [(80u16, 24u16), (160, 48)] {
            let text = draw(&mut state, width, height);
            assert!(
                text.contains("历史"),
                "missing tab title at {width}x{height}"
            );
            assert!(
                text.contains(&first),
                "missing history entry {first} at {width}x{height}"
            );
        }
        state.library.history.clear();
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("还没有播放记录"));
    }
}
