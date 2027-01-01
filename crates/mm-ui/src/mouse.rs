//! Mouse hit-testing and event handling.
//!
//! The hit map recomputes the same layout as the renderer, so a click lands on
//! exactly what the user sees. View-only changes (selection, tabs, focus) are
//! applied to the state immediately; only actions that would change playback or
//! provider data are returned to the app.

use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use std::time::Duration;

use mm_core::PlayerCommand;
use mm_core::presets::{BUILTIN_PRESETS, EFFECT_DEFS};

use crate::action::{
    Action, CastAction, LibraryAction, LoginAction, PlaylistImportAction, ProviderAction,
};
use crate::screens::home as home_screen;
use crate::screens::lyrics as lyrics_screen;
use crate::screens::now_playing as now_playing_screen;
use crate::screens::online as online_screen;
use crate::screens::search as search_screen;
use crate::state::{
    AccountTab, AdvancedKey, AppState, CommentFloor, EqTab, HistoryPage, LibraryTab, MvModal,
    OnlineTab, PlaylistImportFocus, PlaylistImportStage, RecommendKind, Screen, SearchTab,
    clamp_index, now_ms, online_split_left, scroll_window,
};
use crate::widgets;
use crate::widgets::{
    cast, dialog, eq_panel, help, online_modal, player_bar, playlist_import, sidebar, tabs,
    track_list,
};

/// The tab strips that accept mouse input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabKind {
    /// Library screen tabs (tracks, albums, ...).
    Library,
    /// Equalizer tabs (bands, effects, advanced).
    Eq,
    /// Online screen tabs (ranks, playlists, albums, account).
    Online,
    /// Search tabs (local, online).
    Search,
    /// Online search category strip (综合/单曲/歌单/专辑/歌手/MV).
    SearchCategory,
    /// Recommend sub-tabs (推荐歌单/推荐歌曲).
    Recommend,
    /// Online purchased sub-tabs (单曲/专辑).
    Purchased,
    /// Account tabs (QR, phone, QQ, WeChat, info, saved accounts).
    Account,
    /// History screen sub-tabs (`最近播放` / `听歌统计`).
    HistoryPage,
}

/// A scrollable list pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// Library tracks tab.
    Library,
    /// Library favorites tab.
    Favorites,
    /// Library history tab.
    History,
    /// Library grouped tabs (albums, artists, playlists, folders).
    LibraryGrouped,
    /// Play queue.
    Queue,
    /// Online result list (ranks, playlists, albums).
    Online,
    /// Detail list next to an online result list.
    OnlineDetail,
    /// Local search results.
    Search,
    /// Online search results.
    SearchOnline,
    /// Recent tracks on the home screen.
    Home,
    /// Lyric lines.
    Lyrics,
    /// Settings rows of the active section.
    Settings,
    /// Settings section list.
    SettingsSection,
    /// Saved accounts on the account screen's `Accounts` tab.
    AccountSaved,
}

/// One clickable region of the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A sidebar screen entry.
    Sidebar(Screen),
    /// A local playlist row in the sidebar.
    SidebarPlaylist(usize),
    /// One quick action row on the Home screen.
    QuickAction(usize),
    /// A tab in one of the tab strips.
    TabStrip {
        /// Which strip.
        kind: TabKind,
        /// Zero-based tab index.
        index: usize,
    },
    /// A row in a scrollable list.
    ListRow {
        /// Which list.
        pane: Pane,
        /// Zero-based item index (not the visible row number).
        index: usize,
    },
    /// The draggable divider between the online list and detail panes.
    OnlineDivider,
    /// One equalizer band slider.
    EqSlider {
        /// Band index.
        band: usize,
    },
    /// One equalizer effect slider row.
    EqEffect {
        /// Index into `EFFECT_DEFS`.
        index: usize,
    },
    /// One built-in equalizer preset chip in the preset row.
    EqPreset {
        /// Index into `BUILTIN_PRESETS`.
        index: usize,
    },
    /// One custom equalizer preset chip in the custom preset row.
    EqCustomPreset {
        /// Index into `EqPanel::custom_presets`.
        index: usize,
    },
    /// One equalizer advanced row.
    AdvancedRow(AdvancedKey),
    /// The playback progress bar.
    Progress,
    /// The player-bar cover/title block: opens the now-playing page.
    NowPlaying,
    /// A dialog button.
    DialogButton(usize),
    /// One option row of a chooser dialog.
    DialogOption(usize),
    /// The dialog's text input.
    DialogInput,
    /// The dialog background (blocks clicks through it).
    Dialog,
    /// One field row of the tag editor modal.
    TagEditorRow(usize),
    /// A tag editor button: 0 = 保存, 1 = 取消.
    TagEditorButton(usize),
    /// One comment / floor-reply row in the comments modal.
    CommentRow(usize),
    /// One MV row in the MV modal.
    MvRow(usize),
    /// The help panel: the overlay itself, or the whole Help screen.
    HelpPanel,
    /// The status bar's info row (screen name, device, hints).
    Status,
    /// The status bar's transport section: glyph, title, state label.
    Transport,
    /// The player bar's loop button: cycles the repeat mode.
    Repeat,
    /// The status bar's volume readout (click / drag to set it).
    Volume,
    /// A floating tool window's body or border: focuses it.
    Window(Screen),
    /// A floating tool window's title bar: focuses it and starts a move drag.
    WindowTitle(Screen),
    /// The close button on a floating tool window's title bar.
    WindowClose(Screen),
    /// A body-wide blocker under a modal: swallows everything the modal does
    /// not itself claim, so the screen below never sees the click.
    Blocked,
    /// Close (`✕`) button of the external playlist import modal.
    PlaylistImportClose,
    /// Button of the external playlist import modal (`0` = cancel/close, `1` = start/confirm).
    PlaylistImportButton(usize),
    /// Clickable control row of the external playlist import modal.
    PlaylistImportField(PlaylistImportFocus),
    /// Preview row in the external playlist import modal, indexed by position
    /// in `PlaylistImportModal::visible_indices()` (same as `modal.selected`).
    PlaylistImportRow(usize),
    /// Close (`✕`) button of the DLNA cast picker modal.
    CastClose,
    /// Device row in the DLNA cast picker modal.
    CastDeviceRow(usize),
    /// Scrollable library scan report.
    ScanReport,
    /// Close (`✕`) button of the library scan report.
    ScanReportClose,
}

