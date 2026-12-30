//! M3U / M3U8 / PLS playlist import: parsing and indexing into the library.
//!
//! Parsing is purely local and never touches the network. Relative entries are
//! resolved lexically against the playlist file's own directory, so missing files
//! still yield a clean absolute path for the import report. Importing indexes
//! existing audio files (reusing rows that are already in the library) and creates
//! a fresh local playlist inside a single SQLite transaction.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

use mm_core::{MError, Playlist, Result, TrackId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::library::{Library, track_id_by_path, upsert_conn};
use crate::playlists::link_track;
use crate::schema;
use crate::{scanner, time};

/// Reason reported for remote URLs found in a playlist (they are never fetched).
const REMOTE_REASON: &str = "不支持网络地址（仅支持本地文件）";

/// A playlist file format supported by [Library::import_playlist_file].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaylistFormat {
    /// Extended M3U (`.m3u`, `.m3u8`).
    M3u,
    /// Winamp PLS (`[playlist]` INI-style).
    Pls,
}

impl PlaylistFormat {
    /// Detect the format from a file extension (case-insensitive).
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "m3u" | "m3u8" => Some(Self::M3u),
            "pls" => Some(Self::Pls),
            _ => None,
        }
    }
}

/// One usable entry parsed from a playlist file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    /// Path text as written in the file (trimmed, surrounding quotes stripped).
    pub raw: String,
    /// Absolute, lexically normalised path resolved against the playlist directory.
    pub path: PathBuf,
    /// Display title from `#EXTINF` or PLS `TitleN`, when the file supplied one.
    pub title: Option<String>,
    /// Duration supplied by the file in milliseconds (`#EXTINF` seconds or PLS `LengthN`).
    pub duration_ms: Option<u64>,
    /// 1-based line number of the entry in the source file.
    pub line: usize,
}

/// A record that looked like an entry but could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidEntry {
    /// 1-based line number of the record.
    pub line: usize,
    /// Raw text of the record (or a short description when it had no path).
    pub raw: String,
    /// Chinese reason why the record was skipped.
    pub reason: String,
}

/// Result of parsing an M3U/M3U8 or PLS playlist file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedEntries {
    /// Valid entries in file order, duplicate paths included.
    pub entries: Vec<ParsedEntry>,
    /// Records skipped as invalid (remote URL, empty path, malformed PLS row...).
    pub invalid: Vec<InvalidEntry>,
    /// Number of valid entries repeating the normalised path of an earlier entry.
    pub duplicate_count: usize,
    /// True when the bytes were not valid UTF-8 and were decoded lossily.
    pub lossy_utf8: bool,
}

impl ParsedEntries {
    /// Entries whose resolved path is not an existing regular file.
    pub fn missing(&self) -> Vec<&ParsedEntry> {
        self.entries.iter().filter(|e| !e.path.is_file()).collect()
    }

    /// Total recognised entries, including duplicates and invalid records.
    pub fn total_entries(&self) -> usize {
        self.entries.len() + self.invalid.len()
    }
}

/// One entry of an import that could not be added, with its reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingEntry {
    /// The string that also appears in [ImportReport::missing].
    pub entry: String,
    /// Chinese reason (file missing, unsupported extension, unreadable...).
    pub reason: String,
}

/// Outcome of [Library::import_playlist_file].
#[derive(Debug, Clone, PartialEq)]
pub struct ImportReport {
    /// The freshly created local playlist.
    pub playlist: Playlist,
    /// Entries recognised in the file (duplicates and missing included).
    pub total_entries: usize,
    /// Tracks actually linked into the playlist (reused rows included).
    pub added: usize,
    /// Entries skipped because their normalised path was already seen in the file.
    pub duplicates: usize,
    /// Paths or invalid records that could not be imported.
    pub missing: Vec<String>,
    /// Reasons matching [ImportReport::missing] one-to-one.
    pub missing_details: Vec<MissingEntry>,
}

impl ImportReport {
    /// One-line Chinese summary suitable for a toast or status bar.
    pub fn summary(&self) -> String {
        format!(
            "导入完成：新增歌单「{}」，{} 首，缺失 {}，重复 {}",
            self.playlist.name,
            self.added,
            self.missing.len(),
            self.duplicates
        )
    }
}

// ---------------------------------------------------------------- path helpers

/// Normalise `.` and `..` components lexically, without touching the filesystem.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(".."),
            },
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

