//! Lyrics screen: centred lines with karaoke highlighting and translation.

use mm_core::LyricLine;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::state::{AppState, LyricOrigin, LyricsStatus, clamp_index};
use crate::theme::Theme;
use crate::widgets::text;

use super::pane;

/// The lyric text area: the pane minus the reserved footer row.
pub fn body_rect(inner: Rect) -> Rect {
    Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    }
}

/// The reserved hint row under the lyrics.
pub fn footer_rect(inner: Rect) -> Rect {
    Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1)
}

/// The line the window is centred on: the playing line while following, else
/// the cursor the user moved to.
pub fn anchor(state: &AppState) -> usize {
    let total = state.lyrics.lines.len();
    if total == 0 {
        return 0;
    }
    if state.lyrics_follow {
        state
            .lyrics
            .active_index(state.now.position_ms)
            .unwrap_or(0)
            .min(total - 1)
    } else {
        clamp_index(state.lyrics_selection, total)
    }
}

/// Whether a line's translation row is drawn under it.
///
/// Lines without a translation keep a single row, so a translation toggle
/// never opens blank gaps between lines and the spacing stays consistent.
pub fn shows_translation(line: &LyricLine, show_translation: bool) -> bool {
    show_translation
        && line
            .translation
            .as_deref()
            .is_some_and(|translation| !translation.trim().is_empty())
}

/// Whether a line's romanization (音译) sub-row is drawn under it (M5-01).
pub fn shows_romanization(line: &LyricLine, show_romanization: bool) -> bool {
    show_romanization
        && line
            .romanization
            .as_deref()
            .is_some_and(|romanization| !romanization.trim().is_empty())
}

/// Rows a lyric line occupies: 1, plus one for translation and one for
/// romanization when enabled and present.
pub fn line_height(line: &LyricLine, show_translation: bool, show_romanization: bool) -> u16 {
    1 + u16::from(shows_translation(line, show_translation))
        + u16::from(shows_romanization(line, show_romanization))
}

/// Palette for lyric rendering chosen by `lyrics.theme` (M5-05).
///
/// No skin system or animation: just four small fixed palettes that recolour
/// the reading column while keeping karaoke highlighting and sub-lines.
#[derive(Debug, Clone, Copy)]
pub struct LyricPalette {
    /// Highlighted part of the active line.
    pub active: Style,
    /// Not-yet-sung part of the active line.
    pub active_rest: Style,
    /// Manually selected (non-active) line.
    pub cursor: Style,
    /// Other lines.
    pub inactive: Style,
    /// Translation row.
    pub translation: Style,
    /// Romanization row.
    pub romanization: Style,
}

impl LyricPalette {
    /// Palette for the configured theme key ("theme" | "high-contrast" |
    /// "warm" | "mono"); unknown values fall back to the global theme.
    pub fn for_key(key: &str, theme: &Theme) -> Self {
        let dim = theme.dim_style();
        let italic_dim = dim.add_modifier(Modifier::ITALIC);
        match key.trim().to_ascii_lowercase().as_str() {
            "high-contrast" => Self {
                active: Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                active_rest: Style::default().fg(Color::White),
                cursor: Style::default()
                    .fg(Color::Black)
                    .bg(Color::White)
                    .add_modifier(Modifier::BOLD),
                inactive: Style::default().fg(Color::White),
                translation: Style::default().fg(Color::White),
                romanization: Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::ITALIC),
            },
            "warm" => Self {
                active: Style::default()
                    .fg(Color::Rgb(255, 190, 90))
                    .add_modifier(Modifier::BOLD),
                active_rest: Style::default().fg(Color::Rgb(230, 190, 140)),
                cursor: Style::default()
                    .fg(Color::Rgb(255, 225, 170))
                    .add_modifier(Modifier::BOLD),
                inactive: Style::default().fg(Color::Rgb(190, 165, 135)),
                translation: Style::default().fg(Color::Rgb(235, 170, 110)),
                romanization: Style::default()
                    .fg(Color::Rgb(200, 165, 130))
                    .add_modifier(Modifier::ITALIC),
            },
            "mono" => Self {
                active: Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
                active_rest: dim,
                cursor: Style::default()
                    .fg(theme.fg)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                inactive: dim,
                translation: italic_dim,
                romanization: italic_dim,
            },
            _ => Self {
                active: Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
                active_rest: Style::default().fg(theme.fg),
                cursor: Style::default()
                    .fg(theme.accent_alt)
                    .add_modifier(Modifier::BOLD),
                inactive: dim,
                translation: dim,
                romanization: italic_dim,
            },
        }
    }
}

