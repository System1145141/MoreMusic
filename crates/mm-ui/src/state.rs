//! All view state owned by the TUI thread.
//!
//! Nothing here performs I/O: mm-app fills these structures from the database,
//! the player thread and the provider, then calls crate::render and
//! crate::handle_key.

use std::collections::HashSet;
use std::path::PathBuf;

use mm_core::eq::{GAIN_MAX, GAIN_MIN, GAIN_STEP, Q_MAX, Q_MIN, Q_STEP};
use mm_core::presets::preset_by_key;
use mm_core::{
    AlbumSummary, AppPaths, ArtistSummary, AuthMaterial, BUILTIN_PRESETS, CategorySearchPage,
    ChannelMode, Comment, CommentSort, Config, DcFilterSettings, DitherSettings, DynamicEqSettings,
    EFFECT_DEFS, EQ_BAND_COUNT, EQ_FREQUENCIES, EffectsSettings, EqSettings, LyricLine, LyricWord,
    Lyrics, MvDetail, MvSummary, NowPlaying, PlaybackState, PlayerCommand, PlayerEvent, Playlist,
    PlaylistDetail, ProviderAccount, RankList, RemoteTrack, RepeatMode, ScriptVariant,
    SearchCategory, SearchHit, SortKey, SpectrumFrame, Track, TrackId, TrackTarget,
    TruePeakSettings,
};
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;

use crate::action::{
    Action, EditCover, EditLyrics, LibraryAction, LoginAction, SettingsEdit, SettingsKey,
    TagEditSubmission,
};
use crate::mouse::MouseRuntime;
use crate::theme::{THEME_KEYS, Theme};
use crate::widgets::cover::CoverState;

/// How long a toast stays visible, in ticks (250 ms/tick => about 3 s).
pub const TOAST_TICKS: u64 = 12;

/// A screen the UI can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Screen {
    /// Landing page with recent tracks and quick actions.
    #[default]
    Home,
    /// The music library (tabs + detail pane).
    Library,
    /// Favourite tracks.
    Favorites,
    /// Recently played tracks.
    History,
    /// Saved playlists.
    Playlists,
    /// Local + online search.
    Search,
    /// The play queue.
    Queue,
    /// Big cover, spectrum and the karaoke line.
    Player,
    /// Synced lyrics.
    Lyrics,
    /// The 31-band equalizer.
    Eq,
    /// Online music: ranks, playlists, albums, account.
    Online,
    /// Merged now-playing page: square cover, lyrics and spectrum.
    NowPlaying,
    /// Concept-version account: QR login, phone login and profile.
    Account,
    /// Settings sections.
    Settings,
    /// Key binding reference (overlay).
    Help,
}

impl Screen {
    /// The nine digit destinations, in sidebar/digit order.
    pub const ALL: [Screen; 9] = [
        Screen::Home,
        Screen::Online,
        Screen::Favorites,
        Screen::Library,
        Screen::History,
        Screen::Playlists,
        Screen::Queue,
        Screen::Eq,
        Screen::Settings,
    ];

    /// Stable key used by config/session files.
    pub const fn key(self) -> &'static str {
        match self {
            Screen::Home => "home",
            Screen::Library => "library",
            Screen::Favorites => "favorites",
            Screen::History => "history",
            Screen::Playlists => "playlists",
            Screen::Search => "search",
            Screen::Queue => "queue",
            Screen::Player | Screen::Lyrics | Screen::NowPlaying => "nowplaying",
            Screen::Eq => "eq",
            Screen::Online => "online",
            Screen::Account => "account",
            Screen::Settings => "settings",
            Screen::Help => "help",
        }
    }

    /// Chinese title shown in the sidebar and panel borders.
    pub const fn title(self) -> &'static str {
        match self {
            Screen::Home => "推荐",
            Screen::Library => "本地音乐",
            Screen::Favorites => "我最喜爱",
            Screen::History => "播放历史",
            Screen::Playlists => "自建歌单",
            Screen::Search => "搜索",
            Screen::Queue => "播放队列",
            Screen::Player | Screen::Lyrics | Screen::NowPlaying => "正在播放",
            Screen::Eq => "均衡器",
            Screen::Online => "探索发现",
            Screen::Account => "账号",
            Screen::Settings => "设置",
            Screen::Help => "帮助",
        }
    }

    /// One-cell glyph for the sidebar.
    pub const fn icon(self) -> &'static str {
        match self {
            Screen::Home => "⌂",
            Screen::Library => "▤",
            Screen::Favorites => "♥",
            Screen::History => "◷",
            Screen::Playlists => "▦",
            Screen::Search => "⌕",
            Screen::Queue => "≡",
            Screen::Player | Screen::Lyrics | Screen::NowPlaying => "▶",
            Screen::Eq => "≋",
            Screen::Online => "☁",
            Screen::Account => "☺",
            Screen::Settings => "⚙",
            Screen::Help => "?",
        }
    }

    /// Digit shortcut (1..=9) for this screen, when it has one.
    pub fn digit(self) -> Option<u8> {
        Self::ALL
            .iter()
            .position(|s| *s == self)
            .map(|i| i as u8 + 1)
    }

    /// Screen for a digit shortcut.
    pub fn from_digit(d: u8) -> Option<Screen> {
        if (1..=9).contains(&d) {
            Some(Self::ALL[usize::from(d) - 1])
        } else {
            None
        }
    }

    /// Screen for a config key ("home", "eq", ...).
    pub fn from_key(key: &str) -> Option<Screen> {
        match key.trim().to_ascii_lowercase().as_str() {
            "home" => Some(Screen::Home),
            "library" => Some(Screen::Library),
            "search" => Some(Screen::Search),
            "queue" => Some(Screen::Queue),
            "favorites" => Some(Screen::Favorites),
            "history" => Some(Screen::History),
            "playlists" => Some(Screen::Playlists),
            "player" | "lyrics" | "nowplaying" | "now_playing" => Some(Screen::NowPlaying),
            "eq" => Some(Screen::Eq),
            "online" => Some(Screen::Online),
            "account" => Some(Screen::Account),
            "settings" => Some(Screen::Settings),
            "help" => Some(Screen::Help),
            _ => None,
        }
    }

    /// Overlays are drawn on top of the current screen and are not pushed.
    pub const fn is_overlay(self) -> bool {
        matches!(self, Screen::Help)
    }

    /// True for the six sidebar tools that open as floating windows.
    pub const fn is_tool(self) -> bool {
        matches!(
            self,
            Screen::Search
                | Screen::Queue
                | Screen::Eq
                | Screen::Settings
                | Screen::Account
                | Screen::Help
        )
    }

    /// Next screen in sidebar order (wraps).
    pub fn next(self) -> Screen {
        let list = Self::ALL;
        match list.iter().position(|s| *s == self) {
            Some(i) => list[(i + 1) % list.len()],
            None => Screen::Home,
        }
    }

    /// Previous screen in sidebar order (wraps).
    pub fn prev(self) -> Screen {
        let list = Self::ALL;
        match list.iter().position(|s| *s == self) {
            Some(0) => list[list.len() - 1],
            Some(i) => list[i - 1],
            None => Screen::Home,
        }
    }
}

/// Clamp a selection index into 0..len (0 when empty).
pub fn clamp_index(selection: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selection.min(len - 1) }
}

/// Keep a selection visible inside a window of "visible" rows starting at
/// "offset"; returns the (possibly unchanged) offset.
///
/// One row of context is kept above and below when there is room, so moving
/// the cursor never glues it to an edge.
pub fn scroll_window(offset: usize, selection: usize, visible: usize, len: usize) -> usize {
    if visible == 0 || len == 0 {
        return 0;
    }
    let max_offset = len.saturating_sub(visible);
    let mut offset = offset.min(max_offset);
    let context = if visible > 4 { 1 } else { 0 };
    if selection < offset + context {
        offset = selection.saturating_sub(context);
    } else if selection + context >= offset + visible {
        offset = (selection + context + 1).saturating_sub(visible);
    }
    offset.min(max_offset)
}

/// Sort indicator glyph for a column header.
pub fn sort_glyph(active: bool, desc: bool) -> &'static str {
    match (active, desc) {
        (true, false) => "▲",
        (true, true) => "▼",
        _ => " ",
    }
}

/// Rebuild the provider row for a streamed track so the keyboard/mouse paths can
/// resolve it through `ProviderAction::PlayTrack` from a shared table row.
pub fn remote_track_of(track: &Track) -> Option<RemoteTrack> {
    if track.source != mm_core::SourceKind::Remote {
        return None;
    }
    Some(RemoteTrack {
        id: track.remote_id.clone().filter(|id| !id.trim().is_empty())?,
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: track.album.clone(),
        duration_ms: track.duration_ms,
        cover_url: track.cover_url.clone(),
        ..RemoteTrack::default()
    })
}

/// Library tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryTab {
    /// Flat track list.
    #[default]
    Tracks,
    /// Grouped albums.
    Albums,
    /// Grouped artists.
    Artists,
    /// Saved playlists.
    Playlists,
    /// Folder tree.
    Folders,
    /// Favourite tracks (loaded by mm-app).
    Favorites,
    /// Recently played tracks, newest first (loaded by mm-app).
    History,
}

impl LibraryTab {
    /// All tabs in display order.
    pub const ALL: [LibraryTab; 7] = [
        LibraryTab::Tracks,
        LibraryTab::Albums,
        LibraryTab::Artists,
        LibraryTab::Playlists,
        LibraryTab::Folders,
        LibraryTab::Favorites,
        LibraryTab::History,
    ];

    /// Tabs shown inside the local-music section.
    pub const LOCAL: [LibraryTab; 4] = [
        LibraryTab::Tracks,
        LibraryTab::Albums,
        LibraryTab::Artists,
        LibraryTab::Folders,
    ];

    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            LibraryTab::Tracks => "曲目",
            LibraryTab::Albums => "专辑",
            LibraryTab::Artists => "艺术家",
            LibraryTab::Playlists => "播放列表",
            LibraryTab::Folders => "文件夹",
            LibraryTab::Favorites => "收藏",
            LibraryTab::History => "历史",
        }
    }

    /// Next tab (wraps).
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Previous tab (wraps).
    pub fn prev(self) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// One album row derived from the track list.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumRow {
    /// Album title.
    pub name: String,
    /// Album artist (or the first track artist when unknown).
    pub artist: String,
    /// Release year, when tagged.
    pub year: Option<i32>,
    /// Tracks in this album.
    pub track_count: usize,
    /// Total duration in milliseconds.
    pub duration_ms: u64,
}

/// One artist row derived from the track list.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistRow {
    /// Artist name.
    pub name: String,
    /// Distinct albums.
    pub album_count: usize,
    /// Tracks credited to the artist.
    pub track_count: usize,
}

/// One folder row derived from track paths.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderRow {
    /// Directory path.
    pub path: String,
    /// Tracks in that directory.
    pub track_count: usize,
}

/// One local playlist opened on the playlist screen: its tracks and where the
/// playlist list cursor was, so closing returns to the same row.
#[derive(Debug, Clone, Default)]
pub struct PlaylistOpen {
    /// Playlist id.
    pub id: i64,
    /// Playlist name (the panel title).
    pub name: String,
    /// Tracks in playlist order.
    pub tracks: Vec<Track>,
    /// Row index of the playlist in the list view.
    pub return_selection: usize,
}

/// The library screen's view state.
#[derive(Debug, Clone, Default)]
pub struct LibraryView {
    /// Tracks currently loaded (a view copy; sorting does not touch the DB).
    pub tracks: Vec<Track>,
    /// Selected row within the current tab.
    pub selection: usize,
    /// First visible row (kept consistent by scroll_window).
    pub offset: usize,
    /// Active sort key.
    pub sort: SortKey,
    /// Descending sort.
    pub sort_desc: bool,
    /// Case-insensitive filter text.
    pub filter: String,
    /// True while the filter prompt owns the keyboard.
    pub filtering: bool,
    /// Show only legacy rows whose format this build cannot decode (PART-07).
    pub unsupported_only: bool,
    /// Active tab.
    pub tab: LibraryTab,
    /// Last tab selected inside 本地音乐 (Tracks/Albums/Artists/Folders).
    pub local_tab: LibraryTab,
    /// Playlists (loaded by mm-app).
    pub playlists: Vec<Playlist>,
    /// A local playlist whose tracks are being browsed (set when Enter opens a
    /// playlist on the 播放列表 tab). `selection`/`offset` then index its tracks.
    pub playlist_open: Option<PlaylistOpen>,
    /// Favourite tracks from the local library (loaded by mm-app; feeds the
    /// home shelf).
    pub favorites: Vec<Track>,
    /// Tracks of the signed-in account's 「我喜欢」 playlist shown on the
    /// 我最喜爱 screen (loaded by mm-app, remote source).
    pub liked_tracks: Vec<Track>,
    /// True while the 「我喜欢」 playlist request is in flight.
    pub liked_loading: bool,
    /// Loading / failure hint shown when the 「我喜欢」 list has no rows.
    pub liked_message: Option<String>,
    /// Recently played tracks for the 历史 tab, newest first (loaded by mm-app).
    pub history: Vec<Track>,
}

/// Album credit shown in the 专辑 tab: `album_artist` when tagged, else `artist`.
fn album_credit(track: &Track) -> &str {
    if track.album_artist.is_empty() {
        track.artist.as_str()
    } else {
        track.album_artist.as_str()
    }
}

/// Artist credits a track contributes to: its `artist` and, when different,
/// its `album_artist` (the same rule the library's `artists` table uses).
fn track_artist_credits(track: &Track) -> impl Iterator<Item = &str> {
    let album_artist = (!track.album_artist.is_empty() && track.album_artist != track.artist)
        .then_some(track.album_artist.as_str());
    std::iter::once(track.artist.as_str()).chain(album_artist)
}

impl LibraryView {
    /// Does a track match the current filter?
    pub fn matches(track: &Track, filter: &str) -> bool {
        if filter.is_empty() {
            return true;
        }
        let needle = filter.to_lowercase();
        track.title.to_lowercase().contains(&needle)
            || track.artist.to_lowercase().contains(&needle)
            || track.album.to_lowercase().contains(&needle)
            || track.album_artist.to_lowercase().contains(&needle)
    }

    /// Filtered tracks in stored order.
    pub fn filtered(&self) -> impl Iterator<Item = &Track> {
        let filter = self.filter.as_str();
        let unsupported_only = self.unsupported_only;
        self.tracks.iter().filter(move |t| {
            LibraryView::matches(t, filter)
                && (!unsupported_only || mm_core::formats::track_is_unsupported_format(t))
        })
    }

    /// Number of loaded rows whose format this build cannot decode.
    pub fn unsupported_count(&self) -> usize {
        self.tracks
            .iter()
            .filter(|track| mm_core::formats::track_is_unsupported_format(track))
            .count()
    }

    /// Number of rows in the current tab.
    pub fn visible_len(&self) -> usize {
        match self.tab {
            LibraryTab::Tracks => self.filtered().count(),
            LibraryTab::Albums => self.albums().len(),
            LibraryTab::Artists => self.artists().len(),
            LibraryTab::Playlists => self
                .playlist_open
                .as_ref()
                .map(|open| open.tracks.len())
                .unwrap_or(self.playlists.len()),
            LibraryTab::Folders => self.folders().len(),
            LibraryTab::Favorites => self.liked_tracks.len(),
            LibraryTab::History => self.history.len(),
        }
    }

    /// The selected track on the Tracks, Favorites and History tabs.
    pub fn selected_track(&self) -> Option<&Track> {
        let selection = clamp_index(self.selection, self.visible_len());
        match self.tab {
            LibraryTab::Tracks => self.filtered().nth(selection),
            LibraryTab::Favorites => self.liked_tracks.get(selection),
            LibraryTab::History => self.history.get(selection),
            LibraryTab::Playlists => self
                .playlist_open
                .as_ref()
                .and_then(|open| open.tracks.get(selection)),
            _ => None,
        }
    }

    /// The selected track in the current tab: album rows resolve to their first
    /// track so Enter still plays something sensible.
    pub fn selected_track_or_first(&self) -> Option<&Track> {
        match self.tab {
            LibraryTab::Tracks => self.selected_track(),
            LibraryTab::Albums => {
                let albums = self.albums();
                let album = albums.get(clamp_index(self.selection, albums.len()))?;
                self.filtered()
                    .find(|t| t.album == album.name && album_credit(t) == album.artist)
            }
            LibraryTab::Artists => {
                let artists = self.artists();
                let artist = artists.get(clamp_index(self.selection, artists.len()))?;
                self.filtered().find(|t| {
                    !artist.name.is_empty()
                        && (t.artist == artist.name || t.album_artist == artist.name)
                })
            }
            LibraryTab::Folders => {
                let folders = self.folders();
                let folder = folders.get(clamp_index(self.selection, folders.len()))?;
                self.filtered().find(|t| {
                    t.playback_path()
                        .and_then(|p| p.parent())
                        .map(|p| p.to_string_lossy() == folder.path)
                        .unwrap_or(false)
                })
            }
            LibraryTab::Playlists => self.selected_track(),
            LibraryTab::Favorites | LibraryTab::History => self.selected_track(),
        }
    }

    /// Clamp the selection to the current tab length.
    pub fn clamp(&mut self) {
        self.selection = clamp_index(self.selection, self.visible_len());
    }

    /// Show the tracks of one local playlist; `selection`/`offset` then index
    /// the track list instead of the playlist rows.
    pub fn open_playlist(
        &mut self,
        id: i64,
        name: String,
        tracks: Vec<Track>,
        return_selection: usize,
    ) {
        self.playlist_open = Some(PlaylistOpen {
            id,
            name,
            tracks,
            return_selection,
        });
        self.selection = 0;
        self.offset = 0;
    }

    /// Replace the open playlist's tracks after a mutation (remove, refresh),
    /// keeping the cursor inside the new list.
    pub fn refresh_open_playlist_tracks(&mut self, tracks: Vec<Track>) {
        if let Some(open) = self.playlist_open.as_mut() {
            open.tracks = tracks;
        }
        self.clamp();
    }

    /// Move the selected row of the open playlist by `delta` rows (+1 down,
    /// -1 up), returning the playlist, track and both indices on success.
    ///
    /// The local copy is reordered immediately so the list redraws without
    /// waiting for the database round-trip; `mm-app` persists the same indices
    /// through the library crate's `move_playlist_item_checked` and reloads the view.
    pub fn move_open_playlist_item(
        &mut self,
        delta: i32,
    ) -> Option<(i64, TrackTarget, usize, usize)> {
        let open = self.playlist_open.as_mut()?;
        let len = open.tracks.len();
        if len < 2 {
            return None;
        }
        let from = clamp_index(self.selection, len);
        let to = if delta >= 0 {
            (from + 1).min(len - 1)
        } else {
            from.saturating_sub(1)
        };
        if from == to {
            return None;
        }
        let playlist = open.id;
        let track = TrackTarget::of(&open.tracks[from])?;
        let item = open.tracks.remove(from);
        open.tracks.insert(to, item);
        self.selection = to;
        Some((playlist, track, from, to))
    }

    /// Leave an open playlist and return to its row in the playlist list.
    /// Returns `false` when no playlist was open.
    pub fn close_playlist(&mut self) -> bool {
        let Some(open) = self.playlist_open.take() else {
            return false;
        };
        self.selection = clamp_index(open.return_selection, self.playlists.len());
        self.offset = 0;
        true
    }

    /// Group the filtered tracks into albums, sorted by name.
    pub fn albums(&self) -> Vec<AlbumRow> {
        let mut out: Vec<AlbumRow> = Vec::new();
        for track in self.filtered() {
            let artist = if track.album_artist.is_empty() {
                track.artist.clone()
            } else {
                track.album_artist.clone()
            };
            match out
                .iter_mut()
                .find(|a| a.name == track.album && a.artist == artist)
            {
                Some(row) => {
                    row.track_count += 1;
                    row.duration_ms += track.duration_ms;
                }
                None => out.push(AlbumRow {
                    name: track.album.clone(),
                    artist,
                    year: track.year,
                    track_count: 1,
                    duration_ms: track.duration_ms,
                }),
            }
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }

    /// Group the filtered tracks into artists, sorted by name.
    ///
    /// A track counts for its `artist` and, when different, its `album_artist`,
    /// matching the library's artists table: compilation and feat. credits must
    /// show up as artists too.
    pub fn artists(&self) -> Vec<ArtistRow> {
        let mut out: Vec<ArtistRow> = Vec::new();
        let mut albums: Vec<(String, String)> = Vec::new();
        for track in self.filtered() {
            for name in track_artist_credits(track) {
                if name.trim().is_empty() {
                    continue;
                }
                match out.iter_mut().find(|a| a.name == name) {
                    Some(row) => row.track_count += 1,
                    None => out.push(ArtistRow {
                        name: name.to_string(),
                        album_count: 0,
                        track_count: 1,
                    }),
                }
                if !track.album.trim().is_empty() {
                    albums.push((name.to_string(), track.album.clone()));
                }
            }
        }
        for row in out.iter_mut() {
            let mut mine: Vec<&String> = albums
                .iter()
                .filter(|(artist, _)| *artist == row.name)
                .map(|(_, album)| album)
                .collect();
            mine.sort();
            mine.dedup();
            row.album_count = mine.len();
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }

    /// Group the filtered tracks by parent directory, sorted by path.
    pub fn folders(&self) -> Vec<FolderRow> {
        let mut out: Vec<FolderRow> = Vec::new();
        for track in self.filtered() {
            let Some(parent) = track.playback_path().and_then(|p| p.parent()) else {
                continue;
            };
            let path = parent.to_string_lossy().to_string();
            match out.iter_mut().find(|f| f.path == path) {
                Some(row) => row.track_count += 1,
                None => out.push(FolderRow {
                    path,
                    track_count: 1,
                }),
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Sort the tracks in place by the active key.
    pub fn apply_sort(&mut self) {
        let key = self.sort;
        let desc = self.sort_desc;
        if key == SortKey::Modified {
            // Tracks whose file is gone (online/removed) fall back to added_at;
            // real files use their mtime, matching the DB query ordering.
            self.tracks.sort_by_cached_key(|track| {
                track
                    .playback_path()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .and_then(|meta| meta.modified().ok())
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|elapsed| elapsed.as_nanos())
                    .unwrap_or(u128::from(track.added_at.max(0) as u64) * 1_000_000)
            });
            if desc {
                self.tracks.reverse();
            }
            return;
        }
        self.tracks.sort_by(|a, b| {
            let ord = match key {
                SortKey::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                SortKey::Artist => a
                    .artist
                    .to_lowercase()
                    .cmp(&b.artist.to_lowercase())
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                SortKey::Album => a
                    .album
                    .to_lowercase()
                    .cmp(&b.album.to_lowercase())
                    .then_with(|| a.track_no.unwrap_or(0).cmp(&b.track_no.unwrap_or(0)))
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                SortKey::Duration => a.duration_ms.cmp(&b.duration_ms),
                // Modified is handled above with file-mtime keys.
                SortKey::Modified => std::cmp::Ordering::Equal,
                SortKey::Added => a.added_at.cmp(&b.added_at),
                SortKey::Plays => a.play_count.cmp(&b.play_count),
            };
            if desc { ord.reverse() } else { ord }
        });
    }

    /// Cycle the sort key; selecting the active key flips the direction.
    pub fn next_sort(&mut self) {
        const ORDER: [SortKey; 7] = [
            SortKey::Artist,
            SortKey::Title,
            SortKey::Album,
            SortKey::Duration,
            SortKey::Added,
            SortKey::Plays,
            SortKey::Modified,
        ];
        let i = ORDER.iter().position(|k| *k == self.sort);
        match i {
            Some(i) if i + 1 == ORDER.len() => {
                if self.sort_desc {
                    self.sort = ORDER[0];
                    self.sort_desc = false;
                } else {
                    self.sort_desc = true;
                }
            }
            Some(i) => self.sort = ORDER[i + 1],
            None => self.sort = ORDER[0],
        }
        self.apply_sort();
    }

    /// Library-wide totals (unfiltered).
    pub fn stats(&self) -> LibraryStats {
        let mut albums: Vec<(&str, &str)> = Vec::new();
        let mut artists: Vec<&str> = Vec::new();
        let mut duration = 0u64;
        for t in &self.tracks {
            albums.push((t.album.as_str(), album_credit(t)));
            for name in track_artist_credits(t) {
                if !name.trim().is_empty() && !artists.contains(&name) {
                    artists.push(name);
                }
            }
            duration += t.duration_ms;
        }
        albums.sort_unstable();
        albums.dedup();
        LibraryStats {
            tracks: self.tracks.len(),
            albums: albums.len(),
            artists: artists.len(),
            playtime_ms: duration,
        }
    }
}

/// Aggregate library numbers shown on the home screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibraryStats {
    /// Total tracks.
    pub tracks: usize,
    /// Distinct albums.
    pub albums: usize,
    /// Distinct artists.
    pub artists: usize,
    /// Total playtime in milliseconds.
    pub playtime_ms: u64,
}

/// Quick actions listed on the home screen: (action id, label).
/// The Home renderer turns the id into the current key label and the mouse
/// handler runs the same action as that key.
pub const QUICK_ACTIONS: &[(&str, &str)] = &[
    ("rescan", "扫描音乐库"),
    ("eq", "打开均衡器"),
    ("search", "搜索音乐"),
    ("help", "查看快捷键"),
    ("scanReport", "查看最近扫描报告"),
];

/// Home screen state.
#[derive(Debug, Clone, Default)]
pub struct HomeView {
    /// Recently played tracks.
    pub recent: Vec<Track>,
    /// Favourited tracks.
    pub favourites: Vec<Track>,
    /// Selected quick-action row.
    pub selection: usize,
    /// Greeting line.
    pub greeting: String,
}

impl HomeView {
    /// Number of navigable rows (the recently played shelf).
    pub fn rows(&self) -> usize {
        self.recent.len()
    }
}

/// Search tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchTab {
    /// Hits from the local library.
    #[default]
    Local,
    /// Hits from the online provider.
    Online,
}

impl SearchTab {
    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            SearchTab::Local => "本地",
            SearchTab::Online => "在线",
        }
    }

    /// Toggle.
    pub fn toggle(self) -> Self {
        match self {
            SearchTab::Local => SearchTab::Online,
            SearchTab::Online => SearchTab::Local,
        }
    }
}

/// Search screen state.
#[derive(Debug, Clone, Default)]
pub struct SearchView {
    /// Text in the search box.
    pub query: String,
    /// True while the box owns the keyboard.
    pub editing: bool,
    /// Active tab.
    pub tab: SearchTab,
    /// Active online category (综合/单曲/歌单/专辑/歌手/MV).
    pub category: SearchCategory,
    /// Local hits.
    pub results: Vec<Track>,
    /// Online hits (mirrored from OnlineView by mm-app).
    pub online: Vec<SearchHit>,
    /// Selected row.
    pub selection: usize,
    /// Scroll offset.
    pub offset: usize,
    /// Total online hits.
    pub total: u64,
    /// Per-category totals behind `total` for the merged 综合 view.
    pub category_totals: Vec<(SearchCategory, u64)>,
    /// True when the local result list was cut off at its row cap.
    pub truncated: bool,
    /// Current online page.
    pub page: u32,
    /// More online pages available.
    pub has_more: bool,
    /// A request is in flight.
    pub loading: bool,
}

impl SearchView {
    /// Rows in the active tab.
    pub fn visible_len(&self) -> usize {
        match self.tab {
            SearchTab::Local => self.results.len(),
            SearchTab::Online => self.online.len(),
        }
    }

    /// Clamp the selection.
    pub fn clamp(&mut self) {
        self.selection = clamp_index(self.selection, self.visible_len());
    }
}

/// Online screen tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnlineTab {
    /// Rank lists (排行榜).
    #[default]
    Ranks,
    /// Account playlists (我的歌单).
    Playlists,
    /// Recommended playlists/songs (推荐).
    Recommend,
    /// Daily recommended songs (每日推荐).
    Daily,
    /// Personal FM (私人 FM).
    Fm,
    /// Popular artists (歌手).
    Artists,
    /// New/recommended albums (专辑).
    Albums,
    /// Personal cloud drive (云盘, S7-01, read-only).
    Cloud,
    /// Purchased songs/albums (已购, S7-02, read-only).
    Purchased,
    /// Concept free-listen list (免费听, S7-03).
    FreeListen,
    /// Home-discover brush session (刷歌, S7-04).
    Brush,
    /// Account (账号) — kept for the legacy hidden tab.
    Account,
}

impl OnlineTab {
    /// Tabs shown in the UI.
    pub const ALL: [OnlineTab; 11] = [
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
    ];

    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            OnlineTab::Ranks => "排行榜",
            OnlineTab::Playlists => "我的歌单",
            OnlineTab::Recommend => "推荐",
            OnlineTab::Daily => "每日",
            OnlineTab::Fm => "FM",
            OnlineTab::Artists => "歌手",
            OnlineTab::Albums => "专辑",
            OnlineTab::Cloud => "云盘",
            OnlineTab::Purchased => "已购",
            OnlineTab::FreeListen => "免费听",
            OnlineTab::Brush => "刷歌",
            OnlineTab::Account => "账号",
        }
    }

    /// Next tab (wraps).
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Previous tab (wraps).
    pub fn prev(self) -> Self {
        let i = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// True for tabs whose rows are tracks (comment/MV/heart actions apply).
    pub const fn shows_tracks(self) -> bool {
        matches!(
            self,
            OnlineTab::Daily
                | OnlineTab::Fm
                | OnlineTab::Cloud
                | OnlineTab::Purchased
                | OnlineTab::FreeListen
        )
    }
}

/// Global indices into [`OnlineTab::ALL`] visible in the online tab strip.
///
/// Wide strips render all tabs; narrow ones (for example 80x24 with the sidebar
/// open) render a contiguous window containing `active` so the active tab is
/// never scrolled off-screen. `mm-ui` mouse hit-testing uses the same function.
pub fn online_strip_tabs(active: OnlineTab, width: u16) -> Vec<usize> {
    let all = &OnlineTab::ALL;
    let active_idx = all.iter().position(|t| *t == active).unwrap_or(0);
    let text_w = |s: &str| -> usize {
        s.chars()
            .map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 })
            .sum()
    };
    // Try roomy metrics (pad=1, gap=3).
    for (pad, gap) in [(1usize, 3usize), (0, 1)] {
        let widths: Vec<usize> = all.iter().map(|t| text_w(t.title()) + pad * 2).collect();
        let total = widths.iter().sum::<usize>() + gap * (all.len() - 1);
        if total <= width as usize {
            return (0..all.len()).collect();
        }
    }
    let gap = 1usize;
    let widths: Vec<usize> = all.iter().map(|t| text_w(t.title())).collect();
    let max_w = width.max(2) as usize;
    let mut start = active_idx;
    let mut end = active_idx + 1;
    let mut used = widths[active_idx].min(max_w);
    loop {
        let mut grew = false;
        if start > 0 {
            let need = widths[start - 1] + gap;
            if used + need <= max_w {
                start -= 1;
                used += need;
                grew = true;
            }
        }
        if end < all.len() {
            let need = widths[end] + gap;
            if used + need <= max_w {
                end += 1;
                used += need;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    (start..end).collect()
}

/// Sub-list shown on the 已购 tab (单曲 / 专辑).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PurchasedKind {
    /// Purchased singles.
    #[default]
    Songs,
    /// Purchased albums.
    Albums,
}

impl PurchasedKind {
    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Songs => "单曲",
            Self::Albums => "专辑",
        }
    }

    /// The other sub-list.
    pub const fn toggle(self) -> Self {
        match self {
            Self::Songs => Self::Albums,
            Self::Albums => Self::Songs,
        }
    }
}

/// Which sub-list the 推荐 tab shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecommendKind {
    /// Recommended playlists.
    #[default]
    Playlists,
    /// Recommended songs (新歌速递).
    Songs,
}

impl RecommendKind {
    /// Title of the sub-list.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Playlists => "推荐歌单",
            Self::Songs => "推荐歌曲",
        }
    }

    /// Toggle between the two sub-lists.
    pub fn toggle(self) -> Self {
        match self {
            Self::Playlists => Self::Songs,
            Self::Songs => Self::Playlists,
        }
    }
}

/// What an online detail pane is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailKind {
    /// A search result page.
    Search,
    /// An album.
    Album,
    /// A playlist.
    Playlist,
    /// A rank list.
    Rank,
    /// An artist.
    Artist,
}

/// Which list of an artist detail has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailFocus {
    /// Hot songs / album tracks.
    #[default]
    Tracks,
    /// Artist album list.
    Albums,
}

/// An opened album/playlist/rank/artist detail.
#[derive(Debug, Clone)]
pub struct OnlineDetail {
    /// What this is.
    pub kind: DetailKind,
    /// Title shown in the border.
    pub title: String,
    /// Subtitle (artist/creator/update frequency).
    pub subtitle: String,
    /// Tracks.
    pub tracks: Vec<RemoteTrack>,
    /// Selected track row.
    pub selection: usize,
    /// Track scroll offset.
    pub offset: usize,
    /// Free-form description.
    pub description: String,
    /// Artist albums (only for DetailKind::Artist).
    pub albums: Vec<AlbumSummary>,
    /// Selected album row.
    pub album_selection: usize,
    /// Album scroll offset.
    pub album_offset: usize,
    /// Focused list inside the detail pane.
    pub focus: DetailFocus,
    /// Artist profile summary, when this is an artist detail.
    pub artist: Option<ArtistSummary>,
}

impl OnlineDetail {
    /// Build an empty detail view.
    pub fn new(kind: DetailKind, title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            kind,
            title: title.into(),
            subtitle: subtitle.into(),
            tracks: Vec::new(),
            selection: 0,
            offset: 0,
            description: String::new(),
            albums: Vec::new(),
            album_selection: 0,
            album_offset: 0,
            focus: DetailFocus::Tracks,
            artist: None,
        }
    }

    /// Selected remote track.
    pub fn selected(&self) -> Option<&RemoteTrack> {
        self.tracks.get(self.selection)
    }

    /// Selected album (artist detail).
    pub fn selected_album(&self) -> Option<&AlbumSummary> {
        self.albums.get(self.album_selection)
    }

    /// True when the artist detail currently focuses its album list.
    pub fn album_focused(&self) -> bool {
        self.kind == DetailKind::Artist
            && self.focus == DetailFocus::Albums
            && !self.albums.is_empty()
    }

    /// Switch artist detail focus between songs and albums.
    pub fn toggle_focus(&mut self) {
        if self.kind == DetailKind::Artist && !self.albums.is_empty() {
            self.focus = match self.focus {
                DetailFocus::Tracks => DetailFocus::Albums,
                DetailFocus::Albums => DetailFocus::Tracks,
            };
        }
    }
}

/// Personal-FM snapshot shown by the FM tab and status hints.
#[derive(Debug, Clone, Default)]
pub struct FmView {
    /// True while FM is the active playback source.
    pub active: bool,
    /// Current FM track.
    pub current: Option<RemoteTrack>,
    /// Requesting the next track / feedback in flight.
    pub loading: bool,
    /// Status or error message.
    pub message: Option<String>,
}

