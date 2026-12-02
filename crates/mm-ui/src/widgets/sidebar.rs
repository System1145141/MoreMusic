//! Left navigation sidebar: the nine screens plus library totals.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, Screen};
use crate::widgets::{put, text};

/// Width the sidebar is laid out at in wide terminals.
pub const WIDTH: u16 = 20;

/// One navigable entry: the screen and its label.
pub fn entry(screen: Screen, active: bool) -> (&'static str, &'static str, bool) {
    (screen.icon(), screen.title(), active)
}

/// Visible navigation rows and their rectangles.
pub fn list_rows(area: Rect) -> Vec<(Screen, Rect)> {
    let inner = ratatui::widgets::Block::bordered().inner(area);
    let available = inner.bottom().saturating_sub(inner.y);
    let visible = available.saturating_sub(6.min(available));
    let mut out = Vec::new();
    for (index, screen) in Screen::ALL
        .iter()
        .copied()
        .chain(std::iter::once(Screen::Account))
        .enumerate()
    {
        if index >= usize::from(visible) {
            break;
        }
        out.push((
            screen,
            Rect::new(inner.x, inner.y + index as u16, inner.width, 1),
        ));
    }
    out
}

/// Draw the sidebar.
pub fn render(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = &state.theme;
    let block = theme.block("MoreMusic", false);
    let inner = block.inner(area);
    frame.render_widget(
        Paragraph::new("").block(block.clone()).style(theme.base()),
        area,
    );

    let mut y = inner.y;
    let bottom = inner.bottom();
    let stats = state.library.stats();

    for (screen, row) in list_rows(area) {
        let active = state.screen == screen;
        let badge = scan_badge(state, screen);
        let label = text::truncate(screen.title(), usize::from(inner.width.saturating_sub(5)));
        let mut spans = vec![
            Span::styled(
                format!(" {} ", screen.icon()),
                if active {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.dim_style()
                },
            ),
            Span::styled(
                label,
                if active {
                    Style::default()
                        .fg(theme.highlight_fg)
                        .bg(theme.highlight_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                },
            ),
        ];
        if !badge.is_empty() {
            spans.push(Span::styled(badge, Style::default().fg(theme.warning)));
        }
        let line = Line::from(spans);
        frame.render_widget(
            Paragraph::new(line).style(if active {
                theme.row_style(true)
            } else {
                theme.base()
            }),
            row,
        );
        y = row.y + 1;
    }

    if bottom.saturating_sub(y) >= 5 {
        let mut line_y = bottom - 5;
        let label = Style::default().fg(theme.dim);
        put(frame.buffer_mut(), inner.x, line_y, '─', label);
        line_y += 1;
        let lines = [
            format!("曲目 {}", stats.tracks),
            format!("专辑 {}  艺术家 {}", stats.albums, stats.artists),
            format!("总时长 {}", text::duration(stats.playtime_ms)),
            format!(
                "频谱{}  EQ{}",
                if state.show_spectrum { "开" } else { "关" },
                if state.eq.settings.enabled {
                    "开"
                } else {
                    "关"
                }
            ),
        ];
        for line in lines {
            put(frame.buffer_mut(), inner.x, line_y, ' ', theme.base());
            let _ = line;
            line_y += 1;
        }
        let mut y2 = bottom - 4;
        for label_text in [
            format!("曲目 {}", stats.tracks),
            format!("专辑 {} 艺术家 {}", stats.albums, stats.artists),
        ] {
            put_str_clipped(
                frame,
                inner.x + 1,
                y2,
                &label_text,
                inner.width.saturating_sub(2),
                theme.dim_style(),
            );
            y2 += 1;
        }
        put_str_clipped(
            frame,
            inner.x + 1,
            y2,
            &format!("时长 {}", text::duration(stats.playtime_ms)),
            inner.width.saturating_sub(2),
            theme.dim_style(),
        );
        if y2 + 1 < bottom {
            put_str_clipped(
                frame,
                inner.x + 1,
                y2 + 1,
                if state.scan.as_ref().map(|s| s.is_busy()).unwrap_or(false) {
                    "正在扫描…"
                } else {
                    "就绪"
                },
                inner.width.saturating_sub(2),
                Style::default().fg(
                    if state.scan.as_ref().map(|s| s.is_busy()).unwrap_or(false) {
                        theme.warning
                    } else {
                        theme.success
                    },
                ),
            );
        }
    }
}

fn put_str_clipped(frame: &mut Frame, x: u16, y: u16, s: &str, width: u16, style: Style) {
    let _ = width;
    crate::widgets::put_str(frame.buffer_mut(), x, y, s, style);
}

fn scan_badge(state: &AppState, screen: Screen) -> String {
    if screen == Screen::Library
        && let Some(scan) = &state.scan
        && scan.is_busy()
    {
        return format!(" {}%", scan.percent());
    }
    if screen == Screen::Lyrics && !state.show_translation {
        return String::new();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn sidebar_lists_every_screen() {
        let state = AppState::demo();
        let backend = TestBackend::new(24, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..24u16)
            .map(|y| {
                (0..24u16)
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
        for screen in Screen::ALL {
            assert!(text.contains(screen.title()), "missing {}", screen.title());
        }
        assert!(text.contains("MoreMusic"));
    }

    #[test]
    fn entry_only_marks_active() {
        let (icon, title, active) = entry(Screen::Eq, true);
        assert_eq!(icon, "≋");
        assert_eq!(title, "均衡器");
        assert!(active);
    }
}
