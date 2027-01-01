//! Home screen: greeting, quick actions, recents and library statistics.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, QUICK_ACTIONS, scroll_window};
use crate::widgets::{self, text};

use super::{hsplit_pct, pane, vsplit};

/// Draw the home screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (head, body) = vsplit(area, 2);
    let greeting = if state.home.greeting.is_empty() {
        "欢迎回到 MoreMusic".to_string()
    } else {
        state.home.greeting.clone()
    };
    let now = match state.now.track.as_ref() {
        Some(track) => format!("{} — {}", track.artist, track.title),
        None => "还没有正在播放的曲目".to_string(),
    };
    let head_lines = vec![
        Line::from(vec![
            Span::styled(
                greeting,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("   {now}"), theme.dim_style()),
        ]),
        Line::from(Span::styled(
            "空格 播放/暂停   / 搜索   e 均衡器   1-9 切换页面   Tab 标签   ? 帮助",
            theme.dim_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(head_lines), head);
    if body.width >= 100 {
        let (left, right) = hsplit_pct(body, 62);
        render_main(frame, left, state);
        render_side(frame, right, state);
    } else {
        render_main(frame, body, state);
    }
}

fn render_main(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let (actions, recent) = action_panes(area, state);
    let inner = pane(frame, actions, "快捷操作", false, &theme);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, &(action, label)) in quick_actions(state).iter().enumerate() {
        if index >= usize::from(inner.height) {
            break;
        }
        let label = if action == "rescan" && state.config.library.roots.is_empty() {
            "添加音乐目录"
        } else {
            label
        };
        let key = if action == "scanReport" {
            "F7".to_string()
        } else {
            state.key_label_for(action)
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {key:<8}"),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(label, Style::default().fg(theme.fg)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    render_recent(frame, recent, state);
}

pub(crate) fn quick_actions(state: &AppState) -> &'static [(&'static str, &'static str)] {
    // The last shortcut only appears once there is a report to open.
    let count = QUICK_ACTIONS.len() - usize::from(state.scan_report.is_none());
    &QUICK_ACTIONS[..count]
}

pub(crate) fn action_panes(area: Rect, state: &AppState) -> (Rect, Rect) {
    vsplit(area, quick_actions(state).len() as u16 + 2)
}

fn render_recent(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let inner = pane(frame, area, "最近播放", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.home.recent.is_empty() {
        let key = state.key_label_for("rescan");
        let message = if state.config.library.roots.is_empty() {
            format!("还没有音乐 · 按 {key} 添加音乐目录并扫描")
        } else {
            "还没有播放记录 · 播放过的歌曲会出现在这里".to_string()
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&message, usize::from(inner.width)),
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    }
    let visible = usize::from(inner.height);
    let offset = scroll_window(0, state.home.selection, visible, state.home.recent.len());
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, track) in state
        .home
        .recent
        .iter()
        .enumerate()
        .skip(offset)
        .take(visible)
    {
        let selected = index == state.home.selection;
        let number = format!(" {:>2} ", index + 1);
        let room = usize::from(inner.width.saturating_sub(12));
        let name = text::pad_right(&format!("{} — {}", track.artist, track.title), room);
        lines.push(
            Line::from(vec![
                Span::styled(number, theme.dim_style()),
                Span::styled(name, Style::default().fg(theme.fg)),
                Span::styled(
                    format!(" {:>5}", text::duration(track.duration_ms)),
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

fn render_side(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    let (stats_area, favourites) = vsplit(area, 10.min(area.height));
    let inner = pane(frame, stats_area, "资料库", false, &theme);
    let stats = state.library.stats();
    let device = state
        .device
        .clone()
        .unwrap_or_else(|| "未选择输出设备".to_string());
    let status = if state.status.is_empty() {
        "就绪".to_string()
    } else {
        state.status.clone()
    };
    let rows = vec![
        ("曲目", format!("{}", stats.tracks)),
        ("专辑", format!("{}", stats.albums)),
        ("艺术家", format!("{}", stats.artists)),
        ("总时长", text::duration(stats.playtime_ms)),
        ("服务", state.provider_name.clone()),
        ("主题", theme.name.to_string()),
        (
            "设备",
            text::truncate(&device, usize::from(inner.width.saturating_sub(8))),
        ),
        ("状态", status),
    ];
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (label, value) in rows {
        if lines.len() >= usize::from(inner.height) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled(text::pad_right(label, 8), theme.dim_style()),
            Span::styled(value, Style::default().fg(theme.fg)),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    let inner = pane(frame, favourites, "我的收藏", false, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.home.favourites.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "还没有收藏 · 曲目中按 f 收藏",
                theme.dim_style(),
            ))),
            inner,
        );
        return;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    for track in state.home.favourites.iter().take(usize::from(inner.height)) {
        let room = usize::from(inner.width.saturating_sub(2));
        lines.push(Line::from(vec![
            Span::styled("★ ", Style::default().fg(theme.warning)),
            Span::styled(
                text::truncate(&format!("{} — {}", track.artist, track.title), room),
                Style::default().fg(theme.fg),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), inner);
    let _ = widgets::tabs::GUTTER;
}
