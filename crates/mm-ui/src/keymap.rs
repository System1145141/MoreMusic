//! Keyboard handling: turns a terminal key event into view mutations plus
//! the small set of [Action]s that mm-app must execute.
//!
//! The mapping is context sensitive: a modal dialog owns every key, a text
//! field captures printable characters, and the active screen decides what
//! j/k/Enter mean. Global transport keys stay available everywhere else and
//! can be rebound from the [keys] section of config.toml.

use std::collections::BTreeMap;

use mm_core::{PlayerCommand, SearchHit, SortKey, TrackTarget};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::action::{
    Action, CastAction, LibraryAction, LoginAction, PlaylistImportAction, ProviderAction,
    SettingsEdit, SettingsKey,
};
use crate::state::{
    AccountField, AccountQrKind, AccountTab, AccountView, AdvancedKey, AppState, DialogKind, EqTab,
    HistoryPage, LibraryTab, LibraryView, LyricsSearchFocus, LyricsSearchModal, MvModal, OnlineTab,
    PlaylistImportFocus, PlaylistImportStage, RecommendKind, Screen, SearchTab, SettingsSection,
    clamp_index, now_ms, scroll_window,
};

/// Action ids that may be rebound, with their default keys.
pub const DEFAULT_BINDINGS: &[(&str, &str)] = &[
    ("playPause", "space"),
    ("next", "n"),
    ("prev", "p"),
    ("volumeUp", "+"),
    ("volumeDown", "-"),
    ("mute", "m"),
    ("shuffle", "s"),
    ("repeat", "r"),
    ("theme", "t"),
    ("favorite", "f"),
    ("search", "/"),
    ("lyrics", "l"),
    ("eq", "e"),
    ("help", "?"),
    ("quit", "q"),
    ("rescan", "R"),
];

/// Dialog title used by Settings `r`; the title is the only place the keymap
/// can stash a pending [`SettingsEdit`] without owning state.rs.
const RESET_SECTION_DIALOG_TITLE: &str = "重置当前分区设置？";

/// Dialog title used by Settings `Shift-R` (full reset).
const RESET_ALL_DIALOG_TITLE: &str = "重置全部设置？";

/// One parsed key combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyChord {
    /// The physical key.
    pub code: KeyCode,
    /// Required modifiers (SHIFT is implied for uppercase characters).
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    /// Parse a config string such as space, ctrl-d, shift-left or G.
    pub fn parse(text: &str) -> Option<Self> {
        let raw = text.trim();
        if raw.is_empty() {
            return None;
        }
        let mut modifiers = KeyModifiers::empty();
        let mut rest = raw;
        loop {
            let lower = rest.to_ascii_lowercase();
            let split = lower
                .find("ctrl-")
                .filter(|index| *index == 0)
                .map(|_| 5)
                .or_else(|| lower.find("shift-").filter(|index| *index == 0).map(|_| 6))
                .or_else(|| lower.find("alt-").filter(|index| *index == 0).map(|_| 4));
            let Some(len) = split else {
                break;
            };
            modifiers |= match len {
                5 => KeyModifiers::CONTROL,
                6 => KeyModifiers::SHIFT,
                _ => KeyModifiers::ALT,
            };
            rest = &rest[len..];
            if rest.is_empty() {
                return None;
            }
        }
        let code = match rest.to_ascii_lowercase().as_str() {
            "space" | "spc" => KeyCode::Char(' '),
            "enter" | "return" | "cr" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" => KeyCode::Tab,
            "backtab" | "btab" => KeyCode::BackTab,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pgup" | "pageup" => KeyCode::PageUp,
            "pgdn" | "pagedown" => KeyCode::PageDown,
            "ins" | "insert" => KeyCode::Insert,
            "del" | "delete" => KeyCode::Delete,
            "backspace" | "bs" => KeyCode::Backspace,
            "plus" => KeyCode::Char('+'),
            "minus" => KeyCode::Char('-'),
            other => {
                if let Some(digits) = other.strip_prefix('f')
                    && let Ok(number) = digits.parse::<u8>()
                    && (1..=12).contains(&number)
                {
                    KeyCode::F(number)
                } else {
                    let mut chars = rest.chars();
                    let first = chars.next()?;
                    if chars.next().is_some() {
                        return None;
                    }
                    KeyCode::Char(first)
                }
            }
        };
        if matches!(code, KeyCode::Char(c) if c.is_ascii_uppercase()) {
            modifiers |= KeyModifiers::SHIFT;
        }
        if modifiers.contains(KeyModifiers::SHIFT)
            && let KeyCode::Char(c) = code
        {
            return Some(Self {
                code: KeyCode::Char(c.to_ascii_uppercase()),
                modifiers: modifiers - KeyModifiers::SHIFT,
            });
        }
        Some(Self { code, modifiers })
    }

    /// True when a terminal event triggers this chord.
    ///
    /// An uppercase character is the shifted form of the lowercase one, both in
    /// a config string (`"R"`, `"shift-r"`) and in the event crossterm delivers
    /// on Windows (`Char('R') + SHIFT`). Normalising both sides the same way
    /// makes `R` match only the shifted key, while `q` no longer matches `Q`.
    /// Punctuation and digits keep ignoring SHIFT: producing `+` already
    /// requires it on most layouts.
    pub fn matches(&self, event: &KeyEvent) -> bool {
        fn normalise(code: KeyCode, modifiers: KeyModifiers) -> (KeyCode, KeyModifiers) {
            match code {
                KeyCode::Char(c) if c.is_ascii_uppercase() => (
                    KeyCode::Char(c.to_ascii_lowercase()),
                    modifiers | KeyModifiers::SHIFT,
                ),
                other => (other, modifiers),
            }
        }

        let (want_code, want_modifiers) = normalise(self.code, self.modifiers);
        let (got_code, got_modifiers) = normalise(event.code, event.modifiers);
        if want_code != got_code {
            return false;
        }
        // `+`, `-`, `?` and friends: the character itself already carries the
        // shift state, so comparing it is enough and the modifier must not
        // make the documented binding unreachable on a US layout.
        let ignore_shift = matches!(want_code, KeyCode::Char(c) if !c.is_ascii_alphabetic());
        let (want_modifiers, got_modifiers) = if ignore_shift {
            (
                want_modifiers - KeyModifiers::SHIFT,
                got_modifiers - KeyModifiers::SHIFT,
            )
        } else {
            (want_modifiers, got_modifiers)
        };
        want_modifiers == got_modifiers
    }

    /// A printable label for the help overlay.
    pub fn label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        let key = match self.code {
            KeyCode::Char(' ') => "Space".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            KeyCode::BackTab => "Shift-Tab".to_string(),
            KeyCode::Up => "Up".to_string(),
            KeyCode::Down => "Down".to_string(),
            KeyCode::Left => "Left".to_string(),
            KeyCode::Right => "Right".to_string(),
            KeyCode::Home => "Home".to_string(),
            KeyCode::End => "End".to_string(),
            KeyCode::PageUp => "PgUp".to_string(),
            KeyCode::PageDown => "PgDn".to_string(),
            KeyCode::Insert => "Ins".to_string(),
            KeyCode::Delete => "Del".to_string(),
            KeyCode::Backspace => "Backspace".to_string(),
            KeyCode::F(number) => format!("F{number}"),
            other => format!("{other:?}"),
        };
        parts.push(key);
        parts.join("-")
    }
}

/// Effective key bindings for one session.
#[derive(Debug, Clone)]
pub struct Keymap {
    /// Action id to chord.
    pub bindings: BTreeMap<String, KeyChord>,
}

impl Default for Keymap {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        for (action, key) in DEFAULT_BINDINGS {
            if let Some(chord) = KeyChord::parse(key) {
                bindings.insert((*action).to_string(), chord);
            }
        }
        Self { bindings }
    }
}

impl Keymap {
    /// Build the defaults, then apply the [keys] overrides.
    pub fn from_config(overrides: &BTreeMap<String, String>) -> Self {
        let mut keymap = Self::default();
        for (action, key) in overrides {
            match KeyChord::parse(key) {
                Some(chord) => {
                    keymap.bindings.insert(action.clone(), chord);
                }
                None => {
                    tracing::warn!(action, key, "ignoring unparsable key binding");
                }
            }
        }
        keymap
    }

    /// The action id triggered by an event, if any.
    ///
    /// Two bindings matching the same event is always a configuration bug: the
    /// old first-match-wins behaviour silently gave one of them the key. Surface
    /// it in debug builds and in the log instead of guessing.
    pub fn action_for(&self, event: &KeyEvent) -> Option<&str> {
        let mut matches = self
            .bindings
            .iter()
            .filter(|(_, chord)| chord.matches(event))
            .map(|(action, _)| action.as_str());
        let first = matches.next()?;
        if let Some(second) = matches.next() {
            debug_assert!(
                false,
                "ambiguous key binding for {event:?}: {first} and {second}"
            );
            tracing::warn!(
                event = ?event,
                first,
                second,
                "ambiguous key binding, using the first action id"
            );
        }
        Some(first)
    }

    /// Printable label for one action id.
    pub fn label(&self, action: &str) -> String {
        self.bindings
            .get(action)
            .map(KeyChord::label)
            .unwrap_or_else(|| "-".to_string())
    }

    /// All bindings as printable pairs, for the help overlay.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.bindings
            .iter()
            .map(|(action, chord)| (action.clone(), chord.label()))
            .collect()
    }
}

fn press(key: KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

/// The next theme key after `current` (wraps).
fn next_theme_key(current: &str) -> String {
    let index = crate::theme::THEME_KEYS
        .iter()
        .position(|key| key.eq_ignore_ascii_case(current))
        .map(|index| (index + 1) % crate::theme::THEME_KEYS.len())
        .unwrap_or(0);
    crate::theme::THEME_KEYS[index].to_string()
}

fn in_playlist_detail(state: &AppState) -> bool {
    state.active_screen() == Screen::Playlists
        && state.library.tab == LibraryTab::Playlists
        && state.library.playlist_open.is_some()
}

/// True when the active screen claims this key, so global bindings must not
/// steal it (for example r is repeat globally but reload in the library).
fn screen_owns(state: &AppState, key: &KeyEvent) -> bool {
    let screen = state.active_screen();
    // A shifted letter is its own key (`G` jumps to the end, `R` rescans);
    // folding it to lowercase would let the screen swallow `R` as `r`.
    let shifted = key.modifiers.contains(KeyModifiers::SHIFT);
    let ch = match key.code {
        KeyCode::Char(c) if !shifted => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    let enter = matches!(key.code, KeyCode::Enter);
    let esc = matches!(key.code, KeyCode::Esc);
    let arrows = matches!(
        key.code,
        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
    );
    let tab = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
    let fn_key = matches!(key.code, KeyCode::F(2..=5));
    // The account phone tab is a live text field: digits type there instead
    // of navigating away. Other account tabs still keep the old behaviour.
    let digit = matches!(key.code, KeyCode::Char('1'..='9'));
    // Only the phone tab is a live text field that consumes digits; on the QR
    // and info tabs the digits stay the global screen shortcuts.
    let account_digit = digit && state.account.tab == AccountTab::Phone;
    match screen {
        Screen::Library | Screen::Favorites | Screen::History | Screen::Playlists => {
            enter
                || arrows
                || esc
                || (screen == Screen::Library && tab)
                || (screen == Screen::History
                    && (tab || matches!(key.code, KeyCode::Char('x' | 'X' | 'b'))))
                || (screen == Screen::History
                    && state.history_page == HistoryPage::Stats
                    && matches!(key.code, KeyCode::Char('h' | 'l')))
                || key.code == KeyCode::F(2)
                || key.code == KeyCode::Char('Z')
                || matches!(key.code, KeyCode::Char('I'))
                || (in_playlist_detail(state) && matches!(key.code, KeyCode::Char('J' | 'K' | 'C')))
                || matches!(
                    ch,
                    Some('j' | 'k' | 'g' | 'a' | 'o' | 'z' | 'n' | 'p' | 'y' | 'r' | 'd')
                )
        }
        Screen::Queue => enter || arrows || esc || matches!(ch, Some('j' | 'k' | 'g' | 'd' | 'c')),
        Screen::Eq => {
            // The EQ screen claims digits 1..=3 for its tabs; digits 4..9 stay
            // the global screen shortcuts.
            fn_key
                || tab
                || esc
                || enter
                || arrows
                || matches!(key.code, KeyCode::Char('1'..='3'))
                || matches!(
                    ch,
                    Some(
                        'j' | 'k'
                            | 'h'
                            | 'l'
                            | 'u'
                            | 'd'
                            | 'y'
                            | 't'
                            | 'p'
                            | 'x'
                            | 'b'
                            | 'c'
                            | 'm'
                            | 's'
                            | 'o'
                            | 'i'
                            | 'v'
                            | 'r'
                            | ' '
                    )
                )
        }
        Screen::Settings => {
            tab
                || esc
                || enter
                || arrows
                // Shift-R is the full reset here, not the global rescan.
                || matches!(key.code, KeyCode::Char('R'))
                || matches!(key.code, KeyCode::Char('1'..='8'))
                || (matches!(key.code, KeyCode::Char('r'))
                    && key.modifiers.contains(KeyModifiers::SHIFT))
                || matches!(ch, Some('j' | 'k' | 'h' | 'l' | 's' | 'r'))
        }
        Screen::Online => {
            tab || esc
                || enter
                || arrows
                || key.code == KeyCode::Char('C')
                || matches!(
                    ch,
                    Some('j' | 'k' | 's' | 'n' | 'r' | 'e' | 'h' | 'c' | 'v' | 'x' | 'w')
                )
        }
        Screen::Account => {
            account_digit
                || tab
                || esc
                || enter
                || arrows
                || matches!(
                    key.code,
                    KeyCode::Backspace | KeyCode::Char('L' | 'I' | 'D')
                )
                || matches!(ch, Some('j' | 'k' | 'i' | 'r' | 'l' | 'a' | 'c' | 'd'))
        }
        Screen::Search => {
            tab || esc
                || enter
                || arrows
                || matches!(ch, Some('i'..='k'))
                || (state.search.tab == SearchTab::Local
                    && matches!(key.code, KeyCode::Char('a' | 'A' | 'z' | 'Z')))
                || (state.search.tab == SearchTab::Online
                    && matches!(ch, Some('c' | 'v' | 'h' | 'e')))
        }
        Screen::Lyrics => {
            enter
                || arrows
                || esc
                || matches!(
                    ch,
                    Some('j' | 'k' | 't' | 'r' | 's' | 'y' | 'Y' | 'e' | ',' | '.' | '0')
                )
        }
        Screen::Player => arrows || matches!(ch, Some('c')),
        Screen::Home => enter || arrows || esc,
        Screen::NowPlaying => {
            enter
                || arrows
                || esc
                || matches!(
                    ch,
                    Some('j' | 'k' | 't' | 'r' | 's' | 'y' | 'Y' | 'e' | ',' | '.' | '0')
                )
        }
        Screen::Help => {
            esc || enter
                || matches!(
                    key.code,
                    KeyCode::Char('?' | 'q' | 'j' | 'k' | 'g' | 'G')
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                        | KeyCode::Home
                        | KeyCode::End
                )
        }
    }
}

/// Translate one key event into view changes and actions.
pub fn handle_key(state: &mut AppState, key: KeyEvent, keymap: &Keymap) -> Vec<Action> {
    if !press(key) {
        return vec![Action::None];
    }
    if state.dialog.is_some() {
        return dialog_key(state, key);
    }
    if let Some(report) = state.scan_report.as_mut().filter(|report| report.is_open()) {
        let page = crate::widgets::scan_report::page_height(state.viewport) as isize;
        match key.code {
            KeyCode::Esc => report.close(),
            KeyCode::F(7) if key.kind == KeyEventKind::Press && key.modifiers.is_empty() => {
                report.close();
            }
            KeyCode::Up | KeyCode::Char('k') => report.scroll(-1),
            KeyCode::Down | KeyCode::Char('j') => report.scroll(1),
            KeyCode::PageUp => report.scroll(-page),
            KeyCode::PageDown => report.scroll(page),
            KeyCode::Home | KeyCode::Char('g') => report.jump_to(false),
            KeyCode::End | KeyCode::Char('G') => report.jump_to(true),
            _ => {}
        }
        return vec![Action::None];
    }
    // External playlist import modal owns every key (typing `q` must insert a
    // letter, never open the quit dialog); a DialogState on top still wins above.
    if state.playlist_import.is_some() {
        return playlist_import_key(state, key);
    }
    // Cast picker modal is likewise modal to all global shortcuts.
    if state.cast.picker_open {
        return cast_picker_key(state, key);
    }
    if state.tag_editor.is_some() {
        return tag_editor_key(state, key);
    }
    if state.online.comments.is_some() {
        return comments_key(state, key);
    }
    if state.online.mv.is_some() {
        return mv_key(state, key);
    }
    if state.lyrics_search.is_some() {
        return lyrics_search_key(state, key);
    }
    if state.help_visible {
        if matches!(key.code, KeyCode::Esc)
            || matches!(key.code, KeyCode::Char('?'))
            || matches!(key.code, KeyCode::Char('q'))
            || matches!(key.code, KeyCode::Enter)
        {
            state.help_visible = false;
        }
        return vec![Action::None];
    }
    // The EQ share-code modal is an overlay owned by the panel, not a
    // DialogState: Enter applies, Esc closes and typing edits the code.
    let active = state.active_screen();
    if active == Screen::Eq && state.eq.share_buffer.is_some() {
        return share_key(state, key);
    }
    let editing = state.search.editing
        || state.settings.is_editing()
        || (active == Screen::Account && state.account.editing != AccountField::None);
    if !editing && key.code == KeyCode::F(6) {
        return toggle_cast_picker(state);
    }
    if !editing && key.code == KeyCode::F(7) && key.modifiers.is_empty() {
        if key.kind == KeyEventKind::Press {
            state.open_scan_report();
        }
        return vec![Action::None];
    }
    if !editing && matches!(key.code, KeyCode::Char('[' | ']')) {
        return vec![Action::Player(match key.code {
            KeyCode::Char('[') => PlayerCommand::Prev,
            _ => PlayerCommand::Next,
        })];
    }
    // n/p page the online results, but on the local tab they stay the global
    // next/prev-track bindings (so rebinding them keeps working).
    let owns_key = screen_owns(state, &key)
        || (active == Screen::Search
            && state.search.tab == SearchTab::Online
            && matches!(key.code, KeyCode::Char('n' | 'p')));
    if !editing
        && !owns_key
        && let Some(action) = keymap.action_for(&key)
        && let Some(result) = global_action(state, action)
    {
        return result;
    }
    if state.search.editing {
        return search_text_key(state, key);
    }
    if state.settings.is_editing() {
        return settings_text_key(state, key);
    }
    if active == Screen::Account && state.account.editing != AccountField::None {
        return account_text_key(state, key);
    }
    let actions = match active {
        Screen::Home => home_key(state, key),
        Screen::Library | Screen::Favorites | Screen::History | Screen::Playlists => {
            library_key(state, key)
        }
        Screen::Search => search_key(state, key),
        Screen::Queue => queue_key(state, key),
        Screen::Player => player_key(state, key),
        Screen::Lyrics | Screen::NowPlaying => lyrics_key(state, key),
        Screen::Eq => eq_key(state, key),
        Screen::Online => online_key(state, key),
        Screen::Account => account_key(state, key),
        Screen::Settings => settings_key(state, key),
        Screen::Help => help_key(state, key),
    };
    if matches!(actions.as_slice(), [Action::None])
        && !owns_key
        && matches!(
            key.code,
            KeyCode::Char('1'..='9') | KeyCode::Char('0') | KeyCode::Tab | KeyCode::BackTab
        )
    {
        return handle_global_navigation(state, key);
    }
    if matches!(actions.as_slice(), [Action::None])
        && active != Screen::Account
        && !editing
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char('U'))
    {
        let opened = state.toggle_tool_window(Screen::Account);
        return vec![if opened {
            Action::Navigate(Screen::Account)
        } else {
            Action::None
        }];
    }
    actions
}

/// Scrolling and dismissal on the Help screen.
///
/// Only the offset lives in state; the renderer clamps it and decides how many
/// lines fit, so `G`/`End` can ask for "to the bottom" with `usize::MAX`.
fn help_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.help_offset = state.help_offset.saturating_add(1);
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.help_offset = state.help_offset.saturating_sub(1);
        }
        KeyCode::PageDown | KeyCode::Char('d') => {
            state.help_offset = state.help_offset.saturating_add(10);
        }
        KeyCode::PageUp | KeyCode::Char('u') => {
            state.help_offset = state.help_offset.saturating_sub(10);
        }
        KeyCode::Char('g') | KeyCode::Home => {
            state.help_offset = 0;
        }
        KeyCode::Char('G') | KeyCode::End => {
            state.help_offset = usize::MAX;
        }
        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?') => {
            state.help_offset = 0;
            state.back();
        }
        _ => {}
    }
    vec![Action::None]
}

fn global_action(state: &mut AppState, action: &str) -> Option<Vec<Action>> {
    let result = match action {
        "playPause" => vec![Action::Player(PlayerCommand::Toggle)],
        "next" => vec![Action::Player(PlayerCommand::Next)],
        "prev" => vec![Action::Player(PlayerCommand::Prev)],
        "volumeUp" => {
            let volume = (state.now.volume + 0.05).min(1.0);
            state.now.volume = volume;
            vec![Action::Player(PlayerCommand::SetVolume(volume))]
        }
        "volumeDown" => {
            let volume = (state.now.volume - 0.05).max(0.0);
            state.now.volume = volume;
            vec![Action::Player(PlayerCommand::SetVolume(volume))]
        }
        "mute" => vec![Action::Player(PlayerCommand::SetMuted(!state.now.muted))],
        "shuffle" => {
            state.shuffle = !state.shuffle;
            vec![Action::Player(PlayerCommand::SetShuffle(state.shuffle))]
        }
        "repeat" => {
            state.repeat = state.repeat.next();
            vec![Action::Player(PlayerCommand::SetRepeat(state.repeat))]
        }
        "theme" => {
            let next = next_theme_key(&state.theme_name);
            state.set_theme(&next);
            vec![Action::SwitchTheme(next)]
        }
        "favorite" => {
            let Some(track) = state.selected_track_in_context() else {
                return Some(vec![Action::None]);
            };
            if track.source == mm_core::SourceKind::Remote {
                state.set_toast("请在在线搜索结果中选中这首歌，按 h 同步酷狗红心");
                return Some(vec![Action::None]);
            }
            let Some(target) = TrackTarget::of(track) else {
                return Some(vec![Action::None]);
            };
            vec![Action::Library(LibraryAction::ToggleFavorite(target))]
        }
        "search" => {
            let opened = state.ensure_tool_window(Screen::Search);
            state.search.editing = true;
            vec![if opened {
                Action::Navigate(Screen::Search)
            } else {
                Action::None
            }]
        }
        "lyrics" => {
            state.navigate(Screen::NowPlaying);
            vec![Action::None]
        }
        "eq" => {
            let opened = state.toggle_tool_window(Screen::Eq);
            vec![if opened {
                Action::Navigate(Screen::Eq)
            } else {
                Action::None
            }]
        }
        "help" => {
            // `0` and `?` both toggle the Help window. The compact overlay
            // stays available to `mm-app` through `Action::ToggleHelp`.
            let opened = state.toggle_tool_window(Screen::Help);
            vec![if opened {
                Action::Navigate(Screen::Help)
            } else {
                Action::None
            }]
        }
        "quit" => {
            state.open_dialog(crate::state::DialogState::quit());
            vec![Action::None]
        }
        "rescan" => {
            state.prompt_scan();
            vec![Action::None]
        }
        _ => return None,
    };
    Some(result)
}

/// Keys while a modal dialog owns the keyboard.
///
/// `Enter` accepts and `Esc` cancels no matter which screen is behind the
/// dialog or whether a text field has focus; both go through the state machine
/// in [`AppState::take_dialog_confirm`] / [`AppState::close_dialog`], the same
/// one the mouse path and `mm-app` use for [`Action::Confirm`] / [`Action::Back`].
fn dialog_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    // A chooser dialog (no text field) owns Up/Down and j/k for its options.
    let has_options = state
        .dialog
        .as_ref()
        .is_some_and(|dialog| !dialog.options.is_empty() && dialog.input.is_none());
    if has_options {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(dialog) = state.dialog.as_mut() {
                    dialog.option = dialog.option.saturating_sub(1);
                }
                return vec![Action::None];
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(dialog) = state.dialog.as_mut() {
                    let last = dialog.options.len().saturating_sub(1);
                    dialog.option = (dialog.option + 1).min(last);
                }
                return vec![Action::None];
            }
            _ => {}
        }
    }
    if let Some(input) = state
        .dialog
        .as_mut()
        .and_then(|dialog| dialog.input.as_mut())
    {
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.push(c);
                return vec![Action::None];
            }
            KeyCode::Backspace => {
                input.backspace();
                return vec![Action::None];
            }
            KeyCode::Delete => {
                input.delete();
                return vec![Action::None];
            }
            KeyCode::Left => {
                input.left();
                return vec![Action::None];
            }
            KeyCode::Right => {
                input.right();
                return vec![Action::None];
            }
            KeyCode::Home => {
                input.cursor = 0;
                return vec![Action::None];
            }
            KeyCode::End => {
                input.cursor = input.buffer.chars().count();
                return vec![Action::None];
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Esc => {
            state.close_dialog();
            vec![Action::Back]
        }
        KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
            if let Some(dialog) = state.dialog.as_mut() {
                dialog.focus_next();
            }
            vec![Action::None]
        }
        KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
            if let Some(dialog) = state.dialog.as_mut() {
                dialog.focus_prev();
            }
            vec![Action::None]
        }
        KeyCode::Enter => {
            // Enter on a two-button dialog whose cancel button is focused
            // cancels, exactly like clicking it.
            let cancels = state
                .dialog
                .as_ref()
                .is_some_and(|dialog| dialog.button_count() > 1 && !dialog.is_confirm());
            if cancels {
                state.close_dialog();
                return vec![Action::Back];
            }
            confirm_dialog(state)
        }
        _ => vec![Action::None],
    }
}

