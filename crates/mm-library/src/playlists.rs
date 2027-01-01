//! Playlists, favorites, play history and ratings.

use mm_core::{MError, Playlist, Result, Track, TrackId, TrackTarget};
use rusqlite::{Connection, OptionalExtension, params};

use crate::HISTORY_CAP;
use crate::library::Library;
use crate::query::{HistoryEntry, map_track};
use crate::schema::{self, TRACK_COLUMN_COUNT, TRACK_COLUMNS};
use crate::time;

impl Library {
    /// A scan writes through a separate connection. Check the original row
    /// and apply the edit under the same write lock, including dialog actions.
    pub(crate) fn edit_track<T>(
        &mut self,
        target: &TrackTarget,
        edit: impl FnOnce(&Connection, TrackId) -> Result<T>,
    ) -> Result<T> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(schema::db)?;
        let current = tx
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM tracks t WHERE t.id = ?1"),
                [target.id.0],
                map_track,
            )
            .optional()
            .map_err(schema::db)?;
        if !current.as_ref().is_some_and(|track| target.matches(track)) {
            return Err(MError::other("曲目已移除或变更，请重新选择"));
        }
        let result = edit(&tx, target.id)?;
        tx.commit().map_err(schema::db)?;
        Ok(result)
    }

    // ------------------------------------------------------------ playlists

    /// Every playlist with its track count, ordered by name.
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.id, p.name, p.description, p.created_at, p.updated_at, \
                        (SELECT count(*) FROM playlist_items i WHERE i.playlist_id = p.id) \
                 FROM playlists p ORDER BY p.name COLLATE NOCASE",
            )
            .map_err(schema::db)?;
        let rows = stmt.query_map([], map_playlist).map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// One playlist by id.
    pub fn playlist(&self, id: i64) -> Result<Option<Playlist>> {
        self.conn
            .query_row(
                "SELECT p.id, p.name, p.description, p.created_at, p.updated_at, \
                        (SELECT count(*) FROM playlist_items i WHERE i.playlist_id = p.id) \
                 FROM playlists p WHERE p.id = ?1",
                params![id],
                map_playlist,
            )
            .optional()
            .map_err(schema::db)
    }

    /// One playlist by (case-insensitive) name.
    pub fn playlist_by_name(&self, name: &str) -> Result<Option<Playlist>> {
        self.conn
            .query_row(
                "SELECT p.id, p.name, p.description, p.created_at, p.updated_at, \
                        (SELECT count(*) FROM playlist_items i WHERE i.playlist_id = p.id) \
                 FROM playlists p WHERE p.name = ?1 COLLATE NOCASE",
                params![name.trim()],
                map_playlist,
            )
            .optional()
            .map_err(schema::db)
    }

    /// Create a playlist. Names are unique per library and trimmed.
    pub fn create_playlist(&mut self, name: &str) -> Result<Playlist> {
        let name = name.trim();
        if name.is_empty() {
            return Err(MError::Other("播放列表名称不能为空".to_string()));
        }
        if self.playlist_by_name(name)?.is_some() {
            return Err(MError::Other(format!("播放列表「{name}」已存在")));
        }
        let now = time::now_ms();
        self.conn
            .execute(
                "INSERT INTO playlists (name, description, created_at, updated_at) \
                 VALUES (?1, '', ?2, ?2)",
                params![name, now],
            )
            .map_err(schema::db)?;
        let id = self.conn.last_insert_rowid();
        Ok(Playlist {
            id,
            name: name.to_string(),
            description: String::new(),
            created_at: now,
            updated_at: now,
            track_count: 0,
        })
    }

    /// Create the playlist, or return the existing one (backup restore).
    pub fn ensure_playlist(&mut self, name: &str) -> Result<Playlist> {
        match self.playlist_by_name(name)? {
            Some(p) => Ok(p),
            None => self.create_playlist(name),
        }
    }

    /// Rename a playlist.
    pub fn rename_playlist(&mut self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(MError::Other("播放列表名称不能为空".to_string()));
        }
        if let Some(other) = self.playlist_by_name(name)?
            && other.id != id
        {
            return Err(MError::Other(format!("播放列表「{name}」已存在")));
        }
        let now = time::now_ms();
        let changed = self
            .conn
            .execute(
                "UPDATE playlists SET name = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, name, now],
            )
            .map_err(schema::db)?;
        if changed == 0 {
            return Err(MError::Other(format!("播放列表 {id} 不存在")));
        }
        Ok(())
    }

    /// Replace a playlist's description.
    pub fn set_playlist_description(&mut self, id: i64, description: &str) -> Result<()> {
        let now = time::now_ms();
        self.conn
            .execute(
                "UPDATE playlists SET description = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, description, now],
            )
            .map_err(schema::db)?;
        Ok(())
    }

    /// Delete a playlist and its items (tracks are untouched).
    pub fn delete_playlist(&mut self, id: i64) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM playlists WHERE id = ?1", params![id])
            .map_err(schema::db)?;
        Ok(n > 0)
    }

    /// Tracks of a playlist, in playlist order.
    pub fn playlist_tracks(&self, id: i64) -> Result<Vec<Track>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t \
                 JOIN playlist_items i ON i.track_id = t.id \
                 WHERE i.playlist_id = ?1 ORDER BY i.position, i.added_at, t.id"
            ))
            .map_err(schema::db)?;
        let rows = stmt.query_map(params![id], map_track).map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            let track = row.map_err(schema::db)?;
            out.push(track);
        }
        Ok(out)
    }

    /// Append tracks, skipping ones already present. Returns how many were added.
    pub fn add_to_playlist(&mut self, id: i64, tracks: &[TrackId]) -> Result<usize> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        let added = add_to_playlist_conn(&tx, id, tracks)?;
        tx.commit().map_err(schema::db)?;
        Ok(added)
    }

    /// Remove tracks from a playlist. Returns how many rows were removed.
    pub fn remove_from_playlist(&mut self, id: i64, tracks: &[TrackId]) -> Result<usize> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        let removed = remove_from_playlist_conn(&tx, id, tracks)?;
        tx.commit().map_err(schema::db)?;
        Ok(removed)
    }

    /// Drop every item of a playlist.
    pub fn clear_playlist(&mut self, id: i64) -> Result<usize> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        let removed = tx
            .execute(
                "DELETE FROM playlist_items WHERE playlist_id = ?1",
                params![id],
            )
            .map_err(schema::db)?;
        touch_playlist(&tx, id, time::now_ms())?;
        tx.commit().map_err(schema::db)?;
        Ok(removed)
    }

    /// Rewrite the order of the listed tracks (unlisted tracks keep their place
    /// after them). Positions start at 0.
    ///
    /// The unlisted rows are renumbered after the listed ones too: leaving them
    /// at their old positions gave ties (listed D,C at 0,1 vs unlisted A,B at
    /// 0,1), so `playlist_tracks` broke them arbitrarily instead of keeping
    /// `[D, C, A, B]`.
    pub fn reorder_playlist(&mut self, id: i64, ordered: &[TrackId]) -> Result<()> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        let current = playlist_ids(&tx, id)?;
        // Listed ids in the requested order (ignoring ids not in the playlist),
        // then the unlisted ones in their current order.
        let mut final_order: Vec<TrackId> = Vec::with_capacity(current.len());
        for track in ordered {
            if current.contains(track) && !final_order.contains(track) {
                final_order.push(*track);
            }
        }
        for track in current {
            if !final_order.contains(&track) {
                final_order.push(track);
            }
        }
        write_order(&tx, id, &final_order)?;
        tx.commit().map_err(schema::db)
    }

    /// Move one item inside a playlist (both indices are 0-based and clamped).
    pub fn move_playlist_item(&mut self, id: i64, from: usize, to: usize) -> Result<()> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        move_playlist_item_conn(&tx, id, from, to, None)?;
        tx.commit().map_err(schema::db)
    }

    // ------------------------------------------------------------ favorites

    /// Flip the favorite flag; returns the new state.
    pub fn toggle_favorite(&mut self, id: TrackId) -> Result<bool> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        let on = toggle_favorite_conn(&tx, id)?;
        tx.commit().map_err(schema::db)?;
        Ok(on)
    }

    /// Set the favorite flag explicitly; returns the new state.
    pub fn set_favorite(&mut self, id: TrackId, favorite: bool) -> Result<bool> {
        set_favorite_conn(&self.conn, id, favorite)
    }

    /// Is this track a favorite?
    pub fn is_favorite(&self, id: TrackId) -> Result<bool> {
        is_favorite_conn(&self.conn, id)
    }

    /// Favorited tracks, most recently favorited first.
    pub fn favorites(&self) -> Result<Vec<Track>> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TRACK_COLUMNS} FROM tracks t \
                 JOIN favorites f ON f.track_id = t.id \
                 ORDER BY f.added_at DESC, t.id DESC"
            ))
            .map_err(schema::db)?;
        let rows = stmt.query_map([], map_track).map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------- history

    /// Record a play: bump the counter, append history and trim to [HISTORY_CAP].
    pub fn record_play(&mut self, id: TrackId, at: i64) -> Result<()> {
        let tx = self.conn.transaction().map_err(schema::db)?;
        apply_play(&tx, id, at)?;
        tx.commit().map_err(schema::db)?;
        Ok(())
    }

    /// Most recent plays as tracks, newest first.
    pub fn history(&self, limit: usize) -> Result<Vec<Track>> {
        Ok(self
            .history_entries(limit)?
            .into_iter()
            .map(|entry| entry.track)
            .collect())
    }

    /// Most recent plays with their timestamps, newest first.
    pub fn history_entries(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let limit = if limit == 0 {
            HISTORY_CAP
        } else {
            limit.min(HISTORY_CAP)
        };
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {TRACK_COLUMNS}, h.played_at FROM tracks t \
                 JOIN history h ON h.track_id = t.id \
                 ORDER BY h.played_at DESC, h.id DESC LIMIT ?1"
            ))
            .map_err(schema::db)?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(HistoryEntry {
                    track: map_track(row)?,
                    played_at: row.get(TRACK_COLUMN_COUNT)?,
                })
            })
            .map_err(schema::db)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(schema::db)?);
        }
        Ok(out)
    }

    /// Delete every history row; returns how many were removed.
    pub fn clear_history(&mut self) -> Result<usize> {
        let n = self
            .conn
            .execute("DELETE FROM history", [])
            .map_err(schema::db)?;
        Ok(n)
    }

    // -------------------------------------------------------------- ratings

    /// Set a 0..=5 star rating (values above 5 are clamped).
    pub fn set_rating(&mut self, id: TrackId, rating: u8) -> Result<()> {
        set_rating_conn(&self.conn, id, rating)
    }
}

