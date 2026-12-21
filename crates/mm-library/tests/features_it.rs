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
fn watched_hidden_files_are_ignored_like_a_scan_and_removed_dirs_drop_their_rows() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    let nested = music.join("album");
    std::fs::create_dir_all(&nested).expect("mkdir");
    lib.set_settings(settings_for(&music));

    // A dot-file dropped into a watched root is not indexed while
    // ignore_hidden is on (a scan skips it too).
    let mut changes = mm_library::ChangeSet::new();
    let hidden = music.join(".secret.wav");
    write_wav(&hidden, 2);
    changes.push(mm_library::WatchEvent::Added(hidden.clone()));
    let report = lib.apply_changes(&changes).expect("apply hidden");
    assert_eq!(report.indexed, 0, "hidden file must be skipped");
    assert_eq!(lib.count_tracks().expect("count"), 0);

    // Turning ignore_hidden off lets it in.
    let mut settings = settings_for(&music);
    settings.ignore_hidden = false;
    lib.set_settings(settings);
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Added(hidden.clone()));
    let report = lib.apply_changes(&changes).expect("apply visible");
    assert_eq!(report.indexed, 1);
    std::fs::remove_file(&hidden).expect("cleanup");

    // A visible track inside a sub-folder, then the whole folder disappears
    // (rename/move/delete): the watcher reports only the directory path.
    let nested_file = nested.join("song.wav");
    write_wav(&nested_file, 2);
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Added(nested_file.clone()));
    let report = lib.apply_changes(&changes).expect("apply nested");
    assert_eq!(report.indexed, 1);
    assert_eq!(lib.count_tracks().expect("count"), 2);

    std::fs::remove_dir_all(&nested).expect("remove folder");
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Changed(nested.clone()));
    let report = lib.apply_changes(&changes).expect("apply dir removal");
    assert_eq!(report.removed, 1, "the folder's rows must go away");
    assert_eq!(lib.count_tracks().expect("count"), 1);
}

#[test]
fn artist_browse_counts_and_lists_album_artist_tracks() {
    let (_dir, mut lib) = temp_library();
    // Main artist differs from album artist (a feat. credit / compilation).
    let mut t = track(
        Path::new("C:/Music/feat.flac"),
        "Feat",
        "周杰伦 feat. 方文山",
        "叶惠美",
    );
    t.album_artist = "周杰伦".to_string();
    lib.upsert_track(&mut t).expect("insert");

    let artists = lib.artists().expect("artists");
    let jay = artists
        .iter()
        .find(|a| a.name == "周杰伦")
        .expect("album artist row");
    assert_eq!(jay.track_count, 1, "album artist must count its tracks");
    let listed = lib.artist_tracks(jay.id).expect("artist tracks");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, "Feat");
}

#[test]
fn album_browse_groups_by_album_artist_credit() {
    let (_dir, mut lib) = temp_library();
    let mut a = track(Path::new("C:/Music/mix1.flac"), "A", "群星", "Mix");
    a.album_artist = "Various Artists".to_string();
    let mut b = track(Path::new("C:/Music/mix2.flac"), "B", "Artist B", "Mix");
    b.album_artist = "Various Artists".to_string();
    let mut feat = track(
        Path::new("C:/Music/feat2.flac"),
        "Feat",
        "周杰伦 feat. 方文山",
        "叶惠美",
    );
    feat.album_artist = "周杰伦".to_string();
    for t in [&mut a, &mut b, &mut feat] {
        lib.upsert_track(t).expect("insert");
    }

    let albums = lib.albums().expect("albums");
    assert_eq!(
        albums.len(),
        2,
        "one row per album artist credit, not per track artist: {albums:?}"
    );
    let mix = albums
        .iter()
        .find(|album| album.name == "Mix")
        .expect("Mix");
    assert_eq!(mix.artist, "Various Artists");
    assert_eq!(
        mix.track_count, 2,
        "both compilation tracks count for the album"
    );
    assert_eq!(lib.album_tracks(mix.id).expect("mix tracks").len(), 2);
    let jay = albums
        .iter()
        .find(|album| album.name == "叶惠美")
        .expect("叶惠美");
    assert_eq!(jay.artist, "周杰伦");
    assert_eq!(jay.track_count, 1);
}

