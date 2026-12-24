//! Embedded-lyrics cache (`library.indexEmbeddedLyrics`).
//!
//! When the setting is on, the scanner extracts the USLT / UNSYNCEDLYRICS tag
//! of every indexed or changed file into `track_lyrics` (an empty row records
//! "indexed, no embedded lyrics"). File changes re-extract or clear the row;
//! deleted tracks drop it through `ON DELETE CASCADE`. When the setting is off
//! the cache is neither written nor read, so the lyrics pipeline falls back to
//! reading the file on demand exactly like v0.2.x.

use std::path::Path;

use mm_core::{MError, Result, TrackId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::library::Library;
use crate::schema;
use crate::time;

/// Extract the embedded lyric text of one file (empty string when there is none).
pub(crate) fn extract_embedded_text(path: &Path) -> String {
    mm_lyrics::embedded_lyrics(path).unwrap_or_default()
}

/// Insert or replace one `track_lyrics` row.
pub(crate) fn upsert_lyrics_conn(
    conn: &Connection,
    track_id: i64,
    text: &str,
    now: i64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO track_lyrics (track_id, text, updated_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT (track_id) DO UPDATE SET text = excluded.text, updated_at = excluded.updated_at",
        params![track_id, text, now],
    )
    .map_err(schema::db)?;
    Ok(())
}

/// Extract and store the lyrics of `path` for `track_id`.
pub(crate) fn index_lyrics_conn(
    conn: &Connection,
    track_id: i64,
    path: &Path,
    now: i64,
) -> Result<()> {
    let text = extract_embedded_text(path);
    upsert_lyrics_conn(conn, track_id, &text, now)
}

/// Drop the cached lyrics row of a track (used when indexing is turned off and
/// the file changed, so a stale row is never served after re-enabling).
pub(crate) fn delete_lyrics_conn(conn: &Connection, track_id: i64) -> Result<()> {
    conn.execute("DELETE FROM track_lyrics WHERE track_id = ?1", [track_id])
        .map_err(schema::db)?;
    Ok(())
}

/// Ensure an unchanged, already-indexed file has a cache row (backfill after
/// the setting was switched on without forcing a full re-read of every tag).
///
/// Returns `true` when a row was created.
pub(crate) fn ensure_lyrics_indexed_conn(
    conn: &Connection,
    path_key: &str,
    path: &Path,
    now: i64,
) -> Result<bool> {
    let row: Option<(i64, Option<i64>)> = conn
        .query_row(
            "SELECT t.id, l.track_id FROM tracks t \
             LEFT JOIN track_lyrics l ON l.track_id = t.id \
             WHERE t.path = ?1",
            params![path_key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(schema::db)?;
    match row {
        Some((id, None)) => {
            index_lyrics_conn(conn, id, path, now)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

impl Library {
    /// Cached embedded lyrics of `track_id`.
    ///
    /// `None` means "not indexed"; `Some("")` means "indexed, the file has no
    /// embedded lyrics"; `Some(text)` is the indexed lyric text.
    pub fn cached_embedded_lyrics(&self, track_id: TrackId) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT text FROM track_lyrics WHERE track_id = ?1",
                params![track_id.0],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(schema::db)
    }

    /// Store an extracted text (or the empty "indexed none" marker) for a track.
    pub fn cache_embedded_lyrics(&mut self, track_id: TrackId, text: &str) -> Result<()> {
        if !track_id.is_persisted() {
            return Err(MError::Other("曲目尚未入库，无法缓存歌词".to_string()));
        }
        upsert_lyrics_conn(&self.conn, track_id.0, text, time::now_ms())
    }

    /// Drop every cached lyric row; returns how many were removed.
    pub fn clear_embedded_lyrics_cache(&mut self) -> Result<usize> {
        let n = self
            .conn
            .execute("DELETE FROM track_lyrics", [])
            .map_err(schema::db)?;
        Ok(n)
    }

    /// Re-extract the embedded lyrics of one track (after a tag edit wrote a
    /// new lyrics tag) and replace its cache row.
    pub fn refresh_embedded_lyrics(&mut self, track_id: TrackId) -> Result<()> {
        let path: Option<String> = self
            .conn
            .query_row(
                "SELECT COALESCE(audio_path, path) FROM tracks WHERE id = ?1",
                params![track_id.0],
                |row| row.get(0),
            )
            .optional()
            .map_err(schema::db)?;
        let Some(path) = path else {
            return Ok(());
        };
        let path = Path::new(&path);
        if path.is_file() {
            index_lyrics_conn(&self.conn, track_id.0, path, time::now_ms())?;
        }
        Ok(())
    }

    /// Re-read the embedded lyrics of every local track that still exists.
    ///
    /// Returns the number of tracks indexed. A missing file is skipped and its
    /// cache row removed (the next scan prunes the track itself).
    pub fn reindex_embedded_lyrics(&mut self) -> Result<usize> {
        let rows: Vec<(i64, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, path FROM tracks WHERE source = 'local' ORDER BY id")
                .map_err(schema::db)?;
            let iter = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(schema::db)?;
            iter.filter_map(|row| row.ok()).collect()
        };
        let now = time::now_ms();
        let mut indexed = 0usize;
        let tx = self.conn.transaction().map_err(schema::db)?;
        for (id, path) in rows {
            let path = Path::new(&path);
            if !path.is_file() {
                delete_lyrics_conn(&tx, id)?;
                continue;
            }
            index_lyrics_conn(&tx, id, path, now)?;
            indexed += 1;
        }
        tx.commit().map_err(schema::db)?;
        Ok(indexed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner;
    use mm_core::{AppPaths, LibrarySettings, Track};

    fn write_wav(path: &Path, rate: u32, frames: u32) {
        let data_len = frames * 2 * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 4).to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        std::fs::write(path, bytes).expect("write wav");
    }

    fn open_lib(dir: &Path) -> Library {
        let paths = AppPaths::at(dir);
        paths.ensure().expect("paths");
        Library::open_in_memory(paths).expect("library")
    }

    #[test]
    fn scan_indexes_an_empty_marker_when_there_are_no_embedded_lyrics() {
        let dir = tempfile::tempdir().expect("tempdir");
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("dir");
        write_wav(&music.join("a.wav"), 44_100, 44_100);
        let mut lib = open_lib(&dir.path().join("data"));
        let settings = LibrarySettings {
            roots: vec![music.clone()],
            min_duration_secs: 0,
            ..LibrarySettings::default()
        };
        assert!(settings.index_embedded_lyrics);
        let report = scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {})
            .expect("scan");
        assert_eq!(report.indexed, 1, "{report:?}");
        let track = lib
            .tracks(&crate::TrackQuery::new())
            .expect("tracks")
            .remove(0);
        assert_eq!(
            lib.cached_embedded_lyrics(track.id).expect("cache"),
            Some(String::new()),
            "indexed file without USLT stores the empty marker"
        );
    }

    #[test]
    fn flag_off_stops_reading_cache_and_changed_files_drop_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("dir");
        let file = music.join("a.wav");
        write_wav(&file, 44_100, 44_100);
        let mut lib = open_lib(&dir.path().join("data"));
        let mut settings = LibrarySettings {
            roots: vec![music.clone()],
            min_duration_secs: 0,
            ..LibrarySettings::default()
        };
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
        let track = lib
            .tracks(&crate::TrackQuery::new())
            .expect("tracks")
            .remove(0);
        assert_eq!(
            lib.cached_embedded_lyrics(track.id).expect("cache"),
            Some(String::new())
        );

        // Turning the flag off: the cache row stays, but the reader ignores it;
        // a changed file re-indexed while off drops the stale row.
        settings.index_embedded_lyrics = false;
        write_wav(&file, 22_050, 22_050);
        let report = scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {})
            .expect("rescan");
        assert_eq!(report.indexed, 1, "{report:?}");
        let track = lib
            .tracks(&crate::TrackQuery::new())
            .expect("tracks")
            .remove(0);
        assert_eq!(lib.cached_embedded_lyrics(track.id).expect("cache"), None);
    }

    #[test]
    fn embedded_lyrics_from_a_real_tag_are_indexed_and_refreshed() {
        const MP3: &[u8] = include_bytes!("../../../fixtures/tags/tiny.mp3");
        let dir = tempfile::tempdir().expect("tempdir");
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("dir");
        let file = music.join("song.mp3");
        std::fs::write(&file, MP3).expect("fixture");
        let mut lib = open_lib(&dir.path().join("data"));
        let settings = LibrarySettings {
            roots: vec![music.clone()],
            min_duration_secs: 0,
            ..LibrarySettings::default()
        };
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
        let track = lib
            .tracks(&crate::TrackQuery::new())
            .expect("tracks")
            .remove(0);
        assert_eq!(
            lib.cached_embedded_lyrics(track.id).expect("cache"),
            Some(String::new()),
            "the fixture starts without a lyrics tag"
        );

        // Editing the lyrics tag refreshes the cache on demand (tag editor path).
        let lyrics = "故事的小黄花\n从出生那年就飘着";
        lib.edit_track_tags(
            track.id,
            &crate::tags::TagEdit {
                title: "晴天".to_string(),
                lyrics: crate::tags::LyricsEdit::Set(lyrics.to_string()),
                ..crate::tags::TagEdit::default()
            },
        )
        .expect("edit tags");
        lib.refresh_embedded_lyrics(track.id).expect("refresh");
        assert_eq!(
            lib.cached_embedded_lyrics(track.id).expect("cache"),
            Some(lyrics.to_string())
        );

        // A later scan re-reads the changed file and keeps the same text.
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("rescan");
        assert_eq!(
            lib.cached_embedded_lyrics(track.id).expect("cache"),
            Some(lyrics.to_string())
        );

        // With the setting off, a changed file drops the stale row.
        let mut off = settings.clone();
        off.index_embedded_lyrics = false;
        lib.edit_track_tags(
            track.id,
            &crate::tags::TagEdit {
                title: "晴天".to_string(),
                lyrics: crate::tags::LyricsEdit::Set("新歌词".to_string()),
                ..crate::tags::TagEdit::default()
            },
        )
        .expect("edit tags off");
        scanner::scan(&mut lib, std::slice::from_ref(&music), &off, &|_| {}).expect("rescan off");
        assert_eq!(lib.cached_embedded_lyrics(track.id).expect("cache"), None);
    }

    #[test]
    fn reindex_and_clear_cover_every_local_track() {
        let dir = tempfile::tempdir().expect("tempdir");
        let lib_dir = dir.path().join("data");
        let mut lib = open_lib(&lib_dir);
        let file = lib_dir.join("manual.wav");
        write_wav(&file, 44_100, 44_100);
        let mut track = Track::local(&file);
        let id = lib.upsert_track(&mut track).expect("upsert");
        assert_eq!(lib.cached_embedded_lyrics(id).expect("cache"), None);
        lib.cache_embedded_lyrics(id, "x").expect("cache set");
        assert_eq!(
            lib.cached_embedded_lyrics(id).expect("cache"),
            Some("x".to_string())
        );
        lib.cache_embedded_lyrics(id, "").expect("empty marker");
        assert_eq!(
            lib.cached_embedded_lyrics(id).expect("cache"),
            Some(String::new())
        );
        assert_eq!(lib.clear_embedded_lyrics_cache().expect("clear"), 1);
        assert_eq!(lib.cached_embedded_lyrics(id).expect("cache"), None);
        assert_eq!(lib.reindex_embedded_lyrics().expect("reindex"), 1);
        assert_eq!(
            lib.cached_embedded_lyrics(id).expect("cache"),
            Some(String::new())
        );
    }
}