pub(crate) fn add_to_playlist_conn(tx: &Connection, id: i64, tracks: &[TrackId]) -> Result<usize> {
    if !playlist_exists(tx, id)? {
        return Err(MError::Other(format!("播放列表 {id} 不存在")));
    }
    let now = time::now_ms();
    let mut added = 0usize;
    for track in tracks {
        if link_track(tx, id, *track, now)? {
            added += 1;
        }
    }
    touch_playlist(tx, id, now)?;
    Ok(added)
}

pub(crate) fn remove_from_playlist_conn(
    tx: &Connection,
    id: i64,
    tracks: &[TrackId],
) -> Result<usize> {
    let mut removed = 0usize;
    for track in tracks {
        removed += tx
            .execute(
                "DELETE FROM playlist_items WHERE playlist_id = ?1 AND track_id = ?2",
                params![id, track.0],
            )
            .map_err(schema::db)?;
    }
    touch_playlist(tx, id, time::now_ms())?;
    Ok(removed)
}

fn playlist_ids(tx: &Connection, id: i64) -> Result<Vec<TrackId>> {
    let mut stmt = tx
        .prepare(
            "SELECT track_id FROM playlist_items WHERE playlist_id = ?1 \
             ORDER BY position, added_at, track_id",
        )
        .map_err(schema::db)?;
    let rows = stmt
        .query_map(params![id], |row| row.get::<_, i64>(0))
        .map_err(schema::db)?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(TrackId(row.map_err(schema::db)?));
    }
    Ok(ids)
}

