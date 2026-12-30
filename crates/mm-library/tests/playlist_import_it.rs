//! Integration tests for M3U / M3U8 / PLS playlist import (mm-library).
//!
//! Every test runs against a throwaway library inside a temp directory; the
//! audio files are hand-written PCM WAVs so nothing depends on the network or
//! on binary fixtures.

use std::path::{Path, PathBuf};

use mm_core::{AppPaths, LibrarySettings, Track};
use mm_library::Library;

/// Open a library rooted at a fresh temp directory.
fn temp_library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path().join("app"));
    paths.ensure().expect("paths");
    let lib = Library::open(&paths).expect("open library");
    (dir, lib)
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
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, bytes).expect("write wav");
}

fn settings_with_root(root: &Path, min_duration_secs: u32) -> LibrarySettings {
    LibrarySettings {
        roots: vec![root.to_path_buf()],
        min_duration_secs,
        ..LibrarySettings::default()
    }
}

#[test]
fn imports_m3u_with_relative_absolute_duplicates_and_missing() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    let music = root.join("music");
    let lists = root.join("lists");
    std::fs::create_dir_all(&lists).expect("mkdir lists");
    let a = music.join("a.wav");
    let b = music.join("sub").join("b.wav");
    let c = music.join("c.wav");
    write_wav(&a, 1);
    write_wav(&b, 1);
    write_wav(&c, 1);
    std::fs::write(music.join("readme.txt"), b"not audio").expect("readme");
    lib.set_settings(settings_with_root(root, 0));

    let list = lists.join("mix.m3u");
    let content = format!(
        "#EXTM3U\n# comment\n#EXTINF:60,Artist - A\n..\\music\\a.wav\n../music/sub/b.wav\n{}\n../music/a.wav\n../music/missing.wav\n../music\n../music/readme.txt\nhttp://example.com/x.mp3\n",
        c.display()
    );
    std::fs::write(&list, content).expect("write m3u");

    let report = lib.import_playlist_file(&list).expect("import");
    assert_eq!(report.playlist.name, "mix");
    assert_eq!(report.playlist.track_count, 3);
    assert_eq!(report.total_entries, 8);
    assert_eq!(report.added, 3);
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.missing.len(), 4);
    assert_eq!(
        report.added + report.duplicates + report.missing.len(),
        report.total_entries
    );
    assert_eq!(report.missing_details.len(), report.missing.len());
    assert!(
        report
            .missing
            .iter()
            .any(|item| item.ends_with("missing.wav"))
    );
    assert!(
        report
            .missing
            .iter()
            .any(|item| item.contains("example.com/x.mp3"))
    );
    assert!(
        report
            .missing_details
            .iter()
            .any(|item| item.reason.contains("文件不存在"))
    );
    assert!(
        report
            .missing_details
            .iter()
            .any(|item| item.reason.contains("不是普通文件"))
    );
    assert!(
        report
            .missing_details
            .iter()
            .any(|item| item.reason.contains("不支持的音频扩展名"))
    );
    assert!(
        report
            .missing_details
            .iter()
            .any(|item| item.reason.contains("网络地址"))
    );

    let tracks = lib
        .playlist_tracks(report.playlist.id)
        .expect("playlist tracks");
    let paths: Vec<PathBuf> = tracks
        .iter()
        .map(|track| track.path.clone().expect("local path"))
        .collect();
    assert_eq!(paths, vec![a.clone(), b.clone(), c.clone()]);
    assert_eq!(lib.count_tracks().expect("count"), 3);
    assert_eq!(lib.playlists().expect("playlists").len(), 1);
    let stored = lib.playlist(report.playlist.id).expect("get").expect("row");
    assert_eq!(stored.track_count, 3);
    assert!(report.summary().contains("mix"));
    assert!(report.summary().contains("3 首"));
}

