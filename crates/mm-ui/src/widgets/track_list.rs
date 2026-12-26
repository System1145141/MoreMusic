//! Track table with sortable columns and keep-selection-visible scrolling.

use mm_core::{SortKey, Track};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{clamp_index, scroll_window, sort_glyph};
use crate::theme::Theme;
use crate::widgets::text;

/// Which columns to draw; narrow terminals can switch columns off.
#[derive(Debug, Clone, Copy)]
pub struct Columns {
    /// Show the row number.
    pub index: bool,
    /// Show the artist.
    pub artist: bool,
    /// Show the album.
    pub album: bool,
    /// Show the duration.
    pub duration: bool,
    /// Show the favourite marker.
    pub rating: bool,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            index: true,
            artist: true,
            album: true,
            duration: true,
            rating: true,
        }
    }
}

impl Columns {
    /// A narrower variant for medium widths.
    pub fn compact() -> Self {
        Self {
            index: true,
            artist: true,
            album: false,
            duration: true,
            rating: true,
        }
    }

    /// The smallest useful variant.
    pub fn minimal() -> Self {
        Self {
            index: false,
            artist: true,
            album: false,
            duration: true,
            rating: false,
        }
    }

    /// Pick a variant for the available width.
    pub fn for_width(width: u16) -> Self {
        if width >= 90 {
            Self::default()
        } else if width >= 54 {
            Self::compact()
        } else {
            Self::minimal()
        }
    }
}

const INDEX_W: u16 = 4;
const TIME_W: u16 = 6;
const STAR_W: u16 = 2;

/// Split a row width across the enabled columns; returns (title, artist, album).
pub fn text_widths(width: u16, cols: &Columns) -> (u16, u16, u16) {
    let mut left = width.saturating_sub(1);
    if cols.index {
        left = left.saturating_sub(INDEX_W);
    }
    if cols.duration {
        left = left.saturating_sub(TIME_W);
    }
    if cols.rating {
        left = left.saturating_sub(STAR_W);
    }
    let artist = if cols.artist {
        (left * 28 / 100).max(6).min(left)
    } else {
        0
    };
    left = left.saturating_sub(artist).saturating_sub(1);
    let album = if cols.album {
        (left * 26 / 100).max(6).min(left)
    } else {
        0
    };
    let title = left.saturating_sub(album).saturating_sub(1);
    (title.max(1), artist, album)
}

/// The header line, with a sort arrow on the active column.
pub fn header(
    width: u16,
    cols: &Columns,
    sort: SortKey,
    desc: bool,
    theme: &Theme,
) -> Line<'static> {
    let (tw, aw, bw) = text_widths(width, cols);
    let style = Style::default().fg(theme.dim).add_modifier(Modifier::BOLD);
    let mut spans: Vec<Span<'static>> = Vec::new();
    if cols.index {
        spans.push(Span::styled(format!("{:>3} ", "#"), style));
    }
    spans.push(Span::styled(
        format!(
            "{} {}",
            text::pad_right(&text::truncate("标题", usize::from(tw)), usize::from(tw)),
            sort_glyph(sort == SortKey::Title, desc)
        ),
        style,
    ));
    if cols.artist {
        spans.push(Span::styled(
            format!(
                " {} {}",
                text::pad_right(&text::truncate("艺术家", usize::from(aw)), usize::from(aw)),
                sort_glyph(sort == SortKey::Artist, desc)
            ),
            style,
        ));
    }
    if cols.album {
        spans.push(Span::styled(
            format!(
                " {} {}",
                text::pad_right(&text::truncate("专辑", usize::from(bw)), usize::from(bw)),
                sort_glyph(sort == SortKey::Album, desc)
            ),
            style,
        ));
    }
    if cols.duration {
        spans.push(Span::styled(
            format!(
                " {} {}",
                text::pad_left("时长", 5),
                sort_glyph(sort == SortKey::Duration, desc)
            ),
            style,
        ));
    }
    if cols.rating {
        spans.push(Span::styled(" ★", style));
    }
    Line::from(spans)
}