/// Floor replies opened under one root comment.
#[derive(Debug, Clone)]
pub struct CommentFloor {
    /// Parent comment.
    pub root: Comment,
    /// Reply rows.
    pub items: Vec<Comment>,
    /// Current page.
    pub page: u32,
    /// Total reply count when reported.
    pub total: u64,
    /// More pages available.
    pub has_more: bool,
    /// Selected reply row.
    pub selection: usize,
    /// Scroll offset.
    pub offset: usize,
    /// A page request is in flight.
    pub loading: bool,
    /// Status or error message.
    pub message: Option<String>,
}

impl CommentFloor {
    /// Build an empty replies view for a root comment.
    pub fn new(root: Comment) -> Self {
        Self {
            root,
            items: Vec::new(),
            page: 1,
            total: 0,
            has_more: false,
            selection: 0,
            offset: 0,
            loading: true,
            message: None,
        }
    }
}

/// Read-only comments modal state.
#[derive(Debug, Clone)]
pub struct CommentsModal {
    /// Track whose comments are shown.
    pub track_id: String,
    /// Track title for the modal header.
    pub track_title: String,
    /// Mix-song id used for floor requests.
    pub mixsongid: String,
    /// Current order.
    pub sort: CommentSort,
    /// Top-level comment rows.
    pub items: Vec<Comment>,
    /// Current page.
    pub page: u32,
    /// Total count when reported.
    pub total: u64,
    /// More top-level pages.
    pub has_more: bool,
    /// Selected top-level row.
    pub selection: usize,
    /// Scroll offset.
    pub offset: usize,
    /// A page request is in flight.
    pub loading: bool,
    /// Status or error message.
    pub message: Option<String>,
    /// True when the newest-comments request fell back to plaintext HTTP.
    pub unencrypted: bool,
    /// Opened floor replies, if any.
    pub floor: Option<CommentFloor>,
}

impl CommentsModal {
    /// Open a modal for one track; the first page is requested by the caller.
    pub fn new(
        track_id: impl Into<String>,
        track_title: impl Into<String>,
        mixsongid: impl Into<String>,
    ) -> Self {
        Self {
            track_id: track_id.into(),
            track_title: track_title.into(),
            mixsongid: mixsongid.into(),
            sort: CommentSort::Hot,
            items: Vec::new(),
            page: 1,
            total: 0,
            has_more: false,
            selection: 0,
            offset: 0,
            loading: true,
            message: None,
            unencrypted: false,
            floor: None,
        }
    }

    /// Rows of the currently visible level (replies or top-level).
    pub fn active_len(&self) -> usize {
        match &self.floor {
            Some(floor) => floor.items.len(),
            None => self.items.len(),
        }
    }

    /// Selected comment of the visible level.
    pub fn selected(&self) -> Option<&Comment> {
        match &self.floor {
            Some(floor) => floor.items.get(floor.selection),
            None => self.items.get(self.selection),
        }
    }

    /// Selected index of the visible level.
    pub fn active_selection(&self) -> usize {
        match &self.floor {
            Some(floor) => floor.selection,
            None => self.selection,
        }
    }

    /// Selected index mutably.
    pub fn active_selection_mut(&mut self) -> &mut usize {
        match &mut self.floor {
            Some(floor) => &mut floor.selection,
            None => &mut self.selection,
        }
    }

    /// Scroll offset of the visible level.
    pub fn active_offset(&self) -> usize {
        match &self.floor {
            Some(floor) => floor.offset,
            None => self.offset,
        }
    }

    /// Mutable scroll offset of the visible level.
    pub fn active_offset_mut(&mut self) -> &mut usize {
        match &mut self.floor {
            Some(floor) => &mut floor.offset,
            None => &mut self.offset,
        }
    }
}

/// MV list/detail modal state.
#[derive(Debug, Clone, Default)]
pub struct MvModal {
    /// Owning track id.
    pub track_id: String,
    /// Owning track title.
    pub track_title: String,
    /// MVs associated with the track.
    pub items: Vec<MvSummary>,
    /// Selected row.
    pub selection: usize,
    /// Scroll offset.
    pub offset: usize,
    /// Loaded metadata of the selected MV.
    pub detail: Option<MvDetail>,
    /// A request is in flight.
    pub loading: bool,
    /// Status or error message.
    pub message: Option<String>,
}

impl MvModal {
    /// Open the MV modal for one track with an empty list.
    pub fn new(track_id: impl Into<String>, track_title: impl Into<String>) -> Self {
        Self {
            track_id: track_id.into(),
            track_title: track_title.into(),
            items: Vec::new(),
            selection: 0,
            offset: 0,
            detail: None,
            loading: true,
            message: None,
        }
    }

    /// Selected MV summary.
    pub fn selected(&self) -> Option<&MvSummary> {
        self.items.get(self.selection)
    }

    /// URL of the selected MV (detail when loaded, else the summary id).
    pub fn selected_url(&self) -> Option<String> {
        if let Some(detail) = &self.detail {
            return Some(detail.web_url());
        }
        self.selected().map(|mv| mm_core::mv_web_url(&mv.id))
    }
}

/// Online music screen state.
#[derive(Debug, Clone, Default)]
pub struct OnlineView {
    /// Search text.
    pub query: String,
    /// Search results.
    pub results: Vec<RemoteTrack>,
    /// Selected plain list row.
    pub selection: usize,
    /// Scroll offset of the plain list.
    pub offset: usize,
    /// Current result page.
    pub page: u32,
    /// A request is in flight.
    pub loading: bool,
    /// More pages available.
    pub has_more: bool,
    /// Total hits.
    pub total: u64,
    /// Active tab.
    pub tab: OnlineTab,
    /// Rank lists.
    pub ranks: Vec<RankList>,
    /// Playlists from the provider (account playlists).
    pub playlists: Vec<PlaylistDetail>,
    /// Recommended playlists.
    pub recommend_playlists: Vec<PlaylistDetail>,
    /// Recommended songs.
    pub recommend_songs: Vec<RemoteTrack>,
    /// Sub-list shown inside the 推荐 tab.
    pub recommend_kind: RecommendKind,
    /// Daily recommended songs.
    pub daily_songs: Vec<RemoteTrack>,
    /// Daily recommendation date label, when the provider sends one.
    pub daily_date: Option<String>,
    /// Popular artists.
    pub artists: Vec<ArtistSummary>,
    /// New/recommended albums.
    pub albums: Vec<AlbumSummary>,
    /// Personal-FM snapshot.
    pub fm: FmView,
    /// Cloud-drive list (云盘, S7-01).
    pub cloud_songs: Vec<RemoteTrack>,
    pub cloud_total: u64,
    pub cloud_page: u32,
    pub cloud_has_more: bool,
    /// Purchased sub-list (单曲 / 专辑, S7-02).
    pub purchased_kind: PurchasedKind,
    pub purchased_songs: Vec<RemoteTrack>,
    pub purchased_total: u64,
    pub purchased_page: u32,
    pub purchased_has_more: bool,
    pub purchased_albums: Vec<AlbumSummary>,
    pub purchased_album_page: u32,
    pub purchased_album_has_more: bool,
    /// Free-listen list (免费听, S7-03).
    pub free_listen_songs: Vec<RemoteTrack>,
    pub free_listen_page: u32,
    pub free_listen_has_more: bool,
    /// Home-discover brush session view (刷歌, S7-04).
    pub brush: FmView,
    /// Opened detail pane.
    pub detail: Option<OnlineDetail>,
    /// Detail pages to return to (e.g. artist detail after opening an album).
    pub detail_stack: Vec<OnlineDetail>,
    /// Signed-in account, when the provider reports one.
    pub account: ProviderAccount,
    /// Player-facing message ("解析中…", "该曲目无版权").
    pub message: Option<String>,
    /// Width of the left pane in terminal cells after the user dragged the
    /// divider; None keeps the default 46% split.
    pub split_left: Option<u16>,
    /// Online track ids currently known to be in the account's 「我喜欢」 list.
    pub liked_ids: HashSet<String>,
    /// Track ids with a like request in flight.
    pub liked_pending: HashSet<String>,
    /// Read-only comments modal.
    pub comments: Option<CommentsModal>,
    /// MV metadata modal.
    pub mv: Option<MvModal>,
}

/// Default percentage of the online screen body given to the left pane.
pub const ONLINE_SPLIT_DEFAULT_PCT: u16 = 46;

/// Resolve the left pane width for the online screen split.
///
/// `saved` is the column count stored while dragging. Both panes keep at least
/// a quarter of the body (and never less than 12 cells when there is room), so
/// dragging can never collapse either pane beyond use.
pub fn online_split_left(width: u16, saved: Option<u16>) -> u16 {
    let min = (width / 4).max(12).min(width / 2);
    let max = width.saturating_sub(min);
    let default = width.saturating_mul(ONLINE_SPLIT_DEFAULT_PCT) / 100;
    saved.unwrap_or(default).clamp(min, max.max(min))
}

impl OnlineView {
    /// Rows available in the current tab (excluding the detail pane).
    pub fn list_len(&self) -> usize {
        match self.tab {
            OnlineTab::Ranks => self.ranks.len(),
            OnlineTab::Playlists => self.playlists.len(),
            OnlineTab::Recommend => match self.recommend_kind {
                RecommendKind::Playlists => self.recommend_playlists.len(),
                RecommendKind::Songs => self.recommend_songs.len(),
            },
            OnlineTab::Daily => self.daily_songs.len(),
            OnlineTab::Fm => usize::from(self.fm.current.is_some()),
            OnlineTab::Artists => self.artists.len(),
            OnlineTab::Albums => self.albums.len(),
            OnlineTab::Cloud => self.cloud_songs.len(),
            OnlineTab::Purchased => match self.purchased_kind {
                PurchasedKind::Songs => self.purchased_songs.len(),
                PurchasedKind::Albums => self.purchased_albums.len(),
            },
            OnlineTab::FreeListen => self.free_listen_songs.len(),
            OnlineTab::Brush => usize::from(self.brush.current.is_some()),
            OnlineTab::Account => 0,
        }
    }

    /// Selected remote track when the current tab's row is a track.
    pub fn selected_track(&self) -> Option<RemoteTrack> {
        match self.tab {
            OnlineTab::Recommend if self.recommend_kind == RecommendKind::Songs => {
                self.recommend_songs.get(self.selection).cloned()
            }
            OnlineTab::Daily => self.daily_songs.get(self.selection).cloned(),
            OnlineTab::Fm if self.selection == 0 => self.fm.current.clone(),
            OnlineTab::Cloud => self.cloud_songs.get(self.selection).cloned(),
            OnlineTab::Purchased if self.purchased_kind == PurchasedKind::Songs => {
                self.purchased_songs.get(self.selection).cloned()
            }
            OnlineTab::FreeListen => self.free_listen_songs.get(self.selection).cloned(),
            OnlineTab::Brush if self.selection == 0 => self.brush.current.clone(),
            _ => None,
        }
    }

    /// Track ids currently marked as liked.
    pub fn is_liked(&self, track_id: &str) -> bool {
        self.liked_ids.contains(track_id)
    }

    /// True while a like request for this track is in flight.
    pub fn is_like_pending(&self, track_id: &str) -> bool {
        self.liked_pending.contains(track_id)
    }

    /// Set the optimistic liked flag for one track.
    pub fn set_liked_id(&mut self, track_id: &str, liked: bool) {
        if liked {
            self.liked_ids.insert(track_id.to_string());
        } else {
            self.liked_ids.remove(track_id);
        }
    }

    /// Replace the liked set from a loaded 「我喜欢」 playlist.
    pub fn set_liked_from_tracks(&mut self, tracks: &[Track]) {
        self.liked_ids = tracks
            .iter()
            .filter_map(|track| track.remote_id.clone())
            .collect();
    }

    /// Clamp the list selection.
    pub fn clamp(&mut self) {
        self.selection = clamp_index(self.selection, self.list_len());
    }
}

/// Which login method a QR code on `AccountView` belongs to (M6-02).
///
/// mm-app sets `AccountView::qr_kind` together with `AccountView::qr` so a
/// Kugou QR is never rendered under the QQ or WeChat caption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccountQrKind {
    /// Kugou / 酷狗概念版 QR code.
    #[default]
    Kugou,
    /// QQ QR code.
    Qq,
    /// WeChat (微信) QR code.
    WeChat,
}

impl AccountQrKind {
    /// The account tab that renders this QR kind.
    pub const fn tab(self) -> AccountTab {
        match self {
            Self::Kugou => AccountTab::Qr,
            Self::Qq => AccountTab::Qq,
            Self::WeChat => AccountTab::WeChat,
        }
    }
}

/// Tabs of the concept-version account screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccountTab {
    /// QR-code login.
    #[default]
    Qr,
    /// Mobile number + SMS code login.
    Phone,
    /// Signed-in profile and token details.
    Info,
    /// QQ QR login.
    Qq,
    /// WeChat QR login.
    WeChat,
    /// Saved multi-account list and token import.
    Accounts,
}

impl AccountTab {
    /// All tabs in display order.
    pub const ALL: [AccountTab; 6] = [
        AccountTab::Qr,
        AccountTab::Phone,
        AccountTab::Qq,
        AccountTab::WeChat,
        AccountTab::Info,
        AccountTab::Accounts,
    ];

    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            AccountTab::Qr => "扫码登录",
            AccountTab::Phone => "手机号登录",
            AccountTab::Info => "账号信息",
            AccountTab::Qq => "QQ登录",
            AccountTab::WeChat => "微信登录",
            AccountTab::Accounts => "账号列表",
        }
    }

    /// Index into [`Self::ALL`].
    pub fn index(self) -> usize {
        match self {
            AccountTab::Qr => 0,
            AccountTab::Phone => 1,
            AccountTab::Qq => 2,
            AccountTab::WeChat => 3,
            AccountTab::Info => 4,
            AccountTab::Accounts => 5,
        }
    }

    /// Next tab (wraps).
    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    /// Previous tab (wraps).
    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// State of the QR-code login flow.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum QrStatus {
    /// Waiting for the phone to scan.
    #[default]
    Waiting,
    /// Scanned, waiting for confirmation on the phone.
    Scanned,
    /// Confirmed and logged in.
    Confirmed,
    /// The code expired; refresh it.
    Expired,
    /// The user cancelled QR polling before confirming.
    Cancelled,
    /// Fetching or polling failed.
    Error(String),
}

/// One saved account row on the 「账号列表」 tab (M6-01).
///
/// Never carries tokens or cookies: only non-secret metadata for display.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SavedAccountSummary {
    /// Kugou account id.
    pub userid: u64,
    /// Profile nickname when known.
    pub nickname: Option<String>,
    /// Avatar URL when known (not fetched by `mm-ui`).
    pub avatar: Option<String>,
    /// VIP tier raw value (> 0 means VIP).
    pub vip_type: i64,
    /// Whether this account is the currently active session.
    pub is_current: bool,
    /// Unix seconds when credentials were first saved (0 if unknown).
    pub saved_at: u64,
    /// Unix seconds when credentials were last used (0 if unknown).
    pub last_used_at: u64,
}

impl SavedAccountSummary {
    /// Nickname if present and non-blank, otherwise `账号 {userid}`.
    pub fn display_name(&self) -> String {
        match self.nickname.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => format!("账号 {}", self.userid),
        }
    }

    /// Short membership label (`会员` or `非会员`).
    pub const fn vip_label(&self) -> &'static str {
        if self.vip_type > 0 {
            "会员"
        } else {
            "非会员"
        }
    }

    /// Last 4 digits of the userid for a masked display hint.
    pub fn masked_userid(&self) -> String {
        let digits = self.userid.to_string();
        let tail = if digits.len() > 4 {
            &digits[digits.len() - 4..]
        } else {
            &digits
        };
        if digits.len() > 4 {
            format!("****{tail}")
        } else {
            digits
        }
    }
}

/// Which phone-login field owns the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccountField {
    /// Not editing.
    #[default]
    None,
    /// The mobile number field.
    Mobile,
    /// The SMS code field.
    Code,
}

/// A rendered QR code: square module matrix plus the encoded URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrView {
    /// Modules per side, including the quiet zone.
    pub size: usize,
    /// Row-major modules; `true` is dark.
    pub modules: Vec<Vec<bool>>,
    /// URL encoded in the matrix.
    pub url: String,
}

/// Concept-version (Kugou lite) account screen state.
#[derive(Debug, Clone, Default)]
pub struct AccountView {
    /// Active tab.
    pub tab: AccountTab,
    /// Current QR code, when one has been fetched.
    pub qr: Option<QrView>,
    /// QR login status.
    pub qr_status: QrStatus,
    /// Mobile number, digits only (max 11).
    pub mobile: String,
    /// SMS code, digits only (max 6).
    pub code: String,
    /// Field that owns the keyboard.
    pub editing: AccountField,
    /// Resend cooldown deadline in unix milliseconds.
    pub countdown_until_ms: Option<u64>,
    /// A login request is in flight.
    pub busy: bool,
    /// Inline message (validation or login failure).
    pub message: Option<String>,
    /// Signed-in material, when logged in.
    pub account: Option<AuthMaterial>,
    /// Which login method `qr` belongs to (defaults to Kugou).
    pub qr_kind: AccountQrKind,
    /// Saved accounts shown on the `Accounts` tab.
    pub saved_accounts: Vec<SavedAccountSummary>,
}

impl AccountView {
    /// True when an account is stored.
    pub fn is_logged_in(&self) -> bool {
        self.account.is_some()
    }

    /// Display name of the signed-in user.
    pub fn nickname(&self) -> Option<&str> {
        self.account
            .as_ref()
            .and_then(|account| account.nickname.as_deref())
    }

    /// Whole seconds still left on the resend cooldown.
    pub fn resend_remaining(&self, now_ms: u64) -> u64 {
        self.countdown_until_ms
            .map_or(0, |until| until.saturating_sub(now_ms).div_ceil(1000))
    }

    /// Start editing `field` (no-op for [`AccountField::None`]).
    pub fn begin_edit(&mut self, field: AccountField) {
        if field != AccountField::None {
            self.editing = field;
        }
    }

    /// Stop editing and release the keyboard.
    pub fn stop_edit(&mut self) {
        self.editing = AccountField::None;
    }

    /// Validate a mainland mobile number: 11 digits, leading 1.
    pub fn valid_phone(phone: &str) -> bool {
        phone.len() == 11
            && phone.starts_with('1')
            && phone.bytes().all(|byte| byte.is_ascii_digit())
    }

    /// Validate an SMS code: 4 to 6 digits.
    pub fn valid_code(code: &str) -> bool {
        (4..=6).contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_digit())
    }
}

/// Sub-pages of the History screen (`Screen::History`) for listening stats (M6-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HistoryPage {
    /// Classic recently-played track table.
    #[default]
    Recent,
    /// Listening statistics dashboard.
    Stats,
}

/// One ranked row in a listening-statistics board (track, artist or album).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsRowView {
    /// Stable row key (track hash/id, artist name, album key).
    pub key: String,
    /// Primary display title (track title, artist name or album name).
    pub title: String,
    /// Artist subtitle (used by track rows).
    pub artist: String,
    /// Album subtitle (used by track rows).
    pub album: String,
    /// Total effective listening time in milliseconds.
    pub played_ms: u64,
    /// Effective play count.
    pub plays: u64,
}

/// One day's listening activity in the 35-day heatmap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DayActivityView {
    /// Day label such as `2026-12-26` or `12-26`.
    pub day: String,
    /// Effective listening milliseconds that day.
    pub played_ms: u64,
}

/// Listening statistics dashboard snapshot, populated by mm-app (M6-03).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListeningStatsView {
    /// Total effective listening time in milliseconds.
    pub total_ms: u64,
    /// Total effective play count.
    pub total_plays: u64,
    /// Top tracks over the last 7 days.
    pub top_tracks_7d: Vec<StatsRowView>,
    /// Top tracks over all time.
    pub top_tracks_all: Vec<StatsRowView>,
    /// Top artists over the last 7 days.
    pub top_artists_7d: Vec<StatsRowView>,
    /// Top artists over all time.
    pub top_artists_all: Vec<StatsRowView>,
    /// Top albums over the last 7 days.
    pub top_albums_7d: Vec<StatsRowView>,
    /// Top albums over all time.
    pub top_albums_all: Vec<StatsRowView>,
    /// Last 35 days of activity, oldest first (rendered in a 7x5 grid).
    pub heatmap_35d: Vec<DayActivityView>,
    /// 24 hourly buckets of listening activity (`clock_24h.len() == 24`).
    pub clock_24h: Vec<u64>,
    /// True while stats are loading.
    pub loading: bool,
    /// Status, error or export result message.
    pub message: Option<String>,
}

impl ListeningStatsView {
    /// Active top-list rows for `board` (0=tracks, 1=artists, 2=albums) and range.
    pub fn board_rows(&self, board: usize, all_time: bool) -> &[StatsRowView] {
        match (board.min(2), all_time) {
            (0, false) => &self.top_tracks_7d,
            (0, true) => &self.top_tracks_all,
            (1, false) => &self.top_artists_7d,
            (1, true) => &self.top_artists_all,
            (2, false) => &self.top_albums_7d,
            (2, true) => &self.top_albums_all,
            _ => &self.top_tracks_7d,
        }
    }
}

/// Heatmap intensity level `0..=4` for `played_ms` relative to the window max `max_ms`.
///
/// `0` means no listening (or unknown max); positive values are spread across
/// `1..=4` by quarter so the busiest day is always level 4.
pub fn heatmap_level(played_ms: u64, max_ms: u64) -> u8 {
    if played_ms == 0 || max_ms == 0 {
        return 0;
    }
    ((u128::from(played_ms) * 4).div_ceil(u128::from(max_ms))).clamp(1, 4) as u8
}

/// Equalizer tabs, mirroring the plugin (均衡器/音效增强/高级功能).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EqTab {
    /// 31 band sliders.
    #[default]
    Bands,
    /// The 23 effect sliders.
    Effects,
    /// Advanced routing options.
    Advanced,
    /// Local IR convolution spatial effect (M5-09).
    Spatial,
}

impl EqTab {
    /// All tabs in display order.
    pub const ALL: [EqTab; 4] = [
        EqTab::Bands,
        EqTab::Effects,
        EqTab::Advanced,
        EqTab::Spatial,
    ];

    /// Tab title.
    pub const fn title(self) -> &'static str {
        match self {
            EqTab::Bands => "均衡器",
            EqTab::Effects => "音效增强",
            EqTab::Advanced => "高级功能",
            EqTab::Spatial => "空间音效",
        }
    }

    /// Tab for a digit 1..=3 (digit 4 stays a screen shortcut).
    pub fn from_digit(d: u8) -> Option<Self> {
        match d {
            1 => Some(EqTab::Bands),
            2 => Some(EqTab::Effects),
            3 => Some(EqTab::Advanced),
            _ => None,
        }
    }
}

/// One row of the advanced tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvancedKey {
    /// Master EQ switch.
    EqEnabled,
    /// Channel routing mode.
    ChannelMode,
    /// Effect section switch.
    EffectsEnabled,
    /// Dynamic EQ switch.
    DynamicEq,
    /// Dynamic EQ threshold.
    DynThreshold,
    /// Dynamic EQ ratio.
    DynRatio,
    /// Dynamic EQ attack.
    DynAttack,
    /// Dynamic EQ release.
    DynRelease,
    /// Mid/side processing switch.
    MidSide,
    /// Mid gain trim for the focused band.
    MidGain,
    /// Side gain trim for the focused band.
    SideGain,
    /// Linear-phase switch.
    LinearPhase,
    /// Reference profile status.
    Reference,
    /// Drop the captured reference profile.
    ClearReference,
    /// Dither switch.
    Dither,
    /// Dither target bits.
    DitherBits,
    /// Noise shaping switch.
    NoiseShaping,
    /// True-peak limiter switch.
    TruePeak,
    /// True-peak threshold.
    TpThreshold,
    /// True-peak ceiling.
    TpCeiling,
    /// True-peak release.
    TpRelease,
    /// DC filter switch.
    DcFilter,
    /// DC cutoff frequency.
    DcCutoff,
    /// DC filter Q.
    DcQ,
    /// Loudness compensation toggle.
    LoudnessComp,
    /// Export the settings as a share code.
    ShareExport,
    /// Import a share code.
    ShareImport,
    /// Reset everything to defaults.
    ResetAll,
}

impl AdvancedKey {
    /// Display order.
    pub const ALL: [AdvancedKey; 28] = [
        AdvancedKey::EqEnabled,
        AdvancedKey::ChannelMode,
        AdvancedKey::EffectsEnabled,
        AdvancedKey::DynamicEq,
        AdvancedKey::DynThreshold,
        AdvancedKey::DynRatio,
        AdvancedKey::DynAttack,
        AdvancedKey::DynRelease,
        AdvancedKey::MidSide,
        AdvancedKey::MidGain,
        AdvancedKey::SideGain,
        AdvancedKey::LinearPhase,
        AdvancedKey::Reference,
        AdvancedKey::ClearReference,
        AdvancedKey::Dither,
        AdvancedKey::DitherBits,
        AdvancedKey::NoiseShaping,
        AdvancedKey::TruePeak,
        AdvancedKey::TpThreshold,
        AdvancedKey::TpCeiling,
        AdvancedKey::TpRelease,
        AdvancedKey::DcFilter,
        AdvancedKey::DcCutoff,
        AdvancedKey::DcQ,
        AdvancedKey::LoudnessComp,
        AdvancedKey::ShareExport,
        AdvancedKey::ShareImport,
        AdvancedKey::ResetAll,
    ];

    /// Row label.
    pub const fn label(self) -> &'static str {
        match self {
            AdvancedKey::EqEnabled => "均衡器开关",
            AdvancedKey::ChannelMode => "声道模式",
            AdvancedKey::EffectsEnabled => "音效段开关",
            AdvancedKey::DynamicEq => "动态均衡",
            AdvancedKey::DynThreshold => "  动态阈值",
            AdvancedKey::DynRatio => "  压缩比",
            AdvancedKey::DynAttack => "  启动时间",
            AdvancedKey::DynRelease => "  释放时间",
            AdvancedKey::MidSide => "中/侧处理",
            AdvancedKey::MidGain => "中置增益",
            AdvancedKey::SideGain => "侧置增益",
            AdvancedKey::LinearPhase => "线性相位模式",
            AdvancedKey::Reference => "参考曲线",
            AdvancedKey::ClearReference => "  清除参考",
            AdvancedKey::Dither => "抖动输出",
            AdvancedKey::DitherBits => "  目标位深",
            AdvancedKey::NoiseShaping => "  噪声整形",
            AdvancedKey::TruePeak => "真峰值限制",
            AdvancedKey::TpThreshold => "  阈值",
            AdvancedKey::TpCeiling => "  上限",
            AdvancedKey::TpRelease => "  释放",
            AdvancedKey::DcFilter => "低切滤波",
            AdvancedKey::DcCutoff => "  低切频率",
            AdvancedKey::DcQ => "  低切 Q",
            AdvancedKey::LoudnessComp => "响度补偿",
            AdvancedKey::ShareExport => "导出分享码",
            AdvancedKey::ShareImport => "导入分享码",
            AdvancedKey::ResetAll => "全部重置",
        }
    }

    /// Is this row an action button instead of a value?
    pub const fn is_action(self) -> bool {
        matches!(
            self,
            AdvancedKey::ClearReference
                | AdvancedKey::ShareExport
                | AdvancedKey::ShareImport
                | AdvancedKey::ResetAll
        )
    }
}

/// One rendered row of the advanced tab.
#[derive(Debug, Clone)]
pub struct AdvancedItem {
    /// Stable key.
    pub key: AdvancedKey,
    /// Label.
    pub label: &'static str,
    /// Formatted value ("开启", "-30.0 dB", "已捕获", "▸").
    pub value: String,
}

/// Equalizer panel state: everything the plugin's three tabs need.
#[derive(Debug, Clone)]
pub struct EqPanel {
    /// The live settings snapshot.
    pub settings: EqSettings,
    /// Active tab.
    pub tab: EqTab,
    /// Focused band (0..31).
    pub band: usize,
    /// Focused effect slider index into EFFECT_DEFS.
    pub effects_index: usize,
    /// Focused advanced row.
    pub advanced_index: usize,
    /// Preset name being edited, when the preset chip row is in edit mode.
    pub editing_preset: Option<String>,
    /// Share code modal text: Some while the modal is open.
    pub share_buffer: Option<String>,
    /// True when the share modal is collecting an import code.
    pub share_import: bool,
    /// Transient feedback line ("已应用预设：摇滚").
    pub message: Option<String>,
    /// Preset chip cursor into BUILTIN_PRESETS.
    pub preset_index: usize,
    /// Which channel the sliders edit in Left/Right/Independent modes.
    pub editing_channel: usize,
    /// User presets as (id, name), in display order (loaded by mm-app).
    pub custom_presets: Vec<(String, String)>,
    /// Focused custom-preset chip.
    pub custom_index: usize,
}

impl Default for EqPanel {
    fn default() -> Self {
        Self {
            settings: EqSettings::default(),
            tab: EqTab::Bands,
            band: 15,
            effects_index: 0,
            advanced_index: 0,
            editing_preset: None,
            share_buffer: None,
            share_import: false,
            message: None,
            preset_index: 0,
            editing_channel: 0,
            custom_presets: Vec::new(),
            custom_index: 0,
        }
    }
}

impl EqPanel {
    /// Slider array for the channel currently being edited.
    ///
    /// `Left` and `Right` run the shared stereo chain in the DSP (like the
    /// browser plugin's shared `eqNodes`), so they edit `gains`; only
    /// `Independent` has per-channel arrays.
    pub fn gains_mut(&mut self) -> &mut [f32; EQ_BAND_COUNT] {
        match self.settings.channel_mode {
            ChannelMode::Stereo | ChannelMode::Left | ChannelMode::Right => {
                &mut self.settings.gains
            }
            ChannelMode::Independent => {
                if self.editing_channel == 0 {
                    &mut self.settings.left_gains
                } else {
                    &mut self.settings.right_gains
                }
            }
        }
    }

    /// Q array for the channel currently being edited.
    pub fn qs_mut(&mut self) -> &mut [f32; EQ_BAND_COUNT] {
        match self.settings.channel_mode {
            ChannelMode::Stereo | ChannelMode::Left | ChannelMode::Right => {
                &mut self.settings.q_values
            }
            ChannelMode::Independent => {
                if self.editing_channel == 0 {
                    &mut self.settings.left_q_values
                } else {
                    &mut self.settings.right_q_values
                }
            }
        }
    }

    /// Read-only gains array for the channel currently being edited.
    fn edited_gains(&self) -> &[f32; EQ_BAND_COUNT] {
        match self.settings.channel_mode {
            ChannelMode::Stereo | ChannelMode::Left | ChannelMode::Right => &self.settings.gains,
            ChannelMode::Independent => {
                if self.editing_channel == 0 {
                    &self.settings.left_gains
                } else {
                    &self.settings.right_gains
                }
            }
        }
    }

    /// Read-only Q array for the channel currently being edited.
    fn edited_qs(&self) -> &[f32; EQ_BAND_COUNT] {
        match self.settings.channel_mode {
            ChannelMode::Stereo | ChannelMode::Left | ChannelMode::Right => &self.settings.q_values,
            ChannelMode::Independent => {
                if self.editing_channel == 0 {
                    &self.settings.left_q_values
                } else {
                    &self.settings.right_q_values
                }
            }
        }
    }

    /// Gain of a band on the edited channel (dB).
    pub fn band_gain(&self, band: usize) -> f32 {
        let gains = self.edited_gains();
        gains.get(band).copied().unwrap_or(0.0)
    }

    /// Q of a band on the edited channel.
    pub fn band_q(&self, band: usize) -> f32 {
        self.edited_qs()[band % EQ_BAND_COUNT]
    }

    /// The 31 gains used to draw the response curve.
    pub fn curve_gains(&self) -> [f32; EQ_BAND_COUNT] {
        *self.edited_gains()
    }

    /// Move the band cursor by delta (saturating, wrapping at the ends is off).
    pub fn move_band(&mut self, delta: i32) {
        let last = EQ_BAND_COUNT as i32 - 1;
        let next = (self.band as i32 + delta).clamp(0, last);
        self.band = next as usize;
    }

    /// Move the effect cursor by delta.
    pub fn move_effect(&mut self, delta: i32) {
        let last = EFFECT_DEFS.len().saturating_sub(1) as i32;
        let next = (self.effects_index as i32 + delta).clamp(0, last);
        self.effects_index = next as usize;
    }

    /// Move the advanced cursor by delta.
    pub fn move_advanced(&mut self, delta: i32) {
        let last = AdvancedKey::ALL.len() as i32 - 1;
        let next = (self.advanced_index as i32 + delta).clamp(0, last);
        self.advanced_index = next as usize;
    }

    /// Nudge the focused band in GAIN_STEP units, clamped to +/-6 dB.
    pub fn nudge_gain(&mut self, steps: i32) -> f32 {
        let band = self.band.min(EQ_BAND_COUNT - 1);
        let current = self.gains_mut()[band];
        let next = (current + steps as f32 * GAIN_STEP).clamp(GAIN_MIN, GAIN_MAX);
        let next = mm_core::eq::quantise_gain(next);
        self.gains_mut()[band] = next;
        next
    }

    /// Nudge the focused band's Q in Q_STEP units, clamped to 0.1..18.
    pub fn nudge_q(&mut self, steps: i32) -> f32 {
        let band = self.band.min(EQ_BAND_COUNT - 1);
        let current = self.qs_mut()[band];
        let next = (current + steps as f32 * Q_STEP).clamp(Q_MIN, Q_MAX);
        let next = mm_core::eq::quantise_q(next);
        self.qs_mut()[band] = next;
        next
    }

    /// Set one band's gain.
    pub fn set_gain(&mut self, band: usize, gain: f32) {
        let band = band.min(EQ_BAND_COUNT - 1);
        self.gains_mut()[band] = mm_core::eq::quantise_gain(gain.clamp(GAIN_MIN, GAIN_MAX));
    }

    /// Reset the focused band to 0 dB.
    pub fn reset_band(&mut self) {
        self.set_gain(self.band, 0.0);
    }

    /// Reset every band to 0 dB and every Q to the default.
    pub fn reset_bands(&mut self) {
        self.settings.reset_bands();
        self.message = Some("已重置全部频段".to_string());
    }

    /// Cycle the channel routing mode.
    pub fn cycle_channel_mode(&mut self) {
        self.settings.channel_mode = match self.settings.channel_mode {
            ChannelMode::Stereo => ChannelMode::Left,
            ChannelMode::Left => ChannelMode::Right,
            ChannelMode::Right => ChannelMode::Independent,
            ChannelMode::Independent => ChannelMode::Stereo,
        };
    }

