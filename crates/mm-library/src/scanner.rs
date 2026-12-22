//! Filesystem scanner: walk the library roots, read tags and index tracks.
//!
//! Design notes:
//! * one failure never aborts a scan — every per-file problem lands in
//!   [ScanReport::errors];
//! * tracks are committed in batches of [BATCH_SIZE] inside one transaction, so a
//!   huge library does not hold a write lock for minutes;
//! * unchanged files (same size and mtime) are skipped without touching lofty;
//! * after a walk the rows whose file disappeared from the walked roots are
//!   pruned, so deleting a song also removes it from the library;
//! * covers are cached content-addressed as `covers/<sha1(jpeg bytes)>.jpg`, so
//!   the same image is stored once and two different covers of one album never
//!   overwrite each other.

use std::path::{Path, PathBuf};
use std::time::Instant;

use lofty::file::TaggedFileExt;
use lofty::prelude::{Accessor, AudioFile};
use lofty::tag::ItemKey;
use mm_core::{LibrarySettings, Result, Track};
use rusqlite::params;
use walkdir::WalkDir;

use crate::hash::sha1_hex;
use crate::library::{Library, stored_stat, upsert_conn};
use crate::schema;
use crate::time;

/// How many files are indexed per transaction.
pub const BATCH_SIZE: usize = 500;

/// How often the progress callback fires (in files seen).
pub const PROGRESS_EVERY: u64 = 50;

/// Extensions indexed when the settings list is empty.
pub const DEFAULT_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "m4a", "aac", "ogg", "opus", "wav", "wv", "ape", "dsf", "aiff",
];

/// Live progress of a running scan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanProgress {
    /// Audio files visited so far.
    pub seen: u64,
    /// Files inserted or updated.
    pub indexed: u64,
    /// Files skipped (unchanged, too short or unsupported).
    pub skipped: u64,
    /// Files that failed to read.
    pub errors: u64,
    /// File currently being processed.
    pub current: Option<PathBuf>,
}

/// One per-file failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanError {
    /// File that failed.
    pub path: PathBuf,
    /// Why it failed (lofty/io message).
    pub message: String,
}

/// Result of one scan run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Roots that were walked.
    pub roots: Vec<PathBuf>,
    /// Audio files visited.
    pub seen: u64,
    /// Files inserted or updated.
    pub indexed: u64,
    /// Files skipped.
    pub skipped: u64,
    /// Tracks deleted because their file is gone (only inside the walked roots).
    pub removed: u64,
    /// Every per-file failure, in walk order.
    pub errors: Vec<ScanError>,
    /// Start time (Unix milliseconds).
    pub started_at: i64,
    /// Finish time (Unix milliseconds).
    pub finished_at: i64,
    /// Wall-clock duration.
    pub duration_ms: u64,
}

impl ScanReport {
    /// Number of per-file failures.
    pub fn error_count(&self) -> usize {
        self.errors.len()
    }

    /// True when nothing failed.
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
    }

    /// One-line summary for logs and the status bar.
    pub fn summary(&self) -> String {
        format!(
            "扫描完成：{} 个文件，新增/更新 {}，跳过 {}，移除 {}，错误 {}（{:.1}s）",
            self.seen,
            self.indexed,
            self.skipped,
            self.removed,
            self.errors.len(),
            self.duration_ms as f64 / 1000.0
        )
    }
}

