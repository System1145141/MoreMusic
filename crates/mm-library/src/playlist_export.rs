//! Local playlist export to `.m3u8` / `.m3u` / `.pls` (PART-10).
//!
//! Export is purely local and never touches the network. Only local tracks
//! (with a real file path) are written; remote playlist rows cannot be
//! represented in M3U/PLS without being mistaken for network URLs and are
//! counted in the report. CUE virtual tracks export their underlying image
//! file path (standard M3U/PLS has no segment range field).

use std::path::{Component, Path, PathBuf};

use mm_core::{MError, Result, SourceKind, Track};
use rusqlite::params;

use crate::library::Library;
use crate::playlist_import::{PlaylistFormat, normalize_lexical};
use crate::query::map_track;
use crate::schema::{self, TRACK_COLUMNS};

/// Format-specific rendering helper (reuses import's format enum).
pub fn detect_export_format(path: &Path) -> Result<PlaylistFormat> {
    PlaylistFormat::from_path(path)
        .ok_or_else(|| MError::Other("导出文件扩展名必须是 .m3u8 / .m3u / .pls".to_string()))
}

/// Outcome of exporting one playlist file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// File written to disk.
    pub path: PathBuf,
    /// Number of local tracks written.
    pub exported: usize,
    /// Number of remote rows skipped (cannot be represented in M3U/PLS).
    pub skipped_remote: usize,
}

impl ExportReport {
    /// Chinese one-line summary suitable for a toast or CLI stdout.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "已导出 {} 首到 {}（跳过 {} 首在线曲目）",
            self.exported,
            self.path.display(),
            self.skipped_remote
        );
        if self.skipped_remote == 0 {
            text = format!("已导出 {} 首到 {}", self.exported, self.path.display());
        }
        text
    }
}

fn clean_single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// Compute a relative path from `base_dir` to `target` when both share a root
/// prefix, falling back to `target` itself otherwise.
pub fn relative_to(target: &Path, base_dir: &Path) -> PathBuf {
    let target = normalize_lexical(target);
    let base = normalize_lexical(base_dir);
    let t_parts: Vec<Component<'_>> = target.components().collect();
    let b_parts: Vec<Component<'_>> = base.components().collect();
    if t_parts.first() != b_parts.first() {
        return target;
    }
    let mut common = 0;
    while common < t_parts.len() && common < b_parts.len() && t_parts[common] == b_parts[common] {
        common += 1;
    }
    if common == 0 {
        return target;
    }
    let mut out = PathBuf::new();
    for _ in common..b_parts.len() {
        out.push("..");
    }
    for comp in &t_parts[common..] {
        out.push(comp.as_os_str());
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn entry_path(track: &Track, path: &Path, relative: bool) -> String {
    let raw = track.playback_path().unwrap_or_else(|| Path::new(""));
    let chosen = if relative {
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        let abs_base = if base.is_absolute() {
            base.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(base))
                .unwrap_or_else(|_| base.to_path_buf())
        };
        relative_to(raw, &abs_base)
    } else if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        normalize_lexical(raw)
    };
    let text = chosen.to_string_lossy().into_owned();
    #[cfg(windows)]
    let text = text.replace('\\', "/");
    clean_single_line(&text)
}

/// Render tracks as extended M3U (`#EXTM3U` + `#EXTINF` + path lines).
pub fn render_m3u8(tracks: &[Track], path: &Path, relative: bool) -> String {
    let mut out = String::from("#EXTM3U\n");
    for track in tracks {
        let secs = track.duration_ms / 1000;
        let artist_title = if track.artist.trim().is_empty() {
            clean_single_line(&track.title)
        } else {
            format!(
                "{} - {}",
                clean_single_line(&track.artist),
                clean_single_line(&track.title)
            )
        };
        out.push_str(&format!("#EXTINF:{secs},{artist_title}\n"));
        out.push_str(&entry_path(track, path, relative));
        out.push('\n');
    }
    out
}

/// Render tracks as Winamp PLS v2 (`[playlist]` section).
pub fn render_pls(tracks: &[Track], path: &Path, relative: bool) -> String {
    let mut out = String::from("[playlist]\n");
    for (index, track) in tracks.iter().enumerate() {
        let n = index + 1;
        let secs = track.duration_ms / 1000;
        out.push_str(&format!(
            "File{n}={}\nTitle{n}={}\nLength{n}={secs}\n",
            entry_path(track, path, relative),
            clean_single_line(&track.title)
        ));
    }
    out.push_str(&format!("NumberOfEntries={}\nVersion=2\n", tracks.len()));
    out
}

fn query_playlist_tracks(lib: &Library, playlist_id: i64) -> Result<Vec<Track>> {
    let sql = format!(
        "SELECT {} FROM playlist_items i JOIN tracks t ON t.id = i.track_id \
         WHERE i.playlist_id = ?1 ORDER BY i.position, i.rowid",
        TRACK_COLUMNS
    );
    let mut stmt = lib.conn.prepare(&sql).map_err(schema::db)?;
    let rows = stmt
        .query_map(params![playlist_id], map_track)
        .map_err(schema::db)?;
    let mut tracks = Vec::new();
    for row in rows {
        tracks.push(row.map_err(schema::db)?);
    }
    Ok(tracks)
}