    /// Switch the edited channel in independent mode.
    pub fn cycle_editing_channel(&mut self) {
        self.editing_channel = if self.editing_channel == 0 { 1 } else { 0 };
    }

    /// Move the preset chip cursor.
    pub fn cycle_preset(&mut self, delta: i32) {
        if BUILTIN_PRESETS.is_empty() {
            return;
        }
        let len = BUILTIN_PRESETS.len() as i32;
        let next = (self.preset_index as i32 + delta).rem_euclid(len);
        self.preset_index = next as usize;
    }

    /// The preset under the chip cursor.
    pub fn current_preset(&self) -> Option<&'static mm_core::presets::PresetDef> {
        BUILTIN_PRESETS.get(self.preset_index)
    }

    /// The custom preset under the chip cursor.
    pub fn current_custom(&self) -> Option<&(String, String)> {
        self.custom_presets.get(self.custom_index)
    }

    /// Id of the focused custom preset, when any.
    pub fn current_custom_id(&self) -> Option<&str> {
        self.current_custom().map(|(id, _)| id.as_str())
    }

    /// Name of the custom preset with this id.
    pub fn custom_name(&self, id: &str) -> Option<&str> {
        self.custom_presets
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, name)| name.as_str())
    }

    /// Move the custom-preset cursor (wrapping) without changing the settings.
    pub fn move_custom(&mut self, delta: i32) {
        if self.custom_presets.is_empty() {
            self.custom_index = 0;
            return;
        }
        let len = self.custom_presets.len() as i32;
        self.custom_index = (self.custom_index as i32 + delta).rem_euclid(len) as usize;
    }

    /// Apply a preset by key, returning whether it was found.
    pub fn apply_preset(&mut self, key: &str) -> bool {
        if !self.settings.apply_preset(key) {
            return false;
        }
        self.preset_index = BUILTIN_PRESETS
            .iter()
            .position(|p| p.key == key)
            .unwrap_or(self.preset_index);
        let name = preset_by_key(key).map(|p| p.name).unwrap_or("自定义");
        self.message = Some(format!("已应用预设：{name}"));
        true
    }

    /// Point the built-in preset cursor at the applied preset when it names a
    /// built-in one, so the scrolled chip row keeps the selected chip visible
    /// after config load or an `Eq` event.
    pub fn sync_preset_cursor(&mut self) {
        if let Some(index) = BUILTIN_PRESETS
            .iter()
            .position(|preset| preset.key == self.settings.preset)
        {
            self.preset_index = index;
        }
    }

    /// Apply the preset under the chip cursor.
    pub fn apply_current_preset(&mut self) -> bool {
        let Some(preset) = self.current_preset() else {
            return false;
        };
        let key = preset.key;
        self.apply_preset(key)
    }

    /// Display name of a preset key.
    pub fn preset_name(key: &str) -> &'static str {
        preset_by_key(key).map(|p| p.name).unwrap_or("自定义")
    }

    /// Current value of one effect slider (0..100).
    pub fn effect_value(&self, key: &str) -> f32 {
        self.settings.effects().get(key).unwrap_or(0.0)
    }

    /// The effect definition under the cursor.
    pub fn current_effect(&self) -> Option<&'static mm_core::presets::EffectDef> {
        EFFECT_DEFS.get(self.effects_index)
    }

    /// Nudge the focused effect slider by delta points.
    pub fn nudge_effect(&mut self, delta: f32) -> Option<f32> {
        let def = self.current_effect()?;
        let key = def.key;
        let mut effects = self.settings.effects();
        let current = effects.get(key).unwrap_or(def.default_value);
        let next = (current + delta).clamp(0.0, def.max);
        if !effects.set(key, next) {
            return None;
        }
        self.settings.effects_enabled = true;
        self.settings.effects = Some(effects);
        Some(next)
    }

    /// Reset all effect sliders to their defaults.
    pub fn reset_effects(&mut self) {
        self.settings.effects = Some(EffectsSettings::default());
        self.message = Some("已重置全部音效".to_string());
    }

    /// Reset the focused effect slider to its definition's default value.
    pub fn reset_effect(&mut self) {
        let Some(def) = self.current_effect() else {
            return;
        };
        let key = def.key;
        let default = def.default_value;
        let name = def.name;
        let mut effects = self.settings.effects();
        if effects.set(key, default) {
            self.settings.effects = Some(effects);
            self.message = Some(format!("已重置音效：{name}"));
        }
    }

    /// Cycle the focused effect slider through 0 / 25 / 50 / 75 / max.
    pub fn cycle_effect_value(&mut self) {
        let Some(def) = self.current_effect() else {
            return;
        };
        let key = def.key;
        let max = def.max;
        let name = def.name;
        let mut effects = self.settings.effects();
        let current = effects.get(key).unwrap_or(def.default_value);
        let step = (max / 4.0).max(1.0);
        let next = if current >= max {
            0.0
        } else {
            ((current / step).round() * step + step).min(max)
        };
        if effects.set(key, next) {
            self.settings.effects = Some(effects);
            self.settings.effects_enabled = true;
            self.message = Some(format!("{name}：{next:.0}"));
        }
    }

    /// Gain of a band on the channel that is *not* being edited, in
    /// independent mode; `None` in every other channel mode.
    pub fn band_gain_other(&self, band: usize) -> Option<f32> {
        if self.settings.channel_mode != ChannelMode::Independent {
            return None;
        }
        let gains = if self.editing_channel == 0 {
            &self.settings.right_gains
        } else {
            &self.settings.left_gains
        };
        gains.get(band % EQ_BAND_COUNT).copied()
    }

    /// Drop the captured reference profile.
    pub fn clear_reference(&mut self) {
        self.settings.reference_profile = None;
        self.message = Some("已清除参考曲线".to_string());
    }

    /// Visible rows of the advanced tab.
    pub fn advanced_items(&self) -> Vec<AdvancedItem> {
        AdvancedKey::ALL
            .iter()
            .copied()
            .map(|key| AdvancedItem {
                key,
                label: key.label(),
                value: self.advanced_value(key),
            })
            .collect()
    }

    /// The advanced tab's focused row.
    pub fn advanced_key(&self) -> AdvancedKey {
        let idx = self.advanced_index.min(AdvancedKey::ALL.len() - 1);
        AdvancedKey::ALL[idx]
    }

    /// Formatted value for one advanced row.
    pub fn advanced_value(&self, key: AdvancedKey) -> String {
        let s = &self.settings;
        match key {
            AdvancedKey::EqEnabled => on_off(s.enabled),
            AdvancedKey::ChannelMode => match s.channel_mode {
                ChannelMode::Stereo => "立体声",
                ChannelMode::Left => "仅左声道",
                ChannelMode::Right => "仅右声道",
                ChannelMode::Independent => "独立左右",
            }
            .to_string(),
            AdvancedKey::EffectsEnabled => on_off(s.effects_enabled),
            AdvancedKey::DynamicEq => on_off(s.dynamic_eq().enabled),
            AdvancedKey::DynThreshold => format!("{:.1} dB", s.dynamic_eq().threshold),
            AdvancedKey::DynRatio => format!("{:.1} : 1", s.dynamic_eq().ratio),
            AdvancedKey::DynAttack => format!("{:.0} ms", s.dynamic_eq().attack * 1000.0),
            AdvancedKey::DynRelease => format!("{:.0} ms", s.dynamic_eq().release * 1000.0),
            AdvancedKey::MidSide => on_off(s.mid_side_enabled),
            AdvancedKey::MidGain => {
                format!("{:+.1} dB", s.mid_gains[self.band.min(EQ_BAND_COUNT - 1)])
            }
            AdvancedKey::SideGain => {
                format!("{:+.1} dB", s.side_gains[self.band.min(EQ_BAND_COUNT - 1)])
            }
            AdvancedKey::LinearPhase => on_off(s.linear_phase_enabled),
            AdvancedKey::Reference => match &s.reference_profile {
                Some(p) => format!("已捕获 {} 帧 / {} Hz", p.frame_count, p.sample_rate),
                None => "未捕获".to_string(),
            },
            AdvancedKey::ClearReference => "清除 ▸".to_string(),
            AdvancedKey::Dither => on_off(s.dither().enabled),
            AdvancedKey::DitherBits => format!("{} bit", s.dither().target_bits),
            AdvancedKey::NoiseShaping => on_off(s.dither().noise_shaping),
            AdvancedKey::TruePeak => on_off(s.true_peak().enabled),
            AdvancedKey::TpThreshold => format!("{:.1} dBTP", s.true_peak().threshold),
            AdvancedKey::TpCeiling => format!("{:.1} dBTP", s.true_peak().ceiling),
            AdvancedKey::TpRelease => format!("{:.0} ms", s.true_peak().release * 1000.0),
            AdvancedKey::DcFilter => on_off(s.dc_filter().enabled),
            AdvancedKey::DcCutoff => format!("{:.0} Hz", s.dc_filter().cutoff_freq),
            AdvancedKey::DcQ => format!("Q {:.2}", s.dc_filter().q),
            AdvancedKey::LoudnessComp => {
                format!("{:.0}", s.effects().loudness_compensation)
            }
            AdvancedKey::ShareExport => "导出 ▸".to_string(),
            AdvancedKey::ShareImport => "导入 ▸".to_string(),
            AdvancedKey::ResetAll => "重置 ▸".to_string(),
        }
    }

    /// Nudge the focused advanced row by delta (in its natural step).
    pub fn nudge_advanced(&mut self, delta: i32) -> Option<Action> {
        let key = self.advanced_key();
        match key {
            AdvancedKey::EqEnabled => self.settings.enabled = !self.settings.enabled,
            AdvancedKey::EffectsEnabled => {
                self.settings.effects_enabled = !self.settings.effects_enabled
            }
            AdvancedKey::MidSide => {
                self.settings.mid_side_enabled = !self.settings.mid_side_enabled
            }
            AdvancedKey::MidGain => {
                let band = self.band.min(EQ_BAND_COUNT - 1);
                self.settings.mid_gains[band] =
                    (self.settings.mid_gains[band] + delta as f32 * 0.5).clamp(GAIN_MIN, GAIN_MAX);
            }
            AdvancedKey::SideGain => {
                let band = self.band.min(EQ_BAND_COUNT - 1);
                self.settings.side_gains[band] =
                    (self.settings.side_gains[band] + delta as f32 * 0.5).clamp(GAIN_MIN, GAIN_MAX);
            }
            AdvancedKey::LinearPhase => {
                self.settings.linear_phase_enabled = !self.settings.linear_phase_enabled;
            }
            AdvancedKey::ChannelMode => self.cycle_channel_mode(),
            AdvancedKey::DynamicEq => {
                self.with_dynamic_eq(|d| d.enabled = !d.enabled);
            }
            AdvancedKey::DynThreshold => {
                self.with_dynamic_eq(|d| {
                    d.threshold = (d.threshold + delta as f32).clamp(-60.0, 0.0)
                });
            }
            AdvancedKey::DynRatio => {
                self.with_dynamic_eq(|d| d.ratio = (d.ratio + delta as f32).clamp(1.0, 20.0));
            }
            AdvancedKey::DynAttack => {
                self.with_dynamic_eq(|d| {
                    d.attack = (d.attack + delta as f32 * 0.01).clamp(0.001, 0.5);
                });
            }
            AdvancedKey::DynRelease => {
                self.with_dynamic_eq(|d| {
                    d.release = (d.release + delta as f32 * 0.01).clamp(0.01, 2.0);
                });
            }
            AdvancedKey::Dither => self.with_dither(|d| d.enabled = !d.enabled),
            AdvancedKey::DitherBits => {
                self.with_dither(|d| d.target_bits = adjust_bits(d.target_bits, delta));
            }
            AdvancedKey::NoiseShaping => self.with_dither(|d| d.noise_shaping = !d.noise_shaping),
            AdvancedKey::TruePeak => self.with_true_peak(|t| t.enabled = !t.enabled),
            AdvancedKey::TpThreshold => {
                self.with_true_peak(|t| {
                    t.threshold = (t.threshold + delta as f32 * 0.1).clamp(-6.0, 0.0)
                });
            }
            AdvancedKey::TpCeiling => {
                self.with_true_peak(|t| {
                    t.ceiling = (t.ceiling + delta as f32 * 0.1).clamp(-6.0, 0.0)
                });
            }
            AdvancedKey::TpRelease => {
                self.with_true_peak(|t| {
                    t.release = (t.release + delta as f32 * 0.01).clamp(0.01, 1.0)
                });
            }
            AdvancedKey::DcFilter => self.with_dc_filter(|d| d.enabled = !d.enabled),
            AdvancedKey::DcCutoff => {
                self.with_dc_filter(|d| {
                    d.cutoff_freq = (d.cutoff_freq + delta as f32).clamp(1.0, 200.0)
                });
            }
            AdvancedKey::DcQ => {
                self.with_dc_filter(|d| d.q = (d.q + delta as f32 * 0.05).clamp(0.1, 2.0));
            }
            AdvancedKey::LoudnessComp => {
                // This row is the loudnessCompensation effect slider (0..100,
                // 5-point steps like the Effects tab), not the effects-bus
                // relay that EffectsEnabled already controls.
                let mut effects = self.settings.effects();
                effects.loudness_compensation =
                    (effects.loudness_compensation + delta as f32 * 5.0).clamp(0.0, 100.0);
                self.settings.effects = Some(effects);
                self.settings.effects_enabled = true;
            }
            AdvancedKey::Reference
            | AdvancedKey::ClearReference
            | AdvancedKey::ShareExport
            | AdvancedKey::ShareImport
            | AdvancedKey::ResetAll => {
                return None;
            }
        }
        None
    }

    /// Enter on an advanced row: toggles, opens a modal, or resets.
    pub fn activate_advanced(&mut self) -> Option<Action> {
        let key = self.advanced_key();
        match key {
            AdvancedKey::ShareExport => {
                self.share_import = false;
                self.share_buffer = Some(String::new());
                Some(Action::ExportShareCode)
            }
            AdvancedKey::ShareImport => {
                self.share_import = true;
                self.share_buffer = Some(String::new());
                None
            }
            AdvancedKey::ResetAll => {
                self.settings = EqSettings::default();
                self.message = Some("已恢复默认设置".to_string());
                None
            }
            AdvancedKey::ClearReference => {
                self.clear_reference();
                Some(Action::ClearReference)
            }
            AdvancedKey::Reference => None,
            other => self.nudge_advanced(1).map(|_| Action::None).or_else(|| {
                let _ = other;
                None
            }),
        }
    }

    fn with_dynamic_eq(&mut self, f: impl FnOnce(&mut DynamicEqSettings)) {
        let mut d = self.settings.dynamic_eq();
        f(&mut d);
        self.settings.dynamic_eq = Some(d);
    }

    fn with_dither(&mut self, f: impl FnOnce(&mut DitherSettings)) {
        let mut d = self.settings.dither();
        f(&mut d);
        self.settings.dither = Some(d);
    }

    fn with_true_peak(&mut self, f: impl FnOnce(&mut TruePeakSettings)) {
        let mut t = self.settings.true_peak();
        f(&mut t);
        self.settings.true_peak_limiter = Some(t);
    }

    fn with_dc_filter(&mut self, f: impl FnOnce(&mut DcFilterSettings)) {
        let mut d = self.settings.dc_filter();
        f(&mut d);
        self.settings.dc_filter = Some(d);
    }

    /// Toggle the plugin bypass switch.
    pub fn toggle_bypass(&mut self) {
        self.settings.enabled = !self.settings.enabled;
        let state = if self.settings.enabled {
            "开启"
        } else {
            "旁路"
        };
        self.message = Some(format!("均衡器{state}"));
    }

    /// Text for the share-code modal body.
    pub fn set_share_code(&mut self, code: impl Into<String>) {
        self.share_buffer = Some(code.into());
    }

    /// Close the share-code modal.
    pub fn close_share(&mut self) {
        self.share_buffer = None;
        self.share_import = false;
    }

    /// The frequency label for a band, mirroring the plugin's tick labels.
    pub fn frequency_label(band: usize) -> String {
        let f = EQ_FREQUENCIES[band.min(EQ_BAND_COUNT - 1)];
        if f >= 1000.0 {
            let k = f / 1000.0;
            if (k - k.round()).abs() < 0.01 {
                format!("{:.0}k", k)
            } else {
                format!("{k:.1}k")
            }
        } else {
            format!("{f:.0}")
        }
    }

    /// Which bands get a printed label under the slider row (every third).
    pub fn labelled(band: usize) -> bool {
        band.is_multiple_of(3) || band == EQ_BAND_COUNT - 1
    }
}

fn on_off(value: bool) -> String {
    if value {
        "开启".to_string()
    } else {
        "关闭".to_string()
    }
}

fn adjust_bits(bits: u8, delta: i32) -> u8 {
    let next = bits as i32 + delta.signum();
    match next {
        i if i <= 16 => 16,
        i if i >= 32 => 32,
        i => i as u8,
    }
}

/// Settings sections, mirroring the reference app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    /// Device, sample rate, buffer.
    #[default]
    Audio,
    /// Speed, repeat, shuffle.
    Playback,
    /// Roots, scanning.
    Library,
    /// Theme, tick rate, spectrum.
    Ui,
    /// Lyrics options.
    Lyrics,
    /// Provider options.
    Provider,
    /// Key bindings.
    Keys,
    /// Version and credits.
    About,
}

impl SettingsSection {
    /// Sections in order.
    pub const ALL: [SettingsSection; 8] = [
        SettingsSection::Audio,
        SettingsSection::Playback,
        SettingsSection::Library,
        SettingsSection::Ui,
        SettingsSection::Lyrics,
        SettingsSection::Provider,
        SettingsSection::Keys,
        SettingsSection::About,
    ];

    /// Sidebar label.
    pub const fn title(self) -> &'static str {
        match self {
            SettingsSection::Audio => "音频",
            SettingsSection::Playback => "播放",
            SettingsSection::Library => "音乐库",
            SettingsSection::Ui => "界面",
            SettingsSection::Lyrics => "歌词",
            SettingsSection::Provider => "在线服务",
            SettingsSection::Keys => "快捷键",
            SettingsSection::About => "关于",
        }
    }

    /// Next section (wraps).
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Previous section (wraps).
    pub fn prev(self) -> Self {
        let i = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// How a settings row is edited.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingKind {
    /// Boolean toggle.
    Toggle,
    /// Fixed set of choices.
    Choice(Vec<String>),
    /// Numeric value with step.
    Number {
        /// Minimum.
        min: f64,
        /// Maximum.
        max: f64,
        /// Step per key press.
        step: f64,
    },
    /// Free text.
    Text,
    /// Read-only information row.
    Info,
    /// Immediate action row.
    Action,
}

/// One settings row.
#[derive(Debug, Clone)]
pub struct SettingItem {
    /// Which config value this row edits.
    pub key: SettingsKey,
    /// Display label.
    pub label: String,
    /// Edit kind.
    pub kind: SettingKind,
    /// Current value rendered as text.
    pub value: String,
    /// One-line help.
    pub hint: String,
}

/// A single-line text editor used by settings rows, dialogs and playlist names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// Setting this edit will commit to, when it belongs to a settings row.
    pub key: Option<SettingsKey>,
    /// Field label.
    pub label: String,
    /// Current contents.
    pub buffer: String,
    /// Caret position as a char index into `buffer` (never splits a glyph).
    pub cursor: usize,
}

impl TextEdit {
    /// Start editing with the caret at the end.
    pub fn new(
        key: Option<SettingsKey>,
        label: impl Into<String>,
        buffer: impl Into<String>,
    ) -> Self {
        let buffer = buffer.into();
        let cursor = buffer.chars().count();
        Self {
            key,
            label: label.into(),
            buffer,
            cursor,
        }
    }

    /// Byte offset of the caret.
    pub fn cursor_byte(&self) -> usize {
        self.buffer
            .char_indices()
            .nth(self.cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.buffer.len())
    }

    /// Insert one character at the caret.
    pub fn push(&mut self, ch: char) {
        let at = self.cursor_byte();
        self.buffer.insert(at, ch);
        self.cursor += 1;
    }

    /// Insert a string at the caret.
    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.push(ch);
        }
    }

    /// Delete the character before the caret.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.cursor_byte();
        if let Some(prev) = self.buffer[..at].chars().next_back() {
            let start = at - prev.len_utf8();
            self.buffer.replace_range(start..at, "");
            self.cursor -= 1;
        }
    }

    /// Delete the character after the caret.
    pub fn delete(&mut self) {
        let at = self.cursor_byte();
        if at >= self.buffer.len() {
            return;
        }
        if let Some(next) = self.buffer[at..].chars().next() {
            self.buffer.replace_range(at..at + next.len_utf8(), "");
        }
    }

    /// Move the caret left.
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Move the caret right.
    pub fn right(&mut self) {
        let len = self.buffer.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    /// Empty the buffer.
    pub fn clear(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
    }

    /// True when the buffer holds no characters.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

/// Format a float the way the settings file does (no trailing zeros).
pub fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-9 {
        format!("{}", value.round() as i64)
    } else {
        let s = format!("{value:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Parse a repeat mode from its config string.
pub fn repeat_str(mode: RepeatMode) -> &'static str {
    match mode {
        RepeatMode::Off => "off",
        RepeatMode::All => "all",
        RepeatMode::One => "one",
        RepeatMode::Shuffle => "shuffle",
    }
}

/// Parse a repeat mode config string, falling back to `off`.
pub fn repeat_from_str(value: &str) -> RepeatMode {
    match value.trim().to_ascii_lowercase().as_str() {
        "all" | "playlist" => RepeatMode::All,
        "one" | "track" | "single" => RepeatMode::One,
        "shuffle" | "random" | "rnd" => RepeatMode::Shuffle,
        _ => RepeatMode::Off,
    }
}

/// The Chinese label of a repeat mode.
pub fn repeat_label(mode: RepeatMode) -> &'static str {
    match mode {
        RepeatMode::Off => "顺序播放",
        RepeatMode::All => "列表循环",
        RepeatMode::One => "单曲循环",
        RepeatMode::Shuffle => "随机播放",
    }
}

/// Script variant config string.
pub fn script_str(script: ScriptVariant) -> &'static str {
    match script {
        ScriptVariant::Original => "original",
        ScriptVariant::Simplified => "simplified",
        ScriptVariant::Traditional => "traditional",
        ScriptVariant::TraditionalVariants => "traditionalvariants",
        ScriptVariant::TraditionalTw => "traditionaltw",
        ScriptVariant::TraditionalHk => "traditionalhk",
    }
}

/// Parse a script variant config string.
pub fn script_from_str(value: &str) -> ScriptVariant {
    match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "simplified" | "zh-cn" | "cn" | "s" => ScriptVariant::Simplified,
        "traditional" | "zh-tw" | "tw" | "t" => ScriptVariant::Traditional,
        "traditional-variants" | "traditionalvariants" | "variants" | "variant" => {
            ScriptVariant::TraditionalVariants
        }
        "traditional-tw" | "traditionaltw" | "twp" => ScriptVariant::TraditionalTw,
        "traditional-hk" | "traditionalhk" | "hkp" => ScriptVariant::TraditionalHk,
        _ => ScriptVariant::Original,
    }
}

/// Chinese label for a script variant.
pub fn script_label(script: ScriptVariant) -> &'static str {
    match script {
        ScriptVariant::Original => "原始",
        ScriptVariant::Simplified => "简体",
        ScriptVariant::Traditional => "繁体",
        ScriptVariant::TraditionalVariants => "异体繁体",
        ScriptVariant::TraditionalTw => "台湾正体",
        ScriptVariant::TraditionalHk => "香港正体",
    }
}

/// Start-up page choices: every full-page screen plus the merged now-playing
/// page. Tool screens (queue/EQ/settings/account/help/search) open as floating
/// windows and are forced back to Home by restore_plan, so offering them here
/// would be a dead setting.
pub fn start_screen_choices() -> Vec<String> {
    let mut out: Vec<String> = Screen::ALL
        .iter()
        .filter(|screen| !screen.is_tool())
        .map(|screen| screen.key().to_string())
        .collect();
    if !out.iter().any(|key| key == Screen::NowPlaying.key()) {
        out.push(Screen::NowPlaying.key().to_string());
    }
    out
}

/// Normalise the editable `library.extensions` text field.
///
/// Lowercases, strips a leading dot, splits on whitespace / commas / semicolons,
/// drops empties/duplicates and rejects extensions this build cannot decode
/// (single source of truth: `mm_core::formats`). An empty result falls back to
/// the default decodable extension list so clearing the field never means
/// "scan nothing". Use [`parse_extensions_checked`] when the rejected tokens
/// should be reported to the user.
pub fn parse_extensions(value: &str) -> Vec<String> {
    parse_extensions_checked(value).0
}

/// [`parse_extensions`] plus the rejected (undecodable) tokens and a ready
/// Chinese notice for the Settings toast.
pub fn parse_extensions_checked(value: &str) -> (Vec<String>, Vec<String>, Option<String>) {
    let (mut accepted, rejected) = mm_core::formats::split_extensions(value);
    if accepted.is_empty() {
        accepted = Config::default().library.extensions;
    }
    let notice = mm_core::formats::rejection_message(&rejected);
    (accepted, rejected, notice)
}

/// Settings screen state: the active section and its rows.
#[derive(Debug, Clone, Default)]
pub struct SettingsView {
    /// Active section.
    pub section: SettingsSection,
    /// Cursor row.
    pub row: usize,
    /// Rows for the active section.
    pub items: Vec<SettingItem>,
    /// Inline text editor, when a text row is being edited.
    pub editing: Option<TextEdit>,
}

impl SettingsView {
    /// Rebuild the rows for the active section.
    pub fn rebuild(&mut self, config: &Config, keys: &std::collections::BTreeMap<String, String>) {
        self.items = build_section(self.section, config, keys);
        self.row = clamp_index(self.row, self.items.len());
        self.editing = None;
    }

    /// The focused row.
    pub fn current(&self) -> Option<&SettingItem> {
        self.items.get(self.row)
    }

    /// Move the cursor by `delta` rows.
    pub fn move_row(&mut self, delta: i32) {
        let next = (self.row as i64 + i64::from(delta)).max(0) as usize;
        self.row = clamp_index(next, self.items.len());
    }

    /// Apply a left/right value change; returns the edit mm-app must persist.
    pub fn cycle_value(&mut self, delta: i32) -> Option<SettingsEdit> {
        let item = self.items.get_mut(self.row)?;
        let key = item.key.clone();
        match item.kind.clone() {
            SettingKind::Toggle => {
                let on = item.value == "开启";
                item.value = if on { "关闭" } else { "开启" }.to_string();
                Some(SettingsEdit::Set(
                    key,
                    if on { "false" } else { "true" }.to_string(),
                ))
            }
            SettingKind::Choice(options) => {
                if options.is_empty() {
                    return None;
                }
                let index = options
                    .iter()
                    .position(|option| *option == item.value)
                    .unwrap_or(0) as i32;
                let len = options.len() as i32;
                let next = (index + delta).rem_euclid(len) as usize;
                let value = options[next].clone();
                item.value = value.clone();
                Some(SettingsEdit::Set(key, value))
            }
            SettingKind::Number { min, max, step } => {
                let current = item.value.parse::<f64>().unwrap_or(min);
                let mut value = current + f64::from(delta) * step;
                if value < min {
                    value = min;
                }
                if value > max {
                    value = max;
                }
                let text = format_number(value);
                item.value = text.clone();
                Some(SettingsEdit::Set(key, text))
            }
            _ => None,
        }
    }

    /// Start editing the focused row when it is free text.
    pub fn begin_edit(&mut self) {
        let Some(item) = self.items.get(self.row) else {
            return;
        };
        if !matches!(item.kind, SettingKind::Text) {
            return;
        }
        self.editing = Some(TextEdit::new(
            Some(item.key.clone()),
            item.label.clone(),
            item.value.clone(),
        ));
    }

    /// Commit the inline editor, returning the value to persist.
    pub fn commit_edit(&mut self) -> Option<SettingsEdit> {
        let edit = self.editing.take()?;
        let key = edit.key.clone()?;
        if let Some(item) = self.items.iter_mut().find(|item| item.key == key) {
            item.value = edit.buffer.clone();
        }
        Some(SettingsEdit::Set(key, edit.buffer))
    }

    /// Abandon the inline editor.
    pub fn cancel_edit(&mut self) {
        self.editing = None;
    }

    /// True while a text row is being edited.
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }
}