/// Transient mouse state kept on AppState.
#[derive(Debug, Default)]
pub struct MouseRuntime {
    /// The target and position of the last left-button press.
    pub(crate) press: Option<Press>,
    /// The active drag, if any.
    pub(crate) drag: Option<Drag>,
    /// Last completed click, used for double-click detection.
    pub(crate) last_click: Option<Click>,
    /// Timestamp of the last seek emitted while dragging.
    pub(crate) last_seek_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Press {
    pub(crate) target: Target,
    pub(crate) column: u16,
    pub(crate) row: u16,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Click {
    pub(crate) target: Target,
    pub(crate) column: u16,
    pub(crate) row: u16,
    pub(crate) at_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Drag {
    Eq {
        band: usize,
        rect: Rect,
    },
    Effect {
        index: usize,
        rect: Rect,
    },
    Progress {
        rect: Rect,
    },
    Volume {
        rect: Rect,
    },
    OnlineSplit {
        area: Rect,
        grab_offset: i32,
    },
    WindowMove {
        screen: Screen,
        grab_dx: i32,
        grab_dy: i32,
    },
}

/// Build every clickable region for one frame.
///
/// Regions are ordered bottom-up: later entries win hit-testing, which puts
/// dialogs above the help overlay and both above the normal screen.
pub fn build_hit_map(area: Rect, state: &AppState) -> Vec<(Rect, Target)> {
    let mut map = Vec::new();
    if area.width < 30 || area.height < 8 {
        return map;
    }
    if state.dialog.is_none() && state.scan_report_open() {
        return vec![
            (area, Target::Blocked),
            (widgets::scan_report::rect(area), Target::ScanReport),
            (
                widgets::scan_report::close_rect(area),
                Target::ScanReportClose,
            ),
        ];
    }

    let bar_rows = player_bar::bar_height(area.height);
    let (body, bar) = split_bottom(area, bar_rows.min(area.height));
    let bar_hits = player_bar::hits(bar, state);
    map.push((bar_hits.cover, Target::NowPlaying));
    map.push((bar_hits.transport, Target::Transport));
    map.push((bar_hits.repeat, Target::Repeat));
    map.push((bar_hits.progress, Target::Progress));
    map.push((bar_hits.volume, Target::Volume));
    map.push((bar_hits.status, Target::Status));

    let mut shell = body;
    if state.show_sidebar && body.width >= 80 {
        let width = if body.width >= 100 {
            sidebar::WIDTH
        } else {
            sidebar::COMPACT_WIDTH
        };
        let (side, rest) = split_left(body, width);
        if width >= 8 {
            for row in sidebar::layout(side, state) {
                match row.kind {
                    sidebar::RowKind::Section(screen) | sidebar::RowKind::Tool(screen) => {
                        map.push((row.rect, Target::Sidebar(screen)));
                    }
                    sidebar::RowKind::Playlist(index) => {
                        map.push((row.rect, Target::SidebarPlaylist(index)));
                    }
                    _ => {}
                }
            }
        } else {
            for row in sidebar::compact_rows(side) {
                match row.kind {
                    sidebar::RowKind::Section(screen) | sidebar::RowKind::Tool(screen) => {
                        map.push((row.rect, Target::Sidebar(screen)));
                    }
                    _ => {}
                }
            }
        }
        shell = rest;
    }
    if state.show_sidebar && body.width < 80 {
        let (strip, rest) = split_top(body, 1.min(body.height));
        for (screen, rect) in sidebar::section_bar(strip) {
            map.push((rect, Target::Sidebar(screen)));
        }
        shell = rest;
    }

    let main = shell;

    match state.screen {
        Screen::Library | Screen::Favorites | Screen::History | Screen::Playlists => {
            push_library(&mut map, state, main)
        }
        Screen::Search => push_search(&mut map, state, main),
        Screen::Queue => push_queue(&mut map, state, main),
        Screen::Player | Screen::Lyrics | Screen::NowPlaying => {
            push_now_playing(&mut map, state, main)
        }
        Screen::Eq => push_eq(&mut map, state, main),
        Screen::Online => push_online(&mut map, state, main),
        Screen::Account => push_account(&mut map, state, main),
        Screen::Home => push_home(&mut map, state, main),
        Screen::Settings => push_settings(&mut map, state, main),
        Screen::Help => map.push((main, Target::HelpPanel)),
    }

    // Floating tool windows sit above the main screen, stacked in open order.
    for &screen in &state.windows {
        let rect = state.window_rect(screen);
        if rect.width < 2 || rect.height < 2 {
            continue;
        }
        let content = widgets::inner(rect);
        map.push((rect, Target::Window(screen)));
        match screen {
            Screen::Search => push_search(&mut map, state, content),
            Screen::Queue => push_queue(&mut map, state, content),
            Screen::Eq => push_eq(&mut map, state, content),
            Screen::Settings => push_settings(&mut map, state, content),
            Screen::Account => push_account(&mut map, state, content),
            _ => {}
        }
        let title = crate::window::title_rect(rect);
        if title.width > 0 {
            map.push((title, Target::WindowTitle(screen)));
        }
        let close = crate::window::close_rect(rect);
        if close.width > 0 {
            map.push((close, Target::WindowClose(screen)));
        }
    }

    // The EQ share-code overlay is a modal too: without a blocker its clicks
    // fell through to the sliders and sidebar behind it.
    if state.active_screen() == Screen::Eq && state.eq.share_buffer.is_some() {
        let eq_area = match state.focused_window() {
            Some(Screen::Eq) => widgets::inner(state.window_rect(Screen::Eq)),
            _ => area,
        };
        map.push((area, Target::Blocked));
        map.push((eq_panel::share_rect(eq_area), Target::Dialog));
    }
    // A modal owns the whole frame. Everything the modal does not claim lands on
    // this blocker instead of the screen (or status bar) underneath.
    if state.dialog.is_some()
        || state.help_visible
        || state.tag_editor.is_some()
        || state.online.comments.is_some()
        || state.online.mv.is_some()
        || state.playlist_import.is_some()
        || state.cast.picker_open
    {
        map.push((area, Target::Blocked));
    }
    if state.help_visible {
        map.push((help::overlay_rect(area), Target::HelpPanel));
    }
    if let Some(editor) = &state.tag_editor {
        map.push((widgets::tag_editor::rect(area, editor), Target::Dialog));
        for (index, rect) in widgets::tag_editor::row_rects(area, editor) {
            map.push((rect, Target::TagEditorRow(index)));
        }
        for (index, rect) in widgets::tag_editor::button_rects(area, editor) {
            map.push((rect, Target::TagEditorButton(index)));
        }
    }
    if let Some(modal) = &state.online.mv {
        map.push((online_modal::mv_rect(area), Target::Dialog));
        for (index, rect) in online_modal::mv_row_rects(area, modal) {
            map.push((rect, Target::MvRow(index)));
        }
    }
    if let Some(modal) = &state.online.comments {
        map.push((online_modal::comments_rect(area), Target::Dialog));
        for (index, rect) in online_modal::comment_row_rects(area, modal) {
            map.push((rect, Target::CommentRow(index)));
        }
    }
    if let Some(modal) = &state.playlist_import {
        let laid = playlist_import::layout(area, modal);
        map.push((laid.rect, Target::Dialog));
        map.push((laid.close, Target::PlaylistImportClose));
        for (index, rect) in playlist_import::button_rects(area, modal) {
            map.push((rect, Target::PlaylistImportButton(index)));
        }
        map.push((
            laid.target_row,
            Target::PlaylistImportField(PlaylistImportFocus::Target),
        ));
        if modal.stage == PlaylistImportStage::Input {
            map.push((
                laid.source_row,
                Target::PlaylistImportField(PlaylistImportFocus::SourceKind),
            ));
            map.push((
                laid.input_rect,
                Target::PlaylistImportField(PlaylistImportFocus::Input),
            ));
            if modal.target_existing_id.is_none() {
                map.push((
                    laid.name_row,
                    Target::PlaylistImportField(PlaylistImportFocus::PlaylistName),
                ));
                map.push((
                    laid.policy_row,
                    Target::PlaylistImportField(PlaylistImportFocus::ConflictPolicy),
                ));
            }
        }
        for (position, rect) in playlist_import::preview_row_rects(area, modal) {
            map.push((rect, Target::PlaylistImportRow(position)));
        }
    }
    if state.cast.picker_open {
        map.push((cast::layout(area).rect, Target::Dialog));
        map.push((cast::close_rect(area), Target::CastClose));
        for (index, rect) in cast::device_row_rects(area, &state.cast) {
            map.push((rect, Target::CastDeviceRow(index)));
        }
    }
    if let Some(dialog) = &state.dialog {
        map.push((dialog::rect(area, dialog), Target::Dialog));
        for (index, rect) in dialog::option_rects(area, dialog) {
            map.push((rect, Target::DialogOption(index)));
        }
        for (index, rect) in dialog::button_rects(area, dialog) {
            map.push((rect, Target::DialogButton(index)));
        }
        if let Some(rect) = dialog::input_rect(area, dialog) {
            map.push((rect, Target::DialogInput));
        }
    }
    map
}

/// Handle one mouse event, returning any actions the app must execute.
pub fn handle_mouse(state: &mut AppState, event: MouseEvent) -> Vec<Action> {
    let map = build_hit_map(state.viewport, state);
    let hit = hit_at(&map, event.column, event.row);
    if state.dialog.is_none()
        && let Some(report) = state.scan_report.as_mut().filter(|report| report.is_open())
    {
        match (event.kind, hit.map(|(_, target)| target)) {
            (MouseEventKind::Down(MouseButton::Left), Some(Target::ScanReportClose)) => {
                report.close();
            }
            (MouseEventKind::ScrollDown, Some(Target::ScanReport | Target::ScanReportClose)) => {
                report.scroll(3);
            }
            (MouseEventKind::ScrollUp, Some(Target::ScanReport | Target::ScanReportClose)) => {
                report.scroll(-3);
            }
            _ => {}
        }
        return vec![Action::None];
    }
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => press(state, hit, event),
        MouseEventKind::Up(MouseButton::Left) => release(state, event),
        MouseEventKind::Drag(MouseButton::Left) => drag(state, event),
        MouseEventKind::ScrollDown => scroll(state, &map, hit, true),
        MouseEventKind::ScrollUp => scroll(state, &map, hit, false),
        _ => vec![Action::None],
    }
}

fn press(state: &mut AppState, hit: Option<(Rect, Target)>, event: MouseEvent) -> Vec<Action> {
    let Some((rect, target)) = hit else {
        return vec![Action::None];
    };
    // Clicking any window raises and focuses it; clicking anywhere outside a
    // window drops window focus (windows stay open) so the main page responds.
    if let Some(screen) = state.window_at(event.column, event.row) {
        if !state.window_focused(screen) {
            state.focus_tool_window(screen);
        }
    } else if !matches!(target, Target::Sidebar(screen) if screen.is_tool())
        && state.focused_window().is_some()
    {
        state.blur_windows();
    }
    state.mouse.press = Some(Press {
        target,
        column: event.column,
        row: event.row,
    });

    match target {
        Target::Sidebar(screen) => {
            if screen.is_tool() {
                let opened = state.toggle_tool_window(screen);
                return vec![if opened {
                    Action::Navigate(screen)
                } else {
                    Action::None
                }];
            }
            state.navigate(screen);
            vec![Action::Navigate(screen)]
        }
        Target::Window(_) => vec![Action::None],
        Target::WindowTitle(screen) => {
            let window = state.window_rect(screen);
            state.mouse.drag = Some(Drag::WindowMove {
                screen,
                grab_dx: i32::from(event.column) - i32::from(window.x),
                grab_dy: i32::from(event.row) - i32::from(window.y),
            });
            vec![Action::None]
        }
        Target::WindowClose(screen) => {
            state.close_tool_window(screen);
            vec![Action::None]
        }
        Target::SidebarPlaylist(index) => {
            state.library.selection = index;
            state.navigate(Screen::Playlists);
            vec![Action::None]
        }
        Target::QuickAction(index) => quick_action(state, index),
        Target::NowPlaying => {
            state.navigate(Screen::NowPlaying);
            vec![Action::Navigate(Screen::NowPlaying)]
        }
        Target::TabStrip { kind, index } => switch_tab(state, kind, index),
        Target::ListRow { pane, index } => {
            let now = now_ms();
            let double = state.mouse.last_click.is_some_and(|last| {
                last.target == target
                    && now.saturating_sub(last.at_ms) <= 400
                    && last.column.abs_diff(event.column) <= 1
                    && last.row.abs_diff(event.row) <= 1
            });
            state.mouse.last_click = Some(Click {
                target,
                column: event.column,
                row: event.row,
                at_ms: now,
            });
            select_row(state, pane, index);
            if pane == Pane::Lyrics {
                // Touching a lyric line is a manual action: stop following.
                state.lyrics_follow = false;
            }
            if double {
                state.mouse.last_click = None;
                activate(state, target)
            } else if pane == Pane::Lyrics {
                // A single click on a lyric line seeks to it.
                activate(state, target)
            } else {
                vec![Action::None]
            }
        }
        Target::EqSlider { band } => {
            state.eq.band = band;
            state
                .eq
                .set_gain(band, eq_panel::y_to_gain(rect, event.row));
            state.mouse.drag = Some(Drag::Eq { band, rect });
            vec![state.eq_action()]
        }
        Target::EqEffect { index } => {
            let bar = effect_bar_rect(rect);
            if event.column >= bar.x && event.column < bar.right() {
                state.mouse.drag = Some(Drag::Effect { index, rect: bar });
                set_effect(state, index, bar, event.column)
            } else {
                // Clicking the name/label only moves the cursor onto the row.
                if index < EFFECT_DEFS.len() {
                    state.eq.effects_index = index;
                }
                vec![Action::None]
            }
        }
        Target::EqPreset { index } => {
            if index >= BUILTIN_PRESETS.len() {
                return vec![Action::None];
            }
            state.eq.preset_index = index;
            state.eq.apply_current_preset();
            vec![state.eq_action()]
        }
        Target::EqCustomPreset { index } => {
            let Some((id, name)) = state.eq.custom_presets.get(index).cloned() else {
                return vec![Action::None];
            };
            state.eq.custom_index = index;
            state.eq.message = Some(format!("已应用自定义预设：{name}"));
            vec![Action::ApplyCustomPreset(id)]
        }
        Target::AdvancedRow(key) => {
            let items = state.eq.advanced_items();
            let Some(index) = items.iter().position(|item| item.key == key) else {
                return vec![Action::None];
            };
            let now = now_ms();
            let double = state.mouse.last_click.is_some_and(|last| {
                last.target == target
                    && now.saturating_sub(last.at_ms) <= 400
                    && last.column.abs_diff(event.column) <= 1
                    && last.row.abs_diff(event.row) <= 1
            });
            state.eq.advanced_index = index;
            state.mouse.last_click = Some(Click {
                target,
                column: event.column,
                row: event.row,
                at_ms: now,
            });
            if double {
                state.mouse.last_click = None;
                if key == AdvancedKey::ResetAll {
                    state.open_dialog(crate::state::DialogState::reset_eq());
                    return vec![Action::None];
                }
                state
                    .eq
                    .activate_advanced()
                    .map_or_else(|| vec![Action::None], |action| vec![action])
            } else {
                vec![Action::None]
            }
        }
        Target::Progress => {
            state.mouse.drag = Some(Drag::Progress { rect });
            vec![Action::None]
        }
        Target::OnlineDivider => {
            let area = online_split_body(state);
            if area.width == 0 {
                return vec![Action::None];
            }
            let left = online_split_left(area.width, state.online.split_left);
            // Remember where inside the divider the pointer grabbed it, so the
            // boundary follows the pointer instead of jumping a cell.
            let grab_offset = i32::from(event.column) - i32::from(area.x.saturating_add(left));
            state.mouse.drag = Some(Drag::OnlineSplit { area, grab_offset });
            vec![Action::None]
        }
        Target::TagEditorRow(index) => {
            let Some(editor) = state.tag_editor.as_mut() else {
                return vec![Action::None];
            };
            if editor.editing && editor.focus != index {
                editor.commit_edit();
            }
            editor.focus = index.min(editor.rows.len().saturating_sub(1));
            let now = now_ms();
            let double = state.mouse.last_click.is_some_and(|last| {
                last.target == target
                    && now.saturating_sub(last.at_ms) <= 400
                    && last.column.abs_diff(event.column) <= 1
                    && last.row.abs_diff(event.row) <= 1
            });
            state.mouse.last_click = Some(Click {
                target,
                column: event.column,
                row: event.row,
                at_ms: now,
            });
            if double {
                state.mouse.last_click = None;
                if let Some(editor) = state.tag_editor.as_mut() {
                    editor.begin_edit();
                }
            }
            vec![Action::None]
        }
        Target::TagEditorButton(0) => crate::state::submit_tag_editor(state),
        Target::TagEditorButton(1) => {
            state.tag_editor = None;
            vec![Action::None]
        }
        Target::TagEditorButton(_) => vec![Action::None],
        Target::PlaylistImportClose => {
            state.playlist_import = None;
            vec![Action::PlaylistImport(PlaylistImportAction::Close)]
        }
        Target::PlaylistImportButton(index) => playlist_import_button_click(state, index),
        Target::PlaylistImportField(field) => {
            if let Some(modal) = state.playlist_import.as_mut() {
                let ok = match modal.stage {
                    PlaylistImportStage::Input => true,
                    PlaylistImportStage::Preview => matches!(
                        field,
                        PlaylistImportFocus::Target | PlaylistImportFocus::Button
                    ),
                    _ => false,
                };
                if ok {
                    modal.set_focus(field);
                }
            }
            vec![Action::None]
        }
        Target::PlaylistImportRow(position) => {
            if let Some(modal) = state.playlist_import.as_mut()
                && modal.stage == PlaylistImportStage::Preview
            {
                let len = modal.visible_indices().len();
                if position < len {
                    modal.selected = position;
                }
            }
            vec![Action::None]
        }
        Target::CastClose => {
            state.cast.picker_open = false;
            vec![Action::Cast(CastAction::ClosePicker)]
        }
        Target::CastDeviceRow(index) => {
            if index >= state.cast.devices.len() {
                return vec![Action::None];
            }
            state.cast.selected = index;
            let now = now_ms();
            let double = state.mouse.last_click.is_some_and(|last| {
                last.target == target
                    && now.saturating_sub(last.at_ms) <= 400
                    && last.column.abs_diff(event.column) <= 1
                    && last.row.abs_diff(event.row) <= 1
            });
            state.mouse.last_click = Some(Click {
                target,
                column: event.column,
                row: event.row,
                at_ms: now,
            });
            if double {
                state.mouse.last_click = None;
                let id = state.cast.devices[index].id.clone();
                state.cast.message = Some("正在连接…".to_string());
                state.cast.picker_open = false;
                return vec![Action::Cast(CastAction::Connect(id))];
            }
            vec![Action::None]
        }
        Target::CommentRow(index) => comment_row_click(state, index, event),
        Target::MvRow(index) => mv_row_click(state, index, event),
        Target::DialogButton(index) => dialog_button(state, index),
        Target::DialogOption(index) => {
            if let Some(dialog) = state.dialog.as_mut()
                && index < dialog.options.len()
            {
                dialog.option = index;
            }
            vec![Action::None]
        }
        Target::Transport => vec![Action::Player(PlayerCommand::Toggle)],
        Target::Repeat => {
            // Same cycle the `r` key walks, so the button and the keyboard cannot
            // disagree; the app persists the chosen mode.
            let mode = state.repeat.next();
            state.repeat = mode;
            state.set_toast(format!("循环模式：{}", crate::state::repeat_label(mode)));
            vec![Action::Player(PlayerCommand::SetRepeat(mode))]
        }
        Target::Volume => {
            state.mouse.drag = Some(Drag::Volume { rect });
            set_volume(state, rect, event.column)
        }
        Target::Status
        | Target::DialogInput
        | Target::Dialog
        | Target::ScanReport
        | Target::ScanReportClose => vec![Action::None],
        Target::HelpPanel => help_click(state),
        Target::Blocked => {
            // Outside-click closes the top import/cast modal (when no DialogState
            // is stacked above it).
            if state.dialog.is_none() {
                if state.playlist_import.is_some() {
                    state.playlist_import = None;
                    return vec![Action::PlaylistImport(PlaylistImportAction::Close)];
                }
                if state.cast.picker_open {
                    state.cast.picker_open = false;
                    return vec![Action::Cast(CastAction::ClosePicker)];
                }
            }
            // Under a modal every stray click is swallowed; outside the help
            // or EQ share overlay a click dismisses the overlay.
            if state.tag_editor.is_some() {
                return vec![Action::None];
            }
            if state.dialog.is_none() && !state.help_visible {
                if state.online.comments.is_some() {
                    state.online.comments = None;
                    return vec![Action::None];
                }
                if state.online.mv.is_some() {
                    state.online.mv = None;
                    return vec![Action::None];
                }
            }
            if state.dialog.is_none() && !state.help_visible && state.eq.share_buffer.is_some() {
                state.eq.close_share();
            } else if state.help_visible && state.dialog.is_none() {
                state.help_visible = false;
            }
            vec![Action::None]
        }
    }
}

fn release(state: &mut AppState, event: MouseEvent) -> Vec<Action> {
    let hit = hit_at(
        &build_hit_map(state.viewport, state),
        event.column,
        event.row,
    );
    if let Some(press) = state.mouse.press.take() {
        let same_target = hit.is_some_and(|(_, target)| target == press.target);
        let same_spot =
            event.column.abs_diff(press.column) <= 1 && event.row.abs_diff(press.row) <= 2;
        if !(same_target && same_spot) {
            state.mouse.last_click = None;
        }
    }
    match state.mouse.drag.take() {
        Some(Drag::Progress { rect }) => seek(state, rect, event.column, false),
        Some(Drag::Effect { .. })
        | Some(Drag::Volume { .. })
        | Some(Drag::Eq { .. })
        | Some(Drag::OnlineSplit { .. })
        | Some(Drag::WindowMove { .. })
        | None => vec![Action::None],
    }
}

fn drag(state: &mut AppState, event: MouseEvent) -> Vec<Action> {
    match state.mouse.drag {
        Some(Drag::Eq { band, rect }) => {
            state.eq.band = band;
            state
                .eq
                .set_gain(band, eq_panel::y_to_gain(rect, event.row));
            vec![state.eq_action()]
        }
        Some(Drag::Effect { index, rect }) => set_effect(state, index, rect, event.column),
        Some(Drag::Progress { rect }) => seek(state, rect, event.column, true),
        Some(Drag::Volume { rect }) => set_volume(state, rect, event.column),
        Some(Drag::OnlineSplit { area, grab_offset }) => {
            let boundary = i32::from(event.column) - grab_offset;
            let left = (boundary - i32::from(area.x)).clamp(0, i32::from(area.width)) as u16;
            state.online.split_left = Some(online_split_left(area.width, Some(left)));
            vec![Action::None]
        }
        Some(Drag::WindowMove {
            screen,
            grab_dx,
            grab_dy,
        }) => {
            let x = (i32::from(event.column) - grab_dx).max(0) as u16;
            let y = (i32::from(event.row) - grab_dy).max(0) as u16;
            state.move_window(screen, x, y);
            vec![Action::None]
        }
        None => vec![Action::None],
    }
}

fn scroll(
    state: &mut AppState,
    map: &[(Rect, Target)],
    hit: Option<(Rect, Target)>,
    down: bool,
) -> Vec<Action> {
    let Some((_, target)) = hit else {
        return vec![Action::None];
    };
    match target {
        Target::ListRow { pane, .. } => {
            let visible = map
                .iter()
                .filter(
                    |(_, target)| matches!(target, Target::ListRow { pane: p, .. } if *p == pane),
                )
                .count()
                .max(1);
            if pane == Pane::Lyrics {
                // Scrolling the wheel leaves follow mode, exactly like j/k.
                leave_follow(state);
            }
            scroll_pane(state, pane, down, visible);
            vec![Action::None]
        }
        Target::EqSlider { band } => {
            state.eq.band = band;
            state.eq.nudge_gain(if down { 1 } else { -1 });
            vec![state.eq_action()]
        }
        Target::EqEffect { index } => {
            if index < EFFECT_DEFS.len() {
                state.eq.effects_index = index;
                state.eq.nudge_effect(if down { 5.0 } else { -5.0 });
                vec![state.eq_action()]
            } else {
                vec![Action::None]
            }
        }
        Target::Status | Target::Transport | Target::Repeat | Target::Volume => {
            let volume = if down {
                (state.now.volume + 0.05).min(1.0)
            } else {
                (state.now.volume - 0.05).max(0.0)
            };
            state.now.volume = volume;
            vec![Action::Player(PlayerCommand::SetVolume(volume))]
        }
        Target::HelpPanel => {
            state.help_offset = if down {
                state.help_offset.saturating_add(3)
            } else {
                state.help_offset.saturating_sub(3)
            };
            vec![Action::None]
        }
        Target::Window(Screen::Help) => {
            state.help_offset = if down {
                state.help_offset.saturating_add(3)
            } else {
                state.help_offset.saturating_sub(3)
            };
            vec![Action::None]
        }
        Target::PlaylistImportRow(position) => {
            if let Some(modal) = state.playlist_import.as_mut() {
                modal.selected = position.min(modal.visible_indices().len().saturating_sub(1));
            }
            vec![Action::None]
        }
        Target::Blocked => vec![Action::None],
        _ => vec![Action::None],
    }
}

/// Click on a playlist-import modal button (`0` = cancel/close, `1` = start/confirm).
fn playlist_import_button_click(state: &mut AppState, index: usize) -> Vec<Action> {
    let Some(modal) = state.playlist_import.as_ref() else {
        return vec![Action::None];
    };
    match modal.stage {
        PlaylistImportStage::Input if index == 1 => crate::keymap::start_playlist_import(state),
        PlaylistImportStage::Preview if index == 1 => crate::keymap::confirm_playlist_import(state),
        PlaylistImportStage::Working | PlaylistImportStage::Committing => {
            let task_id = modal.task_id;
            state.playlist_import = None;
            vec![Action::PlaylistImport(PlaylistImportAction::Cancel {
                task_id,
            })]
        }
        _ => {
            state.playlist_import = None;
            vec![Action::PlaylistImport(PlaylistImportAction::Close)]
        }
    }
}

fn switch_tab(state: &mut AppState, kind: TabKind, index: usize) -> Vec<Action> {
    match kind {
        TabKind::Library => {
            if let Some(tab) = LibraryTab::LOCAL.get(index) {
                state.library.local_tab = *tab;
                state.library.tab = *tab;
                state.library.selection = 0;
                state.library.offset = 0;
            }
        }
        TabKind::Eq => {
            if let Some(tab) = EqTab::ALL.get(index) {
                state.eq.tab = *tab;
            }
        }
        TabKind::Online => {
            if let Some(tab) = OnlineTab::ALL.get(index) {
                state.online.tab = *tab;
                state.online.selection = 0;
                state.online.offset = 0;
            }
        }
        TabKind::Search => {
            state.search.tab = if index == 0 {
                SearchTab::Local
            } else {
                SearchTab::Online
            };
            state.search.selection = 0;
            state.search.offset = 0;
        }
        TabKind::SearchCategory => {
            if let Some(category) = mm_core::SearchCategory::ALL.get(index) {
                state.search.category = *category;
                state.search.selection = 0;
                state.search.offset = 0;
                state.search.page = 1;
                state.search.total = 0;
                state.search.has_more = false;
                state.search.online.clear();
                let query = state.search.query.trim().to_string();
                if !query.is_empty() {
                    state.search.loading = true;
                    state.online.message = None;
                    return vec![Action::Provider(ProviderAction::Search(query))];
                }
                state.search.loading = false;
            }
        }
        TabKind::Purchased => {
            state.online.purchased_kind = match index {
                0 => crate::state::PurchasedKind::Songs,
                _ => crate::state::PurchasedKind::Albums,
            };
            state.online.selection = 0;
            state.online.offset = 0;
        }
        TabKind::Recommend => {
            let kind = match index {
                0 => Some(RecommendKind::Playlists),
                1 => Some(RecommendKind::Songs),
                _ => None,
            };
            if let Some(kind) = kind {
                state.online.recommend_kind = kind;
                state.online.selection = 0;
                state.online.offset = 0;
            }
        }
        TabKind::Account => {
            if let Some(tab) = AccountTab::ALL.get(index) {
                state.account.tab = *tab;
                state.account.stop_edit();
                state.account_selected = 0;
            }
        }
        TabKind::HistoryPage => {
            if state.screen != Screen::History {
                return vec![Action::None];
            }
            let page = if index == 1 {
                HistoryPage::Stats
            } else {
                HistoryPage::Recent
            };
            if page != state.history_page {
                state.history_page = page;
                state.library.offset = 0;
                if page == HistoryPage::Stats {
                    return vec![Action::Library(LibraryAction::LoadListeningStats)];
                }
            }
        }
    }
    vec![Action::None]
}

/// Click or double-click on one row of the comments modal.
fn comment_row_click(state: &mut AppState, index: usize, event: MouseEvent) -> Vec<Action> {
    let now = now_ms();
    let target = Target::CommentRow(index);
    let double = state.mouse.last_click.is_some_and(|last| {
        last.target == target
            && now.saturating_sub(last.at_ms) <= 400
            && last.column.abs_diff(event.column) <= 1
            && last.row.abs_diff(event.row) <= 1
    });
    state.mouse.last_click = Some(Click {
        target,
        column: event.column,
        row: event.row,
        at_ms: now,
    });
    let Some(modal) = state.online.comments.as_mut() else {
        return vec![Action::None];
    };
    if index >= modal.active_len() {
        return vec![Action::None];
    }
    *modal.active_selection_mut() = index;
    if double && modal.floor.is_none() {
        let Some(comment) = modal.items.get(index).cloned() else {
            return vec![Action::None];
        };
        if comment.replies == 0 {
            return vec![Action::None];
        }
        state.mouse.last_click = None;
        let request = ProviderAction::LoadCommentReplies {
            mixsongid: modal.mixsongid.clone(),
            special_id: comment.special_id.clone(),
            tid: comment.id.clone(),
            page: 1,
        };
        modal.floor = Some(CommentFloor::new(comment));
        return vec![Action::Provider(request)];
    }
    vec![Action::None]
}

/// Click or double-click on one row of the MV modal.
fn mv_row_click(state: &mut AppState, index: usize, event: MouseEvent) -> Vec<Action> {
    let now = now_ms();
    let target = Target::MvRow(index);
    let double = state.mouse.last_click.is_some_and(|last| {
        last.target == target
            && now.saturating_sub(last.at_ms) <= 400
            && last.column.abs_diff(event.column) <= 1
            && last.row.abs_diff(event.row) <= 1
    });
    state.mouse.last_click = Some(Click {
        target,
        column: event.column,
        row: event.row,
        at_ms: now,
    });
    let Some(modal) = state.online.mv.as_mut() else {
        return vec![Action::None];
    };
    if modal.detail.is_some() || index >= modal.items.len() {
        return vec![Action::None];
    }
    modal.selection = index;
    if double {
        state.mouse.last_click = None;
        let id = modal.items[index].id.clone();
        modal.loading = true;
        modal.message = None;
        return vec![Action::Provider(ProviderAction::LoadMvDetail(id))];
    }
    vec![Action::None]
}

fn select_row(state: &mut AppState, pane: Pane, index: usize) {
    if pane == Pane::History
        && state.screen == Screen::History
        && state.history_page == HistoryPage::Stats
    {
        return;
    }
    match pane {
        Pane::Library | Pane::Favorites | Pane::History | Pane::LibraryGrouped => {
            state.library.selection = index;
        }
        Pane::Queue => state.queue_selection = index,
        Pane::Online => state.online.selection = index,
        Pane::OnlineDetail => {
            if let Some(detail) = state.online.detail.as_mut() {
                if detail.album_focused() {
                    detail.album_selection = index;
                } else {
                    detail.selection = index;
                }
            }
        }
        Pane::Search | Pane::SearchOnline => {
            state.search.editing = false;
            state.search.selection = index;
        }
        Pane::Home => state.home.selection = index,
        Pane::Lyrics => state.lyrics_selection = index,
        Pane::Settings => state.settings.row = index,
        Pane::SettingsSection => {
            if let Some(section) = crate::state::SettingsSection::ALL.get(index) {
                state.settings.section = *section;
                state.settings.row = 0;
                let config = state.config.clone();
                state.settings.rebuild(&config, &config.keys);
            }
        }
        Pane::AccountSaved => {
            let len = state.account.saved_accounts.len();
            if len > 0 && index < len {
                state.account_selected = index;
            }
        }
    }
}

fn activate(state: &mut AppState, target: Target) -> Vec<Action> {
    let Target::ListRow { pane, index } = target else {
        return vec![Action::None];
    };
    match pane {
        Pane::Library | Pane::Favorites | Pane::History => {
            if pane == Pane::History
                && state.screen == Screen::History
                && state.history_page == HistoryPage::Stats
            {
                return vec![Action::None];
            }
            if let Some(track) = state.selected_track() {
                return crate::action::play_selection(state, track);
            }
        }
        Pane::AccountSaved => {
            if let Some(row) = state.account.saved_accounts.get(index) {
                return vec![Action::Login(LoginAction::SwitchAccount(row.userid))];
            }
        }
        Pane::LibraryGrouped => {
            if state.library.tab == LibraryTab::Playlists && state.library.playlist_open.is_none() {
                if let Some((id, _)) = state.playlist_at_selection() {
                    return vec![Action::Library(LibraryAction::LoadPlaylistTracks(id))];
                }
            } else if let Some(track) = state.library.selected_track_or_first().cloned() {
                return crate::action::play_selection(state, track);
            }
        }
        Pane::Queue => {
            return vec![Action::Player(PlayerCommand::JumpTo(state.queue_selection))];
        }
        Pane::Search => {
            if let Some(track) = state.search.results.get(state.search.selection).cloned() {
                return crate::action::play_selection(state, track);
            }
        }
        Pane::SearchOnline => {
            return match state.search.online.get(state.search.selection).cloned() {
                Some(mm_core::SearchHit::Track(track)) => {
                    vec![Action::Provider(ProviderAction::PlayTrack(track))]
                }
                Some(mm_core::SearchHit::Playlist(list)) => {
                    vec![Action::Provider(ProviderAction::OpenPlaylist(list.id))]
                }
                Some(mm_core::SearchHit::Album(album)) => {
                    vec![Action::Provider(ProviderAction::OpenAlbum(album.id))]
                }
                Some(mm_core::SearchHit::Artist(artist)) => {
                    vec![Action::Provider(ProviderAction::OpenArtist(artist.id))]
                }
                Some(mm_core::SearchHit::Mv(mv)) => {
                    let id = mv.id.clone();
                    let title = format!("{} · {}", mv.artist, mv.title);
                    let mut modal = MvModal::new(String::new(), title);
                    modal.items = vec![mv];
                    state.online.mv = Some(modal);
                    vec![Action::Provider(ProviderAction::LoadMvDetail(id))]
                }
                None => vec![Action::None],
            };
        }
        Pane::Online => match state.online.tab {
            OnlineTab::Ranks => {
                if let Some(rank) = state.online.ranks.get(index) {
                    return vec![Action::Provider(ProviderAction::LoadRank(rank.id.clone()))];
                }
            }
            OnlineTab::Playlists => {
                if let Some(playlist) = state.online.playlists.get(index) {
                    return vec![Action::Provider(ProviderAction::LoadPlaylist(
                        playlist.id.clone(),
                    ))];
                }
            }
            OnlineTab::Recommend => match state.online.recommend_kind {
                RecommendKind::Playlists => {
                    if let Some(playlist) = state.online.recommend_playlists.get(index) {
                        return vec![Action::Provider(ProviderAction::LoadPlaylist(
                            playlist.id.clone(),
                        ))];
                    }
                }
                RecommendKind::Songs => {
                    let tracks = state.online.recommend_songs.clone();
                    if !tracks.is_empty() {
                        return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                            start: index.min(tracks.len() - 1),
                            tracks,
                        })];
                    }
                }
            },
            OnlineTab::Daily => {
                let tracks = state.online.daily_songs.clone();
                if !tracks.is_empty() {
                    return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                        start: index.min(tracks.len() - 1),
                        tracks,
                    })];
                }
            }
            OnlineTab::Fm => {
                if !state.online.fm.active {
                    state.online.loading = true;
                    return vec![Action::Provider(ProviderAction::FmStart)];
                }
                state.online.fm.loading = true;
                return vec![Action::Provider(ProviderAction::FmNext)];
            }
            OnlineTab::Cloud => {
                let tracks = state.online.cloud_songs.clone();
                if !tracks.is_empty() {
                    return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                        start: index.min(tracks.len() - 1),
                        tracks,
                    })];
                }
            }
            OnlineTab::FreeListen => {
                let tracks = state.online.free_listen_songs.clone();
                if !tracks.is_empty() {
                    return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                        start: index.min(tracks.len() - 1),
                        tracks,
                    })];
                }
            }
            OnlineTab::Purchased => match state.online.purchased_kind {
                crate::state::PurchasedKind::Songs => {
                    let tracks = state.online.purchased_songs.clone();
                    if !tracks.is_empty() {
                        return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                            start: index.min(tracks.len() - 1),
                            tracks,
                        })];
                    }
                }
                crate::state::PurchasedKind::Albums => {
                    if let Some(album) = state.online.purchased_albums.get(index) {
                        return vec![Action::Provider(ProviderAction::LoadAlbum(
                            album.id.clone(),
                        ))];
                    }
                }
            },
            OnlineTab::Brush => {
                if !state.online.brush.active {
                    state.online.loading = true;
                    return vec![Action::Provider(ProviderAction::BrushStart)];
                }
                state.online.brush.loading = true;
                return vec![Action::Provider(ProviderAction::BrushNext)];
            }
            OnlineTab::Artists => {
                if let Some(artist) = state.online.artists.get(index) {
                    return vec![Action::Provider(ProviderAction::OpenArtist(
                        artist.id.clone(),
                    ))];
                }
            }
            OnlineTab::Albums => {
                if let Some(album) = state.online.albums.get(index) {
                    return vec![Action::Provider(ProviderAction::LoadAlbum(
                        album.id.clone(),
                    ))];
                }
            }
            OnlineTab::Account => {
                if let Some(track) = state.online.results.get(state.online.selection).cloned() {
                    return vec![Action::Provider(ProviderAction::PlayTrack(track))];
                }
            }
        },
        Pane::OnlineDetail => {
            if let Some(detail) = state.online.detail.as_ref() {
                if detail.album_focused() {
                    if let Some(album) = detail.selected_album() {
                        return vec![Action::Provider(ProviderAction::LoadAlbum(
                            album.id.clone(),
                        ))];
                    }
                } else if !detail.tracks.is_empty() {
                    let tracks = detail.tracks.clone();
                    let start = detail.selection.min(tracks.len() - 1);
                    return vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                        tracks,
                        start,
                    })];
                }
            }
        }
        Pane::Home => {
            if let Some(track) = state.home.recent.get(state.home.selection).cloned() {
                return crate::action::play_selection(state, track);
            }
        }
        Pane::Lyrics => {
            if let Some(line) = state.lyrics.lines.get(state.lyrics_selection) {
                let target = mm_core::seek_ms_for_line(
                    line.start_ms,
                    state.lyrics.offset_ms,
                    state.now.duration_ms,
                );
                return vec![Action::Player(PlayerCommand::Seek(Duration::from_millis(
                    target,
                )))];
            }
        }
        Pane::Settings => {
            return crate::keymap::activate_settings_row(state);
        }
        Pane::SettingsSection => {}
    }
    vec![Action::None]
}

