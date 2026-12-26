//! Bottom status and transport bar.

use mm_core::NowPlaying;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::AppState;
use crate::theme::{StatusKind, Theme};
use crate::widgets::text;

/// Build the state glyph and label shown for the transport.
pub fn state_label(now: &NowPlaying) -> (&'static str, &'static str) {
    match now.state {
        mm_core::PlaybackState::Playing => ("▶", "播放中"),
        mm_core::PlaybackState::Paused => ("⏸", "已暂停"),
        mm_core::PlaybackState::Buffering => ("◌", "缓冲中"),
        mm_core::PlaybackState::Stopped => ("■", "已停止"),
    }
}

/// The transport row's text pieces: glyph, title, state label, volume readout.
fn transport_parts(now: &NowPlaying) -> (String, String, String, String) {
    let (glyph, label) = state_label(now);
    let title = now
        .track
        .as_ref()
        .map(|t| format!("{} — {}", t.title, t.artist))
        .unwrap_or_else(|| "没有正在播放的曲目".to_string());
    let volume = format!(
        "{} {:>3}%",
        if now.muted { "🔇" } else { "🔊" },
        (now.volume.clamp(0.0, 1.0) * 100.0).round() as u32
    );
    (
        glyph.to_string(),
        text::truncate(&title, 48),
        label.to_string(),
        volume,
    )
}

/// The two rows of the bar: info row on top, transport row below.
pub fn rows(area: Rect) -> (Rect, Rect) {
    let rows = crate::widgets::split_v(area, &[1, 1]);
    (
        rows.first().copied().unwrap_or(area),
        rows.get(1).copied().unwrap_or(area),
    )
}

/// Clickable regions of the status bar.
///
/// The geometry is derived from the same strings [`transport_line`] paints, so a
/// click on the volume readout never lands on the transport and vice versa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hits {
    /// The info row: screen name, device, quality, hints.
    pub status: Rect,
    /// Transport glyph, title and state label on the transport row.
    pub transport: Rect,
    /// The volume readout on the transport row.
    pub volume: Rect,
}

/// Split the bar into its three clickable regions.
pub fn hits(area: Rect, now: &NowPlaying) -> Hits {
    let (status, row) = rows(area);
    let (glyph, title, label, volume) = transport_parts(now);
    let prefix = text::width(&format!(" {glyph} "))
        + text::width(&title)
        + text::width(&format!("  {label} "));
    let prefix = (prefix as u16).min(row.width);
    let transport = Rect::new(row.x, row.y, prefix, row.height.min(1));
    let volume_x = row.x.saturating_add(prefix);
    let volume_width = (text::width(&volume) as u16).min(row.right().saturating_sub(volume_x));
    let volume = Rect::new(volume_x, row.y, volume_width, row.height.min(1));
    Hits {
        status,
        transport,
        volume,
    }
}

