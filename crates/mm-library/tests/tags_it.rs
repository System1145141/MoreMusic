//! Integration tests for single-file tag editing (M3-05).
//!
//! Every test runs against a throw-away in-memory library and the tiny synthetic
//! fixtures under `fixtures/tags/`; nothing depends on the network or on a
//! system audio codec.

use std::fs;
use std::path::Path;

use mm_core::{AppPaths, LibrarySettings, TrackId};
use mm_library::{CoverEdit, Library, LyricsEdit, TagEdit, read_track};

const MP3: &[u8] = include_bytes!("../../../fixtures/tags/tiny.mp3");
const FLAC: &[u8] = include_bytes!("../../../fixtures/tags/tiny.flac");

/// A 1x1 opaque PNG (same bytes as the scanner cover-cache test).
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn temp_library(root: &Path) -> Library {
    let paths = AppPaths::at(root);
    paths.ensure().expect("app paths");
    let mut lib = Library::open_in_memory(paths).expect("open in-memory library");
    // The tiny fixtures are shorter than the default 5 s scan threshold.
    lib.set_settings(LibrarySettings {
        min_duration_secs: 0,
        ..LibrarySettings::default()
    });
    lib
}

fn edit_with_title(title: &str) -> TagEdit {
    TagEdit {
        title: title.to_string(),
        artist: "歌手".to_string(),
        album: "专辑".to_string(),
        album_artist: "专辑艺术家".to_string(),
        track_no: Some(5),
        year: Some(2024),
        genre: "摇滚".to_string(),
        cover: CoverEdit::Keep,
        lyrics: LyricsEdit::Keep,
    }
}

#[test]
fn edit_tags_updates_row_and_refreshes_search() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut lib = temp_library(root);
    let audio = root.join("track.flac");
    fs::write(&audio, FLAC).expect("write fixture");
    let id = lib.ingest_path(&audio).expect("ingest").expect("indexed");
    assert_eq!(lib.get_track(id).expect("get").expect("row").title, "track");

    let mut first = edit_with_title("ZephyrBeforeEdit");
    first.lyrics = LyricsEdit::Set("第一行\n第二行".to_string());
    let stored = lib.edit_track_tags(id, &first).expect("first edit");
    assert_eq!(stored.id, id);
    assert_eq!(stored.title, "ZephyrBeforeEdit");
    assert_eq!(stored.artist, "歌手");
    assert_eq!(stored.album, "专辑");
    assert_eq!(stored.album_artist, "专辑艺术家");
    assert_eq!(stored.track_no, Some(5));
    assert_eq!(stored.year, Some(2024));
    assert_eq!(stored.genre.as_deref(), Some("摇滚"));
    assert_eq!(stored.path.as_deref(), Some(audio.as_path()));
    assert_eq!(stored.format.as_deref(), Some("flac"));
    let hits = lib.search("ZephyrBeforeEdit", 10).expect("search before");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, id);

    let mut second = edit_with_title("ZephyrAfterEdit");
    second.artist = "新歌手".to_string();
    let stored = lib.edit_track_tags(id, &second).expect("second edit");
    assert_eq!(stored.title, "ZephyrAfterEdit");
    assert_eq!(stored.artist, "新歌手");
    assert_eq!(stored.album_artist, "专辑艺术家");
    assert_eq!(lib.get_track(id).expect("get").expect("row"), stored);

    // The FTS trigger removed the old title and indexed the new one.
    let hits = lib.search("ZephyrAfterEdit", 10).expect("search after");
    assert!(hits.iter().any(|track| track.id == id));
    let old = lib
        .search("ZephyrBeforeEdit", 10)
        .expect("old title search");
    assert!(
        old.iter().all(|track| track.id != id),
        "the previous title must no longer be searchable"
    );

    // The written file carries the same values a later scan would read back.
    let scanned = read_track(&audio, &lib.paths().covers_dir()).expect("scan edited file");
    assert_eq!(scanned.title, "ZephyrAfterEdit");
    assert_eq!(scanned.artist, "新歌手");
    assert_eq!(scanned.album, "专辑");
    assert_eq!(scanned.album_artist, "专辑艺术家");
    assert_eq!(scanned.track_no, Some(5));
    assert_eq!(scanned.year, Some(2024));
    assert_eq!(scanned.genre.as_deref(), Some("摇滚"));
}

