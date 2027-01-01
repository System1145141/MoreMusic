//! The library database: tracks, albums, artists, search and scan orchestration.

use std::path::{Path, PathBuf};

use mm_core::{AppPaths, Config, LibrarySettings, MError, Result, Track, TrackId};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::query::{
    AlbumEntry, ArtistEntry, LibraryStats, ScanRecord, StoredStat, TrackQuery, build_filter,
    escape_like, fts_query, map_track, order_clause,
};
use crate::schema::{self, TRACK_COLUMNS};
use crate::time;
use crate::{backup, cjk, scanner};

/// Maximum number of play-history rows kept; older plays are trimmed.
pub const HISTORY_CAP: usize = 1000;

/// What [Library::prune_missing] removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Paths whose existence could not be determined. Their rows were retained.
    pub errors: Vec<scanner::ScanError>,
    /// Rows deleted because their file is gone.
    pub removed: u64,
    /// `albums` rows deleted because no track references them any more.
    pub albums: u64,
    /// `artists` rows deleted because no track references them any more.
    pub artists: u64,
}

impl PruneReport {
    /// True when nothing changed.
    pub fn is_empty(&self) -> bool {
        self.removed == 0 && self.albums == 0 && self.artists == 0
    }

    /// One-line summary for the status bar.
    pub fn summary(&self) -> String {
        let mut summary = format!(
            "清理完成：移除 {} 首、{} 张专辑、{} 位艺人",
            self.removed, self.albums, self.artists
        );
        if !self.errors.is_empty() {
            summary.push_str(&format!(
                "（无法访问 {} 个路径，已保留）",
                self.errors.len()
            ));
        }
        summary
    }
}

/// What [Library::apply_changes] did for one batch of watched paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncrementalReport {
    /// Files indexed or re-indexed.
    pub indexed: u64,
    /// Files removed from the library.
    pub removed: u64,
    /// Paths that vanished before they could be read, or are not audio.
    pub skipped: u64,
    /// Per-path failures.
    pub errors: Vec<scanner::ScanError>,
    /// Non-fatal per-path warnings (for example legacy-encoded CUE sheets).
    pub warnings: Vec<scanner::ScanError>,
}

impl IncrementalReport {
    /// True when nothing failed.
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Handle to `library.db`.
///
/// All methods are synchronous and take `&self` unless they mutate; `mm-app` owns the
/// handle on its library thread and hands the UI read-only snapshots.
pub struct Library {
    /// Open connection, one per handle.
    pub(crate) conn: Connection,
    /// Where the database and cover cache live.
    paths: AppPaths,
    /// Scanner settings, applied by [Library::scan].
    settings: LibrarySettings,
}

impl Library {
    /// Open (creating and migrating if needed) the database under `paths`.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure()?;
        let conn = schema::open(&paths.db_file())?;
        // One-off, idempotent backfill of the CJK bigram index (schema v3).
        cjk::ensure_index(&conn)?;
        Ok(Self {
            conn,
            paths: paths.clone(),
            settings: LibrarySettings::default(),
        })
    }

    /// Open a throw-away in-memory library (tests, `--selftest`).
    pub fn open_in_memory(paths: AppPaths) -> Result<Self> {
        let conn = schema::open_in_memory()?;
        cjk::ensure_index(&conn)?;
        Ok(Self {
            conn,
            paths,
            settings: LibrarySettings::default(),
        })
    }

    /// Paths this handle was opened with.
    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    /// Scanner settings currently in effect.
    pub fn settings(&self) -> &LibrarySettings {
        &self.settings
    }

    /// Install a new settings snapshot (roots, extensions, filters...).
    pub fn set_settings(&mut self, settings: LibrarySettings) {
        self.settings = settings;
    }

    /// Schema version of the open database.
    pub fn schema_version(&self) -> Result<u32> {
        schema::version(&self.conn)
    }

    /// Borrow the connection (crate-internal: scanner, backup, watcher).
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Mutably borrow the connection for multi-statement work.
    pub(crate) fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    // ---------------------------------------------------------------- tracks

    /// Insert or update a local track, keyed by its absolute path.
    ///
    /// User-owned columns (rating, play count, date added) are preserved on update;
    /// `track.id`, `track.added_at`, `track.rating` and `track.play_count` are filled
    /// in from the database afterwards.
    pub fn upsert_track(&mut self, track: &mut Track) -> Result<TrackId> {
        let now = time::now_ms();
        let tx = self.conn.transaction().map_err(schema::db)?;
        let id = upsert_conn(&tx, track, now)?;
        tx.commit().map_err(schema::db)?;
        Ok(id)
    }

    /// Fetch one track by id.
    pub fn get_track(&self, id: TrackId) -> Result<Option<Track>> {
        let sql = format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.id = ?1");
        self.conn
            .query_row(&sql, params![id.0], map_track)
            .optional()
            .map_err(schema::db)
    }

    /// Fetch one track by its file path.
    pub fn track_by_path(&self, path: &Path) -> Result<Option<Track>> {
        let key = path.to_string_lossy();
        let sql = format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.path = ?1");
        self.conn
            .query_row(&sql, params![key.as_ref()], map_track)
            .optional()
            .map_err(schema::db)
    }