/// First visible line and how many lines fit in `inner` (footer excluded).
///
/// The renderer and the mouse hit map both use this, so follow mode scrolls the
/// view and the clickable rows together. Heights are per line because lines
/// without a translation stay one row tall.
pub fn window(state: &AppState, inner: Rect) -> (usize, usize) {
    let total = state.lyrics.lines.len();
    if total == 0 {
        return (0, 0);
    }
    let height = usize::from(body_rect(inner).height);
    if height == 0 {
        return (0, 0);
    }
    let anchor = anchor(state).min(total - 1);
    let heights: Vec<usize> = state
        .lyrics
        .lines
        .iter()
        .map(|line| {
            usize::from(line_height(
                line,
                state.show_translation,
                state.show_romanization,
            ))
        })
        .collect();
    let half = height / 2;
    let mut first = anchor;
    let mut above = 0usize;
    while first > 0 && above + heights[first - 1] <= half {
        first -= 1;
        above += heights[first];
    }
    let mut rows = 0usize;
    let mut visible = 0usize;
    while first + visible < total {
        let line_rows = heights[first + visible];
        if rows + line_rows > height {
            break;
        }
        rows += line_rows;
        visible += 1;
    }
    // Near the end of the document, pull earlier lines in so the pane fills
    // from the top instead of leaving blank rows under the last lyric.
    while first > 0 {
        let line_rows = heights[first - 1];
        if rows + line_rows > height {
            break;
        }
        first -= 1;
        rows += line_rows;
        visible += 1;
    }
    // Past the last line the pane still has rows left; report them as one-row
    // slots so callers that treat `visible` as the window capacity keep
    // working (the renderer and hit map stop at the document end anyway).
    if first + visible == total {
        visible += height - rows;
    }
    (first, visible)
}

/// The hint row: width aware, with `Esc 返回` as the last resort.
fn footer_text(state: &AppState, width: usize) -> String {
    let mode = if state.lyrics_follow {
        "跟随中 · j/k 退出"
    } else {
        "手动 · j/k 选择"
    };
    // Least important hints go first so they are the ones dropped on narrow
    // terminals; the mode and the escape hint always stay.
    let mut parts: Vec<&str> = vec![
        mode,
        "s 搜索",
        "y 复制",
        "Y 全文",
        "e 导出",
        ",/. 偏移",
        "t 翻译",
        "Enter 跳转",
        "r 重新获取",
        "Esc 返回",
    ];
    let detail = match &state.lyrics_status {
        LyricsStatus::Loaded {
            origin: LyricOrigin::Online,
            detail,
        } if !detail.is_empty() => Some(detail.as_str()),
        _ => None,
    };
    let detail_cost = detail.map(|text| 3 + text::width(text)).unwrap_or(0);
    if text::width(&[mode, "Esc 返回"].join("  ")) + detail_cost > width {
        return text::truncate("Esc 返回", width);
    }
    while parts.len() > 2 && text::width(&parts.join("  ")) + detail_cost > width {
        parts.remove(1);
    }
    let mut out = parts.join("  ");
    if state.lyrics_track_offset_ms != 0 && text::width(&out) + 12 <= width {
        out.push_str(&format!(" · 单曲{:+}ms", state.lyrics_track_offset_ms));
    }
    if let Some(detail) = detail {
        let room = width.saturating_sub(text::width(&out) + 3);
        if room > 4 {
            out.push_str(" · ");
            out.push_str(&text::truncate(detail, room));
        }
    }
    text::truncate(&out, width)
}

/// Draw the lyrics screen: a centred 76-column reading column.
pub fn render(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = area.width.min(76);
    let x = area.x + (area.width - width) / 2;
    let column = Rect::new(x, area.y, width, area.height);
    render_pane(frame, column, state);
}

/// Draw the lyrics inside an already-placed pane, without re-centring.
///
/// The merged now-playing page passes its right-hand column; the legacy
/// lyrics screen wraps this in the centred 76-column column above.
pub fn render_pane(frame: &mut Frame, area: Rect, state: &mut AppState) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = state.theme;
    let inner = pane(frame, area, "歌词", true, &theme);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    render_inner(frame, inner, state);
}