/// Build every row of one settings section from a config snapshot.
pub fn build_section(
    section: SettingsSection,
    config: &Config,
    keys: &std::collections::BTreeMap<String, String>,
) -> Vec<SettingItem> {
    let mut items = Vec::new();
    let mut push = |key: SettingsKey, label: &str, kind: SettingKind, value: String, hint: &str| {
        items.push(SettingItem {
            key,
            label: label.to_string(),
            kind,
            value,
            hint: hint.to_string(),
        });
    };
    match section {
        SettingsSection::Audio => {
            push(
                SettingsKey::OutputDevice,
                "输出设备",
                SettingKind::Text,
                config
                    .audio
                    .device
                    .clone()
                    .unwrap_or_else(|| "自动".to_string()),
                "留空表示跟随系统默认设备",
            );
            push(
                SettingsKey::SampleRate,
                "采样率",
                SettingKind::Choice(vec![
                    "自动".to_string(),
                    "44100".to_string(),
                    "48000".to_string(),
                    "96000".to_string(),
                    "192000".to_string(),
                ]),
                config
                    .audio
                    .sample_rate
                    .map(|rate| rate.to_string())
                    .unwrap_or_else(|| "自动".to_string()),
                "设备不支持时自动回退",
            );
            push(
                SettingsKey::BufferMs,
                "缓冲 (ms)",
                SettingKind::Number {
                    min: 10.0,
                    max: 500.0,
                    step: 5.0,
                },
                config.audio.buffer_ms.to_string(),
                "越小延迟越低，越容易爆音",
            );
            push(
                SettingsKey::Exclusive,
                "独占模式",
                SettingKind::Toggle,
                on_off(config.audio.exclusive),
                if cfg!(windows) {
                    "Windows WASAPI 独占输出；设备被占用或不支持格式时自动回退共享并提示"
                } else if cfg!(target_os = "linux") {
                    "Linux 支持 ALSA hw 独占输出；设备被 PulseAudio/PipeWire 占用时自动回退共享并提示"
                } else {
                    "当前平台仅共享输出（独占仅支持 Windows WASAPI 与 Linux ALSA hw）"
                },
            );
            push(
                SettingsKey::CrossfadeMs,
                "淡入淡出 (ms)",
                SettingKind::Number {
                    min: 0.0,
                    max: 12000.0,
                    step: 100.0,
                },
                config.audio.crossfade_ms.to_string(),
                "0 表示关闭",
            );
            push(
                SettingsKey::Gapless,
                "无缝播放",
                SettingKind::Toggle,
                on_off(config.audio.gapless),
                "专辑内曲目连续播放",
            );
            push(
                SettingsKey::NaturalTransition,
                "自然衔接",
                SettingKind::Toggle,
                on_off(config.audio.natural_transition),
                "按尾部/首部能量包络重叠过渡（不依赖节拍分析）；开启后在曲末替代普通交叉淡化",
            );
            push(
                SettingsKey::NaturalTransitionMs,
                "自然衔接重叠 (ms)",
                SettingKind::Number {
                    min: 0.0,
                    max: 12000.0,
                    step: 100.0,
                },
                config.audio.natural_transition_ms.to_string(),
                "淡入淡出为 0 时自然衔接使用的重叠时长（0 回退 2000 ms）",
            );
            push(
                SettingsKey::StartFadeMs,
                "起播淡入 (ms)",
                SettingKind::Number {
                    min: 0.0,
                    max: 2000.0,
                    step: 5.0,
                },
                config.audio.start_fade_ms.to_string(),
                "新曲/新流从静音淡入的时长，0 关闭",
            );
            push(
                SettingsKey::PauseFadeMs,
                "暂停淡变 (ms)",
                SettingKind::Number {
                    min: 0.0,
                    max: 500.0,
                    step: 5.0,
                },
                config.audio.pause_fade_ms.to_string(),
                "暂停/恢复/停止的淡出淡入时长，0 关闭",
            );
            push(
                SettingsKey::AutoNextOnStreamError,
                "缓冲失败自动下一首",
                SettingKind::Toggle,
                on_off(config.audio.auto_next_on_stream_error),
                "流式重取多次失败后自动切歌；关闭则停在该曲并显示错误",
            );
            push(
                SettingsKey::SpatialEnabled,
                "空间音效 (IR 卷积)",
                SettingKind::Toggle,
                on_off(config.spatial.enabled),
                "本地 WAV/IRS 脉冲响应卷积；关闭时与内置 MoeKoe 链逐位等价",
            );
            push(
                SettingsKey::SpatialWetPercent,
                "空间干湿比 (%)",
                SettingKind::Number {
                    min: 0.0,
                    max: 100.0,
                    step: 5.0,
                },
                format_number(f64::from(config.spatial.wet_percent)),
                "0 = 纯干声直通，100 = 纯卷积湿声",
            );
            let mut spatial_choices = vec!["无".to_string()];
            spatial_choices.extend(config.spatial.presets.iter().map(|p| p.name.clone()));
            let spatial_value = if config.spatial.selected.trim().is_empty() {
                "无".to_string()
            } else {
                config.spatial.selected.clone()
            };
            push(
                SettingsKey::SpatialPreset,
                "空间预置",
                SettingKind::Choice(spatial_choices),
                spatial_value,
                "导入的 IR 预置（≤ 8 秒单声道/立体声/真立体声 WAV/IRS）",
            );
            push(
                SettingsKey::SpatialImportPath,
                "导入 IR 文件",
                SettingKind::Text,
                String::new(),
                "输入本地 WAV/IRS 路径并回车导入为空间预置",
            );
            push(
                SettingsKey::SpatialRename,
                "重命名空间预置",
                SettingKind::Text,
                String::new(),
                "输入新名称并回车，重命名当前选中的空间预置",
            );
            push(
                SettingsKey::SpatialDelete,
                "删除当前空间预置",
                SettingKind::Toggle,
                on_off(false),
                "切换为开即删除当前选中的空间预置（文件与配置项）",
            );
            push(
                SettingsKey::DspEnabled,
                "外部 DSP 引擎",
                SettingKind::Toggle,
                on_off(config.dsp.enabled),
                "加载 dsp-providers/ 中 C ABI 动态库替代内置主链（保留限幅/真峰值/抖动尾链）；失败自动回退",
            );
            push(
                SettingsKey::DspProvider,
                "DSP 插件",
                SettingKind::Text,
                config.dsp.provider.clone(),
                "dsp-providers/ 下的库文件名或路径（moremusic --list-dsp-providers 查看）",
            );
            push(
                SettingsKey::DitherOutput,
                "输出抖动",
                SettingKind::Toggle,
                on_off(config.audio.dither_output),
                "位深转换时加入抖动",
            );
            push(
                SettingsKey::NormalizationGain,
                "音量归一 (dB)",
                SettingKind::Number {
                    min: -24.0,
                    max: 24.0,
                    step: 0.5,
                },
                format_number(f64::from(config.audio.normalization_gain.unwrap_or(0.0))),
                "0 表示关闭",
            );
            push(
                SettingsKey::Key("audio.volume".to_string()),
                "音量 (只读)",
                SettingKind::Info,
                format!(
                    "{:.0}%",
                    (config.audio.volume.clamp(0.0, 1.0) * 100.0).round()
                ),
                "由 +/- 键、静音键或播放条调节；配置文件 audio.volume 只读展示",
            );
            push(
                SettingsKey::SmtcEnabled,
                "Windows SMTC 媒体控制",
                SettingKind::Toggle,
                on_off(config.integration.smtc),
                "启用 Windows 系统媒体传输控制（SMTC）；仅在 Windows 生效，其他平台忽略",
            );
            push(
                SettingsKey::MprisEnabled,
                "Linux MPRIS 媒体控制",
                SettingKind::Toggle,
                on_off(config.integration.mpris),
                "Linux D-Bus MPRIS 媒体控制；仅在 Linux 桌面会话生效，无 D-Bus 会话时自动降级",
            );
            push(
                SettingsKey::CastMuteLocal,
                "投放时本机静音",
                SettingKind::Toggle,
                on_off(config.cast.mute_local),
                "DLNA 投放期间静音本机扬声器输出，断开投放后恢复",
            );
            push(
                SettingsKey::CastRememberDevice,
                "记忆上次投放设备",
                SettingKind::Toggle,
                on_off(config.cast.remember_device),
                "记住上次成功连接的投放设备，方便下次快速重连",
            );
            push(
                SettingsKey::CastDefaultVolume,
                "投放默认音量",
                SettingKind::Number {
                    min: 0.0,
                    max: 100.0,
                    step: 5.0,
                },
                config.cast.default_volume.to_string(),
                "连接投放设备后下发的初始音量百分比（0-100）",
            );
            push(
                SettingsKey::CastDiscoverTimeout,
                "投放设备搜索超时(秒)",
                SettingKind::Number {
                    min: 1.0,
                    max: 15.0,
                    step: 1.0,
                },
                config.cast.discover_timeout_secs.to_string(),
                "SSDP 局域网设备发现等待秒数（1-15）",
            );
            push(
                SettingsKey::Key("action.castScan".to_string()),
                "扫描并选择投放设备",
                SettingKind::Action,
                "▸".to_string(),
                "Enter 打开 DLNA 投放设备选择器并开始搜索（也可按 F6）",
            );
            push(
                SettingsKey::Key("action.castDisconnect".to_string()),
                "断开当前投放",
                SettingKind::Action,
                "▸".to_string(),
                "Enter 断开当前 DLNA 投放并恢复本机播放输出",
            );
        }
        SettingsSection::Playback => {
            push(
                SettingsKey::Speed,
                "播放速度",
                SettingKind::Number {
                    min: 0.1,
                    max: 5.0,
                    step: 0.05,
                },
                format_number(f64::from(config.playback.speed)),
                "不变调变速（0.1–5.0×；1.0× 原样输出；暂停/恢复/停止内置 12ms 平滑淡入淡出）",
            );
            push(
                SettingsKey::Repeat,
                "循环模式",
                SettingKind::Choice(vec![
                    "off".to_string(),
                    "all".to_string(),
                    "one".to_string(),
                    "shuffle".to_string(),
                ]),
                repeat_str(config.playback.repeat).to_string(),
                "顺序 / 列表 / 单曲 / 随机",
            );
            push(
                SettingsKey::Shuffle,
                "随机播放",
                SettingKind::Toggle,
                on_off(config.playback.shuffle),
                "打乱队列顺序",
            );
            push(
                SettingsKey::ResumeOnStart,
                "启动时继续",
                SettingKind::Toggle,
                on_off(config.playback.resume_on_start),
                "恢复上次队列",
            );
            push(
                SettingsKey::RememberPosition,
                "记住进度",
                SettingKind::Toggle,
                on_off(config.playback.remember_position),
                "下次从断点继续",
            );
            push(
                SettingsKey::StopAfterQueue,
                "队列结束停止",
                SettingKind::Toggle,
                on_off(config.playback.stop_after_queue),
                "播放完队列后停止",
            );
            push(
                SettingsKey::SleepTimerMin,
                "定时停止 (分)",
                SettingKind::Number {
                    min: 0.0,
                    max: 180.0,
                    step: 5.0,
                },
                config.playback.sleep_timer_min.to_string(),
                "0 表示关闭",
            );
            push(
                SettingsKey::SleepStopAfterCurrent,
                "本首结束后停止",
                SettingKind::Toggle,
                on_off(config.playback.sleep_stop_after_current),
                "当前曲目播放完后停止（一次性；与睡眠定时搭配）",
            );
        }
        SettingsSection::Library => {
            let roots = config
                .library
                .roots
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("; ");
            push(
                SettingsKey::ScanRoots,
                "音乐目录",
                SettingKind::Text,
                if roots.is_empty() {
                    String::new()
                } else {
                    roots
                },
                "多个目录用 ; 分隔",
            );
            push(
                SettingsKey::Watch,
                "监视目录",
                SettingKind::Toggle,
                on_off(config.library.watch),
                "文件变化时增量更新",
            );
            push(
                SettingsKey::ScanOnStart,
                "启动时扫描",
                SettingKind::Toggle,
                on_off(config.library.scan_on_start),
                "打开程序即扫描",
            );
            push(
                SettingsKey::FollowSymlinks,
                "跟随符号链接",
                SettingKind::Toggle,
                on_off(config.library.follow_symlinks),
                "可能造成循环",
            );
            push(
                SettingsKey::IgnoreHidden,
                "忽略隐藏文件",
                SettingKind::Toggle,
                on_off(config.library.ignore_hidden),
                "以点开头的文件和目录",
            );
            push(
                SettingsKey::Extensions,
                "扫描扩展名",
                SettingKind::Text,
                config.library.extensions.join(" "),
                "小写扩展名，空格或逗号分隔；留空恢复默认",
            );
            push(
                SettingsKey::MinDurationSecs,
                "最短时长 (秒)",
                SettingKind::Number {
                    min: 0.0,
                    max: 600.0,
                    step: 5.0,
                },
                config.library.min_duration_secs.to_string(),
                "过滤提示音等短音频",
            );
            push(
                SettingsKey::PruneMissing,
                "扫描后清理缺失曲目",
                SettingKind::Toggle,
                on_off(config.library.prune_missing),
                "文件被删除后，下次扫描把它从资料库移除",
            );
            push(
                SettingsKey::IndexEmbeddedLyrics,
                "索引内嵌歌词",
                SettingKind::Toggle,
                on_off(config.library.index_embedded_lyrics),
                "扫描时把 USLT/UNSYNCEDLYRICS 写入曲库缓存；关闭则按需读取文件",
            );
            push(
                SettingsKey::Key("action.rescan".to_string()),
                "立即扫描",
                SettingKind::Action,
                "▸".to_string(),
                "Enter 开始扫描音乐库",
            );
            push(
                SettingsKey::Key("action.backupExport".to_string()),
                "导出备份",
                SettingKind::Action,
                "▸".to_string(),
                "Enter 导出备份 JSON（设置 + 扫描根目录 + 歌单/收藏/历史/评分；不含登录态与缓存）",
            );
            push(
                SettingsKey::Key("action.backupImport".to_string()),
                "恢复备份",
                SettingKind::Action,
                "▸".to_string(),
                "Enter 输入备份文件路径（兼容 v1；v2 含设置与扫描根目录）",
            );
        }
        SettingsSection::Ui => {
            push(
                SettingsKey::Theme,
                "主题",
                SettingKind::Choice(THEME_KEYS.iter().map(|key| (*key).to_string()).collect()),
                config.ui.theme.clone(),
                "default / light / moekoe / mono",
            );
            push(
                SettingsKey::TickMs,
                "刷新间隔 (ms)",
                SettingKind::Number {
                    min: 50.0,
                    max: 1000.0,
                    step: 50.0,
                },
                config.ui.tick_ms.to_string(),
                "越小越流畅，CPU 越高",
            );
            push(
                SettingsKey::Spectrum,
                "频谱显示",
                SettingKind::Toggle,
                on_off(config.ui.spectrum),
                "实时频谱柱",
            );
            push(
                SettingsKey::CoverMode,
                "封面渲染",
                SettingKind::Choice(
                    mm_core::COVER_MODES
                        .iter()
                        .map(|mode| (*mode).to_string())
                        .collect(),
                ),
                config.ui.cover_mode.clone(),
                "auto 自动探测终端能力；iterm2 需终端支持",
            );
            push(
                SettingsKey::ShowHints,
                "显示快捷键",
                SettingKind::Toggle,
                on_off(config.ui.show_hints),
                "底栏提示行",
            );
            push(
                SettingsKey::Sidebar,
                "显示侧栏",
                SettingKind::Toggle,
                on_off(config.ui.sidebar),
                "EchoMusic 式左侧导航（80 列以上）",
            );
            push(
                SettingsKey::ScrollLines,
                "滚动行数",
                SettingKind::Number {
                    min: 1.0,
                    max: 20.0,
                    step: 1.0,
                },
                config.ui.scroll_lines.to_string(),
                "列表冗余滚动",
            );
            push(
                SettingsKey::RestoreScreen,
                "恢复上次界面",
                SettingKind::Toggle,
                on_off(config.ui.restore_screen),
                "启动时回到上次屏幕",
            );
            push(
                SettingsKey::EqCurve,
                "EQ 曲线叠加",
                SettingKind::Toggle,
                on_off(config.ui.eq_curve),
                "在频谱上绘制均衡曲线",
            );
            push(
                SettingsKey::StartScreen,
                "启动界面",
                SettingKind::Choice(start_screen_choices()),
                config.ui.start_screen.clone(),
                "启动时的页面（工具浮窗不能作为起始页）",
            );
            push(
                SettingsKey::Sort,
                "默认排序",
                SettingKind::Choice(
                    SortKey::ALL
                        .iter()
                        .map(|key| key.slug().to_string())
                        .collect(),
                ),
                config.ui.sort.slug().to_string(),
                "曲库列表的初始排序（o 键可临时切换）",
            );
            push(
                SettingsKey::Mouse,
                "鼠标操作",
                SettingKind::Toggle,
                on_off(config.ui.mouse),
                "捕获鼠标点击与滚轮（终端文本选择用 --no-mouse）",
            );
        }
        SettingsSection::Lyrics => {
            push(
                SettingsKey::LyricsOffsetMs,
                "歌词偏移 (ms)",
                SettingKind::Number {
                    min: -5000.0,
                    max: 5000.0,
                    step: 50.0,
                },
                config.lyrics.offset_ms.to_string(),
                "正值让歌词提前 · 调整后立即生效",
            );
            push(
                SettingsKey::LyricsScript,
                "歌词字形",
                SettingKind::Choice(
                    ScriptVariant::ALL
                        .iter()
                        .map(|variant| script_str(*variant).to_string())
                        .collect(),
                ),
                script_str(config.lyrics.script).to_string(),
                "原始 / 简体 / 繁体 / 异体繁体 / 台湾正体 / 香港正体（OpenCC）· 立即生效",
            );
            push(
                SettingsKey::ShowTranslation,
                "显示翻译",
                SettingKind::Toggle,
                on_off(config.lyrics.show_translation),
                "双语歌词第二行",
            );
            push(
                SettingsKey::ShowRomanization,
                "显示音译",
                SettingKind::Toggle,
                on_off(config.lyrics.show_romanization),
                "KRC 音译 / 增强 LRC 逐字副行（歌词页与正在播放页一致）",
            );
            push(
                SettingsKey::FilterRegex,
                "歌词过滤正则",
                SettingKind::Text,
                config.lyrics.filter_regex.clone(),
                "隐藏匹配行（如 作词|作曲|版权）；留空关闭，非法正则会在保存时提示",
            );
            push(
                SettingsKey::LyricsTheme,
                "歌词配色",
                SettingKind::Choice(vec![
                    "theme".to_string(),
                    "high-contrast".to_string(),
                    "warm".to_string(),
                    "mono".to_string(),
                ]),
                config.lyrics.theme.clone(),
                "跟随主题 / 高对比 / 暖色 / 单色",
            );
            push(
                SettingsKey::Karaoke,
                "逐字高亮",
                SettingKind::Toggle,
                on_off(config.lyrics.karaoke),
                "KRC 逐字效果",
            );
            push(
                SettingsKey::PreferEmbedded,
                "优先内嵌歌词",
                SettingKind::Toggle,
                on_off(config.lyrics.prefer_embedded),
                "标签优先于在线歌词",
            );
            push(
                SettingsKey::ScanSidecar,
                "扫描同目录歌词",
                SettingKind::Toggle,
                on_off(config.lyrics.scan_sidecar),
                "lrc 文件",
            );
            push(
                SettingsKey::FetchOnlineLyrics,
                "在线获取歌词",
                SettingKind::Toggle,
                on_off(config.lyrics.fetch_online),
                "本地无同步歌词时到酷狗查找",
            );
            push(
                SettingsKey::SaveOnlineLyrics,
                "回写歌词文件",
                SettingKind::Toggle,
                on_off(config.lyrics.save_online),
                "保存到音频同目录，不覆盖已有文件",
            );
        }
        SettingsSection::Provider => {
            push(
                SettingsKey::ProviderEnabled,
                "启用在线音乐",
                SettingKind::Toggle,
                on_off(config.provider.enabled),
                "搜索、排行与歌单",
            );
            push(
                SettingsKey::Key("provider.platform".to_string()),
                "客户端平台 (只读)",
                SettingKind::Info,
                format!(
                    "{} ({})",
                    config.provider.platform.label(),
                    config.provider.platform.slug()
                ),
                "仅 config.toml 的 provider.platform 可改（standard / lite），设置页只读",
            );
            push(
                SettingsKey::ProviderQuality,
                "音质",
                SettingKind::Choice(vec![
                    "standard".to_string(),
                    "high".to_string(),
                    "lossless".to_string(),
                    "hires".to_string(),
                ]),
                config.provider.quality.clone(),
                "标准 / 高品 / 无损 / Hi-Res",
            );
            push(
                SettingsKey::ProviderPageSize,
                "每页数量",
                SettingKind::Number {
                    min: 10.0,
                    max: 100.0,
                    step: 10.0,
                },
                config.provider.page_size.to_string(),
                "搜索结果分页大小",
            );
            push(
                SettingsKey::ProviderTimeoutSecs,
                "超时 (秒)",
                SettingKind::Number {
                    min: 5.0,
                    max: 60.0,
                    step: 5.0,
                },
                config.provider.timeout_secs.to_string(),
                "网络请求超时",
            );
            push(
                SettingsKey::StreamCacheSecs,
                "流缓存 (秒)",
                SettingKind::Number {
                    min: 60.0,
                    max: 3600.0,
                    step: 60.0,
                },
                config.provider.stream_cache_secs.to_string(),
                "直链有效期缓存",
            );
            push(
                SettingsKey::ProviderCookie,
                "Cookie",
                SettingKind::Text,
                config.provider.cookie.clone().unwrap_or_default(),
                "登录态，留空为游客",
            );
            push(
                SettingsKey::ProviderProxy,
                "代理",
                SettingKind::Text,
                config.provider.proxy.clone().unwrap_or_default(),
                "http://127.0.0.1:7890",
            );
        }
        SettingsSection::Keys => {
            push(
                SettingsKey::Key("keys.section.global".to_string()),
                "全局快捷键（按上下文分组）",
                SettingKind::Info,
                format!("{} 项", crate::keymap::DEFAULT_BINDINGS.len()),
                "下列绑定均在全局上下文生效；Enter 编辑写入 [keys] override，留空恢复默认",
            );
            for (action, default_key) in crate::keymap::DEFAULT_BINDINGS {
                let effective = keys
                    .get(*action)
                    .cloned()
                    .unwrap_or_else(|| (*default_key).to_string());
                let overridden = keys.get(*action).is_some_and(|value| value != default_key);
                push(
                    SettingsKey::Key((*action).to_string()),
                    action,
                    SettingKind::Text,
                    effective,
                    &format!(
                        "全局 · 默认 {default_key}{} · Enter 编辑，支持 Ctrl/Shift 组合；留空恢复默认",
                        if overridden { " · 已重绑" } else { "" }
                    ),
                );
            }
        }
        SettingsSection::About => {
            push(
                SettingsKey::Key("about.version".to_string()),
                "版本",
                SettingKind::Info,
                env!("CARGO_PKG_VERSION").to_string(),
                "",
            );
            push(
                SettingsKey::Key("about.engine".to_string()),
                "音频引擎",
                SettingKind::Info,
                "mm-audio (cpal + symphonia)".to_string(),
                "",
            );
            push(
                SettingsKey::Key("about.dsp".to_string()),
                "DSP",
                SettingKind::Info,
                "31 段均衡器 + 23 项音效".to_string(),
                "",
            );
            push(
                SettingsKey::Key("about.license".to_string()),
                "许可",
                SettingKind::Info,
                "GPL-3.0-or-later".to_string(),
                "",
            );
            push(
                SettingsKey::UpdateCheckOnStart,
                "启动时自动检查更新",
                SettingKind::Toggle,
                on_off(config.integration.update_check_on_start),
                "查询 GitHub Releases latest，失败不影响启动；不自动下载或替换二进制",
            );
            push(
                SettingsKey::Key("action.checkUpdate".to_string()),
                "检查更新",
                SettingKind::Action,
                "▸".to_string(),
                "查询 GitHub Releases 最新正式版并显示发布说明",
            );
        }
    }
    items
}

/// Source input mode of the external playlist import modal (M6-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportSourceKind {
    /// A playlist share URL (NetEase Cloud Music / QQ / Kugou).
    #[default]
    Url,
    /// Pasted plain-text lines (e.g. `歌名 - 歌手`).
    Text,
    /// Path to a local text/playlist file (mm-app reads it).
    FilePath,
}

impl ImportSourceKind {
    /// Chinese label for the selector row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Url => "分享链接",
            Self::Text => "纯文本",
            Self::FilePath => "文件路径",
        }
    }

    const ALL: [Self; 3] = [Self::Url, Self::Text, Self::FilePath];
}

/// Conflict policy when creating or writing a playlist (M6-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportConflictPolicy {
    /// Append into an existing playlist with the same name.
    AppendExisting,
    /// Create a new playlist with an automatically de-duplicated name.
    #[default]
    RenameNew,
}

impl ImportConflictPolicy {
    /// Chinese label for the policy row.
    pub const fn label(self) -> &'static str {
        match self {
            Self::AppendExisting => "追加到同名歌单",
            Self::RenameNew => "自动重命名新建",
        }
    }
}

/// Per-row match status in the import preview.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ImportItemStatus {
    /// Not matched yet (or awaiting match).
    #[default]
    Pending,
    /// Matched to a Kugou track.
    Matched,
    /// Could not be matched; payload is the reason/summary.
    Unmatched(String),
}

/// One row of the external playlist import preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPreviewItem {
    /// Source track title.
    pub title: String,
    /// Source artist name.
    pub artist: String,
    /// Matched Kugou track title, when matched.
    pub matched_title: Option<String>,
    /// Matched Kugou artist name, when matched.
    pub matched_artist: Option<String>,
    /// Match status.
    pub status: ImportItemStatus,
}

/// Focusable control inside `PlaylistImportModal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistImportFocus {
    /// Source-kind selector row.
    #[default]
    SourceKind,
    /// Source text input area.
    Input,
    /// Target playlist selector (new vs existing).
    Target,
    /// New playlist name field (only present when creating a new playlist).
    PlaylistName,
    /// Conflict policy selector (only present when creating a new playlist).
    ConflictPolicy,
    /// Primary action button (开始 / 确认写入).
    Button,
}

/// Stage of the external playlist import workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlaylistImportStage {
    /// Editing source options before starting.
    #[default]
    Input,
    /// Parsing / matching is running in mm-app.
    Working,
    /// Match preview is ready for review and commit.
    Preview,
    /// Committing matched tracks to the local library.
    Committing,
    /// Commit finished (summary in `message`); Enter/Esc closes.
    Done,
}

/// External playlist import modal state (M6-04).
///
/// Text editing model: simple end-of-buffer editing (`push`, `backspace`,
/// `insert_text`, `clear_input`) — the caret is always after the last character.
///
/// Selection model: `selected` is the position **within `visible_indices()`**
/// (i.e. the filtered list when `show_unmatched_only` is on), never a raw index
/// into `items`. `offset` is the scroll offset into the filtered list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistImportModal {
    /// Active async task id (0 before the first task starts). mm-app assigns and
    /// updates this when a `Start` action is accepted.
    pub task_id: u64,
    /// Current workflow stage.
    pub stage: PlaylistImportStage,
    /// Source input kind.
    pub source_kind: ImportSourceKind,
    /// Source text buffer (URL, multi-line plain text, or file path).
    pub input: String,
    /// `None` = create a new playlist using `playlist_name`; `Some(id)` = target
    /// existing playlist with database id `id`.
    pub target_existing_id: Option<i64>,
    /// Display name of `target_existing_id` (cached for widget rendering).
    pub target_existing_name: Option<String>,
    /// New playlist name (used when `target_existing_id` is `None`).
    pub playlist_name: String,
    /// True while the playlist-name field has keyboard focus.
    pub name_editing: bool,
    /// Conflict policy when creating a playlist.
    pub conflict_policy: ImportConflictPolicy,
    /// Preview rows (all parsed/matched items).
    pub items: Vec<ImportPreviewItem>,
    /// Cursor position in the filtered `visible_indices()` list.
    pub selected: usize,
    /// Top row of the preview scroll window in filtered-list coordinates.
    pub offset: usize,
    /// When true, only unmatched items appear in the preview list.
    pub show_unmatched_only: bool,
    /// Focused control.
    pub focus: PlaylistImportFocus,
    /// Completed progress count during Working/Committing.
    pub done: usize,
    /// Total item count for progress (0 when indeterminate).
    pub total: usize,
    /// Number of matched items so far.
    pub matched_count: usize,
    /// Number of unmatched items so far.
    pub unmatched_count: usize,
    /// Set to true when a cancel was requested for the running task.
    pub cancel_requested: bool,
    /// Status / error / summary message shown in the modal.
    pub message: Option<String>,
}

impl Default for PlaylistImportModal {
    fn default() -> Self {
        Self {
            task_id: 0,
            stage: PlaylistImportStage::Input,
            source_kind: ImportSourceKind::Url,
            input: String::new(),
            target_existing_id: None,
            target_existing_name: None,
            playlist_name: "外部歌单导入".to_string(),
            name_editing: false,
            conflict_policy: ImportConflictPolicy::default(),
            items: Vec::new(),
            selected: 0,
            offset: 0,
            show_unmatched_only: false,
            focus: PlaylistImportFocus::SourceKind,
            done: 0,
            total: 0,
            matched_count: 0,
            unmatched_count: 0,
            cancel_requested: false,
            message: None,
        }
    }
}

impl PlaylistImportModal {
    /// Build a fresh modal on the `Input` stage targeting a new playlist.
    ///
    /// `playlists` is accepted for convenience at call sites; the default target
    /// is always a new playlist (`target_existing_id = None`).
    pub fn new(_playlists: &[(i64, String)]) -> Self {
        Self::default()
    }

    fn focus_order(&self) -> Vec<PlaylistImportFocus> {
        match self.stage {
            PlaylistImportStage::Input => {
                let mut order = vec![
                    PlaylistImportFocus::SourceKind,
                    PlaylistImportFocus::Input,
                    PlaylistImportFocus::Target,
                ];
                if self.target_existing_id.is_none() {
                    order.push(PlaylistImportFocus::PlaylistName);
                    order.push(PlaylistImportFocus::ConflictPolicy);
                }
                order.push(PlaylistImportFocus::Button);
                order
            }
            PlaylistImportStage::Preview => {
                let mut order = vec![PlaylistImportFocus::Target];
                if self.target_existing_id.is_none() {
                    order.push(PlaylistImportFocus::PlaylistName);
                    order.push(PlaylistImportFocus::ConflictPolicy);
                }
                order.push(PlaylistImportFocus::Button);
                order
            }
            _ => vec![self.focus],
        }
    }

    /// Cycle focus forward (`Tab`) or backward (`BackTab`) among visible fields.
    pub fn move_focus(&mut self, forward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let current = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let len = order.len();
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        self.focus = order[next];
        self.name_editing = self.focus == PlaylistImportFocus::PlaylistName;
    }

    /// Set focus to a specific control and sync `name_editing`.
    pub fn set_focus(&mut self, focus: PlaylistImportFocus) {
        self.focus = focus;
        self.name_editing = focus == PlaylistImportFocus::PlaylistName;
    }

    /// Cycle source kind (`Url` -> `Text` -> `FilePath`).
    pub fn cycle_source_kind(&mut self, delta: i32) {
        let len = ImportSourceKind::ALL.len() as i32;
        let idx = ImportSourceKind::ALL
            .iter()
            .position(|k| *k == self.source_kind)
            .unwrap_or(0) as i32;
        self.source_kind = ImportSourceKind::ALL[(idx + delta).rem_euclid(len) as usize];
    }

    /// Toggle the conflict policy.
    pub fn cycle_conflict_policy(&mut self, _delta: i32) {
        self.conflict_policy = match self.conflict_policy {
            ImportConflictPolicy::AppendExisting => ImportConflictPolicy::RenameNew,
            ImportConflictPolicy::RenameNew => ImportConflictPolicy::AppendExisting,
        };
    }

    /// Cycle between `新建歌单` (`None`) and the playlists in `playlists` (`Some(id)`).
    ///
    /// Updates `target_existing_name` so the renderer never needs a lookup, and
    /// keeps `focus` on a visible field when the name/policy rows appear or hide.
    pub fn cycle_target(&mut self, playlists: &[(i64, String)], delta: i32) {
        let total = playlists.len() + 1;
        let current = match self.target_existing_id {
            None => 0,
            Some(id) => playlists
                .iter()
                .position(|(pid, _)| *pid == id)
                .map_or(0, |pos| pos + 1),
        };
        let next = (current as i32 + delta).rem_euclid(total as i32) as usize;
        if next == 0 {
            self.target_existing_id = None;
            self.target_existing_name = None;
        } else if let Some((id, name)) = playlists.get(next - 1) {
            self.target_existing_id = Some(*id);
            self.target_existing_name = Some(name.clone());
        }
        self.clamp_focus_to_visible();
    }

    fn clamp_focus_to_visible(&mut self) {
        let order = self.focus_order();
        if !order.contains(&self.focus) {
            self.set_focus(PlaylistImportFocus::Target);
        }
        self.name_editing = self.focus == PlaylistImportFocus::PlaylistName;
    }

    /// Append text to the source input buffer (supports multi-line paste).
    pub fn insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        self.input.push_str(&normalized);
    }

    /// Append one character to the source input buffer.
    pub fn push_input_char(&mut self, ch: char) {
        self.input.push(ch);
    }

    /// Delete the last character from the source input buffer.
    pub fn backspace_input(&mut self) {
        self.input.pop();
    }

    /// Clear the entire source input buffer (`Ctrl+U`).
    pub fn clear_input(&mut self) {
        self.input.clear();
    }

    /// Filtered item indices into `items` (respects `show_unmatched_only`).
    pub fn visible_indices(&self) -> Vec<usize> {
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                !self.show_unmatched_only || matches!(item.status, ImportItemStatus::Unmatched(_))
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// Clamp `selected`/`offset` to the filtered list length.
    pub fn clamp_preview_selection(&mut self) {
        let len = self.visible_indices().len();
        self.selected = clamp_index(self.selected, len);
        self.offset = self.offset.min(self.selected).min(len.saturating_sub(1));
        if len == 0 {
            self.offset = 0;
        }
    }

    /// Move preview selection by `delta` rows within the filtered list.
    pub fn move_selected(&mut self, delta: i32) {
        let len = self.visible_indices().len();
        let next = (self.selected as i64 + i64::from(delta)).max(0) as usize;
        self.selected = clamp_index(next, len);
    }

    /// Toggle the unmatched-only filter and clamp `selected` into the new list.
    pub fn toggle_unmatched_filter(&mut self) {
        self.show_unmatched_only = !self.show_unmatched_only;
        self.offset = 0;
        self.clamp_preview_selection();
    }

    /// Target row label for the renderer (`新建歌单 [...]` or `已有歌单 ...`).
    pub fn target_display(&self) -> String {
        match self.target_existing_id {
            Some(id) => {
                let name = self
                    .target_existing_name
                    .clone()
                    .unwrap_or_else(|| format!("#{id}"));
                format!("已有歌单 {name} (id {id})")
            }
            None => format!("新建歌单 [{}]", self.playlist_name),
        }
    }
}

/// One discovered DLNA renderer row (M6-07).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CastDeviceView {
    /// Renderer identifier (UDN/USN) used by `CastAction::Connect`.
    pub id: String,
    /// Friendly device name (e.g. TV model name).
    pub name: String,
    /// Model / manufacturer label.
    pub model: String,
    /// Base HTTP URL / location on the LAN (display only).
    pub location: String,
}

/// Connection phase of the DLNA cast session (M6-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CastUiPhase {
    /// Not casting (local playback).
    #[default]
    Disconnected,
    /// Searching for renderers.
    Discovering,
    /// Connecting to the selected renderer.
    Connecting,
    /// Actively casting audio.
    Playing,
    /// Cast session paused on the renderer.
    Paused,
    /// Cast session failed; details in `CastView::message`.
    Error,
}

/// Cast picker and status view model (M6-07).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastView {
    /// Whether the cast picker modal is open.
    pub picker_open: bool,
    /// True while SSDP discovery is running.
    pub scanning: bool,
    /// Discovered renderers.
    pub devices: Vec<CastDeviceView>,
    /// Selected row index into `devices` (clamped on render/navigation).
    pub selected: usize,
    /// Current cast session phase.
    pub phase: CastUiPhase,
    /// Active renderer id when connected.
    pub device_id: Option<String>,
    /// Active renderer display name when connected (shown in the status bar).
    pub device_name: Option<String>,
    /// Renderer volume 0..=100 (defaults to 50).
    pub volume: u8,
    /// Status or error message for the picker.
    pub message: Option<String>,
}

impl Default for CastView {
    fn default() -> Self {
        Self {
            picker_open: false,
            scanning: false,
            devices: Vec::new(),
            selected: 0,
            phase: CastUiPhase::Disconnected,
            device_id: None,
            device_name: None,
            volume: 50,
            message: None,
        }
    }
}

/// What a modal dialog is asking about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogKind {
    /// Leave the player.
    Quit,
    /// Empty the play queue.
    ClearQueue,
    /// Delete one playlist by id.
    DeletePlaylist(i64),
    /// Rename one playlist by id.
    RenamePlaylist(i64),
    /// Remove one track from the playlist that opened the dialog.
    RemoveTrack { track: TrackTarget, playlist: i64 },
    /// Remove unsupported-format rows from the library index only.
    RemoveUnsupported,
    /// Start a library rescan.
    Rescan,
    /// Sign out and delete saved credentials.
    Logout,
    /// Sign out but KEEP credentials in the saved account list.
    LogoutKeep,
    /// Import account token / Cookie text or a JSON file path.
    ImportToken,
    /// Delete one saved account's credentials from the saved list by userid.
    RemoveSavedAccount(u64),
    /// Import a backup archive (mm-app performs the file read).
    ImportBackup,
    /// Import an .m3u / .m3u8 / .pls playlist file.
    ImportPlaylist,
    /// Export a local playlist by id.
    ExportPlaylist(i64),
    /// Create a playlist from a typed name.
    CreatePlaylist,
    /// Ask for library folders to scan (also used on first run).
    AddLibraryRoot,
    /// Pick which playlist a track joins.
    PickPlaylist {
        track: TrackTarget,
        playlists: Vec<i64>,
    },
    /// Remove one entry from the play queue.
    RemoveQueueEntry(usize),
    /// Save the current EQ as a custom preset with a typed name.
    SaveCustomPreset,
    /// Rename the focused custom preset to a typed name.
    RenameCustomPreset,
    /// Delete one custom EQ preset by id.
    DeleteCustomPreset(String),
    /// Reset the whole equalizer to its defaults.
    ResetEq,
    /// EQ share code import/export.
    ShareCode,
    /// Non-fatal error report.
    Error,
    /// Plain information.
    Info,
}

/// A modal dialog with focusable buttons and an optional text field.
#[derive(Debug, Clone)]
pub struct DialogState {
    /// What the dialog asks about.
    pub kind: DialogKind,
    /// Window title.
    pub title: String,
    /// Body text (may contain newlines).
    pub message: String,
    /// Button labels, last one is the confirming button.
    pub buttons: Vec<String>,
    /// Focused button index.
    pub focus: usize,
    /// Optional text field shown above the buttons.
    pub input: Option<TextEdit>,
    /// Selectable rows for chooser dialogs (the playlist picker).
    pub options: Vec<String>,
    /// Focused option row.
    pub option: usize,
}

