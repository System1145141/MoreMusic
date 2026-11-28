//! Library screen: five tabs with a details pane.

use mm_core::Track;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, LibraryTab, clamp_index, scroll_window};
use crate::widgets::{self, text, track_list};

use super::{hsplit_pct, pane};

/// Draw the library screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let titles: Vec<&str> = LibraryTab::ALL.iter().map(|tab| tab.title()).collect();
    let active = LibraryTab::ALL
        .iter()
        .position(|tab| *tab == state.library.tab)
        .unwrap_or(0);
    let body = widgets::tabs::render(frame, area, &titles, active, &theme);
    if body.width == 0 || body.height == 0 {
        return;
    }
    match state.library.tab {
        LibraryTab::Tracks => render_tracks(frame, body, state),
        _ => render_grouped(frame, body, state),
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
    let title = if filtering {
        format!(
            "曲目 · 筛选 {} · {} 命中",
            state.library.filter.trim(),
            tracks.len()
        )
    } else {
        format!("曲目 ({})", tracks.len())
    };
    let cols = track_list::Columns::for_width(list_area.width);
    let playing = state.now.track.as_ref().map(|track| track.id.0);
    let offset = track_list::render(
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
    let room = usize::from(inner.width.saturating_sub(9));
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
        ("格式", track.format.clone().unwrap_or_else(|| "—".into())),
        ("播放次数", track.play_count.to_string()),
        ("评分", stars),
        (
            "路径",
            text::truncate(
                &track
                    .path
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| "（在线）".to_string()),
                room,
            ),
        ),
    ];
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, value) in rows {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled(format!("{label:<10}"), theme.dim_style()),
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
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "暂无内容 · 按 R 扫描音乐库",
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