/// One row for a track.
pub fn row(
    number: usize,
    track: &Track,
    width: u16,
    cols: &Columns,
    theme: &Theme,
    playing: bool,
    selected: bool,
) -> Line<'static> {
    let (tw, aw, bw) = text_widths(width, cols);
    let base = if selected {
        theme.row_style(true)
    } else {
        Style::default().fg(theme.fg)
    };
    let dim = if selected { base } else { theme.dim_style() };
    let unsupported = mm_core::formats::track_is_unsupported_format(track);
    let mut spans: Vec<Span<'static>> = Vec::new();
    if cols.index {
        let glyph = if playing { "▶" } else { " " };
        spans.push(Span::styled(
            format!("{glyph}{:>2} ", number),
            if playing {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                dim
            },
        ));
    }
    let title = if unsupported {
        format!("⚠ {}", track.title)
    } else {
        track.title.clone()
    };
    spans.push(Span::styled(
        text::pad_right(&text::truncate(&title, usize::from(tw)), usize::from(tw)),
        if playing {
            Style::default().fg(theme.accent)
        } else if unsupported {
            Style::default().fg(theme.warning)
        } else {
            base
        },
    ));
    if cols.artist {
        spans.push(Span::styled(
            format!(
                " {}",
                text::pad_right(
                    &text::truncate(&track.artist, usize::from(aw)),
                    usize::from(aw)
                )
            ),
            dim,
        ));
    }
    if cols.album {
        spans.push(Span::styled(
            format!(
                " {}",
                text::pad_right(
                    &text::truncate(&track.album, usize::from(bw)),
                    usize::from(bw)
                )
            ),
            dim,
        ));
    }
    if cols.duration {
        spans.push(Span::styled(
            format!(" {:>5}", text::duration(track.duration_ms)),
            dim,
        ));
    }
    if cols.rating {
        spans.push(Span::styled(
            if track.rating > 0 {
                format!(" {}{}", "★", track.rating)
            } else {
                "  ".to_string()
            },
            Style::default().fg(theme.warning),
        ));
    }
    Line::from(spans)
}

/// One row for an online track; the rating column shows the online heart state.
#[allow(clippy::too_many_arguments)]
pub fn online_row(
    number: usize,
    track: &Track,
    width: u16,
    cols: &Columns,
    theme: &Theme,
    playing: bool,
    selected: bool,
    liked: bool,
    pending: bool,
) -> Line<'static> {
    let (tw, aw, bw) = text_widths(width, cols);
    let base = if selected {
        theme.row_style(true)
    } else {
        Style::default().fg(theme.fg)
    };
    let dim = if selected { base } else { theme.dim_style() };
    let mut spans: Vec<Span<'static>> = Vec::new();
    if cols.index {
        let glyph = if playing { "▶" } else { " " };
        spans.push(Span::styled(
            format!("{glyph}{:>2} ", number),
            if playing {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                dim
            },
        ));
    }
    spans.push(Span::styled(
        text::pad_right(
            &text::truncate(&track.title, usize::from(tw)),
            usize::from(tw),
        ),
        if playing {
            Style::default().fg(theme.accent)
        } else {
            base
        },
    ));
    if cols.artist {
        spans.push(Span::styled(
            format!(
                " {}",
                text::pad_right(
                    &text::truncate(&track.artist, usize::from(aw)),
                    usize::from(aw)
                )
            ),
            dim,
        ));
    }
    if cols.album {
        spans.push(Span::styled(
            format!(
                " {}",
                text::pad_right(
                    &text::truncate(&track.album, usize::from(bw)),
                    usize::from(bw)
                )
            ),
            dim,
        ));
    }
    if cols.duration {
        spans.push(Span::styled(
            format!(" {:>5}", text::duration(track.duration_ms)),
            dim,
        ));
    }
    if cols.rating {
        let (glyph, style) = if pending {
            ("…", theme.dim_style())
        } else if liked {
            ("♥", Style::default().fg(theme.accent))
        } else {
            ("♡", theme.dim_style())
        };
        spans.push(Span::styled(format!(" {glyph}"), style));
    }
    Line::from(spans)
}

