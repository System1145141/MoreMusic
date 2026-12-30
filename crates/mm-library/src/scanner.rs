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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use lofty::file::TaggedFileExt;
use lofty::prelude::{Accessor, AudioFile};
use lofty::tag::ItemKey;
use mm_core::{LibrarySettings, Result, Track, cue_track_key};
use rusqlite::Connection;
use rusqlite::params;
use walkdir::WalkDir;

use crate::cue::{CueSheet, parse_cue_file};
use crate::hash::sha1_hex;
use crate::library::{Library, stored_stat, upsert_conn};
use crate::lyrics_index::{delete_lyrics_conn, ensure_lyrics_indexed_conn, index_lyrics_conn};
use crate::schema;
use crate::time;

/// How many files are indexed per transaction.
pub const BATCH_SIZE: usize = 500;

/// How often the progress callback fires (in files seen).
pub const PROGRESS_EVERY: u64 = 50;

/// Extensions indexed when the settings list is empty.
///
/// This is the decoder's single source of truth (`mm_core::formats`): every
/// default extension is a format symphonia actually decodes, and APE/DSF/WV/
/// Opus are rejected instead of being scanned into unplayable rows.
pub const DEFAULT_EXTENSIONS: &[&str] = mm_core::formats::DECODABLE_EXTENSIONS;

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
    /// Non-fatal warnings, in walk order (for example a CUE sheet decoded
    /// through a legacy encoding or with lossy UTF-8 fallback).
    pub warnings: Vec<ScanError>,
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
        let warning_part = if self.warnings.is_empty() {
            String::new()
        } else {
            format!("，警告 {}", self.warnings.len())
        };
        format!(
            "扫描完成：{} 个文件，新增/更新 {}，跳过 {}，移除 {}，错误 {}{warning_part}（{:.1}s）",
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
    let requested_roots = if roots.is_empty() {
        &settings.roots
    } else {
        roots
    };
    let roots: Vec<_> = requested_roots
        .iter()
        .map(|root| lexical_abs(root))
        .collect();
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

    // CUE sheets: discover them up front so (a) their image files are skipped as
    // standalone tracks and (b) the virtual tracks can be (re)indexed after the
    // audio walk. A broken sheet is reported like any other scan error and never
    // aborts the scan.
    let mut cue_plans: Vec<PlannedCue> = Vec::new();
    let mut referenced_images: HashSet<PathBuf> = HashSet::new();
    for cue_path in find_cue_files(&roots, settings) {
        let outcome = plan_cue_file(&cue_path);
        report.errors.extend(outcome.errors);
        report.warnings.extend(outcome.warnings);
        if let Some(plan) = outcome.plan {
            for image in &plan.referenced_images {
                referenced_images.insert(image.clone());
            }
            cue_plans.push(plan);
        }
    }

    // One transaction per batch; `unchecked_transaction` only needs &Connection.
    let mut tx = conn.unchecked_transaction().map_err(schema::db)?;
    let mut pending = 0usize;
    let mut walked: Vec<PathBuf> = Vec::new();
    let mut inaccessible = Vec::new();

    for (root, requested) in roots.iter().zip(requested_roots) {
        if let Err(err) = root.metadata() {
            inaccessible.push(root.clone());
            report.errors.push(ScanError {
                path: root.clone(),
                message: if err.kind() == std::io::ErrorKind::NotFound {
                    "目录不存在".to_string()
                } else {
                    format!("无法访问目录：{err}")
                },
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
                    let path = err.path().unwrap_or(root).to_path_buf();
                    inaccessible.push(path.clone());
                    report.errors.push(ScanError {
                        path,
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
            // A CUE image is represented by its virtual tracks, never as a
            // second whole-file row. Only retire that row after a successful read.
            if referenced_images.contains(&normalized_path_key(&path)) {
                report.seen += 1;
                report.skipped += 1;
                maybe_progress(progress, &report, &path);
                continue;
            }
            if !has_supported_extension(&path, &extensions) {
                continue;
            }

            report.seen += 1;
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) => {
                    inaccessible.push(path.clone());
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

            // Only an explicit re-scan in the old spelling supplies a candidate.
            // Never search arbitrary relative rows by suffix or basename.
            if requested.is_relative()
                && let Ok(tail) = path.strip_prefix(root)
            {
                reconcile_scan_key(&tx, &requested.join(tail), &path, size, mtime)?;
            }

            // Incremental skip: unchanged size and mtime means nothing to do.
            let key = path.to_string_lossy().to_string();
            match stored_stat(&tx, &key) {
                Ok(Some(stat)) if stat.file_size == size && stat.mtime_ns == mtime => {
                    // Embedded-lyrics index: a file skipped as unchanged may still
                    // need its cache row after the setting was switched on (or
                    // after an upgrade from schema v4). Only a missing row costs
                    // a tag read; an already indexed file is a single lookup.
                    if settings.index_embedded_lyrics
                        && let Err(err) =
                            ensure_lyrics_indexed_conn(&tx, &key, &path, time::now_ms())
                    {
                        report.errors.push(ScanError {
                            path: path.clone(),
                            message: format!("内嵌歌词索引失败：{err}"),
                        });
                    }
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

            let now = time::now_ms();
            match upsert_conn(&tx, &mut track, now) {
                Ok(track_id) => {
                    report.indexed += 1;
                    pending += 1;
                    // Changed/new file: refresh or drop the embedded-lyrics cache
                    // so a file edit can never leave stale lyrics behind.
                    let lyric_result = if settings.index_embedded_lyrics {
                        index_lyrics_conn(&tx, track_id.0, &path, now)
                    } else {
                        delete_lyrics_conn(&tx, track_id.0)
                    };
                    if let Err(err) = lyric_result {
                        report.errors.push(ScanError {
                            path: path.clone(),
                            message: format!("内嵌歌词索引失败：{err}"),
                        });
                    }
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

    // Index (or refresh) the virtual tracks of every discovered CUE sheet.
    if !cue_plans.is_empty() {
        let now = time::now_ms();
        let tx = conn.unchecked_transaction().map_err(schema::db)?;
        for plan in &cue_plans {
            let outcome = index_planned_cue(&tx, plan, &covers_dir, now);
            report.indexed += outcome.indexed as u64;
            report.seen += outcome.indexed as u64;
            report.errors.extend(outcome.errors);
        }
        tx.commit().map_err(schema::db)?;
    }

    // Prune only inside the roots we actually walked: files deleted while the
    // library was closed leave the rows behind, and nothing else may be touched.
    if settings.prune_missing && !walked.is_empty() {
        match crate::library::prune_missing_conn(conn, &walked, &inaccessible) {
            Ok(pruned) => {
                report.removed = pruned.removed;
                report.errors.extend(pruned.errors);
            }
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

/// Lower-case decodable extension whitelist from the settings (defaults when
/// empty). Custom extensions that this build cannot decode are rejected with a
/// warning (and reported by the Settings screen) instead of indexing files the
/// player would fail to open.
pub(crate) fn normalised_extensions(settings: &LibrarySettings) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    for raw in &settings.extensions {
        let Some(ext) = mm_core::formats::normalise_extension(raw) else {
            continue;
        };
        if mm_core::formats::is_decodable_extension(&ext) {
            if !list.contains(&ext) {
                list.push(ext);
            }
        } else if !rejected.contains(&ext) {
            rejected.push(ext);
        }
    }
    if let Some(message) = mm_core::formats::rejection_message(&rejected) {
        tracing::warn!(%message, "ignoring unsupported scan extensions");
    }
    if list.is_empty() {
        list = mm_core::formats::decodable_extensions();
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

/// Older scans stored the literal relative walk path. Require the original
/// file stat as well as the same resolved file. If either is unavailable or
/// has changed, keep the old row and all its links untouched.
fn reconcile_scan_key(
    tx: &rusqlite::Transaction<'_>,
    legacy: &Path,
    path: &Path,
    size: i64,
    mtime: i64,
) -> Result<()> {
    use rusqlite::OptionalExtension;
    if size == 0 || mtime == 0 {
        return Ok(());
    }
    let find = |p: &Path| {
        tx.query_row(
            "SELECT id FROM tracks WHERE path = ?1 AND source = 'local' AND cue_path IS NULL
         AND audio_path IS NULL AND file_size = ?2 AND mtime_ns = ?3",
            params![p.to_string_lossy().as_ref(), size, mtime],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(schema::db)
    };
    let Some(old) = find(legacy)? else {
        return Ok(());
    };
    let (Ok(a), Ok(b)) = (legacy.canonicalize(), path.canonicalize()) else {
        return Ok(());
    };
    if a != b {
        return Ok(());
    }
    let Some(current) = find(path)? else {
        // The normal case: upgrade in place. A conflicting, unverified
        // absolute row must not be overwritten.
        tx.execute(
            "UPDATE OR IGNORE tracks SET path = ?1 WHERE id = ?2",
            params![path.to_string_lossy().as_ref(), old],
        )
        .map_err(schema::db)?;
        return Ok(());
    };

    // A playlist import may already have created the absolute row. Keep its
    // id and preserve every distinct playlist membership, order and play.
    for sql in [
        "UPDATE OR IGNORE playlist_items SET track_id = ?1 WHERE track_id = ?2",
        "UPDATE OR IGNORE favorites SET track_id = ?1 WHERE track_id = ?2",
        "UPDATE history SET track_id = ?1 WHERE track_id = ?2",
        "UPDATE OR IGNORE track_lyrics SET track_id = ?1 WHERE track_id = ?2",
        "UPDATE tracks SET rating = max(rating, (SELECT rating FROM tracks WHERE id = ?2)),
            added_at = min(added_at, (SELECT added_at FROM tracks WHERE id = ?2)),
            play_count = play_count + (SELECT play_count FROM tracks WHERE id = ?2)
            WHERE id = ?1",
    ] {
        tx.execute(sql, params![current, old]).map_err(schema::db)?;
    }
    tx.execute("DELETE FROM tracks WHERE id = ?1", [old])
        .map_err(schema::db)?;
    Ok(())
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
    let mut track = Track::local(lexical_abs(path));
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

/// True when `path` names a CUE sheet (case-insensitive).
pub fn is_cue_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cue"))
}

/// Absolute, lexically normalised path (never fails for missing files).
pub(crate) fn lexical_abs(path: &Path) -> PathBuf {
    crate::playlist_import::absolute_base(path)
}

/// Stable comparison key for a filesystem path: canonical when it exists,
/// otherwise the lexically absolute form.
pub(crate) fn normalized_path_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical_abs(path))
}

/// One CUE sheet with its resolvable audio tracks and referenced images.
#[derive(Debug, Clone)]
struct PlannedCue {
    /// Absolute .cue path.
    cue_path: PathBuf,
    /// Parsed sheet (metadata fallbacks).
    sheet: CueSheet,
    /// Indices into `sheet.tracks` of playable audio tracks + their image.
    items: Vec<(usize, PathBuf)>,
    /// Normalised paths of every image the sheet references (valid or not).
    referenced_images: Vec<PathBuf>,
    /// Never infer removal of an old segment from an unreadable image.
    failed_images: HashSet<PathBuf>,
}

/// Result of planning one CUE sheet: the plan (always present when the sheet
/// parsed, even with zero playable tracks so stale rows can be dropped) plus
/// per-track errors.
struct CuePlanOutcome {
    plan: Option<PlannedCue>,
    errors: Vec<ScanError>,
    warnings: Vec<ScanError>,
}

/// Resolve one track's FILE relative to the sheet directory.
fn resolve_cue_image(cue_path: &Path, file: &str) -> PathBuf {
    let dir = cue_path.parent().unwrap_or_else(|| Path::new("."));
    lexical_abs(&dir.join(file))
}

/// Walk `roots` for `.cue` files, honouring hidden/symlink settings.
fn find_cue_files(roots: &[PathBuf], settings: &LibrarySettings) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in roots {
        if !root.exists() {
            continue;
        }
        let mut walker = WalkDir::new(root)
            .follow_links(settings.follow_symlinks)
            .into_iter();
        while let Some(entry) = walker.next() {
            let Ok(entry) = entry else {
                continue;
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
            if entry.file_type().is_file() && is_cue_file(entry.path()) {
                found.push(entry.path().to_path_buf());
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Parse one sheet and validate its image files (without touching the DB).
fn plan_cue_file(cue_path: &Path) -> CuePlanOutcome {
    let cue_abs = lexical_abs(cue_path);
    let sheet = match parse_cue_file(cue_path) {
        Ok(sheet) => sheet,
        Err(err) => {
            return CuePlanOutcome {
                plan: None,
                errors: vec![ScanError {
                    path: cue_path.to_path_buf(),
                    message: format!("CUE 解析失败：{err}"),
                }],
                warnings: Vec::new(),
            };
        }
    };
    let warnings = sheet
        .decoding_warning()
        .map(|message| ScanError {
            path: cue_path.to_path_buf(),
            message,
        })
        .into_iter()
        .collect();
    let mut items = Vec::new();
    let mut referenced_images = Vec::new();
    let mut errors = Vec::new();
    let mut failed_images = HashSet::new();
    for (index, track) in sheet.tracks.iter().enumerate() {
        if !track.is_audio {
            continue;
        }
        let image = resolve_cue_image(&cue_abs, &track.file);
        let is_decodable = image
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(mm_core::formats::is_decodable_extension);
        if !is_decodable {
            failed_images.insert(image.clone());
            let ext = image
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_else(|| "无扩展名".to_string());
            let detail = mm_core::formats::unsupported_reason(&ext)
                .map(|reason| format!("（{reason}）"))
                .unwrap_or_default();
            errors.push(ScanError {
                path: cue_path.to_path_buf(),
                message: format!(
                    "CUE 第 {} 轨的镜像格式不支持解码：{}（{ext}）{detail}",
                    track.number,
                    image.display()
                ),
            });
            continue;
        }
        if let Err(err) = image.metadata().and_then(|meta| {
            if meta.is_file() {
                Ok(())
            } else {
                Err(std::io::Error::other("不是文件"))
            }
        }) {
            if failed_images.insert(image.clone()) {
                errors.push(ScanError {
                    path: cue_path.to_path_buf(),
                    message: format!(
                        "CUE 第 {} 轨的镜像文件不存在或无法访问：{}（{err}）",
                        track.number,
                        image.display()
                    ),
                });
            }
            continue;
        }
        let key = normalized_path_key(&image);
        if !referenced_images.contains(&key) {
            referenced_images.push(key);
        }
        items.push((index, image));
    }
    CuePlanOutcome {
        plan: Some(PlannedCue {
            cue_path: cue_abs,
            sheet,
            items,
            referenced_images,
            failed_images,
        }),
        errors,
        warnings,
    }
}

/// Upsert the virtual tracks of one planned sheet and delete stale rows that
/// came from the same sheet before (track removed/renumbered, image gone).
fn index_planned_cue(
    conn: &Connection,
    plan: &PlannedCue,
    covers_dir: &Path,
    now: i64,
) -> CueIndexOutcome {
    let mut outcome = CueIndexOutcome::default();
    let mut bases: HashMap<PathBuf, Option<Track>> = HashMap::new();
    let mut failed_images = plan.failed_images.clone();
    let mut keep_keys: HashSet<String> = HashSet::new();
    let cue_text = plan.cue_path.to_string_lossy().to_string();
    for (index, image) in &plan.items {
        let track = &plan.sheet.tracks[*index];
        if !bases.contains_key(image) {
            let base = match read_track(image, covers_dir) {
                Ok(track) => Some(track),
                Err(message) => {
                    if failed_images.insert(image.clone()) {
                        outcome.errors.push(ScanError {
                            path: plan.cue_path.clone(),
                            message: format!("读取 CUE 镜像失败（{}）：{message}", image.display()),
                        });
                    }
                    None
                }
            };
            bases.insert(image.clone(), base);
        }
        let Some(base) = bases.get(image).and_then(|b| b.as_ref()) else {
            continue;
        };
        let key = cue_track_key(image, track.number);
        keep_keys.insert(key.clone());
        let mut virtual_track = virtual_track_from_cue(base, plan, track, image);
        virtual_track.path = Some(PathBuf::from(&key));
        match upsert_conn(conn, &mut virtual_track, now) {
            Ok(id) => {
                if let Err(err) = conn.execute(
                    "DELETE FROM tracks WHERE path = ?1 AND cue_path IS NULL AND source = 'local'",
                    params![image.to_string_lossy().as_ref()],
                ) {
                    outcome.errors.push(ScanError {
                        path: image.clone(),
                        message: format!("清理 CUE 镜像单曲行失败：{err}"),
                    });
                }
                if outcome.first_id.is_none() {
                    outcome.first_id = Some(id);
                }
                outcome.indexed += 1;
            }
            Err(err) => outcome.errors.push(ScanError {
                path: plan.cue_path.clone(),
                message: format!("写入 CUE 虚拟曲目失败：{err}"),
            }),
        }
    }
    // Drop rows this sheet produced before that are no longer generated.
    let existing: Vec<(String, String)> = {
        let mut stmt = match conn.prepare("SELECT path, audio_path FROM tracks WHERE cue_path = ?1")
        {
            Ok(stmt) => stmt,
            Err(err) => {
                outcome.errors.push(ScanError {
                    path: plan.cue_path.clone(),
                    message: err.to_string(),
                });
                return outcome;
            }
        };
        let rows = stmt.query_map(params![cue_text], |row| Ok((row.get(0)?, row.get(1)?)));
        match rows {
            Ok(rows) => rows.filter_map(|row| row.ok()).collect(),
            Err(err) => {
                outcome.errors.push(ScanError {
                    path: plan.cue_path.clone(),
                    message: err.to_string(),
                });
                Vec::new()
            }
        }
    };
    for (path, image) in existing {
        if !failed_images.contains(Path::new(&image))
            && !keep_keys.contains(&path)
            && let Err(err) = conn.execute("DELETE FROM tracks WHERE path = ?1", params![path])
        {
            outcome.errors.push(ScanError {
                path: plan.cue_path.clone(),
                message: format!("清理过期 CUE 虚拟曲目失败：{err}"),
            });
        }
    }
    outcome
}

/// Metrics/errors of indexing one CUE sheet.
#[derive(Debug, Default)]
struct CueIndexOutcome {
    indexed: usize,
    first_id: Option<mm_core::TrackId>,
    errors: Vec<ScanError>,
}

/// Build the `Track` row of one CUE virtual track from the image's base tags.
fn virtual_track_from_cue(
    base: &Track,
    plan: &PlannedCue,
    track: &crate::cue::CueTrack,
    image: &Path,
) -> Track {
    let sheet = &plan.sheet;
    let mut out = base.clone();
    out.id = mm_core::TrackId::NONE;
    out.source = mm_core::SourceKind::Local;
    out.audio_path = Some(image.to_path_buf());
    out.cue_path = Some(plan.cue_path.clone());
    let pregap_ms = track.playback_pregap_ms(&plan.sheet);
    out.segment_start_ms = track.start_ms;
    out.segment_end_ms = track.end_ms;
    out.segment_pregap_ms = pregap_ms;
    out.duration_ms = match track.end_ms {
        Some(end) => pregap_ms + end.saturating_sub(track.start_ms),
        None if base.duration_ms > 0 => pregap_ms + base.duration_ms.saturating_sub(track.start_ms),
        None => pregap_ms,
    };
    out.title = track
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| track.effective_title());
    if let Some(performer) = track
        .performer_or(sheet)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.artist = performer.to_string();
    }
    if let Some(album) = track
        .album_or(sheet)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.album = album.to_string();
    }
    if let Some(sheet_performer) = sheet.performer.as_deref().map(str::trim)
        && !sheet_performer.is_empty()
    {
        out.album_artist = sheet_performer.to_string();
    } else if out.album_artist.is_empty() {
        out.album_artist.clone_from(&out.artist);
    }
    out.track_no = Some(track.number);
    if let Some(year) = sheet
        .date
        .as_deref()
        .and_then(|date| date.get(..4))
        .and_then(|year| year.parse::<i32>().ok())
        .filter(|year| (1000..=9999).contains(year))
    {
        out.year = Some(year);
    }
    if let Some(genre) = sheet
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|genre| !genre.is_empty())
    {
        out.genre = Some(genre.to_string());
    }
    out.format = image
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .or(out.format);
    out
}

/// Index (or refresh) one `.cue` sheet into the library. Used by the watcher
/// when a sheet or its image changes. Returns the first virtual track id.
pub fn index_cue_file(lib: &mut Library, cue_path: &Path) -> Result<Option<mm_core::TrackId>> {
    let outcome = plan_cue_file(cue_path);
    let errors = outcome.errors;
    let Some(plan) = outcome.plan else {
        let message = errors
            .first()
            .map(|err| err.message.clone())
            .unwrap_or_else(|| "CUE 解析失败".to_string());
        return Err(mm_core::MError::Other(message));
    };
    let covers_dir = lib.paths().covers_dir();
    std::fs::create_dir_all(&covers_dir)?;
    let tx = lib.conn().unchecked_transaction().map_err(schema::db)?;
    let result = index_planned_cue(&tx, &plan, &covers_dir, time::now_ms());
    tx.commit().map_err(schema::db)?;
    if let Some(error) = errors.first().or_else(|| result.errors.first()) {
        return Err(mm_core::MError::Other(error.message.clone()));
    }
    Ok(result.first_id)
}

/// If `image_path` is referenced by a `.cue` sheet in the same directory, return
/// that sheet (used by the watcher to re-index the virtual tracks instead of
/// creating a standalone row for the image).
pub fn cue_referencing_image(image_path: &Path) -> Option<PathBuf> {
    let parent = image_path.parent()?;
    let target = normalized_path_key(image_path);
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_cue_file(&path) {
            continue;
        }
        let Ok(sheet) = parse_cue_file(&path) else {
            continue;
        };
        let cue_abs = lexical_abs(&path);
        for track in &sheet.tracks {
            if !track.is_audio {
                continue;
            }
            let image = resolve_cue_image(&cue_abs, &track.file);
            if normalized_path_key(&image) == target {
                return Some(path);
            }
        }
    }
    None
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
    fn default_extensions_match_the_decodable_format_matrix() {
        let defaults = default_extensions();
        assert_eq!(defaults, mm_core::formats::decodable_extensions());
        for unsupported in ["ape", "dsf", "wv", "opus"] {
            assert!(
                !defaults.contains(&unsupported.to_string()),
                "{unsupported} must not be scanned by default"
            );
        }
        assert!(defaults.contains(&"aiff".to_string()));
        assert!(defaults.contains(&"mp3".to_string()));
    }

    #[test]
    fn custom_unplayable_extensions_are_rejected_at_scan_time() {
        let mut settings = LibrarySettings {
            extensions: vec![
                "FLAC".to_string(),
                ".ape".to_string(),
                "opus".to_string(),
                "wv".to_string(),
                "flac".to_string(),
            ],
            ..LibrarySettings::default()
        };
        assert_eq!(normalised_extensions(&settings), vec!["flac".to_string()]);
        // Rejecting everything falls back to defaults rather than scanning nothing.
        settings.extensions = vec!["ape".to_string(), "dsf".to_string()];
        assert_eq!(
            normalised_extensions(&settings),
            mm_core::formats::decodable_extensions()
        );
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