/// Accept the open dialog through the single state machine and add the
/// Settings reset edit that `DialogKind::Info` cannot carry itself.
///
/// Both the keyboard `Enter` path and `mm-app`'s mouse `Action::Confirm` path
/// go through here, so clicking 「确定」 resets settings exactly like Enter.
pub fn confirm_dialog(state: &mut AppState) -> Vec<Action> {
    // Settings reset dialogs are `DialogKind::Info` (state.rs is not ours to
    // extend), so the keymap recognises its own confirmation by title and
    // emits the edit only once the dialog actually closed.
    let pending_reset =
        state
            .dialog
            .as_ref()
            .and_then(|dialog| match (&dialog.kind, dialog.title.as_str()) {
                (DialogKind::Info, RESET_SECTION_DIALOG_TITLE) => {
                    Some(SettingsEdit::ResetSection(state.settings.section))
                }
                (DialogKind::Info, RESET_ALL_DIALOG_TITLE) => Some(SettingsEdit::Reset),
                _ => None,
            });
    let actions = state.confirm_dialog();
    if let Some(edit) = pending_reset
        && !state.has_dialog()
    {
        return vec![Action::Settings(edit)];
    }
    actions
}

/// Keys while the EQ share-code overlay is open (export or import).
///
/// Uses `EqPanel::close_share` / `EqPanel::set_share_code`, so the overlay
/// obeys the same Enter/Accept, Esc/Cancel contract as every dialog.
fn share_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let importing = state.eq.share_import;
    match key.code {
        KeyCode::Esc => {
            state.eq.close_share();
            vec![Action::Back]
        }
        KeyCode::Enter => {
            let code = state.eq.share_buffer.clone().unwrap_or_default();
            state.eq.close_share();
            let code = code.trim().to_string();
            if importing && !code.is_empty() {
                vec![Action::ImportShareCode(code)]
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Backspace if importing => {
            let mut buffer = state.eq.share_buffer.clone().unwrap_or_default();
            buffer.pop();
            state.eq.set_share_code(buffer);
            vec![Action::None]
        }
        KeyCode::Char(c) if importing && !key.modifiers.contains(KeyModifiers::CONTROL) => {
            let mut buffer = state.eq.share_buffer.clone().unwrap_or_default();
            buffer.push(c);
            state.eq.set_share_code(buffer);
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn search_text_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Esc => {
            state.search.editing = false;
            vec![Action::None]
        }
        KeyCode::Enter => {
            state.search.editing = false;
            let query = state.search.query.trim().to_string();
            if query.is_empty() {
                return vec![Action::None];
            }
            if state.search.tab == SearchTab::Online {
                state.online.query = query.clone();
                state.online.loading = true;
                vec![Action::Provider(ProviderAction::Search(query))]
            } else {
                vec![Action::Refresh]
            }
        }
        KeyCode::Backspace => {
            state.search.query.pop();
            state.search.clamp();
            vec![Action::None]
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.search.query.push(c);
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.search.tab = state.search.tab.toggle();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

/// Translate a settings edit into the action mm-app executes.
///
/// Sleep-timer and stop-after-queue rows have dedicated actions, and the UI
/// snapshot is updated immediately so the status bar reflects the change
/// before the next config round-trip.
fn settings_action(state: &mut AppState, edit: SettingsEdit) -> Action {
    match &edit {
        SettingsEdit::Set(SettingsKey::SleepTimerMin, value) => {
            let minutes = value.trim().parse::<u32>().ok().filter(|m| *m > 0);
            state.set_sleep_timer(minutes);
            state.config.playback.sleep_timer_min = minutes.unwrap_or(0);
            rebuild_settings(state);
            Action::SetSleepTimer(minutes)
        }
        SettingsEdit::Set(SettingsKey::StopAfterQueue, value) => {
            state.set_stop_after_queue(value == "true");
            rebuild_settings(state);
            Action::ToggleStopAfterQueue
        }
        SettingsEdit::Set(SettingsKey::SleepStopAfterCurrent, value) => {
            state.config.playback.sleep_stop_after_current = value.trim() == "true";
            rebuild_settings(state);
            Action::Settings(edit)
        }
        SettingsEdit::Set(SettingsKey::Sort, value) => {
            if let Some(key) = SortKey::parse(value) {
                state.config.ui.sort = key;
                state.library.sort = key;
                state.library.sort_desc = false;
                state.library.apply_sort();
            }
            rebuild_settings(state);
            Action::Settings(edit)
        }
        SettingsEdit::Set(SettingsKey::Mouse, value) => {
            state.config.ui.mouse = value.trim() == "true";
            rebuild_settings(state);
            Action::Settings(edit)
        }
        SettingsEdit::Set(SettingsKey::Extensions, value) => {
            let (extensions, _rejected, notice) = crate::state::parse_extensions_checked(value);
            if let Some(message) = notice {
                state.set_toast(message);
            }
            state.config.library.extensions = extensions.clone();
            rebuild_settings(state);
            Action::Settings(SettingsEdit::Set(
                SettingsKey::Extensions,
                extensions.join(" "),
            ))
        }
        // The cover picker reads the config instead of only writing it.
        SettingsEdit::Set(SettingsKey::CoverMode, value) => {
            state.apply_cover_mode(value);
            Action::Settings(edit)
        }
        // The app re-derives the visible document from the untouched one when
        // lyrics.script arrives; mutating `state.lyrics.script` here would make
        // that re-derive see the new script already applied and skip the
        // conversion (the setting would appear to do nothing).
        SettingsEdit::Set(SettingsKey::LyricsScript, _) => Action::Settings(edit),
        SettingsEdit::Set(SettingsKey::LyricsOffsetMs, value) => {
            if let Ok(offset) = value.trim().parse::<i32>() {
                state.lyrics.offset_ms = offset;
                state.config.lyrics.offset_ms = offset;
            }
            Action::Settings(edit)
        }
        // The scan-time prune switch mirrors the config the scanner reads.
        SettingsEdit::Set(SettingsKey::PruneMissing, value) => {
            let on = value.trim() == "true";
            state.config.library.prune_missing = on;
            rebuild_settings(state);
            Action::Settings(edit)
        }
        _ => Action::Settings(edit),
    }
}

/// Enter on an action row of the settings screen.
fn settings_action_row(state: &mut AppState, key: &SettingsKey) -> Vec<Action> {
    match key {
        SettingsKey::Key(id) if id == "action.rescan" => vec![Action::Rescan],
        SettingsKey::Key(id) if id == "action.backupExport" => {
            vec![Action::Library(LibraryAction::ExportBackup)]
        }
        SettingsKey::Key(id) if id == "action.backupImport" => {
            state.open_dialog(crate::state::DialogState::import_backup());
            vec![Action::None]
        }
        SettingsKey::Key(id) if id == "action.castScan" => open_cast_picker(state),
        SettingsKey::Key(id) if id == "action.castDisconnect" => {
            vec![Action::Cast(CastAction::Disconnect)]
        }
        SettingsKey::Key(id) if id == "action.checkUpdate" => vec![Action::CheckUpdate],
        _ => vec![Action::None],
    }
}

/// Open the cast picker (from `F6` or the Audio settings action row) and start discovery.
pub fn open_cast_picker(state: &mut AppState) -> Vec<Action> {
    state.cast.picker_open = true;
    state.cast.scanning = true;
    state.cast.message = None;
    state.cast.selected = clamp_index(state.cast.selected, state.cast.devices.len());
    vec![Action::Cast(CastAction::OpenPicker)]
}

/// Toggle the cast picker from the global `F6` shortcut.
pub fn toggle_cast_picker(state: &mut AppState) -> Vec<Action> {
    if state.cast.picker_open {
        state.cast.picker_open = false;
        vec![Action::Cast(CastAction::ClosePicker)]
    } else {
        open_cast_picker(state)
    }
}

/// Keys while the DLNA cast picker modal is open (M6-07). Always consumes the key.
fn cast_picker_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Esc | KeyCode::F(6) => {
            state.cast.picker_open = false;
            vec![Action::Cast(CastAction::ClosePicker)]
        }
        KeyCode::Char('j') | KeyCode::Down => {
            let last = state.cast.devices.len().saturating_sub(1);
            state.cast.selected = (state.cast.selected.saturating_add(1)).min(last);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.cast.selected = state.cast.selected.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => {
            let selected = clamp_index(state.cast.selected, state.cast.devices.len());
            if let Some(device) = state.cast.devices.get(selected) {
                let id = device.id.clone();
                state.cast.selected = selected;
                state.cast.message = Some("正在连接…".to_string());
                // Close immediately so the user sees the normal TUI and the
                // status-bar cast indicator; mm-app updates CastView on events.
                state.cast.picker_open = false;
                vec![Action::Cast(CastAction::Connect(id))]
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Char('r') => {
            state.cast.scanning = true;
            vec![Action::Cast(CastAction::RefreshDevices)]
        }
        KeyCode::Char('+' | '=') => {
            let volume = state.cast.volume.saturating_add(5).min(100);
            state.cast.volume = volume;
            vec![Action::Cast(CastAction::SetVolume(volume))]
        }
        KeyCode::Char('-') => {
            let volume = state.cast.volume.saturating_sub(5);
            state.cast.volume = volume;
            vec![Action::Cast(CastAction::SetVolume(volume))]
        }
        KeyCode::Char('d') => vec![Action::Cast(CastAction::Disconnect)],
        _ => vec![Action::None],
    }
}

fn playlist_pairs(state: &AppState) -> Vec<(i64, String)> {
    state
        .library
        .playlists
        .iter()
        .map(|playlist| (playlist.id, playlist.name.clone()))
        .collect()
}

pub(crate) fn start_playlist_import(state: &mut AppState) -> Vec<Action> {
    let Some(modal) = state.playlist_import.as_mut() else {
        return vec![Action::None];
    };
    if modal.input.trim().is_empty() {
        modal.message = Some("请先输入分享链接、歌单文本或文件路径".to_string());
        return vec![Action::None];
    }
    let source_kind = modal.source_kind;
    let text = modal.input.trim().to_string();
    modal.stage = PlaylistImportStage::Working;
    modal.message = Some("正在解析来源…".to_string());
    modal.done = 0;
    modal.total = 0;
    modal.cancel_requested = false;
    vec![Action::PlaylistImport(PlaylistImportAction::Start {
        source_kind,
        text,
    })]
}

pub(crate) fn confirm_playlist_import(state: &mut AppState) -> Vec<Action> {
    let Some(modal) = state.playlist_import.as_mut() else {
        return vec![Action::None];
    };
    if modal.matched_count == 0 || modal.cancel_requested {
        modal.message = Some("没有可写入的已匹配曲目".to_string());
        return vec![Action::None];
    }
    let task_id = modal.task_id;
    let target_existing_id = modal.target_existing_id;
    let trimmed = modal.playlist_name.trim().to_string();
    let playlist_name = if trimmed.is_empty() {
        "外部歌单导入".to_string()
    } else {
        trimmed
    };
    let conflict_policy = modal.conflict_policy;
    modal.stage = PlaylistImportStage::Committing;
    modal.message = Some("正在写入本地歌单…".to_string());
    vec![Action::PlaylistImport(PlaylistImportAction::Confirm {
        task_id,
        target_existing_id,
        playlist_name,
        conflict_policy,
    })]
}

/// Keys while the external playlist import modal is open (M6-04).
///
/// Always returns without falling through to global key handling, so typing
/// letters like `q`, `j`, `s` or digits never triggers playback or quit.
fn playlist_import_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let Some(modal) = state.playlist_import.as_ref() else {
        return vec![Action::None];
    };
    let stage = modal.stage;
    match stage {
        PlaylistImportStage::Working => match key.code {
            KeyCode::Esc | KeyCode::Char('c') => {
                let task_id = modal.task_id;
                state.playlist_import = None;
                vec![Action::PlaylistImport(PlaylistImportAction::Cancel {
                    task_id,
                })]
            }
            _ => vec![Action::None],
        },
        PlaylistImportStage::Committing => match key.code {
            KeyCode::Esc | KeyCode::Char('c') => {
                let task_id = modal.task_id;
                state.playlist_import = None;
                vec![Action::PlaylistImport(PlaylistImportAction::Cancel {
                    task_id,
                })]
            }
            _ => vec![Action::None],
        },
        PlaylistImportStage::Done => match key.code {
            KeyCode::Enter | KeyCode::Esc => {
                state.playlist_import = None;
                vec![Action::PlaylistImport(PlaylistImportAction::Close)]
            }
            _ => vec![Action::None],
        },
        PlaylistImportStage::Input => playlist_import_input_key(state, key),
        PlaylistImportStage::Preview => playlist_import_preview_key(state, key),
    }
}

fn playlist_import_input_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
        return start_playlist_import(state);
    }
    if matches!(key.code, KeyCode::Esc) {
        state.playlist_import = None;
        return vec![Action::PlaylistImport(PlaylistImportAction::Close)];
    }
    let pairs = playlist_pairs(state);
    let Some(modal) = state.playlist_import.as_mut() else {
        return vec![Action::None];
    };
    match key.code {
        KeyCode::Tab => {
            modal.move_focus(true);
            vec![Action::None]
        }
        KeyCode::BackTab => {
            modal.move_focus(false);
            vec![Action::None]
        }
        _ => match modal.focus {
            PlaylistImportFocus::SourceKind => {
                match key.code {
                    KeyCode::Left | KeyCode::Char('h') => modal.cycle_source_kind(-1),
                    KeyCode::Right | KeyCode::Char('l') | KeyCode::Enter => {
                        modal.cycle_source_kind(1);
                    }
                    _ => {}
                }
                vec![Action::None]
            }
            PlaylistImportFocus::Input => {
                if ctrl && matches!(key.code, KeyCode::Char('u')) {
                    modal.clear_input();
                    return vec![Action::None];
                }
                match key.code {
                    KeyCode::Char(c) if !ctrl => {
                        modal.push_input_char(c);
                        vec![Action::None]
                    }
                    KeyCode::Backspace => {
                        modal.backspace_input();
                        vec![Action::None]
                    }
                    KeyCode::Enter if modal.source_kind == crate::state::ImportSourceKind::Text => {
                        modal.push_input_char('\n');
                        vec![Action::None]
                    }
                    KeyCode::Enter => start_playlist_import(state),
                    _ => vec![Action::None],
                }
            }
            PlaylistImportFocus::Target => {
                match key.code {
                    KeyCode::Left | KeyCode::Char('h') => modal.cycle_target(&pairs, -1),
                    KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') | KeyCode::Enter => {
                        modal.cycle_target(&pairs, 1);
                    }
                    _ => {}
                }
                vec![Action::None]
            }
            PlaylistImportFocus::PlaylistName => match key.code {
                KeyCode::Char(c) if !ctrl => {
                    modal.playlist_name.push(c);
                    vec![Action::None]
                }
                KeyCode::Backspace => {
                    modal.playlist_name.pop();
                    vec![Action::None]
                }
                KeyCode::Enter => {
                    modal.move_focus(true);
                    vec![Action::None]
                }
                _ => vec![Action::None],
            },
            PlaylistImportFocus::ConflictPolicy => {
                if matches!(
                    key.code,
                    KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Char('h' | 'l')
                        | KeyCode::Char(' ')
                        | KeyCode::Enter
                ) {
                    modal.cycle_conflict_policy(1);
                }
                vec![Action::None]
            }
            PlaylistImportFocus::Button => match key.code {
                KeyCode::Enter => start_playlist_import(state),
                _ => vec![Action::None],
            },
        },
    }
}

fn playlist_import_preview_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    if matches!(key.code, KeyCode::Esc | KeyCode::Char('c')) {
        state.playlist_import = None;
        return vec![Action::PlaylistImport(PlaylistImportAction::Close)];
    }
    let pairs = playlist_pairs(state);
    let Some(modal) = state.playlist_import.as_mut() else {
        return vec![Action::None];
    };
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            modal.move_selected(1);
            return vec![Action::None];
        }
        KeyCode::Char('k') | KeyCode::Up => {
            modal.move_selected(-1);
            return vec![Action::None];
        }
        KeyCode::Char('f') if modal.focus != PlaylistImportFocus::PlaylistName => {
            modal.toggle_unmatched_filter();
            return vec![Action::None];
        }
        KeyCode::Tab => {
            modal.move_focus(true);
            return vec![Action::None];
        }
        KeyCode::BackTab => {
            modal.move_focus(false);
            return vec![Action::None];
        }
        _ => {}
    }
    match modal.focus {
        PlaylistImportFocus::Target => match key.code {
            KeyCode::Left => modal.cycle_target(&pairs, -1),
            KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter => modal.cycle_target(&pairs, 1),
            _ => {}
        },
        PlaylistImportFocus::PlaylistName => match key.code {
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && !matches!(c, 'j' | 'k') =>
            {
                modal.playlist_name.push(c);
            }
            KeyCode::Backspace => {
                modal.playlist_name.pop();
            }
            KeyCode::Enter => modal.move_focus(true),
            _ => {}
        },
        PlaylistImportFocus::ConflictPolicy => {
            if matches!(
                key.code,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Char('h' | 'l')
                    | KeyCode::Char(' ')
                    | KeyCode::Enter
            ) {
                modal.cycle_conflict_policy(1);
            }
        }
        PlaylistImportFocus::Button if key.code == KeyCode::Enter => {
            return confirm_playlist_import(state);
        }
        _ => {}
    }
    vec![Action::None]
}

/// Handle bracketed-paste text from the terminal when mm-app forwards
/// `crossterm::event::Event::Paste` here. Inserts into the active text field
/// without interpreting its characters as shortcuts.
pub fn handle_paste(state: &mut AppState, text: &str) -> Vec<Action> {
    if let Some(modal) = state.playlist_import.as_mut() {
        if modal.stage == PlaylistImportStage::Input {
            match modal.focus {
                PlaylistImportFocus::PlaylistName => {
                    modal
                        .playlist_name
                        .push_str(&text.replace(['\n', '\r'], " "));
                }
                _ => modal.insert_text(text),
            }
        }
        return vec![Action::None];
    }
    if let Some(dialog) = state.dialog.as_mut()
        && let Some(input) = dialog.input.as_mut()
    {
        input.insert_str(&text.replace(['\n', '\r'], " "));
    }
    vec![Action::None]
}

/// Activate the focused settings row (Enter, or a double click in the mouse
/// layer). Action rows run, text rows start editing, everything else cycles.
pub fn activate_settings_row(state: &mut AppState) -> Vec<Action> {
    let kind = state.settings.current().map(|item| item.kind.clone());
    let key = state.settings.current().map(|item| item.key.clone());
    match (kind, key) {
        (Some(crate::state::SettingKind::Action), Some(key)) => settings_action_row(state, &key),
        (Some(crate::state::SettingKind::Text), _) => {
            state.settings.begin_edit();
            vec![Action::None]
        }
        _ => match state.settings.cycle_value(1) {
            Some(edit) => vec![settings_action(state, edit)],
            None => vec![Action::None],
        },
    }
}

fn rebuild_settings(state: &mut AppState) {
    let config = state.config.clone();
    state.settings.rebuild(&config, &config.keys);
}

fn settings_text_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Esc => {
            state.settings.cancel_edit();
            vec![Action::None]
        }
        KeyCode::Enter => match state.settings.commit_edit() {
            Some(edit) => vec![settings_action(state, edit)],
            None => vec![Action::None],
        },
        _ => {
            if let Some(edit) = state.settings.editing.as_mut() {
                match key.code {
                    KeyCode::Char(c) => edit.push(c),
                    KeyCode::Backspace => edit.backspace(),
                    KeyCode::Delete => edit.delete(),
                    KeyCode::Left => edit.left(),
                    KeyCode::Right => edit.right(),
                    _ => {}
                }
            }
            vec![Action::None]
        }
    }
}

fn home_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let rows = state.home.recent.len();
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.home.selection = clamp_index(state.home.selection + 1, rows);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.home.selection = state.home.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => {
            let track = state.selected_track_in_context().cloned();
            match track {
                Some(track) => crate::action::play_selection(state, track),
                None => vec![Action::None],
            }
        }
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn move_selection(selection: &mut usize, offset: &mut usize, delta: i32, len: usize) {
    let next = (*selection as i64 + i64::from(delta)).max(0) as usize;
    *selection = clamp_index(next, len);
    *offset = scroll_window(*offset, *selection, 20, len);
}

/// Keys while the single-file tag editor modal owns the keyboard.
///
/// `Esc` in edit mode reverts the field; outside edit mode it closes the
/// modal. `Enter` starts editing a field, commits the field, or activates the
/// 保存 / 取消 button row. `Ctrl+S` saves from any row.
fn tag_editor_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
        return crate::state::submit_tag_editor(state);
    }
    let editing = state
        .tag_editor
        .as_ref()
        .is_some_and(|editor| editor.editing);
    if editing {
        match key.code {
            KeyCode::Esc => {
                if let Some(editor) = state.tag_editor.as_mut() {
                    editor.cancel_edit();
                }
            }
            KeyCode::Enter => {
                if let Some(editor) = state.tag_editor.as_mut() {
                    editor.commit_edit();
                }
            }
            KeyCode::Backspace => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.backspace();
                }
            }
            KeyCode::Delete => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.delete();
                }
            }
            KeyCode::Left => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.left();
                }
            }
            KeyCode::Right => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.right();
                }
            }
            KeyCode::Home => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.cursor = 0;
                }
            }
            KeyCode::End => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.cursor = row.edit.buffer.chars().count();
                }
            }
            KeyCode::Char(ch) if !ctrl => {
                if let Some(editor) = state.tag_editor.as_mut()
                    && let Some(row) = editor.rows.get_mut(editor.focus)
                {
                    row.edit.push(ch);
                }
            }
            _ => {}
        }
        return vec![Action::None];
    }
    let (focus, save_row, cancel_row) = match state.tag_editor.as_ref() {
        Some(editor) => (editor.focus, editor.save_row(), editor.cancel_row()),
        None => return vec![Action::None],
    };
    match key.code {
        KeyCode::Esc => {
            state.tag_editor = None;
            vec![Action::None]
        }
        KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
            if let Some(editor) = state.tag_editor.as_mut() {
                editor.move_focus(1);
            }
            vec![Action::None]
        }
        KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
            if let Some(editor) = state.tag_editor.as_mut() {
                editor.move_focus(-1);
            }
            vec![Action::None]
        }
        KeyCode::Enter => {
            if focus == save_row {
                crate::state::submit_tag_editor(state)
            } else if focus == cancel_row {
                state.tag_editor = None;
                vec![Action::None]
            } else {
                if let Some(editor) = state.tag_editor.as_mut() {
                    editor.begin_edit();
                }
                vec![Action::None]
            }
        }
        _ => vec![Action::None],
    }
}