/// Activate one of the Home quick actions (the same actions their displayed
/// keys trigger).
fn quick_action(state: &mut AppState, index: usize) -> Vec<Action> {
    match home_screen::quick_actions(state)
        .get(index)
        .map(|(id, _)| *id)
    {
        Some("rescan") => {
            state.prompt_scan();
            vec![Action::None]
        }
        Some("eq") => {
            let opened = state.toggle_tool_window(Screen::Eq);
            vec![if opened {
                Action::Navigate(Screen::Eq)
            } else {
                Action::None
            }]
        }
        Some("search") => {
            let opened = state.ensure_tool_window(Screen::Search);
            state.search.editing = true;
            vec![if opened {
                Action::Navigate(Screen::Search)
            } else {
                Action::None
            }]
        }
        Some("help") => {
            let opened = state.toggle_tool_window(Screen::Help);
            vec![if opened {
                Action::Navigate(Screen::Help)
            } else {
                Action::None
            }]
        }
        Some("scanReport") => {
            state.open_scan_report();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn dialog_button(state: &mut AppState, index: usize) -> Vec<Action> {
    let Some(dialog) = state.dialog.as_mut() else {
        return vec![Action::None];
    };
    dialog.focus = index.min(dialog.button_count().saturating_sub(1));
    let label = dialog
        .buttons
        .get(index)
        .cloned()
        .unwrap_or_else(|| "确定".to_string());
    if label == "取消" {
        vec![Action::Back]
    } else {
        vec![Action::Confirm]
    }
}

/// Leave follow mode, parking the cursor on the line the view was centred on so
/// the first scroll moves from what the user is looking at.
fn leave_follow(state: &mut AppState) {
    if state.lyrics_follow {
        state.lyrics_selection = lyrics_screen::anchor(state);
        state.lyrics_follow = false;
    }
}

/// Set the volume from a column inside the status bar's volume readout.
///
/// The readout is also the drag handle, so a press and a drag share this path.
fn set_volume(state: &mut AppState, rect: Rect, column: u16) -> Vec<Action> {
    let width = rect.width.max(1) as f32;
    let ratio = ((column.saturating_sub(rect.x)) as f32 + 0.5) / width;
    let volume = ratio.clamp(0.0, 1.0);
    state.now.volume = volume;
    vec![Action::Player(PlayerCommand::SetVolume(volume))]
}

/// Click on the help panel: close the Help screen; the overlay itself ignores it.
fn help_click(state: &mut AppState) -> Vec<Action> {
    if state.help_visible {
        return vec![Action::None];
    }
    // Click anywhere on the help page closes it, like music-tui's help dialog.
    state.help_offset = 0;
    state.back();
    vec![Action::None]
}

fn seek(state: &mut AppState, rect: Rect, column: u16, throttle: bool) -> Vec<Action> {
    // A stream with no known duration has nothing to seek to; seeking would
    // otherwise jump the position to 0:00.
    if state.now.duration_ms == 0 {
        return vec![Action::None];
    }
    let width = rect.width.max(1) as f32;
    let ratio = ((column.saturating_sub(rect.x)) as f32 + 0.5) / width;
    let ratio = ratio.clamp(0.0, 1.0);
    let position = (ratio * state.now.duration_ms as f32).round() as u64;
    state.now.position_ms = position;

    if throttle {
        let now = now_ms();
        if state.mouse.last_seek_ms != 0 && now.saturating_sub(state.mouse.last_seek_ms) < 30 {
            return vec![Action::None];
        }
        state.mouse.last_seek_ms = now;
    }
    vec![Action::Player(PlayerCommand::Seek(Duration::from_millis(
        position,
    )))]
}

fn scroll_pane(state: &mut AppState, pane: Pane, down: bool, visible: usize) {
    if pane == Pane::History
        && state.screen == Screen::History
        && state.history_page == HistoryPage::Stats
    {
        return;
    }
    // Rows moved per wheel notch: the 滚动行数 setting, not a hard-wired 3.
    let lines = state.config.ui.scroll_lines.max(1);
    match pane {
        Pane::Library | Pane::Favorites | Pane::History | Pane::LibraryGrouped => {
            let len = state.library.visible_len();
            if len == 0 {
                return;
            }
            let selection = step(state.library.selection, len, down, lines);
            state.library.offset = scroll_window(state.library.offset, selection, visible, len);
            state.library.selection = selection;
        }
        Pane::Queue => {
            let len = state.queue.len();
            if len == 0 {
                return;
            }
            let selection = step(state.queue_selection, len, down, lines);
            state.queue_offset = scroll_window(state.queue_offset, selection, visible, len);
            state.queue_selection = selection;
        }
        Pane::Online => {
            let len = state.online.list_len();
            if len == 0 {
                return;
            }
            let selection = step(state.online.selection, len, down, lines);
            state.online.offset = scroll_window(state.online.offset, selection, visible, len);
            state.online.selection = selection;
        }
        Pane::OnlineDetail => {
            if let Some(detail) = state.online.detail.as_mut() {
                if detail.album_focused() {
                    let len = detail.albums.len();
                    if len == 0 {
                        return;
                    }
                    let selection = step(detail.album_selection, len, down, lines);
                    detail.album_offset =
                        scroll_window(detail.album_offset, selection, visible, len);
                    detail.album_selection = selection;
                } else {
                    let len = detail.tracks.len();
                    if len == 0 {
                        return;
                    }
                    let selection = step(detail.selection, len, down, lines);
                    detail.offset = scroll_window(detail.offset, selection, visible, len);
                    detail.selection = selection;
                }
            }
        }
        Pane::Search => {
            let len = state.search.results.len();
            if len == 0 {
                return;
            }
            let selection = step(state.search.selection, len, down, lines);
            state.search.offset = scroll_window(state.search.offset, selection, visible, len);
            state.search.selection = selection;
        }
        Pane::SearchOnline => {
            let len = state.search.online.len();
            if len == 0 {
                return;
            }
            let selection = step(state.search.selection, len, down, lines);
            state.search.offset = scroll_window(state.search.offset, selection, visible, len);
            state.search.selection = selection;
        }
        Pane::Home => {
            let len = state.home.recent.len();
            if len == 0 {
                return;
            }
            let selection = step(state.home.selection, len, down, lines);
            state.home.selection = selection;
        }
        Pane::Lyrics => {
            let len = state.lyrics.lines.len();
            if len == 0 {
                return;
            }
            state.lyrics_selection = step(state.lyrics_selection, len, down, lines);
        }
        Pane::Settings => {
            let len = state.settings.items.len();
            if len == 0 {
                return;
            }
            let selection = step(state.settings.row, len, down, lines);
            state.settings.row = selection;
        }
        Pane::SettingsSection => {
            let len = crate::state::SettingsSection::ALL.len();
            let index = crate::state::SettingsSection::ALL
                .iter()
                .position(|section| *section == state.settings.section)
                .unwrap_or(0);
            let next = if down {
                (index + 1) % len
            } else {
                (index + len - 1) % len
            };
            select_row(state, Pane::SettingsSection, next);
        }
        Pane::AccountSaved => {
            let len = state.account.saved_accounts.len();
            if len > 0 {
                state.account_selected = step(state.account_selected, len, down, lines);
            }
        }
    }
}

fn step(current: usize, len: usize, down: bool, lines: usize) -> usize {
    let current = clamp_index(current, len);
    let lines = lines.max(1);
    if down {
        current.saturating_add(lines).min(len - 1)
    } else {
        current.saturating_sub(lines)
    }
}

fn push_library(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let body = if state.screen == Screen::Library {
        let titles: Vec<&str> = LibraryTab::LOCAL.iter().map(|tab| tab.title()).collect();
        let strip = Rect { height: 1, ..main };
        for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
            map.push((
                rect,
                Target::TabStrip {
                    kind: TabKind::Library,
                    index,
                },
            ));
        }
        Rect {
            y: main.y + 1,
            height: main.height.saturating_sub(1),
            ..main
        }
    } else if state.screen == Screen::History {
        let titles = ["最近播放", "听歌统计"];
        let strip = Rect { height: 1, ..main };
        for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
            map.push((
                rect,
                Target::TabStrip {
                    kind: TabKind::HistoryPage,
                    index,
                },
            ));
        }
        if state.history_page == HistoryPage::Stats {
            return;
        }
        Rect {
            y: main.y + 1,
            height: main.height.saturating_sub(1),
            ..main
        }
    } else {
        main
    };
    if body.height == 0 {
        return;
    }
    let len = state.library.visible_len();
    let pane = match state.library.tab {
        LibraryTab::Tracks => Pane::Library,
        LibraryTab::Favorites => Pane::Favorites,
        LibraryTab::History => Pane::History,
        _ => Pane::LibraryGrouped,
    };
    let playlist_tracks =
        state.library.tab == LibraryTab::Playlists && state.library.playlist_open.is_some();
    if matches!(
        state.library.tab,
        LibraryTab::Tracks | LibraryTab::Favorites | LibraryTab::History
    ) || playlist_tracks
    {
        let list = if body.width >= 108 {
            split_pct(body, 70).0
        } else {
            body
        };
        push_table(
            map,
            list,
            state.library.offset,
            state.library.selection,
            len,
            pane,
        );
    } else {
        // render_grouped puts a one-row header ("共 N 项 …") inside the pane
        // before the first row, and scrolls by the remaining body height.
        let inner = plain_body(body);
        let header = 1.min(inner.height);
        let list = Rect::new(
            inner.x,
            inner.y + header,
            inner.width,
            inner.height.saturating_sub(header),
        );
        push_plain_rows(
            map,
            list,
            0,
            state.library.selection,
            len,
            Pane::LibraryGrouped,
        );
    }
}

fn push_queue(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let list = split_bottom(main, 1).0;
    push_table(
        map,
        list,
        state.queue_offset,
        state.queue_selection,
        state.queue.len(),
        Pane::Queue,
    );
}

fn push_now_playing(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let page = now_playing_screen::layout(main, state);
    let inner = widgets::inner(page.lyrics);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (first, visible) = lyrics_screen::window(state, inner);
    let body = lyrics_screen::body_rect(inner);
    let mut y = body.y;
    for row in 0..visible {
        let index = first + row;
        let Some(line) = state.lyrics.lines.get(index) else {
            break;
        };
        if y >= body.bottom() {
            break;
        }
        map.push((
            Rect {
                y,
                height: 1,
                ..body
            },
            Target::ListRow {
                pane: Pane::Lyrics,
                index,
            },
        ));
        y = y.saturating_add(lyrics_screen::line_height(
            line,
            state.show_translation,
            state.show_romanization,
        ));
    }
}

fn push_eq(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let titles: Vec<&str> = EqTab::ALL.iter().map(|tab| tab.title()).collect();
    let strip = Rect { height: 1, ..main };
    for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Eq,
                index,
            },
        ));
    }
    if main.height <= 1 || main.width == 0 {
        return;
    }
    // The tab strip takes the first row; the body below it matches what
    // `tabs::render` hands to the tab renderers.
    let body = Rect::new(main.x, main.y + 1, main.width, main.height - 1);
    match state.eq.tab {
        EqTab::Bands => {
            for (index, rect) in eq_panel::builtin_preset_rects(body, &state.eq) {
                map.push((rect, Target::EqPreset { index }));
            }
            for (index, rect) in eq_panel::custom_preset_rects(body, &state.eq) {
                map.push((rect, Target::EqCustomPreset { index }));
            }
            for (band, rect) in eq_panel::slider_rects(main, state.eq.tab, &state.eq) {
                map.push((rect, Target::EqSlider { band }));
            }
        }
        EqTab::Effects => push_eq_effects(map, state, body),
        EqTab::Advanced => push_eq_advanced(map, state, body),
        EqTab::Spatial => {}
    }
}

