//! Single-file tag editing for the local library (M3-05).
//!
//! [Library::edit_track_tags] writes the common metadata fields, embedded cover
//! art and embedded lyrics back into one MP3 / FLAC / M4A / OGG file and then
//! refreshes the matching `tracks` row. The FTS index, the CJK search index and
//! the album / artist browse rows are maintained by the same upsert path the
//! scanner uses, so the rest of the app sees the edit as if the file had just
//! been rescanned.
//!
//! Safety properties:
//!
//! * every edit happens on a temporary copy in the same directory; the original
//!   file is only replaced once the new tags were re-read and fsynced;
//! * the old file is kept as a hidden backup until the database transaction
//!   commits, so a database failure restores the original bytes;
//! * read-only, unsupported, extension/content-mismatched or corrupt files are
//!   rejected before anything is written, and scratch files are removed on
//!   every failure path.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lofty::config::WriteOptions;
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor, TagExt};
use lofty::probe::Probe;
use lofty::tag::items::{ENGLISH, Timestamp};
use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};
use mm_core::{MError, Result, SourceKind, Track, TrackId};

use crate::library::{Library, upsert_conn};
use crate::scanner;
use crate::schema;
use crate::time;

/// Largest cover source file accepted by [CoverEdit::File] (8 MiB).
pub const MAX_COVER_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

/// Largest cover width or height accepted by [CoverEdit::File].
pub const MAX_COVER_DIMENSION: u32 = 8192;

/// Audio file extensions that can be edited (lower-case, matched case-insensitively).
pub const SUPPORTED_EDIT_EXTENSIONS: &[&str] = &["mp3", "flac", "m4a", "ogg"];

/// What to do with the embedded cover art when editing tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverEdit {
    /// Leave the embedded pictures untouched.
    Keep,
    /// Remove every embedded picture.
    Remove,
    /// Replace the embedded pictures with this local PNG/JPEG image.
    File(PathBuf),
}

/// What to do with the embedded lyrics when editing tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricsEdit {
    /// Leave the existing lyrics untouched.
    Keep,
    /// Replace the lyrics text; an empty or whitespace-only string removes them.
    Set(String),
}

/// Editable metadata for one local audio file.
///
/// Text fields are trimmed before writing. An empty artist, album, genre or
/// album artist removes that tag item; an empty title is rejected. After a
/// successful edit the library stores the same values a fresh scan would read
/// (for example a blank album artist is credited to the track artist).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEdit {
    /// Track title (must not be blank).
    pub title: String,
    /// Track artist; empty clears the field.
    pub artist: String,
    /// Album title; empty clears the field.
    pub album: String,
    /// Album artist; empty clears the tag field.
    pub album_artist: String,
    /// Track number; `None` removes it.
    pub track_no: Option<u32>,
    /// Release year (`1..=9999`); `None` removes it.
    pub year: Option<i32>,
    /// Genre; empty clears the field.
    pub genre: String,
    /// Embedded cover action.
    pub cover: CoverEdit,
    /// Embedded lyrics action.
    pub lyrics: LyricsEdit,
}

impl Default for TagEdit {
    fn default() -> Self {
        Self {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_artist: String::new(),
            track_no: None,
            year: None,
            genre: String::new(),
            cover: CoverEdit::Keep,
            lyrics: LyricsEdit::Keep,
        }
    }
}

impl Library {
    /// Atomically write `edit` into the audio file of track `id` and refresh
    /// the library row, returning the freshly stored [Track].
    ///
    /// Supported containers are MP3, FLAC, M4A (MP4 audio) and OGG (Vorbis /
    /// Opus). A track must be a local track with an existing, writable file; a
    /// read-only file, a corrupt file, an unsupported format, an invalid cover
    /// image or any write-back failure returns a user-facing Chinese error and
    /// leaves both the original file bytes and the database row unchanged. If
    /// the database update fails after the file was replaced, the original file
    /// is restored from its backup before the error is returned.
    pub fn edit_track_tags(&mut self, id: TrackId, edit: &TagEdit) -> Result<Track> {
        let original = self
            .get_track(id)?
            .ok_or_else(|| MError::Other(format!("曲目不存在（id={}）", id.0)))?;
        let path = validate_track(&original)?;
        let covers_dir = self.paths().covers_dir();

        let pending = write_file_tags(&path, edit, &covers_dir)?;
        let updated = self.commit_tag_edit(id, &path, edit, original.cover.as_deref(), &covers_dir);
        match updated {
            Ok(track) => {
                pending.commit();
                Ok(track)
            }
            Err(err) => {
                let backup = pending.backup_path().to_path_buf();
                match pending.rollback() {
                    Ok(()) => Err(MError::Other(format!(
                        "标签已写回但更新曲库失败，已恢复原文件：{err}"
                    ))),
                    Err(restore_err) => Err(MError::Other(format!(
                        "标签已写回但更新曲库失败：{err}；恢复原文件也失败：{restore_err}\
                         （原文件备份保留在 {}）",
                        backup.display()
                    ))),
                }
            }
        }
    }

    /// Re-read the edited file, upsert it in one transaction and return the row.
    fn commit_tag_edit(
        &mut self,
        id: TrackId,
        path: &Path,
        edit: &TagEdit,
        previous_cover: Option<&Path>,
        covers_dir: &Path,
    ) -> Result<Track> {
        let mut fresh = scanner::read_track(path, covers_dir)
            .map_err(|msg| MError::Other(format!("标签写回后读取文件失败：{msg}")))?;
        // "Keep" must not erase a cover the library already knew about when the
        // file itself carries no embedded art.
        if matches!(edit.cover, CoverEdit::Keep) && fresh.cover.is_none() {
            fresh.cover = previous_cover.map(Path::to_path_buf);
        }
        let now = time::now_ms();
        let tx = self.conn.transaction().map_err(schema::db)?;
        let new_id = upsert_conn(&tx, &mut fresh, now)?;
        // The file's embedded lyrics tag may have changed: drop the cached row
        // (the scanner/app re-indexes it when the setting is on, so a stale
        // USLT can never be served after editing lyrics with the index off).
        tx.execute(
            "DELETE FROM track_lyrics WHERE track_id = ?1",
            rusqlite::params![new_id.0],
        )
        .map_err(schema::db)?;
        tx.commit().map_err(schema::db)?;
        debug_assert_eq!(new_id, id);
        self.get_track(new_id)?
            .ok_or_else(|| MError::Other("曲目更新后未能从曲库读取".to_string()))
    }
}

