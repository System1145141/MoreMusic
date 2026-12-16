//! Cover art rendering.
//!
//! The heavy lifting (terminal graphics detection) is done once at start-up by
//! [`crate::init_picker`]; this widget only converts a decoded image into a
//! protocol for the current rectangle and falls back to a half-block
//! placeholder when the terminal cannot show pictures.

use image::DynamicImage;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect, Size};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::Protocol;
use ratatui_image::{FontSize, Image, Resize};

use crate::theme::Theme;
use crate::widgets::text;

/// A decoded cover image plus the cached protocol for one terminal size.
pub struct CoverState {
    /// Decoded image, owned by the UI thread.
    pub image: DynamicImage,
    /// Cached protocols, keyed by the terminal size they were built for.
    /// Two entries cover the big cover and the player-bar thumbnail without
    /// re-encoding either one every frame.
    protocols: Vec<(Size, Protocol)>,
    /// Bumped whenever the image changes, so caches can be dropped.
    pub generation: u64,
    /// Human description for accessibility and the placeholder.
    pub alt: String,
}

impl std::fmt::Debug for CoverState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoverState")
            .field("width", &self.image.width())
            .field("height", &self.image.height())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl CoverState {
    /// Wrap a decoded image.
    pub fn new(image: DynamicImage) -> Self {
        Self {
            image,
            protocols: Vec::new(),
            generation: 0,
            alt: String::new(),
        }
    }

    /// Drop the cached protocol (call when the image or the picker changes).
    pub fn invalidate(&mut self) {
        self.protocols.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Aspect ratio of the image (width / height), 1.0 for degenerate images.
    pub fn aspect(&self) -> f32 {
        let h = self.image.height().max(1);
        self.image.width() as f32 / h as f32
    }

    /// Build (or reuse) the protocol for this rectangle.
    pub fn ensure(&mut self, picker: &Picker, area: Rect) -> Option<&Protocol> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let size = Size {
            width: area.width,
            height: area.height,
        };
        if let Some(index) = self
            .protocols
            .iter()
            .position(|(cached, _)| *cached == size)
        {
            return Some(&self.protocols[index].1);
        }
        let image = self.image.clone();
        let protocol = picker.new_protocol(image, size, Resize::Fit(None)).ok()?;
        if self.protocols.len() >= 2 {
            self.protocols.remove(0);
        }
        self.protocols.push((size, protocol));
        self.protocols.last().map(|(_, protocol)| protocol)
    }
}

/// The largest square the image can occupy inside `area`, in terminal cells.
///
/// A terminal cell is usually twice as tall as it is wide (`FontSize(10, 20)`),
/// so a pixel-square image is two cells wide for every cell of height. The
/// returned rectangle has equal pixel width and height, which is what
/// [`Resize::Fit`] needs to draw a 1:1 cover without letterboxing. Returns an
/// empty rectangle when the area cannot hold a single pixel-square cell pair.
pub fn square_box(area: Rect, font: FontSize, max_width_cells: u16) -> Rect {
    if area.width == 0 || area.height == 0 || font.width == 0 || font.height == 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let max_width = area.width.min(max_width_cells.max(1));
    let width_px = u32::from(max_width) * u32::from(font.width);
    let height_px = u32::from(area.height) * u32::from(font.height);
    let side_px = width_px.min(height_px);
    let mut rows = (side_px / u32::from(font.height)) as u16;
    let mut cols = ((u32::from(rows) * u32::from(font.height)) / u32::from(font.width)) as u16;
    if cols > max_width {
        cols = max_width;
        rows = ((u32::from(cols) * u32::from(font.width)) / u32::from(font.height)) as u16;
    }
    if cols == 0 || rows == 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    Rect::new(area.x + (area.width - cols) / 2, area.y, cols, rows)
}

/// Draw the cover art, or a placeholder when there is none.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    cover: &mut Option<CoverState>,
    picker: Option<&Picker>,
    theme: &Theme,
    title: &str,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if let Some(state) = cover.as_mut()
        && let Some(picker) = picker
        && let Some(protocol) = state.ensure(picker, area)
    {
        let image = Image::new(protocol).allow_clipping(true);
        frame.render_widget(image, area);
        return;
    }
    placeholder(frame, area, theme, title, cover.is_some());
}