fn library_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    if state.active_screen() == Screen::History && state.screen == Screen::History {
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                state.history_page = match state.history_page {
                    HistoryPage::Recent => HistoryPage::Stats,
                    HistoryPage::Stats => HistoryPage::Recent,
                };
                return match state.history_page {
                    HistoryPage::Stats => {
                        vec![Action::Library(LibraryAction::LoadListeningStats)]
                    }
                    HistoryPage::Recent => vec![Action::None],
                };
            }
            _ if state.history_page == HistoryPage::Stats => {
                return match key.code {
                    KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') => {
                        state.stats_all_time = !state.stats_all_time;
                        vec![Action::None]
                    }
                    KeyCode::Char('b') => {
                        state.stats_board = (state.stats_board + 1) % 3;
                        vec![Action::None]
                    }
                    KeyCode::Char('r') => {
                        vec![Action::Library(LibraryAction::LoadListeningStats)]
                    }
                    KeyCode::Char('x') => {
                        vec![Action::Library(LibraryAction::ExportListeningStats {
                            json: false,
                        })]
                    }
                    KeyCode::Char('X') => {
                        vec![Action::Library(LibraryAction::ExportListeningStats {
                            json: true,
                        })]
                    }
                    KeyCode::Esc => {
                        state.history_page = HistoryPage::Recent;
                        vec![Action::None]
                    }
                    _ => vec![Action::None],
                };
            }
            _ => {}
        }
    }
    let len = state.library.visible_len();
    let page = 10u32;
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.library.selection = clamp_index(state.library.selection.saturating_add(1), len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.library.selection = state.library.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Char('g') => {
            state.library.selection = 0;
            state.library.offset = 0;
            vec![Action::None]
        }
        KeyCode::Char('G') => {
            state.library.selection = len.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.library.selection = clamp_index(state.library.selection + page as usize, len);
            vec![Action::None]
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.library.selection = state.library.selection.saturating_sub(page as usize);
            vec![Action::None]
        }
        KeyCode::Enter => {
            // On the playlist list a row is a playlist, not a track: open it
            // so its songs can be browsed and played.
            if state.library.tab == LibraryTab::Playlists && state.library.playlist_open.is_none() {
                return match state.playlist_at_selection() {
                    Some((id, _)) => {
                        vec![Action::Library(LibraryAction::LoadPlaylistTracks(id))]
                    }
                    None => vec![Action::None],
                };
            }
            match state.library.selected_track_or_first().cloned() {
                Some(track) => crate::action::play_selection(state, track),
                None => vec![Action::None],
            }
        }
        KeyCode::Char('d')
            if state.active_screen() == Screen::Playlists
                && state.library.tab == LibraryTab::Playlists =>
        {
            if let Some((id, name)) = state.playlist_at_selection() {
                state.open_dialog(crate::state::DialogState::delete_playlist(id, &name));
            } else if let Some(playlist) = state.library.playlist_open.as_ref()
                && let Some(track) = state.selected_track_in_context()
                && let Some(dialog) = crate::state::DialogState::remove_track(track, playlist)
            {
                state.open_dialog(dialog);
            }
            vec![Action::None]
        }
        KeyCode::Char('C') if in_playlist_detail(state) => {
            // FIX-14: all context validation lives in the app; the keymap only
            // requests resuming the current page's bucket.
            vec![Action::Provider(ProviderAction::ResumeBucket)]
        }
        KeyCode::Char('J' | 'K') if in_playlist_detail(state) => {
            // In an opened playlist J/K move the selected track down/up, like
            // the queue; elsewhere there is no open playlist to reorder.
            let delta = if matches!(key.code, KeyCode::Char('J')) {
                1
            } else {
                -1
            };
            match state.library.move_open_playlist_item(delta) {
                Some((playlist, track, from, to)) => {
                    vec![Action::Library(LibraryAction::MovePlaylistItem {
                        playlist,
                        track,
                        from,
                        to,
                    })]
                }
                None => vec![Action::None],
            }
        }
        KeyCode::Char('a' | 'A') => enqueue_selection(state, key.code == KeyCode::Char('A')),
        KeyCode::Char('o') => {
            state.library.next_sort();
            vec![Action::None]
        }
        KeyCode::Char('z' | 'Z') => change_rating(state, key.code == KeyCode::Char('z')),
        KeyCode::F(2) => {
            if let Some((id, name)) = state.playlist_at_selection() {
                state.open_dialog(crate::state::DialogState::rename_playlist(id, &name));
            } else {
                state.set_toast("请先在播放列表上选择一个歌单");
            }
            vec![Action::None]
        }
        KeyCode::Char('n') => {
            state.open_dialog(crate::state::DialogState::create_playlist());
            vec![Action::None]
        }
        KeyCode::Char('p') => {
            if let Some(track) = state.library.selected_track_or_first() {
                if track.source == mm_core::SourceKind::Remote {
                    state.set_toast("在线曲目请在酷狗客户端操作");
                } else if state.library.playlists.is_empty() {
                    state.set_toast("还没有播放列表 · 按 n 新建");
                } else if let Some(target) = TrackTarget::of(track) {
                    let options: Vec<(i64, String)> = state
                        .library
                        .playlists
                        .iter()
                        .map(|playlist| (playlist.id, playlist.name.clone()))
                        .collect();
                    state.open_dialog(crate::state::DialogState::pick_playlist(target, &options));
                }
            }
            vec![Action::None]
        }
        KeyCode::Char('i') => {
            state.open_dialog(crate::state::DialogState::import_playlist());
            vec![Action::None]
        }
        KeyCode::Char('O') if state.screen == crate::state::Screen::Playlists => {
            let target = state
                .library
                .playlist_open
                .as_ref()
                .map(|open| (open.id, open.name.clone()))
                .or_else(|| state.playlist_at_selection());
            match target {
                Some((id, name)) => {
                    state.open_dialog(crate::state::DialogState::export_playlist(id, &name));
                }
                None => state.set_toast("请先选择一个歌单再导出"),
            }
            vec![Action::None]
        }
        KeyCode::Char('I') => {
            // Open the v0.6 external URL / plain-text playlist import modal.
            state.playlist_import = Some(crate::state::PlaylistImportModal::default());
            vec![Action::Library(LibraryAction::LoadPlaylists)]
        }
        KeyCode::Char('E') => {
            let selected = state.library.selected_track().cloned();
            match selected {
                Some(track)
                    if track.source == mm_core::SourceKind::Local
                        && !track.is_virtual()
                        && track.id.is_persisted()
                        && track.path.is_some() =>
                {
                    state.tag_editor = Some(crate::state::TagEditorState::for_track(&track));
                }
                Some(track) if track.is_virtual() => {
                    state.set_toast("CUE 虚拟曲目不支持标签编辑（请编辑镜像文件或 CUE 文本）");
                }
                Some(_) => state.set_toast("仅支持编辑本地曲目"),
                None => state.set_toast("请先选择一个本地曲目"),
            }
            vec![Action::None]
        }
        KeyCode::Char('y') => vec![Action::Library(LibraryAction::ExportBackup)],
        KeyCode::Char('x') if state.library.tab == LibraryTab::Tracks => {
            state.library.unsupported_only = !state.library.unsupported_only;
            state.library.selection = 0;
            state.library.offset = 0;
            if state.library.unsupported_only {
                let count = state.library.unsupported_count();
                state.set_toast(format!(
                    "仅显示格式不支持的旧曲目（{count} 首）· 再按 x 取消"
                ));
            } else {
                state.set_toast("已显示全部曲目");
            }
            vec![Action::None]
        }
        KeyCode::Char('X') if state.library.tab == LibraryTab::Tracks => {
            let count = state.library.unsupported_count();
            if count == 0 {
                state.set_toast("没有格式不支持的曲目");
            } else {
                state.open_dialog(crate::state::DialogState::remove_unsupported(count));
            }
            vec![Action::None]
        }
        KeyCode::Char('r') => {
            if state.screen == Screen::Favorites {
                vec![Action::Provider(ProviderAction::LoadLikedPlaylist)]
            } else {
                vec![Action::Library(LibraryAction::LoadPlaylists)]
            }
        }
        KeyCode::Char('h') | KeyCode::BackTab if state.screen == Screen::Library => {
            let index = LibraryTab::LOCAL
                .iter()
                .position(|tab| *tab == state.library.local_tab)
                .unwrap_or(0);
            let next =
                LibraryTab::LOCAL[(index + LibraryTab::LOCAL.len() - 1) % LibraryTab::LOCAL.len()];
            state.library.local_tab = next;
            state.library.tab = next;
            state.library.selection = 0;
            state.library.offset = 0;
            vec![Action::None]
        }
        KeyCode::Tab if state.screen == Screen::Library => {
            let index = LibraryTab::LOCAL
                .iter()
                .position(|tab| *tab == state.library.local_tab)
                .unwrap_or(0);
            let next = LibraryTab::LOCAL[(index + 1) % LibraryTab::LOCAL.len()];
            state.library.local_tab = next;
            state.library.tab = next;
            state.library.selection = 0;
            state.library.offset = 0;
            vec![Action::None]
        }
        KeyCode::Left | KeyCode::Esc => {
            if in_playlist_detail(state) && state.library.close_playlist() {
                return vec![Action::None];
            }
            // Only the 本地音乐 tab strip is a sub-level of this screen; the
            // 我最喜爱 / 播放历史 / 自建歌单 screens are their own destinations, so
            // Esc there goes back like every other screen instead of silently
            // swapping the body for 曲目 behind the old title.
            if state.screen == Screen::Library && state.library.tab != LibraryTab::Tracks {
                state.library.local_tab = LibraryTab::Tracks;
                state.library.tab = LibraryTab::Tracks;
                state.library.selection = 0;
                state.library.offset = 0;
            } else {
                state.back();
            }
            vec![Action::None]
        }
        KeyCode::Right if state.screen == Screen::Library => {
            let index = LibraryTab::LOCAL
                .iter()
                .position(|tab| *tab == state.library.local_tab)
                .unwrap_or(0);
            let next = LibraryTab::LOCAL[(index + 1) % LibraryTab::LOCAL.len()];
            state.library.local_tab = next;
            state.library.tab = next;
            state.library.selection = 0;
            state.library.offset = 0;
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn search_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let len = state.search.visible_len();
    match key.code {
        KeyCode::Char('/') => {
            state.search.editing = true;
            vec![Action::None]
        }
        KeyCode::Char('i') => {
            state.search.editing = true;
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.search.tab = state.search.tab.toggle();
            state.search.selection = 0;
            state.search.offset = 0;
            vec![Action::None]
        }
        KeyCode::Left | KeyCode::Right if state.search.tab == SearchTab::Online => {
            search_step_category(state, key.code == KeyCode::Right)
        }
        KeyCode::Char('j') | KeyCode::Down => {
            state.search.selection = clamp_index(state.search.selection + 1, len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.search.selection = state.search.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => match state.search.tab {
            SearchTab::Local => {
                let track = state.selected_track_in_context().cloned();
                match track {
                    Some(track) => crate::action::play_selection(state, track),
                    None => vec![Action::None],
                }
            }
            SearchTab::Online => search_open_selected(state),
        },
        KeyCode::Char('z' | 'Z') if state.search.tab == SearchTab::Local => {
            change_rating(state, key.code == KeyCode::Char('z'))
        }
        KeyCode::Char('a' | 'A') if state.search.tab == SearchTab::Local => {
            enqueue_selection(state, key.code == KeyCode::Char('A'))
        }
        KeyCode::Char('c' | 'v' | 'h' | 'e') if state.search.tab == SearchTab::Online => {
            context_track_action(state, key.code)
        }
        KeyCode::Char('n') if state.search.tab == SearchTab::Online => {
            vec![Action::Provider(ProviderAction::NextPage)]
        }
        KeyCode::Char('p') if state.search.tab == SearchTab::Online => {
            vec![Action::Provider(ProviderAction::PrevPage)]
        }
        KeyCode::Esc => {
            state.search.editing = false;
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn enqueue_selection(state: &mut AppState, insert_next: bool) -> Vec<Action> {
    // Only the library's grouped tabs resolve a group to its first track.
    let selected = if state.active_screen() == Screen::Library {
        state.library.selected_track_or_first()
    } else {
        state.selected_track_in_context()
    };
    let Some(track) = selected else {
        return vec![Action::None];
    };
    if track.source == mm_core::SourceKind::Remote {
        state.set_toast("在线曲目请在酷狗客户端操作");
        return vec![Action::None];
    }
    let tracks = vec![track.clone()];
    if insert_next {
        state.set_toast(if state.shuffle {
            "已插入队列（随机播放中，不保证下一首）"
        } else {
            "已插入下一首"
        });
        vec![Action::Player(PlayerCommand::InsertNext(tracks))]
    } else {
        vec![Action::Player(PlayerCommand::Enqueue(tracks))]
    }
}

fn change_rating(state: &mut AppState, increase: bool) -> Vec<Action> {
    let Some(track) = state.selected_track_in_context() else {
        return vec![Action::None];
    };
    if track.source == mm_core::SourceKind::Remote {
        state.set_toast("在线曲目请在酷狗客户端操作");
        return vec![Action::None];
    }
    let Some(target) = TrackTarget::of(track) else {
        return vec![Action::None];
    };
    let step = if increase { 1 } else { 5 };
    let stars = (track.rating.min(5) + step) % 6;
    vec![Action::Library(LibraryAction::SetRating {
        track: target,
        stars,
    })]
}

/// Cycle the online search category and re-run the query when one is typed.
fn search_step_category(state: &mut AppState, forward: bool) -> Vec<Action> {
    state.search.category = if forward {
        state.search.category.next()
    } else {
        state.search.category.prev()
    };
    state.search.selection = 0;
    state.search.offset = 0;
    state.search.page = 1;
    state.search.has_more = false;
    state.search.total = 0;
    state.search.online.clear();
    let query = state.search.query.trim().to_string();
    if query.is_empty() {
        state.search.loading = false;
        state.set_toast(format!("搜索分类：{}", state.search.category.title()));
        vec![Action::None]
    } else {
        state.search.loading = true;
        state.online.message = None;
        vec![Action::Provider(ProviderAction::Search(query))]
    }
}

fn search_open_selected(state: &mut AppState) -> Vec<Action> {
    match state.search.online.get(state.search.selection).cloned() {
        Some(SearchHit::Track(track)) => vec![Action::Provider(ProviderAction::PlayTrack(track))],
        Some(SearchHit::Playlist(list)) => {
            vec![Action::Provider(ProviderAction::OpenPlaylist(list.id))]
        }
        Some(SearchHit::Album(album)) => {
            vec![Action::Provider(ProviderAction::OpenAlbum(album.id))]
        }
        Some(SearchHit::Artist(artist)) => {
            vec![Action::Provider(ProviderAction::OpenArtist(artist.id))]
        }
        Some(SearchHit::Mv(mv)) => {
            let id = mv.id.clone();
            let title = format!("{} · {}", mv.artist, mv.title);
            let mut modal = MvModal::new(String::new(), title);
            modal.items = vec![mv];
            state.online.mv = Some(modal);
            vec![Action::Provider(ProviderAction::LoadMvDetail(id))]
        }
        None => vec![Action::None],
    }
}

/// Selected online track in the active context (detail, search hits, daily,
/// recommended songs or FM).
fn current_online_track(state: &AppState) -> Option<mm_core::RemoteTrack> {
    match state.active_screen() {
        Screen::Search if state.search.tab == SearchTab::Online => state
            .search
            .online
            .get(state.search.selection)
            .and_then(|hit| hit.track().cloned()),
        Screen::Online => {
            if let Some(detail) = state.online.detail.as_ref() {
                if detail.album_focused() {
                    return None;
                }
                return detail.selected().cloned();
            }
            if state.online.tab == OnlineTab::Fm && state.online.fm.active {
                return state.online.fm.current.clone();
            }
            if state.online.tab == OnlineTab::Brush && state.online.brush.active {
                return state.online.brush.current.clone();
            }
            state.online.selected_track()
        }
        _ => None,
    }
}

/// Shared e/h/c/v handling for the selected online track.
fn context_track_action(state: &mut AppState, code: KeyCode) -> Vec<Action> {
    let Some(track) = current_online_track(state) else {
        return vec![Action::None];
    };
    match code {
        KeyCode::Char('e') => vec![Action::Provider(ProviderAction::EnqueueTrack(track))],
        KeyCode::Char('h') => toggle_online_like(state, track),
        KeyCode::Char('c') => vec![Action::Provider(ProviderAction::OpenComments(track))],
        KeyCode::Char('v') => vec![Action::Provider(ProviderAction::OpenMv(track))],
        _ => vec![Action::None],
    }
}

/// Optimistically flip the online heart; the app rolls it back on failure.
fn toggle_online_like(state: &mut AppState, track: mm_core::RemoteTrack) -> Vec<Action> {
    let id = track.id.clone();
    if state.online.is_like_pending(&id) {
        state.set_toast("红心同步中…");
        return vec![Action::None];
    }
    if !state.account.is_logged_in() && !state.online.account.logged_in {
        state.set_toast("请先登录酷狗账号 · 按 U 打开账号");
        return vec![Action::None];
    }
    let liked = !state.online.is_liked(&id);
    state.online.set_liked_id(&id, liked);
    state.online.liked_pending.insert(id);
    vec![Action::Provider(ProviderAction::ToggleLike(track))]
}

fn queue_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let len = state.queue.len();
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            move_selection(&mut state.queue_selection, &mut state.queue_offset, 1, len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            move_selection(&mut state.queue_selection, &mut state.queue_offset, -1, len);
            vec![Action::None]
        }
        KeyCode::Char('g') => {
            state.queue_selection = 0;
            state.queue_offset = 0;
            vec![Action::None]
        }
        KeyCode::Char('G') => {
            state.queue_selection = len.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => vec![Action::Player(PlayerCommand::JumpTo(state.queue_selection))],
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            move_selection(&mut state.queue_selection, &mut state.queue_offset, 3, len);
            vec![Action::None]
        }
        KeyCode::Char('d') => {
            if let Some(track) = state.queue.get(state.queue_selection) {
                let title = if track.title.is_empty() {
                    "未命名曲目".to_string()
                } else {
                    track.title.clone()
                };
                let dialog =
                    crate::state::DialogState::remove_queue_entry(state.queue_selection, &title);
                state.open_dialog(dialog);
            }
            vec![Action::None]
        }
        KeyCode::Char('J') => {
            let from = state.queue_selection;
            let to = (from + 1).min(len.saturating_sub(1));
            state.queue_selection = to;
            vec![Action::Player(PlayerCommand::Move { from, to })]
        }
        KeyCode::Char('K') => {
            let from = state.queue_selection;
            let to = from.saturating_sub(1);
            state.queue_selection = to;
            vec![Action::Player(PlayerCommand::Move { from, to })]
        }
        KeyCode::Char('c') => {
            state.open_dialog(crate::state::DialogState::clear_queue());
            vec![Action::None]
        }
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn player_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let step = if key.modifiers.contains(KeyModifiers::SHIFT) {
        30_000
    } else {
        5_000
    };
    match key.code {
        KeyCode::Left => vec![Action::Player(PlayerCommand::SeekBy(-step))],
        KeyCode::Right => vec![Action::Player(PlayerCommand::SeekBy(step))],
        KeyCode::Up => vec![Action::Player(PlayerCommand::SetVolume(
            (state.now.volume + 0.05).min(1.0),
        ))],
        KeyCode::Down => vec![Action::Player(PlayerCommand::SetVolume(
            (state.now.volume - 0.05).max(0.0),
        ))],
        KeyCode::Char('h') => vec![Action::Player(PlayerCommand::SeekBy(-step))],
        KeyCode::Char('l') => {
            state.navigate(Screen::Lyrics);
            vec![Action::None]
        }
        KeyCode::Char('c') => {
            let opened = state.toggle_tool_window(Screen::Queue);
            vec![if opened {
                Action::Navigate(Screen::Queue)
            } else {
                Action::None
            }]
        }
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

/// A manual lyric key leaves follow mode, anchored on the line the view was
/// following so the first step starts from what is on screen.
fn leave_lyrics_follow(state: &mut AppState) {
    if state.lyrics_follow {
        state.lyrics_selection = crate::screens::lyrics::anchor(state);
        state.lyrics_follow = false;
    }
}

fn lyrics_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let len = state.lyrics.lines.len();
    let step = if key.modifiers.contains(KeyModifiers::SHIFT) {
        30_000
    } else {
        5_000
    };
    match key.code {
        KeyCode::Left | KeyCode::Char('h') => {
            vec![Action::Player(PlayerCommand::SeekBy(-step))]
        }
        KeyCode::Right => vec![Action::Player(PlayerCommand::SeekBy(step))],
        KeyCode::Char('j') | KeyCode::Down => {
            leave_lyrics_follow(state);
            state.lyrics_selection = clamp_index(state.lyrics_selection + 1, len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            leave_lyrics_follow(state);
            state.lyrics_selection = state.lyrics_selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => {
            // While following, the cursor is the active (sung) line, not the
            // stale manual selection the pane does not draw.
            let index = crate::screens::lyrics::anchor(state);
            let line = state.lyrics.lines.get(index);
            match line {
                Some(line) => {
                    let target = mm_core::seek_ms_for_line(
                        line.start_ms,
                        state.lyrics.offset_ms,
                        state.now.duration_ms,
                    );
                    vec![Action::Player(PlayerCommand::Seek(
                        std::time::Duration::from_millis(target),
                    ))]
                }
                None => vec![Action::None],
            }
        }
        KeyCode::Char('t') => {
            state.show_translation = !state.show_translation;
            state.config.lyrics.show_translation = state.show_translation;
            vec![Action::Settings(SettingsEdit::Set(
                SettingsKey::ShowTranslation,
                state.show_translation.to_string(),
            ))]
        }
        KeyCode::Char('r') => {
            // Refresh the lyrics of the current track; the app decides whether
            // that means a re-read or an online lookup, and reports progress
            // through `AppState::set_lyrics_status`.
            vec![Action::Refresh]
        }
        // M5-03: open the manual lyric search modal, prefilled from the track.
        KeyCode::Char('s') => {
            let title = state
                .now
                .track
                .as_ref()
                .map(|track| track.title.clone())
                .unwrap_or_default();
            let artist = state
                .now
                .track
                .as_ref()
                .map(|track| track.artist.clone())
                .unwrap_or_default();
            let mut modal =
                LyricsSearchModal::for_track(&title, &artist, state.lyrics_has_saved_choice);
            modal.track_duration_ms = state.now.duration_ms;
            state.lyrics_search = Some(modal);
            vec![Action::None]
        }
        // M5-05: copy current line / full text (translation & romanization
        // follow the two display toggles).
        KeyCode::Char('y') => match lyrics_line_copy_text(state) {
            Some(text) => vec![Action::Provider(ProviderAction::CopyText(text))],
            None => vec![Action::None],
        },
        KeyCode::Char('Y') => {
            let text = lyrics_all_copy_text(state);
            if text.is_empty() {
                vec![Action::None]
            } else {
                vec![Action::Provider(ProviderAction::CopyText(text))]
            }
        }
        KeyCode::Char('e') => vec![Action::ExportLyrics],
        // M5-04: per-track offset nudge (100 ms) and reset.
        KeyCode::Char(',') => vec![Action::LyricsTrackOffset {
            delta_ms: Some(-100),
        }],
        KeyCode::Char('.') => vec![Action::LyricsTrackOffset {
            delta_ms: Some(100),
        }],
        KeyCode::Char('0') => vec![Action::LyricsTrackOffset { delta_ms: None }],
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

/// Copy text of one lyric line with optional translation / romanization rows.
fn lyric_line_to_text(
    line: &mm_core::LyricLine,
    show_translation: bool,
    show_romanization: bool,
) -> String {
    let mut out = line.text.clone();
    if show_translation
        && let Some(t) = line.translation.as_deref()
        && !t.trim().is_empty()
    {
        out.push('\n');
        out.push_str(t);
    }
    if show_romanization
        && let Some(r) = line.romanization.as_deref()
        && !r.trim().is_empty()
    {
        out.push('\n');
        out.push_str(r);
    }
    out
}

/// Current lyric line (anchored like Enter/seek) formatted for the clipboard.
fn lyrics_line_copy_text(state: &AppState) -> Option<String> {
    if state.lyrics.lines.is_empty() {
        return None;
    }
    let index = crate::screens::lyrics::anchor(state);
    state
        .lyrics
        .lines
        .get(index)
        .map(|line| lyric_line_to_text(line, state.show_translation, state.show_romanization))
}

/// Whole visible document formatted for the clipboard.
fn lyrics_all_copy_text(state: &AppState) -> String {
    let mut out = String::new();
    for line in &state.lyrics.lines {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&lyric_line_to_text(
            line,
            state.show_translation,
            state.show_romanization,
        ));
    }
    out
}

/// Action that downloads a live preview of the highlighted candidate.
fn preview_selected_lyric(state: &mut AppState) -> Vec<Action> {
    let Some(modal) = state.lyrics_search.as_mut() else {
        return vec![Action::None];
    };
    let Some(candidate) = modal.current_candidate().cloned() else {
        return vec![Action::None];
    };
    modal.preview_loading = true;
    modal.preview_error = None;
    modal.seq = modal.seq.wrapping_add(1);
    vec![Action::Provider(ProviderAction::PreviewLyrics {
        id: candidate.id,
        accesskey: candidate.accesskey,
        format: candidate.format,
    })]
}

/// Key handling while the manual lyric-search modal is open (M5-03).
fn lyrics_search_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    // Ctrl+R restores automatic matching (clears the remembered choice).
    if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
        state.lyrics_search = None;
        return vec![Action::Provider(ProviderAction::RestoreAutoLyrics)];
    }
    let Some(modal) = state.lyrics_search.as_mut() else {
        return vec![Action::None];
    };
    match key.code {
        KeyCode::Esc => {
            state.lyrics_search = None;
            vec![Action::None]
        }
        KeyCode::Tab => {
            modal.focus = match modal.focus {
                LyricsSearchFocus::Title => LyricsSearchFocus::Artist,
                LyricsSearchFocus::Artist => LyricsSearchFocus::Candidates,
                LyricsSearchFocus::Candidates => LyricsSearchFocus::Title,
            };
            if modal.focus == LyricsSearchFocus::Candidates && !modal.candidates.is_empty() {
                preview_selected_lyric(state)
            } else {
                vec![Action::None]
            }
        }
        KeyCode::BackTab => {
            modal.focus = match modal.focus {
                LyricsSearchFocus::Title => LyricsSearchFocus::Candidates,
                LyricsSearchFocus::Artist => LyricsSearchFocus::Title,
                LyricsSearchFocus::Candidates => LyricsSearchFocus::Artist,
            };
            vec![Action::None]
        }
        KeyCode::Down => {
            if matches!(modal.focus, LyricsSearchFocus::Candidates) && !modal.candidates.is_empty()
            {
                modal.selected = (modal.selected + 1).min(modal.candidates.len() - 1);
                preview_selected_lyric(state)
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Up => {
            if matches!(modal.focus, LyricsSearchFocus::Candidates) && !modal.candidates.is_empty()
            {
                modal.selected = modal.selected.saturating_sub(1);
                preview_selected_lyric(state)
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Enter => match modal.focus {
            LyricsSearchFocus::Title | LyricsSearchFocus::Artist => {
                modal.loading = true;
                modal.error = None;
                modal.candidates.clear();
                modal.selected = 0;
                modal.preview = None;
                modal.preview_error = None;
                vec![Action::Provider(ProviderAction::SearchLyrics {
                    title: modal.title.trim().to_string(),
                    artist: modal.artist.trim().to_string(),
                })]
            }
            LyricsSearchFocus::Candidates => {
                let Some(candidate) = modal.current_candidate().cloned() else {
                    return vec![Action::None];
                };
                let choice = ProviderAction::ApplyLyricChoice {
                    id: candidate.id,
                    accesskey: candidate.accesskey,
                    format: candidate.format,
                    title: candidate.title,
                    artist: candidate.artist,
                    duration_ms: candidate.duration_ms,
                    target_track_key: modal.target_track_key.clone(),
                    pref_key: modal.pref_key.clone(),
                    generation: modal.generation,
                };
                state.lyrics_search = None;
                vec![Action::Provider(choice)]
            }
        },
        KeyCode::Backspace => {
            match modal.focus {
                LyricsSearchFocus::Title => {
                    modal.title.pop();
                }
                LyricsSearchFocus::Artist => {
                    modal.artist.pop();
                }
                LyricsSearchFocus::Candidates => {}
            }
            vec![Action::None]
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            match modal.focus {
                LyricsSearchFocus::Title => {
                    modal.title.push(c);
                    vec![Action::None]
                }
                LyricsSearchFocus::Artist => {
                    modal.artist.push(c);
                    vec![Action::None]
                }
                LyricsSearchFocus::Candidates => {
                    if matches!(c, 'p' | 'P') {
                        preview_selected_lyric(state)
                    } else if c == ' ' || c == 'a' {
                        let Some(candidate) = modal.current_candidate().cloned() else {
                            return vec![Action::None];
                        };
                        let choice = ProviderAction::ApplyLyricChoice {
                            id: candidate.id,
                            accesskey: candidate.accesskey,
                            format: candidate.format,
                            title: candidate.title,
                            artist: candidate.artist,
                            duration_ms: candidate.duration_ms,
                            target_track_key: modal.target_track_key.clone(),
                            pref_key: modal.pref_key.clone(),
                            generation: modal.generation,
                        };
                        state.lyrics_search = None;
                        vec![Action::Provider(choice)]
                    } else {
                        vec![Action::None]
                    }
                }
            }
        }
        _ => vec![Action::None],
    }
}

fn eq_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char(c @ '1'..='3') => {
            if let Some(tab) = EqTab::from_digit(c as u8 - b'0') {
                state.eq.tab = tab;
            }
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.eq.tab = match state.eq.tab {
                EqTab::Bands => EqTab::Effects,
                EqTab::Effects => EqTab::Advanced,
                EqTab::Advanced => EqTab::Spatial,
                EqTab::Spatial => EqTab::Bands,
            };
            vec![Action::None]
        }
        KeyCode::BackTab => {
            state.eq.tab = match state.eq.tab {
                EqTab::Bands => EqTab::Spatial,
                EqTab::Effects => EqTab::Bands,
                EqTab::Advanced => EqTab::Effects,
                EqTab::Spatial => EqTab::Advanced,
            };
            vec![Action::None]
        }
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        KeyCode::Char('q') => {
            state.open_dialog(crate::state::DialogState::quit());
            vec![Action::None]
        }
        KeyCode::F(2) => {
            let suggested = state
                .eq
                .current_custom()
                .map(|(_, name)| name.clone())
                .unwrap_or_else(|| "我的预设".to_string());
            state.eq.message = Some("保存当前均衡器为自定义预设".to_string());
            state.open_dialog(crate::state::DialogState::save_custom_preset(&suggested));
            vec![Action::None]
        }
        KeyCode::F(3) => match state.eq.current_custom() {
            Some((id, name)) => {
                let id = id.clone();
                let name = name.clone();
                state.eq.message = Some(format!("已应用自定义预设：{name}"));
                vec![Action::ApplyCustomPreset(id)]
            }
            None => {
                state.set_toast("还没有自定义预设 · F2 保存当前设置");
                vec![Action::None]
            }
        },
        KeyCode::F(4) => match state.eq.current_custom() {
            Some((id, name)) => {
                let id = id.clone();
                let name = name.clone();
                state.eq.message = Some(format!("确认删除自定义预设：{name}"));
                state.open_dialog(crate::state::DialogState::delete_custom_preset(&id, &name));
                vec![Action::None]
            }
            None => {
                state.set_toast("还没有可删除的自定义预设");
                vec![Action::None]
            }
        },
        KeyCode::F(5) => match state.eq.current_custom() {
            Some((_, name)) => {
                state.open_dialog(crate::state::DialogState::rename_custom_preset(name));
                vec![Action::None]
            }
            None => {
                state.set_toast("还没有可重命名的自定义预设");
                vec![Action::None]
            }
        },
        // Space is transport everywhere, including the EQ screen; EQ bypass
        // lives on `b` so pause cannot be swallowed by the panel.
        KeyCode::Char(' ') => vec![Action::Player(PlayerCommand::Toggle)],
        _ => match state.eq.tab {
            EqTab::Bands => eq_bands_key(state, key),
            EqTab::Effects => eq_effects_key(state, key),
            EqTab::Advanced => eq_advanced_key(state, key),
            EqTab::Spatial => eq_spatial_key(state, key),
        },
    }
}

/// Keys on the 空间音效 tab (M5-09): Enter toggle, j/k preset, h/l wet mix.
fn eq_spatial_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Enter => {
            let enabled = !state.config.spatial.enabled;
            state.config.spatial.enabled = enabled;
            vec![Action::Settings(SettingsEdit::Set(
                SettingsKey::SpatialEnabled,
                enabled.to_string(),
            ))]
        }
        KeyCode::Char('j') | KeyCode::Char('k') | KeyCode::Down | KeyCode::Up => {
            let forward = matches!(key.code, KeyCode::Char('j') | KeyCode::Down);
            let mut choices: Vec<String> = vec!["无".to_string()];
            choices.extend(state.config.spatial.presets.iter().map(|p| p.name.clone()));
            let current = if state.config.spatial.selected.trim().is_empty() {
                "无".to_string()
            } else {
                state.config.spatial.selected.clone()
            };
            let index = choices.iter().position(|c| c == &current).unwrap_or(0) as i32;
            let len = choices.len() as i32;
            let next = if forward {
                (index + 1).rem_euclid(len)
            } else {
                (index - 1).rem_euclid(len)
            } as usize;
            let value = choices[next].clone();
            state.config.spatial.selected = if value == "无" {
                String::new()
            } else {
                value.clone()
            };
            vec![Action::Settings(SettingsEdit::Set(
                SettingsKey::SpatialPreset,
                value,
            ))]
        }
        KeyCode::Char('h') | KeyCode::Char('l') | KeyCode::Left | KeyCode::Right => {
            let delta = if matches!(key.code, KeyCode::Char('l') | KeyCode::Right) {
                5.0
            } else {
                -5.0
            };
            let wet = (state.config.spatial.wet_percent + delta).clamp(0.0, 100.0);
            state.config.spatial.wet_percent = wet;
            vec![Action::Settings(SettingsEdit::Set(
                SettingsKey::SpatialWetPercent,
                format!("{wet:.0}"),
            ))]
        }
        _ => vec![Action::None],
    }
}

fn eq_bands_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char(',') => {
            state.eq.move_custom(-1);
            vec![Action::None]
        }
        KeyCode::Char('.') => {
            state.eq.move_custom(1);
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Right | KeyCode::Char('l') => {
            state.eq.move_band(1);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Left | KeyCode::Char('h') => {
            state.eq.move_band(-1);
            vec![Action::None]
        }
        KeyCode::Char('L') => {
            state.eq.move_band(5);
            vec![Action::None]
        }
        KeyCode::Char('H') => {
            state.eq.move_band(-5);
            vec![Action::None]
        }
        KeyCode::Char('u') => {
            state.eq.nudge_gain(1);
            vec![state.eq_action()]
        }
        KeyCode::Char('d') => {
            state.eq.nudge_gain(-1);
            vec![state.eq_action()]
        }
        KeyCode::Char('y') => {
            state.eq.nudge_q(-1);
            vec![state.eq_action()]
        }
        KeyCode::Char('t') => {
            state.eq.nudge_q(1);
            vec![state.eq_action()]
        }
        KeyCode::Char('p') => {
            state.eq.cycle_preset(1);
            vec![state.eq_action()]
        }
        KeyCode::Char('P') => {
            state.eq.cycle_preset(-1);
            vec![state.eq_action()]
        }
        KeyCode::Char('x') => {
            state.eq.reset_band();
            vec![state.eq_action()]
        }
        KeyCode::Char('X') => {
            state.eq.reset_bands();
            vec![state.eq_action()]
        }
        KeyCode::Char('b') => {
            state.eq.toggle_bypass();
            vec![Action::Player(PlayerCommand::SetEqEnabled(
                state.eq.settings.enabled,
            ))]
        }
        KeyCode::Char('C') => {
            // Moved off `c`, which now captures a reference curve (README keys).
            state.eq.cycle_editing_channel();
            vec![Action::None]
        }
        KeyCode::Char('m') => {
            state.eq.cycle_channel_mode();
            vec![state.eq_action()]
        }
        // `o` exports per README; `s` stays as a legacy alias.
        KeyCode::Char('o') | KeyCode::Char('s') => vec![Action::ExportShareCode],
        KeyCode::Char('i') => {
            state.open_dialog(crate::state::DialogState::share_code(true));
            vec![Action::None]
        }
        // `c` captures the reference curve per README (`v` used to capture; it
        // now matches, and `M` stays as the legacy alias).
        KeyCode::Char('c') => vec![Action::Player(PlayerCommand::CaptureReference)],
        KeyCode::Char('v') | KeyCode::Char('M') => {
            vec![Action::Player(PlayerCommand::MatchReference)]
        }
        KeyCode::Enter => {
            state.eq.apply_current_preset();
            vec![state.eq_action()]
        }
        _ => vec![Action::None],
    }
}

fn eq_effects_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.eq.move_effect(1);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.eq.move_effect(-1);
            vec![Action::None]
        }
        KeyCode::Char('l') | KeyCode::Right | KeyCode::Char('u') => {
            state.eq.nudge_effect(5.0);
            vec![state.eq_action()]
        }
        KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('d') => {
            state.eq.nudge_effect(-5.0);
            vec![state.eq_action()]
        }
        KeyCode::Char('r') => {
            state.eq.reset_effects();
            vec![state.eq_action()]
        }
        // Space is transport on the EQ screen; `b` is the effects bypass here,
        // mirroring the band/advanced tabs' EQ bypass key.
        KeyCode::Char('b') => {
            state.eq.settings.effects_enabled = !state.eq.settings.effects_enabled;
            vec![state.eq_action()]
        }
        // Effects page: `x` resets the focused effect, `p` cycles its value.
        KeyCode::Char('x') => {
            state.eq.reset_effect();
            vec![state.eq_action()]
        }
        KeyCode::Char('p') => {
            state.eq.cycle_effect_value();
            vec![state.eq_action()]
        }
        _ => vec![Action::None],
    }
}

fn eq_advanced_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.eq.move_advanced(1);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.eq.move_advanced(-1);
            vec![Action::None]
        }
        KeyCode::Char('h') | KeyCode::Left => match state.eq.nudge_advanced(-1) {
            Some(action) => vec![action],
            None => vec![state.eq_action()],
        },
        KeyCode::Char('l') | KeyCode::Right => match state.eq.nudge_advanced(1) {
            Some(action) => vec![action],
            None => vec![state.eq_action()],
        },
        KeyCode::Enter => {
            if state.eq.advanced_key() == AdvancedKey::ResetAll {
                // Destructive: confirm before discarding every EQ setting.
                state.open_dialog(crate::state::DialogState::reset_eq());
                return vec![Action::None];
            }
            match state.eq.activate_advanced() {
                Some(action) => vec![action],
                None => vec![state.eq_action()],
            }
        }
        KeyCode::Char('s') | KeyCode::Char('o') => vec![Action::ExportShareCode],
        KeyCode::Char('i') => {
            state.open_dialog(crate::state::DialogState::share_code(true));
            vec![Action::None]
        }
        KeyCode::Char('r') => {
            // Do not wipe the whole EQ on a single keypress without asking.
            state.open_dialog(crate::state::DialogState::reset_eq());
            vec![Action::None]
        }
        KeyCode::Char('b') => {
            state.eq.toggle_bypass();
            vec![Action::Player(PlayerCommand::SetEqEnabled(
                state.eq.settings.enabled,
            ))]
        }
        _ => vec![Action::None],
    }
}

fn account_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Tab => {
            state.account.stop_edit();
            state.account.tab = state.account.tab.next();
            state.account_selected = 0;
            return vec![Action::None];
        }
        KeyCode::BackTab => {
            state.account.stop_edit();
            state.account.tab = state.account.tab.prev();
            state.account_selected = 0;
            return vec![Action::None];
        }
        KeyCode::Esc => {
            if state.account.editing != AccountField::None {
                state.account.stop_edit();
            } else {
                state.back();
            }
            return vec![Action::None];
        }
        _ => {}
    }

    match state.account.tab {
        AccountTab::Qr => account_qr_key(state, key),
        AccountTab::Qq => account_method_qr_key(state, key, AccountQrKind::Qq),
        AccountTab::WeChat => account_method_qr_key(state, key, AccountQrKind::WeChat),
        AccountTab::Phone => account_phone_key(state, key),
        AccountTab::Info => account_info_key(state, key),
        AccountTab::Accounts => account_accounts_key(state, key),
    }
}