impl DialogState {
    /// Build a dialog from raw parts.
    pub fn new(
        kind: DialogKind,
        title: impl Into<String>,
        message: impl Into<String>,
        buttons: Vec<String>,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            message: message.into(),
            buttons,
            focus: 0,
            input: None,
            options: Vec::new(),
            option: 0,
        }
    }

    /// A cancel/confirm dialog with the confirm button focused last.
    pub fn confirm(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(
            DialogKind::Info,
            title,
            message,
            vec!["取消".to_string(), "确定".to_string()],
        )
    }

    /// The quit confirmation.
    pub fn quit() -> Self {
        Self::new(
            DialogKind::Quit,
            "退出 MoreMusic",
            "确定要退出播放器吗？播放进度会被保存。",
            vec!["取消".to_string(), "退出".to_string()],
        )
    }

    /// The clear-queue confirmation.
    pub fn clear_queue() -> Self {
        Self::new(
            DialogKind::ClearQueue,
            "清空队列",
            "队列中的曲目会被移除，正在播放的曲目不会停止。",
            vec!["取消".to_string(), "清空".to_string()],
        )
    }

    /// The playlist deletion confirmation.
    pub fn delete_playlist(id: i64, name: &str) -> Self {
        Self::new(
            DialogKind::DeletePlaylist(id),
            "删除播放列表",
            format!("确定删除「{name}」吗？其中的曲目不会被删除。"),
            vec!["取消".to_string(), "删除".to_string()],
        )
    }

    /// The custom EQ preset deletion confirmation.
    pub fn delete_custom_preset(id: &str, name: &str) -> Self {
        Self::new(
            DialogKind::DeleteCustomPreset(id.to_string()),
            "删除自定义预设",
            format!("确定删除预设「{name}」吗？删除后无法恢复。"),
            vec!["取消".to_string(), "删除".to_string()],
        )
    }

    /// The equalizer reset-all confirmation.
    pub fn reset_eq() -> Self {
        Self::new(
            DialogKind::ResetEq,
            "重置均衡器",
            "将均衡器、音效、动态 EQ、低切、抖动与真峰值设置恢复为默认值？",
            vec!["取消".to_string(), "重置".to_string()],
        )
    }

    /// Confirm removal of a track from an open playlist.
    pub fn remove_track(track: &Track, playlist: &PlaylistOpen) -> Option<Self> {
        Some(Self::new(
            DialogKind::RemoveTrack {
                track: TrackTarget::of(track)?,
                playlist: playlist.id,
            },
            "移出播放列表",
            format!("将「{}」移出歌单「{}」？", track.title, playlist.name),
            vec!["取消".to_string(), "移出".to_string()],
        ))
    }

    /// The rescan confirmation.
    pub fn rescan() -> Self {
        Self::new(
            DialogKind::Rescan,
            "重新扫描",
            "扫描期间界面仍可操作，已存在的曲目会增量更新。",
            vec!["取消".to_string(), "开始扫描".to_string()],
        )
    }

    /// The delete-credentials logout confirmation.
    ///
    /// Confirming removes the current account from the saved credentials store
    /// and signs out (`LoginAction::Logout`).
    pub fn logout() -> Self {
        Self::new(
            DialogKind::Logout,
            "退出登录",
            "退出并删除该账号已保存的登录凭据，之后需要重新扫码或短信验证才能登录（本地资料库与设置不受影响）。若只想临时切出请用保留账号退出。",
            vec!["取消".to_string(), "退出登录".to_string()],
        )
    }

    /// The keep-credentials logout confirmation (`LoginAction::LogoutKeep`).
    pub fn logout_keep() -> Self {
        Self::new(
            DialogKind::LogoutKeep,
            "退出登录（保留账号）",
            "退出当前登录会话回到未登录状态，但保留账号列表中的已保存凭据，可在「账号列表」一键切回。确定退出吗？",
            vec!["取消".to_string(), "退出并保留账号".to_string()],
        )
    }

    /// The token / Cookie / JSON file import prompt (`LoginAction::ImportToken`).
    pub fn import_token() -> Self {
        let mut dialog = Self::new(
            DialogKind::ImportToken,
            "导入登录 Token",
            "粘贴 token/userid JSON 或完整 Cookie 文本，或输入 JSON 凭据文件路径；确认后立即导入并登录。",
            vec!["取消".to_string(), "导入".to_string()],
        );
        dialog.input = Some(TextEdit::new(
            None,
            "token/userid JSON 或 Cookie，或 JSON 文件路径",
            "",
        ));
        dialog.focus = 1;
        dialog
    }

    /// Confirm deleting one saved account's credentials from the list.
    pub fn remove_saved_account(userid: u64, name: &str) -> Self {
        Self::new(
            DialogKind::RemoveSavedAccount(userid),
            "删除已保存账号",
            format!(
                "确定从账号列表删除「{name}」(ID {userid}) 的已保存凭据吗？若它是当前登录账号，将同时退出该账号会话。"
            ),
            vec!["取消".to_string(), "删除".to_string()],
        )
    }

    /// The backup import prompt.
    pub fn import_backup() -> Self {
        let mut dialog = Self::new(
            DialogKind::ImportBackup,
            "导入备份",
            "输入备份文件路径。v2 备份含设置、扫描根目录、歌单、收藏、历史与评分：用户数据合并到当前资料库，设置与扫描根目录覆盖本机（登录态/Cookie/代理/输出设备/会话保持本机不变，不含曲库索引与封面缓存）；v1 备份只恢复用户数据。",
            vec!["取消".to_string(), "导入".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "备份文件", ""));
        dialog.focus = 1;
        dialog
    }

    /// Import an M3U/M3U8/PLS playlist file into a new local playlist.
    pub fn import_playlist() -> Self {
        let mut dialog = Self::new(
            DialogKind::ImportPlaylist,
            "导入歌单",
            "输入 M3U / M3U8 / PLS 文件路径；相对路径按播放列表所在目录解析，缺失与重复条目会在结果中报告。",
            vec!["取消".to_string(), "导入".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "歌单文件", ""));
        dialog.focus = 1;
        dialog
    }

    /// Export a local playlist to `.m3u8` or `.pls` (empty path = default dir).
    pub fn export_playlist(id: i64, name: &str) -> Self {
        let mut dialog = Self::new(
            DialogKind::ExportPlaylist(id),
            "导出歌单",
            format!(
                "导出歌单「{name}」为 .m3u8 或 .pls（按扩展名识别格式）；留空导出到数据目录 playlists-export/ 下，在线曲目会自动跳过。"
            ),
            vec!["取消".to_string(), "导出".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "导出路径（可留空）", ""));
        dialog.focus = 1;
        dialog
    }

    /// Save-custom-preset dialog with a name field.
    pub fn save_custom_preset(suggested: &str) -> Self {
        let mut dialog = Self::new(
            DialogKind::SaveCustomPreset,
            "保存自定义预设",
            "输入预设名称，当前 31 段增益与音效设置会被保存。",
            vec!["取消".to_string(), "保存".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "预设名称", suggested));
        dialog.focus = 1;
        dialog
    }

    /// Rename-custom-preset dialog with the current name prefilled.
    pub fn rename_custom_preset(current: &str) -> Self {
        let mut dialog = Self::new(
            DialogKind::RenameCustomPreset,
            "重命名自定义预设",
            "输入新的预设名称。",
            vec!["取消".to_string(), "重命名".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "预设名称", current));
        dialog.focus = 1;
        dialog
    }

    /// Rename-playlist dialog with the current name prefilled.
    pub fn rename_playlist(id: i64, current: &str) -> Self {
        let mut dialog = Self::new(
            DialogKind::RenamePlaylist(id),
            "重命名播放列表",
            "输入新的播放列表名称。",
            vec!["取消".to_string(), "重命名".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "名称", current));
        dialog.focus = 1;
        dialog
    }

    /// Create-playlist dialog with a name field.
    pub fn create_playlist() -> Self {
        let mut dialog = Self::new(
            DialogKind::CreatePlaylist,
            "新建播放列表",
            "输入名称后回车创建。",
            vec!["取消".to_string(), "创建".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "名称", ""));
        dialog.focus = 1;
        dialog
    }

    /// Ask for library folders to scan. `initial` is prefilled when the user
    /// reopens the dialog after a path typo.
    pub fn add_library_root(initial: &str, min_duration_secs: u32) -> Self {
        let duration_hint = match min_duration_secs {
            0 => "没有最短时长限制。".to_owned(),
            seconds => format!("将跳过短于 {seconds} 秒的音频，可在「设置 → 音乐库」调整。"),
        };
        let mut dialog = Self::new(
            DialogKind::AddLibraryRoot,
            "添加音乐目录",
            format!("多个目录用 ; 分隔，保存后立即扫描。\n{duration_hint}"),
            vec!["取消".to_string(), "保存并扫描".to_string()],
        );
        dialog.input = Some(TextEdit::new(None, "音乐目录", initial));
        dialog.focus = 1;
        dialog
    }

    /// Choose which playlist a track joins.
    pub fn pick_playlist(track: TrackTarget, playlists: &[(i64, String)]) -> Self {
        let mut dialog = Self::new(
            DialogKind::PickPlaylist {
                track,
                playlists: playlists.iter().map(|(id, _)| *id).collect(),
            },
            "加入播放列表",
            "选择要加入的播放列表：",
            vec!["取消".to_string(), "添加".to_string()],
        );
        dialog.options = playlists.iter().map(|(_, name)| name.clone()).collect();
        dialog.focus = 1;
        dialog
    }

    /// Confirm removing legacy unsupported-format rows from the index.
    pub fn remove_unsupported(count: usize) -> Self {
        Self::new(
            DialogKind::RemoveUnsupported,
            "移出格式不支持的曲目索引",
            format!(
                "将 {count} 首格式不支持的旧曲目移出曲库索引？只删除索引记录，不会删除磁盘上的文件。"
            ),
            vec!["取消".to_string(), "移出".to_string()],
        )
    }

    /// Confirm removing one entry from the play queue.
    pub fn remove_queue_entry(index: usize, title: &str) -> Self {
        Self::new(
            DialogKind::RemoveQueueEntry(index),
            "移出播放队列",
            format!("将「{title}」移出播放队列？"),
            vec!["取消".to_string(), "移出".to_string()],
        )
    }

    /// Share-code dialog: export shows the code, import asks for one.
    pub fn share_code(import: bool) -> Self {
        let mut dialog = if import {
            Self::new(
                DialogKind::ShareCode,
                "导入均衡器分享码",
                "粘贴以 MEQ:2.0: 开头的分享码，回车确认。",
                vec!["取消".to_string(), "导入".to_string()],
            )
        } else {
            Self::new(
                DialogKind::ShareCode,
                "导出均衡器分享码",
                "把下面的分享码复制到 MoeKoe 插件或另一台设备。",
                vec!["关闭".to_string()],
            )
        };
        if import {
            dialog.input = Some(TextEdit::new(None, "分享码", "MEQ:2.0:"));
            // Like every other input dialog: Enter must confirm the 导入 button,
            // not the focused 取消 button it would otherwise start on.
            dialog.focus = 1;
        }
        dialog
    }

    /// An error report with a single button.
    pub fn error(message: impl Into<String>) -> Self {
        Self::new(DialogKind::Error, "出错了", message, vec!["好".to_string()])
    }

    /// An information dialog with a single button.
    pub fn info(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(DialogKind::Info, title, message, vec!["好".to_string()])
    }

    /// Number of buttons.
    pub fn button_count(&self) -> usize {
        self.buttons.len()
    }

    /// Move focus to the next button (wrapping).
    pub fn focus_next(&mut self) {
        if self.buttons.is_empty() {
            return;
        }
        self.focus = (self.focus + 1) % self.buttons.len();
    }

    /// Move focus to the previous button (wrapping).
    pub fn focus_prev(&mut self) {
        if self.buttons.is_empty() {
            return;
        }
        self.focus = (self.focus + self.buttons.len() - 1) % self.buttons.len();
    }

    /// True when the confirming (last) button is focused.
    pub fn is_confirm(&self) -> bool {
        !self.buttons.is_empty() && self.focus + 1 == self.buttons.len()
    }

    /// The focused button label.
    pub fn focused_button(&self) -> &str {
        self.buttons
            .get(self.focus)
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// What accepting the open dialog means, so `mm-app` can execute it.
///
/// `AppState::take_dialog_confirm` returns one of these after closing the
/// dialog; [`DialogConfirm::actions`] turns it into the same [`Action`]s the
/// in-crate keyboard path emits. Keyboard (`Enter`), mouse (`Action::Confirm`
/// on a dialog button) and `mm-app` all resolve through that one state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogConfirm {
    /// Leave the player.
    Quit,
    /// Empty the play queue.
    ClearQueue,
    /// Delete one playlist by id.
    DeletePlaylist(i64),
    /// Rename one playlist (the dialog has collected the new name).
    RenamePlaylist { id: i64, name: String },
    /// Remove one track from a playlist (the track itself stays in the library).
    RemoveTrack { track: TrackTarget, playlist: i64 },
    /// Remove unsupported-format rows from the library index only.
    RemoveUnsupported,
    /// Start a library rescan.
    Rescan,
    /// Sign out and delete saved credentials.
    Logout,
    /// Sign out but keep saved credentials in the account list.
    LogoutKeep,
    /// Import token / Cookie / JSON path text.
    ImportToken(String),
    /// Remove one saved account's credentials by userid.
    RemoveAccount(u64),
    /// Restore a backup from this path.
    ImportBackup(PathBuf),
    /// Import this playlist file.
    ImportPlaylist(PathBuf),
    /// Export playlist `id` to `path` (or the default directory when `None`).
    ExportPlaylist { id: i64, path: Option<PathBuf> },
    /// Apply this `MEQ:2.0:` share code.
    ImportShareCode(String),
    /// Create a playlist with this name.
    CreatePlaylist(String),
    /// Save these library roots and start scanning them.
    AddLibraryRoot(String),
    /// Add a track to a chosen playlist.
    AddToPlaylist { track: TrackTarget, playlist: i64 },
    /// Remove the queue entry at this index.
    RemoveQueueEntry(usize),
    /// Save the current EQ as a custom preset with this name.
    SaveCustomPreset(String),
    /// Rename the focused custom preset to this name.
    RenameCustomPreset(String),
    /// Delete the custom EQ preset with this id.
    DeleteCustomPreset(String),
    /// Reset the equalizer to defaults.
    ResetEq,
    /// Nothing to execute (info/error dialogs and an empty share code).
    None,
}

impl DialogConfirm {
    /// The actions `mm-app` must run for this confirmation.
    pub fn actions(self) -> Vec<Action> {
        match self {
            DialogConfirm::Quit => vec![Action::Quit],
            DialogConfirm::ClearQueue => vec![Action::Player(PlayerCommand::ClearQueue)],
            DialogConfirm::DeletePlaylist(id) => {
                vec![Action::Library(LibraryAction::DeletePlaylist(id))]
            }
            DialogConfirm::RenamePlaylist { id, name } => {
                vec![Action::Library(LibraryAction::RenamePlaylist { id, name })]
            }
            DialogConfirm::RemoveTrack { track, playlist } => {
                vec![Action::Library(LibraryAction::RemoveFromPlaylist {
                    track,
                    playlist,
                })]
            }
            DialogConfirm::RemoveUnsupported => {
                vec![Action::Library(LibraryAction::RemoveUnsupportedFromIndex)]
            }
            DialogConfirm::Rescan => vec![Action::Rescan],
            DialogConfirm::Logout => vec![Action::Login(LoginAction::Logout)],
            DialogConfirm::LogoutKeep => vec![Action::Login(LoginAction::LogoutKeep)],
            DialogConfirm::ImportToken(text) => {
                vec![Action::Login(LoginAction::ImportToken(text))]
            }
            DialogConfirm::RemoveAccount(userid) => {
                vec![Action::Login(LoginAction::RemoveAccount(userid))]
            }
            DialogConfirm::ImportBackup(path) => {
                vec![Action::Library(LibraryAction::ImportBackup(path))]
            }
            DialogConfirm::ImportPlaylist(path) => {
                vec![Action::Library(LibraryAction::ImportPlaylist(path))]
            }
            DialogConfirm::ExportPlaylist { id, path } => {
                vec![Action::Library(LibraryAction::ExportPlaylist {
                    playlist: id,
                    path,
                })]
            }
            DialogConfirm::ImportShareCode(code) => vec![Action::ImportShareCode(code)],
            DialogConfirm::CreatePlaylist(name) => {
                vec![Action::Library(LibraryAction::CreatePlaylist(name))]
            }
            DialogConfirm::AddLibraryRoot(value) => vec![Action::AddLibraryRoot(value)],
            DialogConfirm::AddToPlaylist { track, playlist } => {
                vec![Action::Library(LibraryAction::AddToPlaylist {
                    track,
                    playlist,
                })]
            }
            DialogConfirm::RemoveQueueEntry(index) => {
                vec![Action::Player(PlayerCommand::RemoveAt(index))]
            }
            DialogConfirm::SaveCustomPreset(name) => vec![Action::SaveCustomPreset(name)],
            DialogConfirm::RenameCustomPreset(name) => vec![Action::RenameCustomPreset(name)],
            DialogConfirm::DeleteCustomPreset(id) => vec![Action::DeleteCustomPreset(id)],
            DialogConfirm::ResetEq => vec![Action::Player(PlayerCommand::ApplyEq(Box::default()))],
            DialogConfirm::None => vec![Action::None],
        }
    }
}

/// Phase of a library scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScanPhase {
    /// No scan running.
    #[default]
    Idle,
    /// Walking the directory tree.
    Walking,
    /// Reading tags.
    Reading,
    /// Finished successfully.
    Done,
    /// Finished with an error.
    Failed,
}

impl ScanPhase {
    /// Chinese label.
    pub fn label(self) -> &'static str {
        match self {
            ScanPhase::Idle => "空闲",
            ScanPhase::Walking => "遍历目录",
            ScanPhase::Reading => "读取标签",
            ScanPhase::Done => "扫描完成",
            ScanPhase::Failed => "扫描失败",
        }
    }

    /// True while work is in flight.
    pub fn is_busy(self) -> bool {
        matches!(self, ScanPhase::Walking | ScanPhase::Reading)
    }
}

/// Progress of a library scan, as reported by mm-library.
///
/// mm-core has no scan type yet, so mm-ui owns this view model and mm-app maps
/// library scan events into it through the setters below.
#[derive(Debug, Clone, Default)]
pub struct ScanProgress {
    /// Current phase.
    pub phase: ScanPhase,
    /// File currently being processed.
    pub current: String,
    /// Files discovered so far.
    pub found: usize,
    /// Files fully indexed so far.
    pub processed: usize,
    /// Total files when known (0 while walking).
    pub total: usize,
    /// Errors collected.
    pub errors: usize,
    /// Millisecond timestamp the scan started.
    pub started_ms: u64,
    /// Millisecond timestamp of the last update.
    pub updated_ms: u64,
    /// Millisecond timestamp the scan finished.
    pub finished_ms: Option<u64>,
}

impl ScanProgress {
    /// Start a scan now.
    pub fn started(now_ms: u64) -> Self {
        Self {
            phase: ScanPhase::Walking,
            started_ms: now_ms,
            updated_ms: now_ms,
            ..Self::default()
        }
    }

    /// Percent complete, 0..=100.
    pub fn percent(&self) -> u8 {
        if matches!(self.phase, ScanPhase::Done) {
            return 100;
        }
        if self.total == 0 {
            return 0;
        }
        let value = (self.processed.min(self.total) * 100) / self.total;
        value as u8
    }

    /// True while the scan runs.
    pub fn is_busy(&self) -> bool {
        self.phase.is_busy()
    }

    /// Elapsed milliseconds of the scan.
    pub fn elapsed_ms(&self) -> u64 {
        let end = self.finished_ms.unwrap_or(self.updated_ms);
        end.saturating_sub(self.started_ms)
    }

    /// Mark the scan finished.
    pub fn finish(&mut self, now_ms: u64, errors: usize) {
        self.updated_ms = now_ms;
        self.finished_ms = Some(now_ms);
        self.errors = errors;
        self.processed = self.processed.max(self.found);
        self.phase = if errors > 0 && self.processed == 0 {
            ScanPhase::Failed
        } else {
            ScanPhase::Done
        };
    }

    /// Report a newly found file.
    pub fn found_file(&mut self, name: impl Into<String>) {
        self.current = name.into();
        self.found += 1;
        self.updated_ms = now_ms();
    }

    /// Report a newly indexed file.
    pub fn processed_file(&mut self, name: impl Into<String>) {
        self.current = name.into();
        self.processed += 1;
        self.updated_ms = now_ms();
    }
}

/// Milliseconds since the unix epoch, saturating to 0 for clock errors.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Where the lyrics currently shown came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LyricOrigin {
    /// Unknown or not reported yet.
    #[default]
    None,
    /// Read from the audio file's tags.
    Embedded,
    /// Read from a sidecar `.lrc` / `.krc` file.
    Sidecar,
    /// Fetched from the online provider.
    Online,
}

/// Load state of the lyrics for the current track.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LyricsStatus {
    /// Nothing has been requested yet.
    #[default]
    Idle,
    /// A lookup is in flight.
    Loading,
    /// Lyrics were loaded; `detail` is a short human label for the footer.
    Loaded {
        /// Where the document came from.
        origin: LyricOrigin,
        /// Short label such as `在线 KRC · 发如雪`.
        detail: String,
    },
    /// The lookup finished but produced no usable lyrics.
    Empty,
    /// The lookup failed with this message.
    Failed(String),
}

/// Editable field of the single-file tag editor modal (v0.3.0 M3-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagEditorField {
    /// 标题.
    Title,
    /// 歌手.
    Artist,
    /// 专辑.
    Album,
    /// 专辑艺术家.
    AlbumArtist,
    /// 音轨号.
    TrackNo,
    /// 年份.
    Year,
    /// 流派.
    Genre,
    /// 封面（留空保留 / "-" 移除 / 图片路径替换）.
    Cover,
    /// 内嵌歌词（留空保留 / "-" 清除 / 文本替换）.
    Lyrics,
}

/// One editable row of the tag editor.
#[derive(Debug, Clone)]
pub struct TagEditorRow {
    /// Which tag field this row edits.
    pub field: TagEditorField,
    /// Short Chinese label drawn in the modal.
    pub label: &'static str,
    /// Single-line editor holding the value (also the current edit buffer).
    pub edit: TextEdit,
    /// Hint shown while the row is focused.
    pub hint: &'static str,
}

/// Modal state for editing one local file's tags (single file, no batch).
#[derive(Debug, Clone)]
pub struct TagEditorState {
    /// Database id of the local track.
    pub track_id: i64,
    /// Original title, shown in the modal heading.
    pub track_title: String,
    /// Fields in display order.
    pub rows: Vec<TagEditorRow>,
    /// Focused row; `rows.len()` is 保存, `rows.len()+1` is 取消.
    pub focus: usize,
    /// True while the focused row captures printable characters.
    pub editing: bool,
    /// Buffer before [`TagEditorState::begin_edit`], restored by Esc.
    pub before_edit: Option<String>,
    /// Validation or backend error shown in the modal.
    pub error: Option<String>,
}

impl TagEditorState {
    /// Build the editor for a local track (prefilled from the library row).
    ///
    /// Cover and lyrics start empty, which means "keep" — the modal never
    /// rewrites a tag the user did not touch.
    pub fn for_track(track: &Track) -> Self {
        let row = |field, label, hint, value: String| TagEditorRow {
            field,
            label,
            edit: TextEdit::new(None, label, value),
            hint,
        };
        Self {
            track_id: track.id.0,
            track_title: track.title.clone(),
            rows: vec![
                row(
                    TagEditorField::Title,
                    "标题",
                    "必填；写入后刷新曲库索引与搜索",
                    track.title.clone(),
                ),
                row(
                    TagEditorField::Artist,
                    "歌手",
                    "留空则移除歌手标签",
                    track.artist.clone(),
                ),
                row(
                    TagEditorField::Album,
                    "专辑",
                    "留空则移除专辑标签",
                    track.album.clone(),
                ),
                row(
                    TagEditorField::AlbumArtist,
                    "专辑艺术家",
                    "留空时按扫描规则回退为歌手",
                    track.album_artist.clone(),
                ),
                row(
                    TagEditorField::TrackNo,
                    "音轨号",
                    "正整数或留空",
                    track.track_no.map(|n| n.to_string()).unwrap_or_default(),
                ),
                row(
                    TagEditorField::Year,
                    "年份",
                    "如 2024（1000–9999）或留空",
                    track.year.map(|y| y.to_string()).unwrap_or_default(),
                ),
                row(
                    TagEditorField::Genre,
                    "流派",
                    "留空则移除流派标签",
                    track.genre.clone().unwrap_or_default(),
                ),
                row(
                    TagEditorField::Cover,
                    "封面",
                    "留空保留 · 输入 - 移除 · 或输入本地 PNG/JPEG 路径替换",
                    String::new(),
                ),
                row(
                    TagEditorField::Lyrics,
                    "内嵌歌词",
                    "留空保留 · 输入 - 清除 · 或输入歌词文本覆盖",
                    String::new(),
                ),
            ],
            focus: 0,
            editing: false,
            before_edit: None,
            error: None,
        }
    }

    /// Index of the 保存 button row.
    pub fn save_row(&self) -> usize {
        self.rows.len()
    }

    /// Index of the 取消 button row.
    pub fn cancel_row(&self) -> usize {
        self.rows.len() + 1
    }

    /// Number of focusable rows (fields + two buttons).
    pub fn total_rows(&self) -> usize {
        self.rows.len() + 2
    }

    /// Currently focused field row, when the focus is on a field.
    pub fn current_row(&self) -> Option<&TagEditorRow> {
        self.rows.get(self.focus)
    }

    /// Start editing the focused field (caret at the end).
    pub fn begin_edit(&mut self) {
        if self.editing {
            return;
        }
        if let Some(row) = self.rows.get_mut(self.focus) {
            self.before_edit = Some(row.edit.buffer.clone());
            row.edit.cursor = row.edit.buffer.chars().count();
            self.editing = true;
            self.error = None;
        }
    }

    /// Finish editing the focused field, keeping the typed value.
    pub fn commit_edit(&mut self) {
        if self.editing {
            self.editing = false;
            self.before_edit = None;
        }
    }

    /// Abandon the in-progress edit and restore the previous value.
    pub fn cancel_edit(&mut self) {
        if let Some(prev) = self.before_edit.take()
            && let Some(row) = self.rows.get_mut(self.focus)
        {
            let label = row.label;
            row.edit = TextEdit::new(None, label, prev);
        }
        self.editing = false;
    }

    /// Move the focus by `delta` rows, wrapping around fields and buttons.
    pub fn move_focus(&mut self, delta: i32) {
        let total = self.total_rows();
        if total == 0 {
            return;
        }
        let cur = self.focus.min(total - 1) as i32;
        self.focus = (cur + delta).rem_euclid(total as i32) as usize;
        self.error = None;
    }

    fn value(&self, field: TagEditorField) -> &str {
        self.rows
            .iter()
            .find(|row| row.field == field)
            .map(|row| row.edit.buffer.as_str())
            .unwrap_or("")
    }

    /// Validate the fields and turn them into a [`TagEditSubmission`].
    pub fn submission(&self) -> std::result::Result<TagEditSubmission, String> {
        let title = self.value(TagEditorField::Title).trim().to_string();
        if title.is_empty() {
            return Err("标题不能为空".to_string());
        }
        let track_raw = self.value(TagEditorField::TrackNo).trim();
        let track_no = if track_raw.is_empty() {
            None
        } else {
            let n: u32 = track_raw
                .parse()
                .map_err(|_| "音轨号必须是正整数或留空".to_string())?;
            if n == 0 {
                return Err("音轨号必须是正整数或留空".to_string());
            }
            Some(n)
        };
        let year_raw = self.value(TagEditorField::Year).trim();
        let year = if year_raw.is_empty() {
            None
        } else {
            let y: i32 = year_raw
                .parse()
                .map_err(|_| "年份必须是 1000–9999 的数字或留空".to_string())?;
            if !(1000..=9999).contains(&y) {
                return Err("年份必须是 1000–9999 的数字或留空".to_string());
            }
            Some(y)
        };
        let cover_raw = self.value(TagEditorField::Cover).trim();
        let cover = if cover_raw.is_empty() {
            EditCover::Keep
        } else if cover_raw == "-" {
            EditCover::Remove
        } else {
            EditCover::File(PathBuf::from(cover_raw))
        };
        let lyrics_raw = self.value(TagEditorField::Lyrics);
        let lyrics = if lyrics_raw.trim().is_empty() {
            EditLyrics::Keep
        } else if lyrics_raw.trim() == "-" {
            EditLyrics::Clear
        } else {
            EditLyrics::Set(lyrics_raw.to_string())
        };
        Ok(TagEditSubmission {
            track_id: self.track_id,
            title,
            artist: self.value(TagEditorField::Artist).trim().to_string(),
            album: self.value(TagEditorField::Album).trim().to_string(),
            album_artist: self.value(TagEditorField::AlbumArtist).trim().to_string(),
            track_no,
            year,
            genre: self.value(TagEditorField::Genre).trim().to_string(),
            cover,
            lyrics,
        })
    }
}

/// Validate and emit [`Action::SubmitTagEdit`], or show the error in the modal.
pub fn submit_tag_editor(state: &mut AppState) -> Vec<Action> {
    let submission = match state.tag_editor.as_ref() {
        Some(editor) => editor.submission(),
        None => return vec![Action::None],
    };
    match submission {
        Ok(submission) => vec![Action::SubmitTagEdit(Box::new(submission))],
        Err(message) => {
            if let Some(editor) = state.tag_editor.as_mut() {
                editor.error = Some(message.clone());
            }
            state.set_toast(message);
            vec![Action::None]
        }
    }
}

/// Replace every view copy of an edited track in place (after a tag save).
fn replace_track(list: &mut [Track], updated: &Track) {
    for track in list.iter_mut() {
        if track.id == updated.id {
            *track = updated.clone();
        }
    }
}

/// The whole user interface state.
///
/// `Default` is written out by hand instead of derived so that
/// [`lyrics_follow`](AppState::lyrics_follow) starts enabled.
/// Focus inside the manual lyrics-search modal (M5-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LyricsSearchFocus {
    /// Title text field.
    #[default]
    Title,
    /// Artist text field.
    Artist,
    /// Candidate list / apply button.
    Candidates,
}

/// Manual lyric search modal state: query fields, candidate list and live
/// preview of the currently highlighted candidate.
#[derive(Debug, Clone, Default)]
pub struct LyricsSearchModal {
    /// Editable title query (starts from the current track title).
    pub title: String,
    /// Editable artist query (starts from the current track artist).
    pub artist: String,
    /// Focused field.
    pub focus: LyricsSearchFocus,
    /// Search candidates, newest response first.
    pub candidates: Vec<mm_core::LyricSearchCandidate>,
    /// Highlighted candidate index.
    pub selected: usize,
    /// True while a search request is in flight.
    pub loading: bool,
    /// Last search error or empty-result notice.
    pub error: Option<String>,
    /// Live preview document of the highlighted candidate.
    pub preview: Option<mm_core::Lyrics>,
    /// True while the preview download is in flight.
    pub preview_loading: bool,
    /// Preview failure text (shown next to the list, does not hide candidates).
    pub preview_error: Option<String>,
    /// Request sequence of the latest search/preview, for dropping stale answers.
    pub seq: u64,
    /// True when the current track already has a remembered manual choice
    /// (so the modal can offer 恢复自动匹配).
    pub has_saved_choice: bool,
    /// Current track duration in ms, for the candidate duration-delta column.
    pub track_duration_ms: u64,
    /// Lyric key of the track this modal was opened for (FIX-10).
    pub target_track_key: String,
    /// Per-track preference key of the modal target (FIX-10).
    pub pref_key: String,
    /// Generation of the modal target/search; stale answers are dropped (FIX-10).
    pub generation: u64,
}

impl LyricsSearchModal {
    /// Open a fresh modal pre-filled with the current track's tags.
    pub fn for_track(title: &str, artist: &str, has_saved_choice: bool) -> Self {
        Self {
            title: title.to_string(),
            artist: artist.to_string(),
            has_saved_choice,
            ..Self::default()
        }
    }

    /// Highlighted candidate, if any.
    pub fn current_candidate(&self) -> Option<&mm_core::LyricSearchCandidate> {
        self.candidates.get(self.selected)
    }
}

/// Saved multi-bucket resume hint shown on a detail page (M5-08).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumeHint {
    /// Bucket storage key (identifies the context).
    pub context_key: String,
    /// Context label (album / playlist / artist name).
    pub display_name: String,
    /// Saved track identifier.
    pub track_key: String,
    /// Saved track index inside the context list.
    pub track_index: usize,
    /// Saved resume position in milliseconds.
    pub position_ms: u64,
    /// Track title for the hint line (when known).
    pub track_title: String,
    /// True when the saved track is no longer in the list; resume restarts at
    /// index 0 instead of the stale saved index (FIX-14).
    pub missing_track: bool,
}

impl ResumeHint {
    /// One-line hint text for a detail header, e.g. `继续播放：晴天 03:12`.
    pub fn label(&self) -> String {
        let title = if self.track_title.trim().is_empty() {
            format!("第 {} 首", self.track_index + 1)
        } else {
            self.track_title.clone()
        };
        let secs = self.position_ms / 1_000;
        if self.missing_track {
            return format!(
                "原曲目已不在列表，从列表开头继续：{} {:02}:{:02}",
                title,
                secs / 60,
                secs % 60
            );
        }
        format!("继续播放：{} {:02}:{:02}", title, secs / 60, secs % 60)
    }
}

