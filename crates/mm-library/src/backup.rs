//! JSON backup and restore of user data (playlists, favorites, history, ratings)
//! plus, since schema version 2, the safe settings subset and library roots.
//!
//! The format is deliberately path-based: a backup survives a moved library folder
//! as long as the file paths still resolve, and restoring into a different machine
//! simply reports the tracks it could not find.
//!
//! ```json
//! {
//!   "schemaVersion": 2,
//!   "appVersion": "0.3.0",
//!   "createdAt": "2026-11-29T00:00:00Z",
//!   "settings": { "ui": { "theme": "default" } },
//!   "libraryRoots": ["D:/m"],
//!   "playlists": [{ "name": "夜跑", "description": "", "tracks": [{ "path": "D:/m/1.flac" }] }],
//!   "favorites": [{ "path": "D:/m/2.flac", "addedAt": 1795 }],
//!   "history":   [{ "path": "D:/m/2.flac", "playedAt": 1795 }],
//!   "ratings":   [{ "path": "D:/m/3.mp3", "rating": 4 }]
//! }
//! ```
//!
//! Schema v1 files (no `settings`, no `libraryRoots`) still parse and restore;
//! they leave the current configuration and roots untouched. Caches (track index,
//! covers, scan history) are never part of a backup.

use std::path::{Path, PathBuf};

use mm_core::{Config, MError, Result, config_export};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::HISTORY_CAP;
use crate::library::{Library, track_id_by_path};
use crate::playlists::{link_track, touch_playlist};
use crate::schema;
use crate::time;

/// Backup format version written by this build.
pub const BACKUP_SCHEMA_VERSION: u32 = 2;

/// File name prefix of every backup this crate writes.
pub const BACKUP_PREFIX: &str = "moremusic-backup-";

/// A whole backup document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    /// Format version; readers must reject anything newer than they understand.
    pub schema_version: u32,
    /// Crate version that produced the file.
    #[serde(default)]
    pub app_version: String,
    /// ISO-8601 UTC creation time.
    #[serde(default)]
    pub created_at: String,
    /// Playlists with their ordered tracks.
    #[serde(default)]
    pub playlists: Vec<BackupPlaylist>,
    /// Favorited tracks.
    #[serde(default)]
    pub favorites: Vec<BackupFavorite>,
    /// Play history, oldest first.
    #[serde(default)]
    pub history: Vec<BackupHistory>,
    /// Non-zero ratings.
    #[serde(default)]
    pub ratings: Vec<BackupRating>,
    /// Safe settings snapshot (schema v2); absent in v1 files.
    ///
    /// `None` means "do not touch the current settings on restore".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    /// Library scan roots (schema v2); empty in v1 files.
    #[serde(default)]
    pub library_roots: Vec<String>,
}

/// One playlist inside a backup.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlaylist {
    /// Playlist name (unique per library).
    pub name: String,
    /// Free-form description.
    #[serde(default)]
    pub description: String,
    /// Creation time (Unix milliseconds); kept for reference only.
    #[serde(default)]
    pub created_at: i64,
    /// Tracks in playlist order.
    #[serde(default)]
    pub tracks: Vec<TrackRef>,
}

/// How a backup refers to a track.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackRef {
    /// Absolute path at backup time; the primary key for restore.
    #[serde(default)]
    pub path: String,
    /// Title, for human inspection of the file.
    #[serde(default)]
    pub title: String,
    /// Artist, for human inspection of the file.
    #[serde(default)]
    pub artist: String,
}

/// One favorite row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupFavorite {
    /// Path of the favorited track.
    pub path: String,
    /// When it was favorited (Unix milliseconds).
    #[serde(default)]
    pub added_at: i64,
}

/// One play-history row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupHistory {
    /// Path of the played track.
    pub path: String,
    /// When it was played (Unix milliseconds).
    #[serde(default)]
    pub played_at: i64,
}

/// One rating row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRating {
    /// Path of the rated track.
    pub path: String,
    /// Stars, 1..=5.
    #[serde(default)]
    pub rating: u8,
}

/// What a restore actually did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreReport {
    /// Playlists created or merged.
    pub playlists: usize,
    /// Playlist entries linked to a local track.
    pub tracks_linked: usize,
    /// Entries whose path is not in this library (skipped).
    pub missing: usize,
    /// Favorites restored.
    pub favorites: usize,
    /// Ratings applied.
    pub ratings: usize,
    /// History rows added.
    pub history: usize,
}

