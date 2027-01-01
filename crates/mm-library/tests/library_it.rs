//! Integration tests for the library facade (SQLite + scanner + backup).
//!
//! Every test runs against a throwaway database inside a temp directory; the only
//! audio file is a hand-written PCM WAV so nothing depends on the network or on
//! binary fixtures.

use std::path::{Path, PathBuf};

use mm_core::{AppPaths, LibrarySettings, SortKey, Track, TrackId};
use mm_library::{Library, ScanIssueKind, TrackQuery};

/// Open a library rooted at a fresh temp directory.
fn temp_library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let lib = Library::open(&paths).expect("open library");
    (dir, lib)
}

/// Build a local track with the given metadata (the file need not exist).
fn track(path: &Path, title: &str, artist: &str, album: &str, duration_ms: u64) -> Track {
    let mut track = Track::local(path);
    track.title = title.to_string();
    track.artist = artist.to_string();
    track.album_artist = artist.to_string();
    track.album = album.to_string();
    track.duration_ms = duration_ms;
    track.format = Some("flac".to_string());
    track
}

/// Write a 16-bit mono PCM WAV of `seconds` length.
fn write_wav(path: &Path, seconds: u32) {
    const RATE: u32 = 8_000;
    const CHANNELS: u16 = 1;
    let data_len = RATE * seconds * 2;
    let mut bytes: Vec<u8> = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&CHANNELS.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
    std::fs::write(path, bytes).expect("write wav");
}

#[test]
fn upsert_dedupes_by_path_and_keeps_user_data() {
    let (_dir, mut lib) = temp_library();
    let path = PathBuf::from("C:/Music/a.flac");
    let mut first = track(&path, "晴天", "周杰伦", "叶惠美", 269_000);
    let id = lib.upsert_track(&mut first).expect("insert");
    assert!(id.is_persisted());
    assert_eq!(lib.count_tracks().expect("count"), 1);

    lib.set_rating(id, 4).expect("rate");
    lib.record_play(id, 1_000).expect("play");

    let mut again = track(&path, "晴天 (Live)", "周杰伦", "叶惠美", 270_000);
    let second = lib.upsert_track(&mut again).expect("update");
    assert_eq!(id, second, "same path must reuse the row");
    assert_eq!(lib.count_tracks().expect("count"), 1);
    let stored = lib.get_track(id).expect("get").expect("present");
    assert_eq!(stored.title, "晴天 (Live)");
    assert_eq!(stored.rating, 4, "rating is user data and survives reindex");
    assert_eq!(stored.play_count, 1, "play count survives reindex");
}

#[test]
fn full_text_search_handles_cjk_and_ascii() {
    let (_dir, mut lib) = temp_library();
    let mut a = track(
        Path::new("C:/Music/1.flac"),
        "晴天",
        "周杰伦",
        "叶惠美",
        269_000,
    );
    let mut b = track(
        Path::new("C:/Music/2.flac"),
        "Sunny Day",
        "Jay Chou",
        "Common Jasmin",
        200_000,
    );
    let mut c = track(
        Path::new("C:/Music/3.flac"),
        "七里香",
        "周杰伦",
        "七里香",
        299_000,
    );
    lib.upsert_track(&mut a).expect("a");
    lib.upsert_track(&mut b).expect("b");
    lib.upsert_track(&mut c).expect("c");

    let hits = lib.search("晴天", 10).expect("search cjk");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "晴天");

    let hits = lib.search("chou", 10).expect("search ascii");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "Sunny Day");

    // Album-only terms are indexed too.
    let hits = lib.search("叶惠美", 10).expect("search album");
    assert_eq!(hits.len(), 1);

    // The LIKE path (used by TrackQuery::text) is independent of FTS.
    let hits = lib
        .tracks(&TrackQuery::new().text("七里香"))
        .expect("like search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].title, "七里香");

    // FTS-safe query for punctuation is normalised, not an error.
    assert!(lib.search("Sunny & Day", 10).is_ok());
}