#[test]
fn import_reuses_existing_track_rows_and_keeps_metadata() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    let music = root.join("music");
    let a = music.join("a.wav");
    let b = music.join("b.wav");
    write_wav(&a, 1);
    write_wav(&b, 1);
    lib.set_settings(settings_with_root(root, 0));

    let mut existing = Track::local(a.as_path());
    existing.title = "Custom Title".to_string();
    existing.artist = "Custom Artist".to_string();
    existing.album_artist = "Custom Artist".to_string();
    existing.duration_ms = 1_000;
    let existing_id = lib.upsert_track(&mut existing).expect("upsert");
    lib.set_rating(existing_id, 5).expect("rate");

    let list = music.join("reuse.m3u");
    std::fs::write(&list, "a.wav\nb.wav\na.wav\n").expect("write");

    let report = lib.import_playlist_file(&list).expect("import");
    assert_eq!(report.playlist.name, "reuse");
    assert_eq!(report.total_entries, 3);
    assert_eq!(report.added, 2);
    assert_eq!(report.duplicates, 1);
    assert!(report.missing.is_empty());
    assert_eq!(lib.count_tracks().expect("count"), 2);

    let tracks = lib
        .playlist_tracks(report.playlist.id)
        .expect("playlist tracks");
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].id, existing_id, "existing row is reused");
    assert_eq!(tracks[0].title, "Custom Title", "row is not re-read");
    assert_eq!(tracks[0].rating, 5);
    assert_eq!(tracks[1].path.as_deref(), Some(b.as_path()));
}

#[test]
fn imports_m3u8_bom_crlf_chinese_and_pls_in_numeric_order() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    let music = root.join("音乐");
    let sunny = music.join("周杰伦 - 晴天.wav");
    let qlx = music.join("子目录").join("周杰伦 - 七里香.wav");
    write_wav(&sunny, 1);
    write_wav(&qlx, 1);
    lib.set_settings(settings_with_root(root, 0));

    // UTF-8 BOM + CRLF + Chinese file names, written by hand.
    let m3u8 = music.join("中文歌单.m3u8");
    let body = "#EXTM3U\r\n#EXTINF:269,周杰伦 - 晴天\r\n周杰伦 - 晴天.wav\r\n#EXTINF:299,周杰伦 - 七里香\r\n子目录\\周杰伦 - 七里香.wav\r\n周杰伦 - 晴天.wav\r\n";
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(&m3u8, bytes).expect("write m3u8");

    let report = lib.import_playlist_file(&m3u8).expect("import m3u8");
    assert_eq!(report.playlist.name, "中文歌单");
    assert_eq!(report.total_entries, 3);
    assert_eq!(report.added, 2);
    assert_eq!(report.duplicates, 1);
    assert!(report.missing.is_empty());
    let paths: Vec<PathBuf> = lib
        .playlist_tracks(report.playlist.id)
        .expect("tracks")
        .iter()
        .map(|track| track.path.clone().expect("local path"))
        .collect();
    assert_eq!(paths, vec![sunny.clone(), qlx.clone()]);

    // Out-of-order PLS with Windows-style and forward-slash relative entries.
    let pls_music = root.join("pls_music");
    let first = pls_music.join("first.wav");
    let second = pls_music.join("second.wav");
    let third = pls_music.join("third.wav");
    write_wav(&first, 1);
    write_wav(&second, 1);
    write_wav(&third, 1);
    let lists = root.join("lists");
    std::fs::create_dir_all(&lists).expect("mkdir lists");
    let pls = lists.join("order.pls");
    let pls_body = "[playlist]\nNumberOfEntries=4\nVersion=2\nFile2=..\\pls_music\\second.wav\nTitle2=B\nLength2=100\nFile1=../pls_music/first.wav\nTitle1=A\nLength1=90\nFile3=../pls_music/third.wav\nTitle3=C\nLength3=80\nFile4=../pls_music/first.wav\nTitle4=A again\nLength4=90\n";
    std::fs::write(&pls, pls_body).expect("write pls");

    let report = lib.import_playlist_file(&pls).expect("import pls");
    assert_eq!(report.playlist.name, "order");
    assert_eq!(report.total_entries, 4);
    assert_eq!(report.added, 3);
    assert_eq!(report.duplicates, 1);
    assert!(report.missing.is_empty());
    let paths: Vec<PathBuf> = lib
        .playlist_tracks(report.playlist.id)
        .expect("tracks")
        .iter()
        .map(|track| track.path.clone().expect("local path"))
        .collect();
    assert_eq!(paths, vec![first.clone(), second.clone(), third.clone()]);
    assert_eq!(lib.count_tracks().expect("count"), 5);
    assert_eq!(lib.playlists().expect("playlists").len(), 2);
}