/// Trimmed and validated view of a [TagEdit].
struct NormalisedEdit {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    track_no: Option<u32>,
    year: Option<i32>,
    genre: String,
    /// `None` keeps the current lyrics; `Some(text)` replaces them (blank = remove).
    lyrics_change: Option<String>,
}

/// Validated cover image bytes and their embedded MIME type.
struct PreparedCover {
    bytes: Vec<u8>,
    mime: MimeType,
}

/// Check that the track is a local, path-backed track and return its path.
fn validate_track(track: &Track) -> Result<PathBuf> {
    if track.source != SourceKind::Local {
        return Err(MError::Other(
            "仅支持编辑本地曲目的标签，远程曲目不可编辑".to_string(),
        ));
    }
    if track.is_virtual() {
        return Err(MError::Other(
            "CUE 虚拟曲目不支持单文件标签写回（请编辑镜像文件或 CUE 文本）".to_string(),
        ));
    }
    let path = track
        .path
        .clone()
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or_else(|| MError::Other("曲目没有本地文件路径，无法编辑标签".to_string()))?;
    Ok(path)
}

/// Lower-case extension if this path names a supported editable format.
fn validate_extension(path: &Path) -> Result<String> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some(ext) if SUPPORTED_EDIT_EXTENSIONS.contains(&ext) => Ok(ext.to_string()),
        Some(ext) => Err(MError::Other(format!(
            "不支持的文件格式「.{ext}」：标签写回仅支持 MP3、FLAC、M4A、OGG"
        ))),
        None => Err(MError::Other(
            "不支持的文件格式：文件没有可识别的扩展名，标签写回仅支持 MP3、FLAC、M4A、OGG"
                .to_string(),
        )),
    }
}

/// Validate the editable field ranges.
fn validate_fields(edit: &TagEdit) -> Result<()> {
    if edit.title.trim().is_empty() {
        return Err(MError::Other("标题不能为空".to_string()));
    }
    if edit.track_no == Some(0) {
        return Err(MError::Other("音轨号必须是大于 0 的整数".to_string()));
    }
    if let Some(year) = edit.year
        && !(1..=9999).contains(&year)
    {
        return Err(MError::Other(format!(
            "年份无效（{year}）：必须在 1 到 9999 之间"
        )));
    }
    Ok(())
}

/// Trim text fields and resolve the lyrics action once.
fn normalise_edit(edit: &TagEdit) -> NormalisedEdit {
    NormalisedEdit {
        title: edit.title.trim().to_string(),
        artist: edit.artist.trim().to_string(),
        album: edit.album.trim().to_string(),
        album_artist: edit.album_artist.trim().to_string(),
        track_no: edit.track_no,
        year: edit.year,
        genre: edit.genre.trim().to_string(),
        lyrics_change: match &edit.lyrics {
            LyricsEdit::Keep => None,
            LyricsEdit::Set(text) => Some(text.clone()),
        },
    }
}

/// True when the detected container matches the file extension.
fn content_matches(ext: &str, file_type: FileType) -> bool {
    match ext {
        "mp3" => file_type == FileType::Mpeg,
        "flac" => file_type == FileType::Flac,
        "m4a" => file_type == FileType::Mp4,
        "ogg" => matches!(file_type, FileType::Vorbis | FileType::Opus),
        _ => false,
    }
}

/// Probe `path` by content (not by name) and make sure it is the format its
/// extension promises.
fn read_tagged(path: &Path, ext: &str) -> Result<TaggedFile> {
    let probe =
        Probe::open(path).map_err(|err| MError::Other(format!("无法打开音频文件：{err}")))?;
    let probe = probe
        .guess_file_type()
        .map_err(|err| MError::Other(format!("无法识别音频文件内容：{err}")))?;
    let tagged = probe.read().map_err(|err| {
        MError::Other(format!(
            "无法解析音频文件标签（文件可能已损坏或不是有效的 .{ext} 文件）：{err}"
        ))
    })?;
    let file_type = tagged.file_type();
    if !content_matches(ext, file_type) {
        return Err(MError::Other(format!(
            "文件内容与扩展名不符：扩展名是 .{ext}，但内容识别为 {file_type:?}\
             （仅支持有效的 MP3、FLAC、M4A、OGG 文件）"
        )));
    }
    Ok(tagged)
}

/// Stat the destination and reject missing, non-file and read-only targets.
fn writable_metadata(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::metadata(path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            MError::Other(format!("音频文件不存在：{}", path.display()))
        } else {
            MError::Other(format!("无法读取音频文件信息：{}（{err}）", path.display()))
        }
    })?;
    if !meta.is_file() {
        return Err(MError::Other(format!(
            "音频路径不是普通文件：{}",
            path.display()
        )));
    }
    // On Unix a rename over a 0444 file succeeds whenever the directory is
    // writable, so read-only files must be refused explicitly.
    if meta.permissions().readonly() {
        return Err(MError::Other(format!(
            "文件为只读，无法写入标签：{}",
            path.display()
        )));
    }
    Ok(meta)
}