impl Library {
    /// Export a local playlist to `.m3u8` / `.m3u` or `.pls`.
    ///
    /// Format is chosen by `path`'s extension. `relative = true` writes paths
    /// relative to the output file's directory. Parent directories are
    /// created when missing.
    pub fn export_playlist_file(
        &self,
        playlist_id: i64,
        path: &Path,
        relative: bool,
    ) -> Result<ExportReport> {
        let format = detect_export_format(path)?;
        let tracks = query_playlist_tracks(self, playlist_id)?;
        let total = tracks.len();
        let local: Vec<Track> = tracks
            .into_iter()
            .filter(|track| track.source == SourceKind::Local && track.playback_path().is_some())
            .collect();
        let skipped_remote = total.saturating_sub(local.len());
        let text = match format {
            PlaylistFormat::M3u => render_m3u8(&local, path, relative),
            PlaylistFormat::Pls => render_pls(&local, path, relative),
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                MError::Other(format!("无法创建导出目录 {}：{e}", parent.display()))
            })?;
        }
        std::fs::write(path, text)
            .map_err(|e| MError::Other(format!("写入歌单 {} 失败：{e}", path.display())))?;
        Ok(ExportReport {
            path: path.to_path_buf(),
            exported: local.len(),
            skipped_remote,
        })
    }

    /// Export the currently open playlist or a chosen playlist's tracks from
    /// preloaded rows (UI convenience when tracks are already in memory).
    pub fn export_tracks_to_file(
        &self,
        tracks: &[Track],
        path: &Path,
        relative: bool,
    ) -> Result<ExportReport> {
        let format = detect_export_format(path)?;
        let local: Vec<Track> = tracks
            .iter()
            .filter(|track| track.source == SourceKind::Local && track.playback_path().is_some())
            .cloned()
            .collect();
        let skipped_remote = tracks.len().saturating_sub(local.len());
        let text = match format {
            PlaylistFormat::M3u => render_m3u8(&local, path, relative),
            PlaylistFormat::Pls => render_pls(&local, path, relative),
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| MError::Other(format!("无法创建导出目录：{e}")))?;
        }
        std::fs::write(path, text).map_err(|e| MError::Other(format!("写入歌单失败：{e}")))?;
        Ok(ExportReport {
            path: path.to_path_buf(),
            exported: local.len(),
            skipped_remote,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist_import::parse_playlist_file;
    use mm_core::{AppPaths, TrackId};

    fn local_track(id: i64, path: &str, title: &str, dur_ms: u64) -> Track {
        Track {
            id: mm_core::TrackId(id),
            source: SourceKind::Local,
            path: Some(PathBuf::from(path)),
            title: title.to_string(),
            artist: "歌手".to_string(),
            duration_ms: dur_ms,
            ..Track::default()
        }
    }

    #[test]
    fn m3u8_and_pls_round_trip_through_import_parser() {
        let dir = tempfile::tempdir().expect("tempdir");
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("mkdir");
        for name in ["a.mp3", "b.mp3"] {
            std::fs::write(music.join(name), b"fake").expect("write audio");
        }
        let tracks = vec![
            local_track(1, &music.join("a.mp3").to_string_lossy(), "晴天", 269_000),
            local_track(2, &music.join("b.mp3").to_string_lossy(), "稻香", 223_000),
        ];
        let lib_paths = AppPaths::at(dir.path().join("home"));
        std::fs::create_dir_all(lib_paths.root()).expect("mkdir home");
        let mut lib = Library::open(&lib_paths).expect("open lib");
        let pl = lib.create_playlist("测试歌单").expect("playlist");
        for track in &tracks {
            let mut t = track.clone();
            crate::library::upsert_conn(&lib.conn, &mut t, 1).expect("upsert");
            let tid: i64 = lib
                .conn
                .query_row(
                    "SELECT id FROM tracks WHERE path = ?1",
                    params![track.path.as_ref().unwrap().to_string_lossy().as_ref()],
                    |r| r.get(0),
                )
                .expect("row id");
            crate::playlists::link_track(&lib.conn, pl.id, TrackId(tid), 1).expect("link");
        }
        // Insert one remote row to verify it is skipped.
        lib.conn
            .execute(
                "INSERT INTO tracks (path, title, source) VALUES ('remote:xyz', '云歌', 'remote')",
                [],
            )
            .expect("insert remote");
        let rid: i64 = lib.conn.last_insert_rowid();
        crate::playlists::link_track(&lib.conn, pl.id, TrackId(rid), 1).expect("link remote");

        for (file, expected_relative) in [("out.m3u8", true), ("out.pls", true), ("abs.m3u", false)]
        {
            let out_path = dir.path().join("exports").join(file);
            let report = lib
                .export_playlist_file(pl.id, &out_path, expected_relative)
                .expect("export");
            assert_eq!(report.exported, 2);
            assert_eq!(report.skipped_remote, 1);
            let parsed = parse_playlist_file(&out_path).expect("parse exported");
            assert_eq!(parsed.entries.len(), 2, "{file}");
            assert_eq!(
                parsed.entries[0].path,
                normalize_lexical(&music.join("a.mp3")),
                "{file}"
            );
            assert_eq!(
                parsed.entries[1].path,
                normalize_lexical(&music.join("b.mp3")),
                "{file}"
            );
        }
        let _ = AppPaths::at(dir.path().join("home"));
    }

    #[test]
    fn relative_to_handles_nested_and_unrelated_paths() {
        let rel = relative_to(Path::new("/a/b/c/song.mp3"), Path::new("/a/b/d"));
        assert_eq!(rel, PathBuf::from("../c/song.mp3"));
        assert_eq!(
            relative_to(Path::new("rel/song.mp3"), Path::new("rel")),
            PathBuf::from("song.mp3")
        );
    }
}