/// Effect tab rows: a heading marker before each new category, in the same
/// order `eq_panel::render_effects` draws them.
fn effect_rows() -> Vec<Option<usize>> {
    let mut rows = Vec::new();
    let mut current = "";
    for (index, def) in EFFECT_DEFS.iter().enumerate() {
        if def.category != current {
            current = def.category;
            rows.push(None);
        }
        rows.push(Some(index));
    }
    rows
}

/// The value-bar cells inside one effect row (`effect_line` in `eq_panel`).
fn effect_bar_rect(row: Rect) -> Rect {
    let bar_w = row.width.saturating_sub(34).clamp(6, 24);
    let x = row.x.saturating_add(22);
    Rect::new(x, row.y, bar_w.min(row.right().saturating_sub(x)), 1)
}

/// The value (0..100) a column of an effect's bar maps to.
fn effect_x_to_value(bar: Rect, column: u16) -> f32 {
    let width = bar.width.max(1) as f32;
    let ratio = ((column.saturating_sub(bar.x)) as f32 + 0.5) / width;
    ratio.clamp(0.0, 1.0) * 100.0
}

fn push_eq_effects(map: &mut Vec<(Rect, Target)>, state: &AppState, body: Rect) {
    let rows = effect_rows();
    let focus_row = rows
        .iter()
        .position(|row| matches!(row, Some(index) if *index == state.eq.effects_index))
        .unwrap_or(0);
    let visible = usize::from(body.height.saturating_sub(1));
    let offset = scroll_window(0, focus_row, visible, rows.len());
    for (step, row) in rows.iter().skip(offset).take(visible).enumerate() {
        let y = body.y.saturating_add(step as u16);
        if y >= body.bottom().saturating_sub(1) {
            break;
        }
        if let Some(index) = row {
            map.push((
                Rect::new(body.x, y, body.width, 1),
                Target::EqEffect { index: *index },
            ));
        }
    }
}

