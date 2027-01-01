//! `mm-library`: local music library storage, scanning, playlists and backup.
//!
//! The crate owns the SQLite schema (versioned migrations on `PRAGMA user_version`),
//! the tag scanner, the debounced directory watcher and the JSON backup format.
//! Everything is synchronous and blocking; the audio thread never touches it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod actor;
pub mod backup;
pub mod cjk;
pub mod cue;
pub mod external_commit;
pub mod hash;
pub mod library;
pub mod listening;
pub mod lyric_prefs;
pub mod lyrics_index;
pub mod playlist_export;
pub mod playlist_import;
pub mod playlists;
pub mod query;
pub mod resume;
pub mod scanner;
pub mod schema;
pub mod tags;
pub mod time;
pub mod watcher;

pub use actor::{CALL_TIMEOUT, LibEvent, LibraryHandle, LibraryWorker, PING_TIMEOUT};
pub use backup::{Backup, ImportOutcome, RestoreReport, backup, restore, snapshot};
pub use cue::{
    CueError, CueSheet, CueTrack, parse_cue, parse_cue_bytes, parse_cue_file, timestamp_ms,
};
pub use external_commit::{ExternalPlaylistCommit, ExternalPlaylistTarget};
pub use hash::{sha1, sha1_hex};
pub use library::{HISTORY_CAP, IncrementalReport, Library, PruneReport};
pub use listening::{
    DayActivity, ListeningDelta, ListeningStats, ListeningTracker, StatRow, listening_stats_json,
    listening_stats_text, local_day_string, local_hour, split_listening_delta,
};
pub use lyric_prefs::{LyricChoiceRecord, MAX_TRACK_LYRIC_OFFSET_MS, lyric_identity_key};
pub use playlist_export::{ExportReport, relative_to, render_m3u8, render_pls};
pub use playlist_import::{
    ImportReport, InvalidEntry, MissingEntry, ParsedEntries, ParsedEntry, PlaylistFormat,
    normalize_lexical, parse_m3u, parse_playlist_file, parse_playlist_text, parse_pls,
    resolve_entry_path,
};
pub use query::{AlbumEntry, ArtistEntry, HistoryEntry, LibraryStats, ScanRecord, TrackQuery};
pub use resume::{MAX_RESUME_BUCKETS, RESUME_BUCKETS_KV_KEY, ResumeBucket};
pub use scanner::{
    BATCH_SIZE, PROGRESS_EVERY, ScanDetails, ScanError, ScanIssue, ScanIssueKind, ScanProgress,
    ScanReport, default_extensions, read_track, scan,
};
pub use schema::SCHEMA_VERSION;
pub use tags::{CoverEdit, LyricsEdit, TagEdit};
pub use time::{compact_timestamp, iso_timestamp, now_ms};
pub use watcher::{
    ChangeSet, DEFAULT_DEBOUNCE, WatchEvent, Watcher, WatcherHandle, spawn_watcher,
    spawn_watcher_with,
};

/// Crate name, for logs and about boxes.
pub const CRATE: &str = "mm-library";

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