fn render_inner(frame: &mut Frame, inner: Rect, state: &mut AppState) {
    let theme = state.theme;
    if state.lyrics.is_empty() {
        frame.render_widget(
            Paragraph::new(empty_lines(&state.lyrics_status, &theme, inner.width)),
            inner,
        );
        return;
    }
    let total = state.lyrics.lines.len();
    let cursor = if state.lyrics_follow {
        anchor(state)
    } else {
        clamp_index(state.lyrics_selection, total)
    };
    let position = state.now.position_ms;
    let active = state.lyrics.active_index(position);
    let (first, visible) = window(state, inner);
    let palette = LyricPalette::for_key(&state.config.lyrics.theme, &theme);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for row in 0..visible {
        let index = first + row;
        let Some(line) = state.lyrics.lines.get(index) else {
            break;
        };
        let is_cursor = index == cursor;
        let is_active = Some(index) == active;
        let mut spans: Vec<Span<'static>> = Vec::new();
        if is_active {
            if state.config.lyrics.karaoke {
                let highlighted = line.highlight_chars(state.lyrics.adjusted_position(position));
                for (char_index, ch) in line.text.chars().enumerate() {
                    let style = if char_index < highlighted {
                        palette.active
                    } else {
                        palette.active_rest
                    };
                    spans.push(Span::styled(ch.to_string(), style));
                }
            } else {
                // 逐字高亮 off: the active line is still standing out as a
                // whole, without per-character progress.
                spans.push(Span::styled(line.text.clone(), palette.active));
            }
        } else {
            let style = if is_cursor {
                palette.cursor
            } else {
                palette.inactive
            };
            spans.push(Span::styled(line.text.clone(), style));
        }
        let row_line = Line::from(spans).alignment(ratatui::layout::Alignment::Center);
        lines.push(if is_cursor {
            row_line.style(theme.row_style(true))
        } else {
            row_line
        });
        if shows_translation(line, state.show_translation) {
            let translation = line.translation.as_deref().unwrap_or_default();
            let translation_line = Line::from(Span::styled(
                text::truncate(translation, usize::from(inner.width)),
                palette.translation,
            ))
            .alignment(ratatui::layout::Alignment::Center);
            lines.push(if is_cursor {
                translation_line.style(theme.row_style(true))
            } else {
                translation_line
            });
        }
        if shows_romanization(line, state.show_romanization) {
            let romanization = line.romanization.as_deref().unwrap_or_default();
            let romanization_line = Line::from(Span::styled(
                text::truncate(romanization, usize::from(inner.width)),
                palette.romanization,
            ))
            .alignment(ratatui::layout::Alignment::Center);
            lines.push(if is_cursor {
                romanization_line.style(theme.row_style(true))
            } else {
                romanization_line
            });
        }
    }
    frame.render_widget(Paragraph::new(lines), body_rect(inner));
    let footer = footer_text(state, usize::from(inner.width));
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(footer, theme.dim_style())))
            .alignment(ratatui::layout::Alignment::Center),
        footer_rect(inner),
    );
}