fn push_eq_advanced(map: &mut Vec<(Rect, Target)>, state: &AppState, body: Rect) {
    let items = state.eq.advanced_items();
    let visible = usize::from(body.height.saturating_sub(4));
    let offset = scroll_window(0, state.eq.advanced_index, visible, items.len());
    for (step, item) in items.iter().skip(offset).take(visible).enumerate() {
        let y = body.y.saturating_add(step as u16);
        if y >= body.bottom().saturating_sub(4) {
            break;
        }
        map.push((
            Rect::new(body.x, y, body.width, 1),
            Target::AdvancedRow(item.key),
        ));
    }
}

/// Set one effect slider from a column of its bar and push the new EQ.
fn set_effect(state: &mut AppState, index: usize, bar: Rect, column: u16) -> Vec<Action> {
    let Some(def) = EFFECT_DEFS.get(index) else {
        return vec![Action::None];
    };
    state.eq.effects_index = index;
    let target = effect_x_to_value(bar, column);
    let current = state.eq.effect_value(def.key);
    state.eq.nudge_effect(target - current);
    vec![state.eq_action()]
}

fn push_online(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let lay = online_screen::layout(main, state.online.tab);
    let strip_tabs = crate::state::online_strip_tabs(state.online.tab, lay.tabs.width);
    let titles: Vec<&str> = strip_tabs
        .iter()
        .map(|i| OnlineTab::ALL[*i].title())
        .collect();
    for (local_index, rect) in tabs::tab_rects(lay.tabs, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Online,
                index: strip_tabs[local_index],
            },
        ));
    }
    if let Some(sub) = lay.sub.filter(|_| state.online.tab == OnlineTab::Purchased) {
        let subtitles = [
            crate::state::PurchasedKind::Songs.title(),
            crate::state::PurchasedKind::Albums.title(),
        ];
        for (index, rect) in tabs::tab_rects(sub, &subtitles).into_iter().enumerate() {
            map.push((
                rect,
                Target::TabStrip {
                    kind: TabKind::Purchased,
                    index,
                },
            ));
        }
    }
    if let Some(sub) = lay.sub.filter(|_| state.online.tab == OnlineTab::Recommend) {
        let subtitles = [
            RecommendKind::Playlists.title(),
            RecommendKind::Songs.title(),
        ];
        for (index, rect) in tabs::tab_rects(sub, &subtitles).into_iter().enumerate() {
            map.push((
                rect,
                Target::TabStrip {
                    kind: TabKind::Recommend,
                    index,
                },
            ));
        }
    }

    let body = lay.body;
    if body.height == 0 {
        return;
    }
    if let Some(detail) = &state.online.detail {
        let (list, detail_area) = online_screen::split_panes(body, state.online.split_left);
        push_online_list(map, state, list);
        let inner = widgets::inner(detail_area);
        let head = 3.min(inner.height);
        let table_y = inner.y.saturating_add(head).saturating_add(1);
        let tracks = Rect {
            y: table_y,
            height: inner.bottom().saturating_sub(table_y),
            ..inner
        };
        if detail.album_focused() {
            push_plain_rows(
                map,
                tracks,
                detail.album_offset,
                detail.album_selection,
                detail.albums.len(),
                Pane::OnlineDetail,
            );
        } else {
            push_plain_rows(
                map,
                tracks,
                detail.offset,
                detail.selection,
                detail.tracks.len(),
                Pane::OnlineDetail,
            );
        }
        // The two adjacent pane borders form the draggable divider. Keep it
        // above the rows in the hit map so grabbing the border never selects a
        // row that happens to end there.
        let x = list.x.saturating_add(list.width.saturating_sub(1));
        let width = 2.min(body.right().saturating_sub(x));
        if width > 0 {
            map.push((
                Rect::new(x, body.y, width, body.height),
                Target::OnlineDivider,
            ));
        }
    } else {
        push_online_list(map, state, body);
    }
}

/// The body rectangle below the online header/tabs and above its hint row.
/// Used while dragging the divider to convert a pointer column into a pane
/// width using the same geometry as the renderer and hit map.
fn online_split_body(state: &AppState) -> Rect {
    let area = state.viewport;
    let bar_rows = player_bar::bar_height(area.height);
    let (body, _) = split_bottom(area, bar_rows.min(area.height));
    let mut shell = body;
    if state.show_sidebar && body.width >= 80 {
        let width = if body.width >= 100 {
            sidebar::WIDTH
        } else {
            sidebar::COMPACT_WIDTH
        };
        shell = split_left(body, width).1;
    }
    if state.show_sidebar && body.width < 80 {
        shell = split_top(body, 1.min(body.height)).1;
    }
    online_screen::layout(shell, state.online.tab).body
}

fn push_online_list(map: &mut Vec<(Rect, Target)>, state: &AppState, area: Rect) {
    let len = state.online.list_len();
    if len == 0 {
        return;
    }
    let list = plain_body(area);
    push_plain_rows(map, list, 0, state.online.selection, len, Pane::Online);
}

fn push_search(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let lay = search_screen::layout(main, state.search.tab);
    let titles = [SearchTab::Local.title(), SearchTab::Online.title()];
    for (index, rect) in tabs::tab_rects(lay.tabs, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Search,
                index,
            },
        ));
    }
    if let Some(row) = lay.categories {
        let categories: Vec<&str> = mm_core::SearchCategory::ALL
            .iter()
            .map(|c| c.title())
            .collect();
        for (index, rect) in tabs::tab_rects(row, &categories).into_iter().enumerate() {
            map.push((
                rect,
                Target::TabStrip {
                    kind: TabKind::SearchCategory,
                    index,
                },
            ));
        }
    }

    let body = lay.body;
    if body.height == 0 {
        return;
    }
    match state.search.tab {
        SearchTab::Local => push_table(
            map,
            body,
            state.search.offset,
            state.search.selection,
            state.search.results.len(),
            Pane::Search,
        ),
        SearchTab::Online => {
            let list = plain_body(body);
            push_plain_rows(
                map,
                list,
                0,
                state.search.selection,
                state.search.online.len(),
                Pane::SearchOnline,
            );
        }
    }
}

fn push_account(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let titles: Vec<&str> = AccountTab::ALL.iter().map(|tab| tab.title()).collect();
    let strip = Rect {
        y: main.y + 1,
        height: 1,
        ..main
    };
    for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Account,
                index,
            },
        ));
    }
    if state.account.tab == AccountTab::Accounts {
        let rows_area = crate::screens::account::accounts_list_area(main);
        push_plain_rows(
            map,
            rows_area,
            0,
            state.account_selected,
            state.account.saved_accounts.len(),
            Pane::AccountSaved,
        );
    }
}

fn plain_body(area: Rect) -> Rect {
    widgets::inner(area)
}

/// Home screen: the quick-action buttons and the recent-track list.
fn push_home(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let (_head, body) = split_top(main, 2.min(main.height));
    let left = if body.width >= 100 {
        split_pct(body, 62).0
    } else {
        body
    };
    let (actions, recent) = home_screen::action_panes(left, state);
    let actions_inner = widgets::inner(actions);
    let action_count = home_screen::quick_actions(state)
        .len()
        .min(usize::from(actions_inner.height));
    for index in 0..action_count {
        map.push((
            Rect::new(
                actions_inner.x,
                actions_inner.y + index as u16,
                actions_inner.width,
                1,
            ),
            Target::QuickAction(index),
        ));
    }
    let inner = widgets::inner(recent);
    let len = state.home.recent.len();
    push_window_rows(map, inner, 0, state.home.selection, len, Pane::Home, 1);
}

/// Lyrics screen: the centred 76-column pane.
/// Settings screen: the section list on the left and the row list on the right.
fn push_settings(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let (side, rest) = split_left(main, 22.min(main.width));
    let sections = widgets::inner(side);
    let count = crate::state::SettingsSection::ALL
        .len()
        .min(usize::from(sections.height));
    for index in 0..count {
        map.push((
            Rect {
                y: sections.y + index as u16,
                height: 1,
                ..sections
            },
            Target::ListRow {
                pane: Pane::SettingsSection,
                index,
            },
        ));
    }
    let (rows_area, _foot) = split_bottom(rest, 1.min(rest.height));
    let inner = widgets::inner(rows_area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let len = state.settings.items.len();
    if len == 0 {
        return;
    }
    let selection = clamp_index(state.settings.row, len);
    let offset = scroll_window(0, selection, usize::from(inner.height), len);
    for row in 0..usize::from(inner.height) {
        let index = offset + row;
        if index >= len {
            break;
        }
        map.push((
            Rect {
                y: inner.y + row as u16,
                height: 1,
                ..inner
            },
            Target::ListRow {
                pane: Pane::Settings,
                index,
            },
        ));
    }
}

/// Push one clickable row per visible line inside `area`.
fn push_window_rows(
    map: &mut Vec<(Rect, Target)>,
    area: Rect,
    offset: usize,
    selection: usize,
    len: usize,
    pane: Pane,
    line_height: u16,
) {
    if area.width == 0 || area.height == 0 || len == 0 {
        return;
    }
    let visible = usize::from(area.height) / usize::from(line_height.max(1));
    let selection = clamp_index(selection, len);
    let offset = scroll_window(offset, selection, visible, len);
    for row in 0..visible {
        let index = offset + row;
        if index >= len {
            break;
        }
        map.push((
            Rect {
                y: area.y + (row as u16) * line_height,
                height: 1,
                ..area
            },
            Target::ListRow { pane, index },
        ));
    }
}

fn push_table(
    map: &mut Vec<(Rect, Target)>,
    area: Rect,
    offset: usize,
    selection: usize,
    len: usize,
    pane: Pane,
) {
    let offset = scroll_window(
        offset,
        clamp_index(selection, len),
        track_list::table_body(area).1 as usize,
        len,
    );
    for (index, rect) in track_list::row_rects(area, offset, len) {
        map.push((rect, Target::ListRow { pane, index }));
    }
}

fn push_plain_rows(
    map: &mut Vec<(Rect, Target)>,
    area: Rect,
    offset: usize,
    selection: usize,
    len: usize,
    pane: Pane,
) {
    if area.width == 0 || area.height == 0 || len == 0 {
        return;
    }
    let visible = area.height as usize;
    let selection = clamp_index(selection, len);
    let offset = scroll_window(offset, selection, visible, len);
    for row in 0..visible {
        let index = offset + row;
        if index >= len {
            break;
        }
        map.push((
            Rect {
                y: area.y + row as u16,
                height: 1,
                ..area
            },
            Target::ListRow { pane, index },
        ));
    }
}

fn hit_at(map: &[(Rect, Target)], column: u16, row: u16) -> Option<(Rect, Target)> {
    map.iter()
        .rev()
        .find(|(rect, _)| {
            column >= rect.x && column < rect.right() && row >= rect.y && row < rect.bottom()
        })
        .copied()
}

fn split_top(area: Rect, height: u16) -> (Rect, Rect) {
    let height = height.min(area.height);
    (
        Rect { height, ..area },
        Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        },
    )
}

fn split_bottom(area: Rect, height: u16) -> (Rect, Rect) {
    let height = height.min(area.height);
    (
        Rect {
            height: area.height - height,
            ..area
        },
        Rect {
            y: area.bottom() - height,
            height,
            ..area
        },
    )
}

fn split_left(area: Rect, width: u16) -> (Rect, Rect) {
    let width = width.min(area.width);
    (
        Rect { width, ..area },
        Rect {
            x: area.x + width,
            width: area.width - width,
            ..area
        },
    )
}