#[test]
fn reimporting_never_overwrites_and_generates_unique_names() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    let wav = root.join("only.wav");
    write_wav(&wav, 1);
    lib.set_settings(settings_with_root(root, 0));
    let list = root.join("mix.m3u");
    std::fs::write(&list, "only.wav\n").expect("write");

    let first = lib.import_playlist_file(&list).expect("first");
    let second = lib.import_playlist_file(&list).expect("second");
    let third = lib.import_playlist_file(&list).expect("third");
    assert_eq!(first.playlist.name, "mix");
    assert_eq!(second.playlist.name, "mix (2)");
    assert_eq!(third.playlist.name, "mix (3)");
    assert_ne!(first.playlist.id, second.playlist.id);
    assert_eq!(lib.playlists().expect("playlists").len(), 3);
    assert_eq!(lib.count_tracks().expect("count"), 1, "row is reused");
    for report in [&first, &second, &third] {
        assert_eq!(report.added, 1);
        assert_eq!(report.playlist.track_count, 1);
        assert_eq!(
            lib.playlist_tracks(report.playlist.id)
                .expect("tracks")
                .len(),
            1
        );
    }
    let original = lib
        .playlist_by_name("mix")
        .expect("by name")
        .expect("exists");
    assert_eq!(original.id, first.playlist.id);
    assert_eq!(original.track_count, 1);
}

#[test]
fn empty_or_unimportable_playlists_return_errors_and_leave_no_playlist() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    let music = root.join("music");
    std::fs::create_dir_all(&music).expect("mkdir");
    lib.set_settings(settings_with_root(root, 0));

    // Empty file.
    let empty = root.join("empty.m3u");
    std::fs::write(&empty, "").expect("write");
    let err = lib
        .import_playlist_file(&empty)
        .expect_err("empty must fail");
    assert!(err.to_string().contains("播放列表为空"), "{err}");
    assert!(lib.playlists().expect("playlists").is_empty());
    assert_eq!(lib.count_tracks().expect("count"), 0);

    // Only missing entries.
    let missing = root.join("missing.m3u");
    std::fs::write(&missing, "nope.wav\nstill-nope.flac\n").expect("write");
    let err = lib
        .import_playlist_file(&missing)
        .expect_err("missing must fail");
    assert!(err.to_string().contains("未找到可导入的曲目"), "{err}");
    assert!(lib.playlists().expect("playlists").is_empty());

    // Existing but corrupted audio file: rolled back without a playlist row.
    let broken = music.join("broken.wav");
    std::fs::write(&broken, b"definitely not a wav").expect("write broken");
    let list = music.join("broken.m3u");
    std::fs::write(&list, "broken.wav\n").expect("write list");
    let err = lib
        .import_playlist_file(&list)
        .expect_err("broken must fail");
    assert!(err.to_string().contains("未找到可导入的曲目"), "{err}");
    assert!(lib.playlists().expect("playlists").is_empty());
    assert_eq!(
        lib.count_tracks().expect("count"),
        0,
        "failed import rolls back"
    );

    // Unsupported extension.
    let txt = root.join("list.txt");
    std::fs::write(&txt, "music/anything.wav\n").expect("write");
    let err = lib.import_playlist_file(&txt).expect_err("txt unsupported");
    assert!(err.to_string().contains("不支持的播放列表格式"), "{err}");

    // Duration filter turns a valid file into a missing entry.
    let short = music.join("short.wav");
    write_wav(&short, 1);
    let short_list = music.join("short.m3u");
    std::fs::write(&short_list, "short.wav\n").expect("write");
    lib.set_settings(settings_with_root(root, 10));
    let err = lib
        .import_playlist_file(&short_list)
        .expect_err("too short must fail");
    assert!(err.to_string().contains("未找到可导入的曲目"), "{err}");
    assert!(lib.playlists().expect("playlists").is_empty());
    assert_eq!(lib.count_tracks().expect("count"), 0);

    // With the threshold lowered the same list imports fine.
    lib.set_settings(settings_with_root(root, 0));
    let report = lib.import_playlist_file(&short_list).expect("import short");
    assert_eq!(report.added, 1);
    assert_eq!(lib.playlists().expect("playlists").len(), 1);
}