/// Walk `roots` (or `settings.roots` when empty) and index every supported file.
pub fn scan(
    lib: &mut Library,
    roots: &[PathBuf],
    settings: &LibrarySettings,
    progress: &dyn Fn(ScanProgress),
) -> Result<ScanReport> {
    let roots: Vec<PathBuf> = if roots.is_empty() {
        settings.roots.clone()
    } else {
        roots.to_vec()
    };
    let started_at = time::now_ms();
    let started = Instant::now();
    let covers_dir = lib.paths().covers_dir();
    std::fs::create_dir_all(&covers_dir)?;

    let conn = lib.conn();
    let label = roots
        .iter()
        .map(|r| r.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(";");
    conn.execute(
        "INSERT INTO scans (root, started_at, finished_at, files_seen, files_indexed, errors) \
         VALUES (?1, ?2, NULL, 0, 0, 0)",
        params![label, started_at],
    )
    .map_err(schema::db)?;
    let scan_id = conn.last_insert_rowid();

    let mut report = ScanReport {
        roots: roots.clone(),
        started_at,
        ..ScanReport::default()
    };
    let extensions = normalised_extensions(settings);

    // One transaction per batch; `unchecked_transaction` only needs &Connection.
    let mut tx = conn.unchecked_transaction().map_err(schema::db)?;
    let mut pending = 0usize;
    let mut walked: Vec<PathBuf> = Vec::new();

    for root in &roots {
        if !root.exists() {
            report.errors.push(ScanError {
                path: root.clone(),
                message: "目录不存在".to_string(),
            });
            continue;
        }
        walked.push(root.clone());
        let mut walker = WalkDir::new(root)
            .follow_links(settings.follow_symlinks)
            .into_iter();
        loop {
            let entry = match walker.next() {
                None => break,
                Some(Ok(entry)) => entry,
                Some(Err(err)) => {
                    report.errors.push(ScanError {
                        path: err
                            .path()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(|| root.clone()),
                        message: err.to_string(),
                    });
                    continue;
                }
            };
            if entry.depth() == 0 {
                continue;
            }
            if settings.ignore_hidden && is_hidden(&entry) {
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                continue;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path().to_path_buf();
            if !has_supported_extension(&path, &extensions) {
                continue;
            }

            report.seen += 1;
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) => {
                    report.errors.push(ScanError {
                        path: path.clone(),
                        message: err.to_string(),
                    });
                    maybe_progress(progress, &report, &path);
                    continue;
                }
            };
            let size = i64::try_from(meta.len()).unwrap_or(0);
            let mtime = modified_ns(&meta);

            // Incremental skip: unchanged size and mtime means nothing to do.
            let key = path.to_string_lossy().to_string();
            match stored_stat(&tx, &key) {
                Ok(Some(stat)) if stat.file_size == size && stat.mtime_ns == mtime => {
                    report.skipped += 1;
                    maybe_progress(progress, &report, &path);
                    continue;
                }
                Ok(_) => {}
                Err(err) => {
                    report.errors.push(ScanError {
                        path: path.clone(),
                        message: err.to_string(),
                    });
                }
            }

            let mut track = match read_track(&path, &covers_dir) {
                Ok(track) => track,
                Err(message) => {
                    report.errors.push(ScanError {
                        path: path.clone(),
                        message,
                    });
                    maybe_progress(progress, &report, &path);
                    continue;
                }
            };
            if settings.min_duration_secs > 0
                && track.duration_ms < u64::from(settings.min_duration_secs) * 1000
            {
                report.skipped += 1;
                maybe_progress(progress, &report, &path);
                continue;
            }

            match upsert_conn(&tx, &mut track, time::now_ms()) {
                Ok(_) => {
                    report.indexed += 1;
                    pending += 1;
                }
                Err(err) => report.errors.push(ScanError {
                    path: path.clone(),
                    message: err.to_string(),
                }),
            }
            if pending >= BATCH_SIZE {
                tx.commit().map_err(schema::db)?;
                tx = conn.unchecked_transaction().map_err(schema::db)?;
                pending = 0;
            }
            maybe_progress(progress, &report, &path);
        }
    }
    tx.commit().map_err(schema::db)?;

    // Prune only inside the roots we actually walked: files deleted while the
    // library was closed leave the rows behind, and nothing else may be touched.
    if settings.prune_missing && !walked.is_empty() {
        match crate::library::prune_missing_conn(conn, &walked) {
            Ok(pruned) => report.removed = pruned.removed,
            Err(err) => report.errors.push(ScanError {
                path: walked[0].clone(),
                message: format!("清理缺失文件失败：{err}"),
            }),
        }
    }

    report.finished_at = time::now_ms();
    report.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    conn.execute(
        "UPDATE scans SET finished_at = ?2, files_seen = ?3, files_indexed = ?4, errors = ?5 \
         WHERE id = ?1",
        params![
            scan_id,
            report.finished_at,
            report.seen as i64,
            report.indexed as i64,
            report.errors.len() as i64
        ],
    )
    .map_err(schema::db)?;

    let mut done = ScanProgress {
        seen: report.seen,
        indexed: report.indexed,
        skipped: report.skipped,
        errors: report.errors.len() as u64,
        current: None,
    };
    done.current = None;
    progress(done);
    tracing::info!(
        seen = report.seen,
        indexed = report.indexed,
        skipped = report.skipped,
        errors = report.errors.len(),
        ms = report.duration_ms,
        "library scan finished"
    );
    Ok(report)
}

/// Fire the progress callback at the documented interval.
fn maybe_progress(progress: &dyn Fn(ScanProgress), report: &ScanReport, current: &Path) {
    if report.seen.is_multiple_of(PROGRESS_EVERY) {
        progress(ScanProgress {
            seen: report.seen,
            indexed: report.indexed,
            skipped: report.skipped,
            errors: report.errors.len() as u64,
            current: Some(current.to_path_buf()),
        });
    }
}

/// The built-in audio extension whitelist as owned strings.
pub fn default_extensions() -> Vec<String> {
    DEFAULT_EXTENSIONS
        .iter()
        .map(|e| (*e).to_string())
        .collect()
}

