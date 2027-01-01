//! Core domain types, configuration and messaging contracts for MoreMusic.
//!
//! Everything here is transport-agnostic: the TUI, the audio thread and the
//! providers all agree on these types, and nothing in this crate touches the
//! network, the filesystem beyond config/paths, or audio devices.
#![forbid(unsafe_code)]

pub mod account;
pub mod command;
pub mod config;
pub mod config_export;
pub mod eq;
pub mod error;
pub mod event;
pub mod formats;
pub mod lyrics;
pub mod paths;
pub mod presets;
pub mod provider;
pub mod types;

pub use account::{
    ACCOUNTS_VERSION, AccountFile, AccountStore, AuthMaterial, DeviceIdentity, SavedAccountInfo,
    mid_from_guid,
};
pub use command::{CommandAck, PlayerCommand, QueueEntryId};
pub use config::{
    AudioSettings, COVER_MODES, Config, DspProviderSettings, LibrarySettings, LyricsSettings,
    Platform, PlaybackSettings, ProviderSettings, SessionState, SpatialPreset, SpatialSettings,
    UiSettings, WindowLayout,
};
pub use eq::{
    ChannelMode, DcFilterSettings, DitherSettings, DynamicEqSettings, EQ_BAND_COUNT,
    EQ_FREQUENCIES, EffectsSettings, EqSettings, TruePeakSettings,
};
pub use error::{MError, Result};
pub use event::{PlayerEvent, SpectrumFrame};
pub use lyrics::{LyricLine, LyricWord, Lyrics, seek_ms_for_line};
pub use paths::AppPaths;
pub use presets::{
    BUILTIN_PRESETS, EFFECT_CATEGORIES, EFFECT_DEFS, PresetDef, effect_by_key, preset_by_key,
};
pub use provider::{
    AlbumDetail, AlbumSummary, ArtistDetail, ArtistSummary, AudioQuality, CategorySearchPage,
    CategorySearchRequest, Comment, CommentPage, CommentReplyRequest, CommentSort, FmFeedback,
    LyricSearchCandidate, MusicProvider, MvDetail, MvSummary, PlaylistDetail, ProviderAccount,
    ProviderError, RankList, RemoteLyric, RemoteTrack, SearchCategory, SearchHit, SearchPage,
    SearchRequest, StreamInfo, mv_web_url,
};
pub use types::{
    NowPlaying, PlaybackState, Playlist, RepeatMode, ScriptVariant, SortKey, SourceKind, Track,
    TrackId, TrackTarget, cue_track_key, format_duration_ms,
};

/// Crate identity, reported by `moremusic --selftest`.
pub const CRATE: &str = "mm-core";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// All workspace crates, used by `--selftest` to prove linkage.
pub const WORKSPACE_CRATES: &[&str] = &[
    "mm-core",
    "mm-audio",
    "mm-dsp",
    "mm-library",
    "mm-lyrics",
    "mm-provider",
    "mm-ui",
    "mm-app",
];