fn split_pct(area: Rect, pct: u16) -> (Rect, Rect) {
    split_left(area, area.width.saturating_mul(pct) / 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::state::{AppState, DetailKind, DialogState, LibraryTab, OnlineDetail, Screen};
    use mm_core::{PlayerCommand, RepeatMode, Track, TrackId};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;

    fn draw(state: &mut AppState, width: u16, height: u16) {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| crate::render(frame, state)).unwrap();
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn down(column: u16, row: u16) -> MouseEvent {
        mouse(MouseEventKind::Down(MouseButton::Left), column, row)
    }

    fn rect_of(state: &AppState, wanted: Target) -> Rect {
        build_hit_map(state.viewport, state)
            .into_iter()
            .find(|(_, target)| *target == wanted)
            .map(|(rect, _)| rect)
            .unwrap_or_else(|| panic!("missing target {wanted:?}"))
    }

    fn click(state: &mut AppState, target: Target) -> Vec<Action> {
        let rect = rect_of(state, target);
        let event = down(rect.x + rect.width / 2, rect.y);
        handle_mouse(state, event)
    }

    #[test]
    fn tag_editor_mouse_selects_rows_and_clicks_save_or_cancel() {
        let mut state = AppState::demo();
        let mut track = Track::local("/music/a.flac");
        track.id = TrackId(9);
        track.title = "旧标题".to_string();
        track.artist = "歌手".to_string();
        state.tag_editor = Some(crate::state::TagEditorState::for_track(&track));
        draw(&mut state, 80, 24);

        let actions = click(&mut state, Target::TagEditorRow(1));
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.tag_editor.as_ref().unwrap().focus, 1);

        let actions = click(&mut state, Target::TagEditorButton(0));
        assert!(
            matches!(
                actions.as_slice(),
                [Action::SubmitTagEdit(sub)] if sub.track_id == 9 && sub.title == "旧标题"
            ),
            "{actions:?}"
        );
        assert!(
            state.tag_editor.is_some(),
            "save keeps the modal until the app answers"
        );

        let actions = click(&mut state, Target::TagEditorButton(1));
        assert!(actions.iter().all(Action::is_none));
        assert!(state.tag_editor.is_none());
    }

    #[test]
    fn sidebar_row_opens_screen() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.screen = Screen::Home;
        draw(&mut state, 160, 48);

        let target = Target::Sidebar(Screen::Search);
        let rect = rect_of(&state, target);
        let actions = handle_mouse(&mut state, down(rect.x + 2, rect.y));

        assert_eq!(state.screen, Screen::Home, "Search opens as a window");
        assert!(state.window_focused(Screen::Search));
        assert_eq!(state.active_screen(), Screen::Search);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Search)]
        ));
    }

    #[test]
    fn library_tab_strip_switches_tabs() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        draw(&mut state, 80, 24);

        click(
            &mut state,
            Target::TabStrip {
                kind: TabKind::Library,
                index: 1,
            },
        );
        assert_eq!(state.library.tab, LibraryTab::Albums);
    }

    #[test]
    fn list_row_selects_and_double_click_plays() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        state.library.tab = LibraryTab::Tracks;
        draw(&mut state, 80, 24);

        let target = Target::ListRow {
            pane: Pane::Library,
            index: 2,
        };
        let rect = rect_of(&state, target);
        let event = down(rect.x + 2, rect.y);
        handle_mouse(&mut state, event);
        assert_eq!(state.library.selection, 2);

        let actions = handle_mouse(&mut state, event);
        assert!(matches!(actions.as_slice(), [Action::PlayLocal(track)]
            if track.id == state.selected_track().unwrap().id));
    }

    #[test]
    fn eq_slider_click_sets_gain_by_position() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        draw(&mut state, 80, 24);

        let rect = rect_of(&state, Target::EqSlider { band: 15 });
        let x = rect.x + rect.width / 2;
        let quarter = rect.y + (rect.height - 1) / 4;
        handle_mouse(&mut state, down(x, quarter));
        let high = state.eq.band_gain(15);
        assert!(high > 2.0, "upper quarter should boost: {high}");

        let three_quarters = rect.y + 3 * (rect.height - 1) / 4;
        handle_mouse(&mut state, down(x, three_quarters));
        let low = state.eq.band_gain(15);
        assert!(low < -2.0, "lower quarter should cut: {low}");
    }

    #[test]
    fn share_modal_blocks_the_eq_underneath_and_outside_click_dismisses_it() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        draw(&mut state, 80, 24);
        let before = state.eq.band_gain(15);

        state.eq.share_buffer = Some("MEQ:2.0:abc".to_string());
        draw(&mut state, 80, 24);
        let modal = eq_panel::share_rect(state.viewport);
        // Clicking the modal body must not reach the slider underneath.
        let actions = handle_mouse(
            &mut state,
            down(modal.x + modal.width / 2, modal.y + modal.height / 2),
        );
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.eq.band_gain(15), before);
        assert!(
            state.eq.share_buffer.is_some(),
            "clicking the modal keeps it open"
        );

        // Clicking outside dismisses the overlay without changing the EQ.
        handle_mouse(
            &mut state,
            down(modal.x.saturating_sub(1), modal.y.saturating_sub(1)),
        );
        assert!(state.eq.share_buffer.is_none());
        assert_eq!(state.eq.band_gain(15), before);
    }

    #[test]
    fn eq_slider_drag_is_continuous() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        draw(&mut state, 80, 24);

        let rect = rect_of(&state, Target::EqSlider { band: 10 });
        let x = rect.x + rect.width / 2;
        handle_mouse(&mut state, down(x, rect.y + 2));
        let first = state.eq.band_gain(10);

        let drag = mouse(
            MouseEventKind::Drag(MouseButton::Left),
            x,
            rect.y + rect.height - 3,
        );
        handle_mouse(&mut state, drag);
        let second = state.eq.band_gain(10);

        assert!(
            second < first,
            "drag down should lower gain: {first} -> {second}"
        );
    }

    #[test]
    fn eq_builtin_preset_chips_apply_on_click() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        draw(&mut state, 120, 30);

        let target = Target::EqPreset { index: 1 };
        let rect = rect_of(&state, target);
        let actions = handle_mouse(&mut state, down(rect.x + rect.width / 2, rect.y));
        assert_eq!(state.eq.preset_index, 1);
        assert_eq!(state.eq.settings.preset, BUILTIN_PRESETS[1].key);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::ApplyEq(_)))),
            "clicking a preset should push the EQ: {actions:?}"
        );
        assert!(
            state
                .eq
                .message
                .as_deref()
                .is_some_and(|msg| msg.contains("已应用预设")),
            "feedback line should confirm the preset: {:?}",
            state.eq.message
        );
    }

    #[test]
    fn eq_custom_preset_chips_apply_on_click() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        state.eq.custom_presets = vec![
            ("custom:one".to_string(), "我的预设".to_string()),
            ("custom:two".to_string(), "夜间".to_string()),
        ];
        draw(&mut state, 120, 30);

        let target = Target::EqCustomPreset { index: 1 };
        let rect = rect_of(&state, target);
        let actions = handle_mouse(&mut state, down(rect.x + rect.width / 2, rect.y));
        assert_eq!(state.eq.custom_index, 1);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::ApplyCustomPreset(id)] if id == "custom:two"
            ),
            "{actions:?}"
        );
        assert!(
            state
                .eq
                .message
                .as_deref()
                .is_some_and(|msg| msg.contains("夜间")),
            "feedback line should name the custom preset: {:?}",
            state.eq.message
        );
    }

    #[test]
    fn eq_preset_chips_are_only_hit_targets_on_the_bands_tab() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Effects;
        state.eq.custom_presets = vec![("custom:one".to_string(), "我的预设".to_string())];
        draw(&mut state, 120, 30);
        let has_preset_targets = |state: &AppState| {
            build_hit_map(state.viewport, state)
                .iter()
                .any(|(_, target)| {
                    matches!(
                        target,
                        Target::EqPreset { .. } | Target::EqCustomPreset { .. }
                    )
                })
        };
        assert!(!has_preset_targets(&state));

        state.eq.tab = EqTab::Bands;
        draw(&mut state, 120, 30);
        assert!(has_preset_targets(&state));
    }

    #[test]
    fn eq_preset_hit_targets_follow_the_scrolled_window() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        state.eq.preset_index = 20;
        draw(&mut state, 80, 24);

        let map = build_hit_map(state.viewport, &state);
        assert!(
            map.iter()
                .any(|(_, target)| *target == Target::EqPreset { index: 20 })
        );
        assert!(
            !map.iter()
                .any(|(_, target)| *target == Target::EqPreset { index: 0 }),
            "offscreen chips must not stay clickable"
        );
        let rect = rect_of(&state, Target::EqPreset { index: 20 });
        let actions = handle_mouse(&mut state, down(rect.x + rect.width / 2, rect.y));
        assert_eq!(state.eq.settings.preset, BUILTIN_PRESETS[20].key);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::ApplyEq(_)))),
            "{actions:?}"
        );

        state.eq.custom_presets = (0..12)
            .map(|i| (format!("custom:{i}"), format!("预设{i:02}")))
            .collect();
        state.eq.custom_index = 10;
        draw(&mut state, 80, 24);
        let custom_map = build_hit_map(state.viewport, &state);
        assert!(
            custom_map
                .iter()
                .any(|(_, target)| *target == Target::EqCustomPreset { index: 10 })
        );
        assert!(
            !custom_map
                .iter()
                .any(|(_, target)| *target == Target::EqCustomPreset { index: 0 }),
            "offscreen custom chips must not stay clickable"
        );
    }

    #[test]
    fn progress_click_seeks_to_half() {
        let mut state = AppState::demo();
        state.screen = Screen::Player;
        state.now.duration_ms = 200_000;
        state.now.position_ms = 0;
        draw(&mut state, 160, 48);

        let rect = rect_of(&state, Target::Progress);
        let x = rect.x + rect.width / 2;
        handle_mouse(&mut state, down(x, rect.y));
        let actions = handle_mouse(
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), x, rect.y),
        );

        let mut sought = None;
        for action in actions {
            if let Action::Player(PlayerCommand::Seek(position)) = action {
                sought = Some(position.as_millis() as u64);
            }
        }
        let position =
            sought.unwrap_or_else(|| panic!("no seek action; at {}", state.now.position_ms));
        assert!(
            (90_000..=110_000).contains(&position),
            "expected about half the duration, got {position}"
        );
    }

    #[test]
    fn dialog_buttons_cancel_and_confirm() {
        let mut state = AppState::demo();
        state.open_dialog(DialogState::quit());
        draw(&mut state, 80, 24);

        let cancel = click(&mut state, Target::DialogButton(0));
        assert!(matches!(cancel.as_slice(), [Action::Back]));

        let confirm = click(&mut state, Target::DialogButton(1));
        assert!(matches!(confirm.as_slice(), [Action::Confirm]));
    }

    #[test]
    fn wheel_scrolls_library_by_three() {
        let mut state = AppState::demo();
        let tracks = (1..=100)
            .map(|i| Track {
                id: TrackId(i),
                title: format!("Track {i}"),
                duration_ms: 180_000,
                ..Track::default()
            })
            .collect();
        state.set_tracks(tracks);
        state.screen = Screen::Library;
        state.library.tab = LibraryTab::Tracks;
        state.library.selection = 0;
        state.library.offset = 0;
        draw(&mut state, 80, 24);

        let rect = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::Library,
                index: 0,
            },
        );
        let event = mouse(MouseEventKind::ScrollDown, rect.x + 1, rect.y);
        handle_mouse(&mut state, event);
        assert_eq!(state.library.selection, 3);

        // 滚动行数 in Settings controls the wheel step.
        state.config.ui.scroll_lines = 7;
        state.library.selection = 0;
        handle_mouse(&mut state, event);
        assert_eq!(state.library.selection, 7);
    }

    // ---- Home, lyrics, settings and the status bar ----

    #[test]
    fn status_bar_splits_transport_volume_and_status() {
        let mut state = AppState::demo();
        draw(&mut state, 120, 30);

        let transport = rect_of(&state, Target::Transport);
        let actions = handle_mouse(&mut state, down(transport.x + 1, transport.y));
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Toggle)]
        ));

        // The info row is inert: it only reports.
        let status = rect_of(&state, Target::Status);
        let actions = handle_mouse(&mut state, down(status.x + 1, status.y));
        assert!(matches!(actions.as_slice(), [Action::None]));

        // Click on the volume readout jumps it to the clicked column.
        let volume = rect_of(&state, Target::Volume);
        assert!(volume.width >= 4, "volume must be clickable: {volume:?}");
        assert_eq!(volume.y, transport.y);
        let before = state.now.volume;
        let mid = volume.x + volume.width / 2;
        let actions = handle_mouse(&mut state, down(mid, volume.y));
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetVolume(_))]
        ));
        let clicked = state.now.volume;
        assert!(
            (clicked - 0.5).abs() < 0.2,
            "click should land near half: {clicked}"
        );
        assert_ne!(before, clicked);

        // Dragging keeps setting it, and releasing does not seek.
        let right = volume.right() - 1;
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), right, volume.y),
        );
        assert!(state.now.volume > clicked, "drag right should raise it");
        let raised = state.now.volume;
        let actions = handle_mouse(
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), right, volume.y),
        );
        assert!(
            matches!(actions.as_slice(), [Action::None]),
            "releasing a volume drag must not seek: {actions:?}"
        );

        // The wheel over the bar is the documented volume control.
        handle_mouse(&mut state, mouse(MouseEventKind::ScrollDown, mid, volume.y));
        assert!(state.now.volume > raised, "wheel should raise the volume");
        handle_mouse(&mut state, mouse(MouseEventKind::ScrollUp, mid, volume.y));
        assert!((state.now.volume - raised).abs() < 1e-5);
    }

    #[test]
    fn clicking_a_local_result_moves_focus_from_input_to_that_track() {
        let mut state = AppState::demo();
        state.navigate(Screen::Library);
        state.library.selection = 0;
        state.open_tool_window(Screen::Search);
        state.search.tab = SearchTab::Local;
        state.search.editing = true;
        state.set_search_results(state.library.tracks[..2].to_vec(), false);
        let id = state.search.results[1].id;
        draw(&mut state, 120, 40);

        click(
            &mut state,
            Target::ListRow {
                pane: Pane::Search,
                index: 1,
            },
        );
        assert!(!state.search.editing);
        assert_eq!(state.selected_track_in_context().unwrap().id, id);
        assert_eq!(state.library.selection, 0);
    }

    #[test]
    fn mouse_queue_jump_and_imported_search_selection_preserve_the_target() {
        let mut state = AppState::demo();
        state.online.brush.active = true;
        select_row(&mut state, Pane::Queue, 1);
        let actions = activate(
            &mut state,
            Target::ListRow {
                pane: Pane::Queue,
                index: 1,
            },
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::JumpTo(1))]
        ));
        state.search.results = vec![Track {
            source: mm_core::SourceKind::Remote,
            remote_id: Some("789|abc123||||55".into()),
            ..Track::local("kugou:789|abc123||||55")
        }];
        select_row(&mut state, Pane::Search, 0);
        let actions = activate(
            &mut state,
            Target::ListRow {
                pane: Pane::Search,
                index: 0,
            },
        );
        assert!(
            matches!(actions.as_slice(), [Action::Provider(ProviderAction::PlayTrack(track))] if track.id == "789|abc123||||55")
        );
    }

    #[test]
    fn loop_button_cycles_the_repeat_mode() {
        let mut state = AppState::demo();
        draw(&mut state, 120, 30);
        state.repeat = RepeatMode::Off;

        let button = rect_of(&state, Target::Repeat);
        assert!(
            button.width > 0,
            "the loop button must be clickable: {button:?}"
        );

        let actions = click(&mut state, Target::Repeat);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Player(PlayerCommand::SetRepeat(RepeatMode::All))]
            ),
            "first click must select list loop: {actions:?}"
        );
        assert_eq!(state.repeat, RepeatMode::All);

        // The glyph changes but the rect does not, so the second click lands on
        // the same button instead of the progress bar next to it.
        assert_eq!(rect_of(&state, Target::Repeat), button);
        let actions = click(&mut state, Target::Repeat);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Player(PlayerCommand::SetRepeat(RepeatMode::One))]
            ),
            "second click must select single-track loop: {actions:?}"
        );
        assert_eq!(state.repeat, RepeatMode::One);
        assert!(
            state
                .toast
                .as_ref()
                .is_some_and(|(text, _)| text.contains("单曲循环")),
            "the click must name the mode: {:?}",
            state.toast
        );
        let actions = click(&mut state, Target::Repeat);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetRepeat(
                RepeatMode::Shuffle
            ))]
        ));
    }

    #[test]
    fn home_recent_rows_select_and_double_click_plays() {
        let mut state = AppState::demo();
        state.screen = Screen::Home;
        state.home.selection = 0;
        draw(&mut state, 160, 40);

        let target = Target::ListRow {
            pane: Pane::Home,
            index: 1,
        };
        let rect = rect_of(&state, target);
        let event = down(rect.x + 2, rect.y);
        handle_mouse(&mut state, event);
        assert_eq!(state.home.selection, 1);

        let actions = handle_mouse(&mut state, event);
        assert!(matches!(actions.as_slice(), [Action::PlayLocal(_)]));
    }

    #[test]
    fn clicking_the_player_bar_opens_now_playing() {
        let mut state = AppState::demo();
        state.screen = Screen::Home;
        draw(&mut state, 120, 40);
        let actions = click(&mut state, Target::NowPlaying);
        assert_eq!(state.screen, Screen::NowPlaying);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::NowPlaying)]
        ));
    }

    #[test]
    fn double_clicking_a_settings_section_does_not_activate_its_first_row() {
        let mut state = AppState::demo();
        state.screen = Screen::Settings;
        state.settings.section = crate::state::SettingsSection::ALL[0];
        state.settings.row = 0;
        draw(&mut state, 120, 40);
        let target = Target::ListRow {
            pane: Pane::SettingsSection,
            index: 1,
        };
        let first = click(&mut state, target);
        assert!(matches!(first.as_slice(), [Action::None]));
        let second = click(&mut state, target);
        assert_eq!(
            state.settings.section,
            crate::state::SettingsSection::ALL[1]
        );
        assert!(
            matches!(second.as_slice(), [Action::None]),
            "the second click of a double-click must not run row 0: {second:?}"
        );
        assert!(state.settings.editing.is_none());
    }

    #[test]
    fn grouped_library_rows_start_under_the_header() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        state.show_sidebar = true;
        state.library.tab = LibraryTab::Albums;
        state.library.local_tab = LibraryTab::Albums;
        state.library.selection = 0;
        draw(&mut state, 120, 40);

        let row0 = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::LibraryGrouped,
                index: 0,
            },
        );
        // render_grouped draws "共 N 项 …" on the first inner line; the first
        // clickable row must be the line below it.
        let header = down(row0.x + 2, row0.y - 1);
        handle_mouse(&mut state, header);
        assert_eq!(
            state.library.selection, 0,
            "clicking the header must not select row 1"
        );

        let second = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::LibraryGrouped,
                index: 1,
            },
        );
        assert_eq!(second.y, row0.y + 1);
        handle_mouse(&mut state, down(second.x + 2, second.y));
        assert_eq!(
            state.library.selection, 1,
            "clicking the second visual row must select index 1, not 2"
        );
    }

    #[test]
    fn double_clicking_a_playlist_opens_its_tracks() {
        let mut state = AppState::demo();
        state.screen = Screen::Playlists;
        state.library.tab = LibraryTab::Playlists;
        state.library.playlist_open = None;
        state.library.playlists = vec![mm_core::Playlist {
            id: 7,
            name: "夜跑".to_string(),
            ..Default::default()
        }];
        state.library.selection = 0;
        draw(&mut state, 120, 40);
        let target = Target::ListRow {
            pane: Pane::LibraryGrouped,
            index: 0,
        };
        let first = click(&mut state, target);
        assert!(matches!(first.as_slice(), [Action::None]));
        let second = click(&mut state, target);
        assert!(
            matches!(
                second.as_slice(),
                [Action::Library(LibraryAction::LoadPlaylistTracks(7))]
            ),
            "double click opens the playlist: {second:?}"
        );
    }

    #[test]
    fn home_quick_actions_are_clickable() {
        let mut state = AppState::demo();
        state.screen = Screen::Home;
        draw(&mut state, 120, 40);
        let actions = click(&mut state, Target::QuickAction(0));
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(
            state.dialog().expect("folder dialog").kind,
            crate::state::DialogKind::AddLibraryRoot,
            "an empty library asks for a folder, like the R key"
        );
        state.close_dialog();

        draw(&mut state, 120, 40);
        let actions = click(&mut state, Target::QuickAction(1));
        assert!(state.window_focused(Screen::Eq));
        assert_eq!(state.active_screen(), Screen::Eq);
        assert!(matches!(actions.as_slice(), [Action::Navigate(Screen::Eq)]));

        // The Eq window covers the quick actions while it is open; close it
        // (what the ✕ does) before reaching the Home page again.
        assert!(
            state.is_window_open(Screen::Eq),
            "the quick action opened an Eq window"
        );
        state.close_tool_window(Screen::Eq);
        draw(&mut state, 120, 40);
        let actions = click(&mut state, Target::QuickAction(2));
        assert!(state.window_focused(Screen::Search));
        assert_eq!(state.active_screen(), Screen::Search);
        assert!(state.search.editing);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Search)]
        ));
    }

    #[test]
    fn chooser_option_click_selects_and_confirm_uses_the_selection() {
        let mut state = AppState::demo();
        let options = vec![(3, "喜欢".to_string()), (7, "夜跑".to_string())];
        let target = mm_core::TrackTarget::of(&state.library.tracks[0]).unwrap();
        state.open_dialog(DialogState::pick_playlist(target.clone(), &options));
        draw(&mut state, 80, 24);

        let actions = click(&mut state, Target::DialogOption(1));
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.dialog().expect("dialog").option, 1);

        let confirm = click(&mut state, Target::DialogButton(1));
        assert!(matches!(confirm.as_slice(), [Action::Confirm]));
        let actions = state.confirm_dialog();
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(crate::action::LibraryAction::AddToPlaylist {
                    track,
                    playlist: 7
                })] if *track == target
            ),
            "confirm must add to the selected playlist: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    fn long_lyrics(count: usize) -> mm_core::Lyrics {
        let mut lyrics = mm_core::Lyrics::default();
        for index in 0..count {
            lyrics.lines.push(mm_core::LyricLine {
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
    fn lyric_single_click_seeks_and_leaves_follow() {
        let mut state = AppState::demo();
        state.screen = Screen::Lyrics;
        state.set_lyrics(long_lyrics(40));
        state.now.position_ms = 40_000; // following line 10
        state.lyrics_selection = 10;
        draw(&mut state, 120, 30);
        assert!(state.lyrics_follow);

        let target = Target::ListRow {
            pane: Pane::Lyrics,
            index: 12,
        };
        let rect = rect_of(&state, target);
        let actions = handle_mouse(&mut state, down(rect.x + 2, rect.y));

        assert_eq!(state.lyrics_selection, 12);
        assert!(!state.lyrics_follow, "clicking a line enters manual mode");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Seek(_)))),
            "a single click should seek to the line: {actions:?}"
        );
    }

    #[test]
    fn lyric_hit_rows_stop_above_the_footer() {
        let mut state = AppState::demo();
        state.screen = Screen::Lyrics;
        state.set_lyrics(long_lyrics(60));
        state.now.position_ms = 40_000;
        draw(&mut state, 120, 30);

        let width = state.viewport.width.min(76);
        let x = state.viewport.x + (state.viewport.width - width) / 2;
        let inner = widgets::inner(Rect::new(
            x,
            state.viewport.y,
            width,
            state.viewport.height - 2,
        ));
        let footer_y = inner.bottom().saturating_sub(1);
        let map = build_hit_map(state.viewport, &state);
        for (rect, target) in &map {
            if matches!(
                target,
                Target::ListRow {
                    pane: Pane::Lyrics,
                    ..
                }
            ) {
                assert!(
                    rect.bottom() <= footer_y,
                    "a lyric hit row covers the footer row {footer_y}: {rect:?}"
                );
            }
        }
        assert!(
            hit_at(&map, inner.x + 2, footer_y).is_none(),
            "the footer row must not select a hidden lyric"
        );
    }

    #[test]
    fn lyric_wheel_leaves_follow_from_the_visible_line() {
        let mut state = AppState::demo();
        state.screen = Screen::Lyrics;
        state.set_lyrics(long_lyrics(60));
        state.now.position_ms = 40_000; // line 10
        draw(&mut state, 120, 30);

        let row = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::Lyrics,
                index: 5,
            },
        );
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::ScrollDown, row.x + 2, row.y),
        );

        assert!(!state.lyrics_follow, "the wheel leaves follow mode");
        assert!(
            state.lyrics_selection > 10,
            "scrolling should continue from the visible line, not the stale cursor: {}",
            state.lyrics_selection
        );
    }

    #[test]
    fn settings_rows_and_sections_are_clickable() {
        let mut state = AppState::demo();
        state.screen = Screen::Settings;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        draw(&mut state, 100, 30);

        let row = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::Settings,
                index: 1,
            },
        );
        handle_mouse(&mut state, down(row.x + 2, row.y));
        assert_eq!(state.settings.row, 1);

        let section = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::SettingsSection,
                index: 2,
            },
        );
        let actions = handle_mouse(&mut state, down(section.x + 2, section.y));
        let wanted = crate::state::SettingsSection::ALL[2];
        assert_eq!(state.settings.section, wanted);
        assert_eq!(state.settings.row, 0);
        assert!(matches!(actions.as_slice(), [Action::None]));
    }

    // ---- modals: dialogs and help own every click and wheel event ----

    #[test]
    fn dialog_swallows_clicks_and_wheel_outside_its_buttons() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        state.show_sidebar = true;
        state.library.selection = 0;
        draw(&mut state, 160, 48);
        state.open_dialog(DialogState::quit());
        draw(&mut state, 160, 48);

        // A sidebar row stays painted below the dialog but receives nothing.
        let sidebar = rect_of(&state, Target::Sidebar(Screen::Search));
        let actions = handle_mouse(&mut state, down(sidebar.x + 2, sidebar.y));
        assert_eq!(state.screen, Screen::Library, "click leaked to the sidebar");
        assert!(matches!(actions.as_slice(), [Action::None]));

        // Nor does the status bar.
        let transport = rect_of(&state, Target::Transport);
        let actions = handle_mouse(&mut state, down(transport.x + 1, transport.y));
        assert!(matches!(actions.as_slice(), [Action::None]));

        // Nor does the wheel over the list underneath.
        let row = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::Library,
                index: 0,
            },
        );
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::ScrollDown, row.x + 2, row.y),
        );
        assert_eq!(state.library.selection, 0, "wheel leaked to the list");

        // The dialog's own buttons still work.
        let cancel = click(&mut state, Target::DialogButton(0));
        assert!(matches!(cancel.as_slice(), [Action::Back]));
    }

    #[test]
    fn help_overlay_is_modal_and_a_click_outside_closes_it() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        state.show_sidebar = true;
        draw(&mut state, 160, 48);
        state.help_visible = true;
        draw(&mut state, 160, 48);

        let panel = help::overlay_rect(state.viewport);
        let actions = handle_mouse(&mut state, down(panel.x + 2, panel.y + 2));
        assert!(state.help_visible, "a click on the panel keeps help open");
        assert!(matches!(actions.as_slice(), [Action::None]));

        // A click outside the panel closes help and does not reach the screen.
        let sidebar = rect_of(&state, Target::Sidebar(Screen::Search));
        let actions = handle_mouse(&mut state, down(sidebar.x + 2, sidebar.y));
        assert!(!state.help_visible, "a click outside should close help");
        assert_eq!(state.screen, Screen::Library, "click leaked behind help");
        assert!(matches!(actions.as_slice(), [Action::None]));

        // A wheel outside changes nothing; the page is scrolled from the panel.
        state.help_visible = true;
        state.help_offset = 5;
        draw(&mut state, 160, 48);
        let outside = rect_of(&state, Target::Sidebar(Screen::Search));
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::ScrollDown, outside.x + 2, outside.y),
        );
        assert_eq!(state.help_offset, 5, "wheel outside must not scroll");
        let panel = help::overlay_rect(state.viewport);
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::ScrollDown, panel.x + 2, panel.y + 2),
        );
        assert_eq!(state.help_offset, 8, "wheel on the panel scrolls it");
    }

    #[test]
    fn clicking_the_help_screen_returns_to_the_previous_screen() {
        let mut state = AppState::demo();
        state.screen = Screen::Library;
        draw(&mut state, 80, 24);
        state.navigate(Screen::Help);
        draw(&mut state, 80, 24);
        assert!(
            build_hit_map(state.viewport, &state)
                .iter()
                .any(|(_, target)| *target == Target::HelpPanel)
        );

        let actions = handle_mouse(&mut state, down(40, 6));
        assert_eq!(state.screen, Screen::Library);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.help_offset, 0);
    }

    // ---- progress bar without a known duration ----

    #[test]
    fn progress_click_without_duration_does_not_seek() {
        let mut state = AppState::demo();
        state.screen = Screen::Player;
        state.now.duration_ms = 0;
        state.now.position_ms = 7_000;
        draw(&mut state, 160, 48);

        let rect = rect_of(&state, Target::Progress);
        let x = rect.x + rect.width / 2;
        let actions = handle_mouse(&mut state, down(x, rect.y));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Seek(_)))),
            "a stream without a duration must not seek: {actions:?}"
        );
        let actions = handle_mouse(
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), x, rect.y),
        );
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Seek(_)))),
            "releasing must not seek either: {actions:?}"
        );
        assert_eq!(state.now.position_ms, 7_000, "the position must not jump");
    }

    #[test]
    fn progress_bar_hit_rect_is_stable_while_position_grows() {
        let mut state = AppState::demo();
        state.screen = Screen::Player;
        state.now.duration_ms = 3_600_000;
        state.now.position_ms = 3_000;
        draw(&mut state, 160, 48);
        let early = rect_of(&state, Target::Progress);

        state.now.position_ms = 603_000;
        draw(&mut state, 160, 48);
        let late = rect_of(&state, Target::Progress);
        assert_eq!(
            early, late,
            "the hit rect must not shift when 0:03 becomes 10:03"
        );
    }

    // ---- equalizer effects and advanced tabs ----

    #[test]
    fn eq_effect_slider_clicks_and_drags_by_column() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Effects;
        state.eq.effects_index = 0;
        draw(&mut state, 120, 30);

        let target = Target::EqEffect { index: 3 };
        let row = rect_of(&state, target);
        let bar = effect_bar_rect(row);
        assert!(bar.width >= 6, "effect bar should be hittable: {bar:?}");

        // Click near the right end of the bar: a high value.
        let x = bar.x + bar.width.saturating_sub(1);
        let actions = handle_mouse(&mut state, down(x, bar.y));
        assert_eq!(state.eq.effects_index, 3);
        let key = EFFECT_DEFS[3].key;
        let high = state.eq.effect_value(key);
        assert!(high > 70.0, "right end should be near max: {high}");
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::ApplyEq(_)))),
            "changing an effect should push the EQ: {actions:?}"
        );

        // Drag to the left end: the value follows.
        let left = bar.x;
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), left, bar.y),
        );
        let low = state.eq.effect_value(key);
        assert!(
            low < high,
            "dragging left should lower the value: {high} -> {low}"
        );
        assert!(low < 20.0, "left end should be near zero: {low}");

        // Releasing the drag does not push another action.
        let actions = handle_mouse(
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), left, bar.y),
        );
        assert!(matches!(actions.as_slice(), [Action::None]));
    }

    #[test]
    fn eq_effect_rows_are_only_hit_targets_on_the_effects_tab() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Bands;
        draw(&mut state, 120, 30);
        assert!(
            !build_hit_map(state.viewport, &state)
                .iter()
                .any(|(_, target)| matches!(target, Target::EqEffect { .. }))
        );
        state.eq.tab = EqTab::Effects;
        draw(&mut state, 120, 30);
        assert!(
            build_hit_map(state.viewport, &state)
                .iter()
                .any(|(_, target)| matches!(target, Target::EqEffect { .. }))
        );
    }

    #[test]
    fn eq_advanced_rows_select_and_double_click_activates() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Advanced;
        state.eq.advanced_index = 0;
        draw(&mut state, 120, 30);

        let target = Target::AdvancedRow(AdvancedKey::DynamicEq);
        let row = rect_of(&state, target);
        let event = down(row.x + 2, row.y);
        handle_mouse(&mut state, event);
        assert_eq!(state.eq.advanced_index, 3, "a click moves the cursor");
        assert!(
            state.eq.settings.dynamic_eq.is_none(),
            "a single click must not toggle a setting"
        );

        // A second click inside the double-click window activates the row.
        handle_mouse(&mut state, event);
        let dynamic = state
            .eq
            .settings
            .dynamic_eq
            .as_ref()
            .expect("activating DynamicEq materialises its settings");
        assert!(dynamic.enabled, "double click should toggle dynamic EQ on");
    }

    #[test]
    fn eq_advanced_rows_are_only_hit_targets_on_the_advanced_tab() {
        let mut state = AppState::demo();
        state.screen = Screen::Eq;
        state.eq.tab = EqTab::Effects;
        draw(&mut state, 120, 30);
        assert!(
            !build_hit_map(state.viewport, &state)
                .iter()
                .any(|(_, target)| matches!(target, Target::AdvancedRow(_)))
        );
        state.eq.tab = EqTab::Advanced;
        draw(&mut state, 120, 30);
        assert!(
            build_hit_map(state.viewport, &state)
                .iter()
                .any(|(_, target)| matches!(target, Target::AdvancedRow(_)))
        );
    }

    fn online_playlist_state() -> AppState {
        let mut state = AppState::demo();
        state.screen = Screen::Online;
        state.online.tab = OnlineTab::Playlists;
        let mut detail = crate::state::OnlineDetail::new(
            crate::state::DetailKind::Playlist,
            "华语精选",
            "System114514 · 2 首",
        );
        detail.tracks = vec![
            mm_core::RemoteTrack {
                id: "hash-1".to_string(),
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                album: "叶惠美".to_string(),
                duration_ms: 269_000,
                ..mm_core::RemoteTrack::default()
            },
            mm_core::RemoteTrack {
                id: "hash-2".to_string(),
                title: "富士山下".to_string(),
                artist: "陈奕迅".to_string(),
                album: "What's Going On...?".to_string(),
                duration_ms: 259_000,
                ..mm_core::RemoteTrack::default()
            },
        ];
        state.online.detail = Some(detail);
        state
    }

    #[test]
    fn online_divider_drag_moves_the_split_and_clamps_both_panes() {
        let mut state = online_playlist_state();
        state.show_sidebar = true;
        draw(&mut state, 160, 48);
        let handle = rect_of(&state, Target::OnlineDivider);
        let row = handle.y + 2;
        let grab = handle.x;
        let (body_x, body_width) = {
            // 160 columns: a 24-column sidebar and a 136-column online body.
            (sidebar::WIDTH, 160 - sidebar::WIDTH)
        };
        let initial = online_split_left(body_width, None);

        handle_mouse(&mut state, down(grab, row));
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), grab + 12, row),
        );
        assert_eq!(
            state.online.split_left,
            Some(initial + 12),
            "the divider should follow the pointer without a jump"
        );
        let moved = rect_of(&state, Target::OnlineDivider);
        assert_eq!(moved.x, handle.x + 12);

        // Dragging beyond either edge stops at the usable minimum/maximum.
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), 0, row),
        );
        assert_eq!(
            state.online.split_left,
            Some(online_split_left(body_width, Some(0)))
        );
        let at_left = rect_of(&state, Target::OnlineDivider);
        let min_left = online_split_left(body_width, Some(0));
        assert_eq!(at_left.x, body_x + min_left - 1);

        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), 159, row),
        );
        assert_eq!(
            state.online.split_left,
            Some(online_split_left(body_width, Some(body_width)))
        );

        let actions = handle_mouse(
            &mut state,
            mouse(MouseEventKind::Up(MouseButton::Left), 159, row),
        );
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(state.mouse.drag.is_none(), "release ends the divider drag");
    }

    #[test]
    fn online_detail_table_rows_select_and_double_click_plays() {
        let mut state = online_playlist_state();
        state.show_sidebar = true;
        draw(&mut state, 160, 48);
        let first = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::OnlineDetail,
                index: 0,
            },
        );
        let second = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::OnlineDetail,
                index: 1,
            },
        );
        assert_eq!(second.y, first.y + 1, "table rows sit under the header");
        assert!(
            first.x >= sidebar::WIDTH,
            "detail rows sit inside the right pane"
        );

        let event = down(second.x + 1, second.y);
        let actions = handle_mouse(&mut state, event);
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(
            state.online.detail.as_ref().map(|detail| detail.selection),
            Some(1)
        );

        let actions = handle_mouse(&mut state, event);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::PlayRemoteQueue { tracks, start })] => {
                assert_eq!(*start, 1);
                assert_eq!(tracks[1].id, "hash-2");
                assert_eq!(tracks[1].artist, "陈奕迅");
                assert_eq!(tracks[1].album, "What's Going On...?");
            }
            other => panic!("expected the second detail row to play, got {other:?}"),
        }
    }

    #[test]
    fn tool_window_title_focuses_and_drags_inside_the_content_area() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.screen = Screen::Home;
        draw(&mut state, 160, 48);
        state.open_tool_window(Screen::Queue);
        state.open_tool_window(Screen::Settings);
        draw(&mut state, 160, 48);

        let queue_title = crate::window::title_rect(state.window_rect(Screen::Queue));
        let grab_x = queue_title.x + 3;
        let grab_y = queue_title.y;
        assert_eq!(state.window_at(grab_x, grab_y), Some(Screen::Queue));

        // Pressing the unfocused window's title bar raises and focuses it.
        handle_mouse(&mut state, down(grab_x, grab_y));
        assert!(state.window_focused(Screen::Queue));
        assert_eq!(state.windows, vec![Screen::Settings, Screen::Queue]);

        // Dragging left 8 columns and down 2 rows makes the window follow.
        let before = state.window_rect(Screen::Queue);
        handle_mouse(
            &mut state,
            mouse(
                MouseEventKind::Drag(MouseButton::Left),
                grab_x - 8,
                grab_y + 2,
            ),
        );
        let after = state.window_rect(Screen::Queue);
        assert_eq!(after.x, before.x - 8);
        assert_eq!(after.y, before.y + 2);
        handle_mouse(
            &mut state,
            mouse(
                MouseEventKind::Up(MouseButton::Left),
                grab_x - 8,
                grab_y + 2,
            ),
        );

        // A drag can never push the window out of the content area.
        let content = state.content_area();
        handle_mouse(&mut state, down(after.x + 1, after.y));
        handle_mouse(
            &mut state,
            mouse(MouseEventKind::Drag(MouseButton::Left), 0, 0),
        );
        let clamped = state.window_rect(Screen::Queue);
        assert_eq!(clamped.x, content.x);
        assert_eq!(clamped.y, content.y);
    }

    #[test]
    fn window_close_button_and_outside_clicks_follow_the_focus_rules() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.screen = Screen::Home;
        draw(&mut state, 160, 48);
        state.open_tool_window(Screen::Queue);
        draw(&mut state, 160, 48);
        assert!(state.window_focused(Screen::Queue));

        // Clicking a main-page area outside the window blurs it, keeps it open.
        let sidebar = rect_of(&state, Target::Sidebar(Screen::Library));
        handle_mouse(&mut state, down(sidebar.x + 1, sidebar.y));
        assert_eq!(state.screen, Screen::Library);
        assert!(state.is_window_open(Screen::Queue));
        assert!(state.focused_window().is_none());

        // Clicking the window body focuses it again.
        let rect = state.window_rect(Screen::Queue);
        handle_mouse(&mut state, down(rect.x + 2, rect.y + 2));
        assert!(state.window_focused(Screen::Queue));

        // The title-bar ✕ closes it.
        let close = rect_of(&state, Target::WindowClose(Screen::Queue));
        handle_mouse(&mut state, down(close.x, close.y));
        assert!(!state.is_window_open(Screen::Queue));
        assert!(state.focused_window().is_none());

        // Sidebar tool entries toggle: open, then close on the second click.
        let tool = rect_of(&state, Target::Sidebar(Screen::Help));
        handle_mouse(&mut state, down(tool.x + 2, tool.y));
        assert!(state.window_focused(Screen::Help));
        let tool = rect_of(&state, Target::Sidebar(Screen::Help));
        handle_mouse(&mut state, down(tool.x + 2, tool.y));
        assert!(!state.is_window_open(Screen::Help));
    }

    #[test]
    fn online_tab_strip_and_recommend_subtabs_are_mouse_clickable() {
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        draw(&mut state, 120, 36);
        let actions = click(
            &mut state,
            Target::TabStrip {
                kind: TabKind::Online,
                index: 2,
            },
        );
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.online.tab, OnlineTab::Recommend);
        draw(&mut state, 120, 36);
        let actions = click(
            &mut state,
            Target::TabStrip {
                kind: TabKind::Recommend,
                index: 1,
            },
        );
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.online.recommend_kind, RecommendKind::Songs);
        draw(&mut state, 120, 36);
        let actions = click(
            &mut state,
            Target::TabStrip {
                kind: TabKind::Online,
                index: 5,
            },
        );
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.online.tab, OnlineTab::Artists);
        let _ = (state.online.tab, actions);
    }

    #[test]
    fn search_category_strip_click_switches_category_and_searches() {
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        state.search.query = "晴天".to_string();
        draw(&mut state, 120, 36);
        let actions = click(
            &mut state,
            Target::TabStrip {
                kind: TabKind::SearchCategory,
                index: 1,
            },
        );
        assert_eq!(state.search.category, mm_core::SearchCategory::Song);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::Search(query))] if query == "晴天"
        ));
    }

    #[test]
    fn artist_detail_album_row_double_click_opens_the_album() {
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        let mut detail = OnlineDetail::new(DetailKind::Artist, "周杰伦", "1904 首");
        detail.albums = vec![
            mm_core::AlbumSummary {
                id: "a1".to_string(),
                name: "魔杰座".to_string(),
                ..mm_core::AlbumSummary::default()
            },
            mm_core::AlbumSummary {
                id: "a2".to_string(),
                name: "叶惠美".to_string(),
                ..mm_core::AlbumSummary::default()
            },
        ];
        detail.focus = crate::state::DetailFocus::Albums;
        state.online.tab = OnlineTab::Artists;
        state.online.detail = Some(detail);
        draw(&mut state, 120, 36);
        let row = rect_of(
            &state,
            Target::ListRow {
                pane: Pane::OnlineDetail,
                index: 1,
            },
        );
        let event = down(row.x + 2, row.y);
        let actions = handle_mouse(&mut state, event);
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(
            state.online.detail.as_ref().map(|d| d.album_selection),
            Some(1)
        );
        let actions = handle_mouse(&mut state, event);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadAlbum(id))] if id == "a2"
        ));
    }

    #[test]
    fn comments_modal_rows_double_click_open_replies_and_outside_click_closes() {
        let mut state = AppState::demo();
        state.navigate(Screen::Home);
        let mut modal = crate::state::CommentsModal::new("track", "晴天", "32100650");
        modal.loading = false;
        modal.items = vec![
            mm_core::Comment {
                id: "c1".to_string(),
                user: "甲".to_string(),
                content: "第一条".to_string(),
                replies: 2,
                special_id: "20505418".to_string(),
                ..mm_core::Comment::default()
            },
            mm_core::Comment {
                id: "c2".to_string(),
                user: "乙".to_string(),
                content: "第二条".to_string(),
                ..mm_core::Comment::default()
            },
        ];
        state.online.comments = Some(modal);
        draw(&mut state, 100, 30);
        let row = rect_of(&state, Target::CommentRow(1));
        let event = down(row.x + 2, row.y);
        let actions = handle_mouse(&mut state, event);
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.online.comments.as_ref().map(|m| m.selection), Some(1));
        let row0 = rect_of(&state, Target::CommentRow(0));
        let event0 = down(row0.x + 2, row0.y);
        let _ = handle_mouse(&mut state, event0);
        let actions = handle_mouse(&mut state, event0);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadCommentReplies { page: 1, tid, .. })] if tid == "c1"
        ));
        assert!(
            state
                .online
                .comments
                .as_ref()
                .is_some_and(|m| m.floor.is_some())
        );
        let actions = handle_mouse(&mut state, down(1, 1));
        assert!(actions.iter().all(Action::is_none));
        assert!(
            state.online.comments.is_none(),
            "outside click closes modal"
        );
    }

    #[test]
    fn mv_modal_row_double_click_loads_detail_and_outside_click_closes() {
        let mut state = AppState::demo();
        state.navigate(Screen::Home);
        let mut modal = crate::state::MvModal::new("track", "晴天");
        modal.loading = false;
        modal.items = vec![
            mm_core::MvSummary {
                id: "117613".to_string(),
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                ..mm_core::MvSummary::default()
            },
            mm_core::MvSummary {
                id: "117614".to_string(),
                title: "七里香".to_string(),
                artist: "周杰伦".to_string(),
                ..mm_core::MvSummary::default()
            },
        ];
        state.online.mv = Some(modal);
        draw(&mut state, 100, 30);
        let row = rect_of(&state, Target::MvRow(1));
        let event = down(row.x + 2, row.y);
        let actions = handle_mouse(&mut state, event);
        assert!(actions.iter().all(Action::is_none));
        assert_eq!(state.online.mv.as_ref().map(|m| m.selection), Some(1));
        let actions = handle_mouse(&mut state, event);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadMvDetail(id))] if id == "117614"
        ));
        let actions = handle_mouse(&mut state, down(1, 1));
        assert!(actions.iter().all(Action::is_none));
        assert!(state.online.mv.is_none(), "outside click closes modal");
    }
}