/// Rows shown in place of the document when the current track has no lyrics.
fn empty_lines(status: &LyricsStatus, theme: &Theme, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width);
    match status {
        LyricsStatus::Loading => vec![Line::from(Span::styled(
            text::truncate("正在获取在线歌词…", width),
            theme.dim_style(),
        ))],
        LyricsStatus::Failed(error) => vec![
            Line::from(Span::styled(
                text::truncate("未找到歌词", width),
                Style::default().fg(theme.fg),
            )),
            Line::from(Span::styled(
                text::truncate(&format!("{error} · r 重试"), width),
                theme.dim_style(),
            )),
        ],
        LyricsStatus::Empty | LyricsStatus::Idle | LyricsStatus::Loaded { .. } => {
            vec![Line::from(Span::styled(
                text::truncate("暂无歌词 · r 在线获取 · l 返回播放页", width),
                theme.dim_style(),
            ))]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Screen;
    use mm_core::{LyricLine, Lyrics};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(state: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                let symbol = buffer[(x, y)].symbol();
                if symbol != " " {
                    out.push_str(symbol);
                }
            }
        }
        out
    }

    fn empty_state(status: LyricsStatus) -> AppState {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(Lyrics::default());
        state.set_lyrics_status(status);
        state
    }

    /// A document of `count` lines, four seconds apart.
    fn long_lyrics(count: usize) -> Lyrics {
        let mut lyrics = Lyrics::default();
        for index in 0..count {
            lyrics.lines.push(LyricLine {
                start_ms: index as u64 * 4_000,
                end_ms: index as u64 * 4_000 + 3_800,
                text: format!("第{index:02}行"),
                words: Vec::new(),
                translation: None,
                romanization: None,
            });
        }
        lyrics
    }

    #[test]
    fn every_status_renders_at_80x24() {
        let statuses = [
            LyricsStatus::Idle,
            LyricsStatus::Loading,
            LyricsStatus::Empty,
            LyricsStatus::Failed("网络超时".to_string()),
            LyricsStatus::Loaded {
                origin: LyricOrigin::Online,
                detail: "在线 KRC · 发如雪".to_string(),
            },
            LyricsStatus::Loaded {
                origin: LyricOrigin::Sidecar,
                detail: "同目录 LRC".to_string(),
            },
        ];
        for status in statuses {
            for (width, height) in [(80u16, 24u16), (160, 48)] {
                let mut state = empty_state(status.clone());
                let text = draw(&mut state, width, height);
                assert!(
                    !text.is_empty(),
                    "status {status:?} painted nothing at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn empty_state_text_differs_per_status() {
        let idle = draw(&mut empty_state(LyricsStatus::Idle), 80, 24);
        let loading = draw(&mut empty_state(LyricsStatus::Loading), 80, 24);
        let empty = draw(&mut empty_state(LyricsStatus::Empty), 80, 24);
        let failed = draw(
            &mut empty_state(LyricsStatus::Failed("网络超时".to_string())),
            80,
            24,
        );
        assert!(idle.contains("暂无歌词"), "idle hint missing: {idle}");
        assert!(
            idle.contains("在线获取"),
            "idle hint should advertise r: {idle}"
        );
        assert!(
            loading.contains("正在获取在线歌词"),
            "loading hint missing: {loading}"
        );
        assert!(
            failed.contains("未找到歌词"),
            "failed hint missing: {failed}"
        );
        assert!(
            failed.contains("网络超时") && failed.contains("重试"),
            "failed hint should carry the error and a retry key: {failed}"
        );
        assert_ne!(idle, loading);
        assert_ne!(idle, failed);
        assert_ne!(loading, failed);
        // Empty and Idle share the "no lyrics" wording by design.
        assert_eq!(idle, empty);
    }

    #[test]
    fn footer_mentions_refresh_and_trails_the_online_detail() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics_status(LyricsStatus::Loaded {
            origin: LyricOrigin::Online,
            detail: "在线 KRC · 发如雪".to_string(),
        });
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("重新获取"), "footer missing r hint: {text}");
        assert!(text.contains("在线"), "footer missing origin: {text}");
        assert!(
            text.contains("发如雪"),
            "footer should trail the online detail: {text}"
        );

        state.set_lyrics_status(LyricsStatus::Loaded {
            origin: LyricOrigin::Sidecar,
            detail: "同目录".to_string(),
        });
        let text = draw(&mut state, 80, 24);
        assert!(text.contains("重新获取"), "footer missing r hint: {text}");
        assert!(
            !text.contains("同目录"),
            "only online lyrics should trail a detail: {text}"
        );
    }

    #[test]
    fn follow_mode_scrolls_to_the_active_line() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(long_lyrics(40));
        state.now.position_ms = 80_000; // line 20
        assert!(state.lyrics_follow, "following is the default");
        assert_eq!(anchor(&state), 20);

        let text = draw(&mut state, 80, 24);
        assert!(text.contains("第20行"), "active line missing: {text}");
        assert!(
            !text.contains("第00行"),
            "following should have scrolled past the start: {text}"
        );
        assert!(
            text.contains("跟随中"),
            "footer should say it follows: {text}"
        );
    }

    #[test]
    fn manual_mode_stays_on_the_cursor() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(long_lyrics(40));
        state.now.position_ms = 4_000;
        state.lyrics_follow = false;
        state.lyrics_selection = 32;

        let text = draw(&mut state, 80, 24);
        assert_eq!(anchor(&state), 32);
        assert!(text.contains("第32行"), "cursor line missing: {text}");
        assert!(
            text.contains("手动"),
            "footer should say it is manual: {text}"
        );
        assert!(!text.contains("跟随中"));
    }

    #[test]
    fn footer_row_is_reserved_below_the_lyrics() {
        let inner = Rect::new(3, 4, 70, 20);
        let body = body_rect(inner);
        let footer = footer_rect(inner);
        assert_eq!(body.bottom(), footer.y);
        assert_eq!(footer.height, 1);
        assert_eq!(window(&AppState::demo(), inner).1, 19);
    }

    #[test]
    fn narrow_footer_keeps_the_escape_hint() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(long_lyrics(40));
        state.now.position_ms = 80_000;
        let text = draw(&mut state, 24, 24);
        assert!(text.contains("返回"), "escape hint vanished: {text}");
        assert!(
            !text.contains("跟随中"),
            "the long mode label should be dropped first: {text}"
        );
    }

    #[test]
    fn karaoke_setting_controls_the_per_character_highlight() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        let mut lyrics = mm_core::Lyrics::default();
        lyrics.lines.push(mm_core::LyricLine {
            start_ms: 0,
            end_ms: 4_000,
            text: "一二三四".to_string(),
            ..Default::default()
        });
        state.set_lyrics(lyrics);
        state.now.position_ms = 1_000; // 25% -> one or two characters lit
        state.config.lyrics.karaoke = true;
        assert!(
            has_two_styles(&mut state, 80, 24),
            "karaoke on highlights partially"
        );

        state.config.lyrics.karaoke = false;
        assert!(
            !has_two_styles(&mut state, 80, 24),
            "karaoke off shows the active line in one style"
        );
    }

    fn rows(state: &mut AppState, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn mixed_translation_lyrics() -> Lyrics {
        let mut lyrics = Lyrics::default();
        lyrics.lines.push(LyricLine {
            start_ms: 0,
            end_ms: 4_000,
            text: "Line one".to_string(),
            translation: Some("Trans one".to_string()),
            ..Default::default()
        });
        lyrics.lines.push(LyricLine {
            start_ms: 4_000,
            end_ms: 8_000,
            text: "Line two".to_string(),
            translation: None,
            ..Default::default()
        });
        lyrics.lines.push(LyricLine {
            start_ms: 8_000,
            end_ms: 12_000,
            text: "Line three".to_string(),
            translation: Some("Trans three".to_string()),
            ..Default::default()
        });
        lyrics
    }

    #[test]
    fn translation_rows_only_appear_for_lines_that_have_one() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(mixed_translation_lyrics());
        state.show_translation = true;
        state.now.position_ms = 0;

        let rows = rows(&mut state, 80, 24);
        let find = |needle: &str| {
            rows.iter()
                .position(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("missing {needle}: {rows:?}"))
        };
        let first = find("Line one");
        assert_eq!(find("Trans one"), first + 1);
        // The untranslated second line follows immediately, with no blank row.
        let second = find("Line two");
        assert_eq!(second, first + 2);
        assert_eq!(find("Line three"), second + 1);
        assert_eq!(find("Trans three"), second + 2);
    }

    #[test]
    fn translation_toggle_without_translations_keeps_the_layout() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(long_lyrics(40));
        state.now.position_ms = 80_000;
        let before = rows(&mut state, 80, 24);
        state.show_translation = true;
        let after = rows(&mut state, 80, 24);
        assert_eq!(before, after, "no translations means no layout change");
    }

    #[test]
    fn window_counts_mixed_row_heights() {
        let mut state = AppState::demo();
        state.navigate(Screen::Lyrics);
        state.set_lyrics(mixed_translation_lyrics());
        state.lyrics_follow = false;
        state.lyrics_selection = 0;
        let inner = Rect::new(0, 0, 70, 4); // 3 body rows
        state.show_translation = false;
        assert_eq!(window(&state, inner), (0, 3));

        state.show_translation = true;
        // Heights are 2, 1, 2: the first two lines fill all 3 rows and the
        // third no longer fits.
        assert_eq!(window(&state, inner), (0, 2));
    }

    /// True when some cell of the rendered lyrics body uses the accent colour
    /// while another uses the normal foreground (a partial highlight).
    fn has_two_styles(state: &mut AppState, width: u16, height: u16) -> bool {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let theme = state.theme;
        let mut accent = false;
        let mut normal = false;
        for y in 0..height {
            for x in 0..width {
                let cell = &buffer[(x, y)];
                if matches!(cell.symbol(), "一" | "二" | "三" | "四") {
                    if cell.fg == theme.accent {
                        accent = true;
                    } else if cell.fg == theme.fg {
                        normal = true;
                    }
                }
            }
        }
        accent && normal
    }
}

