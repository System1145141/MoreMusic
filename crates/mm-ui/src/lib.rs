#![forbid(unsafe_code)]
//! MoreMusic terminal user interface: state, key handling and rendering.
//!
//! The crate owns no I/O. mm-app feeds it events through AppState and drives
//! the returned Actions; this crate turns the state into ratatui frames.

pub mod action;
pub mod keymap;
pub mod mouse;
pub mod screens;
pub mod state;
pub mod theme;
pub mod widgets;
pub mod window;

#[cfg(test)]
mod v060_tests;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui_image::picker::Picker;

pub use action::{
    Action, CastAction, EditCover, EditLyrics, LibraryAction, LoginAction, PlaylistImportAction,
    ProviderAction, SettingsEdit, SettingsKey, TagEditSubmission,
};
pub use keymap::{DEFAULT_BINDINGS, KeyChord, Keymap, handle_key, handle_paste};
pub use mouse::{MouseRuntime, Pane, TabKind, Target, build_hit_map, handle_mouse};
pub use state::{
    AccountField, AccountQrKind, AccountTab, AccountView, AdvancedItem, AdvancedKey, AppState,
    CastDeviceView, CastUiPhase, CastView, CommentFloor, CommentsModal, DayActivityView,
    DetailFocus, DetailKind, DialogConfirm, DialogKind, DialogState, EqPanel, EqTab, FmView,
    HistoryPage, ImportConflictPolicy, ImportItemStatus, ImportPreviewItem, ImportSourceKind,
    LibraryTab, LibraryView, ListeningStatsView, LyricOrigin, LyricsSearchFocus, LyricsSearchModal,
    LyricsStatus, MvModal, OnlineDetail, OnlineTab, OnlineView, PlaylistImportFocus,
    PlaylistImportModal, PlaylistImportStage, PurchasedKind, QUICK_ACTIONS, QrStatus, QrView,
    RecommendKind, ResumeHint, SavedAccountSummary, ScanPhase, ScanProgress, Screen, SearchTab,
    SearchView, SettingsSection, SettingsView, StatsRowView, TextEdit, clamp_index, heatmap_level,
    online_strip_tabs, scroll_window,
};
pub use theme::{StatusKind, THEME_KEYS, THEME_NAMES, Theme};
pub use widgets::cover::CoverState;
pub use widgets::scan_report::ScanReportView;

/// Crate name.
pub const CRATE: &str = "mm-ui";
/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Query the terminal for its image protocol, falling back to half blocks.
///
/// Call this once before entering the event loop; the query reads stdin and
/// must not run while keys are being consumed.
pub fn init_picker() -> Picker {
    match Picker::from_query_stdio() {
        Ok(picker) => picker,
        Err(_) => Picker::halfblocks(),
    }
}

/// Draw one frame: body, sidebar, now-playing pane, status bar and overlays.
pub fn render(frame: &mut Frame, state: &mut AppState) {
    let area = frame.area();
    state.viewport = area;
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Paragraph::new("").style(state.theme.base()), area);
    if area.width < 30 || area.height < 8 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "终端太小 · 请放大到至少 80x24",
                state.theme.dim_style(),
            ))),
            area,
        );
        return;
    }
    let bar_rows = widgets::player_bar::bar_height(area.height);
    let (body_area, bar_area) = split_bottom(area, bar_rows.min(area.height));
    let mut body = body_area;
    let theme = state.theme;
    if state.show_sidebar && body.width >= 80 {
        let width = if body.width >= 100 {
            widgets::sidebar::WIDTH
        } else {
            widgets::sidebar::COMPACT_WIDTH
        };
        let (side, rest) = split_left(body, width.min(body.width));
        widgets::sidebar::render(frame, side, state);
        body = rest;
    } else if state.show_sidebar && body.width < 80 {
        let (strip, rest) = split_top(body, 1.min(body.height));
        widgets::sidebar::render_section_bar(frame, strip, state);
        body = rest;
    }
    screens::render(frame, body, state);
    widgets::window::render(frame, body, state);
    if let Some((message, _)) = state.toast.clone() {
        render_toast(frame, body_area, &message, &theme);
    }
    // Help is a normal screen (`?` navigates to it), never an in-place overlay:
    // the old `help_visible` overlay path had no producer and is gone.
    if let Some(editor) = state.tag_editor.as_ref() {
        widgets::tag_editor::render(frame, area, editor, &theme);
    }
    if let Some(modal) = state.online.comments.as_ref() {
        widgets::online_modal::render_comments(frame, area, modal, &theme);
    }
    if let Some(modal) = state.online.mv.as_ref() {
        widgets::online_modal::render_mv(frame, area, modal, &theme);
    }
    if let Some(modal) = state.lyrics_search.as_ref() {
        widgets::lyrics_search::render(frame, area, modal, &theme);
    }
    if let Some(modal) = state.playlist_import.as_ref() {
        widgets::playlist_import::render(frame, area, modal, &theme);
    }
    if state.cast.picker_open {
        widgets::cast::render(frame, area, &state.cast, &theme);
    }
    let hint_visible = match state.active_screen() {
        Screen::Online => state.online.detail.is_some(),
        Screen::Playlists => state.library.playlist_open.is_some(),
        _ => false,
    };
    if hint_visible && let Some(hint) = state.resume_hint.as_ref() {
        render_resume_hint(frame, body_area, hint, &theme);
    }
    if let Some(report) = state.scan_report.as_mut() {
        widgets::scan_report::render(frame, area, report, &theme);
    }
    if let Some(dialog) = state.dialog.as_ref() {
        widgets::dialog::render(frame, area, dialog, &theme);
    }
    widgets::player_bar::render(frame, bar_area, state);
}