#[test]
fn sorting_and_pagination_are_stable() {
    let (_dir, mut lib) = temp_library();
    for (index, title) in ["C", "A", "E", "B", "D"].iter().enumerate() {
        let mut t = track(
            Path::new(&format!("C:/Music/{index}.flac")),
            title,
            "Artist",
            "Album",
            u64::from(index as u32) * 1000,
        );
        lib.upsert_track(&mut t).expect("insert");
    }
    assert_eq!(lib.count_tracks().expect("count"), 5);

    let all = lib
        .tracks(&TrackQuery::new().sort(SortKey::Title))
        .expect("all");
    let titles: Vec<&str> = all.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["A", "B", "C", "D", "E"]);

    let page = lib
        .tracks(&TrackQuery::new().sort(SortKey::Title).take(2).skip(2))
        .expect("page");
    let titles: Vec<&str> = page.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["C", "D"]);

    let desc = lib
        .tracks(&TrackQuery::new().sort(SortKey::Title).descending(true))
        .expect("desc");
    let titles: Vec<&str> = desc.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["E", "D", "C", "B", "A"]);
}

#[test]
fn playlist_add_remove_and_reorder() {
    let (_dir, mut lib) = temp_library();
    let mut ids = Vec::new();
    for index in 0..3 {
        let mut t = track(
            Path::new(&format!("C:/Music/p{index}.flac")),
            &format!("Track {index}"),
            "Artist",
            "Album",
            1000,
        );
        ids.push(lib.upsert_track(&mut t).expect("insert"));
    }
    let playlist = lib.create_playlist("通勤").expect("create");
    assert_eq!(playlist.name, "通勤");
    let added = lib.add_to_playlist(playlist.id, &ids).expect("add");
    assert_eq!(added, 3);
    // Adding twice is a no-op.
    assert_eq!(
        lib.add_to_playlist(playlist.id, &ids).expect("add again"),
        0
    );
    let items = lib.playlist_tracks(playlist.id).expect("tracks");
    let titles: Vec<&str> = items.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["Track 0", "Track 1", "Track 2"]);

    let removed = lib
        .remove_from_playlist(playlist.id, &[ids[1]])
        .expect("remove");
    assert_eq!(removed, 1);
    let items = lib.playlist_tracks(playlist.id).expect("tracks");
    assert_eq!(items.len(), 2);

    lib.reorder_playlist(playlist.id, &[ids[2], ids[0]])
        .expect("reorder");
    let items = lib.playlist_tracks(playlist.id).expect("tracks");
    let titles: Vec<&str> = items.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["Track 2", "Track 0"]);

    // Duplicate names are rejected with a Chinese message.
    let err = lib.create_playlist("通勤").expect_err("duplicate");
    assert!(err.to_string().contains("已存在"));
    assert!(lib.delete_playlist(playlist.id).expect("delete"));
    assert!(lib.playlists().expect("list").is_empty());
}

#[test]
fn favorites_toggle_on_and_off() {
    let (_dir, mut lib) = temp_library();
    let mut t = track(Path::new("C:/Music/fav.flac"), "Fav", "A", "B", 1000);
    let id = lib.upsert_track(&mut t).expect("insert");
    assert!(!lib.is_favorite(id).expect("state"));
    assert!(lib.toggle_favorite(id).expect("toggle on"));
    assert!(lib.is_favorite(id).expect("state"));
    assert_eq!(lib.favorites().expect("list").len(), 1);
    assert_eq!(
        lib.tracks(&TrackQuery::new().favorites())
            .expect("query")
            .len(),
        1
    );
    assert!(!lib.toggle_favorite(id).expect("toggle off"));
    assert!(lib.favorites().expect("list").is_empty());
}

#[test]
fn history_is_capped_and_ordered() {
    let (_dir, mut lib) = temp_library();
    let mut t = track(Path::new("C:/Music/h.flac"), "H", "A", "B", 1000);
    let id = lib.upsert_track(&mut t).expect("insert");
    for step in 0..1005i64 {
        lib.record_play(id, 10_000 + step).expect("play");
    }
    let entries = lib.history_entries(0).expect("history");
    assert_eq!(entries.len(), mm_library::HISTORY_CAP);
    assert_eq!(entries[0].played_at, 10_000 + 1004, "newest first");
    let plays = lib.get_track(id).expect("get").expect("track");
    assert_eq!(plays.play_count, 1005, "play count is not capped");
}

