//! SQLite schema, connection setup and versioned migrations.
//!
//! Version tracking uses `PRAGMA user_version`; each entry in [MIGRATIONS] upgrades
//! exactly one version inside its own transaction, so a half-applied upgrade can
//! never be observed. Foreign keys are enforced, the database is opened in WAL mode
//! and every write is serialised through a busy timeout instead of failing.

use std::path::Path;

use mm_core::{MError, Result};
use rusqlite::Connection;

/// Schema version this crate produces.
pub const SCHEMA_VERSION: u32 = 8;

/// Number of columns in [`TRACK_COLUMNS`]; queries that append extra columns
/// (e.g. `h.played_at`) read them starting at this index.
pub(crate) const TRACK_COLUMN_COUNT: usize = 28;

/// Column list of `tracks`, in the order [crate::library] maps rows.
pub(crate) const TRACK_COLUMNS: &str = "t.id, t.path, t.title, t.artist, t.album_artist, \
     t.album, t.duration_ms, t.track_no, t.disc_no, t.year, t.genre, t.sample_rate, \
     t.channels, t.bitrate_kbps, t.format, t.cover_path, t.file_size, t.mtime_ns, \
     t.added_at, t.updated_at, t.play_count, t.rating, t.source, \
     t.audio_path, t.cue_path, t.segment_start_ms, t.segment_end_ms, t.segment_pregap_ms";

/// Version 1: the whole domain model plus the FTS index.
const V1: &str = "
CREATE TABLE IF NOT EXISTS tracks (
    id            INTEGER PRIMARY KEY,
    path          TEXT    NOT NULL UNIQUE,
    title         TEXT    NOT NULL DEFAULT '',
    artist        TEXT    NOT NULL DEFAULT '',
    album_artist  TEXT    NOT NULL DEFAULT '',
    album         TEXT    NOT NULL DEFAULT '',
    duration_ms   INTEGER NOT NULL DEFAULT 0,
    track_no      INTEGER,
    disc_no       INTEGER,
    year          INTEGER,
    genre         TEXT,
    sample_rate   INTEGER,
    channels      INTEGER,
    bitrate_kbps  INTEGER,
    format        TEXT,
    cover_path    TEXT,
    file_size     INTEGER NOT NULL DEFAULT 0,
    mtime_ns      INTEGER NOT NULL DEFAULT 0,
    added_at      INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL DEFAULT 0,
    play_count    INTEGER NOT NULL DEFAULT 0,
    rating        INTEGER NOT NULL DEFAULT 0,
    source        TEXT    NOT NULL DEFAULT 'local'
);

CREATE TABLE IF NOT EXISTS albums (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    artist     TEXT    NOT NULL DEFAULT '',
    year       INTEGER,
    cover_path TEXT,
    UNIQUE (name, artist)
);