/// Lower-case extension whitelist from the settings (defaults when empty).
pub(crate) fn normalised_extensions(settings: &LibrarySettings) -> Vec<String> {
    let mut list: Vec<String> = settings
        .extensions
        .iter()
        .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    if list.is_empty() {
        list = DEFAULT_EXTENSIONS
            .iter()
            .map(|e| (*e).to_string())
            .collect();
    }
    list
}

/// True when the path's extension is in the whitelist.
pub fn has_supported_extension(path: &Path, extensions: &[String]) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .is_some_and(|ext| extensions.contains(&ext))
}

/// True when the entry is hidden (dot-prefixed, or the Windows hidden attribute).
pub fn is_hidden(entry: &walkdir::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy();
    name.starts_with('.') || has_windows_hidden_attribute(entry)
}

/// True when a watched path is hidden relative to the library `roots`: any
/// dot-prefixed component below a root (so a file inside a `.hidden/` folder
/// counts too), or the Windows hidden attribute. Components above the root
/// (a temp dir like `/tmp/.tmpXXXX`) never count.
pub fn is_hidden_path(path: &Path, roots: &[PathBuf]) -> bool {
    let hidden = match roots.iter().find_map(|root| path.strip_prefix(root).ok()) {
        Some(relative) => relative
            .components()
            .any(|part| part.as_os_str().to_string_lossy().starts_with('.')),
        // No configured root covers the path (a watch opened explicitly): only
        // the file name is in scope; parent temp directories may be dot-dirs
        // without the file itself being hidden.
        None => path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with('.')),
    };
    if hidden {
        return true;
    }
    has_windows_hidden_path(path)
}

#[cfg(windows)]
fn has_windows_hidden_path(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    path.metadata()
        .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn has_windows_hidden_path(_path: &Path) -> bool {
    false
}

#[cfg(windows)]
fn has_windows_hidden_attribute(entry: &walkdir::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    entry
        .metadata()
        .is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn has_windows_hidden_attribute(_entry: &walkdir::DirEntry) -> bool {
    false
}

/// Modification time in nanoseconds (0 when unavailable).
fn modified_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i64)
}

/// Read tags and stream properties into a [Track] (no database access).
pub fn read_track(path: &Path, covers_dir: &Path) -> std::result::Result<Track, String> {
    let tagged = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let mut track = Track::local(path);
    track.format = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    let props = tagged.properties();
    track.duration_ms = u64::try_from(props.duration().as_millis()).unwrap_or(0);
    track.sample_rate = props.sample_rate();
    track.channels = props.channels();
    track.bitrate_kbps = props.audio_bitrate().or_else(|| props.overall_bitrate());

    let mut picture: Option<Vec<u8>> = None;
    if let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) {
        if let Some(title) = tag.title() {
            track.title = title.trim().to_string();
        }
        if let Some(artist) = tag.artist() {
            track.artist = artist.trim().to_string();
        }
        if let Some(album_artist) = tag.get_string(ItemKey::AlbumArtist) {
            track.album_artist = album_artist.trim().to_string();
        }
        if let Some(album) = tag.album() {
            track.album = album.trim().to_string();
        }
        track.track_no = tag.track();
        track.disc_no = tag.disk();
        track.year = tag
            .date()
            .map(|date| i32::from(date.year))
            .filter(|year| *year > 0);
        track.genre = tag
            .genre()
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty());
        if let Some(pic) = tag.pictures().first() {
            picture = Some(pic.data().to_vec());
        }
    }
    if track.album_artist.is_empty() {
        track.album_artist = track.artist.clone();
    }
    if track.title.trim().is_empty() {
        track.title = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".to_string());
    }
    if let Some(bytes) = picture {
        track.cover = write_cover(&bytes, &track.album, &track.artist, covers_dir);
    }
    Ok(track)
}

/// Cache name of a cover: `sha1(album + "" + artist)`.
pub fn cover_file_name(album: &str, artist: &str) -> String {
    format!("{}.jpg", sha1_hex(format!("{album}{artist}").as_bytes()))
}

/// Content-addressed cache name of a cover: `sha1(jpeg bytes)`.
///
/// Two tracks of one album with different embedded art now get different files
/// (the old album+artist key made them collide), and one image shared by many
/// tracks is stored exactly once.
pub fn cover_file_name_for(jpeg: &[u8]) -> String {
    format!("{}.jpg", sha1_hex(jpeg))
}

