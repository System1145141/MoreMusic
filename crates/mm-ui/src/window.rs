//! Geometry and defaults for the floating tool windows.
//!
//! The six sidebar tools open as windows over the content area instead of
//! replacing the active screen. Everything here is pure layout math so the
//! renderer, the hit map and the keyboard layer agree on where a window is.

use ratatui::layout::Rect;

use crate::state::Screen;

/// The six sidebar tools that open as floating windows, in sidebar order.
pub const TOOLS: [Screen; 6] = [
    Screen::Search,
    Screen::Queue,
    Screen::Eq,
    Screen::Settings,
    Screen::Account,
    Screen::Help,
];

/// Minimum outer width of a window (borders included).
pub const MIN_WIDTH: u16 = 24;
/// Minimum outer height of a window (borders included).
pub const MIN_HEIGHT: u16 = 6;
/// Width of the title-bar close button (` ✕ `).
pub const CLOSE_WIDTH: u16 = 3;

/// Index of a tool in [`TOOLS`], or `None` for a full-page screen.
pub fn tool_index(screen: Screen) -> Option<usize> {
    TOOLS.iter().position(|tool| *tool == screen)
}

/// Default window size as percentages of the content area: `(width, height)`.
pub const fn default_percent(screen: Screen) -> (u16, u16) {
    match screen {
        Screen::Search => (70, 70),
        Screen::Queue => (45, 75),
        Screen::Eq => (85, 85),
        Screen::Settings => (80, 80),
        Screen::Account => (65, 75),
        Screen::Help => (70, 80),
        _ => (70, 70),
    }
}

/// Whether two rectangles share at least one cell.
pub fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// Default rectangle for `screen`: centred in `bounds` at its percentage size,
/// cascaded by two columns / one row at a time while it overlaps an open
/// window. Never leaves `bounds`.
pub fn default_rect(screen: Screen, bounds: Rect, occupied: &[Rect]) -> Rect {
    if bounds.width == 0 || bounds.height == 0 {
        return Rect::default();
    }
    let (percent_w, percent_h) = default_percent(screen);
    let width = (bounds.width * percent_w / 100)
        .max(MIN_WIDTH.min(bounds.width))
        .min(bounds.width);
    let height = (bounds.height * percent_h / 100)
        .max(MIN_HEIGHT.min(bounds.height))
        .min(bounds.height);
    let mut x = bounds.x + (bounds.width - width) / 2;
    let mut y = bounds.y + (bounds.height - height) / 2;
    let mut rect = Rect::new(x, y, width, height);
    for _ in 0..8 {
        if !occupied.iter().any(|other| overlaps(rect, *other)) {
            break;
        }
        let nx = x.saturating_add(2);
        let ny = y.saturating_add(1);
        if nx.saturating_add(width) > bounds.right() || ny.saturating_add(height) > bounds.bottom()
        {
            break;
        }
        x = nx;
        y = ny;
        rect = Rect::new(x, y, width, height);
    }
    rect
}

/// Clamp a stored rectangle into the content area.
///
/// A rectangle that cannot fit is shrunk to at least the minimum size and, when
/// even the minimum does not fit, fills the content area — the narrow-terminal
/// fallback.
pub fn fit(rect: Rect, bounds: Rect) -> Rect {
    if bounds.width == 0 || bounds.height == 0 {
        return Rect::default();
    }
    let width = rect
        .width
        .min(bounds.width)
        .max(MIN_WIDTH.min(bounds.width));
    let height = rect
        .height
        .min(bounds.height)
        .max(MIN_HEIGHT.min(bounds.height));
    let max_x = bounds.right().saturating_sub(width).max(bounds.x);
    let max_y = bounds.bottom().saturating_sub(height).max(bounds.y);
    let x = rect.x.clamp(bounds.x, max_x);
    let y = rect.y.clamp(bounds.y, max_y);
    Rect::new(x, y, width, height)
}

/// Close button at the right end of the title bar.
pub fn close_rect(rect: Rect) -> Rect {
    if rect.width < 2 || rect.height == 0 {
        return Rect::default();
    }
    let width = CLOSE_WIDTH.min(rect.width.saturating_sub(2));
    Rect::new(rect.right().saturating_sub(width), rect.y, width, 1)
}

/// Title bar: the top border row without the close button.
pub fn title_rect(rect: Rect) -> Rect {
    if rect.width < 2 || rect.height == 0 {
        return Rect::default();
    }
    let close = close_rect(rect);
    Rect::new(rect.x, rect.y, close.x.saturating_sub(rect.x), 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_rect_is_centred_and_percentage_sized() {
        let bounds = Rect::new(24, 0, 156, 40);
        let rect = default_rect(Screen::Queue, bounds, &[]);
        assert_eq!(rect.width, bounds.width * 45 / 100);
        assert_eq!(rect.height, bounds.height * 75 / 100);
        assert!(rect.x >= bounds.x && rect.right() <= bounds.right());
        assert!(rect.y >= bounds.y && rect.bottom() <= bounds.bottom());
    }

    #[test]
    fn second_window_cascades_off_the_first() {
        let bounds = Rect::new(0, 0, 160, 48);
        let first = default_rect(Screen::Search, bounds, &[]);
        let second = default_rect(Screen::Help, bounds, &[first]);
        assert!(!overlaps(first, second) || second.x > first.x || second.y > first.y);
        assert_ne!(second.x, first.x, "cascade must move the window");
        assert!(second.right() <= bounds.right());
        assert!(second.bottom() <= bounds.bottom());
    }

    #[test]
    fn fit_fills_a_content_area_smaller_than_the_minimum() {
        let tiny = Rect::new(0, 0, 12, 4);
        let rect = fit(Rect::new(50, 10, 60, 20), tiny);
        assert_eq!(rect, tiny);
    }

    #[test]
    fn fit_clamps_stored_rect_into_bounds() {
        let bounds = Rect::new(24, 0, 100, 30);
        let rect = fit(Rect::new(200, 90, 80, 20), bounds);
        assert_eq!(rect.width, 80);
        assert_eq!(rect.height, 20);
        assert_eq!(rect.right(), bounds.right());
        assert_eq!(rect.bottom(), bounds.bottom());
    }

    #[test]
    fn close_button_sits_at_the_end_of_the_title_bar() {
        let rect = Rect::new(10, 5, 40, 20);
        let close = close_rect(rect);
        assert_eq!(close.y, rect.y);
        assert_eq!(close.right(), rect.right());
        assert_eq!(title_rect(rect).right(), close.x);
    }
}