pub struct AppState {
    /// Active screen.
    pub screen: Screen,
    /// Screens previously visited (Esc pops).
    pub screen_stack: Vec<Screen>,
    /// Set when the user confirmed quitting.
    pub should_quit: bool,
    /// Music library browser.
    pub library: LibraryView,
    /// Play queue.
    pub queue: Vec<Track>,
    /// Queue cursor.
    pub queue_selection: usize,
    /// First visible queue row.
    pub queue_offset: usize,
    /// Playback head.
    pub now: NowPlaying,
    /// Lyrics for the current track.
    pub lyrics: Lyrics,
    /// Lyrics cursor (browsing mode).
    pub lyrics_selection: usize,
    /// Keep the lyric view on the playing line; `j`/`k` turn following off.
    pub lyrics_follow: bool,
    /// Scroll offset of the help overlay.
    pub help_offset: usize,
    /// Load state of the lyrics for the current track.
    pub lyrics_status: LyricsStatus,
    /// Show the translation line.
    pub show_translation: bool,
    /// Show romanization (音译) sub-lines when the document has them.
    pub show_romanization: bool,
    /// Per-track lyric offset in milliseconds (combined with the global offset).
    pub lyrics_track_offset_ms: i32,
    /// Manual lyric search modal, when open (M5-03).
    pub lyrics_search: Option<LyricsSearchModal>,
    /// Saved resume hint for the open detail page, when one exists (M5-08).
    pub resume_hint: Option<ResumeHint>,
    /// True when the current track has a manually remembered lyric choice.
    pub lyrics_has_saved_choice: bool,
    /// Equalizer panel.
    pub eq: EqPanel,
    /// Online provider browser.
    pub online: OnlineView,
    /// Concept-version account screen.
    pub account: AccountView,
    /// Cursor row on the account info tab or account list tab.
    pub account_selected: usize,
    /// Active sub-page on `Screen::History` (最近播放 vs 听歌统计).
    pub history_page: HistoryPage,
    /// Listening stats board: 0=曲目, 1=歌手, 2=专辑.
    pub stats_board: usize,
    /// Listening stats range: false = 近 7 天, true = 全部时间.
    pub stats_all_time: bool,
    /// Listening statistics snapshot (populated by mm-app).
    pub listening_stats: ListeningStatsView,
    /// External playlist import modal (M6-04), when open.
    pub playlist_import: Option<PlaylistImportModal>,
    /// DLNA cast picker and session status (M6-07).
    pub cast: CastView,
    /// Search screen.
    pub search: SearchView,
    /// Settings screen.
    pub settings: SettingsView,
    /// Latest spectrum frame.
    pub spectrum: SpectrumFrame,
    /// Home screen landing data.
    pub home: HomeView,
    /// Output device name.
    pub device: Option<String>,
    /// Short status line.
    pub status: String,
    /// Unix milliseconds at which the sleep timer fires, when armed.
    pub sleep_deadline_ms: Option<u64>,
    /// Running scan, when any.
    pub scan: Option<ScanProgress>,
    /// The last scan result, available until the next scan finishes.
    pub scan_report: Option<crate::ScanReportView>,
    /// Help overlay visible.
    pub help_visible: bool,
    /// Cover art of the current track.
    pub cover: Option<CoverState>,
    /// Active theme.
    pub theme: Theme,
    /// Active theme key.
    pub theme_name: String,
    /// Frame counter.
    pub tick: u64,
    /// Transient message and the tick it expires at.
    pub toast: Option<(String, u64)>,
    /// Repeat mode.
    pub repeat: RepeatMode,
    /// Shuffle enabled.
    pub shuffle: bool,
    /// Display name of the active provider.
    pub provider_name: String,
    /// Config snapshot driving the settings screen.
    pub config: Config,
    /// Pending modal dialog.
    pub dialog: Option<DialogState>,
    /// Single-file tag editor modal (v0.3.0 M3-05).
    pub tag_editor: Option<TagEditorState>,
    /// Terminal image picker (owned here so mm-ui stays I/O free at render time).
    pub picker: Option<Picker>,
    /// Protocol the terminal reported at start-up, restored by `coverMode = auto`.
    pub detected_protocol: Option<ratatui_image::picker::ProtocolType>,
    /// Sidebar visible.
    pub show_sidebar: bool,
    /// Spectrum visible.
    pub show_spectrum: bool,
    /// Hint bar visible.
    pub show_hints: bool,
    /// Overlay the EQ curve on the spectrum.
    pub eq_curve: bool,
    /// Cover rendering mode key.
    pub cover_mode: String,
    /// Resolved app paths, shown on the About section.
    pub paths: Option<AppPaths>,
    /// Last error message.
    pub last_error: Option<String>,
    /// Quality label of the stream being played (`None` for local files).
    pub stream_quality: Option<String>,
    /// Effective key bindings, for the help overlay.
    pub key_bindings: Vec<(String, String)>,
    /// Terminal area of the frame drawn last (set by [`crate::render`]).
    pub viewport: Rect,
    /// Open tool windows, bottom-to-top; the order is the stacking order.
    pub windows: Vec<Screen>,
    /// Tool window that currently owns the keyboard, if any.
    ///
    /// `None` means the main page has focus; windows may still be open.
    pub window_focus: Option<Screen>,
    /// Preferred outer geometry per tool, indexed like [`crate::window::TOOLS`].
    pub window_rects: [Option<Rect>; 6],
    /// Transient mouse gesture state (press target, drag mode, throttling).
    #[doc(hidden)]
    pub mouse: MouseRuntime,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            screen: Screen::default(),
            screen_stack: Vec::new(),
            should_quit: false,
            library: LibraryView::default(),
            queue: Vec::new(),
            queue_selection: 0,
            queue_offset: 0,
            now: NowPlaying::default(),
            lyrics: Lyrics::default(),
            lyrics_selection: 0,
            lyrics_follow: true,
            help_offset: 0,
            lyrics_status: LyricsStatus::default(),
            show_translation: false,
            show_romanization: false,
            lyrics_track_offset_ms: 0,
            lyrics_search: None,
            resume_hint: None,
            lyrics_has_saved_choice: false,
            eq: EqPanel::default(),
            online: OnlineView::default(),
            account: AccountView::default(),
            account_selected: 0,
            history_page: HistoryPage::default(),
            stats_board: 0,
            stats_all_time: false,
            listening_stats: ListeningStatsView::default(),
            playlist_import: None,
            cast: CastView::default(),
            search: SearchView::default(),
            settings: SettingsView::default(),
            spectrum: SpectrumFrame::default(),
            home: HomeView::default(),
            device: None,
            status: String::new(),
            sleep_deadline_ms: None,
            scan: None,
            scan_report: None,
            help_visible: false,
            cover: None,
            theme: Theme::default(),
            theme_name: String::new(),
            tick: 0,
            toast: None,
            repeat: RepeatMode::default(),
            shuffle: false,
            provider_name: String::new(),
            config: Config::default(),
            dialog: None,
            tag_editor: None,
            picker: None,
            detected_protocol: None,
            show_sidebar: false,
            show_spectrum: false,
            show_hints: false,
            eq_curve: false,
            cover_mode: String::new(),
            paths: None,
            last_error: None,
            stream_quality: None,
            key_bindings: Vec::new(),
            viewport: Rect::default(),
            windows: Vec::new(),
            window_focus: None,
            window_rects: [None; 6],
            mouse: MouseRuntime::default(),
        }
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("screen", &self.screen)
            .field("stack", &self.screen_stack)
            .field("should_quit", &self.should_quit)
            .field("tracks", &self.library.tracks.len())
            .field("queue", &self.queue.len())
            .field("theme", &self.theme_name)
            .field("dialog", &self.dialog.as_ref().map(|d| &d.kind))
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// Build a state from a config snapshot and an optional image picker.
    #[allow(clippy::field_reassign_with_default)]
    pub fn with_config(picker: Option<Picker>, config: &Config) -> Self {
        let mut state = Self::default();
        if let Some(picker) = picker.as_ref() {
            state.detected_protocol = Some(picker.protocol_type());
        }
        state.picker = picker;
        state.apply_config(config);
        state.status = "就绪".to_string();
        state
    }

    /// Apply a config snapshot to the UI (theme, toggles, settings rows).
    pub fn apply_config(&mut self, config: &Config) {
        self.config = config.clone();
        self.theme_name = config.ui.theme.clone();
        self.theme = Theme::load(&self.theme_name);
        self.show_spectrum = config.ui.spectrum;
        self.show_hints = config.ui.show_hints;
        self.show_sidebar = config.ui.sidebar;
        self.eq_curve = config.ui.eq_curve;
        let cover_mode = config.ui.cover_mode.clone();
        self.cover_mode = cover_mode.clone();
        self.apply_cover_mode(&cover_mode);
        self.repeat = config.playback.repeat;
        self.shuffle = config.playback.shuffle;
        self.library.sort = config.ui.sort;
        self.library.sort_desc = false;
        self.library.apply_sort();
        self.show_translation = config.lyrics.show_translation;
        self.show_romanization = config.lyrics.show_romanization;
        self.lyrics.offset_ms = config
            .lyrics
            .offset_ms
            .saturating_add(self.lyrics_track_offset_ms);
        self.lyrics.script = config.lyrics.script;
        self.eq.settings.preset = config.eq_preset.clone().unwrap_or_default();
        self.eq.sync_preset_cursor();
        self.settings.rebuild(&self.config, &self.config.keys);
        self.key_bindings = self
            .config
            .keys
            .iter()
            .map(|(action, key)| (action.clone(), key.clone()))
            .collect();
    }

    /// Rebuild the cached Settings rows from the current config snapshot.
    ///
    /// The Settings screen renders `settings.items`, which is only built on
    /// entry/section switches. After a global shortcut (theme/repeat/shuffle),
    /// player-bar click or coming back to Settings, this keeps the rows in step
    /// with the live config instead of showing the old value.
    pub fn refresh_settings_rows(&mut self) {
        self.settings.rebuild(&self.config, &self.config.keys);
    }

    /// Restore one settings section to its defaults, leaving the other sections
    /// (and every field the settings screen cannot edit) untouched.
    ///
    /// Only the rows [`build_section`] puts on screen for `section` are reset:
    /// `audio.volume` (controlled by the +/- keys and the player bar) and the
    /// legacy `library.writeTags` key (removed in v0.3.0) have no settings row,
    /// so they keep their current value.
    ///
    /// `About` is read-only and does nothing; `Keys` drops the binding overrides,
    /// which restores the built-in defaults — the caller has to rebuild its
    /// [`Keymap`](crate::keymap::Keymap) afterwards.
    pub fn reset_section(config: &mut Config, section: SettingsSection) {
        let defaults = Config::default();
        match section {
            SettingsSection::Audio => {
                config.audio.device = defaults.audio.device;
                config.audio.sample_rate = defaults.audio.sample_rate;
                config.audio.buffer_ms = defaults.audio.buffer_ms;
                config.audio.exclusive = defaults.audio.exclusive;
                config.audio.crossfade_ms = defaults.audio.crossfade_ms;
                config.audio.gapless = defaults.audio.gapless;
                config.audio.dither_output = defaults.audio.dither_output;
                config.audio.normalization_gain = defaults.audio.normalization_gain;
                config.audio.natural_transition = defaults.audio.natural_transition;
                config.audio.natural_transition_ms = defaults.audio.natural_transition_ms;
                config.audio.start_fade_ms = defaults.audio.start_fade_ms;
                config.audio.pause_fade_ms = defaults.audio.pause_fade_ms;
                config.audio.auto_next_on_stream_error = defaults.audio.auto_next_on_stream_error;
                config.spatial.enabled = defaults.spatial.enabled;
                config.spatial.wet_percent = defaults.spatial.wet_percent;
                config.spatial.selected = defaults.spatial.selected;
                config.dsp = defaults.dsp;
                config.integration.smtc = defaults.integration.smtc;
                config.integration.mpris = defaults.integration.mpris;
                config.cast.mute_local = defaults.cast.mute_local;
                config.cast.remember_device = defaults.cast.remember_device;
                config.cast.default_volume = defaults.cast.default_volume;
                config.cast.discover_timeout_secs = defaults.cast.discover_timeout_secs;
            }
            SettingsSection::Playback => {
                config.playback.speed = defaults.playback.speed;
                config.playback.repeat = defaults.playback.repeat;
                config.playback.shuffle = defaults.playback.shuffle;
                config.playback.resume_on_start = defaults.playback.resume_on_start;
                config.playback.remember_position = defaults.playback.remember_position;
                config.playback.stop_after_queue = defaults.playback.stop_after_queue;
                config.playback.sleep_stop_after_current =
                    defaults.playback.sleep_stop_after_current;
                config.playback.sleep_timer_min = defaults.playback.sleep_timer_min;
            }
            SettingsSection::Library => {
                config.library.roots = defaults.library.roots;
                config.library.watch = defaults.library.watch;
                config.library.scan_on_start = defaults.library.scan_on_start;
                config.library.follow_symlinks = defaults.library.follow_symlinks;
                config.library.ignore_hidden = defaults.library.ignore_hidden;
                config.library.min_duration_secs = defaults.library.min_duration_secs;
                config.library.extensions = defaults.library.extensions;
                config.library.prune_missing = defaults.library.prune_missing;
                config.library.index_embedded_lyrics = defaults.library.index_embedded_lyrics;
            }
            SettingsSection::Ui => {
                config.ui.theme = defaults.ui.theme;
                config.ui.tick_ms = defaults.ui.tick_ms;
                config.ui.spectrum = defaults.ui.spectrum;
                config.ui.cover_mode = defaults.ui.cover_mode;
                config.ui.show_hints = defaults.ui.show_hints;
                config.ui.sidebar = defaults.ui.sidebar;
                config.ui.scroll_lines = defaults.ui.scroll_lines;
                config.ui.restore_screen = defaults.ui.restore_screen;
                config.ui.eq_curve = defaults.ui.eq_curve;
                config.ui.sort = defaults.ui.sort;
                config.ui.mouse = defaults.ui.mouse;
                config.ui.start_screen = defaults.ui.start_screen;
            }
            SettingsSection::Lyrics => config.lyrics = defaults.lyrics,
            SettingsSection::Provider => {
                config.provider.enabled = defaults.provider.enabled;
                config.provider.quality = defaults.provider.quality;
                config.provider.page_size = defaults.provider.page_size;
                config.provider.timeout_secs = defaults.provider.timeout_secs;
                config.provider.stream_cache_secs = defaults.provider.stream_cache_secs;
                config.provider.cookie = defaults.provider.cookie;
                config.provider.proxy = defaults.provider.proxy;
            }
            SettingsSection::Keys => config.keys = defaults.keys,
            SettingsSection::About => {
                config.integration.update_check_on_start =
                    defaults.integration.update_check_on_start;
            }
        }
    }

    /// Switch the theme by key.
    pub fn set_theme(&mut self, key: &str) {
        self.theme = Theme::load(key);
        self.theme_name = key.to_string();
        self.config.ui.theme = key.to_string();
        self.refresh_settings_rows();
    }

    /// Show a transient toast.
    pub fn set_toast(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), self.tick + TOAST_TICKS));
    }

    /// Drop the toast once it expires.
    pub fn expire_toast(&mut self) {
        if let Some((_, expires)) = &self.toast
            && self.tick >= *expires
        {
            self.toast = None;
        }
    }

    /// Configured tick interval in milliseconds.
    pub fn tick_ms(&self) -> u64 {
        self.config.ui.tick_ms.max(16)
    }

    /// Advance one frame.
    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.expire_toast();
    }

    /// Arm the sleep timer for this many minutes, or cancel it with `None`.
    pub fn set_sleep_timer(&mut self, minutes: Option<u32>) {
        self.sleep_deadline_ms = minutes
            .filter(|minutes| *minutes > 0)
            .map(|minutes| now_ms().saturating_add(u64::from(minutes) * 60_000));
    }

    /// Cancel any armed sleep timer.
    pub fn clear_sleep_timer(&mut self) {
        self.sleep_deadline_ms = None;
    }

    /// Short label for an armed sleep timer, e.g. `睡眠 14m`.
    pub fn sleep_label(&self) -> Option<String> {
        self.sleep_label_at(now_ms())
    }

    /// Sleep label evaluated at an explicit clock value (tests use this).
    pub fn sleep_label_at(&self, now: u64) -> Option<String> {
        let remaining = self.sleep_deadline_ms?.saturating_sub(now);
        if remaining == 0 {
            return None;
        }
        let minutes = remaining.div_ceil(60_000);
        Some(format!("睡眠 {minutes}m"))
    }

    /// Toggle "stop after the current queue finishes" and reflect it in the
    /// config snapshot the settings screen and status bar read.
    pub fn set_stop_after_queue(&mut self, enabled: bool) {
        self.config.playback.stop_after_queue = enabled;
        self.refresh_settings_rows();
    }

    /// The content rectangle (right of the sidebar, above the player bar) for
    /// the current viewport: where tool windows live.
    pub fn content_area(&self) -> Rect {
        let area = self.viewport;
        if area.width == 0 || area.height == 0 {
            return Rect::default();
        }
        let bar_rows = crate::widgets::player_bar::bar_height(area.height).min(area.height);
        let body = Rect::new(area.x, area.y, area.width, area.height - bar_rows);
        if self.show_sidebar && body.width >= 80 {
            let width = if body.width >= 100 {
                crate::widgets::sidebar::WIDTH
            } else {
                crate::widgets::sidebar::COMPACT_WIDTH
            }
            .min(body.width);
            Rect::new(body.x + width, body.y, body.width - width, body.height)
        } else if self.show_sidebar && body.width < 80 {
            let top = 1.min(body.height);
            Rect::new(body.x, body.y + top, body.width, body.height - top)
        } else {
            body
        }
    }

    /// Screen that owns the keyboard: the focused window, or the main screen.
    pub fn active_screen(&self) -> Screen {
        self.window_focus.unwrap_or(self.screen)
    }

    /// The focused tool window, if any.
    pub fn focused_window(&self) -> Option<Screen> {
        self.window_focus
    }

    /// True when `screen` is the open window holding keyboard focus.
    pub fn window_focused(&self, screen: Screen) -> bool {
        self.window_focus == Some(screen)
    }

    /// True when the tool window for `screen` is open (focused or behind).
    pub fn is_window_open(&self, screen: Screen) -> bool {
        self.windows.contains(&screen)
    }

    /// Effective rectangle of a tool window in frame cells, clamped to the
    /// content area. A tool without a stored rectangle gets its default,
    /// centred/cascaded placement.
    pub fn window_rect(&self, screen: Screen) -> Rect {
        let bounds = self.content_area();
        if bounds.width == 0 || bounds.height == 0 {
            return Rect::default();
        }
        if let Some(rect) =
            crate::window::tool_index(screen).and_then(|index| self.window_rects[index])
        {
            return crate::window::fit(rect, bounds);
        }
        let occupied: Vec<Rect> = self
            .windows
            .iter()
            .filter(|other| **other != screen)
            .filter_map(|other| {
                let index = crate::window::tool_index(*other)?;
                self.window_rects[index].map(|rect| crate::window::fit(rect, bounds))
            })
            .collect();
        crate::window::default_rect(screen, bounds, &occupied)
    }

    /// Topmost open window containing a frame cell.
    pub fn window_at(&self, column: u16, row: u16) -> Option<Screen> {
        self.windows.iter().rev().copied().find(|screen| {
            let rect = self.window_rect(*screen);
            rect.width > 0
                && rect.height > 0
                && column >= rect.x
                && column < rect.right()
                && row >= rect.y
                && row < rect.bottom()
        })
    }

    /// Remember a geometry for a tool window (restored from the session or
    /// written by a title-bar drag).
    pub fn save_window_rect(&mut self, screen: Screen, rect: Rect) {
        if let Some(index) = crate::window::tool_index(screen) {
            self.window_rects[index] = Some(rect);
        }
    }

    /// Move an open window to `(x, y)`, keeping it inside the content area.
    pub fn move_window(&mut self, screen: Screen, x: u16, y: u16) {
        let Some(index) = crate::window::tool_index(screen) else {
            return;
        };
        let rect = self.window_rect(screen);
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let bounds = self.content_area();
        let max_x = bounds.right().saturating_sub(rect.width).max(bounds.x);
        let max_y = bounds.bottom().saturating_sub(rect.height).max(bounds.y);
        let x = x.clamp(bounds.x, max_x);
        let y = y.clamp(bounds.y, max_y);
        self.window_rects[index] = Some(Rect::new(x, y, rect.width, rect.height));
    }

    /// Drop inline editors that belong to a window which is not focused.
    fn blur_tool_edits(&mut self, keep: Option<Screen>) {
        if keep != Some(Screen::Search) {
            self.search.editing = false;
        }
        if keep != Some(Screen::Settings) {
            self.settings.cancel_edit();
        }
        if keep != Some(Screen::Account) {
            self.account.stop_edit();
        }
        if keep != Some(Screen::Eq) {
            self.eq.close_share();
        }
    }

    /// Give the main page keyboard focus while keeping every window open.
    pub fn blur_windows(&mut self) {
        if self.window_focus.is_none() {
            return;
        }
        self.window_focus = None;
        self.blur_tool_edits(None);
    }

    /// Open a tool window (if closed) and focus it on top of the stack.
    pub fn open_tool_window(&mut self, screen: Screen) {
        if !screen.is_tool() {
            self.navigate(screen);
            return;
        }
        if !self.windows.contains(&screen) {
            self.ensure_window_geometry(screen);
            self.windows.push(screen);
        }
        self.focus_tool_window(screen);
    }

    /// Freeze the default placement of a tool at open time so a window opened
    /// later cascades against it instead of covering it exactly.
    fn ensure_window_geometry(&mut self, screen: Screen) {
        let Some(index) = crate::window::tool_index(screen) else {
            return;
        };
        if self.window_rects[index].is_some() {
            return;
        }
        let bounds = self.content_area();
        if bounds.width == 0 || bounds.height == 0 {
            return;
        }
        let occupied: Vec<Rect> = self
            .windows
            .iter()
            .filter(|other| **other != screen)
            .filter_map(|other| {
                let index = crate::window::tool_index(*other)?;
                self.window_rects[index].map(|rect| crate::window::fit(rect, bounds))
            })
            .collect();
        self.window_rects[index] = Some(crate::window::default_rect(screen, bounds, &occupied));
    }

    /// Raise `screen`'s window to the top and give it keyboard focus.
    pub fn focus_tool_window(&mut self, screen: Screen) {
        if !self.windows.contains(&screen) {
            return;
        }
        self.windows.retain(|open| *open != screen);
        self.windows.push(screen);
        self.window_focus = Some(screen);
        self.blur_tool_edits(Some(screen));
        if screen == Screen::Settings {
            self.refresh_settings_rows();
        }
    }

    /// Open/focus/close a tool window from its entry point.
    ///
    /// A focused window toggles closed; a window that is open but unfocused is
    /// raised and focused instead. Returns true when a new window was opened.
    pub fn toggle_tool_window(&mut self, screen: Screen) -> bool {
        if !screen.is_tool() {
            self.navigate(screen);
            return false;
        }
        if self.windows.contains(&screen) {
            if self.window_focus == Some(screen) {
                self.close_tool_window(screen);
            } else {
                self.focus_tool_window(screen);
            }
            false
        } else {
            self.open_tool_window(screen);
            true
        }
    }

    /// Open a tool window, or raise it when it is already open. Returns true
    /// when a new window was opened.
    pub fn ensure_tool_window(&mut self, screen: Screen) -> bool {
        if !screen.is_tool() {
            self.navigate(screen);
            return false;
        }
        if self.windows.contains(&screen) {
            self.focus_tool_window(screen);
            false
        } else {
            self.open_tool_window(screen);
            true
        }
    }

    /// Close a tool window. Focus falls to the window below it, or back to the
    /// main page when none is left.
    pub fn close_tool_window(&mut self, screen: Screen) {
        if !self.windows.contains(&screen) {
            return;
        }
        self.windows.retain(|open| *open != screen);
        match screen {
            Screen::Search => self.search.editing = false,
            Screen::Settings => self.settings.cancel_edit(),
            Screen::Account => self.account.stop_edit(),
            Screen::Eq => self.eq.close_share(),
            Screen::Help => self.help_offset = 0,
            _ => {}
        }
        if self.window_focus == Some(screen) {
            self.window_focus = self.windows.last().copied();
            let next = self.window_focus;
            self.blur_tool_edits(next);
        }
    }

    /// Go to a screen, remembering where we came from.
    pub fn navigate(&mut self, screen: Screen) {
        // Moving to a full-page destination hands focus back to the main page;
        // open tool windows stay where they are.
        if !screen.is_tool() && self.window_focus.is_some() {
            self.blur_windows();
        }
        // Entering the 自建歌单 destination always shows the playlist list;
        // an open playlist is closed by Esc or by clicking another one.
        if screen == Screen::Playlists {
            self.library.playlist_open = None;
        }
        if screen != self.screen {
            self.screen_stack.push(self.screen);
            if self.screen_stack.len() > 16 {
                self.screen_stack.remove(0);
            }
            self.screen = screen;
            if screen != Screen::Account {
                self.account.editing = AccountField::None;
            }
            // Inline editors belong to the screen that opened them: an invisible
            // search box or settings field must not keep swallowing keys on the
            // screen the user navigated to.
            self.search.editing = false;
            self.settings.cancel_edit();
            // The share-code overlay belongs to the EQ screen; leaving it (for
            // example by a programmatic navigation) must not leave a stale
            // modal that reappears on the next visit.
            if screen != Screen::Eq {
                self.eq.close_share();
            }
            self.sync_library_tab();
            if screen == Screen::Settings {
                self.refresh_settings_rows();
            }
        }
    }

    /// Keep `library.tab` equal to the tab the current screen shows.
    ///
    /// `Library` renders the tab strip of `local_tab`, and the three collection
    /// screens always show their own tab; restoring a screen (navigate or
    /// `back`) must not leave another tab active behind the wrong title.
    fn sync_library_tab(&mut self) {
        match self.screen {
            Screen::Library => {
                self.library.tab = self.library.local_tab;
                self.library.clamp();
            }
            Screen::Favorites => {
                self.library.tab = LibraryTab::Favorites;
                self.library.clamp();
            }
            Screen::History => {
                self.library.tab = LibraryTab::History;
                self.library.clamp();
            }
            Screen::Playlists => {
                self.library.tab = LibraryTab::Playlists;
                self.library.clamp();
            }
            _ => {}
        }
    }

    /// Go back one screen; returns false when already at the root.
    ///
    /// A focused tool window is the innermost layer: `Esc` closes it first.
    pub fn back(&mut self) -> bool {
        if let Some(screen) = self.window_focus {
            self.close_tool_window(screen);
            return true;
        }
        let changed = if let Some(previous) = self.screen_stack.pop() {
            self.screen = previous;
            true
        } else if self.screen != Screen::Home {
            self.screen = Screen::Home;
            true
        } else {
            false
        };
        if changed {
            self.search.editing = false;
            self.settings.cancel_edit();
            if self.screen != Screen::Eq {
                self.eq.close_share();
            }
            self.sync_library_tab();
            if self.screen == Screen::Settings {
                self.refresh_settings_rows();
            }
        }
        changed
    }

    /// Toggle the help overlay.
    pub fn toggle_help(&mut self) {
        self.help_visible = !self.help_visible;
    }

    /// Open a modal dialog.
    pub fn open_dialog(&mut self, dialog: DialogState) {
        self.dialog = Some(dialog);
    }

    /// Ask for folders on first use or confirm a rescan of configured folders.
    pub(crate) fn prompt_scan(&mut self) {
        self.open_dialog(if self.config.library.roots.is_empty() {
            DialogState::add_library_root("", self.config.library.min_duration_secs)
        } else {
            DialogState::rescan()
        });
    }

    /// The open dialog, if any.
    pub fn dialog(&self) -> Option<&DialogState> {
        self.dialog.as_ref()
    }

    /// Close the modal dialog without accepting it.
    pub fn close_dialog(&mut self) {
        self.dialog = None;
    }

    /// Replace every visible copy of `updated` after a successful tag edit.
    ///
    /// Keeps the current selection, filters and playback state untouched while
    /// the library lists, open playlist, favourites, history, queue and the
    /// now-playing header all show the freshly stored metadata.
    pub fn refresh_track_metadata(&mut self, updated: &Track) {
        replace_track(&mut self.library.tracks, updated);
        if let Some(open) = self.library.playlist_open.as_mut() {
            replace_track(&mut open.tracks, updated);
        }
        replace_track(&mut self.library.favorites, updated);
        replace_track(&mut self.library.liked_tracks, updated);
        replace_track(&mut self.library.history, updated);
        replace_track(&mut self.queue, updated);
        if self.now.track.as_ref().is_some_and(|t| t.id == updated.id) {
            self.now.track = Some(updated.clone());
        }
    }

    /// Accept the open dialog: close it and return what `mm-app` must run.
    ///
    /// This is the single dialog state machine. The keyboard path calls it
    /// directly; the mouse path returns [`Action::Confirm`] and `mm-app` calls
    /// this method (or [`AppState::confirm_dialog`]) in response.
    /// Returns `None` when nothing may be accepted yet (the confirming button
    /// is not focused, or a required text field is empty); the dialog stays open
    /// and a toast explains why.
    pub fn take_dialog_confirm(&mut self) -> Option<DialogConfirm> {
        let (kind, input, button_count, focused_confirm, option, option_count) = {
            let dialog = self.dialog.as_ref()?;
            (
                dialog.kind.clone(),
                dialog
                    .input
                    .as_ref()
                    .map(|edit| edit.buffer.clone())
                    .unwrap_or_default(),
                dialog.button_count(),
                dialog.is_confirm(),
                dialog.option,
                dialog.options.len(),
            )
        };
        if button_count > 1 && !focused_confirm {
            return None;
        }
        let value = input.trim().to_string();
        let result = match kind {
            DialogKind::Quit => DialogConfirm::Quit,
            DialogKind::ClearQueue => DialogConfirm::ClearQueue,
            DialogKind::DeletePlaylist(id) => DialogConfirm::DeletePlaylist(id),
            DialogKind::RenamePlaylist(id) => {
                if value.is_empty() {
                    self.set_toast("播放列表名称不能为空");
                    return None;
                }
                DialogConfirm::RenamePlaylist { id, name: value }
            }
            DialogKind::RemoveTrack { track, playlist } => {
                DialogConfirm::RemoveTrack { track, playlist }
            }
            DialogKind::RemoveUnsupported => DialogConfirm::RemoveUnsupported,
            DialogKind::Rescan => DialogConfirm::Rescan,
            DialogKind::Logout => DialogConfirm::Logout,
            DialogKind::LogoutKeep => DialogConfirm::LogoutKeep,
            DialogKind::ImportToken => {
                if value.is_empty() {
                    self.set_toast("请输入 token、Cookie 文本或 JSON 文件路径");
                    return None;
                }
                DialogConfirm::ImportToken(value)
            }
            DialogKind::RemoveSavedAccount(userid) => DialogConfirm::RemoveAccount(userid),
            DialogKind::ImportBackup => {
                if value.is_empty() {
                    self.set_toast("请输入备份文件路径");
                    return None;
                }
                DialogConfirm::ImportBackup(PathBuf::from(value))
            }
            DialogKind::ImportPlaylist => {
                if value.is_empty() {
                    self.set_toast("请输入歌单文件路径");
                    return None;
                }
                DialogConfirm::ImportPlaylist(PathBuf::from(value))
            }
            DialogKind::ExportPlaylist(id) => DialogConfirm::ExportPlaylist {
                id,
                path: if value.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(value))
                },
            },
            DialogKind::ShareCode => {
                if value.is_empty() {
                    DialogConfirm::None
                } else {
                    DialogConfirm::ImportShareCode(value)
                }
            }
            DialogKind::CreatePlaylist => {
                if value.is_empty() {
                    self.set_toast("播放列表名称不能为空");
                    return None;
                }
                DialogConfirm::CreatePlaylist(value)
            }
            DialogKind::AddLibraryRoot => {
                if value.is_empty() {
                    self.set_toast("请输入音乐目录");
                    return None;
                }
                DialogConfirm::AddLibraryRoot(value)
            }
            DialogKind::PickPlaylist { track, playlists } => {
                let Some(playlist) = playlists
                    .get(option.min(option_count.saturating_sub(1)))
                    .copied()
                else {
                    self.set_toast("请选择播放列表");
                    return None;
                };
                DialogConfirm::AddToPlaylist { track, playlist }
            }
            DialogKind::RemoveQueueEntry(index) => DialogConfirm::RemoveQueueEntry(index),
            DialogKind::SaveCustomPreset => {
                if value.is_empty() {
                    self.set_toast("预设名称不能为空");
                    return None;
                }
                DialogConfirm::SaveCustomPreset(value)
            }
            DialogKind::RenameCustomPreset => {
                if value.is_empty() {
                    self.set_toast("预设名称不能为空");
                    return None;
                }
                DialogConfirm::RenameCustomPreset(value)
            }
            DialogKind::DeleteCustomPreset(id) => DialogConfirm::DeleteCustomPreset(id),
            DialogKind::ResetEq => {
                // Reset the UI copy together with the action so the panel
                // updates immediately and the player receives the same values.
                self.eq.settings = EqSettings::default();
                DialogConfirm::ResetEq
            }
            DialogKind::Error | DialogKind::Info => DialogConfirm::None,
        };
        self.dialog = None;
        if matches!(result, DialogConfirm::Quit) {
            self.should_quit = true;
        }
        Some(result)
    }

    /// Accept the open dialog and return the actions to execute.
    pub fn confirm_dialog(&mut self) -> Vec<Action> {
        match self.take_dialog_confirm() {
            Some(confirm) => confirm.actions(),
            None => vec![Action::None],
        }
    }

    /// True when a modal dialog owns the keyboard.
    pub fn has_dialog(&self) -> bool {
        self.dialog.is_some()
    }

    /// Show (or clear, with `None`) the quality label of the playing stream.
    ///
    /// `mm-app` calls this when a provider stream resolves, so the status bar
    /// can show e.g. `FLAC 24bit/96kHz` next to the track.
    pub fn set_stream_quality(&mut self, label: Option<String>) {
        self.stream_quality = label;
    }

    /// Apply `ui.coverMode` to the terminal image picker.
    ///
    /// `auto` restores the protocol the terminal reported at start-up; the other
    /// values force one, so the settings row is no longer a write-only switch.
    pub fn apply_cover_mode(&mut self, mode: &str) {
        let mode = mode.trim().to_ascii_lowercase();
        self.cover_mode = mode.clone();
        self.config.ui.cover_mode = mode.clone();
        let wanted = match mode.as_str() {
            "halfblocks" => Some(ratatui_image::picker::ProtocolType::Halfblocks),
            "sixel" => Some(ratatui_image::picker::ProtocolType::Sixel),
            "kitty" => Some(ratatui_image::picker::ProtocolType::Kitty),
            "iterm2" => Some(ratatui_image::picker::ProtocolType::Iterm2),
            _ => self.detected_protocol,
        };
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if let Some(protocol) = wanted
            && picker.protocol_type() != protocol
        {
            picker.set_protocol_type(protocol);
            if let Some(cover) = self.cover.as_mut() {
                cover.invalidate();
            }
        }
    }

    /// The selected library track.
    pub fn selected_track(&self) -> Option<Track> {
        self.library.selected_track().cloned()
    }

    /// The track row selected by the active page or tool window.
    pub(crate) fn selected_track_in_context(&self) -> Option<&Track> {
        match self.active_screen() {
            Screen::Home => self.home.recent.get(self.home.selection),
            Screen::History if self.history_page == HistoryPage::Stats => None,
            Screen::Library | Screen::Favorites | Screen::History | Screen::Playlists => {
                self.library.selected_track()
            }
            Screen::Search if self.search.tab == SearchTab::Local => {
                self.search.results.get(self.search.selection)
            }
            Screen::Queue => self.queue.get(self.queue_selection),
            _ => None,
        }
    }

    /// Reflect a persisted rating in every visible copy of the local track.
    pub fn set_track_rating(&mut self, target: &TrackTarget, stars: u8) {
        let playlist_tracks = self
            .library
            .playlist_open
            .iter_mut()
            .flat_map(|open| &mut open.tracks);
        for track in self
            .library
            .tracks
            .iter_mut()
            .chain(playlist_tracks)
            .chain(&mut self.library.favorites)
            .chain(&mut self.library.liked_tracks)
            .chain(&mut self.library.history)
            .chain(&mut self.home.recent)
            .chain(&mut self.home.favourites)
            .chain(&mut self.search.results)
            .chain(&mut self.queue)
            .chain(&mut self.now.track)
            .filter(|track| target.matches(track))
        {
            track.rating = stars.min(5);
        }
    }

    /// Index of `id` in the play queue.
    ///
    /// Lets a "play this track" key jump to a track that is already queued instead
    /// of replacing the queue.
    pub fn queue_index_of(&self, id: TrackId) -> Option<usize> {
        self.queue.iter().position(|track| track.id == id)
    }

    /// The playlist under the cursor on the library's playlists tab, as `(id, name)`.
    ///
    /// `None` when another tab is active or the tab is empty, so a key handler can
    /// tell "a playlist is selected" from "the cursor is somewhere else".
    pub fn playlist_at_selection(&self) -> Option<(i64, String)> {
        if self.library.tab != LibraryTab::Playlists || self.library.playlist_open.is_some() {
            return None;
        }
        let selection = clamp_index(self.library.selection, self.library.playlists.len());
        self.library
            .playlists
            .get(selection)
            .map(|playlist| (playlist.id, playlist.name.clone()))
    }

    /// The track loaded in the player.
    pub fn current_track(&self) -> Option<&Track> {
        self.now.track.as_ref()
    }

    /// True while playing.
    pub fn is_playing(&self) -> bool {
        self.now.state.is_playing()
    }

    /// Playback progress 0..=1.
    pub fn progress(&self) -> f64 {
        self.now.progress()
    }

    /// Replace the library tracks.
    pub fn set_tracks(&mut self, tracks: Vec<Track>) {
        self.library.tracks = tracks;
        self.library.apply_sort();
        self.library.clamp();
        self.refresh_home();
        self.status = format!("音乐库 {} 首", self.library.tracks.len());
    }

    /// Replace the play queue.
    pub fn set_queue(&mut self, tracks: Vec<Track>) {
        self.queue = tracks;
        self.queue_selection = clamp_index(self.queue_selection, self.queue.len());
    }

    /// Set the playing track and reset the lyric cursor.
    pub fn set_now_track(&mut self, track: Option<Track>) {
        self.now.track = track;
        self.now.duration_ms = self.now.track.as_ref().map(|t| t.duration_ms).unwrap_or(0);
        self.now.position_ms = 0;
        self.lyrics_selection = 0;
        self.lyrics_follow = true;
        self.lyrics = Lyrics::default();
        self.lyrics_status = LyricsStatus::Idle;
    }

    /// Replace the lyrics.
    pub fn set_lyrics(&mut self, lyrics: Lyrics) {
        self.lyrics = lyrics;
        self.lyrics_selection = 0;
        self.lyrics_follow = true;
        self.lyrics_status = LyricsStatus::Idle;
    }

    /// Replace the lyric load state (the app reports progress here).
    pub fn set_lyrics_status(&mut self, status: LyricsStatus) {
        self.lyrics_status = status;
    }

    /// Decode cover bytes into the state; returns false when the image is invalid.
    pub fn set_cover_bytes(&mut self, bytes: &[u8]) -> bool {
        match image::load_from_memory(bytes) {
            Ok(image) => {
                self.cover = Some(CoverState::new(image));
                true
            }
            Err(err) => {
                self.last_error = Some(format!("封面解码失败: {err}"));
                false
            }
        }
    }

    /// Drop the cover (new track without art).
    pub fn clear_cover(&mut self) {
        self.cover = None;
    }

    /// Install the terminal image picker.
    pub fn set_picker(&mut self, picker: Picker) {
        self.detected_protocol = Some(picker.protocol_type());
        self.picker = Some(picker);
        let mode = self.cover_mode.clone();
        self.apply_cover_mode(&mode);
    }

    /// Merge a categorized provider search page into the search view.
    pub fn set_online_results(&mut self, page: CategorySearchPage, append: bool) {
        if !append {
            self.search.online.clear();
            self.search.selection = 0;
            self.search.offset = 0;
        }
        self.search.category = page.category;
        self.search.online.extend(page.items);
        self.search.total = page.total;
        self.search.category_totals = page.category_totals.clone();
        self.search.page = page.page;
        self.search.has_more = page.has_more;
        self.search.loading = false;
        self.online.total = page.total;
        self.online.page = page.page;
        self.online.has_more = page.has_more;
        self.online.loading = false;
        self.online.results.clear();
        self.online.clamp();
        self.search.clamp();
    }

    /// Replace the rank list.
    pub fn set_ranks(&mut self, ranks: Vec<RankList>) {
        self.online.ranks = ranks;
        self.online.loading = false;
        self.online.clamp();
    }

    /// Replace the account's online playlists (云歌单), in server order.
    pub fn set_user_playlists(&mut self, playlists: Vec<PlaylistDetail>) {
        self.online.playlists = playlists;
        self.online.loading = false;
        self.online.clamp();
    }

    /// Replace the 我最喜爱 screen with the account's 「我喜欢」 playlist tracks.
    pub fn set_liked_tracks(&mut self, tracks: Vec<Track>) {
        self.online.liked_ids = tracks
            .iter()
            .filter_map(|track| track.remote_id.clone())
            .collect();
        self.online.liked_pending.clear();
        self.library.liked_tracks = tracks;
        self.library.liked_loading = false;
        self.library.liked_message = None;
        self.library.clamp();
    }

    /// Mark the 「我喜欢」 playlist request as in flight.
    pub fn set_liked_loading(&mut self) {
        self.library.liked_loading = true;
        self.library.liked_message = None;
    }

    /// Record why the 我最喜爱 screen has nothing to show (not signed in,
    /// online music disabled, request failed, ...).
    pub fn set_liked_error(&mut self, message: impl Into<String>) {
        self.library.liked_loading = false;
        self.library.liked_message = Some(message.into());
        self.online.liked_ids.clear();
        self.online.liked_pending.clear();
    }

    /// Drop the 我最喜爱 screen's online playlist (logout / account change).
    pub fn clear_liked_tracks(&mut self) {
        self.library.liked_tracks.clear();
        self.library.liked_loading = false;
        self.library.liked_message = None;
        self.online.liked_ids.clear();
        self.online.liked_pending.clear();
        self.library.clamp();
    }

    /// Replace the provider account.
    pub fn set_account(&mut self, account: ProviderAccount) {
        self.online.account = account;
    }

    /// Store a signed-in concept-version account and mark the QR flow confirmed.
    pub fn set_auth_material(&mut self, account: AuthMaterial) {
        self.online.account = ProviderAccount::from_auth(&account);
        self.account.qr_status = QrStatus::Confirmed;
        self.account.account = Some(account);
        self.account.busy = false;
        self.account.message = None;
        self.account.stop_edit();
    }

    /// Forget the signed-in account (logout).
    pub fn clear_auth_material(&mut self) {
        self.account.account = None;
        self.account.qr = None;
        self.account.qr_status = QrStatus::Waiting;
        self.account.busy = false;
        self.account.message = None;
        self.account.stop_edit();
        self.online.account = ProviderAccount::anonymous();
        // The playlists belong to the account that just left.
        self.online.playlists.clear();
        self.clear_liked_tracks();
    }

    /// Replace the local search results.
    pub fn set_search_results(&mut self, tracks: Vec<Track>, truncated: bool) {
        self.search.total = tracks.len() as u64;
        self.search.truncated = truncated;
        self.search.results = tracks;
        self.search.clamp();
    }

    /// Recompute the home screen shelves.
    pub fn refresh_home(&mut self) {
        // The recently-played shelf comes from the play history (newest first),
        // never from the library sort order. A track can be recorded several
        // times, so the shelf keeps only the newest entry per track.
        let mut seen = std::collections::HashSet::new();
        self.home.recent = self
            .library
            .history
            .iter()
            .filter(|track| seen.insert(track.id))
            .take(12)
            .cloned()
            .collect::<Vec<_>>();
        // The favourites shelf mirrors the favourites table (the same collection
        // the Favorites screen and the f toggle use), not a rating threshold.
        self.home.favourites = self.library.favorites.iter().take(12).cloned().collect();
        self.home.selection = clamp_index(self.home.selection, self.home.rows());
        if self.home.greeting.is_empty() {
            self.home.greeting = greeting_for_hour(20).to_string();
        }
    }

    /// Record a local play immediately in the in-memory history so the home
    /// shelf updates on this frame; the database write happens on the worker.
    pub fn note_played(&mut self, track: &Track) {
        self.library.history.insert(0, track.clone());
        if self.library.history.len() > 500 {
            self.library.history.truncate(500);
        }
        self.refresh_home();
    }

    pub(crate) fn scan_report_open(&self) -> bool {
        self.scan_report
            .as_ref()
            .is_some_and(crate::ScanReportView::is_open)
    }

    pub(crate) fn open_scan_report(&mut self) {
        if let Some(report) = self.scan_report.as_mut() {
            report.open();
            self.mouse.press = None;
            self.mouse.drag = None;
            self.mouse.last_click = None;
        } else {
            self.set_toast("本次运行还没有扫描报告");
        }
    }

    /// Display label for one of the configurable global bindings.
    pub fn key_label_for(&self, action: &str) -> String {
        let override_key = self
            .key_bindings
            .iter()
            .find(|(id, _)| id == action)
            .map(|(_, key)| key.as_str());
        let default_key = crate::keymap::DEFAULT_BINDINGS
            .iter()
            .find(|(id, _)| *id == action)
            .map(|(_, key)| *key);
        let raw = override_key.or(default_key).unwrap_or("");
        crate::keymap::KeyChord::parse(raw)
            .map(|chord| chord.label())
            .unwrap_or_else(|| raw.to_string())
    }

    /// The action that pushes the current EQ settings into the audio engine.
    pub fn eq_action(&self) -> Action {
        Action::Player(PlayerCommand::ApplyEq(Box::new(self.eq.settings.clone())))
    }

    /// Fold one player event into the UI state.
    pub fn apply_event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Remote { event, .. } => self.apply_event(*event),
            PlayerEvent::State(state) => self.now.state = state,
            PlayerEvent::Track(track) => {
                let duration = track.as_ref().map(|t| t.duration_ms).unwrap_or(0);
                self.now.track = track;
                self.now.duration_ms = duration;
                self.now.position_ms = 0;
                self.lyrics = Lyrics::default();
                self.lyrics_selection = 0;
                self.lyrics_follow = true;
                self.lyrics_status = LyricsStatus::Idle;
                self.cover = None;
            }
            PlayerEvent::Position {
                position_ms,
                duration_ms,
            } => {
                self.now.position_ms = position_ms;
                if duration_ms > 0 {
                    self.now.duration_ms = duration_ms;
                }
            }
            PlayerEvent::Queue(tracks) => self.set_queue(tracks),
            PlayerEvent::Volume(volume) => self.now.volume = volume,
            PlayerEvent::Muted(muted) => self.now.muted = muted,
            PlayerEvent::Speed(speed) => self.now.speed = speed,
            PlayerEvent::Mode { repeat, shuffle } => {
                self.repeat = repeat;
                self.shuffle = shuffle;
            }
            PlayerEvent::Eq(settings) => {
                self.eq.settings = *settings;
                self.eq.sync_preset_cursor();
                self.eq.message = Some("均衡器设置已更新".to_string());
            }
            PlayerEvent::ReferenceCaptured => {
                self.eq.message = Some("参考曲线已采集".to_string());
                self.set_toast("参考曲线已采集");
            }
            PlayerEvent::Spectrum(frame) => self.spectrum = frame,
            PlayerEvent::Device(device) => self.device = device,
            PlayerEvent::Eof => self.now.state = PlaybackState::Stopped,
            PlayerEvent::Warning(message) => {
                self.status = message.clone();
                self.set_toast(message);
            }
            PlayerEvent::StreamStalled { position_ms, .. } => {
                self.status = format!(
                    "缓冲不足，正在等待/重试 ({}:{:02})",
                    position_ms / 60_000,
                    (position_ms / 1_000) % 60
                );
                self.set_toast("流式缓冲不足，等待恢复或自动重取");
            }
            PlayerEvent::StreamSeeking { target_ms } => {
                self.status = format!(
                    "正在流式定位到 {}:{:02}（解码跳转中）…",
                    target_ms / 60_000,
                    (target_ms / 1_000) % 60
                );
            }
            PlayerEvent::ExternalDspLoaded {
                name,
                version,
                replaces_main_chain,
                ..
            } => {
                self.status = format!("外部 DSP 已启用：{name} {version}");
                self.set_toast(format!(
                    "外部 DSP 已启用：{name} {version}（{}）",
                    if replaces_main_chain {
                        "替代内置主链"
                    } else {
                        "附加处理"
                    }
                ));
            }
            PlayerEvent::ExternalDspFailed { reason, .. } => {
                self.status = format!("外部 DSP 已回退内置链：{reason}");
                self.set_toast(format!("外部 DSP 已自动禁用：{reason}"));
            }
            PlayerEvent::SpatialFailed { reason } => {
                self.status = format!("空间音效已停用：{reason}");
                self.set_toast(format!("空间音效已停用：{reason}"));
            }
            PlayerEvent::Error(message) => {
                self.status = message.clone();
                self.last_error = Some(message.clone());
                self.set_toast(message);
            }
        }
    }

    /// A populated state used by the storybook demos and the render tests.
    #[allow(clippy::field_reassign_with_default)]
    pub fn demo() -> Self {
        let mut state = Self::default();
        state.theme = Theme::load("moekoe");
        state.theme_name = "moekoe".to_string();
        state.provider_name = "MoeKoe Music".to_string();
        state.device = Some("WASAPI · 扬声器 (Realtek)".to_string());
        state.status = "正在播放 · 无损".to_string();
        let tracks = demo_tracks();
        state.library.tracks = tracks.clone();
        state.library.apply_sort();
        state.library.favorites = tracks
            .iter()
            .filter(|track| track.rating >= 4)
            .cloned()
            .collect();
        state.library.history = tracks.iter().rev().take(5).cloned().collect();
        state.set_queue(tracks.clone());
        state.now.track = tracks.first().cloned();
        state.now.state = PlaybackState::Playing;
        state.now.position_ms = 78_000;
        state.now.duration_ms = tracks.first().map(|t| t.duration_ms).unwrap_or(0);
        state.now.volume = 0.72;
        state.lyrics = sample_lyrics();
        state.spectrum = SpectrumFrame {
            input: vec![0.1; 1024],
            output: vec![0.1; 1024],
            sample_rate: 48_000,
        };
        state.home.greeting = greeting_for_hour(21).to_string();
        state.scan = Some(ScanProgress {
            phase: ScanPhase::Reading,
            current: "D:/Music/无损/宇多田ヒカル - First Love.flac".to_string(),
            found: 1_842,
            processed: 1_206,
            total: 1_842,
            errors: 2,
            started_ms: 0,
            updated_ms: 42_000,
            finished_ms: None,
        });
        let _ = state.eq.apply_preset("flat");
        state.eq.band = 15;
        state.refresh_home();
        state
    }
}