/// Store cover bytes under `covers/`, re-encoding to JPEG when possible.
///
/// The file name is the hash of the stored bytes. An existing legacy
/// `sha1(album + artist)` file is reused only when it holds exactly the same
/// image, so a stale or wrong cached cover is never served.
pub fn write_cover(bytes: &[u8], album: &str, artist: &str, covers_dir: &Path) -> Option<PathBuf> {
    if bytes.is_empty() {
        return None;
    }
    let payload = encode_cover(bytes)?;
    let dest = covers_dir.join(cover_file_name_for(&payload));
    if dest.exists() {
        return Some(dest);
    }
    let legacy = covers_dir.join(cover_file_name(album, artist));
    if legacy.exists()
        && let Ok(existing) = std::fs::read(&legacy)
        && existing == payload
    {
        return Some(legacy);
    }
    std::fs::create_dir_all(covers_dir).ok()?;
    if std::fs::write(&dest, payload).is_err() {
        return None;
    }
    Some(dest)
}

/// Re-encode cover art to JPEG q85 (undecodable JPEGs pass through untouched).
pub fn encode_cover(bytes: &[u8]) -> Option<Vec<u8>> {
    match image::load_from_memory(bytes) {
        Ok(dynamic) => {
            let rgb = dynamic.to_rgb8();
            let mut out = Vec::new();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85);
            encoder
                .encode_image(&image::DynamicImage::ImageRgb8(rgb))
                .ok()?;
            Some(out)
        }
        Err(_) if bytes.starts_with(&[0xFF, 0xD8]) => Some(bytes.to_vec()),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::AppPaths;

    #[test]
    fn extension_whitelist_is_case_insensitive() {
        let extensions = vec!["mp3".to_string(), "flac".to_string()];
        assert!(has_supported_extension(
            Path::new("a/b/TRACK.MP3"),
            &extensions
        ));
        assert!(has_supported_extension(
            Path::new("a/b/track.Flac"),
            &extensions
        ));
        assert!(!has_supported_extension(
            Path::new("a/b/track.txt"),
            &extensions
        ));
        assert!(!has_supported_extension(
            Path::new("a/b/noext"),
            &extensions
        ));
    }

    #[test]
    fn cover_names_depend_on_album_and_artist() {
        let a = cover_file_name("叶惠美", "周杰伦");
        let b = cover_file_name("叶惠美", "周杰倫");
        assert_ne!(a, b, "different artists must not collide");
        assert!(a.ends_with(".jpg"));
        assert_eq!(a.len(), 40 + 4);
    }

    #[test]
    fn writes_and_reuses_a_cover() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A 1x1 PNG is enough to exercise the decode/encode path.
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let first = write_cover(png, "Album", "Artist", dir.path()).expect("cover written");
        assert!(first.exists());
        let second = write_cover(png, "Album", "Artist", dir.path()).expect("reused");
        assert_eq!(first, second);
        assert!(write_cover(&[], "A", "B", dir.path()).is_none());
    }

    #[test]
    fn different_covers_of_one_album_get_different_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, b'c', b'o', b'v', b'e', b'r', b'-', b'a',
        ];
        let b: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, b'c', b'o', b'v', b'e', b'r', b'-', b'b',
        ];
        let first = write_cover(a, "叶惠美", "周杰伦", dir.path()).expect("a");
        let second = write_cover(b, "叶惠美", "周杰伦", dir.path()).expect("b");
        assert_ne!(first, second, "same album, different art");
        // The same image from another album/artist reuses one file.
        let again = write_cover(a, "七里香", "周杰伦", dir.path()).expect("again");
        assert_eq!(first, again);
        assert_eq!(
            cover_file_name_for(a),
            first.file_name().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn legacy_cover_files_are_reused_only_when_they_match() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bytes: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, b'l', b'e', b'g', b'a', b'c', b'y'];
        let legacy = dir.path().join(cover_file_name("Album", "Artist"));
        std::fs::write(&legacy, bytes).expect("legacy");
        let reused = write_cover(bytes, "Album", "Artist", dir.path()).expect("reuse");
        assert_eq!(reused, legacy, "identical legacy art is kept");

        let stale: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, b's', b't', b'a', b'l', b'e'];
        let fresh = write_cover(stale, "Album", "Artist", dir.path()).expect("fresh");
        assert_ne!(fresh, legacy, "a stale legacy file is never served");
        assert_ne!(
            std::fs::read(&fresh).expect("read"),
            std::fs::read(&legacy).expect("read")
        );
    }

    #[test]
    fn unreadable_file_reports_an_error_instead_of_panicking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = dir.path().join("fake.mp3");
        std::fs::write(&fake, b"definitely not an mp3").expect("write");
        let err = read_track(&fake, dir.path()).expect_err("garbage must fail");
        assert!(!err.is_empty());
    }

    #[test]
    fn missing_root_is_reported_but_does_not_abort() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        let mut lib = Library::open(&paths).expect("open");
        let settings = LibrarySettings::default();
        let roots = vec![dir.path().join("nope")];
        let report = scan(&mut lib, &roots, &settings, &|_| {}).expect("scan");
        assert_eq!(report.seen, 0);
        assert_eq!(report.error_count(), 1);
        assert!(report.errors[0].message.contains("目录不存在"));
    }
}
