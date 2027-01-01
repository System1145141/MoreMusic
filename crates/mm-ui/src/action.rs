//! User intent: what `mm-app` must execute after a key press.
//!
//! `mm-ui` never touches the player, the library, the database or the network.
//! Every key that needs a side effect emits one of these [`Action`] values;
//! view-only changes (tabs, selections, scrolling) are applied to
//! [`AppState`](crate::state::AppState) directly and need no action.

use std::path::PathBuf;

use mm_core::{PlayerCommand, RemoteTrack, TrackTarget};

use crate::state::{ImportConflictPolicy, ImportSourceKind, Screen, SettingsSection};

/// Everything the UI asks the application to do.
///
/// `PlayerCommand::Load(Track)` makes this enum wide now that `Track` carries
/// the CUE segment fields; boxing the player variant would allocate on every
/// key press for no real benefit (one `Action` is built per key/tick).
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum Action {
    /// Send a command to the player thread.
    Player(PlayerCommand),
    /// Play this library row in the local queue, appending it only if absent.
    PlayLocal(mm_core::Track),
    /// Touch the library database.
    Library(LibraryAction),
    /// Ask the online provider for data.
    Provider(ProviderAction),
    /// Concept-version account login / token flows.
    Login(LoginAction),
    /// Persist a setting.
    Settings(SettingsEdit),
    /// Push the current screen and show a new one.
    Navigate(Screen),
    /// Pop the screen stack (or go home when empty).
    Back,
    /// Accept the current dialog (the dialog has already updated `AppState`).
    Confirm,
    /// Toggle the help overlay.
    ToggleHelp,
    /// Switch the colour theme and persist it under this key.
    SwitchTheme(String),
    /// Leave the application (quit dialog accepted).
    Quit,
    /// Rescan the configured library roots.
    Rescan,
    /// Save the typed library roots and start scanning them.
    AddLibraryRoot(String),
    /// Reload the current view from the database / provider.
    Refresh,
    /// Encode the current EQ as a `MEQ:2.0:` share code and put it into
    /// [`EqPanel::share_buffer`](crate::state::EqPanel::share_buffer).
    ExportShareCode,
    /// Decode this `MEQ:2.0:` share code and apply it (the dialog is open).
    ImportShareCode(String),
    /// Drop the captured reference profile (the "清除参考" row on the EQ
    /// advanced tab). The UI clears its own copy before emitting it.
    ClearReference,
    /// Arm the sleep timer for this many minutes, or cancel it with `None`.
    SetSleepTimer(Option<u32>),
    /// Toggle "stop after the current queue finishes".
    ToggleStopAfterQueue,
    /// Save the current equaliser as a custom preset with this name.
    SaveCustomPreset(String),
    /// Apply the custom preset with this id.
    ApplyCustomPreset(String),
    /// Delete the custom preset with this id.
    DeleteCustomPreset(String),
    /// Rename the focused custom preset (its id is
    /// [`EqPanel::current_custom_id`](crate::state::EqPanel::current_custom_id))
    /// to this name.
    RenameCustomPreset(String),
    /// Save the tag editor's fields to one local file (single-file tag editing, v0.3.0 M3-05).
    SubmitTagEdit(Box<TagEditSubmission>),
    /// Nudge or reset the current track's own lyric offset (M5-04).
    /// `None` resets to 0; `Some(delta_ms)` adds to the per-track offset.
    LyricsTrackOffset {
        /// Delta in milliseconds, or `None` to reset the per-track offset.
        delta_ms: Option<i32>,
    },
    /// Export the visible lyrics as .lrc and .txt files (M5-05).
    ExportLyrics,
    /// External playlist import modal requests (M6-04).
    PlaylistImport(PlaylistImportAction),
    /// DLNA cast picker / transport requests (M6-07).
    Cast(CastAction),
    /// Check GitHub Releases for a newer MoreMusic release (M6-09).
    ///
    /// mm-app runs the check and presents the result in a `DialogState`.
    CheckUpdate,
    /// Nothing to do (a view-only key was handled).
    None,
}

