//! Equalizer screen: 31 bands, effect sliders and the advanced tab.

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::state::AppState;
use crate::widgets::eq_panel;

/// Draw the equalizer screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    eq_panel::render_with_spatial(frame, area, &state.eq, &state.config.spatial, &theme);
    if state.eq.share_buffer.is_some() {
        eq_panel::render_share(frame, area, &state.eq, &theme);
    }
}