fn open_token_import_dialog(state: &mut AppState) -> Vec<Action> {
    state.open_dialog(crate::state::DialogState::import_token());
    vec![Action::None]
}

fn cancel_qr_login(state: &mut AppState) -> Vec<Action> {
    state.account.busy = false;
    state.account.qr_status = crate::state::QrStatus::Cancelled;
    vec![Action::Login(LoginAction::CancelQr)]
}

fn account_method_qr_key(state: &mut AppState, key: KeyEvent, kind: AccountQrKind) -> Vec<Action> {
    let start_action = match kind {
        AccountQrKind::Qq => LoginAction::StartQqQr,
        AccountQrKind::WeChat => LoginAction::StartWxQr,
        AccountQrKind::Kugou => LoginAction::StartQr,
    };
    match key.code {
        KeyCode::Char('r') | KeyCode::Enter => {
            state.account.qr_kind = kind;
            state.account.qr_status = crate::state::QrStatus::Waiting;
            state.account.busy = true;
            state.account.message = None;
            vec![Action::Login(start_action)]
        }
        KeyCode::Char('c') => cancel_qr_login(state),
        KeyCode::Char('i' | 'I') => open_token_import_dialog(state),
        KeyCode::Char('l') => {
            state.open_dialog(crate::state::DialogState::logout_keep());
            vec![Action::None]
        }
        KeyCode::Char('L' | 'D') => {
            state.open_dialog(crate::state::DialogState::logout());
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn account_accounts_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let len = state.account.saved_accounts.len();
    let selected = clamp_index(state.account_selected, len);
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.account_selected = (selected.saturating_add(1)).min(len.saturating_sub(1));
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.account_selected = selected.saturating_sub(1).min(len.saturating_sub(1));
            vec![Action::None]
        }
        KeyCode::Enter => {
            if len == 0 {
                return vec![Action::None];
            }
            let row = &state.account.saved_accounts[selected];
            vec![Action::Login(LoginAction::SwitchAccount(row.userid))]
        }
        KeyCode::Char('i' | 'I') => open_token_import_dialog(state),
        KeyCode::Char('d') => {
            if len == 0 {
                return vec![Action::None];
            }
            let row = &state.account.saved_accounts[selected];
            let name = row.display_name();
            let userid = row.userid;
            state.open_dialog(crate::state::DialogState::remove_saved_account(
                userid, &name,
            ));
            vec![Action::None]
        }
        KeyCode::Char('l') => {
            state.open_dialog(crate::state::DialogState::logout_keep());
            vec![Action::None]
        }
        KeyCode::Char('L' | 'D') => {
            state.open_dialog(crate::state::DialogState::logout());
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn account_qr_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down | KeyCode::Char('k') | KeyCode::Up => {
            vec![Action::None]
        }
        KeyCode::Char('r') => {
            if state.account.busy {
                return vec![Action::None];
            }
            let expired = matches!(state.account.qr_status, crate::state::QrStatus::Expired);
            let action = if state.account.qr.is_none() || expired {
                state.account.qr_status = crate::state::QrStatus::Waiting;
                LoginAction::StartQr
            } else {
                LoginAction::RefreshQr
            };
            state.account.busy = true;
            state.account.message = None;
            vec![Action::Login(action)]
        }
        KeyCode::Enter => {
            let expired = matches!(state.account.qr_status, crate::state::QrStatus::Expired);
            let action = if state.account.qr.is_none() || expired {
                state.account.qr_status = crate::state::QrStatus::Waiting;
                LoginAction::StartQr
            } else {
                LoginAction::RefreshQr
            };
            state.account.busy = true;
            state.account.message = None;
            vec![Action::Login(action)]
        }
        KeyCode::Char('i') | KeyCode::Char('I') => open_token_import_dialog(state),
        KeyCode::Char('c') => cancel_qr_login(state),
        KeyCode::Char('l') => {
            state.open_dialog(crate::state::DialogState::logout_keep());
            vec![Action::None]
        }
        KeyCode::Char('L' | 'D') => {
            state.open_dialog(crate::state::DialogState::logout());
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn account_phone_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let focus = if state.account_selected == 1 {
        AccountField::Code
    } else {
        AccountField::Mobile
    };
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.account_selected = 1;
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.account_selected = 0;
            vec![Action::None]
        }
        KeyCode::Char('i') => {
            state.account.begin_edit(focus);
            vec![Action::None]
        }
        KeyCode::Enter if state.account.editing == AccountField::None => account_submit_code(state),
        KeyCode::Char('r') => account_send_code(state),
        KeyCode::Char('l') => {
            state.open_dialog(crate::state::DialogState::logout_keep());
            vec![Action::None]
        }
        KeyCode::Char('L' | 'D') => {
            state.open_dialog(crate::state::DialogState::logout());
            vec![Action::None]
        }
        KeyCode::Char('I') => open_token_import_dialog(state),
        KeyCode::Char(digit) if digit.is_ascii_digit() => {
            state.account.begin_edit(focus);
            account_push_digit(state, digit);
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn account_info_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.account_selected = (state.account_selected + 1).min(5);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.account_selected = state.account_selected.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Char('r') | KeyCode::Enter => {
            if state.account.is_logged_in() {
                state.account.busy = true;
                state.account.message = None;
                vec![Action::Login(LoginAction::RefreshToken)]
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Char('i' | 'I') => open_token_import_dialog(state),
        KeyCode::Char('l') => {
            state.open_dialog(crate::state::DialogState::logout_keep());
            vec![Action::None]
        }
        KeyCode::Char('L' | 'd') => {
            state.open_dialog(crate::state::DialogState::logout());
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn account_text_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('0'..='9') => {
            if let KeyCode::Char(digit) = key.code {
                account_push_digit(state, digit);
            }
            vec![Action::None]
        }
        KeyCode::Backspace => {
            match state.account.editing {
                AccountField::Mobile => {
                    state.account.mobile.pop();
                }
                AccountField::Code => {
                    state.account.code.pop();
                }
                AccountField::None => {}
            }
            vec![Action::None]
        }
        KeyCode::Esc => {
            state.account.stop_edit();
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.account.stop_edit();
            state.account.tab = state.account.tab.next();
            state.account_selected = 0;
            vec![Action::None]
        }
        KeyCode::BackTab => {
            state.account.stop_edit();
            state.account.tab = state.account.tab.prev();
            state.account_selected = 0;
            vec![Action::None]
        }
        KeyCode::Enter => match state.account.editing {
            AccountField::Mobile => {
                if AccountView::valid_phone(&state.account.mobile) {
                    state.account.message = None;
                    state.account.begin_edit(AccountField::Code);
                } else {
                    state.account.message = Some("请输入正确的手机号".to_string());
                }
                vec![Action::None]
            }
            AccountField::Code => account_submit_code(state),
            AccountField::None => vec![Action::None],
        },
        _ => vec![Action::None],
    }
}

fn account_push_digit(state: &mut AppState, digit: char) {
    match state.account.editing {
        AccountField::Mobile if state.account.mobile.len() < 11 => {
            state.account.mobile.push(digit);
        }
        AccountField::Code if state.account.code.len() < 6 => {
            state.account.code.push(digit);
        }
        _ => {}
    }
}

fn account_submit_code(state: &mut AppState) -> Vec<Action> {
    if !AccountView::valid_phone(&state.account.mobile) {
        state.account.message = Some("请输入正确的手机号".to_string());
        return vec![Action::None];
    }
    if !AccountView::valid_code(&state.account.code) {
        state.account.message = Some("请输入 4-6 位验证码".to_string());
        return vec![Action::None];
    }
    state.account.stop_edit();
    state.account.message = None;
    state.account.busy = true;
    vec![Action::Login(LoginAction::SubmitCode)]
}

fn account_send_code(state: &mut AppState) -> Vec<Action> {
    if state.account.busy || state.account.resend_remaining(now_ms()) > 0 {
        return vec![Action::None];
    }
    if !AccountView::valid_phone(&state.account.mobile) {
        state.account.message = Some("请输入正确的手机号".to_string());
        return vec![Action::None];
    }
    state.account.message = None;
    state.account.busy = true;
    state.account.countdown_until_ms = Some(now_ms() + 60_000);
    vec![Action::Login(LoginAction::SendCode)]
}

fn online_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    if state.online.detail.is_some() {
        return online_detail_key(state, key);
    }
    let len = state.online.list_len();
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.online.selection = clamp_index(state.online.selection + 1, len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.online.selection = state.online.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.online.tab = state.online.tab.next();
            state.online.selection = 0;
            state.online.offset = 0;
            vec![Action::None]
        }
        KeyCode::BackTab => {
            state.online.tab = state.online.tab.prev();
            state.online.selection = 0;
            state.online.offset = 0;
            vec![Action::None]
        }
        KeyCode::Char('s') | KeyCode::Char('/') => {
            // Online search is the Search window's online tab.
            let opened = state.ensure_tool_window(Screen::Search);
            state.search.tab = SearchTab::Online;
            state.search.editing = true;
            state.search.selection = 0;
            vec![if opened {
                Action::Navigate(Screen::Search)
            } else {
                Action::None
            }]
        }
        KeyCode::Char('w') if state.online.tab == OnlineTab::Recommend => {
            state.online.recommend_kind = state.online.recommend_kind.toggle();
            state.online.selection = 0;
            state.online.offset = 0;
            vec![Action::None]
        }
        KeyCode::Char('w') if state.online.tab == OnlineTab::Purchased => {
            state.online.purchased_kind = state.online.purchased_kind.toggle();
            state.online.selection = 0;
            state.online.offset = 0;
            let albums = state.online.purchased_kind == crate::state::PurchasedKind::Albums;
            let page = if albums {
                state.online.purchased_album_page.max(1)
            } else {
                state.online.purchased_page.max(1)
            };
            state.online.loading = true;
            vec![Action::Provider(ProviderAction::LoadPurchased {
                page,
                albums,
            })]
        }
        KeyCode::Char('c' | 'v' | 'h' | 'e') => context_track_action(state, key.code),
        KeyCode::Char('n') => {
            if state.online.tab == OnlineTab::Fm
                && state.online.fm.active
                && !state.online.fm.loading
            {
                state.online.fm.loading = true;
                vec![Action::Provider(ProviderAction::FmNext)]
            } else if state.online.tab == OnlineTab::Brush
                && state.online.brush.active
                && !state.online.brush.loading
            {
                state.online.brush.loading = true;
                vec![Action::Provider(ProviderAction::BrushNext)]
            } else if matches!(
                state.online.tab,
                OnlineTab::Cloud | OnlineTab::Purchased | OnlineTab::FreeListen
            ) {
                online_page_turn(state, 1)
            } else {
                vec![Action::None]
            }
        }
        KeyCode::Char('p')
            if matches!(
                state.online.tab,
                OnlineTab::Cloud | OnlineTab::Purchased | OnlineTab::FreeListen
            ) =>
        {
            online_page_turn(state, -1)
        }
        KeyCode::Char('x') if state.online.tab == OnlineTab::Fm && state.online.fm.active => {
            if state.online.fm.loading {
                return vec![Action::None];
            }
            match state.online.fm.current.clone() {
                Some(track) => {
                    state.online.fm.loading = true;
                    vec![Action::Provider(ProviderAction::FmTrash(track))]
                }
                None => vec![Action::None],
            }
        }
        KeyCode::Char('x') if state.online.tab == OnlineTab::Brush && state.online.brush.active => {
            if state.online.brush.loading {
                return vec![Action::None];
            }
            state.online.brush.loading = true;
            vec![Action::Provider(ProviderAction::BrushSkip)]
        }
        KeyCode::Enter => online_open(state),
        KeyCode::Char('r') => online_refresh(state),
        KeyCode::Esc => {
            if state.online.tab == OnlineTab::Fm && state.online.fm.active {
                vec![Action::Provider(ProviderAction::FmExit)]
            } else if state.online.tab == OnlineTab::Brush && state.online.brush.active {
                vec![Action::Provider(ProviderAction::BrushExit)]
            } else {
                state.back();
                vec![Action::None]
            }
        }
        _ => vec![Action::None],
    }
}

fn online_page_turn(state: &mut AppState, delta: i32) -> Vec<Action> {
    if state.online.loading {
        return vec![Action::None];
    }
    let action = match state.online.tab {
        OnlineTab::Cloud => {
            let next = if delta > 0 {
                if !state.online.cloud_has_more {
                    state.set_toast("已是最后一页");
                    return vec![Action::None];
                }
                state.online.cloud_page.max(1) + 1
            } else {
                state.online.cloud_page.max(1).saturating_sub(1).max(1)
            };
            if next == state.online.cloud_page.max(1) {
                return vec![Action::None];
            }
            state.online.loading = true;
            ProviderAction::LoadCloud { page: next }
        }
        OnlineTab::FreeListen => {
            let cur = state.online.free_listen_page.max(1);
            let next = if delta > 0 {
                if !state.online.free_listen_has_more {
                    state.set_toast("已是最后一页");
                    return vec![Action::None];
                }
                cur + 1
            } else {
                cur.saturating_sub(1).max(1)
            };
            if next == cur {
                return vec![Action::None];
            }
            state.online.loading = true;
            ProviderAction::LoadFreeListen { page: next }
        }
        OnlineTab::Purchased => {
            if state.online.purchased_kind == crate::state::PurchasedKind::Albums {
                let cur = state.online.purchased_album_page.max(1);
                let next = if delta > 0 {
                    if !state.online.purchased_album_has_more {
                        state.set_toast("已是最后一页");
                        return vec![Action::None];
                    }
                    cur + 1
                } else {
                    cur.saturating_sub(1).max(1)
                };
                if next == cur {
                    return vec![Action::None];
                }
                state.online.loading = true;
                ProviderAction::LoadPurchased {
                    page: next,
                    albums: true,
                }
            } else {
                let cur = state.online.purchased_page.max(1);
                let next = if delta > 0 {
                    if !state.online.purchased_has_more {
                        state.set_toast("已是最后一页");
                        return vec![Action::None];
                    }
                    cur + 1
                } else {
                    cur.saturating_sub(1).max(1)
                };
                if next == cur {
                    return vec![Action::None];
                }
                state.online.loading = true;
                ProviderAction::LoadPurchased {
                    page: next,
                    albums: false,
                }
            }
        }
        _ => return vec![Action::None],
    };
    state.online.selection = 0;
    state.online.offset = 0;
    vec![Action::Provider(action)]
}

fn online_refresh(state: &mut AppState) -> Vec<Action> {
    let action = match state.online.tab {
        OnlineTab::Ranks => ProviderAction::LoadRanks,
        OnlineTab::Playlists => ProviderAction::LoadUserPlaylists,
        OnlineTab::Recommend => match state.online.recommend_kind {
            RecommendKind::Playlists => ProviderAction::LoadRecommendedPlaylists,
            RecommendKind::Songs => ProviderAction::LoadRecommendedSongs,
        },
        OnlineTab::Daily => ProviderAction::LoadDaily,
        OnlineTab::Fm => {
            if state.online.fm.active {
                state.online.fm.loading = true;
                ProviderAction::FmNext
            } else {
                state.online.loading = true;
                ProviderAction::FmStart
            }
        }
        OnlineTab::Artists => ProviderAction::LoadArtists,
        OnlineTab::Albums => ProviderAction::LoadAlbums,
        OnlineTab::Cloud => {
            state.online.loading = true;
            ProviderAction::LoadCloud {
                page: state.online.cloud_page.max(1),
            }
        }
        OnlineTab::Purchased => {
            state.online.loading = true;
            let albums = state.online.purchased_kind == crate::state::PurchasedKind::Albums;
            let page = if albums {
                state.online.purchased_album_page.max(1)
            } else {
                state.online.purchased_page.max(1)
            };
            ProviderAction::LoadPurchased { page, albums }
        }
        OnlineTab::FreeListen => {
            state.online.loading = true;
            ProviderAction::LoadFreeListen {
                page: state.online.free_listen_page.max(1),
            }
        }
        OnlineTab::Brush => {
            if state.online.brush.active {
                if state.online.brush.loading {
                    return vec![Action::None];
                }
                state.online.brush.loading = true;
                ProviderAction::BrushNext
            } else {
                state.online.loading = true;
                ProviderAction::BrushStart
            }
        }
        OnlineTab::Account => ProviderAction::LoadRanks,
    };
    if matches!(
        state.online.tab,
        OnlineTab::Ranks
            | OnlineTab::Playlists
            | OnlineTab::Recommend
            | OnlineTab::Daily
            | OnlineTab::Artists
            | OnlineTab::Albums
    ) {
        state.online.loading = true;
    }
    vec![Action::Provider(action)]
}

fn online_open(state: &mut AppState) -> Vec<Action> {
    match state.online.tab {
        OnlineTab::Ranks => {
            let rank = state.online.ranks.get(state.online.selection).cloned();
            match rank {
                Some(rank) => vec![Action::Provider(ProviderAction::LoadRank(rank.id))],
                None => vec![Action::None],
            }
        }
        OnlineTab::Playlists => {
            let playlist = state.online.playlists.get(state.online.selection).cloned();
            match playlist {
                Some(playlist) => vec![Action::Provider(ProviderAction::LoadPlaylist(playlist.id))],
                None => vec![Action::None],
            }
        }
        OnlineTab::Recommend => match state.online.recommend_kind {
            RecommendKind::Playlists => {
                let playlist = state
                    .online
                    .recommend_playlists
                    .get(state.online.selection)
                    .cloned();
                match playlist {
                    Some(playlist) => {
                        vec![Action::Provider(ProviderAction::LoadPlaylist(playlist.id))]
                    }
                    None => vec![Action::None],
                }
            }
            RecommendKind::Songs => {
                let tracks = state.online.recommend_songs.clone();
                if tracks.is_empty() {
                    vec![Action::None]
                } else {
                    let start = state.online.selection.min(tracks.len() - 1);
                    vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                        tracks,
                        start,
                    })]
                }
            }
        },
        OnlineTab::Daily => {
            let tracks = state.online.daily_songs.clone();
            if tracks.is_empty() {
                vec![Action::None]
            } else {
                let start = state.online.selection.min(tracks.len() - 1);
                vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                    tracks,
                    start,
                })]
            }
        }
        OnlineTab::Fm => {
            if !state.online.fm.active {
                state.online.loading = true;
                vec![Action::Provider(ProviderAction::FmStart)]
            } else if state.online.fm.loading {
                vec![Action::None]
            } else {
                state.online.fm.loading = true;
                vec![Action::Provider(ProviderAction::FmNext)]
            }
        }
        OnlineTab::Cloud => {
            let tracks = state.online.cloud_songs.clone();
            if tracks.is_empty() {
                state.online.loading = true;
                return vec![Action::Provider(ProviderAction::LoadCloud { page: 1 })];
            }
            let start = state.online.selection.min(tracks.len() - 1);
            vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                tracks,
                start,
            })]
        }
        OnlineTab::FreeListen => {
            let tracks = state.online.free_listen_songs.clone();
            if tracks.is_empty() {
                state.online.loading = true;
                return vec![Action::Provider(ProviderAction::LoadFreeListen { page: 1 })];
            }
            let start = state.online.selection.min(tracks.len() - 1);
            vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                tracks,
                start,
            })]
        }
        OnlineTab::Purchased => match state.online.purchased_kind {
            crate::state::PurchasedKind::Songs => {
                let tracks = state.online.purchased_songs.clone();
                if tracks.is_empty() {
                    state.online.loading = true;
                    return vec![Action::Provider(ProviderAction::LoadPurchased {
                        page: 1,
                        albums: false,
                    })];
                }
                let start = state.online.selection.min(tracks.len() - 1);
                vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                    tracks,
                    start,
                })]
            }
            crate::state::PurchasedKind::Albums => {
                match state
                    .online
                    .purchased_albums
                    .get(state.online.selection)
                    .cloned()
                {
                    Some(album) => vec![Action::Provider(ProviderAction::LoadAlbum(album.id))],
                    None => {
                        state.online.loading = true;
                        vec![Action::Provider(ProviderAction::LoadPurchased {
                            page: 1,
                            albums: true,
                        })]
                    }
                }
            }
        },
        OnlineTab::Brush => {
            if !state.online.brush.active {
                state.online.loading = true;
                vec![Action::Provider(ProviderAction::BrushStart)]
            } else if state.online.brush.loading {
                vec![Action::None]
            } else {
                state.online.brush.loading = true;
                vec![Action::Provider(ProviderAction::BrushNext)]
            }
        }
        OnlineTab::Artists => {
            let artist = state.online.artists.get(state.online.selection).cloned();
            match artist {
                Some(artist) => vec![Action::Provider(ProviderAction::OpenArtist(artist.id))],
                None => vec![Action::None],
            }
        }
        OnlineTab::Albums => {
            let album = state.online.albums.get(state.online.selection).cloned();
            match album {
                Some(album) => vec![Action::Provider(ProviderAction::LoadAlbum(album.id))],
                None => vec![Action::None],
            }
        }
        OnlineTab::Account => {
            let track = state.online.results.get(state.online.selection).cloned();
            match track {
                Some(track) => vec![Action::Provider(ProviderAction::PlayTrack(track))],
                None => vec![Action::Provider(ProviderAction::LoadRanks)],
            }
        }
    }
}