/// Make `base_dir` absolute (using the process cwd when needed) and lexical.
pub(crate) fn absolute_base(base_dir: &Path) -> PathBuf {
    if base_dir.is_absolute() {
        normalize_lexical(base_dir)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => normalize_lexical(&cwd.join(base_dir)),
            Err(_) => normalize_lexical(base_dir),
        }
    }
}

/// On Unix, turn Windows-style backslashes into `/` so relative entries such as
/// `..\\music\\song.mp3` resolve; on Windows the native separator is kept.
fn normalise_separators(raw: &str) -> String {
    if cfg!(windows) {
        raw.to_string()
    } else {
        raw.replace('\\', "/")
    }
}

/// True when `raw` names an absolute path (Windows drive paths count on Unix).
fn is_absolute_entry(raw: &str) -> bool {
    #[cfg(windows)]
    {
        Path::new(raw).is_absolute()
    }
    #[cfg(not(windows))]
    {
        if Path::new(raw).is_absolute() {
            return true;
        }
        let bytes = raw.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\')
    }
}

/// Trim whitespace and strip matching surrounding single or double quotes.
fn strip_quotes(raw: &str) -> &str {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
    {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

/// True when text looks like a remote URL (`scheme://...` or protocol-relative).
fn is_remote_url(text: &str) -> bool {
    if let Some((scheme, _)) = text.split_once("://") {
        return scheme.len() >= 2
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    }
    text.starts_with("//")
}

/// Resolve a raw playlist path against `base_dir` (the playlist file's directory).
///
/// Relative paths are joined to `base_dir`; absolute paths are kept. Surrounding
/// quotes are stripped, and on Unix backslashes are treated as path separators so
/// Windows-style relative entries resolve too. The result is absolute and
/// lexically normalised, and no filesystem access is performed.
pub fn resolve_entry_path(raw: &str, base_dir: &Path) -> PathBuf {
    let cleaned = strip_quotes(raw);
    let converted = normalise_separators(cleaned);
    if is_absolute_entry(&converted) {
        return normalize_lexical(Path::new(&converted));
    }
    normalize_lexical(&absolute_base(base_dir).join(converted))
}

fn normalise_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn parse_duration_ms(value: &str) -> Option<u64> {
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(|secs| (secs * 1000.0).round() as u64)
}

// ---------------------------------------------------------------- M3U / M3U8

/// Parse M3U / M3U8 text. Relative entries are resolved against `base_dir`.
///
/// `#EXTM3U`, `#EXT-X-...` and plain `#` comment lines are skipped; `#EXTINF:`
/// supplies the optional title and duration for the next path line. Blank lines
/// are ignored, a leading UTF-8 BOM and CRLF/CR line endings are accepted, and
/// surrounding quotes are stripped. Remote URLs are reported in
/// [ParsedEntries::invalid] and never fetched.
pub fn parse_m3u(text: &str, base_dir: &Path) -> ParsedEntries {
    let normalised = normalise_newlines(text);
    let text = normalised.strip_prefix('\u{feff}').unwrap_or(&normalised);
    let mut parsed = ParsedEntries::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut pending_title: Option<String> = None;
    let mut pending_duration: Option<u64> = None;

    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('#') {
            if rest
                .get(..7)
                .is_some_and(|tag| tag.eq_ignore_ascii_case("EXTINF:"))
            {
                let (duration, title) = parse_extinf(&rest[7..]);
                pending_duration = duration;
                pending_title = title;
            }
            continue;
        }
        let title = pending_title.take();
        let duration_ms = pending_duration.take();
        let cleaned = strip_quotes(trimmed);
        if cleaned.is_empty() {
            parsed.invalid.push(InvalidEntry {
                line: line_no,
                raw: trimmed.to_string(),
                reason: "路径为空".to_string(),
            });
            continue;
        }
        if is_remote_url(cleaned) {
            parsed.invalid.push(InvalidEntry {
                line: line_no,
                raw: cleaned.to_string(),
                reason: REMOTE_REASON.to_string(),
            });
            continue;
        }
        let path = resolve_entry_path(cleaned, base_dir);
        let key = path.to_string_lossy().to_string();
        if !seen.insert(key) {
            parsed.duplicate_count += 1;
        }
        parsed.entries.push(ParsedEntry {
            raw: cleaned.to_string(),
            path,
            title,
            duration_ms,
            line: line_no,
        });
    }
    parsed
}

/// Split the part after `#EXTINF:` into `(duration_ms, title)`.
fn parse_extinf(meta: &str) -> (Option<u64>, Option<String>) {
    let (duration, title) = match meta.split_once(',') {
        Some((duration, title)) => (duration, Some(title)),
        None => (meta, None),
    };
    let duration_ms = parse_duration_ms(duration);
    let title = title
        .map(|title| title.trim().to_string())
        .filter(|title| !title.is_empty());
    (duration_ms, title)
}

// ------------------------------------------------------------------------ PLS

/// Parse Winamp PLS text (`[playlist]` section, case-insensitive).
///
/// `FileN` / `TitleN` / `LengthN` rows are grouped by their numeric `N` and
/// emitted in ascending numeric order regardless of the order in the file.
/// `NumberOfEntries`, `Version` and other unknown keys are ignored. Lines outside
/// `[playlist]`, blank lines and `;` / `#` comments are skipped. A `FileN` with
/// an empty path, an orphan `TitleN`/`LengthN` without `FileN`, or a remote URL
/// is reported in [ParsedEntries::invalid]. When the same index appears twice the
/// last `FileN`/`TitleN`/`LengthN` value wins; the same file under two different
/// indices is kept in [ParsedEntries::entries] and counted in
/// [ParsedEntries::duplicate_count].
pub fn parse_pls(text: &str, base_dir: &Path) -> ParsedEntries {
    #[derive(Default)]
    struct PlsRow {
        file: Option<String>,
        file_line: usize,
        file_raw: String,
        title: Option<String>,
        length_ms: Option<u64>,
        first_line: usize,
    }

    let normalised = normalise_newlines(text);
    let text = normalised.strip_prefix('\u{feff}').unwrap_or(&normalised);
    let mut parsed = ParsedEntries::default();
    let mut rows: BTreeMap<u64, PlsRow> = BTreeMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut in_section = false;

    for (index, line) in text.lines().enumerate() {
        let line_no = index + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let name = trimmed[1..trimmed.len() - 1].trim();
            in_section = name.eq_ignore_ascii_case("playlist");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            parsed.invalid.push(InvalidEntry {
                line: line_no,
                raw: trimmed.to_string(),
                reason: "不是有效的 key=value 行".to_string(),
            });
            continue;
        };
        let lower = key.trim().to_ascii_lowercase();
        let (prefix, number) = if let Some(rest) = lower.strip_prefix("file") {
            ("file", rest)
        } else if let Some(rest) = lower.strip_prefix("title") {
            ("title", rest)
        } else if let Some(rest) = lower.strip_prefix("length") {
            ("length", rest)
        } else {
            continue;
        };
        let Some(number) = parse_pls_index(number) else {
            continue;
        };
        let value = value.trim();
        let row = rows.entry(number).or_default();
        if row.first_line == 0 {
            row.first_line = line_no;
        }
        match prefix {
            "file" => {
                row.file = Some(strip_quotes(value).to_string());
                row.file_line = line_no;
                row.file_raw = trimmed.to_string();
            }
            "title" => {
                let title = strip_quotes(value).trim().to_string();
                row.title = if title.is_empty() { None } else { Some(title) };
            }
            _ => {
                row.length_ms = parse_duration_ms(value);
            }
        }
    }

    for (number, row) in rows {
        let PlsRow {
            file,
            file_line,
            file_raw,
            title,
            length_ms,
            first_line,
        } = row;
        let Some(file_text) = file else {
            parsed.invalid.push(InvalidEntry {
                line: first_line,
                raw: if file_raw.is_empty() {
                    format!("缺少 File{number}")
                } else {
                    file_raw
                },
                reason: format!("第 {number} 项缺少 File{number} 路径"),
            });
            continue;
        };
        let cleaned = strip_quotes(file_text.trim());
        if cleaned.is_empty() {
            parsed.invalid.push(InvalidEntry {
                line: file_line,
                raw: file_raw,
                reason: "文件路径为空".to_string(),
            });
            continue;
        }
        if is_remote_url(cleaned) {
            parsed.invalid.push(InvalidEntry {
                line: file_line,
                raw: cleaned.to_string(),
                reason: REMOTE_REASON.to_string(),
            });
            continue;
        }
        let path = resolve_entry_path(cleaned, base_dir);
        let key = path.to_string_lossy().to_string();
        if !seen.insert(key) {
            parsed.duplicate_count += 1;
        }
        parsed.entries.push(ParsedEntry {
            raw: cleaned.to_string(),
            path,
            title,
            duration_ms: length_ms,
            line: file_line,
        });
    }
    parsed.invalid.sort_by_key(|entry| entry.line);
    parsed
}