/// Everything an import produced: the database report plus the settings and
/// library roots the caller should apply to its configuration.
///
/// For a schema v1 backup `settings` is `None` and `roots` is empty, so a
/// caller following the "only apply what is present" rule leaves the current
/// configuration untouched.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportOutcome {
    /// What changed in the library database.
    pub report: RestoreReport,
    /// Exported safe settings from a schema v2 backup.
    pub settings: Option<Value>,
    /// Scan roots from a schema v2 backup (`libraryRoots`).
    pub roots: Vec<String>,
}

/// Build a backup document from the current library state and the default
/// configuration (for callers that have no config at hand).
pub fn snapshot(lib: &Library) -> Result<Backup> {
    snapshot_with_config(lib, &Config::default())
}

/// Build a schema v2 backup document: user data plus the safe `config` snapshot
/// and its library roots.
pub fn snapshot_with_config(lib: &Library, config: &Config) -> Result<Backup> {
    let mut backup = snapshot_user_data(lib)?;
    backup.settings = Some(config_export::export_settings(config));
    backup.library_roots = config
        .library
        .roots
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect();
    Ok(backup)
}

/// Collect only the user-data tables (playlists, favorites, history, ratings).
fn snapshot_user_data(lib: &Library) -> Result<Backup> {
    let conn = lib.conn();
    let mut playlists = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, name, description, created_at FROM playlists ORDER BY name")
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(schema::db)?;
        for row in rows {
            let (id, name, description, created_at) = row.map_err(schema::db)?;
            let mut items = conn
                .prepare(
                    "SELECT t.path, t.title, t.artist FROM tracks t \
                     JOIN playlist_items i ON i.track_id = t.id \
                     WHERE i.playlist_id = ?1 ORDER BY i.position, i.added_at, t.id",
                )
                .map_err(schema::db)?;
            let tracks = items
                .query_map(params![id], map_track_ref)
                .map_err(schema::db)?
                .filter_map(|r| r.ok())
                .collect();
            playlists.push(BackupPlaylist {
                name,
                description,
                created_at,
                tracks,
            });
        }
    }

    let mut favorites = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT t.path, f.added_at FROM tracks t \
                 JOIN favorites f ON f.track_id = t.id ORDER BY f.added_at",
            )
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(BackupFavorite {
                    path: row.get(0)?,
                    added_at: row.get(1)?,
                })
            })
            .map_err(schema::db)?;
        for row in rows {
            favorites.push(row.map_err(schema::db)?);
        }
    }

    let mut history = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT t.path, h.played_at FROM history h \
                 JOIN tracks t ON t.id = h.track_id ORDER BY h.played_at, h.id",
            )
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(BackupHistory {
                    path: row.get(0)?,
                    played_at: row.get(1)?,
                })
            })
            .map_err(schema::db)?;
        for row in rows {
            history.push(row.map_err(schema::db)?);
        }
    }

    let mut ratings = Vec::new();
    {
        let mut stmt = conn
            .prepare("SELECT path, rating FROM tracks WHERE rating > 0 ORDER BY path")
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(BackupRating {
                    path: row.get(0)?,
                    rating: row.get::<_, i64>(1)?.clamp(0, 5) as u8,
                })
            })
            .map_err(schema::db)?;
        for row in rows {
            ratings.push(row.map_err(schema::db)?);
        }
    }

    let now = time::now_ms();
    Ok(Backup {
        schema_version: BACKUP_SCHEMA_VERSION,
        app_version: crate::VERSION.to_string(),
        created_at: time::iso_timestamp(now),
        playlists,
        favorites,
        history,
        ratings,
        settings: None,
        library_roots: Vec::new(),
    })
}

/// Write `moremusic-backup-YYYYMMDD-HHMMSS.json` into `dir`, using the default
/// configuration (kept for callers without a config).
pub fn backup(lib: &Library, dir: &Path) -> Result<PathBuf> {
    backup_with(lib, dir, &Config::default())
}

/// Write a schema v2 backup into `dir`: user data, safe `config` settings and
/// library roots. Track/cover caches and scan history are never included.
pub fn backup_with(lib: &Library, dir: &Path, config: &Config) -> Result<PathBuf> {
    let snapshot = snapshot_with_config(lib, config)?;
    let json = serde_json::to_string_pretty(&snapshot)
        .map_err(|e| MError::Other(format!("backup serialization failed: {e}")))?;
    std::fs::create_dir_all(dir)?;
    let file = dir.join(format!(
        "{BACKUP_PREFIX}{}.json",
        time::compact_timestamp(time::now_ms())
    ));
    mm_core::config::write_atomic(&file, json.as_bytes())?;
    Ok(file)
}

