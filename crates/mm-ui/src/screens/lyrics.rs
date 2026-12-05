//! Lyrics screen: centred lines with karaoke highlighting and translation.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, LyricOrigin, LyricsStatus, clamp_index};
use crate::theme::Theme;
use crate::widgets::text;

use super::pane;

/// Footer shown under a loaded document.
const FOOTER: &str = "j/k 选择  Enter 跳转  t 翻译  r 重新获取  Esc 返回";

/// Draw the lyrics screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let width = area.width.min(76);
    let x = area.x + (area.width - width) / 2;
    let column = Rect::new(x, area.y, width, area.height);
    let inner = pane(frame, column, "歌词", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if state.lyrics.is_empty() {
        frame.render_widget(
            Paragraph::new(empty_lines(&state.lyrics_status, &theme, inner.width)),
            inner,
        );
        return;
    }
    let total = state.lyrics.lines.len();
    let cursor = clamp_index(state.lyrics_selection, total);
    let position = state.now.position_ms;
    let active = state.lyrics.active_index(position);
    let per_line = if state.show_translation { 2 } else { 1 };
    let visible_lines = usize::from(inner.height) / per_line;
    let half = visible_lines / 2;
    let first = cursor.saturating_sub(half);
    let last = (first + visible_lines).min(total);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for index in first..last {
        let Some(line) = state.lyrics.lines.get(index) else {
            continue;
        };
        let is_cursor = index == cursor;
        let is_active = Some(index) == active;
        let mut spans: Vec<Span<'static>> = Vec::new();
        if is_active {
            let highlighted = line.highlight_chars(position);
            for (char_index, ch) in line.text.chars().enumerate() {
                let style = if char_index < highlighted {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                spans.push(Span::styled(ch.to_string(), style));
            }
        } else {
            let style = if is_cursor {
                Style::default()
                    .fg(theme.accent_alt)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.dim_style()
            };
            spans.push(Span::styled(line.text.clone(), style));
        }
        let row = Line::from(spans).alignment(ratatui::layout::Alignment::Center);
        lines.push(if is_cursor {
            row.style(theme.row_style(true))
        } else {
            row
        });
        if state.show_translation {
            let translation = line.translation.clone().unwrap_or_default();
            let _ = is_active;
            lines.push(
                Line::from(Span::styled(
                    text::truncate(&translation, usize::from(inner.width)),
                    theme.dim_style(),
                ))
                .alignment(ratatui::layout::Alignment::Center),
            );
        }
    }
    frame.render_widget(Paragraph::new(lines), inner);
    let mut spans = vec![Span::styled(FOOTER, theme.dim_style())];
    if let LyricsStatus::Loaded {
        origin: LyricOrigin::Online,
        detail,
    } = &state.lyrics_status
        && !detail.is_empty()
    {
        // The origin label trails the hints, dim and truncated to the pane.
        let used = text::width(FOOTER) + text::width(" · ");
        let room = usize::from(inner.width).saturating_sub(used);
        if room > 2 {
            spans.push(Span::styled(" · ", theme.dim_style()));
            spans.push(Span::styled(
                text::truncate(detail, room),
                theme.dim_style(),
            ));
        }
    }
    let y = inner.bottom().saturating_sub(1);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(ratatui::layout::Alignment::Center),
        Rect::new(inner.x, y, inner.width, 1),
    );
}

/// Rows shown in place of the document when the current track has no lyrics.
fn empty_lines(status: &LyricsStatus, theme: &Theme, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width);
    match status {
        LyricsStatus::Loading => vec![Line::from(Span::styled(
            text::truncate("正在获取在线歌词…", width),
            theme.dim_style(),
        ))],
        LyricsStatus::Failed(error) => vec![
            Line::from(Span::styled(
                text::truncate("未找到歌词", width),
                Style::default().fg(theme.fg),
            )),
            Line::from(Span::styled(
                text::truncate(&format!("{error} · r 重试"), width),
                theme.dim_style(),
            )),
        ],
        LyricsStatus::Empty | LyricsStatus::Idle | LyricsStatus::Loaded { .. } => {
            vec![Line::from(Span::styled(
                text::truncate("暂无歌词 · r 在线获取 · l 返回播放页", width),
                theme.dim_style(),
            ))]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Screen;
    use mm_core::Lyrics;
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

    fn empty_state(status: LyricsStatus) -> AppState {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(Lyrics::default());
        state.set_lyrics_status(status);
        state
    }

    #[test]
    fn every_status_renders_at_80x24() {
        let statuses = [
            LyricsStatus::Idle,
            LyricsStatus::Loading,
            LyricsStatus::Empty,
            LyricsStatus::Failed("网络超时".to_string()),
            LyricsStatus::Loaded {
                origin: LyricOrigin::Online,
                detail: "在线 KRC · 发如雪".to_string(),
            },
            LyricsStatus::Loaded {
                origin: LyricOrigin::Sidecar,
                detail: "同目录 LRC".to_string(),
            },
        ];
        for status in statuses {
            for (width, height) in [(80u16, 24u16), (160, 48)] {
                let mut state = empty_state(status.clone());
                let text = draw(&mut state, width, height);
                assert!(
                    !text.is_empty(),
                    "status {status:?} painted nothing at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn empty_state_text_differs_per_status() {
        let idle = draw(&mut empty_state(LyricsStatus::Idle), 80, 24);
        let loading = draw(&mut empty_state(LyricsStatus::Loading), 80, 24);
        let empty = draw(&mut empty_state(LyricsStatus::Empty), 80, 24);
        let failed = draw(
            &mut empty_state(LyricsStatus::Failed("网络超时".to_string())),
            80,
            24,
        );
        assert!(idle.contains("暂无歌词"), "idle hint missing: {idle}");
        assert!(
            idle.contains("在线获取"),
            "idle hint should advertise r: {idle}"
        );
        assert!(
            loading.contains("正在获取在线歌词"),
            "loading hint missing: {loading}"
        );
        assert!(
            failed.contains("未找到歌词"),
            "failed hint missing: {failed}"
        );
        assert!(
            failed.contains("网络超时") && failed.contains("重试"),
            "failed hint should carry the error and a retry key: {failed}"
        );
        assert_ne!(idle, loading);
        assert_ne!(idle, failed);
        assert_ne!(loading, failed);
        // Empty and Idle share the "no lyrics" wording by design.
        assert_eq!(idle, empty);
    }

    #[test]
    fn footer_mentions_refresh_and_trails_the_online_detail() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics_status(LyricsStatus::Loaded {
            origin: LyricOrigin::Online,
            detail: "在线 KRC · 发如雪".to_string(),
        });
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("重新获取"), "footer missing r hint: {text}");
        assert!(text.contains("在线"), "footer missing origin: {text}");
        assert!(
            text.contains("发如雪"),
            "footer should trail the online detail: {text}"
        );

        state.set_lyrics_status(LyricsStatus::Loaded {
            origin: LyricOrigin::Sidecar,
            detail: "同目录".to_string(),
        });
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("重新获取"), "footer missing r hint: {text}");
        assert!(
            !text.contains("同目录"),
            "only online lyrics should trail a detail: {text}"
        );
    }
}