#[test]
fn rescanning_replaces_and_clears_cover_art() {
    let (_dir, mut lib) = temp_library();
    let mut t = track(
        Path::new("C:/Music/album/song.flac"),
        "Song",
        "Artist",
        "Album",
    );
    t.cover = Some(PathBuf::from("covers/old.jpg"));
    lib.upsert_track(&mut t).expect("insert");
    assert_eq!(
        lib.track_by_path(Path::new("C:/Music/album/song.flac"))
            .expect("track")
            .and_then(|t| t.cover),
        Some(PathBuf::from("covers/old.jpg"))
    );
    assert_eq!(
        lib.albums().expect("albums")[0].cover,
        Some(PathBuf::from("covers/old.jpg"))
    );

    t.cover = Some(PathBuf::from("covers/new.jpg"));
    lib.upsert_track(&mut t).expect("update");
    assert_eq!(
        lib.albums().expect("albums")[0].cover,
        Some(PathBuf::from("covers/new.jpg")),
        "new art replaces the album cover"
    );

    t.cover = None;
    lib.upsert_track(&mut t).expect("clear");
    let stored = lib
        .track_by_path(Path::new("C:/Music/album/song.flac"))
        .expect("track")
        .expect("row");
    assert!(
        stored.cover.is_none(),
        "removed art must not linger on the track"
    );
    assert!(
        lib.albums().expect("albums")[0].cover.is_none(),
        "removed art must not linger on the album"
    );
}

#[test]
fn reordering_a_partial_list_keeps_the_unlisted_tracks_after_it() {
    let (_dir, mut lib) = temp_library();
    let playlist = lib.create_playlist("列表").expect("playlist");
    let mut ids = Vec::new();
    for name in ["A", "B", "C", "D"] {
        let mut t = track(
            Path::new(&format!("C:/Music/{name}.flac")),
            name,
            "Artist",
            "Album",
        );
        let id = lib.upsert_track(&mut t).expect("insert");
        lib.add_to_playlist(playlist.id, &[id]).expect("add");
        ids.push(id);
    }
    // Reorder only C and D (listed first), A and B must follow in order.
    lib.reorder_playlist(playlist.id, &[ids[3], ids[2]])
        .expect("reorder");
    let titles: Vec<String> = lib
        .playlist_tracks(playlist.id)
        .expect("tracks")
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, ["D", "C", "A", "B"]);
}

#[test]
fn removing_a_watched_folder_counts_every_track_it_held() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    let folder = music.join("album");
    std::fs::create_dir_all(&folder).expect("mkdir");
    lib.set_settings(settings_for(&music));
    let mut changes = mm_library::ChangeSet::new();
    for name in ["one.wav", "two.wav"] {
        let path = folder.join(name);
        write_wav(&path, 2);
        changes.push(mm_library::WatchEvent::Added(path));
    }
    let report = lib.apply_changes(&changes).expect("apply adds");
    assert_eq!(report.indexed, 2);
    std::fs::remove_dir_all(&folder).expect("remove folder");
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Changed(folder));
    let report = lib.apply_changes(&changes).expect("apply folder removal");
    assert_eq!(
        report.removed, 2,
        "every row of the folder must be reported removed"
    );
    assert_eq!(lib.count_tracks().expect("count"), 0);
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