fn write_order(tx: &Connection, id: i64, final_order: &[TrackId]) -> Result<()> {
    for (position, track) in final_order.iter().enumerate() {
        tx.execute(
            "UPDATE playlist_items SET position = ?3 \
             WHERE playlist_id = ?1 AND track_id = ?2",
            params![id, track.0, position as i64],
        )
        .map_err(schema::db)?;
    }
    touch_playlist(tx, id, time::now_ms())
}

pub(crate) fn move_playlist_item_conn(
    tx: &Connection,
    id: i64,
    from: usize,
    to: usize,
    expected: Option<TrackId>,
) -> Result<()> {
    let mut ids = playlist_ids(tx, id)?;
    if let Some(expected) = expected
        && (ids.get(from) != Some(&expected) || to >= ids.len())
    {
        return Err(MError::other("歌单顺序已变化，请重新选择曲目"));
    }
    if from >= ids.len() {
        return Ok(());
    }
    let to = to.min(ids.len() - 1);
    let item = ids.remove(from);
    ids.insert(to, item);
    write_order(tx, id, &ids)
}

fn set_favorite_conn(conn: &Connection, id: TrackId, favorite: bool) -> Result<bool> {
    if favorite {
        conn.execute(
            "INSERT OR IGNORE INTO favorites (track_id, added_at) VALUES (?1, ?2)",
            params![id.0, time::now_ms()],
        )
        .map_err(schema::db)?;
    } else {
        conn.execute("DELETE FROM favorites WHERE track_id = ?1", params![id.0])
            .map_err(schema::db)?;
    }
    Ok(favorite)
}

