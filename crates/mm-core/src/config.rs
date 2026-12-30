//! `config.toml`: persistent user configuration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MError, Result};
use crate::paths::AppPaths;
use crate::types::{RepeatMode, ScriptVariant, SortKey};

/// Which Kugou client MoreMusic presents itself as.
///
/// EchoMusic runs as the concept (lite) client on every platform, so
/// [`Platform::Lite`] is the default; the constants below are the ones the
/// original client sends for that flavour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    /// Full client (appid 1005, clientver 20489).
    Standard,
    /// Concept client / 概念版 (appid 3116, clientver 11440).
    #[default]
    Lite,
}

impl Platform {
    /// Short, stable key used in config files and CLI flags.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Lite => "lite",
        }
    }

    /// Human readable name.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "酷狗音乐标准版",
            Self::Lite => "酷狗概念版",
        }
    }

    /// `appid` parameter.
    pub const fn appid(self) -> u32 {
        match self {
            Self::Standard => 1005,
            Self::Lite => 3116,
        }
    }

    /// `clientver` parameter.
    pub const fn clientver(self) -> u32 {
        match self {
            Self::Standard => 20489,
            Self::Lite => 11440,
        }
    }

    /// Android request salt.
    pub const fn android_salt(self) -> &'static str {
        match self {
            Self::Standard => "OIlwieks28dk2k092lksi2UIkp",
            Self::Lite => "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA",
        }
    }

    /// Salt used by `signKey` when resolving stream URLs.
    pub const fn sign_key_salt(self) -> &'static str {
        match self {
            Self::Standard => "57ae12eb6890223e355ccfcb74edf70d",
            Self::Lite => "185672dd44712f60bb1736df5a377e82",
        }
    }

    /// `page_id` used by the reporting endpoints.
    pub const fn page_id(self) -> u64 {
        match self {
            Self::Standard => 151_369_488,
            Self::Lite => 967_177_915,
        }
    }

    /// `ppage_id` list used by the reporting endpoints.
    pub const fn ppage_ids(self) -> &'static str {
        match self {
            Self::Standard => "463467626,350369493,788954147",
            Self::Lite => "356753938,823673182,967485191",
        }
    }

    /// `pid` parameter.
    pub const fn pid(self) -> u32 {
        match self {
            Self::Standard => 2,
            Self::Lite => 411,
        }
    }
}

/// Audio output configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AudioSettings {
    /// Output device name; `None` = system default.
    pub device: Option<String>,
    /// Force a sample rate (None = follow the device).
    pub sample_rate: Option<u32>,
    /// Requested buffer size in milliseconds.
    pub buffer_ms: u32,
    /// Request exclusive output. Windows tries WASAPI exclusive first and
    /// falls back to shared output with an explicit warning when the device is
    /// busy or rejects every format; other platforms stay shared (Linux ALSA
    /// exclusive is v0.6.0) and state the limitation.
    pub exclusive: bool,
    /// Startup volume, 0.0..=1.0.
    pub volume: f32,
    /// ReplayGain-style pre-gain in dB.
    pub normalization_gain: Option<f32>,
    /// Apply TPDF dither on the output (16-bit targets).
    pub dither_output: bool,
    /// Crossfade length in milliseconds (0 = off).
    pub crossfade_ms: u32,
    /// Gapless playback between queue entries.
    pub gapless: bool,
    /// Natural transition: overlap tails/heads guided by energy envelope,
    /// used instead of plain equal-power crossfade when crossfade_ms > 0
    /// (or using naturalTransitionMs when crossfadeMs == 0).
    pub natural_transition: bool,
    /// Overlap length in milliseconds used by natural transition when
    /// crossfadeMs is 0 (0 = fall back to crossfadeMs or 2000 ms).
    pub natural_transition_ms: u32,
    /// Fade-in duration in milliseconds when starting a track from the
    /// beginning (0 disables start fade; clamped to 2000 ms).
    pub start_fade_ms: u32,
    /// Fade duration for pause/resume/stop in milliseconds (default 12 ms,
    /// clamped to 0..=500 ms).
    pub pause_fade_ms: u32,
    /// Automatically skip to the next track after stream re-fetch retries
    /// are exhausted (false = enter explicit error/paused state).
    pub auto_next_on_stream_error: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            device: None,
            sample_rate: None,
            buffer_ms: 40,
            exclusive: false,
            volume: 0.8,
            normalization_gain: None,
            dither_output: false,
            crossfade_ms: 0,
            gapless: true,
            natural_transition: false,
            natural_transition_ms: 2_000,
            start_fade_ms: 12,
            pause_fade_ms: 12,
            auto_next_on_stream_error: false,
        }
    }
}