    /// Remove a track (playlist entries, favorite and history rows cascade).
    ///
    /// Also drops the album/artist browse rows this was the last track for, so
    /// deleting the only song of an album does not leave an empty album behind.
    pub fn delete_track(&mut self, id: TrackId) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM tracks WHERE id = ?1", params![id.0])
            .map_err(schema::db)?;
        if n > 0 {
            prune_orphans_conn(&self.conn)?;
        }
        Ok(n > 0)
    }

    /// Remove every local track row whose format this build cannot decode from
    /// the library index. Files on disk are never touched.
    pub fn remove_unsupported_from_index(&mut self) -> Result<u64> {
        let tracks = self.tracks(&TrackQuery::new())?;
        let mut removed = 0u64;
        for track in tracks {
            if mm_core::formats::track_is_unsupported_format(&track)
                && self.delete_track(track.id)?
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Run a structured query.
    pub fn tracks(&self, q: &TrackQuery) -> Result<Vec<Track>> {
        let filter = build_filter(q);
        let mut sql = format!("SELECT {TRACK_COLUMNS}");
        sql.push_str(&filter.from);
        sql.push_str(&filter.where_clause());
        sql.push_str(&order_clause(q.sort, q.descending));
        sql.push_str(" LIMIT ? OFFSET ?");
        let mut args = filter.args;
        args.push(rusqlite::types::Value::Integer(
            q.limit.map_or(-1, |l| l as i64),
        ));
        args.push(rusqlite::types::Value::Integer(q.offset as i64));
        let mut stmt = self.conn.prepare(&sql).map_err(schema::db)?;
        let rows = stmt
            .query_map(params_from_iter(args.iter()), map_track)
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// Number of rows a query would return (ignoring `limit`/`offset`).
    pub fn count_matching(&self, q: &TrackQuery) -> Result<u64> {
        let filter = build_filter(q);
        let mut sql = String::from("SELECT count(*)");
        sql.push_str(&filter.from);
        sql.push_str(&filter.where_clause());
        let count: i64 = self
            .conn
            .query_row(&sql, params_from_iter(filter.args.iter()), |row| row.get(0))
            .map_err(schema::db)?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Total number of indexed tracks.
    pub fn count_tracks(&self) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row("SELECT count(*) FROM tracks", [], |row| row.get(0))
            .map_err(schema::db)?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Full-text search over title/artist/album.
    ///
    /// Three stages, first non-empty one wins:
    ///
    /// 1. the CJK bigram index ([crate::cjk]), which makes two-character Chinese
    ///    queries work (`"杰伦"` finds 「周杰伦」);
    /// 2. the `unicode61` FTS5 index, best for Latin text;
    /// 3. a ranked `LIKE` scan, the safety net for single CJK characters and for
    ///    databases written by an older build.
    pub fn search(&self, text: &str, limit: usize) -> Result<Vec<Track>> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let (_, _, singles) = cjk::split_query_with_singles(text);
        if let Some(rows) = self.search_cjk(text, limit)? {
            if !singles.is_empty() {
                // A single-character CJK term cannot be matched by the bigram
                // index or by FTS prefix queries; the term-aware LIKE search is
                // authoritative even when it finds nothing.
                return Ok(rows);
            }
            if !rows.is_empty() {
                return Ok(rows);
            }
        } else if !singles.is_empty() {
            return self.search_like(text, limit);
        }
        if let Some(fts) = fts_query(text) {
            let sql = format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t \
                 JOIN tracks_fts ON tracks_fts.rowid = t.id \
                 WHERE tracks_fts MATCH ?1 ORDER BY bm25(tracks_fts), t.id LIMIT ?2"
            );
            match self.conn.prepare(&sql) {
                Ok(mut stmt) => {
                    let rows = stmt
                        .query_map(params![fts, limit as i64], map_track)
                        .map_err(schema::db)?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(row.map_err(schema::db)?);
                    }
                    if !out.is_empty() {
                        return Ok(out);
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "fts5 search unavailable, using LIKE");
                }
            }
        }
        self.search_like(text, limit)
    }

    /// Alias of [Library::search], named after what the UI asks for.
    pub fn search_tracks(&self, text: &str, limit: usize) -> Result<Vec<Track>> {
        self.search(text, limit)
    }

    /// CJK / term stage of [Library::search].
    ///
    /// Returns `None` when the query has no CJK bigram and no single CJK term
    /// (pure ASCII, left to FTS/LIKE). Bigrams are matched through `tracks_cjk`;
    /// each ASCII term and each single-character CJK term is an independent
    /// required `LIKE` substring so "jay 天" and "sunny day 晴天" both narrow.
    fn search_cjk(&self, text: &str, limit: usize) -> Result<Option<Vec<Track>>> {
        let (grams, latin, singles) = cjk::split_query_with_singles(text);
        if grams.is_empty() && singles.is_empty() {
            return Ok(None);
        }
        let mut sql = format!("SELECT {TRACK_COLUMNS} FROM tracks t");
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let mut relevance = "t.title COLLATE NOCASE, t.id";
        if let Some(expr) = cjk::match_expression(&grams) {
            sql.push_str(" JOIN tracks_cjk ON tracks_cjk.rowid = t.id WHERE tracks_cjk MATCH ?1");
            args.push(rusqlite::types::Value::Text(expr));
            relevance = "bm25(tracks_cjk, 8.0, 4.0, 1.0), t.id";
        } else {
            sql.push_str(" WHERE 1=1");
        }
        for term in latin.iter().chain(singles.iter()) {
            let marker = args.len() + 1;
            sql.push_str(&format!(
                " AND (t.title LIKE ?{marker} ESCAPE '\\' OR t.artist LIKE ?{marker} ESCAPE '\\' \
                   OR t.album LIKE ?{marker} ESCAPE '\\' OR t.album_artist LIKE ?{marker} ESCAPE '\\')"
            ));
            args.push(rusqlite::types::Value::Text(format!(
                "%{}%",
                escape_like(term)
            )));
        }
        let limit_marker = args.len() + 1;
        sql.push_str(&format!(" ORDER BY {relevance} LIMIT ?{limit_marker}"));
        args.push(rusqlite::types::Value::Integer(
            i64::try_from(limit).unwrap_or(i64::MAX),
        ));
        let mut stmt = match self.conn.prepare(&sql) {
            Ok(stmt) => stmt,
            Err(err) => {
                tracing::warn!(error = %err, "cjk index unavailable, using LIKE");
                return Ok(None);
            }
        };
        let rows = match stmt.query_map(params_from_iter(args.iter()), map_track) {
            Ok(rows) => rows,
            Err(err) => {
                tracing::warn!(error = %err, "cjk search failed, using LIKE");
                return Ok(None);
            }
        };
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(Some(out))
    }

    /// Final stage of [Library::search]: a `LIKE` scan ordered by relevance.
    fn search_like(&self, text: &str, limit: usize) -> Result<Vec<Track>> {
        let escaped = escape_like(text);
        let like = format!("%{escaped}%");
        let prefix = format!("{escaped}%");
        let sql = format!(
            "SELECT {TRACK_COLUMNS} FROM tracks t \
             WHERE (t.title LIKE ?1 ESCAPE '\\' OR t.artist LIKE ?1 ESCAPE '\\' \
                    OR t.album LIKE ?1 ESCAPE '\\' OR t.album_artist LIKE ?1 ESCAPE '\\') \
             ORDER BY CASE \
                 WHEN t.title = ?2 COLLATE NOCASE THEN 0 \
                 WHEN t.title LIKE ?3 ESCAPE '\\' THEN 1 \
                 WHEN t.title LIKE ?1 ESCAPE '\\' THEN 2 \
                 WHEN t.artist LIKE ?1 ESCAPE '\\' THEN 3 \
                 WHEN t.album LIKE ?1 ESCAPE '\\' THEN 4 ELSE 5 END, \
               t.title COLLATE NOCASE, t.id LIMIT ?4"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(schema::db)?;
        let rows = stmt
            .query_map(
                params![like, text, prefix, i64::try_from(limit).unwrap_or(i64::MAX)],
                map_track,
            )
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    // ------------------------------------------------------- albums/artists

    /// Every album, with track counts, ordered by artist then name.
    pub fn albums(&self) -> Result<Vec<AlbumEntry>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT al.id, al.name, al.artist, al.year, al.cover_path, \
                        count(t.id), COALESCE(sum(t.duration_ms), 0) \
                 FROM albums al LEFT JOIN tracks t \
                      ON t.album = al.name \
                     AND COALESCE(NULLIF(t.album_artist, ''), t.artist) = al.artist \
                 GROUP BY al.id ORDER BY al.artist COLLATE NOCASE, al.name COLLATE NOCASE",
            )
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(AlbumEntry {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    artist: row.get(2)?,
                    year: row
                        .get::<_, Option<i64>>(3)?
                        .and_then(|v| i32::try_from(v).ok()),
                    cover: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                    track_count: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
                    duration_ms: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
                })
            })
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// Tracks of one album row, in disc/track order.
    pub fn album_tracks(&self, album_id: i64) -> Result<Vec<Track>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t \
                 JOIN albums al ON t.album = al.name \
                      AND COALESCE(NULLIF(t.album_artist, ''), t.artist) = al.artist \
                 WHERE al.id = ?1 \
                 ORDER BY t.disc_no, t.track_no, t.title COLLATE NOCASE, t.id"
            ))
            .map_err(schema::db)?;
        let rows = stmt
            .query_map(params![album_id], map_track)
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// Every artist with track and album counts.
    ///
    /// A track belongs to its `artist` and to its `album_artist` (the browse
    /// table registers both, and [`crate::query::TrackQuery::artist`] matches
    /// either), so the counts have to do the same or an album artist shows up
    /// with zero tracks.
    pub fn artists(&self) -> Result<Vec<ArtistEntry>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT ar.id, ar.name, \
                        (SELECT count(*) FROM tracks t WHERE t.artist = ar.name OR t.album_artist = ar.name), \
                        (SELECT count(DISTINCT t.album) FROM tracks t WHERE (t.artist = ar.name OR t.album_artist = ar.name) AND t.album <> '') \
                 FROM artists ar ORDER BY ar.name COLLATE NOCASE",
            )
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ArtistEntry {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    track_count: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                    album_count: u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                })
            })
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// Tracks credited to one artist row (`artist` or `album_artist`, the same
    /// pair `artists()` counts and [`crate::query::TrackQuery::artist`] filters).
    pub fn artist_tracks(&self, artist_id: i64) -> Result<Vec<Track>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t \
                 JOIN artists ar ON t.artist = ar.name OR t.album_artist = ar.name \
                 WHERE ar.id = ?1 \
                 ORDER BY t.album COLLATE NOCASE, t.disc_no, t.track_no, t.id"
            ))
            .map_err(schema::db)?;
        let rows = stmt
            .query_map(params![artist_id], map_track)
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- stats

    /// Counters for the home screen.
    pub fn stats(&self) -> Result<LibraryStats> {
        let mut stats = LibraryStats {
            tracks: self.count_tracks()?,
            ..LibraryStats::default()
        };
        let (artists, albums, playlists, favorites, history) = (
            count_of(&self.conn, "artists")?,
            count_of(&self.conn, "albums")?,
            count_of(&self.conn, "playlists")?,
            count_of(&self.conn, "favorites")?,
            count_of(&self.conn, "history")?,
        );
        stats.artists = artists;
        stats.albums = albums;
        stats.playlists = playlists;
        stats.favorites = favorites;
        stats.history = history;
        if let Ok((duration, size)) = self.conn.query_row(
            "SELECT COALESCE(sum(duration_ms), 0), COALESCE(sum(file_size), 0) FROM tracks",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        ) {
            stats.total_duration_ms = u64::try_from(duration).unwrap_or(0);
            stats.total_size_bytes = u64::try_from(size).unwrap_or(0);
        }
        stats.last_scan = self
            .conn
            .query_row(
                "SELECT id, root, started_at, finished_at, files_seen, files_indexed, errors \
                 FROM scans ORDER BY id DESC LIMIT 1",
                [],
                |row| {
                    Ok(ScanRecord {
                        id: row.get(0)?,
                        root: PathBuf::from(row.get::<_, String>(1)?),
                        started_at: row.get(2)?,
                        finished_at: row.get(3)?,
                        files_seen: u64::try_from(row.get::<_, i64>(4)?).unwrap_or(0),
                        files_indexed: u64::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
                        errors: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
                    })
                },
            )
            .optional()
            .map_err(schema::db)?;
        Ok(stats)
    }

    // ------------------------------------------------------------------- kv

    /// Read a small key/value pair (schema markers, UI preferences).
    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |row| {
                row.get(0)
            })
            .optional()
            .map_err(schema::db)
    }

    /// Write a small key/value pair.
    pub fn kv_set(&mut self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO kv (key, value) VALUES (?1, ?2) \
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(schema::db)?;
        Ok(())
    }

    /// Remove a key.
    pub fn kv_delete(&mut self, key: &str) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM kv WHERE key = ?1", params![key])
            .map_err(schema::db)?;
        Ok(n > 0)
    }

    // --------------------------------------------------------- incremental

    /// Remove local tracks whose file no longer exists, but **only** inside
    /// `roots` (the configured roots when empty).
    ///
    /// Scoping by root is what makes this safe: a track that belongs to another
    /// library root — or to an unplugged drive — is never touched. Rows that are
    /// removed cascade into playlist items, favourites and history; `albums` and
    /// `artists` rows that nothing references any more are deleted afterwards.
    ///
    /// A root that does not exist on disk is skipped entirely, so a missing mount
    /// can never wipe a library. Returns what was removed.
    pub fn prune_missing(&mut self, roots: &[PathBuf]) -> Result<PruneReport> {
        let roots = self.resolved_roots(roots)?;
        prune_missing_conn(&self.conn, &roots, &[])
    }

    /// Delete `albums`/`artists` rows that no track references any more.
    ///
    /// Safe to call at any time: it only touches browse rows whose tracks are
    /// already gone.
    pub fn prune_orphans(&mut self) -> Result<PruneReport> {
        prune_orphans_conn(&self.conn)
    }

    /// Index one file that appeared or changed on disk (used by directory watch).
    ///
    /// Returns `None` when the path is not an audio file this library indexes or
    /// is shorter than `min_duration_secs`.
    pub fn ingest_path(&mut self, path: &Path) -> Result<Option<TrackId>> {
        let absolute = scanner::lexical_abs(path);
        let path = absolute.as_path();
        if self.settings.ignore_hidden && scanner::is_hidden_path(path, &self.settings.roots) {
            return Ok(None);
        }
        // A .cue sheet (added/changed) indexes its virtual tracks directly.
        if scanner::is_cue_file(path) {
            if !path.is_file() {
                return Ok(None);
            }
            return scanner::index_cue_file(self, path);
        }
        let extensions = scanner::normalised_extensions(&self.settings);
        if !scanner::has_supported_extension(path, &extensions) {
            return Ok(None);
        }
        if !path.is_file() {
            return Ok(None);
        }
        // A watched directory reports the same files a scan would see: dot
        // files (and the Windows hidden attribute) stay out when ignore_hidden
        // is on, otherwise a new `.hidden.mp3` appeared in the library even
        // though a scan never indexed it.
        // An image referenced by a sibling .cue is represented by that sheet:
        // refresh the sheet's virtual tracks and never create a standalone row.
        if let Some(cue) = scanner::cue_referencing_image(path) {
            return scanner::index_cue_file(self, &cue);
        }
        let covers_dir = self.paths.covers_dir();
        std::fs::create_dir_all(&covers_dir)?;
        let mut track = scanner::read_track(path, &covers_dir).map_err(MError::other)?;
        if self.settings.min_duration_secs > 0
            && track.duration_ms < u64::from(self.settings.min_duration_secs) * 1000
        {
            return Ok(None);
        }
        let id = self.upsert_track(&mut track)?;
        // Keep the embedded-lyrics cache in step for watched-path ingests too.
        if self.settings.index_embedded_lyrics {
            let text = crate::lyrics_index::extract_embedded_text(path);
            self.cache_embedded_lyrics(id, &text)?;
        } else {
            let _ = crate::lyrics_index::delete_lyrics_conn(&self.conn, id.0);
        }
        Ok(Some(id))
    }

    /// Forget one path if the library knows it; returns true when a row went away.
    pub fn remove_path(&mut self, path: &Path) -> Result<bool> {
        let key = path.to_string_lossy();
        // A removed audio image also removes its CUE virtual tracks, and a
        // removed .cue sheet removes every track that came from it.
        let n = self
            .conn
            .execute(
                "DELETE FROM tracks WHERE path = ?1 OR audio_path = ?1 OR cue_path = ?1",
                params![key.as_ref()],
            )
            .map_err(schema::db)?;
        Ok(n > 0)
    }

    /// Apply one debounced batch of filesystem changes.
    ///
    /// This is the missing link between [crate::watcher] and the database: added
    /// and modified files are indexed, removed files are deleted, and orphaned
    /// album/artist rows are cleaned up once at the end. Per-file failures are
    /// collected instead of aborting the batch, exactly like a scan.
    pub fn apply_changes(
        &mut self,
        changes: &crate::watcher::ChangeSet,
    ) -> Result<IncrementalReport> {
        let mut report = IncrementalReport::default();
        for event in changes.events() {
            let path = scanner::lexical_abs(event.path());
            // The batch may include a delete followed by a recreate. Probe once,
            // distinguishing a confirmed removal from a transient I/O error.
            match path.metadata() {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    let removed = remove_under(&self.conn, &path)?;
                    let linked = self.remove_path(&path)?;
                    report.removed += removed as u64 + u64::from(linked);
                    if removed == 0 && !linked {
                        report.skipped += 1;
                    }
                }
                Err(err) => report.errors.push(scanner::ScanError {
                    path,
                    message: err.to_string(),
                }),
                Ok(meta) if meta.is_dir() => {
                    match self.scan(std::slice::from_ref(&path), &|_| {}) {
                        Ok(scan) => {
                            report.indexed += scan.indexed;
                            report.removed += scan.removed;
                            report.skipped += scan.skipped;
                            report.errors.extend(scan.errors);
                            report.warnings.extend(scan.warnings);
                        }
                        Err(err) => report.errors.push(scanner::ScanError {
                            path,
                            message: err.to_string(),
                        }),
                    }
                }
                Ok(_) => match self.ingest_path(&path) {
                    Ok(Some(_)) => report.indexed += 1,
                    Ok(None) => report.skipped += 1,
                    Err(err) => report.errors.push(scanner::ScanError {
                        path,
                        message: err.to_string(),
                    }),
                },
            }
        }
        if report.removed > 0 {
            self.prune_orphans()?;
        }
        Ok(report)
    }

    /// Roots to act on: the argument when non-empty, else the configured ones.
    fn resolved_roots(&self, roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let roots: Vec<PathBuf> = if roots.is_empty() {
            self.settings.roots.clone()
        } else {
            roots.to_vec()
        };
        let existing: Vec<PathBuf> = roots
            .iter()
            .map(|root| scanner::lexical_abs(root))
            .filter(|root| root.exists())
            .collect();
        if existing.is_empty() {
            return Err(MError::Other(
                "没有可用的库根目录，已跳过清理（避免误删）".to_string(),
            ));
        }
        Ok(existing)
    }

    // --------------------------------------------------------- scan/backup

    /// Index `roots` (or the configured roots when empty), reporting progress.
    pub fn scan(
        &mut self,
        roots: &[PathBuf],
        progress: &dyn Fn(scanner::ScanProgress),
    ) -> Result<scanner::ScanReport> {
        let settings = self.settings.clone();
        scanner::scan(self, roots, &settings, progress)
    }

    /// Write a JSON backup (schema v2) into `dir` with default settings;
    /// returns the file that was written.
    pub fn backup_to(&self, dir: &Path) -> Result<PathBuf> {
        self.export_backup_with(dir, &Config::default())
    }

    /// Alias of [Library::backup_to], named from the user's point of view.
    ///
    /// Uses default settings; prefer [Library::export_backup_with] to include
    /// the live configuration.
    pub fn export_backup(&self, dir: &Path) -> Result<PathBuf> {
        self.export_backup_with(dir, &Config::default())
    }

    /// Write a schema v2 backup (user data + safe settings + library roots)
    /// into `dir`; returns the file that was written.
    pub fn export_backup_with(&self, dir: &Path, config: &Config) -> Result<PathBuf> {
        backup::backup_with(self, dir, config)
    }

    /// Merge a backup file back into this library.
    ///
    /// Merge semantics, not replace: playlists are created or extended, local
    /// playlist membership that the file does not mention is kept, play history
    /// is appended (duplicates skipped), ratings are applied only where the file
    /// has one. The whole import is one transaction, so a failure leaves the
    /// library untouched; tracks the file mentions but this library does not know
    /// are counted in [backup::RestoreReport::missing] and skipped.
    ///
    /// Only the database report is returned; use [Library::import_backup_with]
    /// to also receive the v2 settings and library roots.
    pub fn import_backup(&mut self, file: &Path) -> Result<backup::RestoreReport> {
        backup::restore(self, file)
    }

    /// Merge a backup file and return the database report plus any settings and
    /// library roots the document carries (v1 files yield neither).
    pub fn import_backup_with(&mut self, file: &Path) -> Result<backup::ImportOutcome> {
        backup::import(self, file)
    }

    /// Merge an already-parsed document (the UI can validate the file first).
    pub fn import_snapshot(&mut self, doc: &backup::Backup) -> Result<backup::RestoreReport> {
        backup::restore_document(self, doc)
    }

    /// Like [Library::import_snapshot], also returning settings/roots.
    pub fn import_snapshot_with(&mut self, doc: &backup::Backup) -> Result<backup::ImportOutcome> {
        backup::import_document(self, doc)
    }

    /// Read and validate a backup file without changing anything.
    pub fn preview_backup(&self, file: &Path) -> Result<backup::Backup> {
        backup::parse_file(file)
    }

    /// Kept for callers written against the old name; same as
    /// [Library::import_backup].
    pub fn restore_from(&mut self, file: &Path) -> Result<backup::RestoreReport> {
        backup::restore(self, file)
    }
}