/// External playlist import modal requests (M6-04).
///
/// Lifecycle: the UI emits `Start` and switches its local modal to `Working`.
/// mm-app creates a task id, writes `modal.task_id` and drives `stage` /
/// `items` / progress counts as work proceeds. `Cancel` and `Close` are
/// cooperative: mm-app stops the task and ignores late results for that id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistImportAction {
    /// Parse and match the source text/URL/path into a preview list.
    Start {
        /// Selected source input mode.
        source_kind: ImportSourceKind,
        /// Trimmed URL, multi-line text or file path.
        text: String,
    },
    /// Commit the matched preview items into a new or existing playlist.
    Confirm {
        /// Active import task id (`PlaylistImportModal::task_id`).
        task_id: u64,
        /// `None` creates a playlist named `playlist_name`; `Some(id)` targets
        /// an existing playlist with that database id.
        target_existing_id: Option<i64>,
        /// Name to use when creating a new playlist (or renaming on conflict).
        playlist_name: String,
        /// What to do when the target playlist name already exists.
        conflict_policy: ImportConflictPolicy,
    },
    /// Cancel the running parse/match or commit task (`task_id` = `modal.task_id`).
    Cancel {
        /// Active import task id to cancel.
        task_id: u64,
    },
    /// Close the modal (mm-app also cancels any running task for this modal).
    Close,
}

/// DLNA cast requests (M6-07).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CastAction {
    /// Open the cast picker and start device discovery.
    OpenPicker,
    /// Close the cast picker UI (does not necessarily disconnect playback).
    ClosePicker,
    /// Re-run SSDP discovery for the open picker.
    RefreshDevices,
    /// Connect to and cast the current track to this renderer device id.
    Connect(String),
    /// Disconnect the current renderer and restore local audio if muted.
    Disconnect,
    /// Set renderer volume, 0..=100.
    SetVolume(u8),
}

impl Action {
    /// `true` for [`Action::None`].
    pub fn is_none(&self) -> bool {
        matches!(self, Action::None)
    }
}

impl From<PlayerCommand> for Action {
    fn from(cmd: PlayerCommand) -> Self {
        Action::Player(cmd)
    }
}

/// Where the tag editor's cover field points.
///
/// `Keep` leaves the embedded picture and cached cover untouched, `Remove`
/// strips the picture, and `File` replaces it with a local PNG/JPEG (mm-app
/// validates the image and converts it to the cached JPEG).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditCover {
    /// Leave the existing cover in place.
    Keep,
    /// Remove the embedded cover.
    Remove,
    /// Replace the cover with this local image file.
    File(PathBuf),
}

/// What the tag editor's embedded-lyrics field asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditLyrics {
    /// Leave the existing lyrics tag untouched.
    Keep,
    /// Remove the embedded lyrics tag.
    Clear,
    /// Write this text as the embedded lyrics tag.
    Set(String),
}

/// Validated values of the tag editor modal, handed to mm-app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEditSubmission {
    /// Database id of the local track being edited.
    pub track_id: i64,
    /// Title.
    pub title: String,
    /// Artist.
    pub artist: String,
    /// Album.
    pub album: String,
    /// Album artist.
    pub album_artist: String,
    /// Track number (validated positive integer, or empty).
    pub track_no: Option<u32>,
    /// Year (validated 1000–9999, or empty).
    pub year: Option<i32>,
    /// Genre.
    pub genre: String,
    /// Cover action.
    pub cover: EditCover,
    /// Embedded lyrics action.
    pub lyrics: EditLyrics,
}