#[test]
fn backup_and_restore_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let mut lib = Library::open(&paths).expect("open");

    let mut ids = Vec::new();
    for index in 0..3 {
        let file = dir.path().join(format!("song{index}.flac"));
        std::fs::write(&file, b"x").expect("touch");
        let mut t = track(&file, &format!("Song {index}"), "Artist", "Album", 1000);
        ids.push(lib.upsert_track(&mut t).expect("insert"));
    }
    let playlist = lib.create_playlist("驾驶").expect("playlist");
    lib.add_to_playlist(playlist.id, &ids[..2]).expect("add");
    lib.set_favorite(ids[0], true).expect("fav");
    lib.set_rating(ids[2], 5).expect("rating");
    lib.record_play(ids[1], 42).expect("play");

    let file = lib.backup_to(dir.path()).expect("backup");
    let name = file
        .file_name()
        .expect("name")
        .to_string_lossy()
        .to_string();
    assert!(name.starts_with("moremusic-backup-"));
    assert!(name.ends_with(".json"));

    // Restore into a second database that already knows the same files.
    let other_dir = tempfile::tempdir().expect("tempdir");
    let other_paths = AppPaths::at(other_dir.path());
    other_paths.ensure().expect("paths");
    let mut fresh = Library::open(&other_paths).expect("open fresh");
    let mut fresh_ids = Vec::new();
    for index in 0..3 {
        let file = dir.path().join(format!("song{index}.flac"));
        let mut t = track(&file, &format!("Song {index}"), "Artist", "Album", 1000);
        fresh_ids.push(fresh.upsert_track(&mut t).expect("insert"));
    }
    let report = fresh.restore_from(&file).expect("restore");
    assert_eq!(report.missing, 0);
    assert_eq!(report.tracks_linked, 2);
    assert!(report.playlists >= 1);
    assert!(report.favorites >= 1);
    assert!(report.ratings >= 1);
    assert!(report.history >= 1);

    let restored = fresh
        .playlist_by_name("驾驶")
        .expect("by name")
        .expect("playlist");
    assert_eq!(fresh.playlist_tracks(restored.id).expect("tracks").len(), 2);
    assert!(fresh.is_favorite(fresh_ids[0]).expect("fav"));
    assert_eq!(
        fresh
            .get_track(fresh_ids[2])
            .expect("get")
            .expect("track")
            .rating,
        5
    );

    // A library that does not know the files reports them as missing.
    let third_dir = tempfile::tempdir().expect("tempdir");
    let third_paths = AppPaths::at(third_dir.path());
    third_paths.ensure().expect("paths");
    let mut empty = Library::open(&third_paths).expect("open empty");
    let report = empty.restore_from(&file).expect("restore empty");
    assert!(report.tracks_linked == 0);
    assert!(report.missing >= 2);
}

#[test]
fn scanner_indexes_wav_and_collects_errors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let mut lib = Library::open(&paths).expect("open");

    let music = dir.path().join("music");
    std::fs::create_dir_all(music.join(".hidden")).expect("mkdir");
    write_wav(&music.join("good.wav"), 6);
    std::fs::write(music.join("broken.mp3"), b"not audio at all").expect("write");
    std::fs::write(music.join("notes.txt"), b"text").expect("write");
    write_wav(&music.join(".hidden").join("skipped.wav"), 6);

    let settings = LibrarySettings {
        roots: vec![music.clone()],
        ..LibrarySettings::default()
    };
    lib.set_settings(settings);

    let seen_progress = std::sync::atomic::AtomicU64::new(0);
    let report = lib
        .scan(std::slice::from_ref(&music), &|progress| {
            seen_progress.store(progress.seen, std::sync::atomic::Ordering::Relaxed);
        })
        .expect("scan");
    assert_eq!(report.seen, 2, "only audio files are counted");
    assert_eq!(report.indexed, 1);
    assert_eq!(report.error_count(), 1);
    assert!(report.errors[0].path.ends_with("broken.mp3"));
    assert_eq!(lib.count_tracks().expect("count"), 1);
    let stored = lib
        .tracks(&TrackQuery::new())
        .expect("tracks")
        .pop()
        .expect("one track");
    assert!(
        stored.duration_ms >= 5_000,
        "wav duration read from properties"
    );
    assert!(report.summary().contains("扫描完成"));

    // Second pass: the unchanged WAV is skipped, the broken file still errors.
    let report = lib.scan(&[music], &|_| {}).expect("rescan");
    assert_eq!(report.seen, 2);
    assert_eq!(report.indexed, 0);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.error_count(), 1);
    assert_eq!(lib.count_tracks().expect("count"), 1);
    let stats = lib.stats().expect("stats");
    assert_eq!(stats.tracks, 1);
    assert!(stats.last_scan.is_some());
}

