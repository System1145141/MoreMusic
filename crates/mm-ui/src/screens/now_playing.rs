//! Merged now-playing page: square cover, lyrics and a full-width spectrum.
//!
//! The old player and lyrics screens are aliases of this page. It is the only
//! surface that owns the big cover; the persistent player bar owns the compact
//! thumbnail and transport.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui_image::FontSize;

use crate::state::AppState;
use crate::widgets::{cover, spectrum, text};

use super::{lyrics, vsplit_bottom};

/// Geometry of the merged page inside the content area (sidebar and player bar
/// already removed). Shared by the renderer and the mouse hit map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// Pixel-square cover, when the column is wide and tall enough.
    pub cover: Option<Rect>,
    /// Right-hand lyrics pane (or the whole main area when there is no cover).
    pub lyrics: Rect,
    /// Spectrum strip under the main area.
    pub spectrum: Rect,
}

/// Compute the page geometry for a content area.
pub fn layout(area: Rect, state: &AppState) -> Layout {
    if area.width == 0 || area.height == 0 {
        return Layout {
            cover: None,
            lyrics: area,
            spectrum: Rect::new(area.x, area.y, 0, 0),
        };
    }
    let spectrum_height = if state.show_spectrum && area.height >= 12 {
        (area.height / 4).clamp(3, 7)
    } else {
        0
    };
    let (main, spectrum) = vsplit_bottom(area, spectrum_height.min(area.height));
    let mut cover = None;
    let mut lyrics = main;
    if main.width >= 96 && main.height >= 16 {
        let font = state
            .picker
            .as_ref()
            .map(|picker| picker.font_size())
            .unwrap_or(FontSize::new(10, 20));
        let max_width = (main.width.saturating_mul(2) / 5).clamp(8, 40);
        let square = cover::square_box(
            Rect::new(main.x, main.y, max_width, main.height.saturating_sub(3)),
            font,
            40,
        );
        if square.height >= 6 {
            let left_width = max_width + 2;
            cover = Some(square);
            lyrics = Rect::new(
                main.x + left_width,
                main.y,
                main.width.saturating_sub(left_width),
                main.height,
            );
        }
    }
    Layout {
        cover,
        lyrics,
        spectrum,
    }
}

/// The lyrics pane rectangle, for mouse hit-testing.
pub fn lyrics_rect(area: Rect, state: &AppState) -> Rect {
    layout(area, state).lyrics
}

/// Draw the merged page.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let page = layout(area, state);
    if let Some(cover_area) = page.cover {
        let theme = state.theme;
        cover::render(
            frame,
            cover_area,
            &mut state.cover,
            state.picker.as_ref(),
            &theme,
            "封面",
        );
        let meta_height = 3.min(area.bottom().saturating_sub(cover_area.bottom()));
        render_meta(
            frame,
            Rect::new(
                cover_area.x,
                cover_area.bottom(),
                cover_area.width,
                meta_height,
            ),
            state,
        );
    }
    lyrics::render_pane(frame, page.lyrics, state);
    if page.spectrum.height > 0 && page.spectrum.width > 0 {
        let gains = state.eq.curve_gains();
        spectrum::render(
            frame,
            page.spectrum,
            &state.spectrum,
            &gains,
            &state.theme,
            state.eq_curve && state.eq.settings.enabled,
        );
    }
}

fn render_meta(frame: &mut Frame, area: Rect, state: &AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let track = state.now.track.as_ref();
    let title = track
        .map(|item| item.title.clone())
        .unwrap_or_else(|| "未在播放".to_string());
    let artist = track.map(|item| item.artist.clone()).unwrap_or_default();
    let album = track.map(|item| item.album.clone()).unwrap_or_default();
    let mut lines = vec![Line::from(ratatui::text::Span::styled(
        text::truncate(&title, usize::from(area.width)),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ))];
    if area.height >= 2 {
        lines.push(Line::from(ratatui::text::Span::styled(
            text::truncate(&artist, usize::from(area.width)),
            theme.dim_style(),
        )));
    }
    if area.height >= 3 {
        lines.push(Line::from(ratatui::text::Span::styled(
            text::truncate(&album, usize::from(area.width)),
            theme.dim_style(),
        )));
    }
    frame.render_widget(Paragraph::new(lines), area);
}