/// One-line "continue playback" hint for an open detail page (M5-08).
fn render_resume_hint(frame: &mut Frame, area: Rect, hint: &state::ResumeHint, theme: &Theme) {
    if area.width == 0 || area.height < 2 {
        return;
    }
    let message = format!(" ↻ {} · 按 C 继续播放 ", hint.label());
    let width = (widgets::text::width(&message) as u16).min(area.width);
    let rect = Rect::new(area.x, area.bottom().saturating_sub(2), width, 1);
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            widgets::text::truncate(&message, usize::from(width)),
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg),
        )))
        .style(theme.base()),
        rect,
    );
}

fn render_toast(frame: &mut Frame, area: Rect, message: &str, theme: &Theme) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let width = (widgets::text::width(message) as u16 + 4).min(area.width);
    let rect = Rect::new(
        area.right().saturating_sub(width),
        area.bottom().saturating_sub(1),
        width,
        1,
    );
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                " {} ",
                widgets::text::truncate(message, usize::from(width.saturating_sub(2)))
            ),
            Style::default()
                .fg(theme.highlight_fg)
                .bg(theme.highlight_bg),
        )))
        .style(theme.base()),
        rect,
    );
}

fn split_bottom(area: Rect, bottom: u16) -> (Rect, Rect) {
    let bottom = bottom.min(area.height);
    let top = area.height - bottom;
    (
        Rect::new(area.x, area.y, area.width, top),
        Rect::new(area.x, area.y + top, area.width, bottom),
    )
}

fn split_top(area: Rect, top: u16) -> (Rect, Rect) {
    let top = top.min(area.height);
    (
        Rect::new(area.x, area.y, area.width, top),
        Rect::new(area.x, area.y + top, area.width, area.height - top),
    )
}