/// Parse a backup document, validating the format version.
///
/// Schema v1 (no `settings`/`libraryRoots`) and v2 are accepted; anything newer
/// than [BACKUP_SCHEMA_VERSION] is rejected. Unknown fields are ignored.
pub fn parse(text: &str) -> Result<Backup> {
    let backup: Backup = serde_json::from_str(text)
        .map_err(|e| MError::Other(format!("backup file is not valid JSON: {e}")))?;
    if backup.schema_version > BACKUP_SCHEMA_VERSION {
        return Err(MError::Unsupported(format!(
            "backup schema version {} is newer than this build ({BACKUP_SCHEMA_VERSION})",
            backup.schema_version
        )));
    }
    Ok(backup)
}

/// Parse a backup file without touching the library.
pub fn parse_file(file: &Path) -> Result<Backup> {
    let text = std::fs::read_to_string(file)?;
    parse(&text)
}

/// Merge a backup file into `lib`, skipping tracks that are not present locally.
///
/// The whole merge runs in one transaction: either every row lands or the
/// library is left exactly as it was (a corrupt or half-readable file can never
/// damage the database). Existing local data wins where it would be lost — a
/// merge only ever adds playlist membership, favourites and history rows.
pub fn restore(lib: &mut Library, file: &Path) -> Result<RestoreReport> {
    Ok(import(lib, file)?.report)
}

/// Merge a backup file into `lib` and also return the settings/roots a schema v2
/// document carries, so the caller can apply them to its configuration.
///
/// For a v1 file the outcome has `settings: None` and no roots: nothing in the
/// current configuration is touched.
pub fn import(lib: &mut Library, file: &Path) -> Result<ImportOutcome> {
    let backup = parse_file(file)?;
    import_document(lib, &backup)
}

/// Merge an already-parsed document into `lib` (same atomic semantics) and
/// return its settings/roots alongside the database report.
pub fn import_document(lib: &mut Library, backup: &Backup) -> Result<ImportOutcome> {
    let report = restore_document(lib, backup)?;
    Ok(ImportOutcome {
        report,
        settings: backup.settings.clone(),
        roots: backup.library_roots.clone(),
    })
}

/// Merge an already-parsed document into `lib` (same atomic semantics).
///
/// Any `?` failure drops the rusqlite transaction, which rolls it back, so the
/// database is left exactly as it was.
pub fn restore_document(lib: &mut Library, backup: &Backup) -> Result<RestoreReport> {
    let now = time::now_ms();
    let mut report = RestoreReport::default();

    {
        let tx = lib.conn_mut().transaction().map_err(schema::db)?;

        for rating in &backup.ratings {
            let Some(id) = track_id_by_path(&tx, &rating.path)? else {
                report.missing += 1;
                continue;
            };
            let changed = tx
                .execute(
                    "UPDATE tracks SET rating = ?2 WHERE id = ?1 AND rating <> ?2",
                    params![id.0, rating.rating.min(5) as i64],
                )
                .map_err(schema::db)?;
            report.ratings += changed;
        }

        for favorite in &backup.favorites {
            let Some(id) = track_id_by_path(&tx, &favorite.path)? else {
                report.missing += 1;
                continue;
            };
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO favorites (track_id, added_at) VALUES (?1, ?2)",
                    params![id.0, favorite.added_at],
                )
                .map_err(schema::db)?;
            report.favorites += inserted;
        }

        for entry in &backup.history {
            let Some(id) = track_id_by_path(&tx, &entry.path)? else {
                report.missing += 1;
                continue;
            };
            let inserted = tx
                .execute(
                    "INSERT INTO history (track_id, played_at) \
                     SELECT ?1, ?2 WHERE NOT EXISTS \
                         (SELECT 1 FROM history WHERE track_id = ?1 AND played_at = ?2)",
                    params![id.0, entry.played_at],
                )
                .map_err(schema::db)?;
            report.history += inserted;
        }
        tx.execute(
            "DELETE FROM history WHERE id NOT IN \
                 (SELECT id FROM history ORDER BY played_at DESC, id DESC LIMIT ?1)",
            params![HISTORY_CAP as i64],
        )
        .map_err(schema::db)?;

        for playlist in &backup.playlists {
            let name = playlist.name.trim();
            if name.is_empty() {
                continue;
            }
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM playlists WHERE name = ?1 COLLATE NOCASE",
                    params![name],
                    |row| row.get(0),
                )
                .optional()
                .map_err(schema::db)?;
            let id = match existing {
                Some(id) => id,
                None => {
                    tx.execute(
                        "INSERT INTO playlists (name, description, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            name,
                            playlist.description,
                            if playlist.created_at > 0 {
                                playlist.created_at
                            } else {
                                now
                            },
                            now
                        ],
                    )
                    .map_err(schema::db)?;
                    tx.last_insert_rowid()
                }
            };
            if existing.is_some() && !playlist.description.is_empty() {
                tx.execute(
                    "UPDATE playlists SET description = ?2 WHERE id = ?1 \
                     AND (description = '' OR description IS NULL)",
                    params![id, playlist.description],
                )
                .map_err(schema::db)?;
            }
            report.playlists += 1;
            for track in &playlist.tracks {
                match track_id_by_path(&tx, &track.path)? {
                    Some(track_id) => {
                        if link_track(&tx, id, track_id, now)? {
                            report.tracks_linked += 1;
                        }
                    }
                    None => report.missing += 1,
                }
            }
            touch_playlist(&tx, id, now)?;
        }

        tx.commit().map_err(schema::db)?;
    }
    Ok(report)
}

