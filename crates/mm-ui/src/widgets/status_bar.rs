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

/// Left hand transport section: state, title, volume, modes.
pub fn transport_line(
    now: &NowPlaying,
    theme: &Theme,
    speed: f32,
    repeat: mm_core::RepeatMode,
    shuffle: bool,
) -> Line<'static> {
    let (glyph, label) = state_label(now);
    let title = now
        .track
        .as_ref()
        .map(|t| format!("{} — {}", t.title, t.artist))
        .unwrap_or_else(|| "没有正在播放的曲目".to_string());
    let mut spans = vec![
        Span::styled(
            format!(" {glyph} "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(text::truncate(&title, 48), Style::default().fg(theme.fg)),
        Span::styled(format!("  {label} "), theme.dim_style()),
        Span::styled(
            format!(
                "{} {:>3}%",
                if now.muted { "🔇" } else { "🔊" },
                (now.volume.clamp(0.0, 1.0) * 100.0).round() as u32
            ),
            theme.dim_style(),
        ),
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

/// Draw the two row status bar: info row then transport row.
pub fn render(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &state.theme;
    let rows = crate::widgets::split_v(area, &[1, 1]);
    let info_area = rows.first().copied().unwrap_or(area);
    let transport_area = rows.get(1).copied().unwrap_or(area);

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
    if let Some(sleep) = state.sleep_label() {
        info.push(Span::styled(
            format!("│ {sleep} "),
            Style::default().fg(theme.warning),
        ));
    }
    if state.config.playback.stop_after_queue {
        info.push(Span::styled("│ 队列结束即停 ", theme.dim_style()));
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
            "│ ? 帮助  空格 播放  / 搜索  q 退出 ",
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
        let backend = TestBackend::new(120, 2);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..2u16)
            .map(|y| {
                (0..120u16)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|c| c.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect();
        assert!(text.contains("42%"));
        assert!(text.contains("扬声器"));
        assert!(text.contains("EQ开") || text.contains("EQ关"));
    }

    #[test]
    fn status_bar_shows_sleep_timer_and_stop_after_queue() {
        let mut app = AppState::demo();
        app.sleep_deadline_ms = Some(crate::state::now_ms() + 120_000);
        app.set_stop_after_queue(true);
        let (width, height) = (200u16, 2u16);
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..height)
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
            .collect();
        assert!(text.contains("睡眠2m"), "missing sleep timer: {text}");
        assert!(
            text.contains("队列结束即停"),
            "missing stop-after-queue: {text}"
        );
    }
}
