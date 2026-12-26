//! Bottom player bar: square thumbnail, title/artist, transport, progress,
//! volume and an optional status/hints row.
//!
//! Geometry is shared with the mouse hit map, so a click on the cover, the
//! progress bar or the volume readout lands exactly where it is painted.

use mm_core::{PlaybackState, RepeatMode};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::AppState;
use crate::theme::StatusKind;
use crate::widgets::{cover, progress, text};

/// Width of the square thumbnail, in cells.
pub const THUMB_WIDTH: u16 = 4;
/// Height of the square thumbnail, in cells (4 x 2 at the usual 10 x 20 cell).
pub const THUMB_HEIGHT: u16 = 2;
/// Width reserved for the transport glyphs.
const TRANSPORT_WIDTH: u16 = 9;
/// Width reserved for the volume readout.
const VOLUME_WIDTH: u16 = 9;
/// Width reserved for the loop (repeat) button, in cells.
const REPEAT_WIDTH: u16 = 4;

/// Height of the player bar for a terminal height.
pub fn bar_height(terminal_height: u16) -> u16 {
    if terminal_height >= 26 { 3 } else { 2 }
}

/// Clickable regions of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hits {
    /// Thumbnail, title and artist: opens the now-playing page.
    pub cover: Rect,
    /// Previous / play / next glyphs.
    pub transport: Rect,
    /// The loop button: cycles the repeat mode.
    pub repeat: Rect,
    /// The progress bar itself (labels excluded).
    pub progress: Rect,
    /// Volume readout.
    pub volume: Rect,
    /// The status row, when the bar has three rows.
    pub status: Rect,
}

struct Parts {
    thumb: Rect,
    title: Rect,
    artist: Option<Rect>,
    transport: Rect,
    repeat: Rect,
    progress: Rect,
    volume: Rect,
    status: Option<Rect>,
}

fn parts(area: Rect) -> Parts {
    let rows = area.height;
    // The 2-row bar still has room for the 4x2 thumbnail on wide terminals;
    // the title and controls already leave the first four columns free.
    let thumb_w = if area.width >= 70 { THUMB_WIDTH } else { 0 };
    let text_x = area.x + if thumb_w > 0 { thumb_w + 2 } else { 1 };
    let volume_x = area.right().saturating_sub(VOLUME_WIDTH + 1);
    let title = Rect::new(text_x, area.y, volume_x.saturating_sub(text_x), 1);
    let controls_y = area.y + 1;
    let volume_y = if rows >= 3 { controls_y } else { area.y };
    let volume = Rect::new(volume_x, volume_y, VOLUME_WIDTH, 1);
    let progress_right = if rows >= 3 { volume_x } else { area.right() };
    let (artist, transport, repeat, progress_rect, status) = if rows >= 3 {
        let artist_w = 18.min(
            title
                .width
                .saturating_sub(TRANSPORT_WIDTH + REPEAT_WIDTH + 2),
        );
        let artist = Rect::new(text_x, controls_y, artist_w, 1);
        let transport = Rect::new(artist.right(), controls_y, TRANSPORT_WIDTH, 1);
        let repeat = loop_rect(transport, progress_right);
        let progress_rect = progress_rect_at(controls_y, repeat, progress_right);
        (
            Some(artist),
            transport,
            repeat,
            progress_rect,
            Some(Rect::new(area.x, area.y + 2, area.width, 1)),
        )
    } else {
        let transport = Rect::new(text_x, controls_y, TRANSPORT_WIDTH, 1);
        let repeat = loop_rect(transport, progress_right);
        let progress_rect = progress_rect_at(controls_y, repeat, progress_right);
        (None, transport, repeat, progress_rect, None)
    };
    let thumb = Rect::new(area.x + 1, area.y, thumb_w, THUMB_HEIGHT.min(rows));
    Parts {
        thumb,
        title,
        artist,
        transport,
        repeat,
        progress: progress_rect,
        volume,
        status,
    }
}

/// The loop button sits between the transport glyphs and the progress bar.
///
/// Its width is fixed for every mode, so cycling the mode never shifts the
/// progress bar (or the mouse rect that seeks it) under the cursor.
fn loop_rect(transport: Rect, progress_right: u16) -> Rect {
    let x = transport.right() + 1;
    Rect::new(
        x,
        transport.y,
        REPEAT_WIDTH.min(progress_right.saturating_sub(x)),
        1,
    )
}