/// Count the rows of a table (name is a crate constant, never user input).
pub(crate) fn count_of(conn: &Connection, table: &str) -> Result<u64> {
    let count: i64 = conn
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(schema::db)?;
    Ok(u64::try_from(count).unwrap_or(0))
}

/// Insert or update a track inside an existing transaction.
pub(crate) fn upsert_conn(conn: &Connection, track: &mut Track, now: i64) -> Result<TrackId> {
    upsert_conn_with_status(conn, track, now).map(|(id, _)| id)
}

/// Insert or update a track and indicate whether a new row was added.
pub(crate) fn upsert_conn_with_status(
    conn: &Connection,
    track: &mut Track,
    now: i64,
) -> Result<(TrackId, bool)> {
    let path = track.path.as_ref().ok_or_else(|| {
        MError::Unsupported("only local tracks can be stored in the library".to_string())
    })?;
    let key = path.to_string_lossy().to_string();
    let cover = track
        .cover
        .as_ref()
        .map(|c| c.to_string_lossy().to_string());
    let format = track.format.clone().map(|f| f.to_lowercase());

    let existing: Option<(i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT id, added_at, rating, play_count FROM tracks WHERE path = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(schema::db)?;

    if let Some((id, added_at, rating, play_count)) = existing {
        conn.execute(
            "UPDATE tracks SET title = ?2, artist = ?3, album_artist = ?4, album = ?5, \
                    duration_ms = ?6, track_no = ?7, disc_no = ?8, year = ?9, genre = ?10, \
                    sample_rate = ?11, channels = ?12, bitrate_kbps = ?13, format = ?14, \
                    cover_path = ?15, file_size = ?16, mtime_ns = ?17, \
                    updated_at = ?18, source = ?19, audio_path = ?20, cue_path = ?21, \
                    segment_start_ms = ?22, segment_end_ms = ?23, segment_pregap_ms = ?24 \
             WHERE id = ?1",
            params![
                id,
                track.title,
                track.artist,
                track.album_artist,
                track.album,
                track.duration_ms as i64,
                track.track_no.map(i64::from),
                track.disc_no.map(i64::from),
                track.year.map(i64::from),
                track.genre,
                track.sample_rate.map(i64::from),
                track.channels.map(i64::from),
                track.bitrate_kbps.map(i64::from),
                format,
                cover,
                file_size(track),
                mtime_ns(track),
                now,
                source_label(track),
                optional_path(track.audio_path.as_deref()),
                optional_path(track.cue_path.as_deref()),
                track.segment_start_ms as i64,
                track.segment_end_ms.map(|ms| ms as i64),
                track.segment_pregap_ms as i64,
            ],
        )
        .map_err(schema::db)?;
        track.id = TrackId(id);
        track.added_at = added_at;
        track.rating = u8::try_from(rating).unwrap_or(0).min(5);
        track.play_count = u32::try_from(play_count).unwrap_or(0);
        cjk::reindex_track(conn, id, &track.title, &track.artist, &track.album)?;
        link_album_artist(conn, track)?;
        return Ok((TrackId(id), false));
    }

    conn.execute(
        "INSERT INTO tracks (path, title, artist, album_artist, album, duration_ms, track_no, \
                disc_no, year, genre, sample_rate, channels, bitrate_kbps, format, cover_path, \
                file_size, mtime_ns, added_at, updated_at, play_count, rating, source, \
                audio_path, cue_path, segment_start_ms, segment_end_ms, segment_pregap_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
                ?18, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
        params![
            key,
            track.title,
            track.artist,
            track.album_artist,
            track.album,
            track.duration_ms as i64,
            track.track_no.map(i64::from),
            track.disc_no.map(i64::from),
            track.year.map(i64::from),
            track.genre,
            track.sample_rate.map(i64::from),
            track.channels.map(i64::from),
            track.bitrate_kbps.map(i64::from),
            format,
            cover,
            file_size(track),
            mtime_ns(track),
            now,
            track.play_count as i64,
            track.rating.min(5) as i64,
            source_label(track),
            optional_path(track.audio_path.as_deref()),
            optional_path(track.cue_path.as_deref()),
            track.segment_start_ms as i64,
            track.segment_end_ms.map(|ms| ms as i64),
            track.segment_pregap_ms as i64,
        ],
    )
    .map_err(schema::db)?;
    let id = conn.last_insert_rowid();
    track.id = TrackId(id);
    track.added_at = now;
    cjk::reindex_track(conn, id, &track.title, &track.artist, &track.album)?;
    link_album_artist(conn, track)?;
    Ok((TrackId(id), true))
}

/// Maintain the `albums` and `artists` browse tables for one track.
fn link_album_artist(conn: &Connection, track: &Track) -> Result<()> {
    if !track.album.trim().is_empty() {
        // The album's credit is its album_artist when tagged, else the track
        // artist — the same grouping the 专辑 tab and the V4 rebuild use.
        let credit = if track.album_artist.is_empty() {
            track.artist.as_str()
        } else {
            track.album_artist.as_str()
        };
        conn.execute(
            "INSERT INTO albums (name, artist, year, cover_path) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (name, artist) DO UPDATE SET \
                 year = COALESCE(albums.year, excluded.year), \
                 cover_path = COALESCE(excluded.cover_path, albums.cover_path)",
            params![
                track.album,
                credit,
                track.year.map(i64::from),
                track
                    .cover
                    .as_ref()
                    .map(|c| c.to_string_lossy().to_string()),
            ],
        )
        .map_err(schema::db)?;
        // Recompute the album's art from the tracks that currently belong to
        // it: new art replaces the old file and removing embedded art clears
        // both instead of leaving a stale cover_path forever.
        conn.execute(
            "UPDATE albums SET cover_path = ( \
                 SELECT t.cover_path FROM tracks t \
                 WHERE t.album = albums.name \
                   AND COALESCE(NULLIF(t.album_artist, ''), t.artist) = albums.artist \
                   AND t.cover_path IS NOT NULL \
                 ORDER BY t.id LIMIT 1) \
             WHERE name = ?1 AND artist = ?2",
            params![track.album, credit],
        )
        .map_err(schema::db)?;
    }
    for name in [track.artist.as_str(), track.album_artist.as_str()] {
        if !name.trim().is_empty() {
            conn.execute(
                "INSERT OR IGNORE INTO artists (name) VALUES (?1)",
                params![name],
            )
            .map_err(schema::db)?;
        }
    }
    Ok(())
}

/// `source` column value.
fn source_label(track: &Track) -> &'static str {
    match track.source {
        mm_core::SourceKind::Local => "local",
        mm_core::SourceKind::Remote => "remote",
    }
}