/// Playback behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlaybackSettings {
    /// Pitch-preserving playback rate, 0.1..=5.0 (WSOLA for 0.5–2.0×,
    /// phase vocoder outside that range; 1.0 is a bit-exact bypass).
    pub speed: f32,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub resume_on_start: bool,
    /// Restore the previous queue and position.
    pub remember_position: bool,
    /// Stop after the current track ends (one-shot sleep-timer action: the
    /// current track finishes, then playback stops instead of advancing).
    pub sleep_stop_after_current: bool,
    /// Sleep timer in minutes (0 = off).
    pub sleep_timer_min: u32,
    /// Pause when the track list is exhausted.
    pub stop_after_queue: bool,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            speed: 1.0,
            repeat: RepeatMode::Off,
            shuffle: false,
            resume_on_start: true,
            remember_position: true,
            sleep_stop_after_current: false,
            sleep_timer_min: 0,
            stop_after_queue: true,
        }
    }
}

/// Library scanning behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LibrarySettings {
    /// Directories to scan.
    pub roots: Vec<PathBuf>,
    pub watch: bool,
    pub scan_on_start: bool,
    pub follow_symlinks: bool,
    pub ignore_hidden: bool,
    /// Lowercase extensions to index. Only formats the decoder supports are
    /// accepted (`mm_core::formats::DECODABLE_EXTENSIONS`); unknown or
    /// unplayable entries are rejected with a notice and ignored by the scanner.
    pub extensions: Vec<String>,
    /// Minimum track length in seconds (skips SFX files).
    pub min_duration_secs: u32,
    /// Delete library rows whose file disappeared from a scanned root.
    pub prune_missing: bool,
    /// Index embedded lyrics (USLT / UNSYNCEDLYRICS) into the library cache
    /// during scans; when off, lyrics are read from the file on demand.
    pub index_embedded_lyrics: bool,
}

impl Default for LibrarySettings {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            watch: true,
            scan_on_start: true,
            follow_symlinks: false,
            ignore_hidden: true,
            extensions: crate::formats::decodable_extensions(),
            min_duration_secs: 5,
            prune_missing: true,
            index_embedded_lyrics: true,
        }
    }
}

/// Every accepted `ui.coverMode` value; `auto` follows the terminal's
/// detected image protocol.
pub const COVER_MODES: [&str; 5] = ["auto", "halfblocks", "sixel", "kitty", "iterm2"];

/// Visual/UI configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UiSettings {
    /// Theme key, see `mm_ui::theme`.
    pub theme: String,
    /// UI tick in milliseconds.
    pub tick_ms: u64,
    /// Spectrum visualiser on/off.
    pub spectrum: bool,
    /// Cover-art rendering mode: "auto" | "halfblocks" | "sixel" | "kitty" | "iterm2".
    pub cover_mode: String,
    /// Show the key hints line.
    pub show_hints: bool,
    /// Default sort for track lists.
    pub sort: SortKey,
    /// Rows scrolled per wheel notch.
    pub scroll_lines: usize,
    /// Restore the last screen on start.
    pub restore_screen: bool,
    /// Show the 31-band curve in the EQ screen.
    pub eq_curve: bool,
    /// Startup screen: a full-page screen key ("home" | "library" | "online" |
    /// "favorites" | "history" | "playlists") or "nowplaying"; tool screens are
    /// rejected and fall back to Home.
    pub start_screen: String,
    /// Capture mouse events (click, drag, wheel). Keyboard always works.
    pub mouse: bool,
    /// Show the left navigation sidebar (EchoMusic-style sections).
    pub sidebar: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            theme: "default".into(),
            tick_ms: 250,
            spectrum: true,
            cover_mode: "auto".into(),
            show_hints: true,
            sort: SortKey::Title,
            scroll_lines: 3,
            restore_screen: true,
            eq_curve: true,
            start_screen: "home".into(),
            mouse: true,
            sidebar: true,
        }
    }
}

