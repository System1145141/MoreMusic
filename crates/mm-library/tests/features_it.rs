//! Integration tests for the 2026-12 feature work: prune, incremental watch,
//! CJK search, playlist completeness, backup import and the content-addressed
//! cover cache.
//!
//! Every test uses a throwaway database in a temp directory and the hand-written
//! PCM WAV helper from `library_it.rs`, so nothing needs the network.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mm_core::{AppPaths, LibrarySettings, Track, TrackId};
use mm_library::{Library, Watcher, cjk};

/// Open a library rooted at a fresh temp directory.
fn temp_library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let lib = Library::open(&paths).expect("open library");
    (dir, lib)
}

/// Build a local track with the given metadata (the file need not exist).
fn track(path: &Path, title: &str, artist: &str, album: &str) -> Track {
    let mut track = Track::local(path);
    track.title = title.to_string();
    track.artist = artist.to_string();
    track.album_artist = artist.to_string();
    track.album = album.to_string();
    track.duration_ms = 60_000;
    track.format = Some("flac".to_string());
    track
}

/// Write a 16-bit mono PCM WAV of `seconds` length.
fn write_wav(path: &Path, seconds: u32) {
    const RATE: u32 = 8_000;
    let data_len = RATE * seconds * 2;
    let mut bytes: Vec<u8> = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
    std::fs::write(path, bytes).expect("write wav");
}

fn settings_for(root: &Path) -> LibrarySettings {
    LibrarySettings {
        roots: vec![root.to_path_buf()],
        min_duration_secs: 0,
        ..LibrarySettings::default()
    }
}

// ------------------------------------------------------------------ L1 prune

#[test]
fn prune_removes_missing_tracks_and_orphan_browse_rows() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("mkdir");
    write_wav(&music.join("keep.wav"), 2);
    lib.set_settings(settings_for(&music));
    lib.scan(std::slice::from_ref(&music), &|_| {})
        .expect("scan");
    assert_eq!(lib.count_tracks().expect("count"), 1);

    // A tagged track inside the root whose file is gone.
    let mut ghost = track(&music.join("ghost.flac"), "Ghost", "周杰伦", "叶惠美");
    let ghost_id = lib.upsert_track(&mut ghost).expect("ghost");
    assert_eq!(lib.count_tracks().expect("count"), 2);
    assert_eq!(lib.albums().expect("albums").len(), 1);
    assert_eq!(lib.artists().expect("artists").len(), 1);

    let report = lib
        .prune_missing(std::slice::from_ref(&music))
        .expect("prune");
    assert_eq!(report.removed, 1, "only the missing file goes away");
    assert_eq!(report.albums, 1, "the album row had no tracks left");
    assert_eq!(report.artists, 1, "the artist row had no tracks left");
    assert!(lib.get_track(ghost_id).expect("get").is_none());
    assert_eq!(lib.count_tracks().expect("count"), 1);
    assert!(lib.albums().expect("albums").is_empty());
    assert!(lib.artists().expect("artists").is_empty());

    // Running the same prune again changes nothing.
    let again = lib.prune_missing(&[music]).expect("prune again");
    assert!(again.is_empty());
}

#[test]
fn scan_prunes_only_inside_the_roots_it_walked() {
    let (dir, mut lib) = temp_library();
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir_all(&a).expect("mkdir a");
    std::fs::create_dir_all(&b).expect("mkdir b");
    write_wav(&a.join("one.wav"), 2);
    write_wav(&b.join("two.wav"), 2);
    lib.set_settings(LibrarySettings {
        roots: vec![a.clone(), b.clone()],
        min_duration_secs: 0,
        ..LibrarySettings::default()
    });
    lib.scan(&[a.clone(), b.clone()], &|_| {}).expect("scan");
    assert_eq!(lib.count_tracks().expect("count"), 2);

    std::fs::remove_file(a.join("one.wav")).expect("delete a");
    std::fs::remove_file(b.join("two.wav")).expect("delete b");

    // Scanning root `a` only may not touch root `b`'s rows.
    let report = lib.scan(&[a], &|_| {}).expect("rescan");
    assert_eq!(report.removed, 1, "only root a is pruned");
    let left: Vec<String> = lib
        .tracks(&mm_library::TrackQuery::new())
        .expect("tracks")
        .into_iter()
        .filter_map(|track| track.path)
        .map(|path| path.to_string_lossy().to_string())
        .collect();
    assert_eq!(left.len(), 1);
    assert!(left[0].contains("b\\two.wav") || left[0].contains("b/two.wav"));
}

