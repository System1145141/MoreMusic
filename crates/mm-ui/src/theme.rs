//! Colour themes for the TUI.
//!
//! A theme is a plain palette: every widget asks the active [`Theme`] for a
//! colour instead of hard-coding one, so switching the theme at runtime only
//! needs a new palette in [`AppState`](crate::state::AppState).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, BorderType};

/// Theme keys accepted by [`Theme::load`], in the order shown by the settings screen.
pub const THEME_KEYS: &[&str] = &["default", "light", "moekoe", "mono"];

/// Display names for [`THEME_KEYS`].
pub const THEME_NAMES: &[&str] = &["深色", "浅色", "萌音", "单色"];

/// A complete colour palette plus the widget styling helpers built on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Key this palette was loaded from.
    pub name: &'static str,
    /// Screen background.
    pub bg: Color,
    /// Default foreground.
    pub fg: Color,
    /// Secondary text, separators, inactive labels.
    pub dim: Color,
    /// Primary accent (active tab, playing row, selection marker).
    pub accent: Color,
    /// Secondary accent (links, secondary selection, karaoke tail).
    pub accent_alt: Color,
    /// Background of the highlighted row.
    pub highlight_bg: Color,
    /// Foreground of the highlighted row.
    pub highlight_fg: Color,
    /// Unfocused panel border.
    pub border: Color,
    /// Focused panel border.
    pub border_focus: Color,
    /// Positive status (saved, added).
    pub success: Color,
    /// Caution status (scan warnings, unsaved edits).
    pub warning: Color,
    /// Failure status (errors).
    pub error: Color,
    /// Low end of the spectrum gradient.
    pub spectrum_low: Color,
    /// High end of the spectrum gradient.
    pub spectrum_high: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::load("default")
    }
}