/// One cell of gap after the loop button, then the rest of the row.
fn progress_rect_at(row_y: u16, repeat: Rect, progress_right: u16) -> Rect {
    let x = repeat.right() + 1;
    Rect::new(x, row_y, progress_right.saturating_sub(x), 1)
}

/// Regions of the bar that the mouse can target.
pub fn hits(area: Rect, state: &AppState) -> Hits {
    let p = parts(area);
    let cover = Rect::new(
        area.x,
        area.y,
        p.title.right().saturating_sub(area.x),
        p.thumb.height.max(1),
    );
    Hits {
        cover,
        transport: p.transport,
        repeat: p.repeat,
        progress: progress::bar_rect(p.progress, &state.now),
        volume: p.volume,
        status: p.status.unwrap_or(Rect::new(area.x, area.y, 0, 0)),
    }
}

/// Draw the bar.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    frame.render_widget(
        Paragraph::new("").style(theme.status_style(StatusKind::Info)),
        area,
    );
    let p = parts(area);
    if p.thumb.width > 0 && p.thumb.height > 0 {
        cover::render_small(
            frame,
            p.thumb,
            &mut state.cover,
            state.picker.as_ref(),
            &theme,
        );
    }
    let track = state.now.track.as_ref();
    let title = track
        .map(|item| item.title.clone())
        .unwrap_or_else(|| "未播放".to_string());
    let artist = track.map(|item| item.artist.clone()).unwrap_or_default();
    let title_line = if p.artist.is_some() {
        Line::from(Span::styled(
            text::truncate(&title, usize::from(p.title.width)),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(vec![
            Span::styled(
                text::truncate(&title, usize::from(p.title.width)),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "  {}",
                    text::truncate(&artist, usize::from(p.title.width) / 2)
                ),
                theme.dim_style(),
            ),
        ])
    };
    frame.render_widget(Paragraph::new(title_line), p.title);
    if let Some(artist_area) = p.artist {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                text::truncate(&artist, usize::from(artist_area.width)),
                theme.dim_style(),
            ))),
            artist_area,
        );
    }
    let toggle = match state.now.state {
        PlaybackState::Playing => "⏸",
        _ => "▶",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" ⏮  {toggle}  ⏭ "),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))),
        p.transport,
    );
    // The loop button: dim when looping is off, accent when one of the loop
    // modes is active. The width is padded, not truncated, so the glyph never
    // shifts the progress bar.
    let loop_style = if state.repeat == RepeatMode::Off {
        theme.dim_style()
    } else {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text::pad_right(
                &format!(" {} ", state.repeat.glyph()),
                usize::from(p.repeat.width),
            ),
            loop_style,
        ))),
        p.repeat,
    );
    progress::render(frame, p.progress, &state.now, &theme);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                "{} {:>3}%",
                if state.now.muted { "🔇" } else { "🔊" },
                (state.now.volume.clamp(0.0, 1.0) * 100.0).round() as u32
            ),
            theme.dim_style(),
        )))
        .alignment(ratatui::layout::Alignment::Right),
        p.volume,
    );
    if let Some(status) = p.status {
        let mut spans = vec![
            Span::styled(
                format!(" {} ", state.screen.title()),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "│ {} │ {}",
                    if state.eq.settings.enabled {
                        "EQ 开"
                    } else {
                        "EQ 关"
                    },
                    state.device.as_deref().unwrap_or("默认设备")
                ),
                theme.dim_style(),
            ),
        ];
        if let Some(quality) = state.stream_quality.as_deref() {
            spans.push(Span::styled(
                format!(" │ {quality} "),
                Style::default().fg(theme.success),
            ));
        }
        if let Some(sleep) = state.sleep_label() {
            spans.push(Span::styled(
                format!(" │ {sleep} "),
                Style::default().fg(theme.warning),
            ));
        }
        if let Some(cast_label) = crate::widgets::status_bar::cast_status_label(state) {
            spans.push(Span::styled(
                format!(" │ {cast_label} "),
                Style::default().fg(theme.accent),
            ));
        }
        if let Some(scan) = &state.scan
            && scan.is_busy()
        {
            spans.push(Span::styled(
                format!(" │ 扫描 {}% ", scan.percent()),
                Style::default().fg(theme.warning),
            ));
        }
        spans.push(Span::styled(
            format!(" │ {}", text::truncate(&state.status, 40)),
            theme.dim_style(),
        ));
        if state.show_hints && area.width > 100 {
            spans.push(Span::styled(
                " │ ? 帮助  / 搜索  q 退出 ",
                theme.dim_style(),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn paint(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .filter_map(|x| {
                        buffer
                            .cell((x, y))
                            .and_then(|cell| cell.symbol().chars().next())
                            .filter(|ch| *ch != ' ')
                            .map(|ch| ch.to_string())
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("|")
    }

    #[test]
    fn bar_height_and_thumbnail_follow_the_shell() {
        assert_eq!(bar_height(24), 2);
        assert_eq!(bar_height(26), 3);
        let two = parts(Rect::new(0, 0, 80, 2));
        assert_eq!(
            (two.thumb.width, two.thumb.height),
            (4, 2),
            "an 80x24 terminal keeps the thumbnail in the 2-row bar"
        );
        assert_eq!(two.title.x, 6, "title starts after the thumbnail and gap");
        assert!(two.artist.is_none());
        assert!(two.status.is_none());
        assert!(two.title.width > 0);
        assert!(two.repeat.right() <= two.progress.right());
        let narrow = parts(Rect::new(0, 0, 60, 2));
        assert_eq!(narrow.thumb.width, 0);
        assert_eq!(narrow.title.x, 1);
        let three = parts(Rect::new(0, 0, 120, 3));
        assert_eq!((three.thumb.width, three.thumb.height), (4, 2));
        assert!(three.status.is_some());
        assert_eq!(three.volume.y, three.transport.y);
    }

    #[test]
    fn loop_button_sits_between_transport_and_progress() {
        let mut state = AppState::demo();
        let area = Rect::new(0, 0, 120, 3);
        let p = parts(area);
        assert_eq!(
            p.repeat.x,
            p.transport.right() + 1,
            "no gap after transport"
        );
        assert_eq!(p.repeat.width, REPEAT_WIDTH);
        assert_eq!(
            p.progress.x,
            p.repeat.right() + 1,
            "progress must follow the button"
        );
        assert_eq!(p.repeat.y, p.transport.y);

        // The rect is identical for every mode, so clicking it repeatedly never
        // depends on what the button currently shows, and the progress bar (and
        // its seek target) never shifts under the cursor.
        let mut widths = Vec::new();
        for mode in [
            RepeatMode::Off,
            RepeatMode::All,
            RepeatMode::One,
            RepeatMode::Shuffle,
        ] {
            state.repeat = mode;
            let hits = hits(area, &state);
            assert_eq!(hits.repeat, p.repeat, "mode {mode:?} moved the loop button");
            widths.push(hits.repeat.width);
        }
        assert!(widths.iter().all(|w| *w == REPEAT_WIDTH), "{widths:?}");
    }

    #[test]
    fn loop_button_survives_a_narrow_bar() {
        // 40 columns: no thumbnail, no artist, and the row is tight. The button
        // must still exist (or collapse to zero) without stealing the progress
        // bar's cells or overlapping the transport glyphs.
        let mut state = AppState::demo();
        let area = Rect::new(0, 0, 40, 2);
        let p = parts(area);
        assert!(p.repeat.x >= p.transport.right(), "overlaps transport");
        assert!(p.repeat.right() <= p.progress.right(), "overlaps progress");
        let hits = hits(area, &state);
        assert!(hits.transport.right() <= hits.repeat.x);
        state.repeat = RepeatMode::All;
        assert_eq!(parts(area).repeat, p.repeat);
    }

    #[test]
    fn loop_button_paints_the_current_mode() {
        let mut state = AppState::demo();
        for (mode, glyph) in [
            (RepeatMode::Off, "→"),
            (RepeatMode::All, "↻"),
            (RepeatMode::One, "↻1"),
            (RepeatMode::Shuffle, "🔀"),
        ] {
            state.repeat = mode;
            let row = paint(&mut state, 120, 3);
            assert!(
                row.contains(glyph),
                "the bar must show {glyph} for {mode:?}: {row}"
            );
        }
    }
}