/// Greeting for a 24h hour.
pub fn greeting_for_hour(hour: u32) -> &'static str {
    match hour {
        0..=4 => "夜深了",
        5..=8 => "早上好",
        9..=11 => "上午好",
        12..=13 => "中午好",
        14..=17 => "下午好",
        18..=22 => "晚上好",
        _ => "夜深了",
    }
}

fn demo_tracks() -> Vec<Track> {
    let rows: [(&str, &str, &str, u64, u8); 10] = [
        ("First Love", "宇多田ヒカル", "First Love", 257_000, 5),
        ("夜に駆ける", "YOASOBI", "THE BOOK", 261_000, 5),
        ("晴天", "周杰伦", "叶惠美", 269_000, 4),
        ("Lemon", "米津玄師", "STRAY SHEEP", 255_000, 5),
        ("起风了", "买辣椒也用券", "起风了", 325_000, 4),
        ("NIGHT DANCER", "imase", "NIGHT DANCER", 210_000, 3),
        ("富士山下", "陈奕迅", "What's Going On...?", 259_000, 4),
        ("花に亡霊", "ヨルシカ", "盗作", 240_000, 5),
        ("漠河舞厅", "柳爽", "漠河舞厅", 283_000, 3),
        ("Idol", "YOASOBI", "アイドル", 213_000, 5),
    ];
    rows.iter()
        .enumerate()
        .map(|(index, (title, artist, album, duration, rating))| Track {
            id: TrackId(index as i64 + 1),
            title: (*title).to_string(),
            artist: (*artist).to_string(),
            album: (*album).to_string(),
            album_artist: (*artist).to_string(),
            duration_ms: *duration,
            track_no: Some(index as u32 + 1),
            rating: *rating,
            play_count: (index as u32) * 3,
            path: Some(PathBuf::from(format!("D:/Music/{artist} - {title}.flac"))),
            ..Track::default()
        })
        .collect()
}

