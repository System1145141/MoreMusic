//! QR-code widget: encode a login URL and paint it with half blocks.

use qrcode::{Color as QrColor, QrCode};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::QrView;
use crate::theme::Theme;
use crate::widgets::centered;

/// Quiet zone (in modules) required around a QR symbol.
pub const QUIET_ZONE: usize = 4;

/// Encode `url` and pad it with a four-module quiet zone.
///
/// Returns `None` when the URL is too long for a QR symbol.
pub fn build_qr(url: &str) -> Option<QrView> {
    let code = QrCode::new(url.as_bytes()).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let size = width + QUIET_ZONE * 2;
    let mut modules = vec![vec![false; size]; size];
    for y in 0..width {
        for x in 0..width {
            modules[y + QUIET_ZONE][x + QUIET_ZONE] = colors[y * width + x] == QrColor::Dark;
        }
    }
    Some(QrView {
        size,
        modules,
        url: url.to_string(),
    })
}

/// Mix two module rows into one text row of half blocks.
///
/// `true` is a dark module: both dark -> `█`, top dark -> `▀`,
/// bottom dark -> `▄`, both light -> a space. A missing bottom row is
/// treated as light, so odd-height matrices still render completely.
pub fn matrix_to_lines(modules: &[Vec<bool>]) -> Vec<String> {
    let width = modules.iter().map(Vec::len).max().unwrap_or(0);
    let mut lines = Vec::with_capacity(modules.len().div_ceil(2));
    for pair in modules.chunks(2) {
        let top = &pair[0];
        let bottom = pair.get(1);
        let mut line = String::with_capacity(width);
        for x in 0..width {
            let upper = top.get(x).copied().unwrap_or(false);
            let lower = bottom.and_then(|row| row.get(x)).copied().unwrap_or(false);
            line.push(match (upper, lower) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        lines.push(line);
    }
    lines
}

/// Draw a QR matrix centred in `area`.
///
/// Dark modules use the palette colour nearest to the background and light
/// modules the one nearest to the foreground, so the symbol keeps the normal
/// dark-on-light polarity on both dark and light themes.
pub fn render_qr(frame: &mut Frame, area: Rect, qr: &QrView, theme: &Theme) {
    if area.width == 0 || area.height == 0 || qr.modules.is_empty() {
        return;
    }
    let lines = matrix_to_lines(&qr.modules);
    let width = qr.size.min(usize::from(area.width)) as u16;
    let height = lines.len().min(usize::from(area.height)) as u16;
    if width == 0 || height == 0 {
        return;
    }
    let rect = centered(area, width, height);
    let (dark, light) = module_colors(theme);
    let style = Style::default().fg(dark).bg(light);
    let text: Vec<Line<'static>> = lines
        .into_iter()
        .take(usize::from(height))
        .map(|line| Line::from(Span::styled(line, style)))
        .collect();
    frame.render_widget(Paragraph::new(text).style(style), rect);
}

/// `(dark, light)` colours chosen from the theme background/foreground.
fn module_colors(theme: &Theme) -> (Color, Color) {
    if luma(theme.bg) <= luma(theme.fg) {
        (theme.bg, theme.fg)
    } else {
        (theme.fg, theme.bg)
    }
}

/// Rough luminance of a terminal colour for polarity selection.
fn luma(color: Color) -> u32 {
    match color {
        Color::Rgb(r, g, b) => 299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b),
        Color::Black => 0,
        Color::DarkGray => 64 * 1000,
        Color::Gray => 128 * 1000,
        Color::White => 255 * 1000,
        Color::Red => 76 * 1000,
        Color::Green => 150 * 1000,
        Color::Yellow => 226 * 1000,
        Color::Blue => 29 * 1000,
        Color::Magenta => 105 * 1000,
        Color::Cyan => 179 * 1000,
        Color::LightRed => 150 * 1000,
        Color::LightGreen => 200 * 1000,
        Color::LightYellow => 240 * 1000,
        Color::LightBlue => 100 * 1000,
        Color::LightMagenta => 180 * 1000,
        Color::LightCyan => 220 * 1000,
        Color::Reset => 128 * 1000,
        _ => 128 * 1000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_to_lines_uses_half_blocks() {
        let matrix = vec![
            vec![true, false, true],
            vec![true, false, false],
            vec![false, true, true],
        ];
        assert_eq!(matrix_to_lines(&matrix), vec!["█ ▀", " ▀▀"]);
    }

    #[test]
    fn qr_matrix_is_square_with_quiet_zone() {
        let qr = build_qr("https://login.kugou.com/qrcode?appid=3116&clientver=11440")
            .expect("login URL should fit in a QR symbol");
        assert!(qr.size >= 21 + 2 * QUIET_ZONE);
        assert_eq!(qr.modules.len(), qr.size);
        assert!(qr.modules.iter().all(|row| row.len() == qr.size));
        for y in 0..qr.size {
            for x in 0..qr.size {
                if x < QUIET_ZONE
                    || y < QUIET_ZONE
                    || x >= qr.size - QUIET_ZONE
                    || y >= qr.size - QUIET_ZONE
                {
                    assert!(!qr.modules[y][x], "quiet zone at ({x}, {y}) is dark");
                }
            }
        }
    }
}