/// Lyrics display configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LyricsSettings {
    /// Global offset in milliseconds (positive = lyrics earlier).
    pub offset_ms: i32,
    pub script: ScriptVariant,
    pub show_translation: bool,
    /// Show romanization (音译) sub-lines when available.
    pub show_romanization: bool,
    /// Optional regex filtering out matching lyric lines (e.g. credits).
    pub filter_regex: String,
    /// Lyrics pane colour theme: "theme" (follow global theme), "high-contrast",
    /// "warm", or "mono".
    pub theme: String,
    /// Karaoke highlight for word-level lyrics.
    pub karaoke: bool,
    /// Prefer embedded lyrics over sidecar files.
    pub prefer_embedded: bool,
    /// Look for `.lrc` next to the audio file.
    pub scan_sidecar: bool,
    /// Look up lyrics online when the local ones are missing or untimed.
    pub fetch_online: bool,
    /// Write fetched lyrics next to the audio file (never overwriting).
    pub save_online: bool,
}

impl Default for LyricsSettings {
    fn default() -> Self {
        Self {
            offset_ms: 0,
            script: ScriptVariant::Original,
            show_translation: true,
            show_romanization: false,
            filter_regex: String::new(),
            theme: "theme".into(),
            karaoke: true,
            prefer_embedded: false,
            scan_sidecar: true,
            fetch_online: true,
            save_online: true,
        }
    }
}

/// Online provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderSettings {
    /// Enable the Kugou provider.
    pub enabled: bool,
    /// Client flavour to present (concept version by default).
    pub platform: Platform,
    /// Preferred quality tier key.
    pub quality: String,
    /// Cookie header for gated endpoints.
    pub cookie: Option<String>,
    /// Optional HTTP proxy.
    pub proxy: Option<String>,
    /// Search page size.
    pub page_size: u32,
    /// Request timeout in seconds.
    pub timeout_secs: u64,
    /// Cache stream URLs for N seconds before re-resolving.
    pub stream_cache_secs: u64,
    /// Optional external opener command for MV links (config.toml
    /// provider.mvOpener). Supports a {url} placeholder; empty uses the system
    /// default browser/opener.
    pub mv_opener: Option<String>,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            platform: Platform::Lite,
            quality: "lossless".into(),
            cookie: None,
            proxy: None,
            page_size: 30,
            timeout_secs: 15,
            stream_cache_secs: 600,
            mv_opener: None,
        }
    }
}

/// Saved geometry of one floating tool window, in frame cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowLayout {
    /// Column of the window's left border.
    pub x: u16,
    /// Row of the window's top border.
    pub y: u16,
    /// Outer width including borders.
    pub width: u16,
    /// Outer height including borders.
    pub height: u16,
}

/// Identity stored alongside a SQLite row id, which may be reused after deletion.
/// The library path is the full virtual key (including the CUE track number).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTrack {
    pub source: crate::types::SourceKind,
    pub path: PathBuf,
    pub cue_path: Option<PathBuf>,
}

impl SessionTrack {
    pub fn of(track: &crate::types::Track) -> Option<Self> {
        Some(Self {
            source: track.source,
            path: track.path.clone()?,
            cue_path: track.cue_path.clone(),
        })
    }
}

/// Playback and UI state persisted in session.json.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionState {
    /// Persisted ids of the queue.
    pub queue: Vec<i64>,
    /// Parallel to the numeric ids. Older files lack these checks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub queue_keys: Vec<Option<SessionTrack>>,
    /// Current index into `queue`.
    pub index: usize,
    /// Position within the track in milliseconds.
    pub position_ms: u64,
    /// Last visible screen key.
    pub screen: Option<String>,
    /// Volume at exit.
    pub volume: Option<f32>,
    /// Saved geometry of the floating tool windows, keyed by screen key.
    pub windows: BTreeMap<String, WindowLayout>,
}