/// Concept-version (Kugou lite) account requests.
#[derive(Debug, Clone, PartialEq)]
pub enum LoginAction {
    /// Fetch a fresh QR code.
    StartQr,
    /// Refresh an expired QR code.
    RefreshQr,
    /// Request an SMS code for the current mobile number.
    SendCode,
    /// Submit the mobile number and SMS code.
    SubmitCode,
    /// Delete the stored session.
    Logout,
    /// Refresh the session token.
    RefreshToken,
    /// Reload the profile (nickname, avatar, VIP).
    LoadProfile,
    /// Fetch a QQ login QR code (`AccountView.qr_kind` becomes `Qq`).
    StartQqQr,
    /// Fetch a WeChat login QR code (`AccountView.qr_kind` becomes `WeChat`).
    StartWxQr,
    /// Cancel the in-flight QR login poll (status becomes `QrStatus::Cancelled`).
    CancelQr,
    /// Import pasted token/cookie JSON text or a JSON file path (mm-app reads it).
    ImportToken(String),
    /// Switch the active session to the saved account with this userid.
    SwitchAccount(u64),
    /// Delete one saved account's credentials from the saved store.
    RemoveAccount(u64),
    /// Deactivate the current session (back to guest) but KEEP saved credentials.
    LogoutKeep,
}

/// Database mutations requested by the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum LibraryAction {
    /// Reload the playlist list.
    LoadPlaylists,
    /// Load one local playlist's tracks for the playlist browser.
    LoadPlaylistTracks(i64),
    /// Create an empty playlist with this name.
    CreatePlaylist(String),
    /// Append a track to a playlist.
    AddToPlaylist { track: TrackTarget, playlist: i64 },
    /// Remove a track from a playlist (the track itself stays in the library).
    RemoveFromPlaylist { track: TrackTarget, playlist: i64 },
    /// Move one playlist item (0-based positions) to another row.
    MovePlaylistItem {
        playlist: i64,
        track: TrackTarget,
        from: usize,
        to: usize,
    },
    /// Toggle the favourite flag and return the new state via `Track` events.
    ToggleFavorite(TrackTarget),
    /// Delete a playlist (the dialog has already asked for confirmation).
    DeletePlaylist(i64),
    /// Rename a playlist (the dialog has already gathered the new name).
    RenamePlaylist { id: i64, name: String },
    /// Set the star rating, 0..=5.
    SetRating { track: TrackTarget, stars: u8 },
    /// Import a .m3u / .m3u8 / .pls playlist file as a new local playlist.
    ImportPlaylist(PathBuf),
    /// Export one local playlist to `.m3u8`/`.pls`; `None` path uses the default export dir.
    ExportPlaylist {
        /// Playlist database id.
        playlist: i64,
        /// Target file path, or `None` for `<config>/playlists-export/<name>.m3u8`.
        path: Option<PathBuf>,
    },
    /// Write a JSON backup of the library.
    ExportBackup,
    /// Restore a JSON backup from this path.
    ImportBackup(PathBuf),
    /// Remove legacy rows whose format this build cannot decode from the
    /// library index only (never touches files on disk).
    RemoveUnsupportedFromIndex,
    /// Load or refresh `AppState::listening_stats` (M6-03).
    LoadListeningStats,
    /// Export listening statistics to a text or JSON file (mm-app picks the path).
    ExportListeningStats {
        /// `true` exports JSON, `false` exports a human-readable text report.
        json: bool,
    },
}