/// Read and validate the optional cover source image.
fn prepare_cover(edit: &CoverEdit) -> Result<Option<PreparedCover>> {
    let CoverEdit::File(source) = edit else {
        return Ok(None);
    };
    let meta = fs::metadata(source)
        .map_err(|err| MError::Other(format!("无法读取封面图片：{}（{err}）", source.display())))?;
    if !meta.is_file() {
        return Err(MError::Other(format!(
            "封面路径不是普通文件：{}",
            source.display()
        )));
    }
    if meta.len() > MAX_COVER_SOURCE_BYTES {
        return Err(MError::Other(format!(
            "封面图片超过 8 MB 大小限制（{} 字节）：{}",
            meta.len(),
            source.display()
        )));
    }
    let bytes = fs::read(source)
        .map_err(|err| MError::Other(format!("无法读取封面图片：{}（{err}）", source.display())))?;
    if bytes.len() as u64 > MAX_COVER_SOURCE_BYTES {
        return Err(MError::Other(format!(
            "封面图片超过 8 MB 大小限制（{} 字节）：{}",
            bytes.len(),
            source.display()
        )));
    }
    let format = image::guess_format(&bytes).map_err(|err| {
        MError::Other(format!(
            "封面图片无法识别（仅支持 PNG/JPEG）：{}（{err}）",
            source.display()
        ))
    })?;
    let mime = match format {
        image::ImageFormat::Png => MimeType::Png,
        image::ImageFormat::Jpeg => MimeType::Jpeg,
        other => {
            return Err(MError::Other(format!(
                "封面图片仅支持 PNG 或 JPEG（实际为 {other:?}）：{}",
                source.display()
            )));
        }
    };
    let (width, height) = image::ImageReader::with_format(io::Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|err| MError::Other(format!("封面图片无法解码：{}（{err}）", source.display())))?;
    if width == 0 || height == 0 || width > MAX_COVER_DIMENSION || height > MAX_COVER_DIMENSION {
        return Err(MError::Other(format!(
            "封面图片尺寸无效或过大（{width}×{height}，上限 {MAX_COVER_DIMENSION}×{MAX_COVER_DIMENSION}）：{}",
            source.display()
        )));
    }
    // Decode the whole image so truncated or corrupted files are rejected now.
    image::load_from_memory_with_format(&bytes, format)
        .map_err(|err| MError::Other(format!("封面图片无法解码：{}（{err}）", source.display())))?;
    Ok(Some(PreparedCover { bytes, mime }))
}

/// A scratch sibling path such as `.<file>.<token>.mmtmp`.
fn scratch_path(path: &Path, suffix: &str) -> io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let token = format!(
        "{}-{}-{}",
        std::process::id(),
        time::now_ms(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let mut scratch = OsString::from(".");
    scratch.push(name);
    scratch.push(format!(".{token}.{suffix}"));
    Ok(parent.join(scratch))
}

/// Removes the temporary file when dropped unless disarmed.
struct TempGuard {
    path: Option<PathBuf>,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    /// Stop tracking the file (it was renamed into place or already removed).
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Copy the original file into a fresh, exclusive scratch file next to it.
fn create_temp_copy(path: &Path, meta: &fs::Metadata) -> Result<(PathBuf, TempGuard)> {
    let mut last_exists = None;
    for _ in 0..16 {
        let temp = scratch_path(path, "mmtmp").map_err(|err| {
            MError::Other(format!("无法生成临时文件名：{}（{err}）", path.display()))
        })?;
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut out) => {
                let guard = TempGuard::new(temp.clone());
                let copied = (|| -> io::Result<()> {
                    let mut input = File::open(path)?;
                    io::copy(&mut input, &mut out)?;
                    drop(out);
                    fs::set_permissions(&temp, meta.permissions())?;
                    Ok(())
                })();
                return match copied {
                    Ok(()) => Ok((temp, guard)),
                    Err(err) => Err(MError::Other(format!(
                        "复制音频文件到临时文件失败：{}（{err}）",
                        path.display()
                    ))),
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                last_exists = Some(err);
            }
            Err(err) => {
                return Err(MError::Other(format!(
                    "无法在音频文件所在目录创建临时文件：{}（{err}）",
                    path.display()
                )));
            }
        }
    }
    Err(MError::Other(format!(
        "无法在音频文件所在目录创建唯一的临时文件：{}（{}）",
        path.display(),
        last_exists.map(|err| err.to_string()).unwrap_or_default()
    )))
}

/// Replace every existing picture with the prepared cover (if any).
fn clear_pictures(tag: &mut Tag) {
    while !tag.pictures().is_empty() {
        tag.remove_picture(0);
    }
}

/// Insert a text item, reporting formats that lack the key.
fn insert_text(tag: &mut Tag, key: ItemKey, value: String) -> Result<()> {
    if tag.insert_text(key, value) {
        Ok(())
    } else {
        Err(MError::Other(format!("当前标签格式不支持写入字段 {key:?}")))
    }
}

/// Apply normalised fields, lyrics and cover to an in-memory tag.
fn apply_tag_edit(
    tag: &mut Tag,
    tag_type: TagType,
    edit: &TagEdit,
    fields: &NormalisedEdit,
    cover: Option<&PreparedCover>,
) -> Result<()> {
    if fields.title.is_empty() {
        return Err(MError::Other("标题不能为空".to_string()));
    }
    tag.set_title(fields.title.clone());

    if fields.artist.is_empty() {
        tag.remove_artist();
    } else {
        tag.set_artist(fields.artist.clone());
    }
    if fields.album.is_empty() {
        tag.remove_album();
    } else {
        tag.set_album(fields.album.clone());
    }
    if fields.album_artist.is_empty() {
        tag.remove_key(ItemKey::AlbumArtist);
    } else {
        insert_text(tag, ItemKey::AlbumArtist, fields.album_artist.clone())?;
    }
    match fields.track_no {
        Some(number) => tag.set_track(number),
        None => tag.remove_key(ItemKey::TrackNumber),
    }
    match fields.year {
        Some(year) => {
            let year =
                u16::try_from(year).map_err(|_| MError::Other(format!("年份无效（{year}）")))?;
            tag.set_date(Timestamp {
                year,
                ..Timestamp::default()
            });
        }
        None => tag.remove_date(),
    }
    if fields.genre.is_empty() {
        tag.remove_genre();
    } else {
        tag.set_genre(fields.genre.clone());
    }

    // Lyrics: ID3v2 stores unsynchronised lyrics in USLT (ItemKey::UnsyncLyrics);
    // Vorbis comments use LYRICS (ItemKey::Lyrics); MP4 uses ©lyr for both keys.
    if let Some(text) = &fields.lyrics_change {
        tag.remove_key(ItemKey::UnsyncLyrics);
        tag.remove_key(ItemKey::Lyrics);
        if !text.trim().is_empty() {
            let key = if tag_type == TagType::Id3v2 {
                ItemKey::UnsyncLyrics
            } else {
                ItemKey::Lyrics
            };
            let mut item = TagItem::new(key, ItemValue::Text(text.clone()));
            if tag_type == TagType::Id3v2 {
                item.set_lang(ENGLISH);
            }
            if !tag.insert(item) {
                return Err(MError::Other(format!(
                    "当前标签格式不支持写入歌词（{tag_type:?}）"
                )));
            }
        }
    }

    match &edit.cover {
        CoverEdit::Keep => {}
        CoverEdit::Remove => clear_pictures(tag),
        CoverEdit::File(_) => {
            let cover = cover.ok_or_else(|| MError::Other("封面图片尚未准备".to_string()))?;
            clear_pictures(tag);
            tag.push_picture(
                Picture::unchecked(cover.bytes.clone())
                    .pic_type(PictureType::CoverFront)
                    .mime_type(cover.mime.clone())
                    .description("Cover")
                    .build(),
            );
        }
    }
    Ok(())
}

/// Reopen the written file and confirm every edited field reads back as intended.
fn verify_written_tag(
    temp: &Path,
    ext: &str,
    tag_type: TagType,
    edit: &TagEdit,
    fields: &NormalisedEdit,
) -> Result<()> {
    let tagged = read_tagged(temp, ext)?;
    if tagged.file_type().primary_tag_type() != tag_type {
        return Err(MError::Other(
            "标签写回校验失败：文件格式发生变化".to_string(),
        ));
    }
    let tag = tagged
        .tag(tag_type)
        .ok_or_else(|| MError::Other(format!("标签写回校验失败：缺少 {tag_type:?} 标签")))?;
    let mismatch = |what: &str| MError::Other(format!("标签写回校验失败：{what}读回不一致"));

    if tag.title().as_deref().map(str::trim) != Some(fields.title.as_str()) {
        return Err(mismatch("标题"));
    }
    let artist = tag
        .artist()
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    if artist != fields.artist {
        return Err(mismatch("歌手"));
    }
    let album = tag
        .album()
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    if album != fields.album {
        return Err(mismatch("专辑"));
    }
    let album_artist = tag
        .get_string(ItemKey::AlbumArtist)
        .map(str::trim)
        .unwrap_or_default();
    if album_artist != fields.album_artist {
        return Err(mismatch("专辑艺术家"));
    }
    if tag.track() != fields.track_no {
        return Err(mismatch("音轨号"));
    }
    if tag.date().map(|date| i32::from(date.year)) != fields.year {
        return Err(mismatch("年份"));
    }
    let genre = tag
        .genre()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_default();
    if genre != fields.genre {
        return Err(mismatch("流派"));
    }
    if let Some(text) = &fields.lyrics_change {
        let stored = tag
            .get_string(ItemKey::UnsyncLyrics)
            .or_else(|| tag.get_string(ItemKey::Lyrics));
        if text.trim().is_empty() {
            if stored.is_some_and(|value| !value.trim().is_empty()) {
                return Err(mismatch("歌词（应已移除）"));
            }
        } else if stored != Some(text.as_str()) {
            return Err(mismatch("歌词"));
        }
    }
    match &edit.cover {
        CoverEdit::Keep => {}
        CoverEdit::Remove => {
            if !tag.pictures().is_empty() {
                return Err(mismatch("封面（应已移除）"));
            }
        }
        CoverEdit::File(_) => {
            if tag.pictures().is_empty() {
                return Err(mismatch("封面"));
            }
        }
    }
    Ok(())
}

/// fsync the freshly written temporary file.
fn sync_file(path: &Path) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|err| MError::Other(format!("打开临时文件失败：{}（{err}）", path.display())))?;
    file.sync_all()
        .map_err(|err| MError::Other(format!("同步临时文件失败：{}（{err}）", path.display())))
}

