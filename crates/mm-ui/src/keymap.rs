//! Keyboard handling: turns a terminal key event into view mutations plus
//! the small set of [Action]s that mm-app must execute.
//!
//! The mapping is context sensitive: a modal dialog owns every key, a text
//! field captures printable characters, and the active screen decides what
//! j/k/Enter mean. Global transport keys stay available everywhere else and
//! can be rebound from the [keys] section of config.toml.

use std::collections::BTreeMap;

use mm_core::{PlayerCommand, TrackId};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::action::{
    Action, LibraryAction, LoginAction, ProviderAction, SettingsEdit, SettingsKey,
};
use crate::state::{
    AccountField, AccountTab, AccountView, AppState, DialogKind, EqTab, LibraryTab, LibraryView,
    OnlineTab, Screen, SearchTab, SettingsSection, TextEdit, clamp_index, now_ms, scroll_window,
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
    ("favorite", "f"),
    ("search", "/"),
    ("lyrics", "l"),
    ("eq", "e"),
    ("help", "?"),
    ("quit", "q"),
    ("rescan", "R"),
];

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
    pub fn matches(&self, event: &KeyEvent) -> bool {
        if self.code != event.code {
            let same_char = match (self.code, event.code) {
                (KeyCode::Char(a), KeyCode::Char(b)) => a.eq_ignore_ascii_case(&b),
                _ => false,
            };
            if !same_char {
                return false;
            }
        }
        let want = self.modifiers;
        let got = event.modifiers;
        let ignore_shift = matches!(self.code, KeyCode::Char(_));
        let want = if ignore_shift {
            want - KeyModifiers::SHIFT
        } else {
            want
        };
        let got = if ignore_shift {
            got - KeyModifiers::SHIFT
        } else {
            got
        };
        want == got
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
    pub fn action_for(&self, event: &KeyEvent) -> Option<&str> {
        self.bindings
            .iter()
            .find(|(_, chord)| chord.matches(event))
            .map(|(action, _)| action.as_str())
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

/// True when the active screen claims this key, so global bindings must not
/// steal it (for example r is repeat globally but reload in the library).
fn screen_owns(screen: Screen, key: &KeyEvent) -> bool {
    let ch = match key.code {
        KeyCode::Char(c) => Some(c.to_ascii_lowercase()),
        _ => None,
    };
    let digit = matches!(key.code, KeyCode::Char('1'..='9'));
    let enter = matches!(key.code, KeyCode::Enter);
    let esc = matches!(key.code, KeyCode::Esc);
    let arrows = matches!(
        key.code,
        KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down
    );
    let tab = matches!(key.code, KeyCode::Tab | KeyCode::BackTab);
    let fn_key = matches!(key.code, KeyCode::F(2..=5));
    match screen {
        Screen::Library => {
            digit
                || enter
                || arrows
                || esc
                || tab
                || matches!(
                    ch,
                    Some('j' | 'k' | 'g' | 'a' | 'o' | 'z' | 'n' | 'p' | 'y' | 'r' | 'h' | 'l')
                )
        }
        Screen::Queue => enter || arrows || esc || matches!(ch, Some('j' | 'k' | 'g' | 'd' | 'c')),
        Screen::Eq => {
            fn_key
                || digit
                || tab
                || esc
                || enter
                || arrows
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
                            | 'i'
                            | 'v'
                            | 'r'
                            | ' '
                    )
                )
        }
        Screen::Settings => {
            digit
                || tab
                || esc
                || enter
                || arrows
                || matches!(ch, Some('j' | 'k' | 'h' | 'l' | 's' | 'r'))
        }
        Screen::Online => {
            digit
                || tab
                || esc
                || enter
                || arrows
                || matches!(ch, Some('j' | 'k' | 's' | 'n' | 'r'))
        }
        Screen::Account => {
            digit
                || tab
                || esc
                || enter
                || arrows
                || matches!(key.code, KeyCode::Backspace)
                || matches!(ch, Some('j' | 'k' | 'i' | 'r' | 'l' | 'a'))
        }
        Screen::Search => {
            digit || tab || esc || enter || arrows || matches!(ch, Some('j' | 'k' | 'n' | 'i'))
        }
        Screen::Lyrics => enter || arrows || esc || matches!(ch, Some('j' | 'k' | 't')),
        Screen::Player => arrows || matches!(ch, Some('c')),
        Screen::Home => enter || arrows || esc || tab || digit,
        Screen::Help | Screen::Scan => esc || enter,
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
    let editing = state.search.editing
        || state.online.editing
        || state.settings.is_editing()
        || (state.screen == Screen::Account && state.account.editing != AccountField::None);
    if !editing
        && !screen_owns(state.screen, &key)
        && let Some(action) = keymap.action_for(&key)
        && let Some(result) = global_action(state, action)
    {
        return result;
    }
    if state.search.editing {
        return search_text_key(state, key);
    }
    if state.online.editing {
        return online_text_key(state, key);
    }
    if state.settings.is_editing() {
        return settings_text_key(state, key);
    }
    if state.screen == Screen::Account && state.account.editing != AccountField::None {
        return account_text_key(state, key);
    }
    let actions = match state.screen {
        Screen::Home => home_key(state, key),
        Screen::Library => library_key(state, key),
        Screen::Search => search_key(state, key),
        Screen::Queue => queue_key(state, key),
        Screen::Player => player_key(state, key),
        Screen::Lyrics => lyrics_key(state, key),
        Screen::Eq => eq_key(state, key),
        Screen::Online => online_key(state, key),
        Screen::Account => account_key(state, key),
        Screen::Settings => settings_key(state, key),
        Screen::Help | Screen::Scan => {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
                state.back();
            }
            vec![Action::None]
        }
    };
    if matches!(actions.as_slice(), [Action::None])
        && !screen_owns(state.screen, &key)
        && matches!(
            key.code,
            KeyCode::Char('1'..='9') | KeyCode::Tab | KeyCode::BackTab
        )
    {
        return handle_global_navigation(state, key);
    }
    if matches!(actions.as_slice(), [Action::None])
        && state.screen != Screen::Account
        && !editing
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
        && matches!(key.code, KeyCode::Char('U'))
    {
        state.navigate(Screen::Account);
        return vec![Action::None];
    }
    actions
}