fn split_left(area: Rect, left: u16) -> (Rect, Rect) {
    let left = left.min(area.width);
    (
        Rect::new(area.x, area.y, left, area.height),
        Rect::new(area.x + left, area.y, area.width - left, area.height),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn painted(state: &mut AppState, width: u16, height: u16) -> usize {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, state))
            .expect("draw frame");
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .iter()
            .filter(|cell| {
                let symbol = cell.symbol();
                !symbol.is_empty() && symbol != " " && symbol != "\u{0}"
            })
            .count()
    }

    fn assert_renders(state: &mut AppState, width: u16, height: u16, label: &str) {
        let cells = painted(state, width, height);
        assert!(
            cells > 10,
            "{label} at {width}x{height} painted only {cells}"
        );
    }

    #[test]
    fn every_screen_renders_at_80x24_and_160x48() {
        for screen in Screen::ALL {
            for (width, height) in [(80u16, 24u16), (160, 48)] {
                let mut state = AppState::demo();
                state.navigate(screen);
                assert_renders(&mut state, width, height, screen.title());
            }
        }
    }

    #[test]
    fn now_playing_renders_with_the_sidebar_and_player_bar() {
        for (width, height) in [(80u16, 24u16), (160, 48)] {
            let mut state = AppState::demo();
            state.show_sidebar = true;
            state.show_spectrum = true;
            state.navigate(Screen::NowPlaying);
            assert_renders(&mut state, width, height, "now playing");
        }
    }

    #[test]
    fn narrow_shell_uses_a_section_strip() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.navigate(Screen::Home);
        assert_renders(&mut state, 70, 24, "narrow shell");
    }

    #[test]
    fn eq_tabs_render_at_both_sizes() {
        for tab in EqTab::ALL {
            for (width, height) in [(80u16, 24u16), (160, 48)] {
                let mut state = AppState::demo();
                state.navigate(Screen::Eq);
                state.eq.tab = tab;
                assert_renders(&mut state, width, height, tab.title());
            }
        }
    }

    #[test]
    fn overlays_render_above_the_screen() {
        let mut state = AppState::demo();
        state.navigate(Screen::Help);
        assert_renders(&mut state, 80, 24, "help screen");
        state.navigate(Screen::Player);
        state.open_dialog(DialogState::quit());
        assert_renders(&mut state, 80, 24, "quit dialog");
        state.close_dialog();
        state.eq.share_buffer = Some("MEQ:2.0:abc".to_string());
        state.navigate(Screen::Eq);
        assert_renders(&mut state, 80, 24, "share modal");
        state.set_toast("已加入播放队列");
        assert_renders(&mut state, 80, 24, "toast");
    }

    #[test]
    fn tool_windows_render_above_the_page_with_title_and_close_button() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.navigate(Screen::Library);
        let backend = TestBackend::new(160, 48);
        let mut terminal = Terminal::new(backend).expect("terminal");
        // The first frame sets the viewport the window placement is based on.
        terminal
            .draw(|frame| render(frame, &mut state))
            .expect("draw frame");
        state.open_tool_window(Screen::Queue);
        state.open_tool_window(Screen::Settings);
        terminal
            .draw(|frame| render(frame, &mut state))
            .expect("draw frame");
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains("设置"), "Settings window title missing");
        assert!(compact.contains("播放队列"), "Queue window title missing");
        assert!(text.contains('✕'), "window close button missing");
        let content = state.content_area();
        for screen in [Screen::Queue, Screen::Settings] {
            let rect = state.window_rect(screen);
            assert!(
                rect.x >= content.x && rect.right() <= content.right(),
                "{screen:?} escaped the content area horizontally"
            );
            assert!(
                rect.y >= content.y && rect.bottom() <= content.bottom(),
                "{screen:?} escaped the content area vertically"
            );
        }
    }

    #[test]
    fn a_stored_window_larger_than_a_narrow_terminal_fills_the_content_area() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.save_window_rect(Screen::Settings, ratatui::layout::Rect::new(0, 0, 120, 40));
        state.navigate(Screen::Home);
        state.open_tool_window(Screen::Settings);
        let backend = TestBackend::new(60, 14);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render(frame, &mut state))
            .expect("draw frame");
        assert_eq!(state.window_rect(Screen::Settings), state.content_area());
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(
            compact.contains("设置"),
            "the title bar must survive on a cramped terminal"
        );
    }

    #[test]
    fn global_playback_keys_still_work_inside_a_focused_window() {
        let mut state = AppState::demo();
        state.open_tool_window(Screen::Queue);
        let keymap = crate::Keymap::default();
        let key = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char(' '),
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        let actions = handle_key(&mut state, key, &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(mm_core::PlayerCommand::Toggle)]
        ));
        let down = ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Char('j'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        );
        let selection = state.queue_selection;
        handle_key(&mut state, down, &keymap);
        assert_eq!(
            state.queue_selection,
            selection + 1,
            "j belongs to the focused Queue window"
        );
    }

    #[test]
    fn every_tool_renders_inside_its_window_without_panicking() {
        for (width, height) in [(30u16, 8u16), (40, 10), (80, 24), (100, 30), (160, 48)] {
            for screen in crate::window::TOOLS {
                let mut state = AppState::demo();
                state.show_sidebar = true;
                let backend = TestBackend::new(width, height);
                let mut terminal = Terminal::new(backend).expect("terminal");
                terminal
                    .draw(|frame| render(frame, &mut state))
                    .expect("draw base frame");
                state.open_tool_window(screen);
                terminal
                    .draw(|frame| render(frame, &mut state))
                    .expect("draw tool window");
                assert!(
                    state.window_focused(screen),
                    "{screen:?} at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        let mut state = AppState::demo();
        for (width, height) in [(0u16, 0u16), (10, 3), (29, 7), (30, 8)] {
            let backend = TestBackend::new(
                if width == 0 { 1 } else { width },
                if height == 0 { 1 } else { height },
            );
            let mut terminal = Terminal::new(backend).expect("terminal");
            terminal
                .draw(|frame| render(frame, &mut state))
                .expect("draw tiny frame");
        }
    }
}

#[cfg(test)]
mod v050_resume_hint_tests {
    use super::*;
    use crate::state::{DetailKind, OnlineDetail, ResumeHint};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(state: &mut AppState) -> String {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| render(frame, state)).expect("draw");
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
    fn open_detail_page_shows_continue_playback_hint_only_with_bucket() {
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Online);
        state.online.detail = Some(OnlineDetail::new(DetailKind::Album, "测试专辑", "歌手"));
        let without = draw(&mut state);
        assert!(
            !without.contains("继续播放"),
            "no hint without saved bucket: {without}"
        );
        state.resume_hint = Some(ResumeHint {
            context_key: "k".to_string(),
            display_name: "测试专辑".to_string(),
            track_key: "t".to_string(),
            track_index: 2,
            position_ms: 192_000,
            track_title: "晴天".to_string(),
            missing_track: false,
        });
        let with = draw(&mut state);
        assert!(with.contains("继续播放"), "hint label missing: {with}");
        assert!(with.contains("晴天"), "track title missing: {with}");
        assert!(with.contains("03:12"), "position missing: {with}");
        assert!(
            with.contains("按C继续播放"),
            "resume key hint missing: {with}"
        );
    }
}
