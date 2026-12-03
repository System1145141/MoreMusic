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

use crate::action::{Action, ProviderAction};
use crate::state::{
    AccountTab, AppState, EqTab, LibraryTab, OnlineTab, Screen, SearchTab, clamp_index, now_ms,
    scroll_window,
};
use crate::widgets;
use crate::widgets::{dialog, eq_panel, help, progress, sidebar, tabs, track_list};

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
    /// Account tabs (QR, phone, info).
    Account,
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
}

/// One clickable region of the interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A sidebar screen entry.
    Sidebar(Screen),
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
    /// One equalizer band slider.
    EqSlider {
        /// Band index.
        band: usize,
    },
    /// The playback progress bar.
    Progress,
    /// A dialog button.
    DialogButton(usize),
    /// The dialog's text input.
    DialogInput,
    /// The dialog background (blocks clicks through it).
    Dialog,
    /// The help overlay (blocks clicks through it).
    HelpPanel,
    /// The status bar.
    StatusBar,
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
    Eq { band: usize, rect: Rect },
    Progress { rect: Rect },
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

    let (body, bar) = split_bottom(area, 2.min(area.height));
    map.push((bar, Target::StatusBar));

    let mut shell = body;
    if state.show_sidebar && body.width >= 88 {
        let width = sidebar::WIDTH.min(body.width / 4);
        let (side, rest) = split_left(body, width);
        for (screen, rect) in sidebar::list_rows(side) {
            map.push((rect, Target::Sidebar(screen)));
        }
        shell = rest;
    }

    let main = if state.show_spectrum && shell.width >= 120 {
        let width = 38.min(shell.width / 3);
        split_right(shell, width).0
    } else {
        shell
    };

    match state.screen {
        Screen::Library => push_library(&mut map, state, main),
        Screen::Search => push_search(&mut map, state, main),
        Screen::Queue => push_queue(&mut map, state, main),
        Screen::Player => push_player(&mut map, state, main),
        Screen::Eq => push_eq(&mut map, state, main),
        Screen::Online => push_online(&mut map, state, main),
        Screen::Account => push_account(&mut map, state, main),
        Screen::Home => push_home(&mut map, state, main),
        Screen::Lyrics => push_lyrics(&mut map, state, main),
        Screen::Settings => push_settings(&mut map, state, main),
        Screen::Help | Screen::Scan => {}
    }

    if state.help_visible {
        map.push((help::overlay_rect(area), Target::HelpPanel));
    }
    if let Some(dialog) = &state.dialog {
        map.push((dialog::rect(area, dialog), Target::Dialog));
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
    state.mouse.press = Some(Press {
        target,
        column: event.column,
        row: event.row,
    });

    match target {
        Target::Sidebar(screen) => {
            state.navigate(screen);
            vec![Action::Navigate(screen)]
        }
        Target::TabStrip { kind, index } => {
            switch_tab(state, kind, index);
            vec![Action::None]
        }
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
            if double {
                state.mouse.last_click = None;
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
        Target::Progress => {
            state.mouse.drag = Some(Drag::Progress { rect });
            vec![Action::None]
        }
        Target::DialogButton(index) => dialog_button(state, index),
        Target::StatusBar => vec![Action::Player(PlayerCommand::Toggle)],
        Target::DialogInput | Target::Dialog | Target::HelpPanel => {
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
        Some(Drag::Eq { .. }) | None => vec![Action::None],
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
        Some(Drag::Progress { rect }) => seek(state, rect, event.column, true),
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
            scroll_pane(state, pane, down, visible);
            vec![Action::None]
        }
        Target::EqSlider { band } => {
            state.eq.band = band;
            state.eq.nudge_gain(if down { 1 } else { -1 });
            vec![state.eq_action()]
        }
        Target::StatusBar => {
            let volume = if down {
                (state.now.volume + 0.05).min(1.0)
            } else {
                (state.now.volume - 0.05).max(0.0)
            };
            state.now.volume = volume;
            vec![Action::Player(PlayerCommand::SetVolume(volume))]
        }
        _ => vec![Action::None],
    }
}

fn switch_tab(state: &mut AppState, kind: TabKind, index: usize) {
    match kind {
        TabKind::Library => {
            if let Some(tab) = LibraryTab::ALL.get(index) {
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
        TabKind::Account => {
            if let Some(tab) = AccountTab::ALL.get(index) {
                state.account.tab = *tab;
                state.account.stop_edit();
            }
        }
    }
}

fn select_row(state: &mut AppState, pane: Pane, index: usize) {
    match pane {
        Pane::Library | Pane::Favorites | Pane::History | Pane::LibraryGrouped => {
            state.library.selection = index;
        }
        Pane::Queue => state.queue_selection = index,
        Pane::Online => state.online.selection = index,
        Pane::OnlineDetail => {
            if let Some(detail) = state.online.detail.as_mut() {
                detail.selection = index;
            }
        }
        Pane::Search | Pane::SearchOnline => state.search.selection = index,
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
    }
}

fn activate(state: &mut AppState, target: Target) -> Vec<Action> {
    let Target::ListRow { pane, index } = target else {
        return vec![Action::None];
    };
    match pane {
        Pane::Library | Pane::Favorites | Pane::History => {
            if let Some(track) = state.selected_track() {
                return play_track(track);
            }
        }
        Pane::LibraryGrouped => {
            if let Some(track) = state.library.selected_track_or_first().cloned() {
                return play_track(track);
            }
        }
        Pane::Queue => {
            return vec![Action::Player(PlayerCommand::JumpTo(state.queue_selection))];
        }
        Pane::Search => {
            if let Some(track) = state.search.results.get(state.search.selection).cloned() {
                return vec![Action::Player(PlayerCommand::PlayQueue {
                    tracks: vec![track],
                    start: 0,
                })];
            }
        }
        Pane::SearchOnline => {
            if let Some(track) = state.search.online.get(state.search.selection).cloned() {
                return vec![Action::Provider(ProviderAction::PlayTrack(track))];
            }
        }
        Pane::Online => match state.online.tab {
            OnlineTab::Ranks => {
                if let Some(rank) = state.online.ranks.get(index) {
                    return vec![Action::Provider(ProviderAction::LoadPlaylist(
                        rank.id.clone(),
                    ))];
                }
            }
            OnlineTab::Playlists => {
                if let Some(playlist) = state.online.playlists.get(index) {
                    return vec![Action::Provider(ProviderAction::LoadPlaylist(
                        playlist.id.clone(),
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
            if let Some(detail) = state.online.detail.as_ref()
                && let Some(track) = detail.tracks.get(detail.selection).cloned()
            {
                return vec![Action::Provider(ProviderAction::PlayTrack(track))];
            }
        }
        Pane::Home => {
            if let Some(track) = state.home.recent.get(state.home.selection).cloned() {
                return play_track(track);
            }
        }
        Pane::Lyrics => {
            if let Some(line) = state.lyrics.lines.get(state.lyrics_selection) {
                return vec![Action::Player(PlayerCommand::Seek(Duration::from_millis(
                    line.start_ms,
                )))];
            }
        }
        Pane::Settings | Pane::SettingsSection => {
            return crate::keymap::activate_settings_row(state);
        }
    }
    vec![Action::None]
}

fn play_track(track: mm_core::Track) -> Vec<Action> {
    vec![
        Action::Player(PlayerCommand::PlayQueue {
            tracks: vec![track],
            start: 0,
        }),
        Action::Player(PlayerCommand::Play),
    ]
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

fn seek(state: &mut AppState, rect: Rect, column: u16, throttle: bool) -> Vec<Action> {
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
    match pane {
        Pane::Library | Pane::Favorites | Pane::History | Pane::LibraryGrouped => {
            let len = state.library.visible_len();
            if len == 0 {
                return;
            }
            let selection = step(state.library.selection, len, down);
            state.library.offset = scroll_window(state.library.offset, selection, visible, len);
            state.library.selection = selection;
        }
        Pane::Queue => {
            let len = state.queue.len();
            if len == 0 {
                return;
            }
            let selection = step(state.queue_selection, len, down);
            state.queue_offset = scroll_window(state.queue_offset, selection, visible, len);
            state.queue_selection = selection;
        }
        Pane::Online => {
            let len = state.online.list_len();
            if len == 0 {
                return;
            }
            let selection = step(state.online.selection, len, down);
            state.online.offset = scroll_window(state.online.offset, selection, visible, len);
            state.online.selection = selection;
        }
        Pane::OnlineDetail => {
            if let Some(detail) = state.online.detail.as_mut() {
                let len = detail.tracks.len();
                if len == 0 {
                    return;
                }
                let selection = step(detail.selection, len, down);
                detail.offset = scroll_window(detail.offset, selection, visible, len);
                detail.selection = selection;
            }
        }
        Pane::Search => {
            let len = state.search.results.len();
            if len == 0 {
                return;
            }
            let selection = step(state.search.selection, len, down);
            state.search.offset = scroll_window(state.search.offset, selection, visible, len);
            state.search.selection = selection;
        }
        Pane::SearchOnline => {
            let len = state.search.online.len();
            if len == 0 {
                return;
            }
            let selection = step(state.search.selection, len, down);
            state.search.offset = scroll_window(state.search.offset, selection, visible, len);
            state.search.selection = selection;
        }
        Pane::Home => {
            let len = state.home.recent.len();
            if len == 0 {
                return;
            }
            let selection = step(state.home.selection, len, down);
            state.home.selection = selection;
        }
        Pane::Lyrics => {
            let len = state.lyrics.lines.len();
            if len == 0 {
                return;
            }
            state.lyrics_selection = step(state.lyrics_selection, len, down);
        }
        Pane::Settings => {
            let len = state.settings.items.len();
            if len == 0 {
                return;
            }
            let selection = step(state.settings.row, len, down);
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
    }
}

fn step(current: usize, len: usize, down: bool) -> usize {
    let current = clamp_index(current, len);
    if down {
        (current + 3).min(len - 1)
    } else {
        current.saturating_sub(3)
    }
}

fn push_library(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let titles: Vec<&str> = LibraryTab::ALL.iter().map(|tab| tab.title()).collect();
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

    let body = Rect {
        y: main.y + 1,
        height: main.height.saturating_sub(1),
        ..main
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
    match state.library.tab {
        LibraryTab::Tracks | LibraryTab::Favorites | LibraryTab::History => {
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
        }
        _ => {
            let list = plain_body(body);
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

fn push_player(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let player = split_bottom(main, 1).0;
    let info = if player.width >= 96 {
        split_pct(player, 42).1
    } else {
        player
    };
    if info.height > 6 {
        let row = Rect {
            y: info.y + 6,
            height: 1,
            ..info
        };
        map.push((progress::bar_rect(row, &state.now), Target::Progress));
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
    if state.eq.tab == EqTab::Bands {
        for (band, rect) in eq_panel::slider_rects(main, state.eq.tab, &state.eq) {
            map.push((rect, Target::EqSlider { band }));
        }
    }
}

fn push_online(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let titles: Vec<&str> = OnlineTab::ALL.iter().map(|tab| tab.title()).collect();
    let strip = Rect {
        y: main.y + 1,
        height: 1,
        ..main
    };
    for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Online,
                index,
            },
        ));
    }

    let body = Rect {
        y: main.y + 2,
        height: main.height.saturating_sub(3),
        ..main
    };
    if body.height == 0 {
        return;
    }
    if let Some(detail) = &state.online.detail {
        let (list, detail_area) = split_pct(body, 46);
        push_online_list(map, state, list);
        let inner = widgets::inner(detail_area);
        let head = 3.min(inner.height);
        let tracks = Rect {
            y: inner.y + head,
            height: inner.height.saturating_sub(head),
            ..inner
        };
        push_plain_rows(
            map,
            tracks,
            detail.offset,
            detail.selection,
            detail.tracks.len(),
            Pane::OnlineDetail,
        );
    } else {
        push_online_list(map, state, body);
    }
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
    let titles = [SearchTab::Local.title(), SearchTab::Online.title()];
    let strip = Rect {
        y: main.y + 1,
        height: 1,
        ..main
    };
    for (index, rect) in tabs::tab_rects(strip, &titles).into_iter().enumerate() {
        map.push((
            rect,
            Target::TabStrip {
                kind: TabKind::Search,
                index,
            },
        ));
    }

    let body = Rect {
        y: main.y + 2,
        height: main.height.saturating_sub(3),
        ..main
    };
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

fn push_account(map: &mut Vec<(Rect, Target)>, _state: &AppState, main: Rect) {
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
}

fn plain_body(area: Rect) -> Rect {
    widgets::inner(area)
}

/// Home screen: the recent-track list inside its titled pane.
fn push_home(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let (_head, body) = split_top(main, 2.min(main.height));
    let left = if body.width >= 100 {
        split_pct(body, 62).0
    } else {
        body
    };
    let (_, recent) = split_top(left, 6.min(left.height));
    let inner = widgets::inner(recent);
    let len = state.home.recent.len();
    push_window_rows(
        map,
        inner,
        0,
        state.home.selection,
        len,
        Pane::Home,
        1,
    );
}

/// Lyrics screen: the centred 76-column pane.
fn push_lyrics(map: &mut Vec<(Rect, Target)>, state: &AppState, main: Rect) {
    let width = main.width.min(76);
    let x = main.x + (main.width - width) / 2;
    let column = Rect::new(x, main.y, width, main.height);
    let inner = widgets::inner(column);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let per_line = if state.show_translation { 2 } else { 1 };
    let visible = usize::from(inner.height) / per_line;
    let half = visible / 2;
    let total = state.lyrics.lines.len();
    let cursor = clamp_index(state.lyrics_selection, total);
    let first = cursor.saturating_sub(half);
    for row in 0..visible {
        let index = first + row;
        if index >= total {
            break;
        }
        let y = inner.y + (row * per_line) as u16;
        if y >= inner.bottom() {
            break;
        }
        map.push((
            Rect {
                y,
                height: 1,
                ..inner
            },
            Target::ListRow {
                pane: Pane::Lyrics,
                index,
            },
        ));
    }
}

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

fn split_bottom(area: Rect, height: u16) -> (Rect, Rect) {    let height = height.min(area.height);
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

fn split_right(area: Rect, width: u16) -> (Rect, Rect) {
    let width = width.min(area.width);
    (
        Rect {
            width: area.width - width,
            ..area
        },
        Rect {
            x: area.right() - width,
            width,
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
    use crate::state::{AppState, DialogState, LibraryTab, Screen};
    use mm_core::{PlayerCommand, Track, TrackId};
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
    fn sidebar_row_opens_screen() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.screen = Screen::Home;
        draw(&mut state, 160, 48);

        let target = Target::Sidebar(Screen::Search);
        let rect = rect_of(&state, target);
        let actions = handle_mouse(&mut state, down(rect.x + 2, rect.y));

        assert_eq!(state.screen, Screen::Search);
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
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::PlayQueue { .. }))),
            "double click should enqueue the track: {actions:?}"
        );
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Play))),
            "double click should start playback: {actions:?}"
        );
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
    }

    // ---- Home, lyrics, settings and the status bar ----

    #[test]
    fn status_bar_click_toggles_playback_and_wheel_changes_volume() {
        let mut state = AppState::demo();
        draw(&mut state, 120, 30);

        let rect = rect_of(&state, Target::StatusBar);
        let x = rect.x + 2;
        let actions = handle_mouse(&mut state, down(x, rect.y));
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Toggle)]
        ));

        let before = state.now.volume;
        let actions = handle_mouse(&mut state, mouse(MouseEventKind::ScrollDown, x, rect.y));
        assert!(state.now.volume > before, "wheel should raise the volume");
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetVolume(_))]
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
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Play))),
            "double click should start playback: {actions:?}"
        );
    }

    #[test]
    fn lyric_lines_select_and_seek_on_double_click() {
        let mut state = AppState::demo();
        state.screen = Screen::Lyrics;
        state.lyrics_selection = 0;
        draw(&mut state, 120, 30);

        let target = Target::ListRow {
            pane: Pane::Lyrics,
            index: 1,
        };
        let rect = rect_of(&state, target);
        let event = down(rect.x + 2, rect.y);
        handle_mouse(&mut state, event);
        assert_eq!(state.lyrics_selection, 1);

        let actions = handle_mouse(&mut state, event);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, Action::Player(PlayerCommand::Seek(_)))),
            "double click should seek to the line: {actions:?}"
        );
    }

    #[test]
    fn settings_rows_and_sections_are_clickable() {
        let mut state = AppState::demo();
        state.screen = Screen::Settings;
        state.settings.rebuild(&state.config.clone(), &state.config.keys);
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
}
