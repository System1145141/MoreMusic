//! Library and playback domain types shared by every crate.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Database identifier of a track. `0` means "not persisted yet".
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct TrackId(pub i64);

impl TrackId {
    /// The unpersisted sentinel.
    pub const NONE: Self = Self(0);

    /// True when this id refers to a real database row.
    pub fn is_persisted(self) -> bool {
        self.0 > 0
    }
}

impl std::fmt::Display for TrackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Where a track's audio comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    /// A file on disk, scanned into the local library.
    #[default]
    Local,
    /// A streamed track resolved through an online provider.
    Remote,
}

/// One playable item.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub source: SourceKind,
    /// Absolute path for local tracks.
    pub path: Option<PathBuf>,
    /// Provider name for remote tracks ("kugou").
    pub provider: Option<String>,
    /// Provider-side identifier/hash for remote tracks.
    pub remote_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    /// Cached cover-art path (local file or downloaded image).
    pub cover: Option<PathBuf>,
    /// Provider image URL for remote tracks, used to download the cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bitrate_kbps: Option<u32>,
    /// Container/codec label, e.g. "flac", "mp3".
    pub format: Option<String>,
    pub added_at: i64,
    pub play_count: u32,
    /// 0..=5 stars.
    pub rating: u8,
}

impl Track {
    /// A local track with only a path filled in (pre-scan).
    pub fn local(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        Self {
            source: SourceKind::Local,
            path: Some(path),
            title,
            ..Self::default()
        }
    }

    /// Human readable "Artist — Title".
    pub fn display_name(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else {
            format!("{} — {}", self.artist, self.title)
        }
    }

    /// Duration formatted as `m:ss` (or `h:mm:ss` past an hour).
    pub fn duration_label(&self) -> String {
        format_duration_ms(self.duration_ms)
    }
}

/// Format milliseconds as `m:ss` / `h:mm:ss`.
pub fn format_duration_ms(ms: u64) -> String {
    let total = ms / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Playback transport state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackState {
    /// Nothing loaded.
    #[default]
    Stopped,
    /// Decoding and outputting audio.
    Playing,
    /// Loaded but silent.
    Paused,
    /// Waiting for data (remote streams, slow disk).
    Buffering,
}

impl PlaybackState {
    /// True when audio is flowing.
    pub fn is_playing(self) -> bool {
        matches!(self, Self::Playing)
    }
}

/// Repeat behaviour.
///
/// EchoMusic ships four play modes in its `style-*.js` skins: `sequential`,
/// `list`, `random` and `single`. Mapped onto this enum they are `Off`,
/// `All`, `Shuffle` and `One`. `Shuffle` owns the queue's shuffle flag
/// (selecting it turns shuffle on; turning shuffle off demotes it back to
/// `All`, because a random order that is not shuffled is a list loop).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepeatMode {
    /// Stop after the queue ends.
    #[default]
    Off,
    /// Wrap to the first track.
    All,
    /// Repeat the current track (EchoMusic `single`).
    One,
    /// Shuffled order that wraps like `All` (EchoMusic `random`).
    Shuffle,
}

impl RepeatMode {
    /// Cycle Off -> All -> One -> Shuffle -> Off.
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Shuffle,
            Self::Shuffle => Self::Off,
        }
    }

    /// Short glyph for the status bar.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Off => "→",
            Self::All => "↻",
            Self::One => "↻1",
            Self::Shuffle => "🔀",
        }
    }
}

/// A user playlist.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Number of tracks, when known (list views).
    pub track_count: usize,
}

/// What the user is currently listening to, for the now-playing pane.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NowPlaying {
    pub track: Option<Track>,
    pub state: PlaybackState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub muted: bool,
    pub speed: f32,
}

impl NowPlaying {
    /// Progress in `0.0..=1.0`.
    pub fn progress(&self) -> f64 {
        if self.duration_ms == 0 {
            0.0
        } else {
            (self.position_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0)
        }
    }
}

/// Text script conversion level (EchoMusic ships six; we expose three families).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptVariant {
    /// Leave lyrics untouched.
    #[default]
    Original,
    /// 简体中文.
    Simplified,
    /// 繁體中文.
    Traditional,
}

/// Sort order for track listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    /// By title.
    #[default]
    Title,
    /// By artist.
    Artist,
    /// By album.
    Album,
    /// By duration.
    Duration,
    /// By file modification time.
    Modified,
    /// By date added.
    Added,
    /// By play count.
    Plays,
}

impl SortKey {
    /// Every sort key in the order the settings screen offers them.
    pub const ALL: [SortKey; 7] = [
        SortKey::Artist,
        SortKey::Title,
        SortKey::Album,
        SortKey::Duration,
        SortKey::Added,
        SortKey::Plays,
        SortKey::Modified,
    ];

    /// Stable lowercase key used by `config.toml` and Settings choices.
    pub const fn slug(self) -> &'static str {
        match self {
            SortKey::Title => "title",
            SortKey::Artist => "artist",
            SortKey::Album => "album",
            SortKey::Duration => "duration",
            SortKey::Modified => "modified",
            SortKey::Added => "added",
            SortKey::Plays => "plays",
        }
    }

    /// Parse a settings/config slug (case-insensitive).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "title" => Some(SortKey::Title),
            "artist" => Some(SortKey::Artist),
            "album" => Some(SortKey::Album),
            "duration" => Some(SortKey::Duration),
            "modified" => Some(SortKey::Modified),
            "added" => Some(SortKey::Added),
            "plays" => Some(SortKey::Plays),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration_ms(0), "0:00");
        assert_eq!(format_duration_ms(65_000), "1:05");
        assert_eq!(format_duration_ms(3_725_000), "1:02:05");
    }

    #[test]
    fn sort_keys_have_round_tripping_slugs() {
        for key in SortKey::ALL {
            assert_eq!(SortKey::parse(key.slug()), Some(key));
        }
        assert_eq!(SortKey::parse(" TITLE "), Some(SortKey::Title));
        assert_eq!(SortKey::parse("bogus"), None);
    }

    #[test]
    fn repeat_cycles() {
        assert_eq!(RepeatMode::Off.next(), RepeatMode::All);
        assert_eq!(RepeatMode::All.next(), RepeatMode::One);
        // The fourth play mode (EchoMusic `random`) sits after `single`, so the
        // cycle is Off -> All -> One -> Shuffle -> Off.
        assert_eq!(RepeatMode::One.next(), RepeatMode::Shuffle);
        assert_eq!(RepeatMode::Shuffle.next(), RepeatMode::Off);
        let mut mode = RepeatMode::default();
        for _ in 0..4 {
            mode = mode.next();
        }
        assert_eq!(mode, RepeatMode::default(), "four steps return to Off");
    }

    #[test]
    fn repeat_modes_serialize_to_their_echo_names() {
        assert_eq!(
            serde_json::to_string(&RepeatMode::Shuffle).unwrap(),
            "\"shuffle\""
        );
        assert_eq!(serde_json::to_string(&RepeatMode::One).unwrap(), "\"one\"");
        let parsed: RepeatMode = serde_json::from_str("\"shuffle\"").unwrap();
        assert_eq!(parsed, RepeatMode::Shuffle);
        assert_eq!(RepeatMode::Shuffle.glyph(), "🔀");
    }
}