impl Theme {
    /// Load a palette by key; unknown keys fall back to the default dark palette.
    pub fn load(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "light" => Self::light(),
            "moekoe" | "moe" => Self::moekoe(),
            "mono" | "monochrome" => Self::mono(),
            _ => Self::dark(),
        }
    }

    /// The default dark palette (EchoMusic's night look).
    pub fn dark() -> Self {
        Self {
            name: "default",
            bg: Color::Rgb(18, 18, 24),
            fg: Color::Rgb(226, 226, 234),
            dim: Color::Rgb(118, 118, 132),
            accent: Color::Rgb(240, 96, 148),
            accent_alt: Color::Rgb(124, 172, 255),
            highlight_bg: Color::Rgb(58, 30, 58),
            highlight_fg: Color::Rgb(255, 240, 248),
            border: Color::Rgb(70, 70, 86),
            border_focus: Color::Rgb(240, 96, 148),
            success: Color::Rgb(120, 220, 150),
            warning: Color::Rgb(240, 200, 110),
            error: Color::Rgb(245, 100, 110),
            spectrum_low: Color::Rgb(80, 140, 255),
            spectrum_high: Color::Rgb(255, 90, 160),
        }
    }

    /// A light palette for bright terminals.
    pub fn light() -> Self {
        Self {
            name: "light",
            bg: Color::Rgb(250, 250, 252),
            fg: Color::Rgb(32, 32, 40),
            dim: Color::Rgb(122, 122, 132),
            accent: Color::Rgb(206, 40, 110),
            accent_alt: Color::Rgb(30, 110, 220),
            highlight_bg: Color::Rgb(255, 226, 238),
            highlight_fg: Color::Rgb(60, 20, 40),
            border: Color::Rgb(198, 198, 210),
            border_focus: Color::Rgb(206, 40, 110),
            success: Color::Rgb(30, 140, 70),
            warning: Color::Rgb(178, 118, 0),
            error: Color::Rgb(192, 32, 44),
            spectrum_low: Color::Rgb(40, 92, 200),
            spectrum_high: Color::Rgb(220, 40, 120),
        }
    }

    /// The MoeKoe-inspired purple/pink palette.
    pub fn moekoe() -> Self {
        Self {
            name: "moekoe",
            bg: Color::Rgb(24, 16, 34),
            fg: Color::Rgb(245, 236, 255),
            dim: Color::Rgb(146, 124, 170),
            accent: Color::Rgb(255, 120, 190),
            accent_alt: Color::Rgb(150, 132, 255),
            highlight_bg: Color::Rgb(64, 32, 86),
            highlight_fg: Color::Rgb(255, 248, 255),
            border: Color::Rgb(84, 56, 112),
            border_focus: Color::Rgb(255, 150, 210),
            success: Color::Rgb(130, 240, 190),
            warning: Color::Rgb(255, 210, 130),
            error: Color::Rgb(255, 110, 140),
            spectrum_low: Color::Rgb(120, 200, 255),
            spectrum_high: Color::Rgb(255, 110, 200),
        }
    }

    /// A single-hue palette for monochrome terminals.
    pub fn mono() -> Self {
        Self {
            name: "mono",
            bg: Color::Black,
            fg: Color::Gray,
            dim: Color::DarkGray,
            accent: Color::White,
            accent_alt: Color::Gray,
            highlight_bg: Color::DarkGray,
            highlight_fg: Color::White,
            border: Color::DarkGray,
            border_focus: Color::White,
            success: Color::Gray,
            warning: Color::White,
            error: Color::Gray,
            spectrum_low: Color::DarkGray,
            spectrum_high: Color::White,
        }
    }

    /// Human-readable name of this palette (for the settings screen).
    pub fn display_name(&self) -> &'static str {
        match self.name {
            "light" => THEME_NAMES[1],
            "moekoe" => THEME_NAMES[2],
            "mono" => THEME_NAMES[3],
            _ => THEME_NAMES[0],
        }
    }

    /// The base style every screen starts from.
    pub fn base(&self) -> Style {
        Style::default().bg(self.bg).fg(self.fg)
    }

    /// Style for secondary text.
    pub fn dim_style(&self) -> Style {
        Style::default().fg(self.dim)
    }

    /// Style for the accent colour.
    pub fn accent_style(&self) -> Style {
        Style::default().fg(self.accent)
    }

    /// Style for the highlighted row of a list/table.
    pub fn row_style(&self, selected: bool) -> Style {
        if selected {
            Style::default()
                .bg(self.highlight_bg)
                .fg(self.highlight_fg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.fg)
        }
    }

    /// A bordered panel; `focused` draws the accent border and a bold title.
    pub fn block<'a, T>(&self, title: T, focused: bool) -> Block<'a>
    where
        T: Into<Line<'a>>,
    {
        let border = if focused {
            self.border_focus
        } else {
            self.border
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border))
            .title(title);
        if focused {
            block = block.title_style(Style::default().fg(self.border_focus));
        } else {
            block = block.title_style(Style::default().fg(self.dim));
        }
        block
    }

    /// Colour along the spectrum gradient, `level` clamped to `0.0..=1.0`.
    pub fn spectrum_color(&self, level: f32) -> Color {
        lerp_color(self.spectrum_low, self.spectrum_high, level)
    }

    /// Style for a spectrum bar of the given level.
    pub fn spectrum_style(&self, level: f32) -> Style {
        Style::default().fg(self.spectrum_color(level))
    }

    /// Style for a success/warning/error message kind.
    pub fn status_style(&self, kind: StatusKind) -> Style {
        let color = match kind {
            StatusKind::Info => self.fg,
            StatusKind::Success => self.success,
            StatusKind::Warning => self.warning,
            StatusKind::Error => self.error,
        };
        Style::default().fg(color)
    }
}

/// Severity of a status/toast message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusKind {
    /// Neutral information.
    Info,
    /// Success.
    Success,
    /// Recoverable problem.
    Warning,
    /// Failure.
    Error,
}

fn lerp_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (a, b) {
        (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) => {
            let mix = |x: u8, y: u8| -> u8 {
                let x = f32::from(x);
                let y = f32::from(y);
                (x + (y - x) * t).round().clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(ar, br), mix(ag, bg), mix(ab, bb))
        }
        _ => {
            if t < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_by_key_and_fallback() {
        assert_eq!(Theme::load("light").name, "light");
        assert_eq!(Theme::load(" MoeKoe ").name, "moekoe");
        assert_eq!(Theme::load("mono").name, "mono");
        assert_eq!(Theme::load("nope").name, "default");
        assert_eq!(Theme::default(), Theme::dark());
        for key in THEME_KEYS {
            assert_eq!(Theme::load(key).name, *key);
        }
    }

    #[test]
    fn distinct_palettes() {
        let a = Theme::load("default");
        let b = Theme::load("light");
        assert_ne!(a.bg, b.bg);
        assert_ne!(a.fg, b.fg);
        assert_ne!(Theme::load("moekoe").accent, a.accent);
        assert_eq!(Theme::load("mono").accent, Color::White);
    }

    #[test]
    fn gradient_endpoints() {
        let t = Theme::dark();
        assert_eq!(t.spectrum_color(0.0), t.spectrum_low);
        assert_eq!(t.spectrum_color(1.0), t.spectrum_high);
        assert_eq!(t.spectrum_color(-3.0), t.spectrum_low);
        assert_eq!(t.spectrum_color(9.0), t.spectrum_high);
    }
}