#[test]
fn pruning_can_be_switched_off_and_needs_a_real_root() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("mkdir");
    write_wav(&music.join("gone.wav"), 2);
    let mut settings = settings_for(&music);
    settings.prune_missing = false;
    lib.set_settings(settings);
    lib.scan(std::slice::from_ref(&music), &|_| {})
        .expect("scan");
    std::fs::remove_file(music.join("gone.wav")).expect("delete");
    let report = lib.scan(&[music], &|_| {}).expect("rescan");
    assert_eq!(report.removed, 0);
    assert_eq!(lib.count_tracks().expect("count"), 1, "row is kept");

    // No usable root at all: refuse instead of deleting everything.
    let (_empty_dir, mut bare) = temp_library();
    let err = bare.prune_missing(&[]).expect_err("must refuse");
    assert!(err.to_string().contains("没有可用的库根目录"));
}

// ------------------------------------------------- L2 watcher -> change set

#[test]
fn watcher_batch_indexes_and_removes_files() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("mkdir");
    lib.set_settings(settings_for(&music));

    let mut watcher = Watcher::watch_with(
        std::slice::from_ref(&music),
        None,
        Duration::from_millis(120),
    )
    .expect("watch");

    write_wav(&music.join("new.wav"), 2);
    let changes = watcher
        .recv_changes(Duration::from_secs(10))
        .expect("change batch");
    assert_eq!(changes.added().count(), 1, "one path per file");
    let report = lib.apply_changes(&changes).expect("apply");
    assert_eq!(report.indexed, 1);
    assert!(report.is_clean());
    assert_eq!(lib.count_tracks().expect("count"), 1);

    std::fs::remove_file(music.join("new.wav")).expect("delete");
    let changes = watcher
        .recv_changes(Duration::from_secs(10))
        .expect("removal batch");
    assert_eq!(changes.removed().count(), 1);
    let report = lib.apply_changes(&changes).expect("apply removal");
    assert_eq!(report.removed, 1);
    assert_eq!(lib.count_tracks().expect("count"), 0);
    watcher.stop();
    assert!(!watcher.is_running());
}

#[test]
fn change_set_apply_is_idempotent_for_unknown_paths() {
    let (_dir, mut lib) = temp_library();
    let changes = mm_library::ChangeSet::from_events([
        mm_library::WatchEvent::Removed(PathBuf::from("C:/nowhere/x.flac")),
        mm_library::WatchEvent::Added(PathBuf::from("C:/nowhere/y.flac")),
    ]);
    let report = lib.apply_changes(&changes).expect("apply");
    assert_eq!(report.removed, 0);
    assert_eq!(report.indexed, 0);
    assert_eq!(report.skipped, 2);
}

// ------------------------------------------------------------ L3 CJK search

#[test]
fn cjk_bigram_search_finds_a_substring_of_a_name() {
    let (_dir, mut lib) = temp_library();
    for (file, title, artist, album) in [
        ("1.flac", "晴天", "周杰伦", "叶惠美"),
        ("2.flac", "七里香", "周杰伦", "七里香"),
        ("3.flac", "稻香", "周杰伦", "魔杰座"),
        ("4.flac", "杰伦的歌", "群星", "合辑"),
        ("5.flac", "Sunny Day", "Jay Chou", "Common Jasmin"),
    ] {
        let mut t = track(
            &PathBuf::from(format!("C:/Music/{file}")),
            title,
            artist,
            album,
        );
        lib.upsert_track(&mut t).expect("insert");
    }

    // The old FTS5 tokenizer could only match「周杰伦」as a whole word.
    let hits = lib.search("杰伦", 10).expect("search 杰伦");
    assert_eq!(hits.len(), 4, "three songs plus the title: {hits:?}");
    assert!(
        hits.iter()
            .all(|hit| hit.artist == "周杰伦" || hit.title == "杰伦的歌"),
        "unexpected hits: {hits:?}"
    );
    // Title matches rank before artist-only matches.
    assert_eq!(hits[0].title, "杰伦的歌");

    assert_eq!(lib.search("周杰", 10).expect("search 周杰").len(), 3);
    assert_eq!(lib.search("周杰伦", 10).expect("search full").len(), 3);
    assert_eq!(lib.search("叶惠美", 10).expect("search album").len(), 1);
    assert_eq!(lib.search_tracks("杰伦", 10).expect("alias").len(), 4);
    // Latin queries still take the unicode61 path.
    assert_eq!(lib.search("chou", 10).expect("ascii").len(), 1);
    // A single CJK character cannot be a bigram: the ranked LIKE path covers it.
    assert_eq!(lib.search("伦", 10).expect("single char").len(), 4);
    assert!(lib.search("不存在的歌", 10).expect("no hit").is_empty());
}

