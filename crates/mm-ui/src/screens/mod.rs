//! Screen renderers. Each screen draws one body area; overlays live in the
//! crate root so every screen can be covered by dialogs and help.

pub mod account;
pub mod eq;
pub mod help;
pub mod home;
pub mod library;
pub mod lyrics;
pub mod now_playing;
pub mod online;
pub mod player;
pub mod queue;
pub mod scan;
pub mod search;
pub mod settings;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;

use crate::state::{AppState, Screen};
use crate::theme::Theme;

/// Vertical split with a fixed number of rows on top; the bottom takes the rest.
pub(crate) fn vsplit(area: Rect, top: u16) -> (Rect, Rect) {
    let top = top.min(area.height);
    (
        Rect::new(area.x, area.y, area.width, top),
        Rect::new(area.x, area.y + top, area.width, area.height - top),
    )
}

/// Vertical split with a fixed number of rows at the bottom.
pub(crate) fn vsplit_bottom(area: Rect, bottom: u16) -> (Rect, Rect) {
    let bottom = bottom.min(area.height);
    let top = area.height - bottom;
    (
        Rect::new(area.x, area.y, area.width, top),
        Rect::new(area.x, area.y + top, area.width, bottom),
    )
}

/// Horizontal split with a fixed left column width.
pub(crate) fn hsplit(area: Rect, left: u16) -> (Rect, Rect) {
    let left = left.min(area.width);
    (
        Rect::new(area.x, area.y, left, area.height),
        Rect::new(area.x + left, area.y, area.width - left, area.height),
    )
}

/// Horizontal split with a percentage width for the left column.
pub(crate) fn hsplit_pct(area: Rect, percent: u16) -> (Rect, Rect) {
    let left = area.width.saturating_mul(percent.min(100)) / 100;
    hsplit(area, left)
}

/// Paint a titled panel background and return its inner area.
pub(crate) fn pane(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    focused: bool,
    theme: &Theme,
) -> Rect {
    if area.width == 0 || area.height == 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let block = theme.block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    inner
}

/// Draw one floating tool window's content with the same renderer the tool has
/// as a full screen, laid out inside `area`.
pub fn render_window(frame: &mut Frame, area: Rect, screen: Screen, state: &mut AppState) {
    match screen {
        Screen::Search => search::render(frame, area, state),
        Screen::Queue => queue::render(frame, area, state),
        Screen::Eq => eq::render(frame, area, state),
        Screen::Settings => settings::render(frame, area, state),
        Screen::Account => account::render(frame, area, state),
        Screen::Help => help::render(frame, area, state),
        _ => {}
    }
}

/// Draw the screen currently selected in the state.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    match state.screen {
        Screen::Home => home::render(frame, area, state),
        Screen::Library | Screen::Favorites | Screen::History | Screen::Playlists => {
            library::render(frame, area, state)
        }
        Screen::Search => search::render(frame, area, state),
        Screen::Queue => queue::render(frame, area, state),
        Screen::Player | Screen::Lyrics | Screen::NowPlaying => {
            now_playing::render(frame, area, state)
        }
        Screen::Eq => eq::render(frame, area, state),
        Screen::Online => online::render(frame, area, state),
        Screen::Account => account::render(frame, area, state),
        Screen::Settings => settings::render(frame, area, state),
        Screen::Help => help::render(frame, area, state),
        Screen::Scan => scan::render(frame, area, state),
    }
}