fn is_favorite_conn(conn: &Connection, id: TrackId) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT track_id FROM favorites WHERE track_id = ?1",
            params![id.0],
            |row| row.get(0),
        )
        .optional()
        .map_err(schema::db)?;
    Ok(found.is_some())
}

pub(crate) fn set_rating_conn(conn: &Connection, id: TrackId, rating: u8) -> Result<()> {
    conn.execute(
        "UPDATE tracks SET rating = ?2, updated_at = ?3 WHERE id = ?1",
        params![id.0, rating.min(5) as i64, time::now_ms()],
    )
    .map_err(schema::db)?;
    Ok(())
}

pub(crate) fn toggle_favorite_conn(conn: &Connection, id: TrackId) -> Result<bool> {
    let on = !is_favorite_conn(conn, id)?;
    set_favorite_conn(conn, id, on)
}

/// Map a `playlists` row (see the queries above for the column order).
pub(crate) fn map_playlist(row: &rusqlite::Row<'_>) -> rusqlite::Result<Playlist> {
    Ok(Playlist {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        track_count: usize::try_from(row.get::<_, i64>(5)?).unwrap_or(0),
    })
}

/// True when a playlist row exists.
pub(crate) fn playlist_exists(conn: &Connection, id: i64) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM playlists WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(schema::db)?;
    Ok(found.is_some())
}

/// Append a track to a playlist; returns false when it was already there.
pub(crate) fn link_track(
    conn: &Connection,
    playlist_id: i64,
    track_id: TrackId,
    now: i64,
) -> Result<bool> {
    let next: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_items WHERE playlist_id = ?1",
            params![playlist_id],
            |row| row.get(0),
        )
        .map_err(schema::db)?;
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO playlist_items (playlist_id, track_id, position, added_at) \
             VALUES (?1, ?2, ?3, ?4)",
            params![playlist_id, track_id.0, next, now],
        )
        .map_err(schema::db)?;
    Ok(inserted > 0)
}

/// Bump a playlist's `updated_at`.
pub(crate) fn touch_playlist(conn: &Connection, id: i64, now: i64) -> Result<()> {
    conn.execute(
        "UPDATE playlists SET updated_at = ?2 WHERE id = ?1",
        params![id, now],
    )
    .map_err(schema::db)?;
    Ok(())
}

/// Apply one play inside an existing transaction (counter + history + trim).
pub(crate) fn apply_play(conn: &Connection, id: TrackId, at: i64) -> Result<()> {
    conn.execute(
        "UPDATE tracks SET play_count = play_count + 1 WHERE id = ?1",
        params![id.0],
    )
    .map_err(schema::db)?;
    conn.execute(
        "INSERT INTO history (track_id, played_at) VALUES (?1, ?2)",
        params![id.0, at],
    )
    .map_err(schema::db)?;
    conn.execute(
        "DELETE FROM history WHERE id NOT IN \
             (SELECT id FROM history ORDER BY played_at DESC, id DESC LIMIT ?1)",
        params![HISTORY_CAP as i64],
    )
    .map_err(schema::db)?;
    Ok(())
}