#[test]
fn scan_report_counts_changes_and_bounds_examples_by_category() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    let album = music.join("album");
    std::fs::create_dir_all(&album).unwrap();
    let kept = album.join("kept.wav");
    let gone = music.join("gone.wav");
    write_wav(&kept, 6);
    write_wav(&gone, 6);
    for i in 0..12 {
        write_wav(&music.join(format!("short-{i}.wav")), 1);
    }
    for file in ["unsupported.APE", "excluded.mp3", "notes.txt"] {
        std::fs::write(music.join(file), b"ignored contents").unwrap();
    }
    std::fs::write(music.join("broken.wav"), b"not audio").unwrap();
    lib.set_settings(LibrarySettings {
        extensions: vec!["wav".to_owned()],
        min_duration_secs: 5,
        prune_missing: true,
        ..LibrarySettings::default()
    });

    let first = lib.scan(&[music.clone(), album], &|_| {}).unwrap();
    assert_eq!((first.added, first.updated, first.removed), (2, 0, 0));
    assert_eq!((first.seen, first.indexed, first.skipped), (18, 2, 15));
    assert_eq!(first.min_duration_secs, 5);
    assert_eq!(first.details.short_files, 12);
    assert_eq!(first.details.duplicate_files, 1);
    assert_eq!(first.details.unsupported_files, 1);
    assert_eq!(first.details.excluded_files, 1);
    assert_eq!(first.details.read_errors, 1);
    assert_eq!(first.error_count(), 1);
    assert_eq!(
        first
            .details
            .examples
            .iter()
            .filter(|item| item.kind == ScanIssueKind::ShortFile)
            .count(),
        10
    );
    assert!(first.details.examples.iter().any(|item| {
        item.kind == ScanIssueKind::UnsupportedFormat && item.path.ends_with("unsupported.APE")
    }));

    let original = lib.track_by_path(&kept).unwrap().unwrap().id;
    write_wav(&kept, 7);
    std::fs::remove_file(gone).unwrap();
    let second = lib.scan(&[music], &|_| {}).unwrap();
    assert_eq!((second.added, second.updated, second.removed), (0, 1, 1));
    assert_eq!(lib.track_by_path(&kept).unwrap().unwrap().id, original);
}

#[test]
fn stats_and_kv_round_trip() {
    let (_dir, mut lib) = temp_library();
    let mut t = track(Path::new("C:/Music/s.flac"), "S", "A", "B", 60_000);
    let id = lib.upsert_track(&mut t).expect("insert");
    let _ = id;
    let stats = lib.stats().expect("stats");
    assert_eq!(stats.tracks, 1);
    assert_eq!(stats.albums, 1);
    assert_eq!(stats.artists, 1);
    assert_eq!(stats.total_duration_ms, 60_000);
    assert!(lib.kv_get("theme").expect("get").is_none());
    lib.kv_set("theme", "dark").expect("set");
    assert_eq!(lib.kv_get("theme").expect("get").as_deref(), Some("dark"));
}

