//! Persisting provider-matched tracks into local playlists (v0.6.0 M6-04).
//!
//! Kugou-matched [`RemoteTrack`]s are upserted into `tracks` with a synthetic
//! `kugou:<remote_id>` key and `source = 'remote'` so `playlist_items` can
//! reference them. `prune_missing` only touches `source = 'local'` rows, so
//! these remote playlist entries survive library pruning.

use std::path::PathBuf;

use mm_core::{MError, RemoteTrack, Result, SourceKind, Track, TrackId};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::library::{Library, upsert_conn};
use crate::playlists::{link_track, playlist_exists, touch_playlist};
use crate::schema;
use crate::time;

/// Maximum playlist name length (in characters) accepted on creation.
pub const MAX_EXTERNAL_PLAYLIST_NAME_CHARS: usize = 100;

/// Where a batch of external matched tracks should be written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ExternalPlaylistTarget {
    /// Create a new playlist with this name; fails if the (trimmed) name is
    /// already used so the caller can ask the user first.
    CreateNamed(String),
    /// Append to an existing playlist id, skipping tracks already present.
    Existing(i64),
}

/// Result of committing external matched tracks to a playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPlaylistCommit {
    /// Target playlist id.
    pub playlist_id: i64,
    /// Target playlist name.
    pub playlist_name: String,
    /// Number of tracks newly linked into the playlist.
    pub added: usize,
    /// Number of input tracks skipped because already in the playlist.
    pub duplicates: usize,
    /// Number of matched tracks passed in (always `added + duplicates`).
    pub total_matched: usize,
}

impl ExternalPlaylistCommit {
    /// Human-readable Chinese summary for status bars or confirmation dialogs.
    pub fn summary(&self) -> String {
        format!(
            "歌单「{}」新增 {} 首，跳过重复 {} 首（共匹配 {} 首）",
            self.playlist_name, self.added, self.duplicates, self.total_matched
        )
    }
}

/// Convert a provider `RemoteTrack` into a persistable remote `Track` row.
pub fn track_from_remote(remote: &RemoteTrack) -> Track {
    Track {
        id: TrackId::NONE,
        source: SourceKind::Remote,
        path: Some(PathBuf::from(format!("kugou:{}", remote.id))),
        provider: Some("kugou".to_string()),
        remote_id: Some(remote.id.clone()),
        title: remote.title.clone(),
        artist: remote.artist.clone(),
        album: remote.album.clone(),
        duration_ms: remote.duration_ms,
        format: Some("mp3".to_string()),
        cover_url: remote.cover_url.clone(),
        ..Track::default()
    }
}

impl Library {
    /// Persist matched `tracks` into a local playlist inside one transaction.
    ///
    /// - Empty `tracks` is rejected with `没有可写入歌单的已匹配曲目`.
    /// - `CreateNamed` trims the name (capped at 100 characters); an empty name
    ///   or an existing (case-insensitive) name rolls back with no changes.
    /// - `Existing(id)` verifies the playlist exists and links tracks with
    ///   deduplication; duplicates and already-present items count in
    ///   `duplicates`.
    pub fn commit_external_playlist(
        &mut self,
        target: &ExternalPlaylistTarget,
        tracks: &[RemoteTrack],
    ) -> Result<ExternalPlaylistCommit> {
        if tracks.is_empty() {
            return Err(MError::Other("没有可写入歌单的已匹配曲目".to_string()));
        }
        let trimmed_name: Option<String> = match target {
            ExternalPlaylistTarget::CreateNamed(raw) => {
                let trimmed: String = raw
                    .trim()
                    .chars()
                    .take(MAX_EXTERNAL_PLAYLIST_NAME_CHARS)
                    .collect();
                if trimmed.is_empty() {
                    return Err(MError::Other("播放列表名称不能为空".to_string()));
                }
                Some(trimmed)
            }
            ExternalPlaylistTarget::Existing(_) => None,
        };

        let tx = self.conn.transaction().map_err(schema::db)?;
        let now = time::now_ms();

        let (playlist_id, playlist_name) = match target {
            ExternalPlaylistTarget::CreateNamed(_) => {
                let name = trimmed_name.as_deref().unwrap_or_default();
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT name FROM playlists WHERE name = ?1 COLLATE NOCASE",
                        params![name],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(schema::db)?;
                if existing.is_some() {
                    return Err(MError::Other(format!("歌单「{name}」已存在")));
                }
                tx.execute(
                    "INSERT INTO playlists (name, description, created_at, updated_at) \
                     VALUES (?1, '', ?2, ?2)",
                    params![name, now],
                )
                .map_err(schema::db)?;
                (tx.last_insert_rowid(), name.to_string())
            }
            ExternalPlaylistTarget::Existing(id) => {
                if !playlist_exists(&tx, *id)? {
                    return Err(MError::Other(format!("播放列表 {id} 不存在")));
                }
                let name: String = tx
                    .query_row(
                        "SELECT name FROM playlists WHERE id = ?1",
                        params![id],
                        |row| row.get(0),
                    )
                    .map_err(schema::db)?;
                (id.to_owned(), name)
            }
        };

        let mut added = 0usize;
        for remote in tracks {
            let mut track = track_from_remote(remote);
            let track_id = upsert_conn(&tx, &mut track, now)?;
            if link_track(&tx, playlist_id, track_id, now)? {
                added += 1;
            }
        }
        touch_playlist(&tx, playlist_id, now)?;
        tx.commit().map_err(schema::db)?;

        Ok(ExternalPlaylistCommit {
            playlist_id,
            playlist_name,
            added,
            duplicates: tracks.len() - added,
            total_matched: tracks.len(),
        })
    }
}