fn online_detail_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let Some(detail) = state.online.detail.as_ref() else {
        return vec![Action::None];
    };
    let album_focus = detail.album_focused();
    let (track_len, track_sel) = (detail.tracks.len(), detail.selection);
    let (album_len, album_sel) = (detail.albums.len(), detail.album_selection);
    match key.code {
        KeyCode::Esc => {
            if let Some(previous) = state.online.detail_stack.pop() {
                state.online.detail = Some(previous);
            } else {
                state.online.detail = None;
            }
            vec![Action::None]
        }
        KeyCode::Tab => {
            if let Some(detail) = state.online.detail.as_mut() {
                detail.toggle_focus();
            }
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if let Some(detail) = state.online.detail.as_mut() {
                if album_focus {
                    detail.album_selection = clamp_index(album_sel + 1, album_len);
                } else {
                    detail.selection = clamp_index(track_sel + 1, track_len);
                }
            }
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if let Some(detail) = state.online.detail.as_mut() {
                if album_focus {
                    detail.album_selection = album_sel.saturating_sub(1);
                } else {
                    detail.selection = track_sel.saturating_sub(1);
                }
            }
            vec![Action::None]
        }
        KeyCode::Char('C') => {
            // FIX-14: the app validates whether the current detail context has
            // a saved bucket; the keymap always forwards the request.
            vec![Action::Provider(ProviderAction::ResumeBucket)]
        }
        KeyCode::Char('c' | 'v' | 'h' | 'e') => context_track_action(state, key.code),
        KeyCode::Enter => {
            let Some(detail) = state.online.detail.as_ref() else {
                return vec![Action::None];
            };
            if detail.album_focused() {
                match detail.selected_album() {
                    Some(album) => vec![Action::Provider(ProviderAction::LoadAlbum(
                        album.id.clone(),
                    ))],
                    None => vec![Action::None],
                }
            } else if detail.tracks.is_empty() {
                vec![Action::None]
            } else {
                let tracks = detail.tracks.clone();
                let start = detail.selection.min(tracks.len() - 1);
                vec![Action::Provider(ProviderAction::PlayRemoteQueue {
                    tracks,
                    start,
                })]
            }
        }
        _ => vec![Action::None],
    }
}