/// The whole `config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub audio: AudioSettings,
    pub playback: PlaybackSettings,
    pub library: LibrarySettings,
    pub ui: UiSettings,
    pub lyrics: LyricsSettings,
    pub provider: ProviderSettings,
    /// Action -> key binding overrides ("playPause" = "space").
    pub keys: BTreeMap<String, String>,
    /// EQ state is stored separately in `eq.json`; this mirrors it for backups.
    pub eq_preset: Option<String>,
    /// Local impulse-response convolution spatial effect settings.
    pub spatial: SpatialSettings,
    /// External DSP dynamic-library provider settings.
    pub dsp: DspProviderSettings,
    /// OS media session integration and update-check settings (v0.6).
    pub integration: IntegrationSettings,
    /// DLNA / UPnP casting settings (v0.6).
    pub cast: CastSettings,
}

/// OS media-session integration and update-check settings (M6-05/06/08).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct IntegrationSettings {
    /// Windows SystemMediaTransportControls (no-op elsewhere).
    pub smtc: bool,
    /// Linux MPRIS D-Bus media controls (no-op elsewhere / without session bus).
    pub mpris: bool,
    /// Query GitHub Releases `latest` at startup (failure is non-fatal).
    pub update_check_on_start: bool,
}

impl Default for IntegrationSettings {
    fn default() -> Self {
        Self {
            smtc: true,
            mpris: true,
            update_check_on_start: false,
        }
    }
}

/// DLNA / UPnP casting settings (M6-07).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CastSettings {
    /// Silence local audio output while casting and restore it on disconnect/exit.
    pub mute_local: bool,
    /// Remember the last connected renderer for quick reconnect convenience.
    pub remember_device: bool,
    /// Last successfully connected renderer id (USN), when remembered.
    pub last_device_id: Option<String>,
    /// Last renderer display name (non-secret, shown in settings/status).
    pub last_device_name: Option<String>,
    /// Default volume pushed to the renderer on connect (0..=100).
    pub default_volume: u8,
    /// SSDP discovery timeout in seconds (1..=15).
    pub discover_timeout_secs: u64,
}

impl Default for CastSettings {
    fn default() -> Self {
        Self {
            mute_local: true,
            remember_device: true,
            last_device_id: None,
            last_device_name: None,
            default_volume: 50,
            discover_timeout_secs: 3,
        }
    }
}

/// One saved spatial impulse-response preset.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SpatialPreset {
    pub name: String,
    /// Path to the imported WAV/IRS impulse response (copied into the app data dir).
    pub path: PathBuf,
}

/// Local IR convolution spatial settings (separate from MoeKoe EqSettings so
/// disabled chains remain bit-exact with the plugin and EqSettings JSON round-trips).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SpatialSettings {
    pub enabled: bool,
    /// Wet mix percentage 0..=100 (100 = fully wet convolution output).
    pub wet_percent: f32,
    /// Selected preset name ("" = none).
    pub selected: String,
    pub presets: Vec<SpatialPreset>,
}

impl Default for SpatialSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            wet_percent: 50.0,
            selected: String::new(),
            presets: Vec::new(),
        }
    }
}

/// External C-ABI DSP provider configuration.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DspProviderSettings {
    /// Load and run the selected external DSP engine in place of the built-in
    /// EQ/effects chain (master limiter / true-peak / dither safety tail stays).
    pub enabled: bool,
    /// Library file path or stem inside `<config_dir>/dsp-providers/`.
    pub provider: String,
}

impl Config {
    /// Load from the default location, falling back to defaults on any error.
    ///
    /// A file that exists but cannot be parsed is copied to `config.toml.bak`
    /// before the defaults are returned: the app saves its config on exit, which
    /// would otherwise overwrite the only copy of the user's settings.
    pub fn load_or_default(paths: &AppPaths) -> (Self, Option<MError>) {
        match Self::load(paths) {
            Ok(c) => (c, None),
            Err(e) => {
                if let Err(err) = backup_corrupt(&paths.config_file()) {
                    tracing::warn!("cannot back up the invalid config: {err}");
                }
                (Self::default(), Some(e))
            }
        }
    }