/// Online-provider requests.
#[derive(Debug, Clone)]
pub enum ProviderAction {
    /// Run a search for this query (first page, current category).
    Search(String),
    /// Resolve a stream URL and play this remote track.
    PlayTrack(RemoteTrack),
    /// Play an online queue starting at one row (detail / search list).
    PlayRemoteQueue {
        /// Tracks of the context queue.
        tracks: Vec<RemoteTrack>,
        /// Start index.
        start: usize,
    },
    /// Append one remote track to the ordinary online queue.
    EnqueueTrack(RemoteTrack),
    /// Load an album detail page by id.
    LoadAlbum(String),
    /// Load a playlist detail page by id.
    LoadPlaylist(String),
    /// Load the rank (排行榜) list.
    LoadRanks,
    /// Load one ranking board's songs by its composite id.
    LoadRank(String),
    /// Load the signed-in account's playlists (云歌单).
    LoadUserPlaylists,
    /// Load the signed-in account's 「我喜欢」 playlist for the 我最喜爱 screen.
    LoadLikedPlaylist,
    /// Load the popular-artist list.
    LoadArtists,
    /// Load the new/recommended album list.
    LoadAlbums,
    /// Load recommended playlists.
    LoadRecommendedPlaylists,
    /// Load recommended songs.
    LoadRecommendedSongs,
    /// Load daily recommended songs.
    LoadDaily,
    /// Open a playlist detail from search results (focuses the online screen).
    OpenPlaylist(String),
    /// Open an album detail from search results (focuses the online screen).
    OpenAlbum(String),
    /// Open an artist detail from search results (focuses the online screen).
    OpenArtist(String),
    /// Start / resume personal FM (independent playback source).
    FmStart,
    /// Advance to the next personal-FM track.
    FmNext,
    /// Like the current FM track.
    FmLike(RemoteTrack),
    /// Dislike (trash) the current FM track and advance.
    FmTrash(RemoteTrack),
    /// Exit FM and restore the ordinary queue.
    FmExit,
    /// Load one page of cloud-drive songs (S7-01).
    LoadCloud { page: u32 },
    /// Load one page of purchased songs or albums (S7-02).
    LoadPurchased { page: u32, albums: bool },
    /// Load one page of concept free-listen songs (S7-03).
    LoadFreeListen { page: u32 },
    /// Start or restart the brush recommendation session (S7-04).
    BrushStart,
    /// Advance the brush session to the next track.
    BrushNext,
    /// Skip the current brush track without uploading dislike feedback.
    BrushSkip,
    /// Exit brush and restore the ordinary queue.
    BrushExit,
    /// Toggle the online 「我喜欢」 heart for one track (login required).
    ToggleLike(RemoteTrack),
    /// Open the read-only comments modal for a track.
    OpenComments(RemoteTrack),
    /// Load one comments page (sort/page already reflected in modal state).
    LoadComments {
        /// Track provider id.
        track_id: String,
        /// Mix-song id used by the comment endpoints.
        mixsongid: String,
        /// Sort order.
        sort: mm_core::CommentSort,
        /// 1-based page.
        page: u32,
    },
    /// Load one floor-replies page.
    LoadCommentReplies {
        /// Mix-song id used by the floor endpoint.
        mixsongid: String,
        /// Floor id (special_child_id).
        special_id: String,
        /// Root comment id (tid).
        tid: String,
        /// 1-based page.
        page: u32,
    },
    /// Open the MV modal for a track (loads its associated MVs).
    OpenMv(RemoteTrack),
    /// Load metadata for one MV id into the open modal.
    LoadMvDetail(String),
    /// Open an external URL with the configured opener (MV web link).
    OpenUrl(String),
    /// Copy text to the terminal clipboard (OSC52) and toast.
    CopyText(String),
    /// Close the lyrics search modal (view-only, listed for completeness).
    LyricsSearchClosed,
    /// Search lyrics candidates for the manual picker (M5-03).
    SearchLyrics {
        /// Title query (editable in the modal).
        title: String,
        /// Artist query (editable in the modal).
        artist: String,
    },
    /// Fetch a live preview of one candidate on the current track.
    PreviewLyrics {
        /// Candidate lyric id.
        id: String,
        /// Candidate access key.
        accesskey: String,
        /// Requested format ("krc" or "lrc"; a "krc+lrc" tag prefers KRC).
        format: String,
    },
    /// Apply a candidate to the current track and remember it for this track.
    ApplyLyricChoice {
        /// Candidate lyric id.
        id: String,
        /// Candidate access key.
        accesskey: String,
        /// Requested format token.
        format: String,
        /// Candidate title for the remembered record.
        title: String,
        /// Candidate artist for the remembered record.
        artist: String,
        /// Candidate duration in milliseconds.
        duration_ms: u64,
        /// Lyric key of the modal target track (FIX-10).
        target_track_key: String,
        /// Preference key of the modal target track (FIX-10).
        pref_key: String,
        /// Modal generation the choice was made in (FIX-10).
        generation: u64,
    },
    /// Forget the manual lyric choice and resume automatic matching.
    RestoreAutoLyrics,
    /// Continue playback from the saved bucket of the open detail context.
    ResumeBucket,
    /// Request the next result page of the current query.
    NextPage,
    /// Request the previous result page of the current query.
    PrevPage,
}