CREATE TABLE IF NOT EXISTS artists (
    id   INTEGER PRIMARY KEY,
    name TEXT    NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS playlists (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE,
    description TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL DEFAULT 0,
    updated_at  INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS playlist_items (
    playlist_id INTEGER NOT NULL REFERENCES playlists (id) ON DELETE CASCADE,
    track_id    INTEGER NOT NULL REFERENCES tracks (id)    ON DELETE CASCADE,
    position    INTEGER NOT NULL,
    added_at    INTEGER NOT NULL DEFAULT 0,
    UNIQUE (playlist_id, track_id)
);

CREATE TABLE IF NOT EXISTS favorites (
    track_id INTEGER PRIMARY KEY REFERENCES tracks (id) ON DELETE CASCADE,
    added_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS history (
    id        INTEGER PRIMARY KEY,
    track_id  INTEGER NOT NULL REFERENCES tracks (id) ON DELETE CASCADE,
    played_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS scans (
    id            INTEGER PRIMARY KEY,
    root          TEXT    NOT NULL,
    started_at    INTEGER NOT NULL,
    finished_at   INTEGER,
    files_seen    INTEGER NOT NULL DEFAULT 0,
    files_indexed INTEGER NOT NULL DEFAULT 0,
    errors        INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS kv (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS tracks_fts USING fts5 (
    title,
    artist,
    album,
    content = 'tracks',
    content_rowid = 'id',
    tokenize = 'unicode61'
);

CREATE TRIGGER IF NOT EXISTS tracks_ai AFTER INSERT ON tracks BEGIN
    INSERT INTO tracks_fts (rowid, title, artist, album)
    VALUES (new.id, new.title, new.artist, new.album);
END;

CREATE TRIGGER IF NOT EXISTS tracks_ad AFTER DELETE ON tracks BEGIN
    INSERT INTO tracks_fts (tracks_fts, rowid, title, artist, album)
    VALUES ('delete', old.id, old.title, old.artist, old.album);
END;

CREATE TRIGGER IF NOT EXISTS tracks_au AFTER UPDATE ON tracks BEGIN
    INSERT INTO tracks_fts (tracks_fts, rowid, title, artist, album)
    VALUES ('delete', old.id, old.title, old.artist, old.album);
    INSERT INTO tracks_fts (rowid, title, artist, album)
    VALUES (new.id, new.title, new.artist, new.album);
END;
";

/// Version 2: the indexes the browse and history screens depend on.
const V2: &str = "
CREATE INDEX IF NOT EXISTS idx_tracks_album   ON tracks (album COLLATE NOCASE, artist COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_tracks_artist  ON tracks (artist COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS idx_tracks_added   ON tracks (added_at DESC);
CREATE INDEX IF NOT EXISTS idx_tracks_plays   ON tracks (play_count DESC);
CREATE INDEX IF NOT EXISTS idx_history_track  ON history (track_id);
CREATE INDEX IF NOT EXISTS idx_history_played ON history (played_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_items_position ON playlist_items (playlist_id, position);
CREATE INDEX IF NOT EXISTS idx_favorites_at   ON favorites (added_at DESC);
";

/// Version 3: the CJK bigram index.
///
/// SQLite's `unicode61` tokenizer keeps a whole run of Han characters as one
/// token, so `"杰伦"` can never match 「周杰伦」 in [V1]'s `tracks_fts`. This table
/// stores every title/artist/album pre-segmented into overlapping CJK bigrams
/// (`周杰 杰伦`), which `tracks_fts`'s tokenizer then sees as separate tokens.
/// It is a plain (contentless-free) FTS5 table maintained in Rust on upsert and
/// by the trigger below on delete; `kv['cjk-index']` records whether the rows
/// have been backfilled, so an upgrade is a one-off, idempotent rebuild.
const V3: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS tracks_cjk USING fts5 (
    title,
    artist,
    album,
    tokenize = 'unicode61'
);

CREATE TRIGGER IF NOT EXISTS tracks_cjk_ad AFTER DELETE ON tracks BEGIN
    DELETE FROM tracks_cjk WHERE rowid = old.id;
END;

INSERT INTO kv (key, value) VALUES ('cjk-index', '0')
    ON CONFLICT (key) DO NOTHING;
";

/// Version 4: album browse rows keyed by the album artist credit.
///
/// `albums` used to store `tracks.artist`, splitting one album into a row per
/// track artist (compilations / feat. credits). It now matches the 专辑 tab's
/// grouping: `album_artist` when tagged, else `artist`. Existing rows are
/// rebuilt here because incremental scans skip unchanged files.
const V4: &str = "
DELETE FROM albums;
INSERT INTO albums (name, artist, year, cover_path)
SELECT t.album,
       COALESCE(NULLIF(t.album_artist, ''), t.artist) AS album_credit,
       MIN(t.year),
       MAX(t.cover_path)
FROM tracks t
WHERE t.album <> ''
GROUP BY t.album, album_credit;
";

/// Version 5: embedded-lyrics cache for `library.indexEmbeddedLyrics`.
///
/// One row per indexed local track (an empty `text` means "indexed, no USLT /
/// UNSYNCEDLYRICS tag"). Keeping the cache out of `tracks` leaves the row
/// mapping and FTS triggers untouched; `ON DELETE CASCADE` drops it with the
/// track.
const V5: &str = "
CREATE TABLE IF NOT EXISTS track_lyrics (
    track_id   INTEGER PRIMARY KEY REFERENCES tracks (id) ON DELETE CASCADE,
    text       TEXT    NOT NULL DEFAULT '',
    updated_at INTEGER NOT NULL DEFAULT 0
);
";

/// Version 6: CUE virtual tracks (v0.3.0 M3-06).
///
/// `tracks.path` stays the unique library key; a virtual track stores the
/// synthetic key `<image>#cue=<nn>` there and keeps the real audio image in
/// `audio_path` plus its (`segment_start_ms`, `segment_end_ms`) playback window.
/// Whole-file rows keep `audio_path` / `cue_path` NULL and both offsets 0/NULL.
const V6: &str = "
ALTER TABLE tracks ADD COLUMN audio_path TEXT;
ALTER TABLE tracks ADD COLUMN cue_path TEXT;
ALTER TABLE tracks ADD COLUMN segment_start_ms INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tracks ADD COLUMN segment_end_ms INTEGER;
";

/// Version 7: account-shared listening ledger (v0.6.0 M6-03).
///
/// Snapshots title/artist/album text and intentionally has no foreign keys to
/// `tracks` or `history`, so capping history or pruning local tracks never
/// erases listening statistics.
const V7: &str = "
CREATE TABLE IF NOT EXISTS listening_daily (
    day       TEXT    NOT NULL,
    track_key TEXT    NOT NULL,
    title     TEXT    NOT NULL,
    artist    TEXT    NOT NULL,
    album     TEXT    NOT NULL,
    played_ms INTEGER NOT NULL DEFAULT 0,
    plays     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, track_key)
);
CREATE INDEX IF NOT EXISTS idx_listening_daily_day ON listening_daily (day);

CREATE TABLE IF NOT EXISTS listening_hours (
    day       TEXT    NOT NULL,
    hour      INTEGER NOT NULL,
    played_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, hour)
);
CREATE INDEX IF NOT EXISTS idx_listening_hours_day ON listening_hours (day);
";

/// Version 8: CUE virtual-track leading pregap silence (PART-03, v0.7.0).
///
/// Holds the pre-gap milliseconds preceding INDEX 01 (`segment_start_ms`) that
/// belong to this virtual track. Old v7 rows default to 0 and are backfilled
/// on the next scan of the CUE sheet.
const V8: &str = "
ALTER TABLE tracks ADD COLUMN segment_pregap_ms INTEGER NOT NULL DEFAULT 0;
";

/// All migrations, in order. Index `i` upgrades version `i` to `i + 1`.
const MIGRATIONS: &[&str] = &[V1, V2, V3, V4, V5, V6, V7, V8];

/// Open (creating if needed) the database at `path` and bring it up to date.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path).map_err(db)?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Open an in-memory database with the same pragmas (tests, `--selftest`).
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory().map_err(db)?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Apply the connection pragmas every handle must share.
pub fn configure(conn: &Connection) -> Result<()> {
    // Set the busy timeout before the journal-mode pragma: a scan runs on its
    // own connection while the worker keeps the first one busy, and opening a
    // second handle during a write burst must wait rather than fail at once.
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(db)?;
    // `journal_mode` returns a row, so it cannot go through `execute`.
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .map_err(db)?;
    if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
        tracing::warn!(mode = %mode, "sqlite journal mode is not WAL");
    }
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
        .map_err(db)?;
    Ok(())
}

/// Current `user_version`.
pub fn version(conn: &Connection) -> Result<u32> {
    let v: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db)?;
    Ok(u32::try_from(v).unwrap_or(0))
}

/// Run every pending migration. Calling this on an up-to-date database is a no-op.
pub fn migrate(conn: &Connection) -> Result<u32> {
    let mut current = version(conn)?;
    while (current as usize) < MIGRATIONS.len() {
        let target = current + 1;
        let sql = MIGRATIONS[current as usize];
        let tx = conn.unchecked_transaction().map_err(db)?;
        tx.execute_batch(sql).map_err(db)?;
        tx.execute_batch(&format!("PRAGMA user_version = {target};"))
            .map_err(db)?;
        tx.commit().map_err(db)?;
        tracing::info!(version = target, "applied library migration");
        current = target;
    }
    Ok(current)
}

/// Wrap a rusqlite error as the crate-wide database error.
pub(crate) fn db(err: rusqlite::Error) -> MError {
    MError::Db(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_names(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .expect("prepare");
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .expect("query");
        rows.filter_map(|r| r.ok()).collect()
    }

    #[test]
    fn creates_every_documented_table() {
        let conn = open_in_memory().expect("open");
        assert_eq!(version(&conn).expect("version"), SCHEMA_VERSION);
        let tables = table_names(&conn);
        for expected in [
            "albums",
            "artists",
            "favorites",
            "history",
            "kv",
            "listening_daily",
            "listening_hours",
            "playlist_items",
            "playlists",
            "scans",
            "tracks",
            "track_lyrics",
        ] {
            assert!(tables.iter().any(|t| t == expected), "missing {expected}");
        }
        let fts: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'tracks_fts'",
                [],
                |row| row.get(0),
            )
            .expect("fts count");
        assert_eq!(fts, 1, "tracks_fts must exist");
    }

    #[test]
    fn upgrades_a_v4_database_to_the_lyrics_cache() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(V1).expect("v1");
        conn.execute_batch(V2).expect("v2");
        conn.execute_batch(V3).expect("v3");
        conn.execute_batch(V4).expect("v4");
        conn.execute_batch("PRAGMA user_version = 4;")
            .expect("stamp");
        assert_eq!(migrate(&conn).expect("migrate"), SCHEMA_VERSION);
        let exists: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'track_lyrics'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(exists, 1);
        // Cascade: deleting the track drops its cached lyrics.
        conn.execute_batch(
            "INSERT INTO tracks (id, path, title) VALUES (1, '/x/a.mp3', 'a');
             INSERT INTO track_lyrics (track_id, text) VALUES (1, 'la');
             DELETE FROM tracks WHERE id = 1;",
        )
        .expect("cascade");
        let left: i64 = conn
            .query_row("SELECT count(*) FROM track_lyrics", [], |row| row.get(0))
            .expect("left");
        assert_eq!(left, 0);
    }

    #[test]
    fn migrates_v7_to_v8_adding_segment_pregap_column() {
        let conn = Connection::open_in_memory().expect("open");
        for sql in [V1, V2, V3, V4, V5, V6, V7] {
            conn.execute_batch(sql).expect("apply migration");
        }
        conn.execute_batch("PRAGMA user_version = 7;")
            .expect("stamp v7");
        conn.execute_batch("INSERT INTO tracks (id, path, segment_start_ms, segment_end_ms) VALUES (1, '/x#cue=02', 1000, 2000);")
            .expect("insert v7 row");
        assert_eq!(migrate(&conn).expect("migrate to v8"), 8);
        let pregap: i64 = conn
            .query_row(
                "SELECT segment_pregap_ms FROM tracks WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .expect("read pregap column");
        assert_eq!(pregap, 0);
    }

    #[test]
    fn migration_is_idempotent() {
        let conn = open_in_memory().expect("open");
        let first = version(&conn).expect("version");
        // Re-running every migration must leave the version alone.
        assert_eq!(migrate(&conn).expect("migrate"), first);
        assert_eq!(version(&conn).expect("version"), first);
        // And a fresh handle on the same schema must also be a no-op.
        migrate(&conn).expect("migrate again");
        assert_eq!(
            table_names(&conn)
                .iter()
                .filter(|t| t.as_str() == "tracks")
                .count(),
            1
        );
    }

    #[test]
    fn foreign_keys_are_enforced() {
        let conn = open_in_memory().expect("open");
        let err = conn
            .execute(
                "INSERT INTO playlist_items (playlist_id, track_id, position) VALUES (7, 7, 0)",
                [],
            )
            .expect_err("dangling reference must be rejected");
        assert!(err.to_string().contains("FOREIGN KEY"), "got: {err}");
    }

    #[test]
    fn wal_is_active_on_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = open(&dir.path().join("library.db")).expect("open");
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal mode");
        assert!(mode.eq_ignore_ascii_case("wal"), "mode = {mode}");
    }

    #[test]
    fn upgrades_an_old_database() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(V1).expect("v1");
        conn.execute_batch("PRAGMA user_version = 1;")
            .expect("stamp");
        assert_eq!(version(&conn).expect("version"), 1);
        assert_eq!(migrate(&conn).expect("migrate"), SCHEMA_VERSION);
        let idx: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name LIKE 'idx_%'",
                [],
                |row| row.get(0),
            )
            .expect("index count");
        assert!(idx >= 6, "expected the v2 indexes, got {idx}");
    }

    #[test]
    fn upgrades_a_v2_database_to_the_cjk_index() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(V1).expect("v1");
        conn.execute_batch(V2).expect("v2");
        conn.execute_batch("PRAGMA user_version = 2;")
            .expect("stamp");
        assert_eq!(migrate(&conn).expect("migrate"), SCHEMA_VERSION);
        let names: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master WHERE name LIKE 'tracks_cjk%'")
                .expect("prepare");
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .expect("query");
            rows.filter_map(|row| row.ok()).collect()
        };
        assert!(names.iter().any(|name| name == "tracks_cjk"), "{names:?}");
        assert!(
            names.iter().any(|name| name == "tracks_cjk_ad"),
            "{names:?}"
        );
        // The marker starts at "0" so the first open rebuilds it.
        assert_eq!(
            conn.query_row("SELECT value FROM kv WHERE key = 'cjk-index'", [], |row| {
                row.get::<_, String>(0)
            })
            .expect("marker"),
            "0"
        );
        // Re-running the migration is a no-op and keeps the marker.
        assert_eq!(migrate(&conn).expect("migrate again"), SCHEMA_VERSION);
    }

    #[test]
    fn upgrades_v6_to_listening_ledger_without_track_foreign_keys() {
        let conn = Connection::open_in_memory().expect("open");
        for sql in [V1, V2, V3, V4, V5, V6] {
            conn.execute_batch(sql).expect("apply legacy migration");
        }
        conn.execute_batch("PRAGMA user_version = 6;")
            .expect("stamp v6");
        assert_eq!(migrate(&conn).expect("migrate"), SCHEMA_VERSION);
        assert!(version(&conn).expect("version") >= 7);
        // Ledger rows survive track deletion and foreign key checks pass.
        conn.execute_batch(
            "INSERT INTO tracks (id, path, title) VALUES (42, '/a.mp3', 'A');
             INSERT INTO listening_daily (day, track_key, title, artist, album, played_ms) \
             VALUES ('2026-12-26', 'k', 'T', '', '', 1000);
             DELETE FROM tracks WHERE id = 42;",
        )
        .expect("ledger independent of tracks");
        let kept: i64 = conn
            .query_row("SELECT count(*) FROM listening_daily", [], |r| r.get(0))
            .expect("count");
        assert_eq!(kept, 1);
    }
}