    /// Load from `paths.config_file()`.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let file = paths.config_file();
        if !file.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&file).map_err(MError::Io)?;
        let mut cfg: Self = toml::from_str(&text)?;
        // An older version persisted the mode without its implied flag.
        cfg.playback.shuffle |= cfg.playback.repeat == RepeatMode::Shuffle;
        for key in Self::unknown_keys(&text) {
            tracing::warn!(key = %key, "ignoring unknown config key");
        }
        Ok(cfg)
    }

    /// Dotted paths of keys in `text` that are not part of the config schema.
    ///
    /// Unknown keys are ignored by serde (so a newer file still opens in an
    /// older build), but a typo in a real setting would otherwise silently do
    /// nothing. `[keys]` is free-form (action -> binding), so its children are
    /// never reported.
    pub fn unknown_keys(text: &str) -> Vec<String> {
        let Ok(actual) = toml::from_str::<toml::Table>(text) else {
            return Vec::new();
        };
        let Ok(default_text) = toml::to_string(&Self::default()) else {
            return Vec::new();
        };
        let Ok(schema) = toml::from_str::<toml::Table>(&default_text) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        collect_unknown_keys(&actual, &schema, "", &mut out);
        out
    }

    /// Write to `paths.config_file()` atomically.
    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let text = toml::to_string_pretty(self).map_err(MError::from)?;
        write_atomic(&paths.config_file(), text.as_bytes()).map_err(MError::Io)
    }
}

fn collect_unknown_keys(
    actual: &toml::Table,
    schema: &toml::Table,
    prefix: &str,
    out: &mut Vec<String>,
) {
    for (key, value) in actual {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if prefix.is_empty() && key == "keys" {
            continue;
        }
        match schema.get(key) {
            None => out.push(path),
            Some(expected) => {
                if let (Some(actual_table), Some(schema_table)) =
                    (value.as_table(), expected.as_table())
                {
                    collect_unknown_keys(actual_table, schema_table, &path, out);
                }
            }
        }
    }
}

/// Copy an unreadable config file to `<name>.bak` so a later save cannot erase it.
fn backup_corrupt(file: &Path) -> std::io::Result<()> {
    if !file.exists() {
        return Ok(());
    }
    let backup = file.with_extension("toml.bak");
    std::fs::copy(file, backup).map(|_| ())
}