#[cfg(test)]
mod v050_lyrics_tests {
    use super::*;
    use crate::state::{AppState, Screen};
    use mm_core::{Config, LyricLine, Lyrics};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render_text(state: &mut AppState) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .expect("draw");
        let raw = (0..24u16)
            .map(|y| {
                (0..80u16)
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        raw.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn romanization_row_toggles_and_counts_in_line_height() {
        let mut line = LyricLine {
            start_ms: 0,
            end_ms: 2_000,
            text: "第一句".to_string(),
            translation: Some("line one".to_string()),
            romanization: Some("di yi ju".to_string()),
            ..Default::default()
        };
        assert!(shows_romanization(&line, true));
        assert!(!shows_romanization(&line, false));
        assert_eq!(line_height(&line, true, true), 3);
        assert_eq!(line_height(&line, true, false), 2);
        assert_eq!(line_height(&line, false, false), 1);
        line.romanization = Some("   ".to_string());
        assert!(
            !shows_romanization(&line, true),
            "blank romanization is hidden"
        );
        assert_eq!(line_height(&line, false, true), 1);
    }

    #[test]
    fn romanization_is_rendered_only_when_setting_is_on_and_present() {
        let mut state = AppState::with_config(None, &Config::default());
        state.navigate(Screen::Lyrics);
        let mut lyrics = Lyrics::default();
        lyrics.lines.push(LyricLine {
            start_ms: 0,
            end_ms: 4_000,
            text: "我们都说国语".to_string(),
            words: Vec::new(),
            translation: Some("we all speak mandarin".to_string()),
            romanization: Some("wo men dou shuo guo yu".to_string()),
        });
        lyrics.lines.push(LyricLine {
            start_ms: 4_000,
            end_ms: 8_000,
            text: "后来才知道".to_string(),
            ..Default::default()
        });
        state.set_lyrics(lyrics);
        state.show_translation = true;
        state.show_romanization = false;
        let hidden = render_text(&mut state);
        assert!(hidden.contains("我们都说国语"), "{hidden}");
        assert!(hidden.contains("weallspeakmandarin"), "{hidden}");
        assert!(
            !hidden.contains("womendoushuoguoyu"),
            "romanization hidden when off"
        );
        state.show_romanization = true;
        let shown = render_text(&mut state);
        assert!(
            shown.contains("womendoushuoguoyu"),
            "romanization visible when on"
        );
        // Second line without romanization/translation stays a single row.
        assert!(shown.contains("后来才知道"));
    }

    #[test]
    fn lyric_palettes_follow_theme_choice() {
        let theme = Theme::default();
        let follow = LyricPalette::for_key("theme", &theme);
        assert_eq!(
            follow.active,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD)
        );
        assert_eq!(follow.inactive, theme.dim_style());

        let warm = LyricPalette::for_key("warm", &theme);
        assert_eq!(warm.active.fg, Some(Color::Rgb(255, 190, 90)));
        assert_ne!(warm.active, follow.active);

        let contrast = LyricPalette::for_key("high-contrast", &theme);
        assert!(
            contrast
                .active
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
        assert_ne!(contrast.inactive, follow.inactive);

        let mono = LyricPalette::for_key("mono", &theme);
        assert_eq!(mono.active.fg, Some(theme.fg));
        assert_eq!(mono.inactive, theme.dim_style());
        // Unknown keys fall back to the follow-theme palette.
        let unknown = LyricPalette::for_key("anything-else", &theme);
        assert_eq!(unknown.active, follow.active);
    }

    #[test]
    fn lyrics_render_at_80x24_in_every_theme_without_layout_panic() {
        let mut state = AppState::with_config(None, &Config::default());
        state.navigate(Screen::Lyrics);
        let mut lyrics = Lyrics::default();
        for idx in 0..30u64 {
            lyrics.lines.push(LyricLine {
                start_ms: idx * 3_000,
                end_ms: idx * 3_000 + 2_800,
                text: format!("第{idx:02}句歌词"),
                translation: Some(format!("line {idx}")),
                romanization: Some(format!("roman {idx}")),
                ..Default::default()
            });
        }
        state.set_lyrics(lyrics);
        state.show_translation = true;
        state.show_romanization = true;
        for key in ["theme", "high-contrast", "warm", "mono"] {
            state.config.lyrics.theme = key.to_string();
            let text = render_text(&mut state);
            assert!(
                text.contains("歌词"),
                "theme {key} must still show pane title: {text}"
            );
            assert!(
                text.contains("第00句歌词"),
                "theme {key} must render lyrics"
            );
        }
    }
}