#[test]
fn ids_are_reusable_after_delete() {
    let (_dir, mut lib) = temp_library();
    let mut t = track(Path::new("C:/Music/d.flac"), "D", "A", "B", 1000);
    let id = lib.upsert_track(&mut t).expect("insert");
    assert!(lib.delete_track(id).expect("delete"));
    assert!(lib.get_track(id).expect("get").is_none());
    assert_eq!(lib.count_tracks().expect("count"), 0);
    let _ = TrackId::NONE;
}
/// M3 gate: 5000 files must index in well under three minutes.
/// Run manually with `cargo test -p mm-library --test library_it -- --ignored --nocapture`.
#[test]
#[ignore = "slow performance gate; run explicitly"]
fn scans_five_thousand_files_within_gate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let mut lib = Library::open(&paths).expect("open");
    let music = dir.path().join("bulk");
    std::fs::create_dir_all(&music).expect("mkdir");
    for index in 0..5000 {
        write_wav(&music.join(format!("t{index}.wav")), 1);
    }
    let settings = LibrarySettings {
        roots: vec![music.clone()],
        min_duration_secs: 0,
        ..LibrarySettings::default()
    };
    lib.set_settings(settings);
    let started = std::time::Instant::now();
    let report = lib.scan(&[music], &|_| {}).expect("scan");
    let elapsed = started.elapsed();
    println!("indexed {} files in {:?}", report.indexed, elapsed);
    assert_eq!(report.seen, 5000);
    assert_eq!(report.indexed, 5000);
    assert!(
        elapsed.as_secs() < 180,
        "M3 gate is 3 minutes, took {elapsed:?}"
    );
}

#[cfg(unix)]
#[test]
fn unreadable_subtree_is_preserved_while_confirmed_deletions_are_pruned() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, mut lib) = temp_library();
    let root = dir.path().join("music");
    let album = root.join("album");
    std::fs::create_dir_all(&album).unwrap();
    let kept = album.join("kept.wav");
    let removed = root.join("gone.wav");
    write_wav(&kept, 6);
    write_wav(&removed, 6);
    let roots = std::slice::from_ref(&root);
    lib.scan(roots, &|_| {}).unwrap();
    let id = lib.track_by_path(&kept).unwrap().unwrap().id;
    let playlist = lib.create_playlist("test").unwrap();
    lib.add_to_playlist(playlist.id, &[id]).unwrap();
    lib.set_favorite(id, true).unwrap();
    lib.record_play(id, 10).unwrap();
    std::fs::remove_file(&removed).unwrap();
    let mut settings = lib.settings().clone();
    settings.prune_missing = false;
    lib.set_settings(settings.clone());
    assert_eq!(lib.scan(roots, &|_| {}).unwrap().removed, 0);
    settings.prune_missing = true;
    lib.set_settings(settings);

    let perms = album.metadata().unwrap().permissions();
    std::fs::set_permissions(&album, std::fs::Permissions::from_mode(0o000)).unwrap();
    let denied = kept.try_exists().is_err();
    let report = lib.scan(roots, &|_| {});
    let manual = lib.prune_missing(roots);
    let watched = lib.apply_changes(&mm_library::watcher::ChangeSet::from_events([
        mm_library::watcher::WatchEvent::Removed(kept.clone()),
    ]));
    std::fs::set_permissions(&album, perms).unwrap();
    let report = report.unwrap();
    let watched = watched.unwrap();
    assert_eq!(watched.removed, 0);
    if denied {
        assert!(!watched.errors.is_empty());
        assert!(!report.errors.is_empty());
        assert!(
            report
                .details
                .examples
                .iter()
                .any(|item| { item.kind == ScanIssueKind::AccessError && item.path == album })
        );
    }
    assert_eq!(report.removed, 1);
    assert_eq!(manual.unwrap().removed, 0);
    lib.scan(roots, &|_| {}).unwrap();
    assert_eq!(lib.track_by_path(&kept).unwrap().unwrap().id, id);
    assert!(lib.is_favorite(id).unwrap());
    assert_eq!(lib.playlist_tracks(playlist.id).unwrap()[0].id, id);
    assert_eq!(lib.history(5).unwrap()[0].id, id);
}