/// Compact one-line row used by plain online lists (search hits, daily, FM).
///
/// liked = Some((is_liked, pending)); None hides the heart column.
pub fn plain_remote_row(
    title: &str,
    meta: &str,
    width: u16,
    theme: &Theme,
    selected: bool,
    playing: bool,
    liked: Option<(bool, bool)>,
) -> Line<'static> {
    let marker = if playing { "▶ " } else { "" };
    let prefix_width = text::width(marker) + usize::from(liked.is_some()) * 2;
    let meta_width = text::width(meta).min(usize::from(width) / 2);
    let room = usize::from(width)
        .saturating_sub(prefix_width)
        .saturating_sub(meta_width)
        .saturating_sub(2);
    let style = if selected {
        theme.row_style(true)
    } else {
        Style::default().fg(theme.fg)
    };
    let text_style = if playing {
        Style::default().fg(theme.accent)
    } else {
        style
    };
    let mut spans = Vec::new();
    if playing {
        spans.push(Span::styled(marker, Style::default().fg(theme.accent)));
    }
    if let Some((is_liked, pending)) = liked {
        let (glyph, glyph_style) = if pending {
            ("… ", style)
        } else if is_liked {
            ("♥ ", Style::default().fg(theme.accent))
        } else {
            ("♡ ", theme.dim_style())
        };
        spans.push(Span::styled(glyph, glyph_style));
    }
    spans.push(Span::styled(
        text::pad_right(&text::truncate(title, room), room),
        text_style,
    ));
    spans.push(Span::styled(format!("  {meta}"), theme.dim_style()));
    Line::from(spans).style(style)
}

/// The row area under the column header, and its height.
pub fn table_body(area: Rect) -> (Rect, u16) {
    let inner = ratatui::widgets::Block::bordered().inner(area);
    let body = Rect::new(
        inner.x,
        inner.y.saturating_add(1),
        inner.width,
        inner.height.saturating_sub(1),
    );
    (body, body.height)
}

/// Visible (track index, row rectangle) pairs for the table.
pub fn row_rects(area: Rect, offset: usize, len: usize) -> Vec<(usize, Rect)> {
    let (body, visible) = table_body(area);
    let mut out = Vec::new();
    for row in 0..visible {
        let index = offset.saturating_add(usize::from(row));
        if index >= len {
            break;
        }
        out.push((index, Rect::new(body.x, body.y + row, body.width, 1)));
    }
    out
}

/// Resolve a terminal row to a track index, using the visible window.
pub fn row_at(area: Rect, offset: usize, len: usize, y: u16) -> Option<usize> {
    row_rects(area, offset, len)
        .into_iter()
        .find(|(_, rect)| rect.y == y)
        .map(|(index, _)| index)
}

/// Draw the table; returns the scroll offset actually used.
#[allow(clippy::too_many_arguments)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    tracks: &[Track],
    selection: usize,
    offset: usize,
    theme: &Theme,
    cols: &Columns,
    sort: SortKey,
    desc: bool,
    playing_id: Option<i64>,
    title: &str,
    focused: bool,
) -> usize {
    render_with_empty(
        frame,
        area,
        tracks,
        selection,
        offset,
        theme,
        cols,
        sort,
        desc,
        playing_id,
        title,
        focused,
        "暂无曲目 · 按 r 扫描音乐库",
    )
}