fn parse_pls_index(rest: &str) -> Option<u64> {
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

// ----------------------------------------------------------- file-level parsing

/// Parse playlist text in `format` against `base_dir`.
pub fn parse_playlist_text(text: &str, base_dir: &Path, format: PlaylistFormat) -> ParsedEntries {
    match format {
        PlaylistFormat::M3u => parse_m3u(text, base_dir),
        PlaylistFormat::Pls => parse_pls(text, base_dir),
    }
}

/// Read and parse an `.m3u`, `.m3u8` or `.pls` file.
///
/// Relative entries are resolved against the file's own directory. A UTF-8 BOM
/// and CRLF/CR line endings are accepted; bytes that are not valid UTF-8 fall
/// back to `U+FFFD` replacement and set [ParsedEntries::lossy_utf8]. Unsupported
/// extensions and read failures return a Chinese error message.
pub fn parse_playlist_file(file: &Path) -> Result<ParsedEntries> {
    let format = PlaylistFormat::from_path(file).ok_or_else(|| {
        let shown = match file.extension() {
            Some(ext) => format!("「.{}」", ext.to_string_lossy()),
            None => "（无扩展名）".to_string(),
        };
        MError::Other(format!(
            "不支持的播放列表格式{shown}：仅支持 .m3u、.m3u8 和 .pls 文件"
        ))
    })?;
    let bytes = std::fs::read(file).map_err(|err| {
        MError::Other(format!("无法读取播放列表文件「{}」：{err}", file.display()))
    })?;
    let absolute = absolute_playlist_path(file)?;
    let base_dir = absolute.parent().unwrap_or(Path::new("."));
    let (text, lossy_utf8) = decode_text(&bytes);
    let mut parsed = parse_playlist_text(&text, base_dir, format);
    parsed.lossy_utf8 = lossy_utf8;
    if lossy_utf8 {
        tracing::warn!(
            path = %file.display(),
            "playlist file is not valid UTF-8; decoded lossily"
        );
    }
    Ok(parsed)
}

fn absolute_playlist_path(file: &Path) -> Result<PathBuf> {
    if file.is_absolute() {
        Ok(normalize_lexical(file))
    } else {
        let cwd = std::env::current_dir()
            .map_err(|err| MError::Other(format!("无法确定当前目录以解析播放列表路径：{err}")))?;
        Ok(normalize_lexical(&cwd.join(file)))
    }
}

fn decode_text(bytes: &[u8]) -> (String, bool) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), false),
        Err(_) => (String::from_utf8_lossy(bytes).into_owned(), true),
    }
}