fn comments_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let Some(modal) = state.online.comments.as_mut() else {
        return vec![Action::None];
    };
    match key.code {
        KeyCode::Esc => {
            if modal.floor.take().is_none() {
                state.online.comments = None;
            }
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Down => {
            let len = modal.active_len();
            if len > 0 {
                let index = modal.active_selection();
                *modal.active_selection_mut() = clamp_index(index + 1, len);
            }
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            let index = modal.active_selection();
            *modal.active_selection_mut() = index.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Char('n') => {
            if let Some(floor) = modal.floor.as_mut() {
                if floor.loading || !floor.has_more {
                    return vec![Action::None];
                }
                floor.page += 1;
                floor.loading = true;
                floor.message = None;
                floor.selection = 0;
                floor.offset = 0;
                let request = ProviderAction::LoadCommentReplies {
                    mixsongid: modal.mixsongid.clone(),
                    special_id: floor.root.special_id.clone(),
                    tid: floor.root.id.clone(),
                    page: floor.page,
                };
                vec![Action::Provider(request)]
            } else {
                if modal.loading || !modal.has_more {
                    return vec![Action::None];
                }
                modal.page += 1;
                modal.loading = true;
                modal.message = None;
                modal.selection = 0;
                modal.offset = 0;
                let request = ProviderAction::LoadComments {
                    track_id: modal.track_id.clone(),
                    mixsongid: modal.mixsongid.clone(),
                    sort: modal.sort,
                    page: modal.page,
                };
                vec![Action::Provider(request)]
            }
        }
        KeyCode::Char('p') => {
            if let Some(floor) = modal.floor.as_mut() {
                if floor.loading || floor.page <= 1 {
                    return vec![Action::None];
                }
                floor.page -= 1;
                floor.loading = true;
                floor.message = None;
                floor.selection = 0;
                floor.offset = 0;
                let request = ProviderAction::LoadCommentReplies {
                    mixsongid: modal.mixsongid.clone(),
                    special_id: floor.root.special_id.clone(),
                    tid: floor.root.id.clone(),
                    page: floor.page,
                };
                vec![Action::Provider(request)]
            } else {
                if modal.loading || modal.page <= 1 {
                    return vec![Action::None];
                }
                modal.page -= 1;
                modal.loading = true;
                modal.message = None;
                modal.selection = 0;
                modal.offset = 0;
                let request = ProviderAction::LoadComments {
                    track_id: modal.track_id.clone(),
                    mixsongid: modal.mixsongid.clone(),
                    sort: modal.sort,
                    page: modal.page,
                };
                vec![Action::Provider(request)]
            }
        }
        KeyCode::Tab if modal.floor.is_none() => {
            modal.sort = modal.sort.toggle();
            modal.page = 1;
            modal.total = 0;
            modal.has_more = false;
            modal.items.clear();
            modal.selection = 0;
            modal.offset = 0;
            modal.loading = true;
            modal.message = None;
            let request = ProviderAction::LoadComments {
                track_id: modal.track_id.clone(),
                mixsongid: modal.mixsongid.clone(),
                sort: modal.sort,
                page: 1,
            };
            vec![Action::Provider(request)]
        }
        KeyCode::Enter if modal.floor.is_none() => {
            let Some(comment) = modal.selected().cloned() else {
                return vec![Action::None];
            };
            if comment.replies == 0 {
                state.set_toast("该评论没有回复");
                return vec![Action::None];
            }
            let request = ProviderAction::LoadCommentReplies {
                mixsongid: modal.mixsongid.clone(),
                special_id: comment.special_id.clone(),
                tid: comment.id.clone(),
                page: 1,
            };
            modal.floor = Some(crate::state::CommentFloor::new(comment));
            vec![Action::Provider(request)]
        }
        KeyCode::Char('c') => {
            let Some(comment) = modal.selected() else {
                return vec![Action::None];
            };
            let text = format!("{}: {}", comment.user, comment.content);
            vec![Action::Provider(ProviderAction::CopyText(text))]
        }
        _ => vec![Action::None],
    }
}

fn mv_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let Some(modal) = state.online.mv.as_mut() else {
        return vec![Action::None];
    };
    match key.code {
        KeyCode::Esc => {
            if modal.detail.is_some() {
                modal.detail = None;
            } else {
                state.online.mv = None;
            }
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Down if modal.detail.is_none() => {
            let len = modal.items.len();
            if len > 0 {
                modal.selection = clamp_index(modal.selection + 1, len);
            }
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up if modal.detail.is_none() => {
            modal.selection = modal.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter if modal.detail.is_none() => {
            let Some(mv) = modal.selected().cloned() else {
                return vec![Action::None];
            };
            modal.loading = true;
            modal.message = None;
            vec![Action::Provider(ProviderAction::LoadMvDetail(mv.id))]
        }
        KeyCode::Char('o') => match modal.selected_url() {
            Some(url) => vec![Action::Provider(ProviderAction::OpenUrl(url))],
            None => vec![Action::None],
        },
        KeyCode::Char('c') => match modal.selected_url() {
            Some(url) => vec![Action::Provider(ProviderAction::CopyText(url))],
            None => vec![Action::None],
        },
        _ => vec![Action::None],
    }
}

fn settings_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char(c @ '1'..='8') => {
            if let Some(section) = SettingsSection::ALL.get(usize::from(c as u8 - b'1')) {
                state.settings.section = *section;
                state.settings.row = 0;
                let config = state.config.clone();
                state.settings.rebuild(&config, &config.keys);
            }
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Down => {
            state.settings.move_row(1);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.settings.move_row(-1);
            vec![Action::None]
        }
        KeyCode::Char('h') | KeyCode::Left => match state.settings.cycle_value(-1) {
            Some(edit) => vec![settings_action(state, edit)],
            None => vec![Action::None],
        },
        KeyCode::Char('l') | KeyCode::Right => match state.settings.cycle_value(1) {
            Some(edit) => vec![settings_action(state, edit)],
            None => vec![Action::None],
        },
        KeyCode::Enter => activate_settings_row(state),
        KeyCode::BackTab if key.modifiers.contains(KeyModifiers::SHIFT) => {
            state.settings.section = state.settings.section.prev();
            state.settings.row = 0;
            state.settings.rebuild(&state.config, &state.config.keys);
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.settings.section = state.settings.section.next();
            state.settings.row = 0;
            state.settings.rebuild(&state.config, &state.config.keys);
            vec![Action::None]
        }
        KeyCode::Char('s') => vec![Action::Settings(SettingsEdit::Save)],
        KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::SHIFT) => {
            state.open_dialog(crate::state::DialogState::confirm(
                RESET_ALL_DIALOG_TITLE,
                "将全部设置恢复为默认值，包括按键绑定与音乐目录。",
            ));
            vec![Action::None]
        }
        KeyCode::Char('r') => {
            let section = state.settings.section;
            state.open_dialog(crate::state::DialogState::confirm(
                RESET_SECTION_DIALOG_TITLE,
                format!(
                    "将「{}」分区恢复为默认值，其他分区不受影响。",
                    section.title()
                ),
            ));
            vec![Action::None]
        }
        KeyCode::Char('R') => {
            state.open_dialog(crate::state::DialogState::confirm(
                RESET_ALL_DIALOG_TITLE,
                "将全部设置恢复为默认值，包括按键绑定与音乐目录。",
            ));
            vec![Action::None]
        }
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn screen_switch_key(state: &mut AppState, digit: u8) -> Vec<Action> {
    match Screen::from_digit(digit) {
        Some(screen) if screen.is_tool() => {
            let opened = state.toggle_tool_window(screen);
            vec![if opened {
                Action::Navigate(screen)
            } else {
                Action::None
            }]
        }
        Some(screen) => {
            state.navigate(screen);
            vec![Action::None]
        }
        None => vec![Action::None],
    }
}

/// Apply the number-key screen shortcuts (1..9) and Tab cycling.
pub fn handle_global_navigation(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char(c @ '1'..='9') if c <= '9' => screen_switch_key(state, c as u8 - b'0'),
        KeyCode::Char('0') => {
            // `0` toggles the Help window (`?` does the same through the key
            // binding).
            let opened = state.toggle_tool_window(Screen::Help);
            vec![if opened {
                Action::Navigate(Screen::Help)
            } else {
                Action::None
            }]
        }

        _ => vec![Action::None],
    }
}

/// Helper used by the sidebar: the visible window of a list.
pub fn window_offset(offset: usize, selection: usize, visible: usize, len: usize) -> usize {
    scroll_window(offset, selection, visible, len)
}

/// Helper used by the screens: keep a list view clamped.
pub fn clamp_library(library: &mut LibraryView) {
    library.clamp();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CommentsModal, DetailFocus, DetailKind, OnlineDetail, SettingsSection};
    use mm_core::SearchCategory;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn key_mod(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn state() -> AppState {
        let mut state = AppState::demo();
        state.library.selection = 0;
        state
    }

    #[test]
    fn space_toggles_playback() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char(' ')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Toggle)]
        ));
    }

    #[test]
    fn digit_eight_opens_eq_screen() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('8')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::Navigate(Screen::Eq)]));
        assert_eq!(state.screen, Screen::Home, "Eq no longer replaces the page");
        assert!(state.window_focused(Screen::Eq));
        assert_eq!(state.active_screen(), Screen::Eq);
    }

    #[test]
    fn a_opens_account_screen() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('U')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Account)]
        ));
        assert_eq!(state.screen, Screen::Home);
        assert!(state.window_focused(Screen::Account));
        assert_eq!(state.active_screen(), Screen::Account);
    }

    #[test]
    fn tab_switches_account_tabs() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Account);
        assert_eq!(state.account.tab, AccountTab::Qr);
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert_eq!(state.account.tab, AccountTab::Phone);
        handle_key(&mut state, key(KeyCode::BackTab), &keymap);
        assert_eq!(state.account.tab, AccountTab::Qr);
    }

    #[test]
    fn digits_fill_account_fields() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Phone;
        for ch in "138001380001".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        assert_eq!(state.account.mobile, "13800138000");
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert_eq!(state.account_selected, 1);
        for ch in "1234567".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        assert_eq!(state.account.code, "123456");
    }

    #[test]
    fn enter_submits_only_with_valid_code() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Phone;
        state.account.mobile = "13800138000".to_string();
        state.account.code = "123".to_string();
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(
            state.account.message.as_deref(),
            Some("请输入 4-6 位验证码")
        );
        state.account.code = "1234".to_string();
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Login(LoginAction::SubmitCode)]
        ));
    }

    #[test]
    fn countdown_blocks_resend() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Account);
        state.account.tab = AccountTab::Phone;
        state.account.mobile = "13800138000".to_string();
        state.account.countdown_until_ms = Some(now_ms() + 60_000);
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        state.account.countdown_until_ms = None;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Login(LoginAction::SendCode)]
        ));
        assert!(state.account.countdown_until_ms.is_some());
    }

    #[test]
    fn j_moves_library_selection() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.selection = 0;
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert_eq!(state.library.selection, 1);
        handle_key(&mut state, key(KeyCode::Char('k')), &keymap);
        assert_eq!(state.library.selection, 0);
    }

    #[test]
    fn shift_g_jumps_to_the_end() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        handle_key(
            &mut state,
            key_mod(KeyCode::Char('G'), KeyModifiers::SHIFT),
            &keymap,
        );
        assert_eq!(state.library.selection, state.library.visible_len() - 1);
    }

    #[test]
    fn slash_enters_search_editing() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('/')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Search)]
        ));
        assert_eq!(state.screen, Screen::Home);
        assert!(state.window_focused(Screen::Search));
        assert_eq!(state.active_screen(), Screen::Search);
        assert!(state.search.editing);
        handle_key(&mut state, key(KeyCode::Char('晴')), &keymap);
        assert!(state.search.query.contains('晴'));
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(!state.search.editing);
        assert!(
            state.is_window_open(Screen::Search),
            "the first Esc only leaves the text field"
        );
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(
            !state.is_window_open(Screen::Search),
            "the second Esc closes the Search window"
        );
        assert_eq!(state.active_screen(), Screen::Home);
    }

    #[test]
    fn esc_closes_the_focused_settings_window() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.open_tool_window(Screen::Settings);
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(!state.is_window_open(Screen::Settings));
        assert_eq!(state.active_screen(), Screen::Library);
    }

    #[test]
    fn search_enter_emits_provider_search_when_online() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Search);
        state.search.editing = true;
        state.search.tab = SearchTab::Online;
        for ch in "lemon".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::Search(query))] if query == "lemon"
        ));
    }

    #[test]
    fn quit_key_opens_dialog_then_confirms() {
        let keymap = Keymap::default();
        let mut state = state();
        handle_key(&mut state, key(KeyCode::Char('q')), &keymap);
        assert!(state.has_dialog());
        let actions = handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(actions.as_slice(), [Action::Quit]));
        assert!(state.should_quit);
    }

    #[test]
    fn escape_closes_dialog_before_navigating() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_dialog(crate::state::DialogState::quit());
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(!state.has_dialog());
        assert_eq!(state.screen, Screen::Home);
    }

    #[test]
    fn repeat_cycles_modes() {
        let keymap = Keymap::default();
        let mut state = state();
        let before = state.repeat;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert_eq!(state.repeat, before.next());
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetRepeat(_))]
        ));
    }

    #[test]
    fn lyrics_r_refreshes_instead_of_toggling_repeat() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Lyrics);
        let before = state.repeat;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::Refresh]),
            "r on the lyrics screen should refresh: {actions:?}"
        );
        assert_eq!(state.repeat, before, "r must not touch the repeat mode");
        assert!(
            !matches!(
                actions.as_slice(),
                [Action::Player(PlayerCommand::SetRepeat(_))]
            ),
            "r must not emit a repeat command: {actions:?}"
        );
        assert_eq!(state.screen, Screen::Lyrics, "r must not navigate away");
    }

    #[test]
    fn volume_keys_clamp() {
        let keymap = Keymap::default();
        let mut state = state();
        state.now.volume = 1.0;
        let actions = handle_key(&mut state, key(KeyCode::Char('+')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetVolume(value))] if (*value - 1.0).abs() < 1e-6
        ));
        state.now.volume = 0.0;
        let actions = handle_key(&mut state, key(KeyCode::Char('-')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::SetVolume(value))] if *value <= 0.0
        ));
    }

    #[test]
    fn eq_band_gain_emits_apply() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.tab = EqTab::Bands;
        let before = state.eq.band_gain(state.eq.band);
        let actions = handle_key(&mut state, key(KeyCode::Char('u')), &keymap);
        assert!(state.eq.band_gain(state.eq.band) > before);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::ApplyEq(_))]
        ));
    }

    #[test]
    fn eq_slider_nudge_clamps_at_limits() {
        let mut state = state();
        state.eq.tab = EqTab::Bands;
        let band = state.eq.band;
        state.eq.set_gain(band, 6.0);
        state.eq.nudge_gain(1);
        assert!((state.eq.band_gain(band) - 6.0).abs() < 1e-6);
        state.eq.set_gain(band, -6.0);
        state.eq.nudge_gain(-1);
        assert!((state.eq.band_gain(band) + 6.0).abs() < 1e-6);
    }

    #[test]
    fn queue_keys_move_and_remove() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Queue);
        state.queue_selection = 0;
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert_eq!(state.queue_selection, 1);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::JumpTo(1))]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("queue remove dialog");
        assert!(matches!(
            dialog.kind,
            crate::state::DialogKind::RemoveQueueEntry(1)
        ));
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::RemoveAt(1))]
        ));
        assert!(!state.has_dialog());
    }

    #[test]
    fn settings_right_cycles_and_enter_edits_text() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Settings);
        state.settings.section = SettingsSection::Ui;
        state.settings.row = 0;
        state.settings.rebuild(&state.config, &state.config.keys);
        let actions = handle_key(&mut state, key(KeyCode::Char('l')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Set(_, _))]
        ));
        state.settings.section = SettingsSection::Library;
        state.settings.row = 0;
        state.settings.rebuild(&state.config, &state.config.keys);
        handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(state.settings.is_editing());
        handle_key(&mut state, key(KeyCode::Char('/')), &keymap);
        handle_key(&mut state, key(KeyCode::Char('m')), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Set(_, _))]
        ));
        assert!(!state.settings.is_editing());
    }

    #[test]
    fn key_chord_parses_config_strings() {
        assert!(KeyChord::parse("space").is_some());
        let chord = KeyChord::parse("ctrl-d").expect("chord");
        assert!(chord.matches(&key_mod(KeyCode::Char('d'), KeyModifiers::CONTROL)));
        assert!(!chord.matches(&key(KeyCode::Char('d'))));
        let upper = KeyChord::parse("G").expect("chord");
        assert!(upper.matches(&key_mod(KeyCode::Char('G'), KeyModifiers::SHIFT)));
        assert!(KeyChord::parse("").is_none());
    }

    #[test]
    fn keymap_overrides_replace_defaults() {
        let mut overrides = BTreeMap::new();
        overrides.insert("playPause".to_string(), "space".to_string());
        overrides.insert("next".to_string(), "ctrl-n".to_string());
        let keymap = Keymap::from_config(&overrides);
        assert_eq!(keymap.label("next"), "Ctrl-n");
        let mut state = state();
        let actions = handle_key(
            &mut state,
            key_mod(KeyCode::Char('n'), KeyModifiers::CONTROL),
            &keymap,
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Next)]
        ));
    }

    #[test]
    fn library_tab_switching_by_tab() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        assert_eq!(state.library.tab, LibraryTab::Tracks);
        for expected in [LibraryTab::Albums, LibraryTab::Artists, LibraryTab::Folders] {
            handle_key(&mut state, key(KeyCode::Tab), &keymap);
            assert_eq!(state.library.tab, expected);
        }
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Tracks, "Tab wraps");
    }

    #[test]
    fn favourites_key_targets_selected_track() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.selection = 0;
        let id = state
            .library
            .selected_track()
            .map(|track| track.id)
            .expect("track");
        let actions = handle_key(&mut state, key(KeyCode::Char('f')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::ToggleFavorite(found))] if found.id == id
        ));
    }

    #[test]
    fn search_actions_target_the_focused_local_result() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        let selected_library = state.library.selected_track().unwrap().id;
        let mut result = state
            .library
            .tracks
            .iter()
            .find(|track| track.id != selected_library)
            .unwrap()
            .clone();
        result.rating = 5;
        let id = result.id;
        state.open_tool_window(Screen::Search);
        state.search.editing = false;
        state.search.tab = SearchTab::Local;
        state.set_search_results(vec![result], false);

        let favorite = key(KeyCode::Char('f'));
        let actions = handle_key(&mut state, favorite, &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::ToggleFavorite(found))] if found.id == id
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('z')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::SetRating { track, stars: 0 })] if track.id == id
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('a')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Enqueue(rows))] if rows.len() == 1 && rows[0].id == id
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('A')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::InsertNext(rows))] if rows.len() == 1 && rows[0].id == id
        ));

        state.search.tab = SearchTab::Online;
        assert!(matches!(
            handle_key(&mut state, favorite, &keymap).as_slice(),
            [Action::None]
        ));
        state.search.tab = SearchTab::Local;
        state.set_search_results(Vec::new(), false);
        assert!(matches!(
            handle_key(&mut state, favorite, &keymap).as_slice(),
            [Action::None]
        ));
    }

    #[test]
    fn favourite_uses_the_focused_queue_row_and_ignores_non_track_views() {
        let keymap = Keymap::default();
        let mut state = state();
        let favorite = |state: &mut AppState| handle_key(state, key(KeyCode::Char('f')), &keymap);
        let row = state.library.tracks[1].clone();
        state.library.history = vec![row.clone()];
        state.navigate(Screen::History);
        state.history_page = HistoryPage::Stats;
        assert!(matches!(favorite(&mut state).as_slice(), [Action::None]));

        state.navigate(Screen::Library);
        state.open_tool_window(Screen::Queue);
        state.set_queue(vec![row.clone(), mm_core::Track::local("new.wav")]);
        state.queue_selection = 0;
        assert!(matches!(
            favorite(&mut state).as_slice(),
            [Action::Library(LibraryAction::ToggleFavorite(target))] if target.matches(&row)
        ));
        state.queue_selection = 1;
        assert!(matches!(favorite(&mut state).as_slice(), [Action::None]));
        state.open_tool_window(Screen::Eq);
        assert!(matches!(favorite(&mut state).as_slice(), [Action::None]));
    }

    fn eq_state_with_custom() -> AppState {
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.custom_presets = vec![
            ("custom:one".to_string(), "我的预设".to_string()),
            ("custom:two".to_string(), "夜间".to_string()),
        ];
        state.eq.custom_index = 0;
        state
    }

    #[test]
    fn f2_opens_save_preset_dialog_and_enter_emits_action() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        let actions = handle_key(&mut state, key(KeyCode::F(2)), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog.as_ref().expect("dialog");
        assert_eq!(dialog.title, "保存自定义预设");
        assert_eq!(dialog.focused_button(), "保存");
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::SaveCustomPreset(name)] if name == "我的预设"
        ));
        assert!(state.dialog.is_none());
    }

    #[test]
    fn f3_applies_the_focused_custom_preset() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        state.eq.custom_index = 1;
        let actions = handle_key(&mut state, key(KeyCode::F(3)), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::ApplyCustomPreset(id)] if id == "custom:two"
        ));
        assert!(state.eq.message.as_deref().unwrap_or("").contains("夜间"));
    }

    #[test]
    fn f4_confirms_before_deleting_the_focused_custom_preset() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        let actions = handle_key(&mut state, key(KeyCode::F(4)), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog.as_ref().expect("confirm dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::DeleteCustomPreset("custom:one".to_string())
        );
        // Focus starts on 取消; Tab moves to 删除 and Enter runs it.
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::DeleteCustomPreset(id)] if id == "custom:one"
        ));
        assert!(state.dialog.is_none());
    }

    #[test]
    fn advanced_r_asks_before_resetting_the_whole_eq() {
        let keymap = Keymap::default();
        let mut state = AppState {
            screen: Screen::Eq,
            ..AppState::default()
        };
        state.eq.tab = EqTab::Advanced;
        state.eq.settings.gains[0] = 4.0;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(
            state.eq.settings.gains[0], 4.0,
            "must not reset before confirm"
        );
        assert_eq!(
            state.dialog.as_ref().map(|d| &d.kind),
            Some(&DialogKind::ResetEq)
        );
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert_eq!(state.eq.settings.gains[0], 0.0);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::ApplyEq(_))]
        ));
    }

    #[test]
    fn f5_renames_the_focused_custom_preset() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        handle_key(&mut state, key(KeyCode::F(5)), &keymap);
        let dialog = state.dialog.as_ref().expect("dialog");
        assert_eq!(dialog.title, "重命名自定义预设");
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::RenameCustomPreset(name)] if name == "我的预设"
        ));
    }

    #[test]
    fn custom_preset_cursor_moves_with_comma_and_period() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        handle_key(&mut state, key(KeyCode::Char('.')), &keymap);
        assert_eq!(state.eq.custom_index, 1);
        handle_key(&mut state, key(KeyCode::Char(',')), &keymap);
        assert_eq!(state.eq.custom_index, 0);
    }

    #[test]
    fn library_digits_open_favorites_and_history() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('3')), &keymap);
        assert_eq!(state.screen, Screen::Favorites);
        assert_eq!(state.library.tab, LibraryTab::Favorites);
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('5')), &keymap);
        assert_eq!(state.screen, Screen::History);
        assert_eq!(state.library.tab, LibraryTab::History);
    }

    #[test]
    fn favorites_enter_plays_a_liked_playlist_track_through_the_provider() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Favorites);
        state.library.liked_tracks = vec![mm_core::Track {
            source: mm_core::SourceKind::Remote,
            remote_id: Some("hash|album|sku".to_string()),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            duration_ms: 269_000,
            ..mm_core::Track::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::PlayTrack(remote))] => {
                assert_eq!(remote.id, "hash|album|sku");
                assert_eq!(remote.title, "晴天");
                assert_eq!(remote.duration_ms, 269_000);
            }
            other => panic!("expected a provider play action, got {other:?}"),
        }
    }

    #[test]
    fn favorites_r_reloads_the_liked_playlist() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Favorites);
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadLikedPlaylist)]
        ));
    }

    // ---- README keys, dialog wiring, cover mode and settings rows ----

    #[test]
    fn t_cycles_the_theme() {
        let keymap = Keymap::default();
        let mut state = state();
        let before = state.theme_name.clone();
        let actions = handle_key(&mut state, key(KeyCode::Char('t')), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::SwitchTheme(next)] if *next != before),
            "t should switch theme: {actions:?}"
        );
        assert_ne!(state.theme_name, before);
    }

    #[test]
    fn brackets_skip_to_previous_and_next_track() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('[')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Prev)]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char(']')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::Next)]
        ));
    }

    #[test]
    fn player_h_seeks_backwards() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Player);
        let actions = handle_key(&mut state, key(KeyCode::Char('h')), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Player(PlayerCommand::SeekBy(ms))] if *ms < 0
            ),
            "h should seek back: {actions:?}"
        );
    }

    #[test]
    fn zero_opens_the_help_screen() {
        let keymap = Keymap::default();
        let mut state = state();
        handle_key(&mut state, key(KeyCode::Char('0')), &keymap);
        assert!(state.window_focused(Screen::Help));
        assert_eq!(state.active_screen(), Screen::Help);
    }

    #[test]
    fn question_mark_and_zero_both_open_and_close_help() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        let actions = handle_key(&mut state, key(KeyCode::Char('?')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Help)]
        ));
        assert!(
            state.window_focused(Screen::Help),
            "? should open the Help window"
        );
        assert_eq!(state.screen, Screen::Library, "the main page stays put");
        handle_key(&mut state, key(KeyCode::Char('?')), &keymap);
        assert!(!state.is_window_open(Screen::Help), "? again closes it");
        assert!(!state.help_visible);
        assert_eq!(state.screen, Screen::Library);

        handle_key(&mut state, key(KeyCode::Char('0')), &keymap);
        assert!(state.window_focused(Screen::Help));
        handle_key(&mut state, key(KeyCode::Char('0')), &keymap);
        assert!(!state.is_window_open(Screen::Help), "0 again closes it");
        assert_eq!(state.screen, Screen::Library);
    }

    #[test]
    fn digits_still_switch_screens_and_zero_is_not_one_of_them() {
        let keymap = Keymap::default();
        let mut state = state();
        for (digit, screen) in [('1', Screen::Home), ('5', Screen::History)] {
            state.navigate(Screen::Player);
            handle_key(&mut state, key(KeyCode::Char(digit)), &keymap);
            assert_eq!(state.screen, screen, "digit {digit}");
            assert_ne!(state.screen, Screen::Help);
        }
        // Digit 9 is the Settings window now, not a full-page destination.
        state.navigate(Screen::Player);
        handle_key(&mut state, key(KeyCode::Char('9')), &keymap);
        assert!(state.window_focused(Screen::Settings));
        assert_eq!(state.screen, Screen::Player);
        handle_key(&mut state, key(KeyCode::Char('0')), &keymap);
        assert!(
            state.window_focused(Screen::Help),
            "0 opens the Help window, not a full page"
        );
    }

    #[test]
    fn library_d_leaves_playlists_untouched_from_a_track_row() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.selection = 0;
        state.library.playlists = vec![mm_core::Playlist {
            id: 3,
            name: "喜欢".to_string(),
            ..Default::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(!state.has_dialog());
    }

    #[test]
    fn queue_ctrl_d_pages_without_deleting() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Queue);
        let len = state.queue.len();
        assert!(len > 3, "demo queue should have a few tracks");
        state.queue_selection = 0;
        let actions = handle_key(
            &mut state,
            key_mod(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &keymap,
        );
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.queue.len(), len);
        assert_eq!(state.queue_selection, 3);
    }

    #[test]
    fn library_eight_and_nine_still_switch_screens() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('8')), &keymap);
        assert!(state.window_focused(Screen::Eq));
        assert_eq!(state.active_screen(), Screen::Eq);
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('9')), &keymap);
        assert!(state.window_focused(Screen::Settings));
        assert_eq!(state.active_screen(), Screen::Settings);
        assert_eq!(state.screen, Screen::Library);
    }

    #[test]
    fn online_refresh_follows_the_selected_tab() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Playlists;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadUserPlaylists)]
        ));
        state.online.tab = OnlineTab::Ranks;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadRanks)]
        ));
    }

    #[test]
    fn online_enter_on_a_rank_requests_rank_songs_not_a_playlist() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Ranks;
        state.online.detail = None;
        state.online.ranks = vec![mm_core::RankList {
            id: "8888|196528".to_string(),
            name: "飙升榜".to_string(),
            ..Default::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::LoadRank(id))] => {
                assert_eq!(id, "8888|196528");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn online_enter_on_a_cloud_playlist_passes_the_encoded_ref() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Playlists;
        state.online.detail = None;
        let id = "cloud:1|collection_3_42_1_0|collection_3_42_1_0|1|42|0".to_string();
        state.online.playlists = vec![mm_core::PlaylistDetail {
            id: id.clone(),
            name: "我的收藏".to_string(),
            ..Default::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::LoadPlaylist(requested))] => {
                assert_eq!(requested, &id);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn eq_digits_four_to_nine_still_switch_screens() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_tool_window(Screen::Eq);
        handle_key(&mut state, key(KeyCode::Char('4')), &keymap);
        assert_eq!(state.screen, Screen::Library);
        assert!(
            state.focused_window().is_none(),
            "switching the main page drops window focus"
        );
        state.focus_tool_window(Screen::Eq);
        handle_key(&mut state, key(KeyCode::Char('5')), &keymap);
        assert_eq!(state.screen, Screen::History);
        state.focus_tool_window(Screen::Eq);
        handle_key(&mut state, key(KeyCode::Char('9')), &keymap);
        assert!(
            state.window_focused(Screen::Settings),
            "9 opens the Settings window"
        );
    }

    #[test]
    fn eq_bands_use_the_documented_export_and_reference_keys() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.tab = EqTab::Bands;
        for export in ['o', 's'] {
            let actions = handle_key(&mut state, key(KeyCode::Char(export)), &keymap);
            assert!(
                matches!(actions.as_slice(), [Action::ExportShareCode]),
                "{export} should export the share code"
            );
        }
        let actions = handle_key(&mut state, key(KeyCode::Char('c')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::CaptureReference)]
        ));
        for matched in ['v', 'M'] {
            let actions = handle_key(&mut state, key(KeyCode::Char(matched)), &keymap);
            assert!(
                matches!(
                    actions.as_slice(),
                    [Action::Player(PlayerCommand::MatchReference)]
                ),
                "{matched} should match the reference"
            );
        }
    }

    #[test]
    fn eq_effects_reset_and_cycle_the_focused_slider() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.tab = EqTab::Effects;
        state.eq.effects_index = 0;
        let (key_name, default_value) = {
            let def = state.eq.current_effect().expect("focused effect");
            (def.key, def.default_value)
        };
        let start = state
            .eq
            .settings
            .effects()
            .get(key_name)
            .unwrap_or(default_value);

        let actions = handle_key(&mut state, key(KeyCode::Char('p')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::ApplyEq(_))]
        ));
        let cycled = state
            .eq
            .settings
            .effects()
            .get(key_name)
            .unwrap_or(default_value);
        assert_ne!(cycled, start, "p should cycle the focused value");

        let actions = handle_key(&mut state, key(KeyCode::Char('x')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::ApplyEq(_))]
        ));
        assert_eq!(
            state.eq.settings.effects().get(key_name),
            Some(default_value),
            "x should reset the focused effect"
        );
    }

    #[test]
    fn share_overlay_applies_on_enter_and_closes_on_esc() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.share_buffer = Some("MEQ:2.0:".to_string());
        state.eq.share_import = true;
        for ch in ['a', 'b'] {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::ImportShareCode(code)] if code == "MEQ:2.0:ab"),
            "enter should apply the typed code: {actions:?}"
        );
        assert!(state.eq.share_buffer.is_none());

        state.eq.share_buffer = Some("MEQ:2.0:x".to_string());
        state.eq.share_import = false;
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::Back]));
        assert!(state.eq.share_buffer.is_none());
        assert_eq!(state.screen, Screen::Eq);
    }

    #[test]
    fn dialog_esc_cancels_and_enter_imports_a_backup() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_dialog(crate::state::DialogState::import_backup());
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::Back]));
        assert!(!state.has_dialog());

        state.open_dialog(crate::state::DialogState::import_backup());
        for ch in "C:/b.json".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::ImportBackup(path))]
                    if path == std::path::Path::new("C:/b.json")
            ),
            "enter should import the backup: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    #[test]
    fn take_dialog_confirm_reports_quit_and_closes() {
        let mut state = state();
        state.open_dialog(crate::state::DialogState::quit());
        if let Some(dialog) = state.dialog.as_mut() {
            dialog.focus = 1;
        }
        let confirm = state.take_dialog_confirm();
        assert_eq!(confirm, Some(crate::state::DialogConfirm::Quit));
        assert!(!state.has_dialog());
        assert!(state.should_quit);
    }

    #[test]
    fn cover_mode_setting_reaches_the_state() {
        let mut state = state();
        for mode in mm_core::COVER_MODES {
            state.apply_cover_mode(mode);
            assert_eq!(state.cover_mode, mode);
            assert_eq!(state.config.ui.cover_mode, mode);
        }
        state.apply_cover_mode("auto");
        assert_eq!(state.cover_mode, "auto");
    }

    #[test]
    fn sleep_stop_after_current_row_toggles_config() {
        let keymap = Keymap::default();
        let mut config = mm_core::Config::default();
        config.playback.sleep_stop_after_current = false;
        let mut state = AppState::with_config(None, &config);
        state.screen = Screen::Settings;
        state.settings.section = SettingsSection::Playback;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        let index = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::SleepStopAfterCurrent)
            .expect("sleep stop-after-current row");
        assert_eq!(state.settings.items[index].value, "关闭");
        state.settings.row = index;

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Settings(SettingsEdit::Set(
                    SettingsKey::SleepStopAfterCurrent,
                    value
                ))] if value == "true"
            ),
            "enter should arm the stop-after-current action: {actions:?}"
        );
        assert!(state.config.playback.sleep_stop_after_current);
        assert_eq!(state.settings.items[index].value, "开启");

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Set(
                SettingsKey::SleepStopAfterCurrent,
                _
            ))]
        ));
        assert!(!state.config.playback.sleep_stop_after_current);
        assert_eq!(state.settings.items[index].value, "关闭");
    }

    #[test]
    fn sort_row_cycles_options_and_applies_to_the_library() {
        let keymap = Keymap::default();
        let mut state = state();
        state.screen = Screen::Settings;
        state.settings.section = SettingsSection::Ui;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        let index = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Sort)
            .expect("sort row");
        state.settings.row = index;
        assert_eq!(state.settings.items[index].value, "title");
        // Choice list is SortKey::ALL, starting at Artist; title is index 1,
        // so +1 moves to album.
        let actions = handle_key(&mut state, key(KeyCode::Right), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Settings(SettingsEdit::Set(SettingsKey::Sort, value))]
                    if value == "album"
            ),
            "right should advance the sort choice: {actions:?}"
        );
        assert_eq!(state.config.ui.sort, SortKey::Album);
        assert_eq!(state.library.sort, SortKey::Album);
    }

    #[test]
    fn prune_missing_row_toggles_the_config_it_scans_with() {
        let keymap = Keymap::default();
        let mut config = mm_core::Config::default();
        config.library.prune_missing = true;
        let mut state = AppState::with_config(None, &config);
        state.screen = Screen::Settings;
        state.settings.section = crate::state::SettingsSection::Library;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);

        let index = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::PruneMissing)
            .expect("prune-missing row");
        let item = &state.settings.items[index];
        assert_eq!(item.label, "扫描后清理缺失曲目");
        assert_eq!(item.value, "开启");
        state.settings.row = index;

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Settings(SettingsEdit::Set(SettingsKey::PruneMissing, value))]
                    if value == "false"
            ),
            "enter should flip the switch: {actions:?}"
        );
        assert!(!state.config.library.prune_missing);
        assert_eq!(state.settings.items[index].value, "关闭");

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Set(
                SettingsKey::PruneMissing,
                _
            ))]
        ));
        assert!(state.config.library.prune_missing);
        assert_eq!(state.settings.items[index].value, "开启");
    }

    #[test]
    fn lyrics_script_row_emits_the_edit_without_touching_the_visible_document() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.screen = Screen::Settings;
        state.settings.section = SettingsSection::Lyrics;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        let index = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::LyricsScript)
            .expect("lyrics script row");
        state.settings.row = index;
        state.set_lyrics(mm_lyrics_fixture());
        assert!(state.lyrics.script == mm_core::ScriptVariant::Original);

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Settings(SettingsEdit::Set(SettingsKey::LyricsScript, value))]
                    if value == "simplified"
            ),
            "enter should advance the choice: {actions:?}"
        );
        assert!(
            state.lyrics.script == mm_core::ScriptVariant::Original,
            "the visible document must keep its raw text until the app re-derives it"
        );
    }

    fn mm_lyrics_fixture() -> mm_core::Lyrics {
        mm_core::Lyrics {
            lines: vec![mm_core::LyricLine {
                start_ms: 1_000,
                end_ms: 2_000,
                text: "我们都说国语".to_string(),
                ..Default::default()
            }],
            format: "lrc".to_string(),
            offset_ms: 0,
            script: mm_core::ScriptVariant::Original,
        }
    }

    #[test]
    fn tag_editor_opens_with_shift_e_edits_a_field_and_submits_with_ctrl_s() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        let mut track = mm_core::Track::local("/music/a.flac");
        track.id = mm_core::TrackId(7);
        track.title = "旧标题".to_string();
        track.artist = "歌手".to_string();
        state.library.tracks = vec![track];
        state.library.tab = LibraryTab::Tracks;
        state.library.selection = 0;

        let actions = handle_key(&mut state, key(KeyCode::Char('E')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let editor = state.tag_editor.as_ref().expect("tag editor open");
        assert_eq!(editor.track_id, 7);
        assert_eq!(editor.rows[0].edit.buffer, "旧标题");

        // Enter starts editing the focused field, typing appends, Enter commits.
        handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(state.tag_editor.as_ref().unwrap().editing);
        handle_key(&mut state, key(KeyCode::Char('!')), &keymap);
        handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(!state.tag_editor.as_ref().unwrap().editing);
        assert_eq!(
            state.tag_editor.as_ref().unwrap().rows[0].edit.buffer,
            "旧标题!"
        );

        // Esc while editing reverts only the field, not the modal.
        handle_key(&mut state, key(KeyCode::Enter), &keymap);
        handle_key(&mut state, key(KeyCode::Char('x')), &keymap);
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert_eq!(
            state.tag_editor.as_ref().unwrap().rows[0].edit.buffer,
            "旧标题!"
        );
        assert!(state.tag_editor.is_some());

        // Ctrl+S submits from any row with the typed values.
        let actions = handle_key(
            &mut state,
            key_mod(KeyCode::Char('s'), KeyModifiers::CONTROL),
            &keymap,
        );
        assert!(
            matches!(
                actions.as_slice(),
                [Action::SubmitTagEdit(sub)]
                    if sub.track_id == 7 && sub.title == "旧标题!" && sub.artist == "歌手"
            ),
            "{actions:?}"
        );

        // Esc outside edit mode closes the modal.
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(state.tag_editor.is_none());
    }

    #[test]
    fn playlists_o_exports_selected_or_open_playlist_with_default_or_custom_path() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        state.library.tab = crate::state::LibraryTab::Playlists;
        state.library.playlists = vec![mm_core::Playlist {
            id: 42,
            name: "夜跑".to_string(),
            description: String::new(),
            created_at: 0,
            updated_at: 0,
            track_count: 0,
        }];
        state.library.selection = 0;
        let _ = handle_key(&mut state, key(KeyCode::Char('O')), &keymap);
        let dialog = state.dialog().expect("export dialog");
        assert_eq!(dialog.kind, DialogKind::ExportPlaylist(42));
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::ExportPlaylist {
                playlist: 42,
                path: None
            })]
        ));
        assert!(state.dialog().is_none());
    }

    #[test]
    fn playlists_i_opens_import_dialog_and_confirm_emits_the_path() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        let actions = handle_key(&mut state, key(KeyCode::Char('i')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("import dialog");
        assert_eq!(dialog.kind, DialogKind::ImportPlaylist);
        assert!(dialog.input.is_some(), "the dialog asks for a file path");
        for ch in "/music/夜跑.m3u".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        // Esc would cancel; Enter on the focused confirm button emits the action.
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::ImportPlaylist(path))]
                    if path == std::path::Path::new("/music/夜跑.m3u")
            ),
            "{actions:?}"
        );
        assert!(state.dialog().is_none());
    }

    #[test]
    fn settings_backup_rows_are_actionable() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.screen = Screen::Settings;
        state.settings.section = crate::state::SettingsSection::Library;
        state
            .settings
            .rebuild(&state.config.clone(), &state.config.keys);
        let index = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Key("action.backupImport".to_string()))
            .expect("restore-backup row");
        state.settings.row = index;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(matches!(
            state.dialog().map(|dialog| dialog.kind.clone()),
            Some(crate::state::DialogKind::ImportBackup)
        ));

        state.close_dialog();
        let export = state
            .settings
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Key("action.backupExport".to_string()))
            .expect("export-backup row");
        state.settings.row = export;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::ExportBackup)]
        ));
    }

    #[test]
    fn shift_r_reaches_rescan_not_repeat() {
        let keymap = Keymap::default();
        let shift_r = key_mod(KeyCode::Char('R'), KeyModifiers::SHIFT);
        assert_eq!(keymap.action_for(&shift_r), Some("rescan"));
        assert_eq!(keymap.action_for(&key(KeyCode::Char('r'))), Some("repeat"));
        // Terminals that do not attach SHIFT to an uppercase letter still send
        // `Char('R')`; both spellings normalise to the same chord.
        assert_eq!(keymap.action_for(&key(KeyCode::Char('R'))), Some("rescan"));

        let mut state = state();
        state.config.library.roots = vec![std::path::PathBuf::from("/music")];
        let before = state.repeat;
        let actions = handle_key(&mut state, shift_r, &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.repeat, before, "R must not cycle repeat");
        assert!(matches!(
            state.dialog().map(|dialog| dialog.kind.clone()),
            Some(DialogKind::Rescan)
        ));
    }

    #[test]
    fn rescan_without_roots_opens_add_folder_dialog() {
        let keymap = Keymap::default();
        let mut state = state();
        state.config.library.roots.clear();
        state.config.library.min_duration_secs = 12;
        let actions = handle_key(&mut state, key(KeyCode::Char('R')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("folder dialog");
        assert_eq!(dialog.kind, DialogKind::AddLibraryRoot);
        assert!(dialog.message.contains("短于 12 秒"));
        assert!(dialog.input.is_some(), "the dialog must ask for a folder");
    }

    #[test]
    fn folder_dialog_confirm_emits_the_typed_root() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_dialog(crate::state::DialogState::add_library_root("", 0));
        assert!(state.dialog().unwrap().message.contains("没有最短时长限制"));
        for ch in "/music".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::AddLibraryRoot(value)] if value == "/music"
            ),
            "expected the typed root: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    #[test]
    fn library_p_opens_a_playlist_picker_and_adds_to_the_chosen_list() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.selection = 0;
        let selected = state
            .selected_track()
            .map(|track| track.id.0)
            .expect("track");
        state.library.playlists = vec![
            mm_core::Playlist {
                id: 3,
                name: "喜欢".to_string(),
                ..Default::default()
            },
            mm_core::Playlist {
                id: 7,
                name: "夜跑".to_string(),
                ..Default::default()
            },
        ];

        let actions = handle_key(&mut state, key(KeyCode::Char('p')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("playlist picker");
        assert!(matches!(
            &dialog.kind,
            DialogKind::PickPlaylist { track, .. } if track.id.0 == selected
        ));
        assert_eq!(dialog.options, ["喜欢", "夜跑"]);

        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert_eq!(state.dialog().expect("dialog").option, 1);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::AddToPlaylist { track, playlist: 7 })]
                    if track.id.0 == selected
            ),
            "expected the second playlist: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    #[test]
    fn library_z_and_shift_z_step_the_rating_down_and_up() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        let (index, id, rating) = state
            .library
            .filtered()
            .enumerate()
            .find(|(_, track)| track.rating == 4)
            .map(|(index, track)| (index, track.id.0, track.rating))
            .expect("a four-star demo track");
        state.library.selection = index;

        let actions = handle_key(&mut state, key(KeyCode::Char('Z')), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::SetRating { track, stars: 3 })] if track.id.0 == id
            ),
            "Z must lower the rating: {actions:?}"
        );
        let actions = handle_key(&mut state, key(KeyCode::Char('z')), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::SetRating { track, stars: 5 })] if track.id.0 == id
            ),
            "z must raise the rating from {rating}: {actions:?}"
        );
    }

    #[test]
    fn online_s_opens_the_search_screen_in_online_mode() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Online);
        state.search.query.clear();
        let actions = handle_key(&mut state, key(KeyCode::Char('s')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Navigate(Screen::Search)]
        ));
        assert_eq!(state.screen, Screen::Online, "Search opens as a window");
        assert!(state.window_focused(Screen::Search));
        assert_eq!(state.active_screen(), Screen::Search);
        assert_eq!(state.search.tab, SearchTab::Online);
        assert!(state.search.editing, "the query box must own the keyboard");
        for ch in "lemon".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        assert_eq!(state.search.query, "lemon");
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::Search(query))] if query == "lemon"
        ));
    }

    #[test]
    fn settings_digits_jump_between_sections() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Settings);
        for (digit, section) in [
            ('3', SettingsSection::Library),
            ('6', SettingsSection::Provider),
        ] {
            let actions = handle_key(&mut state, key(KeyCode::Char(digit)), &keymap);
            assert!(matches!(actions.as_slice(), [Action::None]));
            assert_eq!(
                state.screen,
                Screen::Settings,
                "digit {digit} left Settings"
            );
            assert_eq!(state.settings.section, section);
            assert_eq!(state.settings.row, 0);
        }
    }

    #[test]
    fn search_n_and_p_page_only_in_the_online_tab() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::NextPage)]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('p')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::PrevPage)]
        ));

        state.search.tab = SearchTab::Local;
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::Player(PlayerCommand::Next)]),
            "local tab n must stay next track: {actions:?}"
        );
        let actions = handle_key(&mut state, key(KeyCode::Char('p')), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::Player(PlayerCommand::Prev)]),
            "local tab p must stay previous track: {actions:?}"
        );
    }

    #[test]
    fn shift_q_is_not_quit() {
        let keymap = Keymap::default();
        let shift_q = key_mod(KeyCode::Char('Q'), KeyModifiers::SHIFT);
        assert_eq!(keymap.action_for(&shift_q), None);
        for ch in ['Q', 'S', 'M', 'T'] {
            assert_eq!(
                keymap.action_for(&key_mod(KeyCode::Char(ch), KeyModifiers::SHIFT)),
                None,
                "Shift-{ch} must not silently trigger a lowercase binding"
            );
        }
        let mut state = state();
        let actions = handle_key(&mut state, shift_q, &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(!state.has_dialog(), "Q must not open the quit dialog");
        assert!(!state.should_quit);
    }

    #[test]
    fn shift_s_is_not_shuffle() {
        let keymap = Keymap::default();
        let shift_s = key_mod(KeyCode::Char('S'), KeyModifiers::SHIFT);
        assert_eq!(keymap.action_for(&shift_s), None);
        let mut state = state();
        let before = state.shuffle;
        let actions = handle_key(&mut state, shift_s, &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.shuffle, before, "S must not toggle shuffle");
    }

    #[test]
    fn settings_r_confirms_before_resetting_the_section() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Settings);
        state.settings.section = SettingsSection::Ui;
        state.settings.row = 0;
        state.settings.rebuild(&state.config, &state.config.keys);

        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("reset confirmation");
        assert_eq!(dialog.title, RESET_SECTION_DIALOG_TITLE);
        assert!(matches!(dialog.kind, DialogKind::Info));

        // Cancel first: Enter with the cancel button focused must not reset.
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(actions.as_slice(), [Action::Back]));
        assert!(!state.has_dialog());

        handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::ResetSection(
                SettingsSection::Ui
            ))]
        ));
        assert!(!state.has_dialog());
    }

    #[test]
    fn settings_shift_r_confirms_full_reset() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Settings);
        state.settings.section = SettingsSection::Lyrics;
        state.settings.row = 0;
        state.settings.rebuild(&state.config, &state.config.keys);

        let shift_r = key_mod(KeyCode::Char('R'), KeyModifiers::SHIFT);
        let actions = handle_key(&mut state, shift_r, &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("full reset confirmation");
        assert_eq!(dialog.title, RESET_ALL_DIALOG_TITLE);
        assert!(
            matches!(dialog.kind, DialogKind::Info),
            "Settings R must open the reset confirmation, not the rescan dialog"
        );

        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Reset)]
        ));
        assert!(!state.has_dialog());
    }

    #[test]
    fn mouse_confirm_on_settings_reset_emits_the_edit() {
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Settings);
        state.settings.section = SettingsSection::Ui;
        // Mouse 「确定」 focuses the last button and emits `Action::Confirm`,
        // which mm-app resolves through `confirm_dialog`.
        state.open_dialog(crate::state::DialogState::confirm(
            RESET_SECTION_DIALOG_TITLE,
            "重置",
        ));
        if let Some(dialog) = state.dialog.as_mut() {
            dialog.focus = dialog.button_count().saturating_sub(1);
        }
        let actions = confirm_dialog(&mut state);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::ResetSection(
                SettingsSection::Ui
            ))]
        ));
        assert!(!state.has_dialog());

        state.open_dialog(crate::state::DialogState::confirm(
            RESET_ALL_DIALOG_TITLE,
            "重置",
        ));
        if let Some(dialog) = state.dialog.as_mut() {
            dialog.focus = dialog.button_count().saturating_sub(1);
        }
        let actions = confirm_dialog(&mut state);
        assert!(matches!(
            actions.as_slice(),
            [Action::Settings(SettingsEdit::Reset)]
        ));
        assert!(!state.has_dialog());

        // Enter with 取消 focused cancels without producing an edit.
        state.open_dialog(crate::state::DialogState::confirm(
            RESET_SECTION_DIALOG_TITLE,
            "重置",
        ));
        let actions = handle_key(&mut state, key(KeyCode::Enter), &Keymap::default());
        assert!(matches!(actions.as_slice(), [Action::Back]));
        assert!(!state.has_dialog());
    }

    #[test]
    fn lyrics_j_and_k_leave_follow_anchored_on_the_active_line() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Lyrics);
        let mut lyrics = mm_core::Lyrics::default();
        for index in 0..6 {
            lyrics.lines.push(mm_core::LyricLine {
                start_ms: index * 4_000,
                end_ms: index * 4_000 + 3_800,
                text: format!("line {index}"),
                words: Vec::new(),
                translation: None,
                romanization: None,
            });
        }
        state.set_lyrics(lyrics);
        state.now.position_ms = 12_000; // line 3
        assert!(state.lyrics_follow);
        state.lyrics_selection = 0; // stale while following
        let actions = handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(!state.lyrics_follow, "j must leave follow mode");
        assert_eq!(
            state.lyrics_selection, 4,
            "j must start from the followed line"
        );
        let actions = handle_key(&mut state, key(KeyCode::Char('k')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.lyrics_selection, 3);
    }

    #[test]
    fn library_d_on_playlists_tab_deletes_the_selected_playlist() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        state.library.playlists = vec![
            mm_core::Playlist {
                id: 3,
                name: "喜欢".to_string(),
                ..Default::default()
            },
            mm_core::Playlist {
                id: 7,
                name: "夜跑".to_string(),
                ..Default::default()
            },
        ];
        state.library.selection = 1;

        let actions = handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("delete-playlist dialog");
        assert_eq!(dialog.kind, DialogKind::DeletePlaylist(7));
        assert!(dialog.title.contains("删除播放列表"));

        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::DeletePlaylist(7))]
        ));
    }

    #[test]
    fn enter_on_the_cancel_button_cancels_a_text_dialog() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_dialog(crate::state::DialogState::create_playlist());
        assert!(
            state.dialog().expect("dialog").is_confirm(),
            "a text dialog starts with the confirming button highlighted"
        );
        // Tab from 确认 (1) wraps to 取消 (0); Enter must cancel, not create.
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert!(!state.dialog().expect("dialog").is_confirm());
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::Back]),
            "Enter on 取消 must cancel: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    #[test]
    fn library_enter_on_an_album_plays_its_first_track() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.tab = LibraryTab::Albums;
        state.library.selection = 0;
        let expected = state
            .library
            .selected_track_or_first()
            .expect("first track of the album")
            .id;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::PlayLocal(track)] => assert_eq!(track.id, expected),
            other => panic!("Enter on an album must play its first track: {other:?}"),
        }
    }

    #[test]
    fn library_enter_on_a_playlist_opens_its_tracks_and_esc_returns() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        state.library.tab = LibraryTab::Playlists;
        state.library.playlist_open = None;
        state.library.playlists = vec![mm_core::Playlist {
            id: 7,
            name: "夜跑".to_string(),
            ..Default::default()
        }];
        state.library.selection = 0;

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::LoadPlaylistTracks(7))]
            ),
            "Enter on a playlist asks for its tracks: {actions:?}"
        );

        let track = state.library.tracks.first().cloned().expect("demo track");
        state
            .library
            .open_playlist(7, "夜跑".to_string(), vec![track.clone()], 0);
        assert_eq!(
            state.library.selected_track().map(|item| item.id),
            Some(track.id)
        );

        let actions = handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("remove-from-playlist dialog");
        assert_eq!(
            dialog.kind,
            DialogKind::RemoveTrack {
                track: TrackTarget::of(&track).unwrap(),
                playlist: 7,
            }
        );
        assert!(dialog.message.contains("夜跑"));
        state.close_dialog();

        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(state.library.playlist_open.is_none());
        assert_eq!(state.library.selection, 0);
    }

    #[test]
    fn library_j_and_k_reorder_an_open_playlist() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        state.library.tab = LibraryTab::Playlists;
        state.library.playlist_open = None;
        let tracks: Vec<_> = state.library.tracks.iter().take(3).cloned().collect();
        let ids: Vec<i64> = tracks.iter().map(|track| track.id.0).collect();
        state
            .library
            .open_playlist(7, "夜跑".to_string(), tracks, 0);

        let actions = handle_key(&mut state, key(KeyCode::Char('J')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::MovePlaylistItem {
                playlist: 7,
                track,
                from: 0,
                to: 1
            })] if track.id.0 == ids[0]
        ));
        assert_eq!(state.library.selection, 1);
        let order: Vec<i64> = state
            .library
            .playlist_open
            .as_ref()
            .expect("open playlist")
            .tracks
            .iter()
            .map(|track| track.id.0)
            .collect();
        assert_eq!(order, vec![ids[1], ids[0], ids[2]]);

        let actions = handle_key(&mut state, key(KeyCode::Char('K')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Library(LibraryAction::MovePlaylistItem {
                playlist: 7,
                track,
                from: 1,
                to: 0
            })] if track.id.0 == ids[0]
        ));
        assert_eq!(state.library.selection, 0);
        let order: Vec<i64> = state
            .library
            .playlist_open
            .as_ref()
            .expect("open playlist")
            .tracks
            .iter()
            .map(|track| track.id.0)
            .collect();
        assert_eq!(order, ids);
    }

    #[test]
    fn library_f2_renames_the_selected_playlist() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        state.library.tab = LibraryTab::Playlists;
        state.library.playlists = vec![mm_core::Playlist {
            id: 7,
            name: "夜跑".to_string(),
            ..Default::default()
        }];
        state.library.selection = 0;

        let actions = handle_key(&mut state, key(KeyCode::F(2)), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog().expect("rename-playlist dialog");
        assert_eq!(dialog.kind, DialogKind::RenamePlaylist(7));
        assert_eq!(
            dialog.input.as_ref().map(|edit| edit.buffer.as_str()),
            Some("夜跑")
        );

        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::RenamePlaylist { id: 7, name })] if name == "夜跑"
            ),
            "rename playlist confirm: {actions:?}"
        );
    }

    #[test]
    fn library_keys_leave_a_background_open_playlist_untouched() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Playlists);
        let tracks = state.library.tracks[..2].to_vec();
        state
            .library
            .open_playlist(7, "夜跑".into(), tracks.clone(), 0);
        state.navigate(Screen::Library);

        for (index, ch) in [(0, 'd'), (0, 'J'), (1, 'K'), (1, 'C')] {
            state.library.selection = index;
            let actions = handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
            assert!(
                matches!(actions.as_slice(), [Action::None]),
                "{ch}: {actions:?}"
            );
            assert!(!state.has_dialog());
            assert_eq!(state.library.playlist_open.as_ref().unwrap().tracks, tracks);
            assert_eq!(state.library.selection, index);
        }
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert_eq!(state.active_screen(), Screen::Playlists);
        assert_eq!(state.library.playlist_open.unwrap().tracks, tracks);
    }

    #[test]
    fn account_l_confirms_logout_on_every_tab() {
        let keymap = Keymap::default();
        let auth = mm_core::AuthMaterial::new(
            mm_core::Platform::Lite,
            42,
            "token",
            mm_core::DeviceIdentity::default(),
        );
        for tab in [
            AccountTab::Qr,
            AccountTab::Phone,
            AccountTab::Qq,
            AccountTab::WeChat,
            AccountTab::Info,
            AccountTab::Accounts,
        ] {
            let mut state = AppState::default();
            state.navigate(Screen::Account);
            state.account.tab = tab;
            state.account.account = Some(auth.clone());

            // `l` is keep-credentials logout (`LogoutKeep`).
            let actions = handle_key(&mut state, key(KeyCode::Char('l')), &keymap);
            assert!(matches!(actions.as_slice(), [Action::None]), "{tab:?}");
            let dialog = state.dialog().expect("keep-logout confirmation");
            assert_eq!(dialog.kind, DialogKind::LogoutKeep, "{tab:?}");

            let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
            assert!(matches!(actions.as_slice(), [Action::Back]), "{tab:?}");
            assert!(!state.has_dialog());

            handle_key(&mut state, key(KeyCode::Char('l')), &keymap);
            handle_key(&mut state, key(KeyCode::Tab), &keymap);
            let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
            assert!(
                matches!(actions.as_slice(), [Action::Login(LoginAction::LogoutKeep)]),
                "{tab:?}: {actions:?}"
            );
            assert!(!state.has_dialog());
            assert!(!state.should_quit, "logout must not quit the app");

            // `L` (or `d` outside Accounts) is delete-credentials logout.
            handle_key(&mut state, key(KeyCode::Char('L')), &keymap);
            let dialog = state.dialog().expect("delete-logout confirmation");
            assert_eq!(dialog.kind, DialogKind::Logout, "{tab:?}");
            handle_key(&mut state, key(KeyCode::Tab), &keymap);
            let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
            assert!(
                matches!(actions.as_slice(), [Action::Login(LoginAction::Logout)]),
                "{tab:?}: {actions:?}"
            );
            assert!(!state.has_dialog());
            assert!(!state.should_quit, "logout must not quit the app");
        }
    }

    #[test]
    fn enter_in_library_and_local_search_plays_by_identity_regardless_of_queue() {
        let keymap = Keymap::default();
        for screen in [Screen::Library, Screen::Search] {
            let mut state = state();
            state.navigate(screen);
            state.library.tab = LibraryTab::Tracks;
            state.library.selection = 0;
            state.search.editing = false;
            state.search.tab = SearchTab::Local;
            let selected = state.library.selected_track_or_first().unwrap().clone();
            state.search.results = vec![selected.clone()];
            state.search.selection = 0;
            for queue in [vec![selected.clone()], vec![]] {
                state.set_queue(queue.clone());
                let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
                assert!(
                    matches!(actions.as_slice(), [Action::PlayLocal(track)] if track.id == selected.id)
                );
                assert_eq!(state.queue, queue);
            }
        }
    }

    #[test]
    fn local_search_routes_imported_tracks_to_the_provider_or_reports_a_missing_id() {
        let mut state = state();
        state.navigate(Screen::Search);
        state.search.editing = false;
        state.search.tab = SearchTab::Local;
        let mut track = mm_core::Track::local("kugou:789|abc123||||55");
        track.source = mm_core::SourceKind::Remote;
        state.search.results = vec![track];
        state.search.selection = 0;
        let enter =
            |state: &mut AppState| handle_key(state, key(KeyCode::Enter), &Keymap::default());
        assert!(matches!(enter(&mut state).as_slice(), [Action::None]));
        state.search.results[0].remote_id = Some("789|abc123||||55".into());
        assert!(matches!(enter(&mut state).as_slice(),
            [Action::Provider(ProviderAction::PlayTrack(row))] if row.id == "789|abc123||||55"));
        for ch in ['a', 'A', 'f', 'z', 'Z'] {
            let actions = handle_key(&mut state, key(KeyCode::Char(ch)), &Keymap::default());
            assert!(matches!(actions.as_slice(), [Action::None]));
        }
    }

    #[test]
    fn a_inserts_after_the_current_track_and_toasts() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.tab = LibraryTab::Tracks;
        state.library.selection = 0;
        state.shuffle = false;
        let track = state.selected_track().expect("track");

        let actions = handle_key(&mut state, key(KeyCode::Char('A')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::InsertNext(tracks))]
                if tracks.len() == 1 && tracks[0].id == track.id
        ));
        assert_eq!(
            state.toast.as_ref().map(|(message, _)| message.as_str()),
            Some("已插入下一首")
        );

        state.shuffle = true;
        let actions = handle_key(&mut state, key(KeyCode::Char('A')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::InsertNext(tracks))]
                if tracks.len() == 1 && tracks[0].id == track.id
        ));
        assert_eq!(
            state.toast.as_ref().map(|(message, _)| message.as_str()),
            Some("已插入队列（随机播放中，不保证下一首）")
        );
    }

    #[test]
    fn esc_backs_out_of_queue_and_player() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.navigate(Screen::Queue);
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.screen, Screen::Library);

        state.navigate(Screen::Player);
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.screen, Screen::Library);
    }

    #[test]
    fn eq_space_is_transport_and_b_still_bypasses() {
        let keymap = Keymap::default();
        for tab in [EqTab::Bands, EqTab::Effects, EqTab::Advanced] {
            let mut state = state();
            state.navigate(Screen::Eq);
            state.eq.tab = tab;
            state.eq.settings.enabled = true;
            state.eq.settings.effects_enabled = true;

            let actions = handle_key(&mut state, key(KeyCode::Char(' ')), &keymap);
            assert!(
                matches!(actions.as_slice(), [Action::Player(PlayerCommand::Toggle)]),
                "{tab:?}: {actions:?}"
            );
            assert!(state.eq.settings.enabled, "{tab:?}");
            assert!(state.eq.settings.effects_enabled, "{tab:?}");

            let actions = handle_key(&mut state, key(KeyCode::Char('b')), &keymap);
            match tab {
                EqTab::Bands | EqTab::Advanced | EqTab::Spatial => {
                    assert!(
                        matches!(
                            actions.as_slice(),
                            [Action::Player(PlayerCommand::SetEqEnabled(false))]
                        ),
                        "{tab:?}: {actions:?}"
                    );
                    assert!(!state.eq.settings.enabled, "{tab:?}");
                }
                EqTab::Effects => {
                    assert!(
                        matches!(
                            actions.as_slice(),
                            [Action::Player(PlayerCommand::ApplyEq(_))]
                        ),
                        "{tab:?}: {actions:?}"
                    );
                    assert!(!state.eq.settings.effects_enabled, "{tab:?}");
                }
            }
        }
    }

    #[test]
    fn help_screen_scrolls_and_resets_on_close() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.navigate(Screen::Help);
        assert_eq!(state.help_offset, 0);

        let actions = handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.help_offset, 1);
        handle_key(&mut state, key(KeyCode::PageDown), &keymap);
        assert_eq!(state.help_offset, 11);
        handle_key(&mut state, key(KeyCode::Char('d')), &keymap);
        assert_eq!(state.help_offset, 21);
        handle_key(&mut state, key(KeyCode::Char('k')), &keymap);
        assert_eq!(state.help_offset, 20);
        handle_key(&mut state, key(KeyCode::PageUp), &keymap);
        assert_eq!(state.help_offset, 10);
        handle_key(&mut state, key(KeyCode::Char('u')), &keymap);
        assert_eq!(state.help_offset, 0);
        handle_key(&mut state, key(KeyCode::Char('G')), &keymap);
        assert_eq!(state.help_offset, usize::MAX);
        handle_key(&mut state, key(KeyCode::Char('g')), &keymap);
        assert_eq!(state.help_offset, 0);
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);

        let actions = handle_key(&mut state, key(KeyCode::Char('q')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.screen, Screen::Library);
        assert_eq!(state.help_offset, 0);
    }

    #[test]
    fn share_import_dialog_enter_imports_the_typed_code() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        state.eq.tab = EqTab::Bands;
        handle_key(&mut state, key(KeyCode::Char('i')), &keymap);
        assert!(state.dialog().is_some(), "i opens the share import dialog");
        for ch in "abc".chars() {
            handle_key(&mut state, key(KeyCode::Char(ch)), &keymap);
        }
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::ImportShareCode(code)] if code == "MEQ:2.0:abc"),
            "Enter must confirm 导入 without tabbing first: {actions:?}"
        );
        assert!(!state.has_dialog());
    }

    #[test]
    fn library_esc_on_collection_screens_goes_back() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.navigate(Screen::Favorites);
        assert_eq!(state.library.tab, LibraryTab::Favorites);
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(
            state.screen,
            Screen::Library,
            "Esc must leave 我最喜爱 like every other screen"
        );
        assert_eq!(state.library.tab, LibraryTab::Tracks);
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert_eq!(state.screen, Screen::Home);
    }

    #[test]
    fn library_arrows_switch_local_tabs_and_reset_the_cursor() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        state.library.selection = 4;
        state.library.tab = LibraryTab::Artists;
        state.library.local_tab = LibraryTab::Artists;
        let _ = handle_key(&mut state, key(KeyCode::Right), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Folders);
        assert_eq!(state.library.local_tab, LibraryTab::Folders);
        assert_eq!(state.library.selection, 0);
        let _ = handle_key(&mut state, key(KeyCode::Left), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Tracks);
        assert_eq!(state.library.local_tab, LibraryTab::Tracks);

        let _ = handle_key(&mut state, key(KeyCode::BackTab), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Folders, "BackTab wraps back");
        assert_eq!(state.library.selection, 0);
    }

    #[test]
    fn now_playing_left_and_right_seek_by_five_and_thirty_seconds() {
        let keymap = Keymap::default();
        for screen in [Screen::NowPlaying, Screen::Lyrics, Screen::Player] {
            let mut state = state();
            state.navigate(screen);
            let actions = handle_key(&mut state, key(KeyCode::Left), &keymap);
            assert!(
                matches!(
                    actions.as_slice(),
                    [Action::Player(PlayerCommand::SeekBy(ms))] if *ms == -5_000
                ),
                "{screen:?}: {actions:?}"
            );
            let shift_right = key_mod(KeyCode::Right, KeyModifiers::SHIFT);
            let actions = handle_key(&mut state, shift_right, &keymap);
            assert!(
                matches!(
                    actions.as_slice(),
                    [Action::Player(PlayerCommand::SeekBy(ms))] if *ms == 30_000
                ),
                "{screen:?}: {actions:?}"
            );
            let actions = handle_key(&mut state, key(KeyCode::Char('h')), &keymap);
            assert!(
                matches!(
                    actions.as_slice(),
                    [Action::Player(PlayerCommand::SeekBy(ms))] if *ms == -5_000
                ),
                "{screen:?} h: {actions:?}"
            );
        }
    }

    #[test]
    fn lyrics_enter_seeks_the_followed_active_line() {
        let keymap = Keymap::default();
        let mut state = AppState::with_config(None, &mm_core::Config::default());
        state.navigate(Screen::Lyrics);
        let mut lyrics = mm_core::Lyrics::default();
        for index in 0..6u64 {
            lyrics.lines.push(mm_core::LyricLine {
                start_ms: index * 4_000,
                end_ms: index * 4_000 + 3_800,
                text: format!("line {index}"),
                ..Default::default()
            });
        }
        state.set_lyrics(lyrics);
        state.now.position_ms = 12_000;
        state.lyrics_selection = 0;
        assert!(state.lyrics_follow);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Player(PlayerCommand::Seek(position))] if position.as_millis() == 12_000
            ),
            "Enter must seek to the highlighted line, not the stale cursor: {actions:?}"
        );
    }

    #[test]
    fn eq_digits_switch_tabs_and_higher_digits_still_switch_screens() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Eq);
        // Tab / BackTab cycle the EQ tabs in both directions.
        handle_key(&mut state, key(KeyCode::BackTab), &keymap);
        assert_eq!(state.eq.tab, EqTab::Spatial);
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert_eq!(state.eq.tab, EqTab::Bands);
        for expected in [
            EqTab::Effects,
            EqTab::Advanced,
            EqTab::Spatial,
            EqTab::Bands,
        ] {
            handle_key(&mut state, key(KeyCode::Tab), &keymap);
            assert_eq!(state.eq.tab, expected);
        }
        for (digit, tab) in [
            ('2', EqTab::Effects),
            ('3', EqTab::Advanced),
            ('1', EqTab::Bands),
        ] {
            let actions = handle_key(&mut state, key(KeyCode::Char(digit)), &keymap);
            assert!(matches!(actions.as_slice(), [Action::None]));
            assert_eq!(state.screen, Screen::Eq, "digit {digit} left EQ");
            assert_eq!(state.eq.tab, tab, "digit {digit}");
        }
        handle_key(&mut state, key(KeyCode::Char('4')), &keymap);
        assert_eq!(state.screen, Screen::Library);
    }

    #[test]
    fn account_digits_switch_screens_outside_the_phone_tab() {
        let keymap = Keymap::default();
        let mut state = state();
        state.open_tool_window(Screen::Account);
        state.account.tab = AccountTab::Qr;
        handle_key(&mut state, key(KeyCode::Char('9')), &keymap);
        assert!(
            state.window_focused(Screen::Settings),
            "9 opens the Settings window"
        );
        state.focus_tool_window(Screen::Account);
        state.account.tab = AccountTab::Info;
        handle_key(&mut state, key(KeyCode::Char('4')), &keymap);
        assert_eq!(state.screen, Screen::Library);

        state.open_tool_window(Screen::Account);
        state.account.tab = AccountTab::Phone;
        handle_key(&mut state, key(KeyCode::Char('1')), &keymap);
        assert_eq!(
            state.active_screen(),
            Screen::Account,
            "phone tab types digits"
        );
        assert_eq!(state.account.mobile, "1");
    }

    #[test]
    fn v070_tabs_load_play_page_and_control_brush_session() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        let remote = |id: &str| mm_core::RemoteTrack {
            id: id.to_string(),
            title: format!("歌 {id}"),
            artist: "歌手".to_string(),
            album: "专辑".to_string(),
            duration_ms: 180_000,
            ..Default::default()
        };

        // Free listen: Enter plays remote context queue, n/p page when has_more.
        state.online.tab = OnlineTab::FreeListen;
        state.online.free_listen_songs = vec![remote("f1"), remote("f2")];
        state.online.free_listen_has_more = true;
        state.online.selection = 1;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::PlayRemoteQueue {
                start: 1,
                ..
            })]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadFreeListen { page: 2 })]
        ));

        // Cloud: Enter plays remote list, e enqueues selected remote track.
        state.online.loading = false;
        state.online.tab = OnlineTab::Cloud;
        state.online.cloud_songs = vec![remote("c1")];
        state.online.cloud_has_more = true;
        state.online.selection = 0;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::PlayRemoteQueue { .. })]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('e')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::EnqueueTrack(_))]
        ));

        // Purchased: w switches between songs and albums; album Enter loads album detail.
        state.online.tab = OnlineTab::Purchased;
        state.online.purchased_kind = crate::state::PurchasedKind::Songs;
        state.online.purchased_songs = vec![remote("p1")];
        state.online.purchased_has_more = true;
        let actions = handle_key(&mut state, key(KeyCode::Char('w')), &keymap);
        assert_eq!(
            state.online.purchased_kind,
            crate::state::PurchasedKind::Albums
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadPurchased {
                albums: true,
                ..
            })]
        ));
        state.online.loading = false;
        state.online.purchased_albums = vec![mm_core::AlbumSummary {
            id: "alb-7".to_string(),
            name: "已购专辑".to_string(),
            ..Default::default()
        }];
        state.online.selection = 0;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadAlbum(id))] if id == "alb-7"
        ));

        // Brush: Enter starts when idle, n/x advance/skip when active, Esc exits.
        state.online.tab = OnlineTab::Brush;
        state.online.brush.active = false;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::BrushStart)]
        ));
        state.online.brush.active = true;
        state.online.brush.loading = false;
        state.online.brush.current = Some(remote("b1"));
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::BrushNext)]
        ));
        state.online.brush.loading = false;
        let actions = handle_key(&mut state, key(KeyCode::Char('x')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::BrushSkip)]
        ));
        state.online.brush.loading = false;
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::BrushExit)]
        ));
    }

    #[test]
    fn online_tab_cycle_covers_all_eleven_sections_and_backtab_reverses() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Ranks;
        let mut seen = vec![state.online.tab];
        for _ in 1..OnlineTab::ALL.len() {
            handle_key(&mut state, key(KeyCode::Tab), &keymap);
            seen.push(state.online.tab);
        }
        assert_eq!(
            seen,
            vec![
                OnlineTab::Ranks,
                OnlineTab::Playlists,
                OnlineTab::Recommend,
                OnlineTab::Daily,
                OnlineTab::Fm,
                OnlineTab::Artists,
                OnlineTab::Albums,
                OnlineTab::Cloud,
                OnlineTab::Purchased,
                OnlineTab::FreeListen,
                OnlineTab::Brush,
            ]
        );
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert_eq!(state.online.tab, OnlineTab::Ranks, "Tab wraps");
        handle_key(&mut state, key(KeyCode::BackTab), &keymap);
        assert_eq!(state.online.tab, OnlineTab::Brush, "BackTab reverses");
    }

    #[test]
    fn online_refresh_maps_each_section_to_its_loader() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        for (tab, expected) in [
            (OnlineTab::Ranks, "ranks"),
            (OnlineTab::Playlists, "playlists"),
            (OnlineTab::Recommend, "recommend-playlists"),
            (OnlineTab::Daily, "daily"),
            (OnlineTab::Artists, "artists"),
            (OnlineTab::Albums, "albums"),
        ] {
            state.online.tab = tab;
            state.online.recommend_kind = RecommendKind::Playlists;
            let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
            let got = match actions.as_slice() {
                [Action::Provider(action)] => match action {
                    ProviderAction::LoadRanks => "ranks",
                    ProviderAction::LoadUserPlaylists => "playlists",
                    ProviderAction::LoadRecommendedPlaylists => "recommend-playlists",
                    ProviderAction::LoadDaily => "daily",
                    ProviderAction::LoadArtists => "artists",
                    ProviderAction::LoadAlbums => "albums",
                    other => panic!("unexpected refresh action {other:?}"),
                },
                other => panic!("unexpected actions {other:?}"),
            };
            assert_eq!(got, expected, "{tab:?}");
        }
        state.online.tab = OnlineTab::Recommend;
        state.online.recommend_kind = RecommendKind::Songs;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadRecommendedSongs)]
        ));

        state.online.tab = OnlineTab::Fm;
        state.online.fm.active = false;
        let actions = handle_key(&mut state, key(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::FmStart)]
        ));
    }

    #[test]
    fn online_recommend_subtab_and_open_actions_follow_the_selected_row() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Recommend;
        state.online.recommend_playlists = vec![mm_core::PlaylistDetail {
            id: "collection_1".to_string(),
            name: "推荐精选".to_string(),
            count: 10,
            ..mm_core::PlaylistDetail::default()
        }];
        state.online.recommend_songs = vec![
            mm_core::RemoteTrack {
                id: "s1".to_string(),
                title: "推荐一".to_string(),
                ..mm_core::RemoteTrack::default()
            },
            mm_core::RemoteTrack {
                id: "s2".to_string(),
                title: "推荐二".to_string(),
                ..mm_core::RemoteTrack::default()
            },
        ];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadPlaylist(id))] if id == "collection_1"
        ));

        handle_key(&mut state, key(KeyCode::Char('w')), &keymap);
        assert_eq!(state.online.recommend_kind, RecommendKind::Songs);
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::PlayRemoteQueue { tracks, start })] => {
                assert_eq!(tracks.len(), 2);
                assert_eq!(*start, 1);
            }
            other => panic!("expected queue play, got {other:?}"),
        }

        state.online.tab = OnlineTab::Artists;
        state.online.selection = 0;
        state.online.artists = vec![mm_core::ArtistSummary {
            id: "3520".to_string(),
            name: "周杰伦".to_string(),
            ..mm_core::ArtistSummary::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::OpenArtist(id))] if id == "3520"
        ));

        state.online.tab = OnlineTab::Albums;
        state.online.selection = 0;
        state.online.albums = vec![mm_core::AlbumSummary {
            id: "960399".to_string(),
            name: "魔杰座".to_string(),
            ..mm_core::AlbumSummary::default()
        }];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadAlbum(id))] if id == "960399"
        ));
    }

    #[test]
    fn online_detail_song_enter_plays_the_whole_context_queue_from_the_row() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        let mut detail = OnlineDetail::new(DetailKind::Playlist, "歌单", "2 首");
        detail.tracks = vec![
            mm_core::RemoteTrack {
                id: "a".to_string(),
                title: "A".to_string(),
                ..mm_core::RemoteTrack::default()
            },
            mm_core::RemoteTrack {
                id: "b".to_string(),
                title: "B".to_string(),
                ..mm_core::RemoteTrack::default()
            },
        ];
        detail.selection = 1;
        state.online.detail = Some(detail);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::PlayRemoteQueue { tracks, start })] => {
                assert_eq!(tracks.len(), 2);
                assert_eq!(*start, 1);
            }
            other => panic!("expected queue play, got {other:?}"),
        }
        let actions = handle_key(&mut state, key(KeyCode::Char('e')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::EnqueueTrack(track))] if track.id == "b"
        ));
    }

    #[test]
    fn artist_detail_tab_toggles_albums_and_enter_opens_the_selected_album() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        let mut detail = OnlineDetail::new(DetailKind::Artist, "周杰伦", "1904 首 · 49 专辑");
        detail.tracks = vec![mm_core::RemoteTrack {
            id: "t1".to_string(),
            title: "晴天".to_string(),
            ..mm_core::RemoteTrack::default()
        }];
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
        state.online.detail = Some(detail);
        handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert_eq!(
            state.online.detail.as_ref().map(|d| d.focus),
            Some(DetailFocus::Albums)
        );
        handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadAlbum(id))] if id == "a2"
        ));

        // Esc pops a previous artist detail when the album opened from one.
        let artist = OnlineDetail::new(DetailKind::Artist, "周杰伦", "hot");
        let album = OnlineDetail::new(DetailKind::Album, "魔杰座", "周杰伦");
        state.online.detail_stack.push(artist);
        state.online.detail = Some(album);
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert_eq!(
            state.online.detail.as_ref().map(|d| d.kind),
            Some(DetailKind::Artist)
        );
    }

    #[test]
    fn search_online_left_right_cycles_categories_and_reissues_the_query() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        state.search.category = SearchCategory::All;
        state.search.query = "周杰伦".to_string();
        let actions = handle_key(&mut state, key(KeyCode::Right), &keymap);
        assert_eq!(state.search.category, SearchCategory::Song);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::Search(query))] if query == "周杰伦"
        ));
        assert!(state.search.loading);
        let actions = handle_key(&mut state, key(KeyCode::Left), &keymap);
        assert_eq!(state.search.category, SearchCategory::All);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::Search(_))]
        ));
    }

    #[test]
    fn search_hit_enter_dispatches_by_type() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Search);
        state.search.tab = SearchTab::Online;
        state.search.online = vec![SearchHit::Album(mm_core::AlbumSummary {
            id: "960399".to_string(),
            name: "魔杰座".to_string(),
            ..mm_core::AlbumSummary::default()
        })];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::OpenAlbum(id))] if id == "960399"
        ));

        state.search.online = vec![SearchHit::Playlist(mm_core::PlaylistDetail {
            id: "collection_1".to_string(),
            ..mm_core::PlaylistDetail::default()
        })];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::OpenPlaylist(id))] if id == "collection_1"
        ));

        state.search.online = vec![SearchHit::Artist(mm_core::ArtistSummary {
            id: "3520".to_string(),
            ..mm_core::ArtistSummary::default()
        })];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::OpenArtist(id))] if id == "3520"
        ));

        state.search.online = vec![SearchHit::Mv(mm_core::MvSummary {
            id: "117613".to_string(),
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            ..mm_core::MvSummary::default()
        })];
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadMvDetail(id))] if id == "117613"
        ));
        assert!(state.online.mv.is_some());
    }

    #[test]
    fn online_heart_requires_login_and_toggles_optimistically_when_signed_in() {
        let keymap = Keymap::default();
        let track = mm_core::RemoteTrack {
            id: "32100650|h128|h320|||966846".to_string(),
            title: "晴天".to_string(),
            ..mm_core::RemoteTrack::default()
        };
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Daily;
        state.online.daily_songs = vec![track.clone()];
        let actions = handle_key(&mut state, key(KeyCode::Char('h')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(!state.online.is_liked(&track.id));
        assert!(
            state
                .toast
                .as_ref()
                .is_some_and(|(m, _)| m.contains("登录"))
        );

        let auth = mm_core::AuthMaterial::new(
            mm_core::Platform::Lite,
            42,
            "token",
            mm_core::DeviceIdentity::default(),
        );
        state.set_auth_material(auth);
        let actions = handle_key(&mut state, key(KeyCode::Char('h')), &keymap);
        assert!(state.online.is_liked(&track.id), "optimistic heart");
        assert!(state.online.is_like_pending(&track.id));
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::ToggleLike(t))] if t.id == track.id
        ));
        // A second press while pending must not launch another request.
        let actions = handle_key(&mut state, key(KeyCode::Char('h')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
    }

    #[test]
    fn fm_keys_start_next_trash_and_exit_without_touching_the_local_queue() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        state.navigate(Screen::Online);
        state.online.tab = OnlineTab::Fm;
        state.queue = vec![mm_core::Track::local("/tmp/a.flac")];
        let local_queue = state.queue.clone();
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::FmStart)]
        ));
        state.online.fm.active = true;
        state.online.fm.current = Some(mm_core::RemoteTrack {
            id: "fm-1".to_string(),
            title: "FM 曲".to_string(),
            ..mm_core::RemoteTrack::default()
        });
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::FmNext)]
        ));
        state.online.fm.loading = false;
        let actions = handle_key(&mut state, key(KeyCode::Char('x')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::FmTrash(track))] if track.id == "fm-1"
        ));
        let actions = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::FmExit)]
        ));
        assert_eq!(
            state.queue, local_queue,
            "FM keys never edit the local queue"
        );
    }

    #[test]
    fn comments_modal_keys_page_sort_reply_copy_and_close() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        let mut modal = CommentsModal::new("track", "晴天", "32100650");
        modal.loading = false;
        modal.total = 100;
        modal.has_more = true;
        modal.items = vec![
            mm_core::Comment {
                id: "c1".to_string(),
                user: "甲".to_string(),
                content: "第一条".to_string(),
                likes: 5,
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
        let actions = handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.online.comments.as_ref().map(|m| m.selection), Some(1));
        let actions = handle_key(&mut state, key(KeyCode::Char('n')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadComments {
                page: 2,
                sort: mm_core::CommentSort::Hot,
                ..
            })]
        ));
        let actions = handle_key(&mut state, key(KeyCode::Tab), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadComments {
                page: 1,
                sort: mm_core::CommentSort::Newest,
                ..
            })]
        ));
        // Reset to a selectable root comment and open replies.
        let modal = state.online.comments.as_mut().expect("modal");
        modal.items = vec![mm_core::Comment {
            id: "c1".to_string(),
            user: "甲".to_string(),
            content: "第一条".to_string(),
            replies: 2,
            special_id: "20505418".to_string(),
            ..mm_core::Comment::default()
        }];
        modal.selection = 0;
        modal.loading = false;
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadCommentReplies { page: 1, special_id, tid, .. })]
                if special_id == "20505418" && tid == "c1"
        ));
        assert!(
            state
                .online
                .comments
                .as_ref()
                .is_some_and(|m| m.floor.is_some())
        );
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(
            state
                .online
                .comments
                .as_ref()
                .is_some_and(|m| m.floor.is_none())
        );
        let modal = state.online.comments.as_mut().expect("modal");
        modal.floor = None;
        modal.items = vec![mm_core::Comment {
            id: "c1".to_string(),
            user: "甲".to_string(),
            content: "要复制的评论".to_string(),
            ..mm_core::Comment::default()
        }];
        modal.selection = 0;
        let actions = handle_key(&mut state, key(KeyCode::Char('c')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::CopyText(text))] if text.contains("要复制的评论")
        ));
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(state.online.comments.is_none());
    }

    #[test]
    fn mv_modal_keys_open_detail_copy_open_external_and_close() {
        let keymap = Keymap::default();
        let mut state = AppState::demo();
        let mut modal = MvModal::new("track", "晴天");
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
        let _ = handle_key(&mut state, key(KeyCode::Char('j')), &keymap);
        assert_eq!(state.online.mv.as_ref().map(|m| m.selection), Some(1));
        let actions = handle_key(&mut state, key(KeyCode::Enter), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::LoadMvDetail(id))] if id == "117614"
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('c')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::CopyText(url))]
                if url == "https://www.kugou.com/mv/117614.html"
        ));
        let actions = handle_key(&mut state, key(KeyCode::Char('o')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::OpenUrl(url))]
                if url == "https://www.kugou.com/mv/117614.html"
        ));
        let modal = state.online.mv.as_mut().expect("mv modal");
        modal.detail = Some(mm_core::MvDetail {
            id: "117614".to_string(),
            title: "七里香".to_string(),
            artist: "周杰伦".to_string(),
            ..mm_core::MvDetail::default()
        });
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(state.online.mv.as_ref().is_some_and(|m| m.detail.is_none()));
        let _ = handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(state.online.mv.is_none());
    }
}