#[test]
fn parse_errors_are_chinese_and_missing_extension_is_rejected() {
    let (dir, mut lib) = temp_library();
    let root = dir.path();
    lib.set_settings(settings_with_root(root, 0));

    let no_ext = root.join("playlist");
    std::fs::write(&no_ext, "a.wav\n").expect("write");
    let err = lib
        .import_playlist_file(&no_ext)
        .expect_err("no extension must fail");
    assert!(err.to_string().contains("不支持的播放列表格式"), "{err}");

    let absent = root.join("gone.m3u");
    let err = lib
        .import_playlist_file(&absent)
        .expect_err("absent must fail");
    assert!(err.to_string().contains("无法读取播放列表文件"), "{err}");
    assert!(lib.playlists().expect("playlists").is_empty());
}

#[test]
fn relative_scan_watch_and_playlist_roundtrip_share_the_absolute_key() {
    let (dir, mut lib) = temp_library();
    // Keep the process working directory unchanged for parallel tests.
    let cwd = std::env::current_dir().unwrap();
    let media = tempfile::tempdir_in(&cwd).unwrap();
    let root = media.path().strip_prefix(&cwd).unwrap();
    let song = root.join("album/demo.wav");
    write_wav(&song, 6);
    lib.scan(&[root.to_owned()], &|_| {}).unwrap();
    let absolute = cwd.join(&song);
    let original = lib.track_by_path(&absolute).unwrap().unwrap().id;
    let playlist = lib.create_playlist("saved").unwrap();
    lib.add_to_playlist(playlist.id, &[original]).unwrap();
    lib.set_favorite(original, true).unwrap();
    lib.record_play(original, 100).unwrap();
    lib.scan(&[media.path().to_owned(), root.join("album/..")], &|_| {})
        .unwrap();
    assert_eq!(lib.ingest_path(&song).unwrap(), Some(original));
    for (ext, relative) in [("m3u8", true), ("pls", true), ("pls", false)] {
        let file = dir.path().join(format!("lists/roundtrip-{relative}.{ext}"));
        lib.export_playlist_file(playlist.id, &file, relative)
            .unwrap();
        let imported = lib.import_playlist_file(&file).unwrap();
        assert_eq!(
            lib.playlist_tracks(imported.playlist.id).unwrap()[0].id,
            original
        );
    }
    assert_eq!(lib.count_tracks().unwrap(), 1);
    assert!(lib.is_favorite(original).unwrap());
    assert_eq!(lib.history(1).unwrap()[0].id, original);
}

#[test]
fn verified_relative_rescan_preserves_links_and_leaves_ambiguous_paths_alone() {
    let (_dir, mut lib) = temp_library();
    let cwd = std::env::current_dir().unwrap();
    let media = tempfile::tempdir_in(&cwd).unwrap();
    let root = media.path().strip_prefix(&cwd).unwrap();
    let mut ids = Vec::new();
    for file in ["first.wav", "duplicate.wav", "changed.wav"] {
        let song = root.join(file);
        write_wav(&song, 6);
        // Simulate the pre-upgrade scanner's raw key and stored stat.
        ids.push(lib.upsert_track(&mut Track::local(song)).unwrap());
    }
    let abs_id = lib
        .upsert_track(&mut Track::local(media.path().join("duplicate.wav")))
        .unwrap();
    let playlist = lib.create_playlist("legacy").unwrap();
    lib.add_to_playlist(playlist.id, &ids).unwrap();
    lib.set_favorite(ids[1], true).unwrap();
    lib.set_rating(ids[1], 4).unwrap();
    lib.record_play(ids[1], 100).unwrap();
    lib.record_play(abs_id, 200).unwrap();
    write_wav(&root.join("changed.wav"), 8);
    lib.scan(&[root.to_owned()], &|_| {}).unwrap();
    assert_eq!(
        lib.track_by_path(&media.path().join("first.wav"))
            .unwrap()
            .unwrap()
            .id,
        ids[0]
    );
    assert_eq!(
        lib.playlist_tracks(playlist.id)
            .unwrap()
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        [ids[0], abs_id, ids[2]]
    );
    assert!(lib.is_favorite(abs_id).unwrap());
    assert_eq!(lib.get_track(abs_id).unwrap().unwrap().rating, 4);
    assert_eq!(lib.history_entries(10).unwrap().len(), 2);
    assert_eq!(
        lib.track_by_path(&root.join("changed.wav"))
            .unwrap()
            .unwrap()
            .id,
        ids[2]
    );
    assert_eq!(lib.count_tracks().unwrap(), 4);
}