// -------------------------------------------------------------------- importing

impl Library {
    /// Import an `.m3u`, `.m3u8` or `.pls` file as a new local playlist.
    ///
    /// Parsing resolves relative entries against the playlist file's directory.
    /// Every existing audio file is linked to its library row (reusing an
    /// existing row, or indexing it with the current settings when new). Missing
    /// files, unsupported extensions, unreadable audio and entries shorter than
    /// `min_duration_secs` are collected in [ImportReport::missing]; repeated
    /// normalised paths are counted in [ImportReport::duplicates] and linked once.
    ///
    /// The whole import runs inside one SQLite transaction: when nothing can be
    /// imported the transaction is rolled back (no empty playlist or half-indexed
    /// tracks are left behind) and a Chinese error is returned. When a playlist
    /// with the file's stem already exists, a unique name such as `name (2)` is
    /// generated instead of overwriting it.
    pub fn import_playlist_file(&mut self, file: &Path) -> Result<ImportReport> {
        let parsed = parse_playlist_file(file)?;
        let total_entries = parsed.total_entries();
        if total_entries == 0 {
            return Err(MError::Other(
                "播放列表为空，未找到可导入的曲目".to_string(),
            ));
        }

        let base_name = playlist_base_name(file);
        let covers_dir = self.paths().covers_dir();
        let settings = self.settings().clone();
        let extensions = scanner::normalised_extensions(&settings);
        let now = time::now_ms();
        let tx = self.conn.unchecked_transaction().map_err(schema::db)?;

        let mut seen: HashSet<String> = HashSet::new();
        let mut duplicates = 0usize;
        let mut missing: Vec<String> = Vec::new();
        let mut missing_details: Vec<MissingEntry> = Vec::new();
        let mut track_ids: Vec<TrackId> = Vec::new();

        for entry in &parsed.entries {
            let key = entry.path.to_string_lossy().to_string();
            if !seen.insert(key.clone()) {
                duplicates += 1;
                continue;
            }
            if !entry.path.is_file() {
                let reason = if entry.path.exists() {
                    "不是普通文件"
                } else {
                    "文件不存在"
                };
                note_missing(&mut missing, &mut missing_details, key, reason);
                continue;
            }
            if let Some(id) = track_id_by_path(&tx, &key)? {
                track_ids.push(id);
                continue;
            }
            if !scanner::has_supported_extension(&entry.path, &extensions) {
                note_missing(
                    &mut missing,
                    &mut missing_details,
                    key,
                    "不支持的音频扩展名",
                );
                continue;
            }
            if settings.ignore_hidden && scanner::is_hidden_path(&entry.path, &settings.roots) {
                note_missing(
                    &mut missing,
                    &mut missing_details,
                    key,
                    "隐藏文件被设置忽略",
                );
                continue;
            }
            let mut track = match scanner::read_track(&entry.path, &covers_dir) {
                Ok(track) => track,
                Err(err) => {
                    note_missing(
                        &mut missing,
                        &mut missing_details,
                        key,
                        format!("无法读取音频：{err}"),
                    );
                    continue;
                }
            };
            if settings.min_duration_secs > 0
                && track.duration_ms < u64::from(settings.min_duration_secs) * 1000
            {
                note_missing(
                    &mut missing,
                    &mut missing_details,
                    key,
                    format!("时长不足（低于 {} 秒）", settings.min_duration_secs),
                );
                continue;
            }
            let id = upsert_conn(&tx, &mut track, now)?;
            track_ids.push(id);
        }

        for invalid in &parsed.invalid {
            note_missing(
                &mut missing,
                &mut missing_details,
                invalid.raw.clone(),
                invalid.reason.clone(),
            );
        }

        if track_ids.is_empty() {
            drop(tx);
            return Err(MError::Other(format!(
                "未找到可导入的曲目（缺失 {} 条）",
                missing.len()
            )));
        }

        let name = unique_playlist_name(&tx, &base_name)?;
        tx.execute(
            "INSERT INTO playlists (name, description, created_at, updated_at) \
             VALUES (?1, '', ?2, ?2)",
            params![name, now],
        )
        .map_err(schema::db)?;
        let playlist_id = tx.last_insert_rowid();
        let mut added = 0usize;
        for id in &track_ids {
            if link_track(&tx, playlist_id, *id, now)? {
                added += 1;
            }
        }
        if added == 0 {
            drop(tx);
            return Err(MError::Other(format!(
                "未找到可导入的曲目（缺失 {} 条）",
                missing.len()
            )));
        }
        tx.commit().map_err(schema::db)?;

        Ok(ImportReport {
            playlist: Playlist {
                id: playlist_id,
                name,
                description: String::new(),
                created_at: now,
                updated_at: now,
                track_count: added,
            },
            total_entries,
            added,
            duplicates,
            missing,
            missing_details,
        })
    }
}

