//! Player screen: large cover art, transport, spectrum and karaoke line.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::FontSize;

use crate::state::AppState;
use crate::widgets::{self, cover, progress, spectrum, text};

use super::{hsplit_pct, pane, vsplit, vsplit_bottom};

/// Draw the player screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (main, foot) = vsplit_bottom(area, 1.min(area.height));
    let (cover_col, info_area) = if main.width >= 96 {
        hsplit_pct(main, 42)
    } else {
        (Rect::new(main.x, main.y, 0, 0), main)
    };
    let cover_area = if cover_col.width > 2 && cover_col.height > 2 {
        let font = state
            .picker
            .as_ref()
            .map(|picker| picker.font_size())
            .unwrap_or(FontSize::new(10, 20));
        let inner = Rect::new(
            cover_col.x + 1,
            cover_col.y + 1,
            cover_col.width.saturating_sub(2),
            cover_col.height.saturating_sub(2),
        );
        let mut square = cover::square_box(inner, font, 40);
        // Centre the square in its column so the page reads as a cover first,
        // not a tall empty strip above the metadata.
        square.y = inner.y + inner.height.saturating_sub(square.height) / 2;
        square
    } else {
        Rect::new(cover_col.x, cover_col.y, 0, 0)
    };
    if cover_area.width > 0 && cover_area.height > 0 {
        let picker = state.picker.as_ref();
        cover::render(
            frame,
            cover_area,
            &mut state.cover,
            picker,
            &theme,
            "正在播放",
        );
    }
    render_info(frame, info_area, state);
    let hints = [
        widgets::Hint {
            key: "空格",
            label: "播放/暂停",
        },
        widgets::Hint {
            key: "←/→",
            label: "快退/快进 5s",
        },
        widgets::Hint {
            key: "Shift+←/→",
            label: "30s",
        },
        widgets::Hint {
            key: "l",
            label: "歌词",
        },
        widgets::Hint {
            key: "c",
            label: "队列",
        },
    ];
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), foot);
}

fn render_info(frame: &mut Frame, area: Rect, state: &AppState) {
    let theme = state.theme;
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (head, rest) = vsplit(area, 6.min(area.height));
    let inner = pane(frame, head, "正在播放", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let track = state.now.track.as_ref();
    let title = track
        .map(|item| item.title.clone())
        .unwrap_or_else(|| "未在播放".to_string());
    let artist = track.map(|item| item.artist.clone()).unwrap_or_default();
    let album = track.map(|item| item.album.clone()).unwrap_or_default();
    let (glyph, label) = widgets::status_bar::state_label(&state.now);
    let lines = vec![
        Line::from(Span::styled(
            text::truncate(&title, usize::from(inner.width)),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            text::truncate(&artist, usize::from(inner.width)),
            Style::default().fg(theme.fg),
        )),
        Line::from(Span::styled(
            text::truncate(&album, usize::from(inner.width)),
            theme.dim_style(),
        )),
        Line::from(vec![
            Span::styled(format!("{glyph} {label}"), theme.dim_style()),
            Span::styled(
                format!(
                    "   {} / {}",
                    text::duration(state.now.position_ms),
                    text::duration(state.now.duration_ms)
                ),
                theme.dim_style(),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
    let (prog, rest) = vsplit(rest, 1.min(rest.height));
    progress::render(frame, prog, &state.now, &theme);
    if rest.height == 0 {
        return;
    }
    let (karaoke, spec) = vsplit_bottom(rest, 3.min(rest.height));
    let gains = state.eq.curve_gains();
    spectrum::render(
        frame,
        spec,
        &state.spectrum,
        &gains,
        &theme,
        state.eq_curve && state.eq.settings.enabled,
    );
    let lines = vec![
        karaoke_line(state),
        karaoke_translation(state),
        karaoke_romanization(state),
    ];
    frame.render_widget(Paragraph::new(lines), karaoke);
}

fn karaoke_line(state: &AppState) -> Line<'static> {
    let theme = state.theme;
    let position = state.now.position_ms;
    let Some(index) = state.lyrics.active_index(position) else {
        return Line::from(Span::styled("暂无歌词 · 按 l 打开歌词", theme.dim_style()));
    };
    let Some(line) = state.lyrics.lines.get(index) else {
        return Line::from(Span::raw(""));
    };
    if !state.config.lyrics.karaoke {
        // 逐字高亮 off: show the whole active line in the accent style.
        return Line::from(Span::styled(
            line.text.clone(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let highlighted = line.highlight_chars(state.lyrics.adjusted_position(position));
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (index, ch) in line.text.chars().enumerate() {
        let style = if index < highlighted {
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg)
        };
        spans.push(Span::styled(ch.to_string(), style));
    }
    Line::from(spans)
}

fn karaoke_romanization(state: &AppState) -> Line<'static> {
    let theme = state.theme;
    if !state.show_romanization {
        return Line::from(Span::raw(""));
    }
    let position = state.now.position_ms;
    let Some(index) = state.lyrics.active_index(position) else {
        return Line::from(Span::raw(""));
    };
    match state
        .lyrics
        .lines
        .get(index)
        .and_then(|line| line.romanization.as_deref())
        .map(str::trim)
        .filter(|romanization| !romanization.is_empty())
    {
        Some(romanization) => Line::from(Span::styled(
            romanization.to_string(),
            theme.dim_style().add_modifier(Modifier::ITALIC),
        )),
        None => Line::from(Span::raw("")),
    }
}

fn karaoke_translation(state: &AppState) -> Line<'static> {
    let theme = state.theme;
    if !state.show_translation {
        return Line::from(Span::raw(""));
    }
    let position = state.now.position_ms;
    let Some(index) = state.lyrics.active_index(position) else {
        return Line::from(Span::raw(""));
    };
    match state
        .lyrics
        .lines
        .get(index)
        .and_then(|line| line.translation.as_deref())
        .map(str::trim)
        .filter(|translation| !translation.is_empty())
    {
        Some(translation) => Line::from(Span::styled(translation.to_string(), theme.dim_style())),
        None => Line::from(Span::raw("")),
    }
}