/// Persisted setting mutations.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsEdit {
    /// Write one value (already formatted as a config string).
    Set(SettingsKey, String),
    /// Reset the current section to its defaults.
    Reset,
    /// Reset only this settings section to its defaults (see
    /// [`AppState::reset_section`](crate::state::AppState::reset_section)).
    ResetSection(SettingsSection),
    /// Write `config.toml` now.
    Save,
}

/// One settable key, addressed independently of the config struct layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsKey {
    OutputDevice,
    SampleRate,
    BufferMs,
    Exclusive,
    CrossfadeMs,
    Gapless,
    DitherOutput,
    NormalizationGain,
    Speed,
    Repeat,
    Shuffle,
    ResumeOnStart,
    RememberPosition,
    StopAfterQueue,
    SleepStopAfterCurrent,
    SleepTimerMin,
    /// Natural energy-envelope transition between tracks (M5-06).
    NaturalTransition,
    /// Overlap length for natural transition when crossfadeMs is 0.
    NaturalTransitionMs,
    /// Start-of-track fade-in duration.
    StartFadeMs,
    /// Pause/resume/stop fade duration.
    PauseFadeMs,
    /// Auto-skip after stream re-fetch retries are exhausted (M5-07).
    AutoNextOnStreamError,
    /// Local IR convolution spatial effect (M5-09).
    SpatialEnabled,
    SpatialWetPercent,
    SpatialPreset,
    SpatialImportPath,
    SpatialRename,
    SpatialDelete,
    /// External C-ABI DSP provider (M5-10).
    DspEnabled,
    DspProvider,

    ScanRoots,
    Watch,
    ScanOnStart,
    FollowSymlinks,
    IgnoreHidden,
    MinDurationSecs,
    /// Editable scan extension list (normalised lowercase, no dots).
    Extensions,
    /// Drop database rows whose file no longer exists after a scan.
    PruneMissing,
    /// Cache embedded lyrics (USLT / UNSYNCEDLYRICS) during scans.
    IndexEmbeddedLyrics,
    Theme,
    TickMs,
    Spectrum,
    CoverMode,
    ShowHints,
    Sidebar,
    ScrollLines,
    RestoreScreen,
    EqCurve,
    /// Default library sort order (`ui.sort`).
    Sort,
    /// Capture mouse clicks / wheel (`ui.mouse`).
    Mouse,
    StartScreen,
    LyricsOffsetMs,
    LyricsScript,
    ShowTranslation,
    /// Show KRC/Enhanced-LRC romanization sub-lines (M5-01).
    ShowRomanization,
    /// Regex filtering out matching lyric lines (M5-04).
    FilterRegex,
    /// Lyrics pane colour theme (M5-05).
    LyricsTheme,

    Karaoke,
    PreferEmbedded,
    ScanSidecar,
    /// Look lyrics up online when the local ones are missing or untimed.
    FetchOnlineLyrics,
    /// Write fetched lyrics next to the audio file.
    SaveOnlineLyrics,
    ProviderEnabled,
    ProviderQuality,
    ProviderPageSize,
    ProviderTimeoutSecs,
    StreamCacheSecs,
    ProviderCookie,
    ProviderProxy,
    /// Windows SMTC media integration toggle (`integration.smtc`).
    SmtcEnabled,
    /// Linux MPRIS media integration toggle (`integration.mpris`).
    MprisEnabled,
    /// Startup update check toggle (`integration.updateCheckOnStart`).
    UpdateCheckOnStart,
    /// Mute local audio while casting (`cast.muteLocal`).
    CastMuteLocal,
    /// Remember last cast device (`cast.rememberDevice`).
    CastRememberDevice,
    /// Default cast volume (`cast.defaultVolume`).
    CastDefaultVolume,
    /// Cast discovery timeout in seconds (`cast.discoverTimeoutSecs`).
    CastDiscoverTimeout,
    /// A key-binding override; the string is the action id (`playPause`, ...).
    Key(String),
}