/// Best-effort directory fsync so the rename survives a power loss (Unix).
#[cfg(unix)]
fn sync_parent(path: &Path) {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) {}

/// Move the original aside into `backup` and put `temp` in `path`.
///
/// Unix replaces `path` atomically with a rename while `backup` is a hard link
/// (or copy) to the old inode. Windows cannot rename over an existing file, so
/// the original is renamed to `backup` first and restored if the second rename
/// fails. Returns a user-readable description of any failure.
#[cfg(not(windows))]
fn install_with_backup(path: &Path, temp: &Path, backup: &Path) -> std::result::Result<(), String> {
    if fs::hard_link(path, backup).is_err() {
        fs::copy(path, backup).map_err(|err| format!("无法备份原文件：{err}"))?;
    }
    if let Err(err) = fs::rename(temp, path) {
        let _ = fs::remove_file(backup);
        return Err(format!("无法替换原文件：{err}"));
    }
    Ok(())
}

/// Windows variant: rename original → backup, then temp → original.
#[cfg(windows)]
fn install_with_backup(path: &Path, temp: &Path, backup: &Path) -> std::result::Result<(), String> {
    fs::rename(path, backup).map_err(|err| format!("无法移开原文件：{err}"))?;
    match fs::rename(temp, path) {
        Ok(()) => Ok(()),
        Err(err) => match fs::rename(backup, path) {
            Ok(()) => Err(format!("无法替换原文件：{err}")),
            Err(rollback) => Err(format!(
                "无法替换原文件：{err}；恢复原文件也失败：{rollback}（原文件备份在 {}）",
                backup.display()
            )),
        },
    }
}

/// Put the backed-up original file back in place.
#[cfg(not(windows))]
fn restore_from_backup(path: &Path, backup: &Path) -> io::Result<()> {
    fs::rename(backup, path)
}

#[cfg(windows)]
fn restore_from_backup(path: &Path, backup: &Path) -> io::Result<()> {
    if path.exists() {
        let discard = scratch_path(path, "mmold")?;
        fs::rename(path, &discard)?;
        match fs::rename(backup, path) {
            Ok(()) => {
                let _ = fs::remove_file(&discard);
                Ok(())
            }
            Err(err) => {
                let _ = fs::rename(&discard, path);
                Err(err)
            }
        }
    } else {
        fs::rename(backup, path)
    }
}

