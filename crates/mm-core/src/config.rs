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
    /// Request WASAPI/ALSA exclusive mode (falls back to shared).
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
        }
    }
}

/// Playback behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PlaybackSettings {
    /// Playback rate, 0.1..=5.0.
    pub speed: f32,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub resume_on_start: bool,
    /// Restore the previous queue and position.
    pub remember_position: bool,
    /// Stop after the current track.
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
    /// Lowercase extensions to index.
    pub extensions: Vec<String>,
    /// Minimum track length in seconds (skips SFX files).
    pub min_duration_secs: u32,
    /// Delete library rows whose file disappeared from a scanned root.
    pub prune_missing: bool,
    /// Read embedded lyrics into the database.
    pub index_embedded_lyrics: bool,
    /// Write scanned metadata back to files (opt-in).
    pub write_tags: bool,
}

impl Default for LibrarySettings {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            watch: true,
            scan_on_start: true,
            follow_symlinks: false,
            ignore_hidden: true,
            extensions: [
                "mp3", "flac", "m4a", "aac", "ogg", "opus", "wav", "wv", "ape", "dsf", "aiff",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            min_duration_secs: 5,
            prune_missing: true,
            index_embedded_lyrics: true,
            write_tags: false,
        }
    }
}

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
    /// Cover-art rendering mode: "auto" | "halfblocks" | "none".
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
    /// Startup screen: "home" | "library" | "player" | "eq".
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
        }
    }
}

/// Last session, restored on start.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionState {
    /// Persisted ids of the queue.
    pub queue: Vec<i64>,
    /// Current index into `queue`.
    pub index: usize,
    /// Position within the track in milliseconds.
    pub position_ms: u64,
    /// Last visible screen key.
    pub screen: Option<String>,
    /// Volume at exit.
    pub volume: Option<f32>,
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
    pub session: SessionState,
    /// Action -> key binding overrides ("playPause" = "space").
    pub keys: BTreeMap<String, String>,
    /// EQ state is stored separately in `eq.json`; this mirrors it for backups.
    pub eq_preset: Option<String>,
}

impl Config {
    /// Load from the default location, falling back to defaults on any error.
    pub fn load_or_default(paths: &AppPaths) -> (Self, Option<MError>) {
        match Self::load(paths) {
            Ok(c) => (c, None),
            Err(e) => (Self::default(), Some(e)),
        }
    }

    /// Load from `paths.config_file()`.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let file = paths.config_file();
        if !file.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&file).map_err(MError::Io)?;
        let cfg: Self = toml::from_str(&text)?;
        Ok(cfg)
    }

    /// Write to `paths.config_file()` atomically.
    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let text = toml::to_string_pretty(self).map_err(MError::from)?;
        write_atomic(&paths.config_file(), text.as_bytes()).map_err(MError::Io)
    }
}

/// Write `bytes` to `path` through a temporary file + rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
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
    fn partial_config_uses_defaults() {
        let cfg: Config = toml::from_str("[audio]\nvolume = 0.5\n").unwrap();
        assert_eq!(cfg.audio.volume, 0.5);
        assert_eq!(cfg.audio.buffer_ms, 40);
        assert_eq!(cfg.ui.theme, "default");
    }
}