impl SettingsKey {
    /// Dotted config path (`audio.bufferMs`, `keys.playPause`), the key the
    /// settings file uses.
    pub fn as_str(&self) -> String {
        let path = match self {
            SettingsKey::OutputDevice => "audio.device",
            SettingsKey::SampleRate => "audio.sampleRate",
            SettingsKey::BufferMs => "audio.bufferMs",
            SettingsKey::Exclusive => "audio.exclusive",
            SettingsKey::CrossfadeMs => "audio.crossfadeMs",
            SettingsKey::Gapless => "audio.gapless",
            SettingsKey::DitherOutput => "audio.ditherOutput",
            SettingsKey::NormalizationGain => "audio.normalizationGain",
            SettingsKey::Speed => "playback.speed",
            SettingsKey::Repeat => "playback.repeat",
            SettingsKey::Shuffle => "playback.shuffle",
            SettingsKey::ResumeOnStart => "playback.resumeOnStart",
            SettingsKey::RememberPosition => "playback.rememberPosition",
            SettingsKey::StopAfterQueue => "playback.stopAfterQueue",
            SettingsKey::SleepStopAfterCurrent => "playback.sleepStopAfterCurrent",
            SettingsKey::SleepTimerMin => "playback.sleepTimerMin",
            SettingsKey::NaturalTransition => "audio.naturalTransition",
            SettingsKey::NaturalTransitionMs => "audio.naturalTransitionMs",
            SettingsKey::StartFadeMs => "audio.startFadeMs",
            SettingsKey::PauseFadeMs => "audio.pauseFadeMs",
            SettingsKey::AutoNextOnStreamError => "audio.autoNextOnStreamError",
            SettingsKey::SpatialEnabled => "spatial.enabled",
            SettingsKey::SpatialWetPercent => "spatial.wetPercent",
            SettingsKey::SpatialPreset => "spatial.selected",
            SettingsKey::SpatialImportPath => "spatial.import",
            SettingsKey::SpatialRename => "spatial.rename",
            SettingsKey::SpatialDelete => "spatial.delete",
            SettingsKey::DspEnabled => "dsp.enabled",
            SettingsKey::DspProvider => "dsp.provider",
            SettingsKey::ScanRoots => "library.roots",
            SettingsKey::Watch => "library.watch",
            SettingsKey::ScanOnStart => "library.scanOnStart",
            SettingsKey::FollowSymlinks => "library.followSymlinks",
            SettingsKey::IgnoreHidden => "library.ignoreHidden",
            SettingsKey::MinDurationSecs => "library.minDurationSecs",
            SettingsKey::Extensions => "library.extensions",
            SettingsKey::PruneMissing => "library.pruneMissing",
            SettingsKey::IndexEmbeddedLyrics => "library.indexEmbeddedLyrics",
            SettingsKey::Theme => "ui.theme",
            SettingsKey::TickMs => "ui.tickMs",
            SettingsKey::Spectrum => "ui.spectrum",
            SettingsKey::CoverMode => "ui.coverMode",
            SettingsKey::ShowHints => "ui.showHints",
            SettingsKey::Sidebar => "ui.sidebar",
            SettingsKey::ScrollLines => "ui.scrollLines",
            SettingsKey::RestoreScreen => "ui.restoreScreen",
            SettingsKey::EqCurve => "ui.eqCurve",
            SettingsKey::Sort => "ui.sort",
            SettingsKey::Mouse => "ui.mouse",
            SettingsKey::StartScreen => "ui.startScreen",
            SettingsKey::LyricsOffsetMs => "lyrics.offsetMs",
            SettingsKey::LyricsScript => "lyrics.script",
            SettingsKey::ShowTranslation => "lyrics.showTranslation",
            SettingsKey::ShowRomanization => "lyrics.showRomanization",
            SettingsKey::FilterRegex => "lyrics.filterRegex",
            SettingsKey::LyricsTheme => "lyrics.theme",
            SettingsKey::Karaoke => "lyrics.karaoke",
            SettingsKey::PreferEmbedded => "lyrics.preferEmbedded",
            SettingsKey::ScanSidecar => "lyrics.scanSidecar",
            SettingsKey::FetchOnlineLyrics => "lyrics.fetchOnline",
            SettingsKey::SaveOnlineLyrics => "lyrics.saveOnline",
            SettingsKey::ProviderEnabled => "provider.enabled",
            SettingsKey::ProviderQuality => "provider.quality",
            SettingsKey::ProviderPageSize => "provider.pageSize",
            SettingsKey::ProviderTimeoutSecs => "provider.timeoutSecs",
            SettingsKey::StreamCacheSecs => "provider.streamCacheSecs",
            SettingsKey::ProviderCookie => "provider.cookie",
            SettingsKey::ProviderProxy => "provider.proxy",
            SettingsKey::SmtcEnabled => "integration.smtc",
            SettingsKey::MprisEnabled => "integration.mpris",
            SettingsKey::UpdateCheckOnStart => "integration.updateCheckOnStart",
            SettingsKey::CastMuteLocal => "cast.muteLocal",
            SettingsKey::CastRememberDevice => "cast.rememberDevice",
            SettingsKey::CastDefaultVolume => "cast.defaultVolume",
            SettingsKey::CastDiscoverTimeout => "cast.discoverTimeoutSecs",
            SettingsKey::Key(action) => return format!("keys.{action}"),
        };
        path.to_string()
    }
}