/// Replaced original file waiting for the database commit.
///
/// Dropping it without calling [PendingReplace::commit] or
/// [PendingReplace::rollback] attempts to restore the original file.
#[derive(Debug)]
struct PendingReplace {
    path: PathBuf,
    backup: PathBuf,
    finished: bool,
}

impl PendingReplace {
    /// Path of the backup file holding the original bytes.
    fn backup_path(&self) -> &Path {
        &self.backup
    }

    /// Keep the new file and drop the backup.
    fn commit(mut self) {
        if let Err(err) = fs::remove_file(&self.backup) {
            tracing::warn!(
                error = %err,
                backup = %self.backup.display(),
                "could not remove tag-edit backup"
            );
        }
        self.finished = true;
        sync_parent(&self.path);
    }

    /// Restore the original bytes from the backup.
    fn rollback(mut self) -> std::result::Result<(), String> {
        let result = restore_from_backup(&self.path, &self.backup).map_err(|err| err.to_string());
        self.finished = true;
        if result.is_ok() {
            sync_parent(&self.path);
        }
        result
    }
}

impl Drop for PendingReplace {
    fn drop(&mut self) {
        if !self.finished && restore_from_backup(&self.path, &self.backup).is_ok() {
            sync_parent(&self.path);
        }
        // A failed restore keeps the backup file for manual recovery.
    }
}

