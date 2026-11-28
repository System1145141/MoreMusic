//! Queue screen: the play queue with a hint row.

use mm_core::SortKey;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::AppState;
use crate::widgets::{self, track_list};

use super::vsplit_bottom;

/// Draw the queue screen.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let (list_area, foot) = vsplit_bottom(area, 1);
    let cols = track_list::Columns::for_width(list_area.width);
    let playing = state.now.track.as_ref().map(|track| track.id.0);
    let title = format!("播放队列 ({})", state.queue.len());
    let offset = track_list::render(
        frame,
        list_area,
        &state.queue,
        state.queue_selection,
        state.queue_offset,
        &theme,
        &cols,
        SortKey::Title,
        false,
        playing,
        &title,
        true,
    );
    state.queue_offset = offset;
    let hints = [
        widgets::Hint {
            key: "Enter",
            label: "播放",
        },
        widgets::Hint {
            key: "d",
            label: "移除",
        },
        widgets::Hint {
            key: "J/K",
            label: "移动",
        },
        widgets::Hint {
            key: "c",
            label: "清空",
        },
        widgets::Hint {
            key: "Esc",
            label: "返回",
        },
    ];
    let mut spans = vec![Span::styled(" ", Style::default())];
    spans.extend(widgets::hint_spans(&hints, &theme));
    frame.render_widget(Paragraph::new(Line::from(spans)), foot);
}