/// File size as stored in the database (filled by the scanner).
fn file_size(track: &Track) -> i64 {
    track
        .playback_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(0, |m| i64::try_from(m.len()).unwrap_or(0))
}

/// Modification time in nanoseconds as stored in the database.
fn mtime_ns(track: &Track) -> i64 {
    track
        .playback_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i64)
}

/// Optional path column as text.
fn optional_path(path: Option<&Path>) -> Option<String> {
    path.map(|p| p.to_string_lossy().to_string())
}

/// Stored `(file_size, mtime_ns)` for a path, used for incremental scans.
pub(crate) fn stored_stat(conn: &Connection, path: &str) -> Result<Option<StoredStat>> {
    conn.query_row(
        "SELECT file_size, mtime_ns FROM tracks WHERE path = ?1",
        params![path],
        |row| {
            Ok(StoredStat {
                file_size: row.get(0)?,
                mtime_ns: row.get(1)?,
            })
        },
    )
    .optional()
    .map_err(schema::db)
}

/// Remove local tracks under `roots` whose file is gone (scanner entry point).
///
/// Roots that do not exist are ignored, so an unmounted drive never empties the
/// library; when no root exists at all nothing is touched.
pub(crate) fn prune_missing_conn(
    conn: &Connection,
    roots: &[PathBuf],
    inaccessible: &[PathBuf],
) -> Result<PruneReport> {
    let existing: Vec<PathBuf> = roots.iter().filter(|root| root.exists()).cloned().collect();
    let mut report = PruneReport::default();
    if existing.is_empty() {
        return Ok(report);
    }
    type PruneCandidate = (i64, String, Option<String>, Option<String>);
    let candidates: Vec<PruneCandidate> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, path, audio_path, cue_path FROM tracks \
                 WHERE source = 'local' ORDER BY id",
            )
            .map_err(schema::db)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        out
    };
    let mut missing = Vec::new();
    for candidate in candidates {
        let (_, key, audio, cue) = &candidate;
        let audio = Path::new(audio.as_deref().unwrap_or(key));
        let cue = cue.as_deref().map(Path::new);
        let paths = std::iter::once(audio).chain(cue);
        if !paths.clone().any(|path| path_within(path, &existing))
            || paths.clone().any(|path| path_within(path, inaccessible))
        {
            continue;
        }
        // A missing component cannot justify deleting a virtual track if the
        // other component could not be checked.
        let mut gone = false;
        for path in paths {
            match path.try_exists() {
                Ok(exists) => gone |= !exists && path_within(path, &existing),
                Err(err) => {
                    report.errors.push(scanner::ScanError {
                        path: path.to_path_buf(),
                        message: err.to_string(),
                    });
                    gone = false;
                    break;
                }
            }
        }
        if gone {
            missing.push(candidate);
        }
    }

    if !missing.is_empty() {
        let tx = conn.unchecked_transaction().map_err(schema::db)?;
        // The watcher can replace a row while the scan probes the filesystem.
        // Never prune a different song that inherited a missing row's id.
        for (id, key, audio, cue) in missing {
            report.removed += tx
                .execute(
                    "DELETE FROM tracks WHERE id = ?1 AND path = ?2 AND source = 'local'
                     AND audio_path IS ?3 AND cue_path IS ?4",
                    params![id, key, audio, cue],
                )
                .map_err(schema::db)? as u64;
        }
        tx.commit().map_err(schema::db)?;
    }
    let orphans = prune_orphans_conn(conn)?;
    report.albums = orphans.albums;
    report.artists = orphans.artists;
    if !report.is_empty() {
        tracing::info!(
            removed = report.removed,
            albums = report.albums,
            artists = report.artists,
            "pruned missing tracks"
        );
    }
    Ok(report)
}