/// Write tags into a temporary copy of `path`, validate the copy, fsync it and
/// atomically swap it into place. Returns the pending replacement so the caller
/// can commit it after the database update or restore the original on failure.
fn write_file_tags(path: &Path, edit: &TagEdit, covers_dir: &Path) -> Result<PendingReplace> {
    let ext = validate_extension(path)?;
    validate_fields(edit)?;
    let meta = writable_metadata(path)?;
    let fields = normalise_edit(edit);
    let cover = prepare_cover(&edit.cover)?;

    // Content probe + tag load before touching the disk.
    let original = read_tagged(path, &ext)?;
    let tag_type = original.file_type().primary_tag_type();
    let mut tag = original
        .tag(tag_type)
        .cloned()
        .unwrap_or_else(|| Tag::new(tag_type));
    drop(original);

    let (temp, mut temp_guard) = create_temp_copy(path, &meta)?;
    // Make sure the copy itself parses before saving into it.
    let copied = read_tagged(&temp, &ext)?;
    if copied.file_type().primary_tag_type() != tag_type {
        return Err(MError::Other(
            "临时文件格式与源文件不一致，已取消写回".to_string(),
        ));
    }
    drop(copied);

    apply_tag_edit(&mut tag, tag_type, edit, &fields, cover.as_ref())?;
    tag.save_to_path(&temp, WriteOptions::default())
        .map_err(|err| MError::Other(format!("标签写回失败：{err}")))?;
    verify_written_tag(&temp, &ext, tag_type, edit, &fields)?;
    sync_file(&temp)?;

    // Cache the replacement cover before swapping so a cache failure leaves the
    // original file untouched. The cache uses the same content-addressed helper
    // as the scanner; read_track below finds the same file again.
    if matches!(edit.cover, CoverEdit::File(_)) {
        let bytes = cover
            .as_ref()
            .map(|prepared| prepared.bytes.as_slice())
            .unwrap_or_default();
        if scanner::write_cover(bytes, &fields.album, &fields.artist, covers_dir).is_none() {
            return Err(MError::Other(
                "生成封面缓存失败：无法写入封面缓存目录".to_string(),
            ));
        }
    }

    let backup = scratch_path(path, "mmbak")
        .map_err(|err| MError::Other(format!("无法生成备份文件名：{}（{err}）", path.display())))?;
    install_with_backup(path, &temp, &backup)
        .map_err(|msg| MError::Other(format!("写入标签失败：{}（{msg}）", path.display())))?;
    temp_guard.disarm();
    sync_parent(path);
    Ok(PendingReplace {
        path: path.to_path_buf(),
        backup,
        finished: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::AppPaths;

    const MP3: &[u8] = include_bytes!("../../../fixtures/tags/tiny.mp3");
    const FLAC: &[u8] = include_bytes!("../../../fixtures/tags/tiny.flac");
    const M4A: &[u8] = include_bytes!("../../../fixtures/tags/tiny.m4a");
    const OGG: &[u8] = include_bytes!("../../../fixtures/tags/tiny.ogg");

    /// A 1x1 opaque PNG (same bytes as the scanner cover-cache test).
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn edit_all() -> TagEdit {
        TagEdit {
            title: "晴天".to_string(),
            artist: "周杰伦".to_string(),
            album: "叶惠美".to_string(),
            album_artist: "周杰伦".to_string(),
            track_no: Some(3),
            year: Some(2003),
            genre: "流行".to_string(),
            cover: CoverEdit::Keep,
            lyrics: LyricsEdit::Set("故事的小黄花\n从出生那年就飘着".to_string()),
        }
    }

    fn lyrics_of(tag: &Tag) -> Option<String> {
        tag.get_string(ItemKey::UnsyncLyrics)
            .or_else(|| tag.get_string(ItemKey::Lyrics))
            .map(str::to_string)
    }

    fn scratch_files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().to_string();
                (name.contains(".mmtmp") || name.contains(".mmbak") || name.contains(".mmold"))
                    .then_some(name)
            })
            .collect()
    }

    fn temp_library(dir: &Path) -> Library {
        let paths = AppPaths::at(dir);
        paths.ensure().expect("app paths");
        let mut lib = Library::open_in_memory(paths).expect("in-memory library");
        // The tiny fixtures are shorter than the default 5 s scan threshold.
        lib.set_settings(mm_core::LibrarySettings {
            min_duration_secs: 0,
            ..mm_core::LibrarySettings::default()
        });
        lib
    }

    #[test]
    fn round_trips_all_supported_formats() {
        let cases: [(&str, &[u8], &str); 4] = [
            ("mp3", MP3, "song.MP3"),
            ("flac", FLAC, "song.flac"),
            ("m4a", M4A, "song.M4A"),
            ("ogg", OGG, "song.ogg"),
        ];
        for (ext, bytes, file_name) in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join(file_name);
            fs::write(&path, bytes).expect("write fixture");
            let covers = dir.path().join("covers");
            let edit = edit_all();
            let pending =
                write_file_tags(&path, &edit, &covers).unwrap_or_else(|err| panic!("{ext}: {err}"));
            pending.commit();

            let tagged = read_tagged(&path, ext).unwrap_or_else(|err| panic!("{ext}: {err}"));
            let tag = tagged
                .primary_tag()
                .or_else(|| tagged.first_tag())
                .expect("tag after edit");
            assert_eq!(tag.title().as_deref(), Some("晴天"), "{ext} title");
            assert_eq!(tag.artist().as_deref(), Some("周杰伦"), "{ext} artist");
            assert_eq!(tag.album().as_deref(), Some("叶惠美"), "{ext} album");
            assert_eq!(
                tag.get_string(ItemKey::AlbumArtist),
                Some("周杰伦"),
                "{ext} album artist"
            );
            assert_eq!(tag.track(), Some(3), "{ext} track number");
            assert_eq!(
                tag.date().map(|date| i32::from(date.year)),
                Some(2003),
                "{ext} year"
            );
            assert_eq!(tag.genre().as_deref(), Some("流行"), "{ext} genre");
            assert_eq!(
                lyrics_of(tag).as_deref(),
                Some("故事的小黄花\n从出生那年就飘着"),
                "{ext} lyrics"
            );
            assert_ne!(fs::read(&path).unwrap(), bytes, "{ext}: file bytes changed");
            assert!(
                scratch_files(dir.path()).is_empty(),
                "{ext}: leftover scratch files"
            );
        }
    }

    #[test]
    fn keep_preserves_cover_and_lyrics_while_empty_fields_clear() {
        let cases: [(&str, &[u8]); 4] = [("mp3", MP3), ("flac", FLAC), ("m4a", M4A), ("ogg", OGG)];
        for (ext, bytes) in cases {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join(format!("track.{ext}"));
            fs::write(&path, bytes).expect("write fixture");
            let covers = dir.path().join("covers");
            let png = dir.path().join("cover.png");
            fs::write(&png, PNG).expect("write png");

            let mut first = edit_all();
            first.cover = CoverEdit::File(png.clone());
            write_file_tags(&path, &first, &covers)
                .unwrap_or_else(|err| panic!("{ext} cover edit: {err}"))
                .commit();
            {
                let tagged = read_tagged(&path, ext).expect("re-read");
                let tag = tagged.primary_tag().expect("tag");
                assert!(!tag.pictures().is_empty(), "{ext}: cover embedded");
                assert!(lyrics_of(tag).is_some(), "{ext}: lyrics embedded");
            }

            let second = TagEdit {
                title: "新标题".to_string(),
                cover: CoverEdit::Keep,
                lyrics: LyricsEdit::Keep,
                ..TagEdit::default()
            };
            write_file_tags(&path, &second, &covers)
                .unwrap_or_else(|err| panic!("{ext} keep edit: {err}"))
                .commit();
            {
                let tagged = read_tagged(&path, ext).expect("re-read");
                let tag = tagged.primary_tag().expect("tag");
                assert_eq!(
                    tag.title().as_deref(),
                    Some("新标题"),
                    "{ext}: kept title edit"
                );
                let artist = tag
                    .artist()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                assert!(artist.is_empty(), "{ext}: artist cleared");
                let album = tag
                    .album()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                assert!(album.is_empty(), "{ext}: album cleared");
                let album_artist = tag
                    .get_string(ItemKey::AlbumArtist)
                    .map(str::trim)
                    .unwrap_or_default();
                assert!(album_artist.is_empty(), "{ext}: album artist cleared");
                assert_eq!(tag.track(), None, "{ext}: track number cleared");
                assert!(tag.date().is_none(), "{ext}: year cleared");
                let genre = tag
                    .genre()
                    .map(|v| v.trim().to_string())
                    .unwrap_or_default();
                assert!(genre.is_empty(), "{ext}: genre cleared");
                assert!(!tag.pictures().is_empty(), "{ext}: kept cover must stay");
                assert!(lyrics_of(tag).is_some(), "{ext}: kept lyrics must stay");
            }

            let third = TagEdit {
                title: "新标题".to_string(),
                cover: CoverEdit::Remove,
                lyrics: LyricsEdit::Set("   ".to_string()),
                ..TagEdit::default()
            };
            write_file_tags(&path, &third, &covers)
                .unwrap_or_else(|err| panic!("{ext} remove edit: {err}"))
                .commit();
            {
                let tagged = read_tagged(&path, ext).expect("re-read");
                let tag = tagged.primary_tag().expect("tag");
                assert!(tag.pictures().is_empty(), "{ext}: cover removed");
                assert!(
                    lyrics_of(tag)
                        .map(|text| text.trim().is_empty())
                        .unwrap_or(true),
                    "{ext}: lyrics cleared"
                );
            }
            assert!(
                scratch_files(dir.path()).is_empty(),
                "{ext}: leftover scratch files"
            );
        }
    }

    #[test]
    fn invalid_field_values_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("song.mp3");
        fs::write(&path, MP3).expect("write fixture");
        let covers = dir.path().join("covers");

        let mut blank_title = edit_all();
        blank_title.title = "   ".to_string();
        let err = write_file_tags(&path, &blank_title, &covers).expect_err("blank title");
        assert!(err.to_string().contains("标题不能为空"), "{err}");

        let mut zero_track = edit_all();
        zero_track.track_no = Some(0);
        let err = write_file_tags(&path, &zero_track, &covers).expect_err("zero track");
        assert!(err.to_string().contains("音轨号"), "{err}");

        let mut bad_year = edit_all();
        bad_year.year = Some(0);
        let err = write_file_tags(&path, &bad_year, &covers).expect_err("bad year");
        assert!(err.to_string().contains("年份"), "{err}");

        assert_eq!(
            fs::read(&path).unwrap(),
            MP3,
            "file untouched by validation"
        );
    }

    #[test]
    fn invalid_cover_sources_are_rejected_and_file_stays_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("song.mp3");
        fs::write(&path, MP3).expect("write fixture");
        let covers = dir.path().join("covers");

        let mut missing = edit_all();
        missing.cover = CoverEdit::File(dir.path().join("missing.png"));
        let err = write_file_tags(&path, &missing, &covers).expect_err("missing cover");
        assert!(err.to_string().contains("封面"), "{err}");

        let text = dir.path().join("cover.txt");
        fs::write(&text, b"not an image").expect("write text");
        let mut wrong_format = edit_all();
        wrong_format.cover = CoverEdit::File(text);
        let err = write_file_tags(&path, &wrong_format, &covers).expect_err("text cover");
        assert!(err.to_string().contains("封面"), "{err}");

        let corrupt = dir.path().join("corrupt.png");
        fs::write(&corrupt, &PNG[..20]).expect("write truncated png");
        let mut bad_png = edit_all();
        bad_png.cover = CoverEdit::File(corrupt);
        let err = write_file_tags(&path, &bad_png, &covers).expect_err("corrupt png");
        assert!(err.to_string().contains("封面"), "{err}");

        let big = dir.path().join("big.png");
        let file = File::create(&big).expect("create big");
        file.set_len(MAX_COVER_SOURCE_BYTES + 1)
            .expect("extend big");
        drop(file);
        let mut oversized = edit_all();
        oversized.cover = CoverEdit::File(big);
        let err = write_file_tags(&path, &oversized, &covers).expect_err("oversized cover");
        assert!(err.to_string().contains("8 MB"), "{err}");

        assert_eq!(
            fs::read(&path).unwrap(),
            MP3,
            "file untouched by cover errors"
        );
        assert!(scratch_files(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_file_is_rejected_and_bytes_stay_identical() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("readonly.mp3");
        fs::write(&path, MP3).expect("write fixture");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).expect("chmod 0444");
        let covers = dir.path().join("covers");

        let err = write_file_tags(&path, &edit_all(), &covers).expect_err("read-only must fail");
        assert!(err.to_string().contains("只读"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), MP3, "read-only bytes unchanged");
        assert!(scratch_files(dir.path()).is_empty());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    }

    #[test]
    fn corrupt_truncated_and_mismatched_files_are_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let covers = dir.path().join("covers");

        let garbage = dir.path().join("garbage.mp3");
        fs::write(&garbage, b"definitely not an audio file").expect("write garbage");
        let err = write_file_tags(&garbage, &edit_all(), &covers).expect_err("garbage");
        assert!(err.to_string().contains("无法"), "{err}");
        assert_eq!(fs::read(&garbage).unwrap(), b"definitely not an audio file");

        let truncated = dir.path().join("truncated.mp3");
        fs::write(&truncated, &MP3[..100]).expect("write truncated");
        let err = write_file_tags(&truncated, &edit_all(), &covers).expect_err("truncated mp3");
        assert!(err.to_string().contains("无法"), "{err}");
        assert_eq!(fs::read(&truncated).unwrap(), &MP3[..100]);

        let truncated_ogg = dir.path().join("truncated.ogg");
        fs::write(&truncated_ogg, &OGG[..80]).expect("write truncated ogg");
        let err = write_file_tags(&truncated_ogg, &edit_all(), &covers).expect_err("truncated ogg");
        assert!(err.to_string().contains("无法"), "{err}");
        assert_eq!(fs::read(&truncated_ogg).unwrap(), &OGG[..80]);

        let mismatch = dir.path().join("mismatch.mp3");
        fs::write(&mismatch, FLAC).expect("write flac under mp3 name");
        let err = write_file_tags(&mismatch, &edit_all(), &covers).expect_err("mismatch");
        assert!(err.to_string().contains("内容与扩展名不符"), "{err}");
        assert_eq!(fs::read(&mismatch).unwrap(), FLAC);

        assert!(scratch_files(dir.path()).is_empty());
    }

    #[test]
    fn unsupported_extension_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let covers = dir.path().join("covers");

        let wav = dir.path().join("song.wav");
        fs::write(&wav, b"RIFFxxxxWAVE").expect("write wav");
        let err = write_file_tags(&wav, &edit_all(), &covers).expect_err("wav unsupported");
        assert!(err.to_string().contains("不支持"), "{err}");
        assert_eq!(fs::read(&wav).unwrap(), b"RIFFxxxxWAVE");

        let upper = dir.path().join("SONG.WAV");
        fs::write(&upper, b"RIFFxxxxWAVE").expect("write upper wav");
        let err = write_file_tags(&upper, &edit_all(), &covers).expect_err("upper wav unsupported");
        assert!(err.to_string().contains("不支持"), "{err}");

        let no_ext = dir.path().join("song");
        fs::write(&no_ext, MP3).expect("write no-ext");
        let err = write_file_tags(&no_ext, &edit_all(), &covers).expect_err("no ext unsupported");
        assert!(err.to_string().contains("不支持"), "{err}");
        assert_eq!(fs::read(&no_ext).unwrap(), MP3);
    }

    #[test]
    fn rejects_missing_remote_and_missing_file_tracks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut lib = temp_library(dir.path());

        let err = lib
            .edit_track_tags(TrackId(999), &edit_all())
            .expect_err("missing track id");
        assert!(err.to_string().contains("不存在"), "{err}");

        lib.conn
            .execute(
                "INSERT INTO tracks (path, title, source) VALUES ('kugou:1', 'remote', 'remote')",
                [],
            )
            .expect("insert remote row");
        let remote_id = TrackId(lib.conn.last_insert_rowid());
        let err = lib
            .edit_track_tags(remote_id, &edit_all())
            .expect_err("remote track");
        assert!(err.to_string().contains("远程"), "{err}");

        let gone = dir.path().join("gone.flac");
        let mut track = Track::local(&gone);
        track.title = "gone".to_string();
        let gone_id = lib
            .upsert_track(&mut track)
            .expect("insert missing-file row");
        let err = lib
            .edit_track_tags(gone_id, &edit_all())
            .expect_err("missing file");
        assert!(err.to_string().contains("不存在"), "{err}");

        let wav = dir.path().join("song.wav");
        fs::write(&wav, b"RIFFxxxxWAVE").expect("write wav");
        let mut wav_track = Track::local(&wav);
        wav_track.title = "wav".to_string();
        let wav_id = lib.upsert_track(&mut wav_track).expect("insert wav row");
        let err = lib
            .edit_track_tags(wav_id, &edit_all())
            .expect_err("unsupported extension");
        assert!(err.to_string().contains("不支持"), "{err}");
        assert_eq!(fs::read(&wav).unwrap(), b"RIFFxxxxWAVE");
    }

    #[test]
    fn database_failure_restores_original_file_and_keeps_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut lib = temp_library(dir.path());
        let audio = dir.path().join("track.mp3");
        fs::write(&audio, MP3).expect("write fixture");
        let id = lib.ingest_path(&audio).expect("ingest").expect("indexed");
        let before_bytes = fs::read(&audio).expect("read before");
        let updated_before: i64 = lib
            .conn
            .query_row(
                "SELECT updated_at FROM tracks WHERE id = ?1",
                rusqlite::params![id.0],
                |row| row.get(0),
            )
            .expect("updated_at before");

        lib.conn
            .execute_batch(
                "CREATE TRIGGER fail_track_update BEFORE UPDATE ON tracks \
                 BEGIN SELECT RAISE(ABORT, 'forced failure'); END;",
            )
            .expect("install failing trigger");

        let err = lib
            .edit_track_tags(id, &edit_all())
            .expect_err("db failure must fail");
        let message = err.to_string();
        assert!(message.contains("恢复原文件"), "{message}");
        assert_eq!(
            fs::read(&audio).expect("read after"),
            before_bytes,
            "original bytes must be restored after a database failure"
        );
        let stored = lib.get_track(id).expect("get").expect("row present");
        assert_eq!(
            stored.title, "track",
            "row title unchanged (scanner fallback stem)"
        );
        let updated_after: i64 = lib
            .conn
            .query_row(
                "SELECT updated_at FROM tracks WHERE id = ?1",
                rusqlite::params![id.0],
                |row| row.get(0),
            )
            .expect("updated_at after");
        assert_eq!(updated_before, updated_after, "updated_at unchanged");
        assert!(scratch_files(dir.path()).is_empty(), "backup cleaned up");
    }

    #[test]
    fn edit_updates_row_timestamp_cjk_and_album_artist_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut lib = temp_library(dir.path());
        let audio = dir.path().join("song.mp3");
        fs::write(&audio, MP3).expect("write fixture");
        let id = lib.ingest_path(&audio).expect("ingest").expect("indexed");
        lib.conn
            .execute(
                "UPDATE tracks SET updated_at = 1 WHERE id = ?1",
                rusqlite::params![id.0],
            )
            .expect("reset updated_at");

        let stored = lib.edit_track_tags(id, &edit_all()).expect("edit");
        assert_eq!(stored.title, "晴天");
        assert_eq!(stored.artist, "周杰伦");
        assert_eq!(stored.album, "叶惠美");
        assert_eq!(stored.album_artist, "周杰伦");
        assert_eq!(stored.genre.as_deref(), Some("流行"));
        let updated_at: i64 = lib
            .conn
            .query_row(
                "SELECT updated_at FROM tracks WHERE id = ?1",
                rusqlite::params![id.0],
                |row| row.get(0),
            )
            .expect("updated_at");
        assert!(updated_at > 1, "updated_at must be refreshed");

        // CJK search uses the bigram table maintained by upsert_conn.
        let hits = lib.search("晴天", 10).expect("search title");
        assert!(hits.iter().any(|track| track.id == id));
        let hits = lib.search("叶惠美", 10).expect("search album");
        assert!(hits.iter().any(|track| track.id == id));

        // Clearing album_artist credits the track artist, exactly like a rescan.
        let mut cleared = edit_all();
        cleared.title = "新标题".to_string();
        cleared.artist = "新歌手".to_string();
        cleared.album_artist = String::new();
        let stored = lib.edit_track_tags(id, &cleared).expect("second edit");
        assert_eq!(stored.artist, "新歌手");
        assert_eq!(stored.album_artist, "新歌手");
        let hits = lib.search("新标题", 10).expect("search new title");
        assert!(hits.iter().any(|track| track.id == id));
        let old = lib.search("晴天", 10).expect("search old title");
        assert!(old.iter().all(|track| track.id != id));
    }

    #[test]
    fn accepts_jpeg_cover_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("song.mp3");
        fs::write(&path, MP3).expect("write fixture");
        let covers = dir.path().join("covers");

        let mut jpeg = Vec::new();
        let rgb = image::RgbImage::from_pixel(2, 2, image::Rgb([200, 30, 30]));
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
            .encode_image(&image::DynamicImage::ImageRgb8(rgb))
            .expect("encode jpeg");
        let source = dir.path().join("cover.jpg");
        fs::write(&source, &jpeg).expect("write jpeg");

        let mut edit = edit_all();
        edit.cover = CoverEdit::File(source);
        write_file_tags(&path, &edit, &covers)
            .expect("jpeg cover edit")
            .commit();

        let tagged = read_tagged(&path, "mp3").expect("re-read");
        let tag = tagged.primary_tag().expect("tag");
        let picture = tag.pictures().first().expect("picture embedded");
        assert_eq!(picture.mime_type(), Some(&MimeType::Jpeg));
        assert_eq!(picture.data(), jpeg.as_slice());
        let cached = fs::read_dir(&covers)
            .expect("read covers")
            .next()
            .expect("cached cover entry")
            .expect("cached cover dir entry")
            .path();
        assert!(
            fs::read(&cached)
                .expect("read cached cover")
                .starts_with(&[0xFF, 0xD8]),
            "cached cover is JPEG"
        );
    }
}