/// Left hand transport section: state, title, volume, modes.
pub fn transport_line(
    now: &NowPlaying,
    theme: &Theme,
    speed: f32,
    repeat: mm_core::RepeatMode,
    shuffle: bool,
) -> Line<'static> {
    let (glyph, title, label, volume) = transport_parts(now);
    let mut spans = vec![
        Span::styled(
            format!(" {glyph} "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(title, Style::default().fg(theme.fg)),
        Span::styled(format!("  {label} "), theme.dim_style()),
        Span::styled(volume, theme.dim_style()),
        Span::styled(format!("  {} ", repeat.glyph()), theme.dim_style()),
        Span::styled(
            if shuffle { "⤨" } else { "→" }.to_string(),
            if shuffle {
                Style::default().fg(theme.accent)
            } else {
                theme.dim_style()
            },
        ),
        Span::styled(format!("  {speed:.2}x"), theme.dim_style()),
    ];
    if spans.len() > 9 {
        spans.truncate(9);
    }
    Line::from(spans)
}

/// Compact DLNA cast indicator for the status line, when a cast session is active.
pub fn cast_status_label(state: &AppState) -> Option<String> {
    use crate::state::CastUiPhase;
    let name = state.cast.device_name.as_deref()?;
    match state.cast.phase {
        CastUiPhase::Playing | CastUiPhase::Paused | CastUiPhase::Connecting => {
            let short = text::truncate(name, 14);
            let glyph = match state.cast.phase {
                CastUiPhase::Paused => "⏸",
                CastUiPhase::Connecting => "…",
                _ => "▶",
            };
            Some(format!("投放{glyph}{short}"))
        }
        _ => None,
    }
}

/// Draw the two row status bar: info row then transport row.
pub fn render(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let (info_area, transport_area) = rows(area);

    let eq = if state.eq.settings.enabled {
        "EQ 开"
    } else {
        "EQ 关"
    };
    let device = state.device.as_deref().unwrap_or("默认设备");
    let mut info = vec![
        Span::styled(
            format!(" {} ", state.screen.title()),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("│ {} │ {} ", eq, device), theme.dim_style()),
    ];
    if let Some(quality) = state.stream_quality.as_deref() {
        info.push(Span::styled(
            format!("│ {quality} "),
            Style::default().fg(theme.success),
        ));
    }
    if let Some(cast_label) = cast_status_label(state) {
        info.push(Span::styled(
            format!("│ {cast_label} "),
            Style::default().fg(theme.accent),
        ));
    }
    if let Some(sleep) = state.sleep_label() {
        info.push(Span::styled(
            format!("│ {sleep} "),
            Style::default().fg(theme.warning),
        ));
    }
    if state.config.playback.stop_after_queue {
        info.push(Span::styled("│ 队列结束即停 ", theme.dim_style()));
    }
    if state.config.playback.sleep_stop_after_current {
        info.push(Span::styled("│ 本首结束后停止 ", theme.dim_style()));
    }
    if let Some(scan) = &state.scan
        && scan.is_busy()
    {
        info.push(Span::styled(
            format!("│ 扫描 {}% ", scan.percent()),
            Style::default().fg(theme.warning),
        ));
    }
    if state.provider_name.is_empty() {
        info.push(Span::styled("│ 离线 ", theme.dim_style()));
    } else {
        info.push(Span::styled(
            format!("│ {} ", state.provider_name),
            theme.dim_style(),
        ));
    }
    info.push(Span::styled(
        format!("│ {}", text::truncate(&state.status, 40)),
        theme.dim_style(),
    ));
    if area.width > 100 && state.show_hints {
        info.push(Span::styled(
            "│ ? 帮助  空格 播放  / 搜索  滚轮 音量  q 退出 ",
            theme.dim_style(),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(info)).style(theme.status_style(StatusKind::Info)),
        info_area,
    );
    frame.render_widget(
        Paragraph::new(transport_line(
            &state.now,
            theme,
            state.now.speed,
            state.repeat,
            state.shuffle,
        ))
        .style(theme.status_style(StatusKind::Info)),
        transport_area,
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use crate::state::AppState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn paint(state: &AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|c| c.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn state_labels_cover_every_state() {
        for state in [
            mm_core::PlaybackState::Playing,
            mm_core::PlaybackState::Paused,
            mm_core::PlaybackState::Buffering,
            mm_core::PlaybackState::Stopped,
        ] {
            let mut now = NowPlaying::default();
            now.state = state;
            let (glyph, label) = state_label(&now);
            assert!(!glyph.is_empty());
            assert!(!label.is_empty());
        }
    }

    #[test]
    fn status_bar_renders_volume_and_device() {
        let mut app = AppState::demo();
        app.now.volume = 0.42;
        app.device = Some("扬声器".to_string());
        let text = paint(&app, 120, 2);
        assert!(text.contains("42%"));
        assert!(text.contains("扬声器"));
        assert!(text.contains("EQ开") || text.contains("EQ关"));
    }

    #[test]
    fn status_bar_shows_sleep_timer_and_stop_after_queue() {
        let mut app = AppState::demo();
        app.sleep_deadline_ms = Some(crate::state::now_ms() + 120_000);
        app.set_stop_after_queue(true);
        app.config.playback.sleep_stop_after_current = true;
        let text = paint(&app, 200, 2);
        assert!(text.contains("睡眠2m"), "missing sleep timer: {text}");
        assert!(
            text.contains("队列结束即停"),
            "missing stop-after-queue: {text}"
        );
        assert!(
            text.contains("本首结束后停止"),
            "missing stop-after-current indicator: {text}"
        );
    }

    #[test]
    fn hits_sit_inside_the_transport_row_and_do_not_overlap() {
        let mut app = AppState::demo();
        app.now.volume = 0.42;
        let area = Rect::new(0, 10, 120, 2);
        let hits = hits(area, &app.now);
        assert_eq!(hits.status.y, 10);
        assert_eq!(hits.transport.y, 11);
        assert_eq!(hits.volume.y, 11);
        assert_eq!(hits.transport.right(), hits.volume.x);
        assert!(hits.volume.width >= 4, "volume readout should be clickable");
        // The readout starts right after the title and state label.
        assert!(hits.volume.x > hits.transport.x);
        assert!(hits.volume.right() <= area.right());
    }

    #[test]
    fn hints_mention_the_wheel() {
        let mut app = AppState::demo();
        app.show_hints = true;
        let text = paint(&app, 160, 2);
        assert!(
            text.contains("滚轮"),
            "footer should document wheel: {text}"
        );
    }
}
