//! Right hand "now playing" pane: cover art, metadata, progress and spectrum.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::FontSize;

use crate::state::AppState;
use crate::theme::Theme;
use crate::widgets::{cover, progress, spectrum, text};

/// Draw the pane. Never fails: falls back to a text block without a picker.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let block = state.theme.block("正在播放", false);
    let inner = block.inner(area);
    frame.render_widget(
        Paragraph::new("").block(block).style(state.theme.base()),
        area,
    );
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let theme = &state.theme;
    let title = state
        .now
        .track
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_else(|| "未播放".to_string());
    let artist = state
        .now
        .track
        .as_ref()
        .map(|t| t.artist.clone())
        .unwrap_or_default();

    let compact = inner.height < 14;
    let meta_rows: u16 = if compact { 2 } else { 3 };
    let spectrum_h: u16 = if state.show_spectrum && !compact {
        7
    } else {
        0
    };
    let cover_room = inner.height.saturating_sub(meta_rows + 1 + spectrum_h + 1);
    let font = state
        .picker
        .as_ref()
        .map(|picker| picker.font_size())
        .unwrap_or(FontSize::new(10, 20));
    // A tall pane must not turn a 1:1 cover into a rectangle: reserve the
    // largest pixel-square that fits and put the metadata directly under it.
    let cover_area = cover::square_box(
        Rect::new(inner.x, inner.y, inner.width, cover_room),
        font,
        40,
    );

    let mut y = inner.y;
    if cover_area.height >= 3 {
        let picker = state.picker.as_ref();
        cover::render(
            frame,
            cover_area,
            &mut state.cover,
            picker,
            &state.theme,
            &title,
        );
        y = cover_area.bottom();
    }
    let title_area = Rect::new(inner.x, y, inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::truncate(&title, usize::from(inner.width)),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )))
        .alignment(Alignment::Center),
        title_area,
    );
    y += 1;
    if !artist.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&artist, usize::from(inner.width)),
                theme.dim_style(),
            )))
            .alignment(Alignment::Center),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    if !compact {
        let album = state
            .now
            .track
            .as_ref()
            .map(|t| t.album.clone())
            .unwrap_or_default();
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&album, usize::from(inner.width)),
                theme.dim_style(),
            )))
            .alignment(Alignment::Center),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    progress::render(
        frame,
        Rect::new(inner.x, y, inner.width, 1),
        &state.now,
        theme,
    );
    y += 1;
    if spectrum_h > 0 && y < inner.bottom() {
        let h = inner.bottom().saturating_sub(y);
        let gains = state.eq.curve_gains();
        spectrum::render(
            frame,
            Rect::new(inner.x, y, inner.width, h),
            &state.spectrum,
            &gains,
            theme,
            state.eq_curve && state.eq.settings.enabled,
        );
    }
}

/// Draw a one line "now playing" strip for headers.
pub fn strip(state: &AppState, theme: &Theme) -> Line<'static> {
    let (glyph, _) = crate::widgets::status_bar::state_label(&state.now);
    let title = state
        .now
        .track
        .as_ref()
        .map(|t| format!("{} — {}", t.title, t.artist))
        .unwrap_or_else(|| "未播放".to_string());
    Line::from(vec![
        Span::styled(
            format!("{glyph} "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(text::truncate(&title, 70), Style::default().fg(theme.fg)),
        Span::styled(
            format!("  {}", text::duration(state.now.duration_ms)),
            theme.dim_style(),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(width: u16, height: u16) -> String {
        let mut app = AppState::demo();
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), &mut app))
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
    fn draws_cover_placeholder_and_title() {
        let text = draw(36, 30);
        assert!(text.contains("正在播放"));
        assert!(text.contains("暂无封面"));
    }

    #[test]
    fn narrow_short_pane_still_renders() {
        let text = draw(12, 6);
        assert!(!text.trim().is_empty());
    }

    #[test]
    fn strip_summarises_track() {
        let app = AppState::demo();
        let theme = Theme::dark();
        let line = strip(&app, &theme);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains('—'));
    }
}