#[test]
fn cjk_index_is_rebuilt_on_open_for_an_existing_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");

    {
        let mut lib = Library::open(&paths).expect("open");
        let mut t = track(Path::new("C:/Music/j.flac"), "晴天", "周杰伦", "叶惠美");
        lib.upsert_track(&mut t).expect("insert");
        assert_eq!(lib.search("杰伦", 10).expect("search").len(), 1);
    }
    // Re-opening must not duplicate or lose index rows.
    let lib = Library::open(&paths).expect("reopen");
    assert_eq!(lib.search("杰伦", 10).expect("search").len(), 1);
    assert_eq!(
        lib.schema_version().expect("version"),
        mm_library::SCHEMA_VERSION
    );
}

#[test]
fn cjk_bigrams_are_the_documented_shape() {
    assert_eq!(cjk::bigrams("周杰伦"), ["周杰", "杰伦"]);
    assert!(cjk::bigrams("杰").is_empty());
    assert_eq!(cjk::segment("叶惠美"), "叶惠 惠美");
}

#[test]
fn cjk_index_backfills_after_a_schema_upgrade() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    {
        let mut lib = Library::open(&paths).expect("open");
        let mut t = track(
            &PathBuf::from("C:/Music/x.flac"),
            "晴天",
            "周杰伦",
            "叶惠美",
        );
        lib.upsert_track(&mut t).expect("insert");
    }
    // Simulate a database written before the CJK index existed: empty table and
    // a stale marker. Re-opening must rebuild it exactly once.
    {
        let conn = mm_library::schema::open(&paths.db_file()).expect("open raw");
        conn.execute("DELETE FROM tracks_cjk", []).expect("wipe");
        conn.execute("UPDATE kv SET value = '0' WHERE key = 'cjk-index'", [])
            .expect("reset marker");
    }
    let lib = Library::open(&paths).expect("reopen");
    let conn = mm_library::schema::open(&paths.db_file()).expect("open raw");
    let rows: i64 = conn
        .query_row("SELECT count(*) FROM tracks_cjk", [], |row| row.get(0))
        .expect("count");
    assert_eq!(rows, 1, "the bigram rows were rebuilt");
    assert_eq!(lib.search("杰伦", 10).expect("search").len(), 1);
    let marker: String = conn
        .query_row("SELECT value FROM kv WHERE key = 'cjk-index'", [], |row| {
            row.get(0)
        })
        .expect("marker");
    assert_eq!(marker, "1");
}

// --------------------------------------------------------- L4 playlist CRUD