/// Draw a compact square thumbnail for the player bar.
///
/// Unlike [`render`], this never draws a titled block: four cells by two rows
/// is too small for borders. Without an image it paints a single glyph.
pub fn render_small(
    frame: &mut Frame,
    area: Rect,
    cover: &mut Option<CoverState>,
    picker: Option<&Picker>,
    theme: &Theme,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if let Some(state) = cover.as_mut()
        && let Some(picker) = picker
        && let Some(protocol) = state.ensure(picker, area)
    {
        let image = Image::new(protocol).allow_clipping(true);
        frame.render_widget(image, area);
        return;
    }
    let glyph = if cover.is_some() { "🖼" } else { "♪" };
    frame.render_widget(
        Paragraph::new(glyph)
            .alignment(Alignment::Center)
            .style(Style::default().fg(theme.accent)),
        area,
    );
}

fn placeholder(frame: &mut Frame, area: Rect, theme: &Theme, title: &str, had_image: bool) {
    let icon = if had_image { "🖼" } else { "♪" };
    let note = if had_image {
        "终端不支持图片"
    } else {
        "暂无封面"
    };
    let inner = area.height.saturating_sub(2).max(1);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if inner >= 3 {
        lines.push(Line::from(""));
    }
    lines.push(Line::from(Span::styled(
        icon.to_string(),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        note.to_string(),
        theme.dim_style(),
    )));
    if inner >= 5 {
        lines.push(Line::from(Span::styled(
            text::truncate(title, usize::from(area.width.saturating_sub(2)).max(1)),
            theme.dim_style(),
        )));
    }
    let block = theme.block("封面", false);
    frame.render_widget(
        Paragraph::new(lines)
            .block(block)
            .alignment(Alignment::Center)
            .style(theme.base()),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn tiny_image() -> DynamicImage {
        DynamicImage::new_rgb8(4, 4)
    }

    #[test]
    fn aspect_and_invalidate() {
        let mut cover = CoverState::new(tiny_image());
        assert!((cover.aspect() - 1.0).abs() < f32::EPSILON);
        cover.invalidate();
        assert_eq!(cover.generation, 1);
        assert!(cover.protocols.is_empty());
    }

    #[test]
    fn placeholder_renders_without_picker() {
        let theme = Theme::dark();
        let backend = TestBackend::new(20, 8);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let mut none: Option<CoverState> = None;
                render(frame, frame.area(), &mut none, None, &theme, "夜航星");
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..8u16)
            .map(|y| {
                (0..20u16)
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
        assert!(text.contains("暂无封面"));
    }

    #[test]
    fn square_box_keeps_pixels_square() {
        let font = FontSize::new(10, 20);
        let rect = square_box(Rect::new(0, 0, 38, 40), font, 40);
        assert_eq!((rect.width, rect.height), (38, 19));
        assert_eq!(
            u64::from(rect.width) * u64::from(font.width),
            u64::from(rect.height) * u64::from(font.height)
        );

        let rect = square_box(Rect::new(5, 5, 80, 20), font, 40);
        assert_eq!((rect.width, rect.height), (40, 20));
        assert_eq!(rect.x, 5 + (80 - 40) / 2);
    }

    #[test]
    fn square_box_handles_other_cell_aspects() {
        for font in [
            FontSize::new(8, 16),
            FontSize::new(8, 8),
            FontSize::new(12, 18),
        ] {
            let rect = square_box(Rect::new(0, 0, 50, 30), font, 40);
            assert!(rect.width > 0 && rect.height > 0);
            assert_eq!(
                u64::from(rect.width) * u64::from(font.width),
                u64::from(rect.height) * u64::from(font.height)
            );
        }
    }

    #[test]
    fn square_box_is_empty_without_room() {
        let font = FontSize::new(10, 20);
        assert_eq!(
            square_box(Rect::new(0, 0, 0, 10), font, 40),
            Rect::new(0, 0, 0, 0)
        );
        assert_eq!(
            square_box(Rect::new(0, 0, 1, 1), font, 40),
            Rect::new(0, 0, 0, 0)
        );
        assert_eq!(square_box(Rect::new(0, 0, 4, 1), font, 40).height, 1);
    }
}
