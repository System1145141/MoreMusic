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
use ratatui_image::{Image, Resize};

use crate::theme::Theme;
use crate::widgets::text;

/// A decoded cover image plus the cached protocol for one terminal size.
pub struct CoverState {
    /// Decoded image, owned by the UI thread.
    pub image: DynamicImage,
    /// Cached rendered protocol.
    protocol: Option<Protocol>,
    /// Terminal size the protocol was built for.
    sized_for: Option<Size>,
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
            protocol: None,
            sized_for: None,
            generation: 0,
            alt: String::new(),
        }
    }

    /// Drop the cached protocol (call when the image or the picker changes).
    pub fn invalidate(&mut self) {
        self.protocol = None;
        self.sized_for = None;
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
        if self.protocol.is_none() || self.sized_for != Some(size) {
            let image = self.image.clone();
            match picker.new_protocol(image, size, Resize::Fit(None)) {
                Ok(protocol) => {
                    self.protocol = Some(protocol);
                    self.sized_for = Some(size);
                }
                Err(_) => {
                    self.protocol = None;
                    self.sized_for = None;
                }
            }
        }
        self.protocol.as_ref()
    }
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
            && let Some(protocol) = state.ensure(picker, area) {
                let image = Image::new(protocol).allow_clipping(true);
                frame.render_widget(image, area);
                return;
            }
    placeholder(frame, area, theme, title, cover.is_some());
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
        assert!(cover.protocol.is_none());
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
}