#[test]
fn playlist_rename_move_and_delete_are_public_and_correct() {
    let (_dir, mut lib) = temp_library();
    let mut ids: Vec<TrackId> = Vec::new();
    for index in 0..3 {
        let mut t = track(
            &PathBuf::from(format!("C:/Music/pl{index}.flac")),
            &format!("Track {index}"),
            "Artist",
            "Album",
        );
        ids.push(lib.upsert_track(&mut t).expect("insert"));
    }
    let first = lib.create_playlist("通勤").expect("create");
    let second = lib.create_playlist("夜跑").expect("create second");
    assert_eq!(lib.add_to_playlist(first.id, &ids).expect("add"), 3);

    // Move: 0 -> 2 puts the first item last.
    lib.move_playlist_item(first.id, 0, 2).expect("move");
    let titles: Vec<String> = lib
        .playlist_tracks(first.id)
        .expect("tracks")
        .into_iter()
        .map(|track| track.title)
        .collect();
    assert_eq!(titles, ["Track 1", "Track 2", "Track 0"]);

    // Out-of-range moves are no-ops, not errors, and never reorder anything.
    lib.move_playlist_item(first.id, 9, 0).expect("no-op");
    lib.move_playlist_item(first.id, 1, 99).expect("clamped");
    let titles: Vec<String> = lib
        .playlist_tracks(first.id)
        .expect("tracks")
        .into_iter()
        .map(|track| track.title)
        .collect();
    assert_eq!(titles, ["Track 1", "Track 0", "Track 2"]);

    // Rename: accepted once, rejected when it collides, rejected when empty.
    lib.rename_playlist(first.id, "  开车  ").expect("rename");
    assert_eq!(
        lib.playlist(first.id).expect("get").expect("present").name,
        "开车"
    );
    assert!(lib.rename_playlist(first.id, second.name.as_str()).is_err());
    assert!(lib.rename_playlist(first.id, "  ").is_err());
    // Renaming to the same name is allowed.
    lib.rename_playlist(first.id, "开车").expect("same name");

    // Removing a track that is not there reports 0.
    assert_eq!(
        lib.remove_from_playlist(second.id, &[ids[0]])
            .expect("remove"),
        0
    );

    // Delete removes the playlist and its items but never the tracks.
    assert!(lib.delete_playlist(first.id).expect("delete"));
    assert!(lib.playlist(first.id).expect("get").is_none());
    assert!(lib.playlist_tracks(first.id).expect("items").is_empty());
    assert_eq!(lib.count_tracks().expect("count"), 3);
    assert!(!lib.delete_playlist(first.id).expect("delete again"));
}

// ---------------------------------------------------------- L5 backup import

#[test]
fn import_backup_merges_and_keeps_local_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let mut lib = Library::open(&paths).expect("open");

    let mut ids: Vec<TrackId> = Vec::new();
    for index in 0..3 {
        let file = dir.path().join(format!("song{index}.flac"));
        std::fs::write(&file, b"x").expect("touch");
        let mut t = track(&file, &format!("Song {index}"), "Artist", "Album");
        ids.push(lib.upsert_track(&mut t).expect("insert"));
    }
    let playlist = lib.create_playlist("驾驶").expect("playlist");
    lib.add_to_playlist(playlist.id, &ids[..2]).expect("add");
    lib.set_favorite(ids[0], true).expect("fav");
    lib.set_rating(ids[2], 5).expect("rating");
    lib.record_play(ids[1], 42).expect("play");
    let file = lib.export_backup(dir.path()).expect("export");
    let doc = lib.preview_backup(&file).expect("preview");
    assert_eq!(
        doc.schema_version,
        mm_library::backup::BACKUP_SCHEMA_VERSION
    );

    // Now change the library: the playlist disappears, the rating is cleared and
    // an unrelated local playlist appears.
    lib.delete_playlist(playlist.id).expect("delete playlist");
    lib.set_rating(ids[2], 0).expect("clear rating");
    let local = lib.create_playlist("本地").expect("local playlist");
    lib.add_to_playlist(local.id, &ids[2..]).expect("local add");
    lib.set_favorite(ids[2], true).expect("local fav");

    let report = lib.import_backup(&file).expect("import");
    assert_eq!(report.missing, 0);
    assert_eq!(report.tracks_linked, 2);
    assert_eq!(report.ratings, 1);
    assert!(report.playlists >= 1);

    let restored = lib
        .playlist_by_name("驾驶")
        .expect("by name")
        .expect("playlist back");
    assert_eq!(lib.playlist_tracks(restored.id).expect("tracks").len(), 2);
    // Local-only data survived the import.
    assert!(lib.playlist_by_name("本地").expect("by name").is_some());
    assert!(lib.is_favorite(ids[2]).expect("local favorite kept"));
    assert_eq!(
        lib.get_track(ids[2]).expect("get").expect("track").rating,
        5,
        "the rating from the backup is applied"
    );

    // Importing the same file twice is idempotent (no duplicate playlist rows).
    let before = lib.playlists().expect("playlists").len();
    lib.import_backup(&file).expect("import again");
    assert_eq!(lib.playlists().expect("playlists").len(), before);

    // The parsed document can be imported directly into another library.
    let other_dir = tempfile::tempdir().expect("tempdir");
    let other_paths = AppPaths::at(other_dir.path());
    other_paths.ensure().expect("paths");
    let mut other = Library::open(&other_paths).expect("open other");
    for index in 0..3 {
        let file = dir.path().join(format!("song{index}.flac"));
        let mut t = track(&file, &format!("Song {index}"), "Artist", "Album");
        other.upsert_track(&mut t).expect("insert");
    }
    let report = other.import_snapshot(&doc).expect("import snapshot");
    assert_eq!(report.missing, 0);
    assert!(other.playlist_by_name("驾驶").expect("by name").is_some());
}