/// Delete every track row whose path lives under `dir` (a removed/renamed
/// directory from the watcher). Returns how many rows went away.
fn remove_under(conn: &Connection, dir: &Path) -> Result<usize> {
    let prefix = dir.to_string_lossy().to_string();
    // Match the directory itself or anything below it; the separator check
    // keeps `/music/ab` from matching `/music/abc`. `escape_like` escapes `%`,
    // `_` and the backslash itself, so append the wildcard after escaping.
    let escaped = escape_like(&prefix);
    let like_sep = format!("{escaped}/%");
    let like_bs = format!("{escaped}\\\\%");
    let n = conn
        .execute(
            "DELETE FROM tracks WHERE path = ?1 OR path LIKE ?2 ESCAPE '\\' OR path LIKE ?3 ESCAPE '\\'",
            params![prefix, like_sep, like_bs],
        )
        .map_err(schema::db)?;
    Ok(n)
}

/// Delete browse rows no track references any more.
pub(crate) fn prune_orphans_conn(conn: &Connection) -> Result<PruneReport> {
    let albums = conn
        .execute(
            "DELETE FROM albums WHERE NOT EXISTS ( \
                 SELECT 1 FROM tracks t \
                 WHERE t.album = albums.name \
                   AND COALESCE(NULLIF(t.album_artist, ''), t.artist) = albums.artist)",
            [],
        )
        .map_err(schema::db)? as u64;
    let artists = conn
        .execute(
            "DELETE FROM artists WHERE NOT EXISTS ( \
                 SELECT 1 FROM tracks t \
                 WHERE t.artist = artists.name OR t.album_artist = artists.name)",
            [],
        )
        .map_err(schema::db)? as u64;
    Ok(PruneReport {
        errors: Vec::new(),
        removed: 0,
        albums,
        artists,
    })
}

