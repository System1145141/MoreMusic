//! Library screen: seven tabs with a details pane.

use mm_core::Track;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{
    AppState, HistoryPage, LibraryTab, Screen, clamp_index, heatmap_level, scroll_window,
};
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
    } else if state.screen == Screen::History {
        let titles = ["最近播放", "听歌统计"];
        let active = match state.history_page {
            HistoryPage::Recent => 0,
            HistoryPage::Stats => 1,
        };
        widgets::tabs::render(frame, area, &titles, active, &theme)
    } else {
        area
    };
    if body.width == 0 || body.height == 0 {
        return;
    }
    if state.screen == Screen::History {
        match state.history_page {
            HistoryPage::Recent => render_collection(frame, body, state, LibraryTab::History),
            HistoryPage::Stats => render_stats_dashboard(frame, body, state),
        }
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
const CLOCK_BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn heatmap_style(level: u8, theme: &crate::theme::Theme) -> Style {
    match level {
        0 => Style::default().fg(theme.border),
        1 => Style::default().fg(theme.spectrum_low),
        2 => Style::default().fg(theme.accent_alt),
        3 => Style::default().fg(theme.accent),
        _ => Style::default().fg(theme.success),
    }
}

fn render_stats_dashboard(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let stats = &state.listening_stats;
    let w = usize::from(area.width);
    let total_min = stats.total_ms / 60_000;
    let summary = format!(
        " 总实听 {}h{}m · 有效播放 {} 次",
        total_min / 60,
        total_min % 60,
        stats.total_plays
    );
    let mut lines: Vec<Line<'static>> = Vec::new();

    let mut summary_spans = vec![Span::styled(
        text::truncate(&summary, w),
        Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
    )];
    if stats.loading {
        summary_spans.push(Span::styled("  (加载中…)", theme.dim_style()));
    }
    if let Some(message) = stats.message.as_deref() {
        summary_spans.push(Span::styled(
            format!("  · {}", text::truncate(message, w / 2)),
            Style::default().fg(theme.accent_alt),
        ));
    }
    lines.push(Line::from(summary_spans));

    let board = state.stats_board.min(2);
    let board_name = match board {
        0 => "常听曲目",
        1 => "常听歌手",
        _ => "常听专辑",
    };
    let range_label = if state.stats_all_time {
        "全部时间"
    } else {
        "近 7 天"
    };
    let board_title = format!(" {board_name} · {range_label}");
    let board_hint = "b 换榜  ←/→ 范围";
    let hint_room = w.saturating_sub(text::width(&board_title) + 2);
    let mut board_spans = vec![Span::styled(
        board_title.clone(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if hint_room >= text::width(board_hint) {
        let gap = w.saturating_sub(text::width(&board_title) + text::width(board_hint));
        board_spans.push(Span::raw(" ".repeat(gap)));
        board_spans.push(Span::styled(board_hint, theme.dim_style()));
    }
    lines.push(Line::from(board_spans));

    let rows = stats.board_rows(board, state.stats_all_time);
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "   暂无该范围的听歌数据",
            theme.dim_style(),
        )));
    } else {
        for (index, row) in rows.iter().take(5).enumerate() {
            let tail = format!(" {} · {}次", text::duration(row.played_ms), row.plays);
            let tail_w = text::width(&tail);
            let name = match board {
                0 if !row.artist.is_empty() => {
                    format!("{}. {} — {}", index + 1, row.title, row.artist)
                }
                2 if !row.artist.is_empty() => {
                    format!("{}. {} — {}", index + 1, row.title, row.artist)
                }
                _ => format!("{}. {}", index + 1, row.title),
            };
            let room = w.saturating_sub(tail_w + 3).max(1);
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {}", text::truncate(&name, room)),
                    Style::default().fg(theme.fg),
                ),
                Span::styled(tail, Style::default().fg(theme.success)),
            ]));
        }
        for _ in rows.len().min(5)..5 {
            lines.push(Line::default());
        }
    }

    let max_day_ms = stats
        .heatmap_35d
        .iter()
        .map(|d| d.played_ms)
        .max()
        .unwrap_or(0);
    let first_day = stats
        .heatmap_35d
        .first()
        .map(|d| d.day.as_str())
        .unwrap_or("—");
    let last_day = stats
        .heatmap_35d
        .last()
        .map(|d| d.day.as_str())
        .unwrap_or("—");
    lines.push(Line::from(vec![
        Span::styled(" 近 35 天活跃 ", Style::default().fg(theme.accent)),
        Span::styled(format!("{first_day} ~ {last_day}"), theme.dim_style()),
        Span::styled("  少→多", theme.dim_style()),
    ]));
    let weekdays = ["一", "二", "三", "四", "五", "六", "日"];
    let mut weekday_spans = vec![Span::raw(" ")];
    for label in weekdays {
        weekday_spans.push(Span::styled(text::pad_right(label, 3), theme.dim_style()));
    }
    lines.push(Line::from(weekday_spans));

    for row_idx in 0..5 {
        let mut spans = vec![Span::raw(" ")];
        for col_idx in 0..7 {
            let idx = row_idx * 7 + col_idx;
            let ms = stats.heatmap_35d.get(idx).map_or(0, |d| d.played_ms);
            let level = heatmap_level(ms, max_day_ms);
            spans.push(Span::styled("██", heatmap_style(level, &theme)));
            spans.push(Span::raw(" "));
        }
        if row_idx == 0 {
            spans.push(Span::styled(
                format!("  {}", text::truncate(last_day, w.saturating_sub(30))),
                theme.dim_style(),
            ));
        }
        lines.push(Line::from(spans));
    }

    let max_hour = stats.clock_24h.iter().copied().max().unwrap_or(0);
    let peak_hour = stats
        .clock_24h
        .iter()
        .enumerate()
        .max_by_key(|(_, ms)| **ms)
        .map_or(0, |(h, _)| h);
    lines.push(Line::from(vec![
        Span::styled(" 24 小时音乐时钟 ", Style::default().fg(theme.accent)),
        Span::styled(
            format!("高峰 {peak_hour:02}:00 · 单位 小时"),
            theme.dim_style(),
        ),
    ]));
    let mut bar_spans = vec![Span::raw(" ")];
    for hour in 0..24 {
        let ms = stats.clock_24h.get(hour).copied().unwrap_or(0);
        let glyph = if ms == 0 || max_hour == 0 {
            ' '
        } else {
            let level = ms.saturating_mul(8).div_ceil(max_hour).clamp(1, 8) as usize;
            CLOCK_BARS[level - 1]
        };
        bar_spans.push(Span::styled(
            glyph.to_string(),
            Style::default().fg(theme.accent),
        ));
        bar_spans.push(Span::raw(" "));
    }
    lines.push(Line::from(bar_spans));
    let mut label_chars = vec![' '; 50];
    for hour in (0..24).step_by(3) {
        let label = hour.to_string();
        for (offset, ch) in label.chars().enumerate() {
            let pos = 1 + hour * 2 + offset;
            if let Some(slot) = label_chars.get_mut(pos) {
                *slot = ch;
            }
        }
    }
    lines.push(Line::from(Span::styled(
        label_chars.into_iter().collect::<String>(),
        theme.dim_style(),
    )));

    lines.push(Line::from(Span::styled(
        text::truncate(
            " Tab 最近播放 · ←/→ 范围 · b 榜单 · r 刷新 · x 导出文本 · X 导出JSON",
            w,
        ),
        theme.dim_style(),
    )));

    frame.render_widget(Paragraph::new(lines).style(theme.base()), area);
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