#[test]
fn a_broken_backup_never_damages_the_library() {
    let (dir, mut lib) = temp_library();
    let mut t = track(Path::new("C:/Music/keep.flac"), "Keep", "Artist", "Album");
    lib.upsert_track(&mut t).expect("insert");
    let playlist = lib.create_playlist("保留").expect("playlist");

    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, b"{ not json").expect("write");
    assert!(lib.import_backup(&broken).is_err());
    assert!(lib.preview_backup(&broken).is_err());

    // A newer format version is rejected instead of half-applied.
    let newer = dir.path().join("newer.json");
    std::fs::write(
        &newer,
        br#"{"schemaVersion": 99, "playlists": [{"name": "x", "tracks": []}]}"#,
    )
    .expect("write");
    let err = lib.import_backup(&newer).expect_err("newer version");
    assert!(err.to_string().contains("newer"), "got: {err}");

    assert_eq!(lib.playlists().expect("playlists").len(), 1);
    assert_eq!(lib.count_tracks().expect("count"), 1);
    assert_eq!(
        lib.playlist(playlist.id)
            .expect("get")
            .expect("present")
            .name,
        "保留"
    );
}

// --------------------------------------------------- L7 content-addressed art

#[test]
fn cover_files_are_content_addressed_and_never_collide() {
    let dir = tempfile::tempdir().expect("tempdir");
    let jpeg_a = dir.path().join("a.jpg");
    let jpeg_b = dir.path().join("b.jpg");
    // Two distinct, valid JPEG payloads (1x1 px, different quality markers are
    // enough to differ in content).
    std::fs::write(&jpeg_a, b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A").expect("write");
    std::fs::write(&jpeg_b, b"\xFF\xD8\xFF\xE0not-really-a-jpeg-B").expect("write");
    let covers = dir.path().join("covers");

    let first = mm_library::scanner::write_cover(
        b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A",
        "叶惠美",
        "周杰伦",
        &covers,
    )
    .expect("cover a");
    let second = mm_library::scanner::write_cover(
        b"\xFF\xD8\xFF\xE0not-really-a-jpeg-B",
        "叶惠美",
        "周杰伦",
        &covers,
    )
    .expect("cover b");
    assert_ne!(first, second, "same album, different art");

    // The same image from another track reuses the same file.
    let again = mm_library::scanner::write_cover(
        b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A",
        "七里香",
        "周杰伦",
        &covers,
    )
    .expect("cover again");
    assert_eq!(first, again);

    // A legacy album+artist file is reused when it holds the same bytes, and
    // ignored when it does not.
    let legacy_dir = dir.path().join("legacy");
    std::fs::create_dir_all(&legacy_dir).expect("mkdir");
    let legacy = legacy_dir.join(mm_library::scanner::cover_file_name("叶惠美", "周杰伦"));
    std::fs::write(&legacy, b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A").expect("legacy");
    let reused = mm_library::scanner::write_cover(
        b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A",
        "叶惠美",
        "周杰伦",
        &legacy_dir,
    )
    .expect("legacy reused");
    assert_eq!(reused, legacy, "identical legacy art is kept");

    std::fs::write(&legacy, b"\xFF\xD8stale-wrong-cover").expect("stale legacy");
    let fresh = mm_library::scanner::write_cover(
        b"\xFF\xD8\xFF\xE0not-really-a-jpeg-A",
        "叶惠美",
        "周杰伦",
        &legacy_dir,
    )
    .expect("fresh");
    assert_ne!(fresh, legacy, "a stale legacy file is not served");
}