fn global_action(state: &mut AppState, action: &str) -> Option<Vec<Action>> {
    let result = match action {
        "playPause" => vec![Action::Player(PlayerCommand::Toggle)],
        "next" => vec![Action::Player(PlayerCommand::Next)],
        "prev" => vec![Action::Player(PlayerCommand::Prev)],
        "volumeUp" => vec![Action::Player(PlayerCommand::SetVolume(
            (state.now.volume + 0.05).min(1.0),
        ))],
        "volumeDown" => vec![Action::Player(PlayerCommand::SetVolume(
            (state.now.volume - 0.05).max(0.0),
        ))],
        "mute" => vec![Action::Player(PlayerCommand::SetMuted(!state.now.muted))],
        "shuffle" => {
            state.shuffle = !state.shuffle;
            vec![Action::Player(PlayerCommand::SetShuffle(state.shuffle))]
        }
        "repeat" => {
            state.repeat = state.repeat.next();
            vec![Action::Player(PlayerCommand::SetRepeat(state.repeat))]
        }
        "favorite" => {
            let track = state.selected_track()?;
            vec![Action::Library(LibraryAction::ToggleFavorite(track.id))]
        }
        "search" => {
            state.navigate(Screen::Search);
            state.search.editing = true;
            vec![Action::None]
        }
        "lyrics" => {
            state.navigate(Screen::Lyrics);
            vec![Action::None]
        }
        "eq" => {
            state.navigate(Screen::Eq);
            vec![Action::None]
        }
        "help" => {
            state.toggle_help();
            vec![Action::None]
        }
        "quit" => {
            state.open_dialog(crate::state::DialogState::quit());
            vec![Action::None]
        }
        "rescan" => {
            state.open_dialog(crate::state::DialogState::rescan());
            vec![Action::None]
        }
        _ => return None,
    };
    Some(result)
}

fn dialog_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let Some(mut dialog) = state.dialog.take() else {
        return vec![Action::None];
    };
    let mut close = false;
    let mut confirm = false;
    let mut edited = false;
    if let Some(input) = dialog.input.as_mut() {
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.push(c);
                edited = true;
            }
            KeyCode::Backspace => {
                input.backspace();
                edited = true;
            }
            KeyCode::Delete => {
                input.delete();
                edited = true;
            }
            KeyCode::Left => {
                input.left();
                edited = true;
            }
            KeyCode::Right => {
                input.right();
                edited = true;
            }
            KeyCode::Home => {
                input.cursor = 0;
                edited = true;
            }
            KeyCode::End => {
                input.cursor = input.buffer.chars().count();
                edited = true;
            }
            _ => {}
        }
    }
    if !edited {
        match key.code {
            KeyCode::Esc => close = true,
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => dialog.focus_next(),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => dialog.focus_prev(),
            KeyCode::Enter => confirm = true,
            _ => {}
        }
    }
    if confirm {
        return confirm_dialog(state, dialog);
    }
    if !close {
        state.dialog = Some(dialog);
    }
    vec![Action::None]
}