/// Library, playlist and local-search rows may all refer to imported songs.
pub(crate) fn play_selection(
    state: &mut crate::state::AppState,
    track: mm_core::Track,
) -> Vec<Action> {
    if track.source == mm_core::SourceKind::Local {
        return vec![Action::PlayLocal(track)];
    }
    match crate::state::remote_track_of(&track) {
        Some(remote) => vec![Action::Provider(ProviderAction::PlayTrack(remote))],
        None => {
            state.set_toast("该在线曲目缺少有效的服务标识");
            vec![Action::None]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_key_paths() {
        assert_eq!(SettingsKey::Theme.as_str(), "ui.theme");
        assert_eq!(
            SettingsKey::Key("playPause".into()).as_str(),
            "keys.playPause"
        );
        assert_eq!(SettingsKey::LyricsOffsetMs.as_str(), "lyrics.offsetMs");
        assert_eq!(
            SettingsKey::SleepStopAfterCurrent.as_str(),
            "playback.sleepStopAfterCurrent"
        );
        assert_eq!(SettingsKey::Sort.as_str(), "ui.sort");
        assert_eq!(SettingsKey::Mouse.as_str(), "ui.mouse");
        assert_eq!(SettingsKey::Extensions.as_str(), "library.extensions");
    }

    #[test]
    fn action_helpers() {
        assert!(Action::None.is_none());
        assert!(!Action::Refresh.is_none());
        let cmd = Action::from(PlayerCommand::Toggle);
        assert!(matches!(cmd, Action::Player(PlayerCommand::Toggle)));
    }

    #[test]
    fn online_lyric_keys_use_dotted_paths() {
        assert_eq!(
            SettingsKey::FetchOnlineLyrics.as_str(),
            "lyrics.fetchOnline"
        );
        assert_eq!(SettingsKey::SaveOnlineLyrics.as_str(), "lyrics.saveOnline");
    }
}