/// Five bilingual lyric lines with per-character timings.
pub fn sample_lyrics() -> Lyrics {
    let rows: [(&str, &str); 5] = [
        ("たとえどんなに悲しいことがあっても", "无论多么悲伤的事情"),
        ("君のそばにいるよ", "我都会陪在你身边"),
        ("夜が明けるまで歌うよ", "唱到天亮为止"),
        ("この声が届くなら", "如果这份声音能传达"),
        ("ずっと一緒にいよう", "就一直在一起吧"),
    ];
    let mut lines = Vec::new();
    for (index, (text, translation)) in rows.iter().enumerate() {
        let start_ms = index as u64 * 4_000;
        let end_ms = start_ms + 3_800;
        let chars = text.chars().count().max(1) as u64;
        let step = (end_ms - start_ms) / chars.max(1);
        let words = text
            .chars()
            .enumerate()
            .map(|(i, ch)| LyricWord {
                start_ms: start_ms + i as u64 * step,
                end_ms: start_ms + (i as u64 + 1) * step,
                text: ch.to_string(),
            })
            .collect();
        lines.push(LyricLine {
            start_ms,
            end_ms,
            text: (*text).to_string(),
            words,
            translation: Some((*translation).to_string()),
            romanization: None,
        });
    }
    Lyrics {
        lines,
        format: "krc".to_string(),
        offset_ms: 0,
        script: ScriptVariant::Original,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    #[test]
    fn favorites_and_history_tabs_expose_their_lists() {
        let tracks = demo_tracks();
        let mut view = LibraryView::default();
        view.tracks = tracks.clone();
        view.liked_tracks = vec![tracks[0].clone()];
        view.history = vec![tracks[2].clone(), tracks[1].clone()];

        view.tab = LibraryTab::Favorites;
        assert_eq!(view.visible_len(), 1);
        assert_eq!(
            view.selected_track().map(|track| track.title.as_str()),
            Some("First Love")
        );
        assert_eq!(
            view.selected_track_or_first().map(|track| track.id.0),
            Some(1)
        );

        view.tab = LibraryTab::History;
        assert_eq!(view.visible_len(), 2);
        view.selection = 1;
        assert_eq!(
            view.selected_track().map(|track| track.title.as_str()),
            Some("夜に駆ける")
        );

        // Filtering only narrows the Tracks tab.
        view.filter = "Lemon".to_string();
        assert_eq!(view.visible_len(), 2);
        view.tab = LibraryTab::Tracks;
        assert_eq!(view.visible_len(), 1);
    }

    #[test]
    fn liked_tracks_fill_the_favorites_screen_without_touching_local_favorites() {
        let mut state = AppState::demo();
        state.library.tab = LibraryTab::Favorites;
        let local = state.library.favorites.clone();
        let track = demo_tracks()[0].clone();
        state.set_liked_tracks(vec![track.clone()]);
        assert_eq!(state.library.visible_len(), 1);
        assert_eq!(
            state.selected_track().map(|item| item.title.clone()),
            Some(track.title)
        );
        assert_eq!(state.library.favorites, local);
        assert!(!state.library.liked_loading);
        assert!(state.library.liked_message.is_none());

        state.set_liked_error("账号歌单中没有找到「我喜欢」歌单");
        assert_eq!(
            state.library.liked_message.as_deref(),
            Some("账号歌单中没有找到「我喜欢」歌单")
        );
        state.clear_liked_tracks();
        assert!(state.library.liked_tracks.is_empty());
        assert!(state.library.liked_message.is_none());
    }

    #[test]
    fn artist_and_album_browsers_credit_album_artist() {
        let mut view = LibraryView::default();
        let feat = Track {
            id: mm_core::TrackId(1),
            title: "Feat".to_string(),
            artist: "周杰伦 feat. 方文山".to_string(),
            album_artist: "周杰伦".to_string(),
            album: "叶惠美".to_string(),
            duration_ms: 200_000,
            ..Track::default()
        };
        let compilation = Track {
            id: mm_core::TrackId(2),
            title: "Comp".to_string(),
            artist: "群星".to_string(),
            album_artist: "Various Artists".to_string(),
            album: "Mix".to_string(),
            duration_ms: 100_000,
            ..Track::default()
        };
        view.tracks = vec![feat, compilation];
        view.apply_sort();

        let artists = view.artists();
        let names: Vec<&str> = artists.iter().map(|a| a.name.as_str()).collect();
        assert!(
            names.contains(&"周杰伦"),
            "album artist credit missing: {names:?}"
        );
        assert!(names.contains(&"周杰伦 feat. 方文山"));
        assert!(names.contains(&"Various Artists"));
        let jay = artists
            .iter()
            .find(|a| a.name == "周杰伦")
            .expect("album artist row");
        assert_eq!(
            jay.track_count, 1,
            "a track counts once for its album artist credit"
        );
        assert_eq!(jay.album_count, 1);

        view.tab = LibraryTab::Artists;
        view.selection = artists
            .iter()
            .position(|a| a.name == "周杰伦")
            .expect("jay index");
        assert_eq!(
            view.selected_track_or_first().map(|t| t.id),
            Some(mm_core::TrackId(1)),
            "Enter on an album-artist row must play its track"
        );

        // 专辑 groups by album_artist, so Enter must match on the same credit
        // instead of the track's own artist.
        view.tab = LibraryTab::Albums;
        view.selection = 0;
        let albums = view.albums();
        assert_eq!(albums[0].name, "Mix");
        assert_eq!(albums[0].artist, "Various Artists");
        assert_eq!(
            view.selected_track_or_first().map(|t| t.id),
            Some(mm_core::TrackId(2)),
            "Enter on a compilation album must find its track"
        );

        let stats = view.stats();
        assert_eq!(stats.artists, artists.len());

        // The filter matches album_artist credits like the database query does.
        view.filter = "Various".to_string();
        assert_eq!(view.filtered().count(), 1);
    }

    #[test]
    fn custom_preset_cursor_wraps_and_resolves_names() {
        let mut panel = EqPanel::default();
        panel.custom_presets = vec![
            ("custom:one".to_string(), "我的预设".to_string()),
            ("custom:two".to_string(), "夜间".to_string()),
        ];
        assert_eq!(panel.current_custom_id(), Some("custom:one"));
        panel.move_custom(-1);
        assert_eq!(panel.current_custom_id(), Some("custom:two"));
        panel.move_custom(1);
        assert_eq!(panel.current_custom_id(), Some("custom:one"));
        assert_eq!(panel.custom_name("custom:two"), Some("夜间"));
        assert_eq!(panel.custom_name("missing"), None);
        panel.custom_presets.clear();
        panel.move_custom(1);
        assert_eq!(panel.custom_index, 0);
        assert_eq!(panel.current_custom_id(), None);
    }

    #[test]
    fn sleep_timer_label_counts_remaining_minutes() {
        let mut state = AppState::default();
        assert_eq!(state.sleep_label_at(1_000), None);
        state.sleep_deadline_ms = Some(91_000);
        assert_eq!(
            state.sleep_label_at(1_000).as_deref(),
            Some("睡眠 2m"),
            "90s rounds up to two minutes"
        );
        assert_eq!(state.sleep_label_at(31_000).as_deref(), Some("睡眠 1m"));
        assert_eq!(state.sleep_label_at(91_000), None);
        state.set_sleep_timer(Some(0));
        assert_eq!(state.sleep_deadline_ms, None);
        state.set_sleep_timer(Some(30));
        let deadline = state.sleep_deadline_ms.expect("armed");
        assert!(deadline > now_ms() + 29 * 60_000);
        state.clear_sleep_timer();
        assert_eq!(state.sleep_deadline_ms, None);
    }

    #[test]
    fn stop_after_queue_reflects_into_config() {
        let mut state = AppState::default();
        state.set_stop_after_queue(false);
        assert!(!state.config.playback.stop_after_queue);
        state.set_stop_after_queue(true);
        assert!(state.config.playback.stop_after_queue);
        state.set_stop_after_queue(false);
        assert!(!state.config.playback.stop_after_queue);
    }

    #[test]
    fn dialog_focus_cycles() {
        let mut dialog = DialogState::confirm("标题", "内容");
        assert_eq!(dialog.button_count(), 2);
        assert!(!dialog.is_confirm());
        dialog.focus_next();
        assert!(dialog.is_confirm());
        assert_eq!(dialog.focused_button(), "确定");
        dialog.focus_next();
        assert_eq!(dialog.focus, 0);
        dialog.focus_prev();
        assert_eq!(dialog.focus, 1);
    }

    #[test]
    fn delete_playlist_dialog_carries_id() {
        let dialog = DialogState::delete_playlist(7, "深夜循环");
        assert_eq!(dialog.kind, DialogKind::DeletePlaylist(7));
        assert!(dialog.message.contains("深夜循环"));
        assert_eq!(dialog.buttons.last().map(String::as_str), Some("删除"));
    }

    #[test]
    fn navigating_away_closes_inline_editors() {
        let mut state = AppState::default();
        state.navigate(Screen::Search);
        state.search.editing = true;
        state.navigate(Screen::Home);
        assert!(
            !state.search.editing,
            "the hidden search box released the keys"
        );

        state.navigate(Screen::Settings);
        state.settings.editing = Some(TextEdit::new(None, "x", "y"));
        state.navigate(Screen::Home);
        assert!(
            !state.settings.is_editing(),
            "the hidden settings field released the keys"
        );
        state.navigate(Screen::Settings);
        state.settings.editing = Some(TextEdit::new(None, "x", "y"));
        assert!(state.back());
        assert!(!state.settings.is_editing(), "back also closes the editor");
    }

    #[test]
    fn open_playlist_switches_rows_and_close_restores_the_playlist_row() {
        let mut state = AppState::default();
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
        state.library.tab = LibraryTab::Playlists;
        state.library.selection = 1;
        let track = Track {
            id: mm_core::TrackId(42),
            title: "歌单曲目".to_string(),
            ..Default::default()
        };

        state
            .library
            .open_playlist(7, "夜跑".to_string(), vec![track.clone()], 1);
        assert_eq!(state.library.visible_len(), 1);
        assert_eq!(
            state.library.selected_track().map(|item| item.id),
            Some(track.id)
        );
        assert!(
            state.playlist_at_selection().is_none(),
            "the open track list is not a playlist row"
        );
        assert_eq!(
            state.library.playlist_open.as_ref().map(|open| open.id),
            Some(7)
        );

        assert!(state.library.close_playlist());
        assert!(state.library.playlist_open.is_none());
        assert_eq!(state.library.visible_len(), 2);
        assert_eq!(
            state.library.selection, 1,
            "closing returns to the playlist row that was opened"
        );
        assert_eq!(state.playlist_at_selection().map(|(id, _)| id), Some(7));
    }

    #[test]
    fn rename_playlist_dialog_returns_the_new_name() {
        let mut state = AppState::default();
        state.open_dialog(DialogState::rename_playlist(7, "夜跑"));
        let dialog = state.dialog.as_ref().expect("rename dialog");
        assert_eq!(dialog.kind, DialogKind::RenamePlaylist(7));
        assert_eq!(
            dialog.input.as_ref().map(|edit| edit.buffer.as_str()),
            Some("夜跑")
        );
        if let Some(input) = state.dialog.as_mut().and_then(|item| item.input.as_mut()) {
            input.buffer = "晨跑".to_string();
            input.cursor = 2;
        }
        let actions = state.confirm_dialog();
        assert!(
            matches!(
                actions.as_slice(),
                [Action::Library(LibraryAction::RenamePlaylist { id: 7, name })] if name == "晨跑"
            ),
            "rename playlist: {actions:?}"
        );
    }

    #[test]
    fn scan_progress_percent_and_finish() {
        let mut scan = ScanProgress::started(1_000);
        assert_eq!(scan.percent(), 0);
        scan.total = 200;
        scan.processed = 50;
        assert_eq!(scan.percent(), 25);
        assert!(scan.is_busy());
        scan.updated_ms = 3_500;
        assert_eq!(scan.elapsed_ms(), 2_500);
        scan.finish(4_000, 0);
        assert_eq!(scan.percent(), 100);
        assert!(!scan.is_busy());
        assert_eq!(scan.phase, ScanPhase::Done);
    }

    #[test]
    fn app_state_defaults_are_sane() {
        let state = AppState::default();
        assert_eq!(state.screen, Screen::Home);
        assert!(!state.should_quit);
        assert_eq!(state.theme.name, "default");
        assert!(state.queue.is_empty());
        assert!(state.dialog.is_none());
        assert_eq!(state.tick_ms(), 250);
    }

    #[test]
    fn apply_event_updates_player_and_queue() {
        let mut state = AppState::default();
        let tracks = demo_tracks();
        state.apply_event(PlayerEvent::Queue(tracks.clone()));
        assert_eq!(state.queue.len(), tracks.len());
        state.apply_event(PlayerEvent::Track(Some(tracks[0].clone())));
        assert_eq!(
            state.current_track().map(|t| t.title.as_str()),
            Some("First Love")
        );
        state.apply_event(PlayerEvent::Position {
            position_ms: 1_000,
            duration_ms: 2_000,
        });
        assert!((state.progress() - 0.5).abs() < 1e-6);
        state.apply_event(PlayerEvent::Volume(0.3));
        assert!((state.now.volume - 0.3).abs() < 1e-6);
        state.apply_event(PlayerEvent::Mode {
            repeat: RepeatMode::One,
            shuffle: true,
        });
        assert_eq!(state.repeat, RepeatMode::One);
        assert!(state.shuffle);
        state.apply_event(PlayerEvent::Error("解码失败".to_string()));
        assert_eq!(state.last_error.as_deref(), Some("解码失败"));
        assert!(state.toast.is_some());
    }

    #[test]
    fn apply_eq_event_replaces_settings() {
        let mut state = AppState::default();
        let mut settings = EqSettings::default();
        settings.gains[0] = 3.0;
        settings.preset = "rock".to_string();
        state.apply_event(PlayerEvent::Eq(Box::new(settings)));
        assert!((state.eq.settings.gains[0] - 3.0).abs() < 1e-6);
        assert_eq!(state.eq.settings.preset, "rock");
        assert_eq!(
            state.eq.preset_index, 1,
            "the chip cursor should follow the applied preset"
        );
        match state.eq_action() {
            Action::Player(PlayerCommand::ApplyEq(settings)) => {
                assert!((settings.gains[0] - 3.0).abs() < 1e-6);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn apply_config_syncs_the_preset_chip_cursor() {
        let mut config = Config::default();
        config.eq_preset = Some("classical".to_string());
        let mut state = AppState::default();
        state.apply_config(&config);
        assert_eq!(state.eq.settings.preset, "classical");
        let expected = BUILTIN_PRESETS
            .iter()
            .position(|preset| preset.key == "classical")
            .expect("classical preset");
        assert_eq!(state.eq.preset_index, expected);

        config.eq_preset = Some("custom:mine".to_string());
        state.apply_config(&config);
        assert_eq!(
            state.eq.preset_index, expected,
            "custom presets leave the built-in cursor where it was"
        );
    }

    #[test]
    fn navigation_pushes_and_pops() {
        let mut state = AppState::default();
        state.navigate(Screen::Library);
        state.navigate(Screen::Eq);
        assert_eq!(state.screen, Screen::Eq);
        assert_eq!(state.screen_stack, vec![Screen::Home, Screen::Library]);
        assert!(state.back());
        assert_eq!(state.screen, Screen::Library);
        assert!(state.back());
        assert_eq!(state.screen, Screen::Home);
        assert!(!state.back());
    }

    #[test]
    fn toast_expires_after_tick_budget() {
        let mut state = AppState::default();
        state.set_toast("已保存");
        assert!(state.toast.is_some());
        for _ in 0..TOAST_TICKS {
            state.tick();
        }
        assert!(state.toast.is_none());
    }

    #[test]
    fn key_label_for_reads_defaults_then_overrides() {
        let mut state = AppState::default();
        assert_eq!(state.key_label_for("eq"), "e");
        assert_eq!(state.key_label_for("rescan"), "R");
        state
            .key_bindings
            .push(("eq".to_string(), "ctrl-e".to_string()));
        assert_eq!(state.key_label_for("eq"), "Ctrl-e");
    }

    #[test]
    fn note_played_updates_the_recent_shelf_immediately() {
        let mut state = AppState::demo();
        let track = state.library.tracks[2].clone();
        let title = track.title.clone();
        state.note_played(&track);
        assert_eq!(state.home.recent[0].title, title);
        assert_eq!(state.home.recent[0].id, track.id);
    }

    #[test]
    fn set_tracks_sorts_and_refreshes_home() {
        let mut state = AppState::default();
        let tracks = demo_tracks();
        state.library.history = tracks.iter().rev().cloned().collect();
        state.library.favorites = tracks.iter().filter(|t| t.rating == 5).cloned().collect();
        // A duplicate play must not occupy two shelf rows.
        state.library.history.insert(0, tracks[9].clone());
        state.set_tracks(tracks);
        assert_eq!(state.library.tracks.len(), 10);
        assert_eq!(
            state.home.recent.len(),
            10,
            "duplicates collapse on the shelf"
        );
        assert_eq!(state.home.recent[0].title, "Idol");
        assert_eq!(state.home.favourites.len(), 5);
        assert!(
            state.home.favourites.iter().all(|t| state
                .library
                .favorites
                .iter()
                .any(|f| f.id == t.id))
        );
    }

    #[test]
    fn online_results_append_or_replace() {
        let mut state = AppState::default();
        let track = RemoteTrack {
            id: "1".to_string(),
            title: "Lemon".to_string(),
            artist: "米津玄師".to_string(),
            ..RemoteTrack::default()
        };
        let page = CategorySearchPage {
            category: SearchCategory::Song,
            items: vec![SearchHit::Track(track.clone())],
            total: 1,
            category_totals: vec![(SearchCategory::Song, 1)],
            page: 1,
            has_more: false,
        };
        state.set_online_results(page.clone(), false);
        assert_eq!(state.search.online.len(), 1);
        assert_eq!(state.search.category, SearchCategory::Song);
        assert_eq!(
            state.search.category_totals,
            vec![(SearchCategory::Song, 1)]
        );
        assert!(!state.search.loading);
        state.set_online_results(page, true);
        assert_eq!(state.search.online.len(), 2);
    }

    #[test]
    fn online_split_keeps_both_panes_usable() {
        assert_eq!(online_split_left(0, None), 0);
        assert_eq!(online_split_left(100, None), 46);
        assert_eq!(online_split_left(80, None), 36);
        assert_eq!(online_split_left(100, Some(1)), 25);
        assert_eq!(online_split_left(100, Some(u16::MAX)), 75);
        for width in [30u16, 80, 100, 160, 300] {
            let min = online_split_left(width, Some(0));
            let max = online_split_left(width, Some(u16::MAX));
            assert!(min >= 12.min(width / 2), "width {width} min {min}");
            assert!(max <= width.saturating_sub(12.min(width / 2)));
            assert!(min <= max, "width {width}: {min} > {max}");
            let default = online_split_left(width, None);
            assert!(default >= min && default <= max);
        }
    }

    #[test]
    fn cover_bytes_roundtrip_and_invalid_input() {
        let mut state = AppState::default();
        assert!(!state.set_cover_bytes(b"not an image"));
        assert!(state.cover.is_none());
        assert!(state.last_error.is_some());
    }

    #[test]
    fn remote_track_of_keeps_the_cover_url() {
        let track = Track {
            source: mm_core::SourceKind::Remote,
            remote_id: Some("1|hash|".to_string()),
            title: "晴天".to_string(),
            cover_url: Some("http://img.test/cover.jpg".to_string()),
            ..Track::default()
        };
        let remote = remote_track_of(&track).expect("remote track");
        assert_eq!(
            remote.cover_url.as_deref(),
            Some("http://img.test/cover.jpg")
        );
    }

    #[test]
    fn demo_is_populated() {
        let state = AppState::demo();
        assert_eq!(state.library.tracks.len(), 10);
        assert!(!state.lyrics.lines.is_empty());
        assert!(state.now.track.is_some());
        assert!(state.scan.is_some());
        assert!(!state.queue.is_empty());
    }

    #[test]
    fn greeting_covers_the_clock() {
        assert_eq!(greeting_for_hour(3), "夜深了");
        assert_eq!(greeting_for_hour(7), "早上好");
        assert_eq!(greeting_for_hour(15), "下午好");
        assert_eq!(greeting_for_hour(21), "晚上好");
    }

    #[test]
    fn share_code_dialog_has_input() {
        let dialog = DialogState::share_code(true);
        assert_eq!(dialog.kind, DialogKind::ShareCode);
        let input = dialog.input.as_ref().expect("input");
        assert_eq!(input.buffer, "MEQ:2.0:");
        assert!(
            dialog.is_confirm(),
            "the import dialog must start with 导入 focused so Enter imports"
        );
        assert_eq!(dialog.focused_button(), "导入");
        let export = DialogState::share_code(false);
        assert!(export.input.is_none());
    }

    #[test]
    fn channel_mode_sliders_edit_the_array_the_dsp_reads() {
        let mut panel = EqPanel::default();
        // Left/Right run the shared stereo chain in the DSP, so they must edit
        // and display the same gains array.
        panel.settings.channel_mode = ChannelMode::Left;
        panel.set_gain(3, 2.5);
        assert!((panel.settings.gains[3] - 2.5).abs() < 1e-6);
        assert!((panel.band_gain(3) - 2.5).abs() < 1e-6);
        panel.settings.channel_mode = ChannelMode::Right;
        panel.band = 3;
        panel.nudge_gain(1);
        assert!((panel.settings.gains[3] - 3.0).abs() < 1e-6);
        assert!((panel.curve_gains()[3] - 3.0).abs() < 1e-6);

        // Independent keeps separate sets and follows the edited channel.
        panel.settings.channel_mode = ChannelMode::Independent;
        panel.editing_channel = 0;
        panel.set_gain(5, 4.0);
        assert!((panel.settings.left_gains[5] - 4.0).abs() < 1e-6);
        assert!((panel.settings.right_gains[5]).abs() < 1e-6);
        let left_shown = panel.band_gain(5);
        panel.editing_channel = 1;
        assert!((panel.band_gain(5)).abs() < 1e-6, "right starts flat");
        assert!(
            (left_shown - 4.0).abs() < 1e-6,
            "left channel gain was visibly 4 dB before switching"
        );
        panel.set_gain(5, -2.0);
        assert!((panel.settings.right_gains[5] + 2.0).abs() < 1e-6);
        assert!((panel.band_gain(5) + 2.0).abs() < 1e-6);
        panel.editing_channel = 0;
        assert!((panel.band_gain(5) - 4.0).abs() < 1e-6);
    }

    #[test]
    fn settings_view_cycles_values() {
        let config = Config::default();
        let mut view = SettingsView::default();
        view.section = SettingsSection::Ui;
        view.rebuild(&config, &config.keys);
        assert!(!view.items.is_empty());
        let edit = view.cycle_value(1);
        assert!(matches!(edit, Some(SettingsEdit::Set(_, _))));
        view.move_row(1);
        assert_eq!(view.row, 1);
        view.begin_edit();
        assert!(
            view.is_editing()
                || view
                    .current()
                    .map(|i| !matches!(i.kind, SettingKind::Text))
                    .unwrap_or(true)
        );
        view.cancel_edit();
        assert!(!view.is_editing());
    }

    #[test]
    fn theme_switch_updates_state() {
        let mut state = AppState::default();
        state.set_theme("moekoe");
        assert_eq!(state.theme_name, "moekoe");
        assert_eq!(state.config.ui.theme, "moekoe");
    }

    #[test]
    fn queue_selection_clamps_on_shrink() {
        let mut state = AppState::default();
        state.set_queue(demo_tracks());
        state.queue_selection = 9;
        state.set_queue(demo_tracks().into_iter().take(3).collect());
        assert_eq!(state.queue_selection, 2);
    }

    #[test]
    fn repeat_setting_offers_the_shuffle_mode_it_can_store() {
        // Cycle: off -> all -> one -> shuffle -> off. If "shuffle" is missing
        // from the choices, a config in RepeatMode::Shuffle shows the value
        // "shuffle", cycle_value fails to find it (unwrap_or(0)) and jumps to
        // "all" instead of wrapping to "off"; worse, the mode could not be
        // selected from the settings screen at all.
        let mut config = Config::default();
        config.playback.repeat = RepeatMode::Off;
        let mut view = SettingsView {
            section: SettingsSection::Playback,
            ..Default::default()
        };
        view.rebuild(&config, &config.keys);
        let row = view
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Repeat)
            .expect("repeat row");
        view.row = row;
        let mut seen = Vec::new();
        for _ in 0..4 {
            let edit = view.cycle_value(1).expect("choice edit");
            if let SettingsEdit::Set(SettingsKey::Repeat, value) = edit {
                seen.push(value);
            }
        }
        assert_eq!(seen, vec!["all", "one", "shuffle", "off"]);

        // A stored shuffle mode wraps forward to off, not back to all.
        config.playback.repeat = RepeatMode::Shuffle;
        view.rebuild(&config, &config.keys);
        view.row = row;
        let edit = view.cycle_value(1).expect("choice edit");
        assert!(
            matches!(
                edit,
                SettingsEdit::Set(SettingsKey::Repeat, ref value) if value == "off"
            ),
            "shuffle + 1 must wrap to off: {edit:?}"
        );
    }

    #[test]
    fn lyrics_section_lists_the_online_rows() {
        let config = Config::default();
        let items = build_section(SettingsSection::Lyrics, &config, &config.keys);
        let keys: Vec<&SettingsKey> = items.iter().map(|item| &item.key).collect();
        assert!(
            keys.contains(&&SettingsKey::FetchOnlineLyrics),
            "the lyrics section should list 在线获取歌词"
        );
        assert!(
            keys.contains(&&SettingsKey::SaveOnlineLyrics),
            "the lyrics section should list 回写歌词文件"
        );
        assert_eq!(
            SettingsKey::FetchOnlineLyrics.as_str(),
            "lyrics.fetchOnline"
        );
        assert_eq!(SettingsKey::SaveOnlineLyrics.as_str(), "lyrics.saveOnline");

        let fetch = items
            .iter()
            .find(|item| item.key == SettingsKey::FetchOnlineLyrics)
            .expect("fetch row");
        assert_eq!(fetch.label, "在线获取歌词");
        assert!(fetch.hint.contains("酷狗"));
        assert_eq!(fetch.value, "开启");

        let save = items
            .iter()
            .find(|item| item.key == SettingsKey::SaveOnlineLyrics)
            .expect("save row");
        assert_eq!(save.label, "回写歌词文件");
        assert!(save.hint.contains("不覆盖"));
        assert_eq!(save.value, "开启");

        // The new rows come right after 扫描同目录歌词.
        let scan = items
            .iter()
            .position(|item| item.key == SettingsKey::ScanSidecar)
            .expect("scan-sidecar row");
        assert_eq!(keys[scan + 1], &SettingsKey::FetchOnlineLyrics);
        assert_eq!(keys[scan + 2], &SettingsKey::SaveOnlineLyrics);
    }

    #[test]
    fn reset_section_only_touches_the_rows_it_owns() {
        let mut config = Config::default();
        config.audio.buffer_ms = 200;
        config.audio.volume = 0.31;
        config.playback.speed = 1.75;
        config.playback.sleep_stop_after_current = true;
        config.library.extensions = vec!["mp3".to_string()];
        config.library.index_embedded_lyrics = false;
        config.ui.theme = "moekoe".to_string();
        config.ui.sort = SortKey::Artist;
        config.ui.mouse = false;
        config.ui.scroll_lines = 7;

        AppState::reset_section(&mut config, SettingsSection::Audio);
        assert_eq!(config.audio.buffer_ms, 40, "audio rows go back to defaults");
        assert_eq!(config.ui.theme, "moekoe", "other sections keep their value");
        assert!(
            (config.audio.volume - 0.31).abs() < 1e-6,
            "audio.volume has no settings row, so it must survive"
        );
        assert!((config.playback.speed - 1.75).abs() < 1e-6);

        AppState::reset_section(&mut config, SettingsSection::Playback);
        assert_eq!(config.playback.speed, 1.0);
        assert!(
            !config.playback.sleep_stop_after_current,
            "playback row resets"
        );

        AppState::reset_section(&mut config, SettingsSection::Library);
        assert_eq!(
            config.library.extensions,
            Config::default().library.extensions,
            "the extensions row resets"
        );
        assert!(
            config.library.index_embedded_lyrics,
            "the visible 索引内嵌歌词 row resets to its default (on)"
        );

        AppState::reset_section(&mut config, SettingsSection::Ui);
        assert_eq!(config.ui.theme, "default");
        assert_eq!(config.ui.sort, SortKey::Title);
        assert!(config.ui.mouse);
        assert_eq!(config.ui.scroll_lines, 3);
        assert!((config.audio.volume - 0.31).abs() < 1e-6);

        config.keys.insert("playPause".to_string(), "x".to_string());
        AppState::reset_section(&mut config, SettingsSection::Keys);
        assert!(config.keys.is_empty(), "keys reset drops the overrides");

        AppState::reset_section(&mut config, SettingsSection::About);
        assert!(config.keys.is_empty(), "About is read-only");
    }

    #[test]
    fn settings_rows_cover_previously_unwired_controls() {
        let config = Config::default();

        let audio = build_section(SettingsSection::Audio, &config, &config.keys);
        let exclusive = audio
            .iter()
            .find(|item| item.key == SettingsKey::Exclusive)
            .expect("exclusive row");
        if cfg!(windows) {
            assert!(
                exclusive.hint.contains("WASAPI 独占") && exclusive.hint.contains("回退共享"),
                "Windows hint must describe real exclusive with shared fallback: {}",
                exclusive.hint
            );
        } else if cfg!(target_os = "linux") {
            assert!(
                exclusive.hint.contains("ALSA")
                    && exclusive.hint.contains("独占")
                    && exclusive.hint.contains("回退共享"),
                "Linux hint must describe ALSA hw exclusive with shared fallback: {}",
                exclusive.hint
            );
        } else {
            assert!(
                exclusive.hint.contains("仅共享输出"),
                "non-Windows/non-Linux hint must state the platform limitation: {}",
                exclusive.hint
            );
        }

        let playback = build_section(SettingsSection::Playback, &config, &config.keys);
        let speed = playback
            .iter()
            .find(|item| item.key == SettingsKey::Speed)
            .expect("speed row");
        match &speed.kind {
            SettingKind::Number { min, max, .. } => {
                assert!((*min - 0.1).abs() < 1e-9, "speed min {min}");
                assert!((*max - 5.0).abs() < 1e-9, "speed max {max}");
            }
            other => panic!("speed row must be numeric: {other:?}"),
        }
        assert!(
            speed.hint.contains("不变调变速") && speed.hint.contains("0.1–5.0×"),
            "pitch-preserving hint missing: {}",
            speed.hint
        );
        let stop = playback
            .iter()
            .find(|item| item.key == SettingsKey::SleepStopAfterCurrent)
            .expect("sleep stop-after-current row");
        assert!(matches!(stop.kind, SettingKind::Toggle));
        assert_eq!(stop.value, "关闭");
        // Toggling the field shows up on the row.
        let mut on = config.clone();
        on.playback.sleep_stop_after_current = true;
        let playback_on = build_section(SettingsSection::Playback, &on, &on.keys);
        let stop_on = playback_on
            .iter()
            .find(|item| item.key == SettingsKey::SleepStopAfterCurrent)
            .expect("sleep stop-after-current row");
        assert_eq!(stop_on.value, "开启");

        let library = build_section(SettingsSection::Library, &config, &config.keys);
        let embedded = library
            .iter()
            .find(|item| item.key == SettingsKey::IndexEmbeddedLyrics)
            .expect("embedded-lyrics index row (v0.3.0 M3-08)");
        assert!(matches!(embedded.kind, SettingKind::Toggle));
        assert_eq!(embedded.label, "索引内嵌歌词");
        assert_eq!(embedded.value, "开启");
        assert_eq!(
            SettingsKey::IndexEmbeddedLyrics.as_str(),
            "library.indexEmbeddedLyrics"
        );
        let extensions = library
            .iter()
            .find(|item| item.key == SettingsKey::Extensions)
            .expect("extensions row");
        assert!(matches!(extensions.kind, SettingKind::Text));
        assert!(
            extensions.value.contains("flac"),
            "value: {}",
            extensions.value
        );

        let ui = build_section(SettingsSection::Ui, &config, &config.keys);
        let sort = ui
            .iter()
            .find(|item| item.key == SettingsKey::Sort)
            .expect("sort row");
        match &sort.kind {
            SettingKind::Choice(options) => {
                assert_eq!(options.len(), SortKey::ALL.len());
                for key in SortKey::ALL {
                    assert!(
                        options.contains(&key.slug().to_string()),
                        "missing sort choice {}",
                        key.slug()
                    );
                }
                assert!(
                    options.contains(&"title".to_string()),
                    "the default Title sort must be selectable"
                );
            }
            other => panic!("sort row must be a choice: {other:?}"),
        }
        assert_eq!(sort.value, "title");
        let mouse = ui
            .iter()
            .find(|item| item.key == SettingsKey::Mouse)
            .expect("mouse row");
        assert!(matches!(mouse.kind, SettingKind::Toggle));
        assert_eq!(mouse.value, "开启");
    }

    #[test]
    fn speed_setting_cycles_within_engine_bounds() {
        let mut config = Config::default();
        config.playback.speed = 0.1;
        let mut view = SettingsView {
            section: SettingsSection::Playback,
            ..Default::default()
        };
        view.rebuild(&config, &config.keys);
        view.row = view
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Speed)
            .expect("speed row");
        let edit = view.cycle_value(-1).expect("speed edit");
        assert!(
            matches!(edit, SettingsEdit::Set(SettingsKey::Speed, ref value) if value == "0.1"),
            "low bound clamped edit: {edit:?}"
        );
        config.playback.speed = 5.0;
        view.rebuild(&config, &config.keys);
        view.row = view
            .items
            .iter()
            .position(|item| item.key == SettingsKey::Speed)
            .expect("speed row");
        let edit = view.cycle_value(1).expect("speed edit");
        assert!(
            matches!(edit, SettingsEdit::Set(SettingsKey::Speed, ref value) if value == "5"),
            "high bound clamped edit: {edit:?}"
        );
    }

    #[test]
    fn start_screen_choices_are_restorable_pages_only() {
        let choices = start_screen_choices();
        for tool in ["queue", "eq", "settings", "search", "account", "help"] {
            assert!(
                !choices.contains(&tool.to_string()),
                "tool screen {tool} must not be a start choice"
            );
        }
        for page in [
            "home",
            "library",
            "online",
            "favorites",
            "history",
            "playlists",
            "nowplaying",
        ] {
            assert!(
                choices.contains(&page.to_string()),
                "start page {page} missing: {choices:?}"
            );
        }
        for key in &choices {
            let screen = Screen::from_key(key).expect("valid screen key");
            assert!(!screen.is_tool(), "choice {key} must not be a tool screen");
        }
        let config = Config::default();
        let items = build_section(SettingsSection::Ui, &config, &config.keys);
        let row = items
            .iter()
            .find(|item| item.key == SettingsKey::StartScreen)
            .expect("start screen row");
        match &row.kind {
            SettingKind::Choice(options) => assert_eq!(options, &choices),
            other => panic!("start screen row must be a choice: {other:?}"),
        }
    }

    #[test]
    fn modified_sort_uses_file_mtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let older = dir.path().join("older.wav");
        let newer = dir.path().join("newer.wav");
        std::fs::write(&older, b"a").unwrap();
        std::fs::write(&newer, b"b").unwrap();
        let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        let new_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(new_time)
            .unwrap();
        let mut old_track = Track::local(older.clone());
        old_track.added_at = 999; // newer added_at must not beat mtime
        let mut new_track = Track::local(newer.clone());
        new_track.added_at = 1;
        let mut view = LibraryView::default();
        view.tracks = vec![new_track, old_track];
        view.sort = SortKey::Modified;
        view.apply_sort();
        assert_eq!(view.tracks[0].path.as_deref(), Some(older.as_path()));
        assert_eq!(view.tracks[1].path.as_deref(), Some(newer.as_path()));
        view.sort_desc = true;
        view.apply_sort();
        assert_eq!(view.tracks[0].path.as_deref(), Some(newer.as_path()));
    }

    #[test]
    fn parse_extensions_normalises_and_falls_back() {
        assert_eq!(
            parse_extensions("flac, .MP3;  ogg  flac"),
            vec!["flac".to_string(), "mp3".to_string(), "ogg".to_string()]
        );
        assert_eq!(
            parse_extensions("   , ;"),
            Config::default().library.extensions
        );
    }

    #[test]
    fn logout_dialog_confirms_into_a_logout_action() {
        let mut state = AppState::default();
        let dialog = DialogState::logout();
        assert_eq!(dialog.kind, DialogKind::Logout);
        assert_eq!(dialog.title, "退出登录");
        assert!(dialog.message.contains("扫码"));
        assert_eq!(
            dialog.buttons,
            vec!["取消".to_string(), "退出登录".to_string()]
        );

        state.open_dialog(dialog);
        state.dialog.as_mut().expect("dialog").focus = 1;
        let actions = state.confirm_dialog();
        assert!(matches!(
            actions.as_slice(),
            [Action::Login(LoginAction::Logout)]
        ));
        assert!(state.dialog.is_none());
        assert!(!state.should_quit, "logging out must not quit the app");
    }

    #[test]
    fn remove_track_dialog_carries_the_playlist_it_was_opened_from() {
        let mut state = AppState::default();
        state.library.playlists = vec![Playlist {
            id: 3,
            name: "喜欢".to_string(),
            ..Default::default()
        }];
        let track = Track {
            id: TrackId(42),
            title: "发如雪".into(),
            ..Track::local("song.wav")
        };
        let playlist = PlaylistOpen {
            id: 9,
            name: "夜跑".into(),
            ..PlaylistOpen::default()
        };
        state.open_dialog(DialogState::remove_track(&track, &playlist).unwrap());
        state.dialog.as_mut().expect("dialog").focus = 1;
        assert!(
            matches!(
                state.take_dialog_confirm(),
                Some(DialogConfirm::RemoveTrack {
                    track: target,
                    playlist: 9
                }) if target.matches(&track)
            ),
            "the confirm payload must use the playlist the dialog was opened from"
        );
    }

    #[test]
    fn rating_updates_the_local_track_in_search_and_playlist_views() {
        let mut state = AppState::default();
        let local = Track {
            id: TrackId(7),
            rating: 2,
            ..Track::local("current.wav")
        };
        let unrelated = Track {
            id: TrackId(8),
            rating: 1,
            ..Track::default()
        };
        let remote = Track {
            id: local.id,
            source: mm_core::SourceKind::Remote,
            ..Track::default()
        };
        state.library.tracks = vec![local.clone()];
        state
            .library
            .open_playlist(5, "夜跑".into(), vec![local.clone()], 0);
        state.search.results = vec![local.clone(), unrelated, remote];
        state.home.recent = vec![local.clone()];
        let stale = Track {
            id: local.id,
            ..Track::local("old.wav")
        };
        state.set_queue(vec![local.clone(), stale]);
        state.set_now_track(Some(local.clone()));

        state.set_track_rating(&TrackTarget::of(&local).unwrap(), 4);
        assert_eq!(state.queue[1].rating, 0);

        assert_eq!(state.library.tracks[0].rating, 4);
        assert_eq!(state.library.playlist_open.unwrap().tracks[0].rating, 4);
        assert_eq!(state.search.results[0].rating, 4);
        assert_eq!(state.search.results[1].rating, 1);
        assert_eq!(state.search.results[2].rating, 0);
        assert_eq!(state.home.recent[0].rating, 4);
        assert_eq!(state.queue[0].rating, 4);
        assert_eq!(state.now.track.unwrap().rating, 4);
    }

    #[test]
    fn queue_and_playlist_lookups() {
        let mut state = AppState::default();
        let tracks = demo_tracks();
        state.set_queue(tracks.clone());
        assert_eq!(state.queue_index_of(tracks[2].id), Some(2));
        assert_eq!(state.queue_index_of(TrackId(999)), None);

        state.library.tab = LibraryTab::Playlists;
        state.library.playlists = vec![
            Playlist {
                id: 5,
                name: "深夜".to_string(),
                ..Default::default()
            },
            Playlist {
                id: 6,
                name: "通勤".to_string(),
                ..Default::default()
            },
        ];
        state.library.selection = 1;
        assert_eq!(state.playlist_at_selection(), Some((6, "通勤".to_string())));

        state.library.tab = LibraryTab::Tracks;
        assert_eq!(
            state.playlist_at_selection(),
            None,
            "only the playlists tab has a playlist under the cursor"
        );
    }

    #[test]
    fn lyric_follow_resets_with_the_track_but_help_scroll_is_kept() {
        let mut state = AppState::default();
        assert!(state.lyrics_follow, "following is on by default");
        assert_eq!(state.help_offset, 0);

        state.lyrics_follow = false;
        state.help_offset = 7;
        state.set_now_track(Some(demo_tracks()[0].clone()));
        assert!(state.lyrics_follow);
        assert_eq!(state.help_offset, 7, "a track change must not scroll Help");

        state.lyrics_follow = false;
        state.set_lyrics(sample_lyrics());
        assert!(state.lyrics_follow);
        assert_eq!(state.help_offset, 7);

        state.lyrics_follow = false;
        state.apply_event(PlayerEvent::Track(Some(demo_tracks()[1].clone())));
        assert!(state.lyrics_follow);
        assert_eq!(state.help_offset, 7);
    }

    #[test]
    fn advanced_loudness_compensation_edits_the_effect_slider() {
        let mut state = AppState::default();
        let index = state
            .eq
            .advanced_items()
            .iter()
            .position(|item| item.label == "响度补偿")
            .expect("loudness row");
        state.eq.advanced_index = index;
        state.eq.settings.effects_enabled = false;
        assert_eq!(state.eq.advanced_value(AdvancedKey::LoudnessComp), "0");
        state.eq.nudge_advanced(2);
        assert_eq!(
            state.eq.settings.effects().loudness_compensation,
            10.0,
            "nudging adjusts loudnessCompensation, not the effects relay"
        );
        assert!(state.eq.settings.effects_enabled);
        assert_eq!(state.eq.advanced_value(AdvancedKey::LoudnessComp), "10");
    }

    #[test]
    fn library_selection_clamps_when_collections_shrink() {
        let mut state = AppState::demo();
        state.library.tab = LibraryTab::Favorites;
        state.library.liked_tracks = state.library.tracks.iter().take(2).cloned().collect();
        state.library.selection = 1;
        let second = state.library.liked_tracks[1].id;
        state.library.liked_tracks.truncate(1);
        assert_eq!(
            state.selected_track().map(|track| track.id),
            Some(state.library.liked_tracks[0].id),
            "lookups clamp to the last survivor instead of returning None"
        );
        state.library.clamp();
        assert_eq!(state.library.selection, 0);
        let _ = second;
    }

    #[test]
    fn settings_rows_refresh_after_external_config_changes() {
        let mut state = AppState::default();
        state.navigate(Screen::Settings);
        state.settings.section = SettingsSection::Ui;
        state.refresh_settings_rows();
        let theme = |state: &AppState| {
            state
                .settings
                .items
                .iter()
                .find(|item| item.key == crate::action::SettingsKey::Theme)
                .map(|item| item.value.clone())
                .expect("theme row")
        };
        state.set_theme("light");
        assert_eq!(theme(&state), "light");
        state.navigate(Screen::Home);
        state.config.ui.theme = "default".to_string();
        state.navigate(Screen::Settings);
        assert_eq!(theme(&state), "default");
    }

    #[test]
    fn lyrics_status_starts_idle_and_is_reset_by_a_track_change() {
        let mut state = AppState::default();
        assert_eq!(state.lyrics_status, LyricsStatus::Idle);

        state.set_lyrics(sample_lyrics());
        state.set_lyrics_status(LyricsStatus::Loaded {
            origin: LyricOrigin::Online,
            detail: "在线 KRC · 发如雪".to_string(),
        });
        assert!(matches!(
            state.lyrics_status,
            LyricsStatus::Loaded {
                origin: LyricOrigin::Online,
                ..
            }
        ));

        let tracks = demo_tracks();
        state.apply_event(PlayerEvent::Track(Some(tracks[0].clone())));
        assert_eq!(
            state.lyrics_status,
            LyricsStatus::Idle,
            "a new track must clear the lyric load state"
        );

        state.set_lyrics_status(LyricsStatus::Loading);
        state.set_now_track(Some(tracks[1].clone()));
        assert_eq!(
            state.lyrics_status,
            LyricsStatus::Idle,
            "set_now_track must clear the lyric load state"
        );

        // Replacing the document also drops the old status.
        state.set_lyrics_status(LyricsStatus::Failed("网络超时".to_string()));
        state.set_lyrics(sample_lyrics());
        assert_eq!(state.lyrics_status, LyricsStatus::Idle);
    }

    #[test]
    fn tool_windows_toggle_focus_and_close() {
        let mut state = AppState::demo();
        state.viewport = Rect::new(0, 0, 140, 44);
        assert!(state.toggle_tool_window(Screen::Queue));
        assert!(state.window_focused(Screen::Queue));
        assert_eq!(state.active_screen(), Screen::Queue);
        assert_eq!(state.screen, Screen::Home, "the main page stays put");

        // A second tool opens alongside the first and takes focus.
        assert!(state.toggle_tool_window(Screen::Settings));
        assert_eq!(state.windows, vec![Screen::Queue, Screen::Settings]);
        assert!(state.window_focused(Screen::Settings));

        // Triggering the unfocused window raises it instead of closing it.
        assert!(!state.toggle_tool_window(Screen::Queue));
        assert!(state.is_window_open(Screen::Settings));
        assert_eq!(state.windows, vec![Screen::Settings, Screen::Queue]);
        assert!(state.window_focused(Screen::Queue));

        // Triggering the focused window closes it and focus falls back.
        assert!(!state.toggle_tool_window(Screen::Queue));
        assert!(!state.is_window_open(Screen::Queue));
        assert!(state.window_focused(Screen::Settings));
        assert!(!state.toggle_tool_window(Screen::Settings));
        assert!(state.windows.is_empty());
        assert_eq!(state.active_screen(), Screen::Home);
    }

    #[test]
    fn closing_or_blurring_a_window_drops_its_inline_editor() {
        let mut state = AppState::demo();
        state.open_tool_window(Screen::Search);
        state.search.editing = true;
        // Focusing another window hides the search box and ends its edit.
        state.open_tool_window(Screen::Settings);
        assert!(!state.search.editing);
        assert!(state.window_focused(Screen::Settings));
        // Blurring keeps windows open but returns the keyboard to the main page.
        state.blur_windows();
        assert_eq!(state.active_screen(), state.screen);
        assert!(state.is_window_open(Screen::Settings));
        state.focus_tool_window(Screen::Search);
        state.search.editing = true;
        state.close_tool_window(Screen::Search);
        assert!(!state.search.editing);
        assert_eq!(state.focused_window(), Some(Screen::Settings));
    }

    #[test]
    fn escape_closes_the_focused_window_before_the_page_under_it() {
        let mut state = AppState::demo();
        state.navigate(Screen::Library);
        state.open_tool_window(Screen::Queue);
        assert!(state.back());
        assert!(!state.is_window_open(Screen::Queue));
        assert_eq!(state.screen, Screen::Library, "the page stays put");
        assert!(state.back());
        assert_eq!(state.screen, Screen::Home);
    }

    #[test]
    fn window_geometry_defaults_cascade_clamp_and_fill_the_content_area() {
        let mut state = AppState::demo();
        state.show_sidebar = true;
        state.viewport = Rect::new(0, 0, 160, 48);
        let content = state.content_area();
        assert_eq!(content.x, 24);
        state.open_tool_window(Screen::Queue);
        let queue = state.window_rect(Screen::Queue);
        assert_eq!(queue.width, content.width * 45 / 100);
        assert_eq!(queue.height, content.height * 75 / 100);
        assert!(queue.x >= content.x && queue.right() <= content.right());

        state.open_tool_window(Screen::Help);
        let help = state.window_rect(Screen::Help);
        assert!(
            help.x != queue.x || help.y != queue.y,
            "a second window cascades off the first"
        );
        assert!(help.right() <= content.right());
        assert!(help.bottom() <= content.bottom());

        // Drags are clamped inside the content area and remembered.
        state.move_window(Screen::Queue, 500, 900);
        let moved = state.window_rect(Screen::Queue);
        assert_eq!(moved.right(), content.right());
        assert_eq!(moved.bottom(), content.bottom());
        assert_eq!(moved.width, queue.width);

        // A stored rectangle larger than a small terminal fills its content.
        state.viewport = Rect::new(0, 0, 60, 14);
        let tiny = state.content_area();
        let forced = state.window_rect(Screen::Queue);
        assert_eq!(forced, tiny);
    }
}

#[cfg(test)]
mod v050_settings_tests {
    use super::*;

    #[test]
    fn new_v050_settings_rows_exist_and_script_choices_cover_six_profiles() {
        let config = Config::default();
        let keys = std::collections::BTreeMap::new();
        let audio = build_section(SettingsSection::Audio, &config, &keys);
        for wanted in [
            SettingsKey::NaturalTransition,
            SettingsKey::NaturalTransitionMs,
            SettingsKey::StartFadeMs,
            SettingsKey::PauseFadeMs,
            SettingsKey::AutoNextOnStreamError,
            SettingsKey::SpatialEnabled,
            SettingsKey::SpatialWetPercent,
            SettingsKey::SpatialPreset,
            SettingsKey::SpatialImportPath,
            SettingsKey::SpatialRename,
            SettingsKey::SpatialDelete,
            SettingsKey::DspEnabled,
            SettingsKey::DspProvider,
        ] {
            assert!(
                audio.iter().any(|row| row.key == wanted),
                "missing audio row {wanted:?}"
            );
            assert!(!wanted.as_str().is_empty());
        }
        let lyrics = build_section(SettingsSection::Lyrics, &config, &keys);
        for wanted in [
            SettingsKey::ShowRomanization,
            SettingsKey::FilterRegex,
            SettingsKey::LyricsTheme,
        ] {
            assert!(
                lyrics.iter().any(|row| row.key == wanted),
                "missing lyrics row {wanted:?}"
            );
        }
        let script_row = lyrics
            .iter()
            .find(|row| row.key == SettingsKey::LyricsScript)
            .expect("script row");
        match &script_row.kind {
            SettingKind::Choice(options) => {
                assert_eq!(
                    options.len(),
                    6,
                    "all six OpenCC profiles offered: {options:?}"
                );
                for variant in ScriptVariant::ALL {
                    assert!(options.contains(&script_str(variant).to_string()));
                }
            }
            other => panic!("script row kind changed: {other:?}"),
        }
        let theme_row = lyrics
            .iter()
            .find(|row| row.key == SettingsKey::LyricsTheme)
            .expect("theme row");
        match &theme_row.kind {
            SettingKind::Choice(options) => {
                assert_eq!(
                    options,
                    &vec![
                        "theme".to_string(),
                        "high-contrast".to_string(),
                        "warm".to_string(),
                        "mono".to_string()
                    ]
                );
            }
            other => panic!("theme row kind changed: {other:?}"),
        }
    }

    #[test]
    fn keys_section_lists_every_default_binding_with_effective_values() {
        let mut config = Config::default();
        let keys = std::collections::BTreeMap::new();
        let rows = build_section(SettingsSection::Keys, &config, &keys);
        let heading = rows
            .iter()
            .find(|row| row.key == SettingsKey::Key("keys.section.global".to_string()))
            .expect("group heading row");
        assert_eq!(heading.kind, SettingKind::Info);
        for (action, default_key) in crate::keymap::DEFAULT_BINDINGS {
            let row = rows
                .iter()
                .find(|row| row.key == SettingsKey::Key((*action).to_string()))
                .unwrap_or_else(|| panic!("missing keys row for {action}"));
            assert_eq!(row.kind, SettingKind::Text);
            assert_eq!(
                row.value, *default_key,
                "unoverridden row shows its default"
            );
            assert!(
                row.hint.contains(&format!("默认 {default_key}")),
                "hint should document the default: {}",
                row.hint
            );
            assert!(!row.hint.contains("已重绑"));
        }

        config.keys.insert("eq".to_string(), "ctrl-e".to_string());
        let rows = build_section(SettingsSection::Keys, &config, &config.keys);
        let eq_row = rows
            .iter()
            .find(|row| row.key == SettingsKey::Key("eq".to_string()))
            .expect("eq row");
        assert_eq!(eq_row.value, "ctrl-e");
        assert!(eq_row.hint.contains("已重绑"));
        let play_row = rows
            .iter()
            .find(|row| row.key == SettingsKey::Key("playPause".to_string()))
            .expect("playPause row");
        assert_eq!(play_row.value, "space");
    }

    #[test]
    fn audio_volume_and_provider_platform_are_read_only_rows() {
        let mut config = Config::default();
        config.audio.volume = 0.72;
        let keys = std::collections::BTreeMap::new();
        let audio = build_section(SettingsSection::Audio, &config, &keys);
        let volume = audio
            .iter()
            .find(|row| row.key == SettingsKey::Key("audio.volume".to_string()))
            .expect("volume read-only row");
        assert_eq!(volume.kind, SettingKind::Info);
        assert_eq!(volume.value, "72%");
        assert!(volume.hint.contains("只读"));

        let provider = build_section(SettingsSection::Provider, &config, &keys);
        let platform = provider
            .iter()
            .find(|row| row.key == SettingsKey::Key("provider.platform".to_string()))
            .expect("platform read-only row");
        assert_eq!(platform.kind, SettingKind::Info);
        assert!(platform.value.contains("lite"));
        assert!(platform.hint.contains("只读"));
    }

    #[test]
    fn unsupported_format_filter_and_cleanup_dialog() {
        let mut state = AppState::default();
        let mut ape = Track::local("/music/old.ape");
        ape.format = Some("ape".into());
        let mut flac = Track::local("/music/good.flac");
        flac.format = Some("flac".into());
        state.library.tracks = vec![ape, flac];
        assert_eq!(state.library.unsupported_count(), 1);
        state.library.unsupported_only = true;
        let rows: Vec<_> = state.library.filtered().collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].format.as_deref(), Some("ape"));
        let dialog = DialogState::remove_unsupported(1);
        assert_eq!(dialog.kind, DialogKind::RemoveUnsupported);
        assert!(dialog.message.contains("不会删除磁盘上的文件"));
        assert!(matches!(
            DialogConfirm::RemoveUnsupported.actions().as_slice(),
            [Action::Library(LibraryAction::RemoveUnsupportedFromIndex)]
        ));
    }

    #[test]
    fn scan_screen_variant_is_gone_from_keys_and_overlays() {
        assert!(Screen::from_key("scan").is_none());
        assert!(Screen::from_key("help").is_some());
        assert!(Screen::Help.is_overlay());
        assert!(!Screen::Settings.is_overlay());
    }
}