/// True when `path` lives inside one of `roots` (component-wise, so `/m/a` never
/// claims `/m/ab`). Windows paths compare case-insensitively.
pub(crate) fn path_within(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path_is_under(path, root))
}

/// One root comparison, shared by [path_within].
pub(crate) fn path_is_under(path: &Path, root: &Path) -> bool {
    fn normalise(p: &Path) -> String {
        let text = p.to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    }
    let (path, root) = (normalise(path), normalise(root));
    if path == root {
        return true;
    }
    let root = root.trim_end_matches('/');
    path.starts_with(&format!("{root}/"))
}

/// Look up a track id by absolute path.
pub(crate) fn track_id_by_path(conn: &Connection, path: &str) -> Result<Option<TrackId>> {
    conn.query_row(
        "SELECT id FROM tracks WHERE path = ?1",
        params![path],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map(|opt| opt.map(TrackId))
    .map_err(schema::db)
}
#[cfg(test)]
mod tests {
    use super::remove_under;
    use std::path::Path;

    #[test]
    fn prune_keeps_a_replacement_at_an_already_probed_id() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut lib = Library::open_in_memory(AppPaths::at(root)).unwrap();
        for name in ["a.wav", "b.wav"] {
            lib.upsert_track(&mut Track::local(root.join(name)))
                .unwrap();
        }
        // Deterministically change the second candidate after both filesystem
        // probes and before the second DELETE.
        lib.conn()
            .execute_batch(
                "CREATE TEMP TRIGGER replace_candidate AFTER DELETE ON tracks WHEN OLD.id = 1
             BEGIN
                 UPDATE tracks SET path = 'replacement.wav' WHERE id = 2;
                 INSERT INTO favorites (track_id, added_at) VALUES (2, 1);
             END;",
            )
            .unwrap();
        let report = lib.prune_missing(&[root.to_path_buf()]).unwrap();
        assert_eq!(report.removed, 1);
        assert!(lib.is_favorite(TrackId(2)).unwrap());
        assert_eq!(
            lib.get_track(TrackId(2)).unwrap().unwrap().path.as_deref(),
            Some(Path::new("replacement.wav"))
        );
    }

    #[test]
    fn remove_unsupported_from_index_drops_only_undecodable_local_rows() {
        use super::*;
        use crate::query::TrackQuery;
        use mm_core::AppPaths;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        let mut lib = Library::open_in_memory(paths).expect("library");
        lib.conn()
            .execute(
                "INSERT INTO tracks (path, title, format) VALUES \
                 ('/music/a.ape', 'ape row', 'ape'), \
                 ('/music/b.flac', 'flac row', 'flac'), \
                 ('/music/c.opus', 'opus row', 'opus')",
                [],
            )
            .expect("seed rows");
        let removed = lib.remove_unsupported_from_index().expect("cleanup");
        assert_eq!(removed, 2);
        let tracks = lib.tracks(&TrackQuery::new()).expect("tracks");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "flac row");
        assert_eq!(tracks[0].format.as_deref(), Some("flac"));
    }

    #[test]
    fn remove_under_matches_both_path_separators() {
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute("CREATE TABLE tracks (path TEXT)", [])
            .expect("table");
        for path in [
            r"/music/album/a.flac",
            r"/music/album 2/b.flac",
            r"C:\Music\album\c.wav",
            r"C:\Music\album 2\d.wav",
        ] {
            conn.execute("INSERT INTO tracks VALUES (?1)", [path])
                .expect("insert");
        }
        assert_eq!(
            remove_under(&conn, Path::new("/music/album")).expect("unix"),
            1
        );
        assert_eq!(
            remove_under(&conn, Path::new(r"C:\Music\album")).expect("windows"),
            1
        );
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM tracks", [], |row| row.get(0))
            .expect("count");
        assert_eq!(left, 2, "only the sibling-prefix rows must survive");
    }
}