/// Map `(path, title, artist)` into a [TrackRef].
fn map_track_ref(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRef> {
    Ok(TrackRef {
        path: row.get(0)?,
        title: row.get(1)?,
        artist: row.get(2)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::{AppPaths, Track};

    fn track(path: &Path, title: &str) -> Track {
        let mut track = Track::local(path);
        track.title = title.to_string();
        track.artist = "Artist".to_string();
        track.album_artist = "Artist".to_string();
        track.album = "Album".to_string();
        track.duration_ms = 60_000;
        track.format = Some("flac".to_string());
        track
    }

    fn temp_library() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        let lib = Library::open(&paths).expect("open library");
        (dir, lib)
    }

    #[test]
    fn failed_import_rolls_back_every_change() {
        let (dir, mut lib) = temp_library();
        let file = dir.path().join("song.flac");
        std::fs::write(&file, b"x").expect("touch");
        let mut t = track(&file, "Song");
        let id = lib.upsert_track(&mut t).expect("insert");

        // Fail the history insert, which runs after ratings and favorites have
        // already been applied inside the same transaction.
        lib.conn()
            .execute_batch(
                "CREATE TRIGGER backup_fail_history BEFORE INSERT ON history \
                 BEGIN SELECT RAISE(ABORT, 'forced backup failure'); END;",
            )
            .expect("trigger");

        let path = file.to_string_lossy().into_owned();
        let backup = Backup {
            schema_version: BACKUP_SCHEMA_VERSION,
            app_version: "test".into(),
            created_at: String::new(),
            playlists: vec![BackupPlaylist {
                name: "回滚歌单".into(),
                description: String::new(),
                created_at: 0,
                tracks: vec![TrackRef {
                    path: path.clone(),
                    title: "Song".into(),
                    artist: "Artist".into(),
                }],
            }],
            favorites: vec![BackupFavorite {
                path: path.clone(),
                added_at: 1,
            }],
            history: vec![BackupHistory {
                path: path.clone(),
                played_at: 1,
            }],
            ratings: vec![BackupRating { path, rating: 5 }],
            settings: None,
            library_roots: Vec::new(),
        };

        let err = restore_document(&mut lib, &backup).expect_err("import must fail");
        assert!(err.to_string().contains("forced backup failure"), "{err}");

        // Nothing from the failed import survived.
        assert!(!lib.is_favorite(id).expect("favorite"));
        assert_eq!(lib.get_track(id).expect("get").expect("track").rating, 0);
        assert!(lib.history(10).expect("history").is_empty());
        assert!(lib.playlist_by_name("回滚歌单").expect("by name").is_none());

        // Without the trigger the same document applies cleanly.
        lib.conn()
            .execute_batch("DROP TRIGGER backup_fail_history;")
            .expect("drop trigger");
        let report = restore_document(&mut lib, &backup).expect("retry import");
        assert_eq!(report.playlists, 1);
        assert_eq!(report.tracks_linked, 1);
        assert_eq!(report.favorites, 1);
        assert_eq!(report.ratings, 1);
        assert_eq!(report.history, 1);
        assert!(lib.is_favorite(id).expect("favorite"));
    }
}