/// Write `bytes` to `path` through a unique temporary file + rename.
///
/// The temporary name is hidden, per-process and unique (the old
/// `path.with_extension("tmp")` clobbered unrelated `out.tmp` files in the same
/// directory), it is cleaned up when writing or renaming fails, and the
/// destination's permissions are carried over so a private 0600 config does not
/// become world-readable after a save.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let candidate = parent.join(format!(".{name}.{pid}.{stamp}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    if let Err(err) = file.write_all(bytes).and_then(|()| file.flush()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    drop(file);
    copy_permissions(path, &tmp);
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Give the temporary file the destination's mode when it exists, or 0600 for
/// a new private file; platforms without Unix modes do nothing.
fn copy_permissions(destination: &Path, temporary: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(destination)
            .map(|meta| meta.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        let _ = std::fs::set_permissions(temporary, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        let _ = (destination, temporary);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_roundtrip_through_toml() {
        let cfg = Config::default();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.audio.buffer_ms, 40);
        assert_eq!(back.playback.speed, 1.0);
        assert!(back.library.extensions.contains(&"flac".to_string()));
    }

    #[test]
    fn platform_defaults_to_lite_and_roundtrips() {
        let cfg = Config::default();
        assert_eq!(cfg.provider.platform, Platform::Lite);
        assert_eq!(cfg.provider.platform.appid(), 3116);
        assert_eq!(cfg.provider.platform.clientver(), 11440);
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("platform = \"lite\""), "{text}");
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back.provider.platform, Platform::Lite);
    }

    #[test]
    fn platform_constants_match_the_original_clients() {
        let lite = Platform::Lite;
        assert_eq!(lite.sign_key_salt(), "185672dd44712f60bb1736df5a377e82");
        assert_eq!(lite.pid(), 411);
        assert_eq!(lite.page_id(), 967_177_915);
        let std = Platform::Standard;
        assert_eq!(std.appid(), 1005);
        assert_eq!(std.clientver(), 20489);
        assert_eq!(std.pid(), 2);
        let cfg: Config = toml::from_str("[provider]\nplatform = \"standard\"\n").unwrap();
        assert_eq!(cfg.provider.platform, Platform::Standard);
    }

    #[test]
    fn mouse_is_enabled_by_default() {
        let ui: UiSettings = toml::from_str("").unwrap();
        assert!(ui.mouse);
        let cfg: Config = toml::from_str("[ui]\nmouse = false\n").unwrap();
        assert!(!cfg.ui.mouse);
    }

    #[test]
    fn speed_bounds_roundtrip_through_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        for speed in [0.1_f32, 5.0_f32] {
            let mut cfg = Config::default();
            cfg.playback.speed = speed;
            cfg.save(&paths).expect("save");
            let back = Config::load(&paths).expect("load");
            assert!(
                (back.playback.speed - speed).abs() < 1e-6,
                "speed {speed} must survive a save/load round-trip, got {}",
                back.playback.speed
            );
        }
    }

    #[test]
    fn every_cover_mode_roundtrips_through_toml() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        for mode in COVER_MODES {
            let mut cfg = Config::default();
            cfg.ui.cover_mode = mode.to_string();
            cfg.save(&paths).expect("save");
            let back = Config::load(&paths).expect("load");
            assert_eq!(back.ui.cover_mode, mode);
        }
    }

    #[test]
    fn partial_config_uses_defaults() {
        let cfg: Config = toml::from_str("[audio]\nvolume = 0.5\n").unwrap();
        assert_eq!(cfg.audio.volume, 0.5);
        assert_eq!(cfg.audio.buffer_ms, 40);
        assert_eq!(cfg.ui.theme, "default");
    }

    #[test]
    fn unknown_keys_are_reported_but_kept_out_of_the_schema() {
        let text = "[audio]\nvolume = 0.5\nbuferMs = 100\n[keys]\nplayPause = \"space\"\n[extra]\nfoo = 1\n";
        let keys = Config::unknown_keys(text);
        assert!(keys.contains(&"audio.buferMs".to_string()), "{keys:?}");
        assert!(keys.contains(&"extra".to_string()), "{keys:?}");
        assert!(
            !keys
                .iter()
                .any(|key| key.starts_with("keys") || key == "audio.volume"),
            "known keys and key bindings must not be reported: {keys:?}"
        );
        // A file the schema itself produces has no unknown keys.
        let saved = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(Config::unknown_keys(&saved).is_empty());
        // A malformed file is left to the normal parse error path.
        assert!(Config::unknown_keys("not = [toml").is_empty());
    }

    #[test]
    fn invalid_config_is_backed_up_before_defaults_are_returned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        let file = paths.config_file();
        let original = "[playback]\nrepeat = \"random\"\n";
        std::fs::write(&file, original).unwrap();
        let (cfg, err) = Config::load_or_default(&paths);
        assert!(err.is_some(), "a parse error must be reported");
        let backup = file.with_extension("toml.bak");
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            original,
            "the unreadable file is copied before defaults can overwrite it"
        );
        // Saving the fallback defaults afterwards leaves the backup intact.
        cfg.save(&paths).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
    }

    #[test]
    fn write_atomic_leaves_a_sibling_tmp_file_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let neighbor = dir.path().join("config.tmp");
        std::fs::write(&neighbor, b"neighbour").unwrap();
        let target = dir.path().join("config.json");
        write_atomic(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&neighbor).unwrap(), b"neighbour");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_keeps_a_private_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("config.toml");
        std::fs::write(&target, b"old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        write_atomic(&target, b"new").unwrap();
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