#[test]
fn cover_replace_and_remove_update_row_and_cache() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut lib = temp_library(root);
    let audio = root.join("cover.mp3");
    fs::write(&audio, MP3).expect("write fixture");
    let id = lib.ingest_path(&audio).expect("ingest").expect("indexed");

    let image = root.join("cover.png");
    fs::write(&image, PNG).expect("write png");
    let mut replace = edit_with_title("有封面");
    replace.cover = CoverEdit::File(image);
    let stored = lib.edit_track_tags(id, &replace).expect("cover replace");
    let cover_path = stored.cover.clone().expect("cover_path set");
    let covers_dir = lib.paths().covers_dir();
    assert!(
        cover_path.starts_with(&covers_dir),
        "cover cached under covers/"
    );
    assert!(cover_path.is_file(), "cover cache file exists");
    let cached = fs::read(&cover_path).expect("read cached cover");
    assert!(
        cached.starts_with(&[0xFF, 0xD8]),
        "cached cover is re-encoded JPEG"
    );
    let row = lib.get_track(id).expect("get").expect("row");
    assert_eq!(row.cover.as_deref(), Some(cover_path.as_path()));
    let scanned = read_track(&audio, &covers_dir).expect("scan with cover");
    assert_eq!(scanned.title, "有封面");
    assert_eq!(
        scanned.cover.as_deref(),
        Some(cover_path.as_path()),
        "the scanner derives the same cached cover path"
    );

    let mut remove = edit_with_title("无封面");
    remove.cover = CoverEdit::Remove;
    let stored = lib.edit_track_tags(id, &remove).expect("cover remove");
    assert!(
        stored.cover.is_none(),
        "cover_path cleared in returned track"
    );
    let row = lib.get_track(id).expect("get").expect("row");
    assert!(row.cover.is_none(), "cover_path cleared in the row");
    let scanned = read_track(&audio, &covers_dir).expect("scan without cover");
    assert!(
        scanned.cover.is_none(),
        "embedded cover removed from the file"
    );
}

#[test]
fn failed_and_invalid_edits_leave_file_and_library_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let mut lib = temp_library(root);
    let audio = root.join("keep.mp3");
    fs::write(&audio, MP3).expect("write fixture");
    let id = lib.ingest_path(&audio).expect("ingest").expect("indexed");
    let before_bytes = fs::read(&audio).expect("read before");
    let before_track = lib.get_track(id).expect("get").expect("row");

    let mut bad_cover = edit_with_title("不应该写入");
    bad_cover.cover = CoverEdit::File(root.join("missing.png"));
    let err = lib
        .edit_track_tags(id, &bad_cover)
        .expect_err("missing cover");
    assert!(err.to_string().contains("封面"), "{err}");
    assert_eq!(fs::read(&audio).expect("read"), before_bytes);
    assert_eq!(lib.get_track(id).expect("get").expect("row"), before_track);

    let err = lib
        .edit_track_tags(TrackId(424242), &edit_with_title("x"))
        .expect_err("missing track id");
    assert!(err.to_string().contains("不存在"), "{err}");

    fs::write(&audio, b"corrupted after ingest").expect("corrupt fixture");
    let err = lib
        .edit_track_tags(id, &edit_with_title("x"))
        .expect_err("corrupt file");
    assert!(err.to_string().contains("无法"), "{err}");
    assert_eq!(fs::read(&audio).expect("read"), b"corrupted after ingest");
    assert_eq!(lib.get_track(id).expect("get").expect("row"), before_track);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(&audio, MP3).expect("restore fixture");
        fs::set_permissions(&audio, fs::Permissions::from_mode(0o444)).expect("chmod 0444");
        let err = lib
            .edit_track_tags(id, &edit_with_title("x"))
            .expect_err("read-only file");
        assert!(err.to_string().contains("只读"), "{err}");
        assert_eq!(fs::read(&audio).expect("read"), MP3);
        assert_eq!(lib.get_track(id).expect("get").expect("row"), before_track);
        fs::set_permissions(&audio, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
    }

    let leftovers: Vec<String> = fs::read_dir(root)
        .expect("read dir")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().to_string();
            (name.contains(".mmtmp") || name.contains(".mmbak") || name.contains(".mmold"))
                .then_some(name)
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "scratch files left behind: {leftovers:?}"
    );
}