fn confirm_dialog(state: &mut AppState, dialog: crate::state::DialogState) -> Vec<Action> {
    if !dialog.is_confirm() && dialog.button_count() > 1 {
        state.dialog = Some(dialog);
        return vec![Action::None];
    }
    let input = dialog
        .input
        .as_ref()
        .map(|edit| edit.buffer.clone())
        .unwrap_or_default();
    match dialog.kind {
        DialogKind::Quit => {
            state.should_quit = true;
            vec![Action::Quit]
        }
        DialogKind::ClearQueue => vec![Action::Player(PlayerCommand::ClearQueue)],
        DialogKind::DeletePlaylist(id) => vec![Action::Library(LibraryAction::DeletePlaylist(id))],
        DialogKind::RemoveTrack(id) => {
            let playlist = state
                .library
                .playlists
                .first()
                .map(|playlist| playlist.id)
                .unwrap_or(0);
            vec![Action::Library(LibraryAction::RemoveFromPlaylist {
                track: TrackId(id),
                playlist,
            })]
        }
        DialogKind::Rescan => vec![Action::Rescan],
        DialogKind::ImportBackup => {
            if input.trim().is_empty() {
                state.set_toast("请输入备份文件路径");
                vec![Action::None]
            } else {
                vec![Action::Library(LibraryAction::ImportBackup(
                    input.trim().into(),
                ))]
            }
        }
        DialogKind::ShareCode => {
            if input.is_empty() {
                state.close_dialog();
                vec![Action::None]
            } else {
                vec![Action::ImportShareCode(input)]
            }
        }
        DialogKind::CreatePlaylist => {
            if input.trim().is_empty() {
                state.set_toast("播放列表名称不能为空");
                vec![Action::None]
            } else {
                vec![Action::Library(LibraryAction::CreatePlaylist(
                    input.trim().to_string(),
                ))]
            }
        }
        DialogKind::SaveCustomPreset => {
            if input.trim().is_empty() {
                state.set_toast("预设名称不能为空");
                vec![Action::None]
            } else {
                vec![Action::SaveCustomPreset(input.trim().to_string())]
            }
        }
        DialogKind::RenameCustomPreset => {
            if input.trim().is_empty() {
                state.set_toast("预设名称不能为空");
                vec![Action::None]
            } else {
                vec![Action::RenameCustomPreset(input.trim().to_string())]
            }
        }
        DialogKind::Error | DialogKind::Info => vec![Action::None],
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

fn online_text_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Esc => {
            state.online.editing = false;
            vec![Action::None]
        }
        KeyCode::Enter => {
            state.online.editing = false;
            let query = state.online.query.trim().to_string();
            if query.is_empty() {
                return vec![Action::None];
            }
            state.online.loading = true;
            vec![Action::Provider(ProviderAction::Search(query))]
        }
        KeyCode::Backspace => {
            state.online.query.pop();
            vec![Action::None]
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.online.query.push(c);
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
        _ => Action::Settings(edit),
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
        KeyCode::Char(digit @ '1'..='9') => screen_switch_key(state, digit as u8 - b'0'),
        KeyCode::Char('j') | KeyCode::Down => {
            state.home.selection = clamp_index(state.home.selection + 1, rows);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.home.selection = state.home.selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => {
            let track = state.home.recent.get(state.home.selection).cloned();
            match track {
                Some(track) => vec![Action::Player(PlayerCommand::Load(track))],
                None => vec![Action::None],
            }
        }
        KeyCode::Tab => {
            state.navigate(Screen::Home.next());
            vec![Action::None]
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

fn library_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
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
            let track = state.selected_track();
            match track {
                Some(track) => vec![
                    Action::Player(PlayerCommand::PlayQueue {
                        tracks: vec![track.clone()],
                        start: 0,
                    }),
                    Action::Player(PlayerCommand::Play),
                ],
                None => vec![Action::None],
            }
        }
        KeyCode::Char('a') => match state.selected_track() {
            Some(track) => vec![Action::Player(PlayerCommand::Enqueue(vec![track]))],
            None => vec![Action::None],
        },
        KeyCode::Char('A') => match state.selected_track() {
            Some(track) => vec![Action::Player(PlayerCommand::InsertAt {
                index: 1,
                tracks: vec![track],
            })],
            None => vec![Action::None],
        },
        KeyCode::Char('o') => {
            state.library.next_sort();
            vec![Action::None]
        }
        KeyCode::Char('z') => match state.selected_track() {
            Some(track) => {
                let stars = (track.rating + 1) % 6;
                vec![Action::Library(LibraryAction::SetRating {
                    track: track.id,
                    stars,
                })]
            }
            None => vec![Action::None],
        },
        KeyCode::Char('n') => {
            let mut dialog = crate::state::DialogState::new(
                DialogKind::CreatePlaylist,
                "新建播放列表",
                "输入名称后回车创建。",
                vec!["取消".to_string(), "创建".to_string()],
            );
            dialog.input = Some(TextEdit::new(None, "名称", ""));
            state.open_dialog(dialog);
            vec![Action::None]
        }
        KeyCode::Char('p') => match (state.selected_track(), state.library.playlists.first()) {
            (Some(track), Some(playlist)) => {
                let id = playlist.id;
                vec![Action::Library(LibraryAction::AddToPlaylist {
                    track: track.id,
                    playlist: id,
                })]
            }
            _ => {
                state.set_toast("还没有播放列表 · 按 n 新建");
                vec![Action::None]
            }
        },
        KeyCode::Char('y') => vec![Action::Library(LibraryAction::ExportBackup)],
        KeyCode::Char('r') => vec![Action::Library(LibraryAction::LoadPlaylists)],
        KeyCode::Char('1'..='7') => {
            if let KeyCode::Char(digit) = key.code
                && let Some(index) = digit.to_digit(10)
            {
                let index = index as usize - 1;
                if let Some(tab) = LibraryTab::ALL.get(index) {
                    state.library.tab = *tab;
                    state.library.selection = 0;
                    state.library.offset = 0;
                }
            }
            vec![Action::None]
        }
        KeyCode::Char('h') => {
            state.library.tab = state.library.tab.prev();
            vec![Action::None]
        }
        KeyCode::Char('l') => {
            state.library.tab = state.library.tab.next();
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.navigate(Screen::Library.next());
            vec![Action::None]
        }
        KeyCode::Left | KeyCode::Esc => {
            if state.library.tab == LibraryTab::Tracks {
                state.back();
            } else {
                state.library.tab = LibraryTab::Tracks;
            }
            vec![Action::None]
        }
        KeyCode::Right => {
            state.library.tab = state.library.tab.next();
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
            vec![Action::None]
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
                let track = state.search.results.get(state.search.selection).cloned();
                match track {
                    Some(track) => vec![Action::Player(PlayerCommand::PlayQueue {
                        tracks: vec![track],
                        start: 0,
                    })],
                    None => vec![Action::None],
                }
            }
            SearchTab::Online => {
                let track = state.search.online.get(state.search.selection).cloned();
                match track {
                    Some(track) => vec![Action::Provider(ProviderAction::PlayTrack(track))],
                    None => vec![Action::None],
                }
            }
        },
        KeyCode::Char('n') => vec![Action::Provider(ProviderAction::NextPage)],
        KeyCode::Esc => {
            state.search.editing = false;
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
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
        KeyCode::Char('d') => vec![Action::Player(PlayerCommand::RemoveAt(
            state.queue_selection,
        ))],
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
        KeyCode::Char('l') => {
            state.navigate(Screen::Lyrics);
            vec![Action::None]
        }
        KeyCode::Char('c') => {
            state.navigate(Screen::Queue);
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn lyrics_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let len = state.lyrics.lines.len();
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => {
            state.lyrics_selection = clamp_index(state.lyrics_selection + 1, len);
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.lyrics_selection = state.lyrics_selection.saturating_sub(1);
            vec![Action::None]
        }
        KeyCode::Enter => {
            let line = state.lyrics.lines.get(state.lyrics_selection);
            match line {
                Some(line) => vec![Action::Player(PlayerCommand::Seek(
                    std::time::Duration::from_millis(line.start_ms),
                ))],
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
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn eq_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
        KeyCode::Char('1'..='3') => {
            if let KeyCode::Char(digit) = key.code
                && let Some(tab) = digit.to_digit(10).and_then(|d| EqTab::from_digit(d as u8))
            {
                state.eq.tab = tab;
            }
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.eq.tab = match state.eq.tab {
                EqTab::Bands => EqTab::Effects,
                EqTab::Effects => EqTab::Advanced,
                EqTab::Advanced => EqTab::Bands,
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
                state.eq.message = Some(format!("已删除自定义预设：{name}"));
                vec![Action::DeleteCustomPreset(id)]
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
        _ => match state.eq.tab {
            EqTab::Bands => eq_bands_key(state, key),
            EqTab::Effects => eq_effects_key(state, key),
            EqTab::Advanced => eq_advanced_key(state, key),
        },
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
        KeyCode::Char(' ') => {
            state.eq.toggle_bypass();
            vec![Action::Player(PlayerCommand::SetEqEnabled(
                state.eq.settings.enabled,
            ))]
        }
        KeyCode::Char('b') => {
            state.eq.toggle_bypass();
            vec![Action::Player(PlayerCommand::SetEqEnabled(
                state.eq.settings.enabled,
            ))]
        }
        KeyCode::Char('c') => {
            state.eq.cycle_editing_channel();
            vec![Action::None]
        }
        KeyCode::Char('m') => {
            state.eq.cycle_channel_mode();
            vec![state.eq_action()]
        }
        KeyCode::Char('s') => vec![Action::ExportShareCode],
        KeyCode::Char('i') => {
            state.open_dialog(crate::state::DialogState::share_code(true));
            vec![Action::None]
        }
        KeyCode::Char('v') => vec![Action::Player(PlayerCommand::CaptureReference)],
        KeyCode::Char('M') => vec![Action::Player(PlayerCommand::MatchReference)],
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
        KeyCode::Char(' ') => {
            state.eq.settings.effects_enabled = !state.eq.settings.effects_enabled;
            vec![state.eq_action()]
        }
        KeyCode::Char('r') => {
            state.eq.reset_effects();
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
        KeyCode::Char(' ') | KeyCode::Enter => match state.eq.activate_advanced() {
            Some(action) => vec![action],
            None => vec![state.eq_action()],
        },
        KeyCode::Char('s') => vec![Action::ExportShareCode],
        KeyCode::Char('i') => {
            state.open_dialog(crate::state::DialogState::share_code(true));
            vec![Action::None]
        }
        KeyCode::Char('r') => {
            state.eq.settings = mm_core::EqSettings::default();
            vec![state.eq_action()]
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
        AccountTab::Phone => account_phone_key(state, key),
        AccountTab::Info => account_info_key(state, key),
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
        KeyCode::Char('i') | KeyCode::Enter => {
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
        KeyCode::Char('l') => {
            if state.account.is_logged_in() {
                vec![Action::Login(LoginAction::Logout)]
            } else {
                vec![Action::None]
            }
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
            if state.account.is_logged_in() {
                vec![Action::Login(LoginAction::Logout)]
            } else {
                vec![Action::None]
            }
        }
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
        KeyCode::Char('l') => {
            if state.account.is_logged_in() {
                vec![Action::Login(LoginAction::Logout)]
            } else {
                vec![Action::None]
            }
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
        KeyCode::Char('1'..='4') => {
            if let KeyCode::Char(digit) = key.code
                && let Some(index) = digit.to_digit(10)
                && let Some(tab) = OnlineTab::ALL.get(index as usize - 1)
            {
                state.online.tab = *tab;
                state.online.selection = 0;
                state.online.offset = 0;
            }
            vec![Action::None]
        }
        KeyCode::Tab => {
            state.online.tab = state.online.tab.next();
            state.online.selection = 0;
            vec![Action::None]
        }
        KeyCode::Char('s') | KeyCode::Char('/') => {
            state.online.editing = true;
            vec![Action::None]
        }
        KeyCode::Char('n') => vec![Action::Provider(ProviderAction::NextPage)],
        KeyCode::Enter => online_open(state),
        KeyCode::Char('r') => vec![Action::Provider(match state.online.tab {
            OnlineTab::Ranks => ProviderAction::LoadRanks,
            OnlineTab::Playlists => ProviderAction::LoadRanks,
            OnlineTab::Albums => ProviderAction::LoadRanks,
            OnlineTab::Account => ProviderAction::LoadRanks,
        })],
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn online_open(state: &mut AppState) -> Vec<Action> {
    match state.online.tab {
        OnlineTab::Ranks => {
            let rank = state.online.ranks.get(state.online.selection).cloned();
            match rank {
                Some(rank) => vec![Action::Provider(ProviderAction::LoadPlaylist(rank.id))],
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
    let (len, selection) = match &state.online.detail {
        Some(detail) => (detail.tracks.len(), detail.selection),
        None => return vec![Action::None],
    };
    match key.code {
        KeyCode::Esc => {
            state.online.detail = None;
            vec![Action::None]
        }
        KeyCode::Char('j') | KeyCode::Down => {
            if let Some(detail) = state.online.detail.as_mut() {
                detail.selection = clamp_index(selection + 1, len);
            }
            vec![Action::None]
        }
        KeyCode::Char('k') | KeyCode::Up => {
            if let Some(detail) = state.online.detail.as_mut() {
                detail.selection = selection.saturating_sub(1);
            }
            vec![Action::None]
        }
        KeyCode::Enter => {
            let track = state
                .online
                .detail
                .as_ref()
                .and_then(|detail| detail.selected().cloned());
            match track {
                Some(track) => vec![Action::Provider(ProviderAction::PlayTrack(track))],
                None => vec![Action::None],
            }
        }
        _ => vec![Action::None],
    }
}

fn settings_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    match key.code {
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
        KeyCode::Enter => {
            if let Some(item) = state.settings.current() {
                if matches!(item.kind, crate::state::SettingKind::Action) {
                    return vec![Action::Rescan];
                }
                if matches!(item.kind, crate::state::SettingKind::Text) {
                    state.settings.begin_edit();
                    return vec![Action::None];
                }
            }
            match state.settings.cycle_value(1) {
                Some(edit) => vec![settings_action(state, edit)],
                None => vec![Action::None],
            }
        }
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
        KeyCode::Char('1'..='8') => {
            if let KeyCode::Char(digit) = key.code
                && let Some(index) = digit.to_digit(10)
                && let Some(section) = SettingsSection::ALL.get(index as usize - 1)
            {
                state.settings.section = *section;
                state.settings.row = 0;
                state.settings.rebuild(&state.config, &state.config.keys);
            }
            vec![Action::None]
        }
        KeyCode::Char('s') => vec![Action::Settings(SettingsEdit::Save)],
        KeyCode::Char('r') => vec![Action::Settings(SettingsEdit::Reset)],
        KeyCode::Esc => {
            state.back();
            vec![Action::None]
        }
        _ => vec![Action::None],
    }
}

fn screen_switch_key(state: &mut AppState, digit: u8) -> Vec<Action> {
    match Screen::from_digit(digit) {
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
        KeyCode::Tab => {
            state.navigate(state.screen.next());
            vec![Action::None]
        }
        KeyCode::BackTab => {
            state.navigate(state.screen.prev());
            vec![Action::None]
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
    fn seven_opens_eq_screen_digit_shortcut() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('7')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.screen, Screen::Eq);
    }

    #[test]
    fn a_opens_account_screen() {
        let keymap = Keymap::default();
        let mut state = state();
        let actions = handle_key(&mut state, key(KeyCode::Char('U')), &keymap);
        assert!(matches!(actions.as_slice(), [Action::None]));
        assert_eq!(state.screen, Screen::Account);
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
        handle_key(&mut state, key(KeyCode::Char('/')), &keymap);
        assert_eq!(state.screen, Screen::Search);
        assert!(state.search.editing);
        handle_key(&mut state, key(KeyCode::Char('晴')), &keymap);
        assert!(state.search.query.contains('晴'));
        handle_key(&mut state, key(KeyCode::Esc), &keymap);
        assert!(!state.search.editing);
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
        assert!(matches!(
            actions.as_slice(),
            [Action::Player(PlayerCommand::RemoveAt(1))]
        ));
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
    fn library_tab_switching_by_digit() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('3')), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Artists);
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
            [Action::Library(LibraryAction::ToggleFavorite(found))] if *found == id
        ));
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
    fn f4_deletes_the_focused_custom_preset() {
        let keymap = Keymap::default();
        let mut state = eq_state_with_custom();
        let actions = handle_key(&mut state, key(KeyCode::F(4)), &keymap);
        assert!(matches!(
            actions.as_slice(),
            [Action::DeleteCustomPreset(id)] if id == "custom:one"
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
    fn library_favorites_and_history_digits_select_the_tabs() {
        let keymap = Keymap::default();
        let mut state = state();
        state.navigate(Screen::Library);
        handle_key(&mut state, key(KeyCode::Char('6')), &keymap);
        assert_eq!(state.library.tab, LibraryTab::Favorites);
        handle_key(&mut state, key(KeyCode::Char('7')), &keymap);
        assert_eq!(state.library.tab, LibraryTab::History);
    }
}