/// Like [`render`], with a caller supplied empty-state hint.
#[allow(clippy::too_many_arguments)]
pub fn render_with_empty(
    frame: &mut Frame,
    area: Rect,
    tracks: &[Track],
    selection: usize,
    offset: usize,
    theme: &Theme,
    cols: &Columns,
    sort: SortKey,
    desc: bool,
    playing_id: Option<i64>,
    title: &str,
    focused: bool,
    empty: &str,
) -> usize {
    if area.width == 0 || area.height == 0 {
        return 0;
    }
    let block = theme.block(title, focused);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new("").block(block).style(theme.base()), area);
    if inner.height == 0 || inner.width == 0 {
        return 0;
    }
    let header_area = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(
        Paragraph::new(header(inner.width, cols, sort, desc, theme)),
        header_area,
    );
    let body_y = inner.y + 1;
    let visible = inner.bottom().saturating_sub(body_y);
    if tracks.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(empty, theme.dim_style())))
                .alignment(Alignment::Center),
            Rect::new(inner.x, body_y + visible / 2, inner.width, 1),
        );
        return offset;
    }
    let selection = clamp_index(selection, tracks.len());
    let offset = scroll_window(offset, selection, usize::from(visible), tracks.len());
    for row_i in 0..visible {
        let index = offset + usize::from(row_i);
        if index >= tracks.len() {
            break;
        }
        let track = &tracks[index];
        let selected = index == selection;
        let playing = playing_id
            .map(|id| id != 0 && track.id.0 == id)
            .unwrap_or(false);
        let line = row(
            index + 1,
            track,
            inner.width,
            cols,
            theme,
            playing,
            selected,
        );
        let rect = Rect::new(inner.x, body_y + row_i, inner.width, 1);
        frame.render_widget(
            Paragraph::new(line).style(if selected {
                theme.row_style(true)
            } else {
                theme.base()
            }),
            rect,
        );
    }
    offset
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use mm_core::Track;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn tracks() -> Vec<Track> {
        (0..40)
            .map(|i| {
                let mut t = Track::default();
                t.id = mm_core::TrackId(i as i64 + 1);
                t.title = format!("曲目 {i}");
                t.artist = "歌手".to_string();
                t.album = "专辑".to_string();
                t.duration_ms = 180_000;
                t
            })
            .collect()
    }

    #[test]
    fn unsupported_rows_carry_a_warning_marker_and_colour() {
        let theme = Theme::dark();
        let mut ape = Track::local("/music/old.ape");
        ape.format = Some("ape".into());
        let line = row(1, &ape, 100, &Columns::default(), &theme, false, false);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains("⚠"), "{text}");
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.fg == Some(theme.warning)),
            "warning colour expected"
        );
        let mut flac = Track::local("/music/good.flac");
        flac.format = Some("flac".into());
        let line = row(1, &flac, 100, &Columns::default(), &theme, false, false);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(!text.contains("⚠"), "{text}");
    }

    #[test]
    fn headers_show_sort_indicator() {
        let theme = Theme::dark();
        let line = header(100, &Columns::default(), SortKey::Title, true, &theme);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains('▼'));
        let other = header(100, &Columns::default(), SortKey::Artist, false, &theme);
        let text2: String = other.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text2.contains('▲'));
        assert!(text2.contains("艺术家"));
    }

    #[test]
    fn duration_header_uses_display_width_not_char_count() {
        let theme = Theme::dark();
        let line = header(100, &Columns::default(), SortKey::Duration, false, &theme);
        let span = line
            .spans
            .iter()
            .find(|span| span.content.contains("时长"))
            .expect("duration header");
        // " " + pad_left(时长, 5) + " " + sort glyph = 8 display cells; using
        // `{:>5}` on a 2-char CJK word produced 10 and shifted later columns.
        assert_eq!(text::width(&span.content), 8, "{:?}", span.content);
    }

    #[test]
    fn column_widths_fit_the_row() {
        for width in [20u16, 40, 60, 100, 160] {
            for cols in [Columns::default(), Columns::compact(), Columns::minimal()] {
                let (t, a, b) = text_widths(width, &cols);
                let used = t
                    + a
                    + b
                    + u16::from(cols.index) * INDEX_W
                    + u16::from(cols.duration) * TIME_W
                    + u16::from(cols.rating) * STAR_W;
                assert!(used <= width + 2, "width {width} used {used}");
            }
        }
    }

    #[test]
    fn scrolling_keeps_selection_visible() {
        let theme = Theme::dark();
        let list = tracks();
        let backend = TestBackend::new(80, 12);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let mut used = 0;
        terminal
            .draw(|frame| {
                used = render(
                    frame,
                    frame.area(),
                    &list,
                    30,
                    0,
                    &theme,
                    &Columns::default(),
                    SortKey::Title,
                    false,
                    None,
                    "曲目",
                    true,
                );
            })
            .expect("draw");
        assert!(used > 0);
        assert!(used <= 30);
    }

    #[test]
    fn empty_list_renders_hint() {
        let theme = Theme::dark();
        let backend = TestBackend::new(60, 8);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                render(
                    frame,
                    frame.area(),
                    &[],
                    0,
                    0,
                    &theme,
                    &Columns::default(),
                    SortKey::Title,
                    false,
                    None,
                    "曲目",
                    false,
                );
            })
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let text: String = (0..8u16)
            .map(|y| {
                (0..60u16)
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
        assert!(text.contains("暂无曲目"));
    }

    #[test]
    fn rating_column_marks_favourites() {
        let theme = Theme::dark();
        let mut track = Track::default();
        track.title = "A".to_string();
        track.rating = 5;
        let line = row(1, &track, 100, &Columns::default(), &theme, false, false);
        let text: String = line.spans.iter().map(|s| s.content.to_string()).collect();
        assert!(text.contains('★'));
    }
}