#[test]
fn renaming_a_watched_folder_reindexes_it_under_the_new_name() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    let old = music.join("album");
    std::fs::create_dir_all(&old).expect("mkdir");
    write_wav(&old.join("song.wav"), 2);
    lib.set_settings(settings_for(&music));
    lib.scan(std::slice::from_ref(&music), &|_| {})
        .expect("scan");
    assert_eq!(lib.count_tracks().expect("count"), 1);

    let mut watcher = Watcher::watch_with(
        std::slice::from_ref(&music),
        None,
        Duration::from_millis(120),
    )
    .expect("watch");
    let renamed = music.join("album 2");
    std::fs::rename(&old, &renamed).expect("rename");

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut tracks = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Some(changes) = watcher.recv_changes(Duration::from_millis(300)) {
            lib.apply_changes(&changes).expect("apply rename events");
        }
        tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
        if tracks.len() == 1
            && tracks[0]
                .path
                .as_ref()
                .and_then(|p| p.parent())
                .is_some_and(|p| p.ends_with("album 2"))
        {
            break;
        }
    }
    watcher.stop();
    assert_eq!(
        tracks.len(),
        1,
        "the old row is replaced, not duplicated: {tracks:?}"
    );
    let path = tracks[0].path.as_ref().expect("path");
    assert!(
        path.parent().is_some_and(|p| p.ends_with("album 2")),
        "the renamed file is indexed under the new folder: {}",
        path.display()
    );
}

#[test]
fn delete_and_recreate_in_one_batch_keeps_the_track_indexed() {
    let (dir, mut lib) = temp_library();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("mkdir");
    lib.set_settings(settings_for(&music));
    let file = music.join("song.wav");
    write_wav(&file, 2);
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Added(file.clone()));
    lib.apply_changes(&changes).expect("index");
    assert_eq!(lib.count_tracks().expect("count"), 1);

    // An editor replacing the file emits Remove then Create in one window.
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Removed(file.clone()));
    changes.push(mm_library::WatchEvent::Added(file.clone()));
    assert_eq!(changes.removed().count(), 0, "the later create wins");
    let report = lib.apply_changes(&changes).expect("apply replace");
    assert_eq!(report.removed, 0);
    assert_eq!(report.indexed, 1);
    assert_eq!(lib.count_tracks().expect("count"), 1);

    // Even a batch that only says Removed must not drop a file that exists.
    let mut changes = mm_library::ChangeSet::new();
    changes.push(mm_library::WatchEvent::Removed(file));
    let report = lib.apply_changes(&changes).expect("apply stale removal");
    assert_eq!(report.removed, 0);
    assert_eq!(report.indexed, 1);
    assert_eq!(lib.count_tracks().expect("count"), 1);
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
fn single_cjk_prefixes_do_not_hide_other_matches() {
    let (_dir, mut lib) = temp_library();
    for (file, title, artist, album) in [
        ("a.flac", "伦巴舞曲", "群星", "合辑"),
        ("b.flac", "晴天", "周杰伦", "叶惠美"),
    ] {
        let mut t = track(
            &PathBuf::from(format!("C:/Music/{file}")),
            title,
            artist,
            album,
        );
        lib.upsert_track(&mut t).expect("insert");
    }
    let hits = lib.search("伦", 10).expect("single char");
    let titles: Vec<&str> = hits.iter().map(|t| t.title.as_str()).collect();
    assert!(titles.contains(&"伦巴舞曲"), "{titles:?}");
    assert!(
        titles.contains(&"晴天"),
        "single-char search must not stop at FTS prefix hits: {titles:?}"
    );
}

#[test]
fn mixed_cjk_and_latin_terms_are_all_required_substrings() {
    let (_dir, mut lib) = temp_library();
    for (file, title, artist, album) in [
        ("1.flac", "晴天", "Jay 周杰伦", "Day"),
        ("2.flac", "Lemon", "米津玄師", "STRAY SHEEP"),
    ] {
        let mut t = track(
            &PathBuf::from(format!("C:/Music/{file}")),
            title,
            artist,
            album,
        );
        lib.upsert_track(&mut t).expect("insert");
    }
    // A single CJK character plus an ASCII term must both match the track.
    let hits = lib.search("jay 天", 10).expect("mixed single");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].title, "晴天");
    // Several ASCII terms are independent required substrings, not one phrase.
    let hits = lib.search("jay day 晴天", 10).expect("multi term");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].title, "晴天");
    assert!(lib.search("jay 不存在", 10).expect("none").is_empty());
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