#[cfg(test)]
mod v050_keymap_tests {
    use super::*;
    use crate::state::{AppState, LyricsSearchFocus, LyricsSearchModal, ResumeHint};
    use mm_core::Config;

    fn test_state() -> AppState {
        let mut state = AppState::with_config(None, &Config::default());
        state.now.track = Some(mm_core::Track {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            ..Default::default()
        });
        state.now.duration_ms = 269_000;
        state
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press_ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn lyrics_state() -> AppState {
        let mut state = test_state();
        state.navigate(Screen::Lyrics);
        let mut lyrics = mm_core::Lyrics::default();
        lyrics.lines.push(mm_core::LyricLine {
            start_ms: 0,
            end_ms: 4_000,
            text: "第一句".to_string(),
            translation: Some("line one".to_string()),
            romanization: Some("di yi ju".to_string()),
            ..Default::default()
        });
        lyrics.lines.push(mm_core::LyricLine {
            start_ms: 4_000,
            end_ms: 8_000,
            text: "第二句".to_string(),
            ..Default::default()
        });
        state.set_lyrics(lyrics);
        state.show_translation = true;
        state.show_romanization = true;
        state
    }

    #[test]
    fn lyrics_copy_line_and_all_follow_display_toggles() {
        let keymap = Keymap::default();
        let mut state = lyrics_state();
        let actions = handle_key(&mut state, press(KeyCode::Char('y')), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::CopyText(text))] => {
                assert_eq!(text, "第一句\nline one\ndi yi ju");
            }
            other => panic!("unexpected: {other:?}"),
        }
        let actions = handle_key(&mut state, press(KeyCode::Char('Y')), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::CopyText(text))] => {
                assert!(text.contains("第一句\nline one\ndi yi ju"));
                assert!(text.contains("第二句"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        // With toggles off only the main line text is copied.
        state.show_translation = false;
        state.show_romanization = false;
        let actions = handle_key(&mut state, press(KeyCode::Char('y')), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::CopyText(text))] => assert_eq!(text, "第一句"),
            other => panic!("unexpected: {other:?}"),
        }
        // `e` exports the visible lyrics.
        let actions = handle_key(&mut state, press(KeyCode::Char('e')), &keymap);
        assert!(
            matches!(actions.as_slice(), [Action::ExportLyrics]),
            "{actions:?}"
        );
    }

    #[test]
    fn lyrics_keys_nudge_and_reset_the_per_track_offset() {
        let keymap = Keymap::default();
        let mut state = lyrics_state();
        let actions = handle_key(&mut state, press(KeyCode::Char('.')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::LyricsTrackOffset {
                delta_ms: Some(100)
            }]
        ));
        let actions = handle_key(&mut state, press(KeyCode::Char(',')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::LyricsTrackOffset {
                delta_ms: Some(-100)
            }]
        ));
        let actions = handle_key(&mut state, press(KeyCode::Char('0')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::LyricsTrackOffset { delta_ms: None }]
        ));
    }

    #[test]
    fn lyrics_search_modal_edits_queries_searches_previews_and_applies() {
        let keymap = Keymap::default();
        let mut state = lyrics_state();
        state.lyrics_has_saved_choice = true;
        let actions = handle_key(&mut state, press(KeyCode::Char('s')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let modal = state.lyrics_search.as_ref().expect("modal open");
        assert_eq!(modal.title, "晴天");
        assert_eq!(modal.artist, "周杰伦");
        assert!(modal.has_saved_choice);
        assert_eq!(modal.track_duration_ms, 269_000);

        // Editing the title field.
        handle_key(&mut state, press(KeyCode::Backspace), &keymap);
        handle_key(&mut state, press(KeyCode::Char('天')), &keymap);
        {
            let m = state.lyrics_search.as_mut().unwrap();
            m.title = "晴天 live".to_string();
        }
        // Enter in a text field starts a search action.
        let actions = handle_key(&mut state, press(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::SearchLyrics { title, artist })] => {
                assert_eq!(title, "晴天 live");
                assert_eq!(artist, "周杰伦");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(state.lyrics_search.as_ref().unwrap().loading);
        // Simulate results arriving.
        let candidates = vec![
            mm_core::LyricSearchCandidate {
                id: "77".to_string(),
                accesskey: "ak".to_string(),
                title: "晴天".to_string(),
                artist: "周杰伦".to_string(),
                duration_ms: 270_000,
                format: "krc+lrc".to_string(),
            },
            mm_core::LyricSearchCandidate {
                id: "88".to_string(),
                accesskey: "bk".to_string(),
                title: "晴天 (Live)".to_string(),
                artist: "周杰伦".to_string(),
                duration_ms: 280_000,
                format: "krc+lrc".to_string(),
            },
        ];
        {
            let m = state.lyrics_search.as_mut().unwrap();
            m.loading = false;
            m.candidates = candidates;
            m.selected = 0;
        }
        // Tab twice moves Title -> Artist -> Candidates; entering the list
        // requests a preview of the highlighted candidate.
        let actions = handle_key(&mut state, press(KeyCode::Tab), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(
            state.lyrics_search.as_ref().unwrap().focus,
            LyricsSearchFocus::Artist
        );
        let actions = handle_key(&mut state, press(KeyCode::Tab), &keymap);
        match actions.as_slice() {
            [
                Action::Provider(ProviderAction::PreviewLyrics {
                    id,
                    accesskey,
                    format,
                }),
            ] => {
                assert_eq!(id, "77");
                assert_eq!(accesskey, "ak");
                assert_eq!(format, "krc+lrc");
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert_eq!(
            state.lyrics_search.as_ref().unwrap().focus,
            LyricsSearchFocus::Candidates
        );
        // Down selects the second candidate and previews it too.
        let actions = handle_key(&mut state, press(KeyCode::Down), &keymap);
        match actions.as_slice() {
            [Action::Provider(ProviderAction::PreviewLyrics { id, .. })] => assert_eq!(id, "88"),
            other => panic!("unexpected: {other:?}"),
        }
        // Enter applies the selected candidate and closes the modal.
        let actions = handle_key(&mut state, press(KeyCode::Enter), &keymap);
        match actions.as_slice() {
            [
                Action::Provider(ProviderAction::ApplyLyricChoice {
                    id,
                    accesskey,
                    format,
                    title,
                    artist,
                    duration_ms,
                    ..
                }),
            ] => {
                assert_eq!(id, "88");
                assert_eq!(accesskey, "bk");
                assert_eq!(format, "krc+lrc");
                assert_eq!(title, "晴天 (Live)");
                assert_eq!(artist, "周杰伦");
                assert_eq!(*duration_ms, 280_000);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(state.lyrics_search.is_none());
    }

    #[test]
    fn lyrics_search_ctrl_r_restores_auto_and_esc_closes() {
        let keymap = Keymap::default();
        let mut state = lyrics_state();
        state.lyrics_search = Some(LyricsSearchModal::for_track("a", "b", true));
        let actions = handle_key(&mut state, press_ctrl(KeyCode::Char('r')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::RestoreAutoLyrics)]
        ));
        assert!(state.lyrics_search.is_none());
        state.lyrics_search = Some(LyricsSearchModal::for_track("a", "b", true));
        let actions = handle_key(&mut state, press(KeyCode::Esc), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(state.lyrics_search.is_none());
    }

    #[test]
    fn detail_pages_offer_continue_playback_with_shift_c() {
        let keymap = Keymap::default();
        let hint = ResumeHint {
            context_key: "k".to_string(),
            display_name: "专辑".to_string(),
            track_key: "t".to_string(),
            track_index: 0,
            position_ms: 12_000,
            track_title: "晴天".to_string(),
            missing_track: false,
        };
        let mut state = test_state();
        state.navigate(Screen::Online);
        state.online.detail = Some(crate::state::OnlineDetail::new(
            crate::state::DetailKind::Album,
            "专辑",
            "周杰伦",
        ));
        // FIX-14: even without a hint the keymap forwards ResumeBucket; the app
        // decides whether the current page has a usable bucket.
        let actions = handle_key(&mut state, press(KeyCode::Char('C')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::ResumeBucket)]
        ));
        state.resume_hint = Some(hint);
        let actions = handle_key(&mut state, press(KeyCode::Char('C')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::ResumeBucket)]
        ));
        // Local playlist detail opens the same action.
        state.navigate(Screen::Playlists);
        state.library.playlist_open = Some(crate::state::PlaylistOpen {
            id: 1,
            name: "歌单".to_string(),
            tracks: Vec::new(),
            return_selection: 0,
        });
        let actions = handle_key(&mut state, press(KeyCode::Char('C')), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::Provider(ProviderAction::ResumeBucket)]
        ));
    }

    #[test]
    fn library_x_toggles_unsupported_filter_and_shift_x_opens_cleanup_dialog() {
        let keymap = Keymap::default();
        let mut state = AppState::default();
        state.navigate(Screen::Library);
        let mut ape = mm_core::Track::local("/music/old.ape");
        ape.format = Some("ape".into());
        state.library.tracks = vec![ape];
        let actions = handle_key(&mut state, press(KeyCode::Char('x')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert!(state.library.unsupported_only);
        assert_eq!(state.library.filtered().count(), 1);
        let actions = handle_key(&mut state, press(KeyCode::Char('X')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        let dialog = state.dialog.as_ref().expect("cleanup dialog");
        assert_eq!(dialog.kind, crate::state::DialogKind::RemoveUnsupported);
        assert!(dialog.message.contains("1 首"));
    }
}