fn note_missing(
    missing: &mut Vec<String>,
    details: &mut Vec<MissingEntry>,
    entry: String,
    reason: impl Into<String>,
) {
    details.push(MissingEntry {
        entry: entry.clone(),
        reason: reason.into(),
    });
    missing.push(entry);
}

/// Playlist name derived from the file's stem, falling back to a generic name.
fn playlist_base_name(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_string())
        .unwrap_or_default();
    if stem.is_empty() {
        "导入歌单".to_string()
    } else {
        stem
    }
}

/// Pick `base`, or `base (2)`, `base (3)`... using the same case-insensitive
/// uniqueness rule as [Library::create_playlist].
fn unique_playlist_name(conn: &Connection, base: &str) -> Result<String> {
    let base = base.trim();
    let base = if base.is_empty() {
        "导入歌单"
    } else {
        base
    };
    if !playlist_name_taken(conn, base)? {
        return Ok(base.to_string());
    }
    for suffix in 2u64.. {
        let candidate = format!("{base} ({suffix})");
        if !playlist_name_taken(conn, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(MError::Other(format!(
        "无法为播放列表「{base}」生成唯一名称"
    )))
}

fn playlist_name_taken(conn: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM playlists WHERE name = ?1 COLLATE NOCASE LIMIT 1",
            params![name],
            |row| row.get(0),
        )
        .optional()
        .map_err(schema::db)?;
    Ok(found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/playlists")
    }

    fn portable_base() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\music\lists")
        } else {
            PathBuf::from("/music/lists")
        }
    }

    #[test]
    fn resolves_relative_absolute_quoted_and_windows_paths() {
        let base = portable_base();
        assert_eq!(
            resolve_entry_path("songs/a.wav", &base),
            base.join("songs").join("a.wav")
        );
        assert_eq!(
            resolve_entry_path("./songs/../b.wav", &base),
            base.join("b.wav")
        );
        assert_eq!(
            resolve_entry_path("../shared/c.wav", &base),
            base.parent().unwrap().join("shared").join("c.wav")
        );
        assert_eq!(
            resolve_entry_path("\"quoted song.wav\"", &base),
            base.join("quoted song.wav")
        );
        assert_eq!(
            resolve_entry_path("'single.wav'", &base),
            base.join("single.wav")
        );
        // Backslashes act as separators on Unix too (Windows-style relative entry).
        assert_eq!(
            resolve_entry_path("sub\\win\\e.wav", &base),
            base.join("sub").join("win").join("e.wav")
        );
        // Windows drive paths are kept as absolute-looking, never joined to base.
        assert_eq!(
            resolve_entry_path("C:\\Music\\f.wav", &base),
            PathBuf::from("C:/Music/f.wav")
        );
        #[cfg(not(windows))]
        assert_eq!(
            resolve_entry_path("/absolute/d.wav", &base),
            PathBuf::from("/absolute/d.wav")
        );
        // Lexical only: the file does not exist, yet the path resolves cleanly.
        assert_eq!(
            resolve_entry_path("none/../ghost.wav", &base),
            base.join("ghost.wav")
        );
    }

    #[test]
    fn lexical_normalisation_never_leaves_the_root() {
        #[cfg(not(windows))]
        {
            assert_eq!(
                normalize_lexical(Path::new("/a/../../b")),
                PathBuf::from("/b")
            );
            assert_eq!(normalize_lexical(Path::new("/")), PathBuf::from("/"));
        }
        assert_eq!(
            normalize_lexical(Path::new("a/./b/../c")),
            PathBuf::from("a/c")
        );
        assert_eq!(normalize_lexical(Path::new("../a")), PathBuf::from("../a"));
    }

    #[test]
    fn parses_m3u_fixture_with_comments_quotes_and_duplicates() {
        let parsed = parse_playlist_file(&fixtures_dir().join("sample.m3u")).expect("parse m3u");
        assert!(!parsed.lossy_utf8);
        assert_eq!(parsed.entries.len(), 7);
        assert_eq!(parsed.invalid.len(), 1);
        assert_eq!(parsed.duplicate_count, 1);
        assert_eq!(parsed.total_entries(), 8);
        let base = normalize_lexical(&fixtures_dir());

        assert_eq!(
            parsed.entries[0].path,
            base.join("songs").join("sunny-day.wav")
        );
        assert_eq!(parsed.entries[0].raw, "songs/sunny-day.wav");
        assert_eq!(
            parsed.entries[0].title.as_deref(),
            Some("Jay Chou - Sunny Day")
        );
        assert_eq!(parsed.entries[0].duration_ms, Some(210_000));
        assert_eq!(parsed.entries[0].line, 4);

        // Quoted path, -1 duration (ignored) and a kept title.
        assert_eq!(parsed.entries[1].path, base.join("quoted song.wav"));
        assert_eq!(parsed.entries[1].raw, "quoted song.wav");
        assert_eq!(parsed.entries[1].title.as_deref(), Some("Unknown Duration"));
        assert_eq!(parsed.entries[1].duration_ms, None);

        // ../ resolves against the playlist directory.
        assert_eq!(
            parsed.entries[2].path,
            base.parent().unwrap().join("shared").join("theme.wav")
        );
        // Windows-style relative entry.
        assert_eq!(
            parsed.entries[3].path,
            base.join("win").join("style").join("song-c.wav")
        );
        // Absolute path is preserved.
        #[cfg(not(windows))]
        assert_eq!(
            parsed.entries[4].path,
            PathBuf::from("/music/absolute/absolute-song.wav")
        );
        assert_eq!(parsed.entries[4].raw, "/music/absolute/absolute-song.wav");

        // Duplicate entry keeps its own EXTINF metadata but repeats the path.
        assert_eq!(parsed.entries[5].path, parsed.entries[0].path);
        assert_eq!(parsed.entries[5].title.as_deref(), Some("Fractional"));
        assert_eq!(parsed.entries[5].duration_ms, Some(180_500));
        // Missing entry still parses with its metadata.
        assert_eq!(
            parsed.entries[6].path,
            base.join("songs").join("missing.wav")
        );
        assert_eq!(parsed.entries[6].title.as_deref(), Some("Missing Track"));
        assert_eq!(parsed.entries[6].duration_ms, Some(12_000));

        // Remote URL is reported as invalid and never fetched.
        assert_eq!(parsed.invalid[0].line, 16);
        assert_eq!(parsed.invalid[0].raw, "http://example.com/stream.mp3");
        assert!(parsed.invalid[0].reason.contains("网络"));

        // Repo fixtures are not real audio files, so every entry counts as missing.
        let missing = parsed.missing();
        assert_eq!(missing.len(), 7);
        assert!(missing.iter().any(|entry| entry.raw == "songs/missing.wav"));
    }

    #[test]
    fn parses_m3u8_fixture_with_bom_crlf_and_chinese_names() {
        let parsed = parse_playlist_file(&fixtures_dir().join("sample.m3u8")).expect("parse m3u8");
        assert!(!parsed.lossy_utf8);
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.invalid.len(), 0);
        assert_eq!(parsed.duplicate_count, 1);
        assert_eq!(parsed.total_entries(), 3);
        let base = normalize_lexical(&fixtures_dir());

        assert_eq!(parsed.entries[0].path, base.join("周杰伦 - 晴天.wav"));
        assert_eq!(parsed.entries[0].title.as_deref(), Some("周杰伦 - 晴天"));
        assert_eq!(parsed.entries[0].duration_ms, Some(269_000));
        assert_eq!(
            parsed.entries[1].path,
            base.join("子目录").join("周杰伦 - 七里香.wav")
        );
        assert_eq!(parsed.entries[1].title.as_deref(), Some("周杰伦 - 七里香"));
        assert_eq!(parsed.entries[1].duration_ms, Some(299_000));
        assert_eq!(parsed.entries[2].path, parsed.entries[0].path);
    }

    #[test]
    fn parses_pls_fixture_in_numeric_order_and_reports_invalid_rows() {
        let parsed = parse_playlist_file(&fixtures_dir().join("sample.pls")).expect("parse pls");
        assert_eq!(parsed.entries.len(), 5);
        assert_eq!(parsed.invalid.len(), 2);
        assert_eq!(parsed.duplicate_count, 1);
        assert_eq!(parsed.total_entries(), 7);
        let base = normalize_lexical(&fixtures_dir());

        assert_eq!(parsed.entries[0].path, base.join("pls").join("first.wav"));
        assert_eq!(
            parsed.entries[1].path,
            base.parent().unwrap().join("pls").join("second.wav")
        );
        assert_eq!(parsed.entries[2].path, base.join("pls").join("third.wav"));
        assert_eq!(parsed.entries[3].path, base.join("pls").join("first.wav"));
        assert_eq!(parsed.entries[4].path, base.join("pls").join("missing.wav"));

        assert_eq!(parsed.entries[0].title.as_deref(), Some("First Song"));
        assert_eq!(parsed.entries[0].duration_ms, Some(180_000));
        assert_eq!(parsed.entries[1].title.as_deref(), Some("Second Song"));
        assert_eq!(parsed.entries[1].duration_ms, None);
        assert_eq!(parsed.entries[2].title.as_deref(), Some("Third Song"));
        assert_eq!(parsed.entries[2].duration_ms, Some(245_000));
        assert_eq!(
            parsed.entries[3].title.as_deref(),
            Some("Duplicate Of First")
        );
        assert_eq!(parsed.entries[4].title.as_deref(), Some("Missing File"));

        // Invalid rows: empty File6= and orphan Title7=.
        assert!(
            parsed
                .invalid
                .iter()
                .any(|entry| entry.raw == "File6=" && entry.reason.contains("为空"))
        );
        assert!(
            parsed
                .invalid
                .iter()
                .any(|entry| entry.reason.contains("缺少 File7"))
        );
    }

    #[test]
    fn parses_m3u_text_handles_bom_extinf_variants_and_blank_lines() {
        let base = std::env::temp_dir();
        let text = "\u{feff}#EXTM3U\r\n#EXTINF:95,Artist - Title\r\n# a comment\r\n\r\nsong.wav\r\n#EXTINF:10\r\nno-comma.mp3\r\n#EXT-X-VERSION:3\r\n";
        let parsed = parse_m3u(text, &base);
        assert!(!parsed.lossy_utf8);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.invalid.len(), 0);
        assert_eq!(parsed.duplicate_count, 0);
        assert_eq!(parsed.entries[0].path, base.join("song.wav"));
        assert_eq!(parsed.entries[0].title.as_deref(), Some("Artist - Title"));
        assert_eq!(parsed.entries[0].duration_ms, Some(95_000));
        assert_eq!(parsed.entries[1].path, base.join("no-comma.mp3"));
        assert_eq!(parsed.entries[1].title, None);
        assert_eq!(parsed.entries[1].duration_ms, Some(10_000));
    }

    #[test]
    fn pls_repeated_index_keeps_last_value_and_ignores_unknown_keys() {
        let base = std::env::temp_dir();
        let text = "[playlist]\nFile1=a.wav\nFile1=b.wav\nTitle1=Final\nNumberOfEntries=99\nVersion=2\nFile02=c.wav\nTitle02=Zero\nFile3=http://example.com/x.mp3\n[other]\nFile4=ignored.wav\n";
        let parsed = parse_pls(text, &base);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.invalid.len(), 1);
        assert_eq!(parsed.entries[0].path, base.join("b.wav"));
        assert_eq!(parsed.entries[0].title.as_deref(), Some("Final"));
        assert_eq!(parsed.entries[1].path, base.join("c.wav"));
        assert_eq!(parsed.entries[1].title.as_deref(), Some("Zero"));
        assert!(parsed.invalid[0].reason.contains("网络"));
    }

    #[test]
    fn empty_and_broken_fixtures_yield_no_entries() {
        for name in ["empty.m3u", "empty.pls", "broken.pls"] {
            let parsed = parse_playlist_file(&fixtures_dir().join(name)).expect("parse");
            assert_eq!(parsed.entries.len(), 0, "{name}");
            assert_eq!(parsed.invalid.len(), 0, "{name}");
            assert_eq!(parsed.total_entries(), 0, "{name}");
            assert_eq!(parsed.duplicate_count, 0, "{name}");
        }
    }

    #[test]
    fn unsupported_extension_and_missing_file_return_chinese_errors() {
        let err = parse_playlist_file(&fixtures_dir().join("unsupported.txt")).expect_err("ext");
        let msg = err.to_string();
        assert!(msg.contains("不支持的播放列表格式"), "{msg}");
        assert!(msg.contains(".txt"), "{msg}");

        let err = parse_playlist_file(&fixtures_dir().join("does-not-exist.m3u")).expect_err("io");
        let msg = err.to_string();
        assert!(msg.contains("无法读取播放列表文件"), "{msg}");
    }

    #[test]
    fn invalid_utf8_falls_back_to_lossy_decoding() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("lossy.m3u");
        std::fs::write(&file, b"#EXTM3U\r\nbad\xffname.wav\r\n").expect("write");
        let parsed = parse_playlist_file(&file).expect("parse lossy");
        assert!(parsed.lossy_utf8);
        assert_eq!(parsed.entries.len(), 1);
        assert!(parsed.entries[0].raw.contains('\u{fffd}'));
        assert!(parsed.entries[0].path.starts_with(dir.path()));
    }

    #[test]
    fn playlist_format_detection_is_case_insensitive() {
        assert_eq!(
            PlaylistFormat::from_path(Path::new("A.M3U")),
            Some(PlaylistFormat::M3u)
        );
        assert_eq!(
            PlaylistFormat::from_path(Path::new("b.M3u8")),
            Some(PlaylistFormat::M3u)
        );
        assert_eq!(
            PlaylistFormat::from_path(Path::new("c.PLS")),
            Some(PlaylistFormat::Pls)
        );
        assert_eq!(PlaylistFormat::from_path(Path::new("d.txt")), None);
        assert_eq!(PlaylistFormat::from_path(Path::new("noext")), None);
    }

    #[test]
    fn parse_playlist_text_dispatches_on_format() {
        let base = std::env::temp_dir();
        let m3u = parse_playlist_text("a.wav\n", &base, PlaylistFormat::M3u);
        assert_eq!(m3u.entries.len(), 1);
        let pls = parse_playlist_text("[playlist]\nFile1=a.wav\n", &base, PlaylistFormat::Pls);
        assert_eq!(pls.entries.len(), 1);
    }
}
