//! Integration tests for CUE virtual tracks (v0.3.0 M3-06).

use std::path::Path;

use mm_core::{AppPaths, LibrarySettings};
use mm_library::Library;
use mm_library::scanner;

fn write_wav(path: &Path, seconds: u32) {
    let rate: u32 = 44_100;
    let frames = rate * seconds;
    let data_len = frames * 2;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&rate.to_le_bytes());
    bytes.extend_from_slice(&(rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    std::fs::write(path, bytes).expect("write wav");
}

const CUE: &str = "PERFORMER \"Test Artist\"
TITLE \"Test Album\"
REM GENRE \"Pop\"
REM DATE \"2003\"
FILE \"image.wav\" WAVE
  TRACK 01 AUDIO
    TITLE \"First\"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE \"Second\"
    PERFORMER \"Guest\"
    INDEX 01 00:01:00
  TRACK 03 AUDIO
    TITLE \"Third\"
    INDEX 01 00:02:00
";

fn open_library(dir: &Path) -> Library {
    let paths = AppPaths::at(dir);
    paths.ensure().expect("paths");
    Library::open_in_memory(paths).expect("library")
}

fn settings_for(music: &Path) -> LibrarySettings {
    LibrarySettings {
        roots: vec![music.to_path_buf()],
        min_duration_secs: 0,
        ..LibrarySettings::default()
    }
}

#[test]
fn cue_sheet_indexes_virtual_tracks_and_hides_the_image_as_a_single() {
    let dir = tempfile::tempdir().expect("tempdir");
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("music");
    let image = music.join("image.wav");
    write_wav(&image, 3);
    let cue = music.join("album.cue");
    std::fs::write(&cue, CUE).expect("cue");

    let mut lib = open_library(&dir.path().join("data"));
    let settings = settings_for(&music);
    let report =
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!((report.seen, report.details.cue_images), (1, 1));
    assert_eq!((report.added, report.updated, report.removed), (3, 0, 0));

    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    assert_eq!(
        tracks.len(),
        3,
        "one row per CUE track, image not duplicated"
    );
    assert!(
        tracks
            .iter()
            .all(|t| t.path.as_deref() != Some(image.as_path())),
        "the image must not be listed as a standalone track"
    );
    for track in &tracks {
        assert!(track.is_virtual(), "{track:?}");
        assert_eq!(track.album, "Test Album");
        assert_eq!(track.album_artist, "Test Artist");
        assert_eq!(track.playback_path(), Some(image.as_path()));
        assert_eq!(track.cue_path.as_deref(), Some(cue.as_path()));
        assert_eq!(track.year, Some(2003));
        assert_eq!(track.genre.as_deref(), Some("Pop"));
        assert_eq!(track.format.as_deref(), Some("wav"));
        assert!(
            (990..=1010).contains(&track.duration_ms),
            "each track is about 1 s, got {}",
            track.duration_ms
        );
    }
    let mut by_no: Vec<_> = tracks
        .iter()
        .map(|t| t.track_no.expect("track_no"))
        .collect();
    by_no.sort();
    assert_eq!(by_no, vec![1, 2, 3]);
    let first = tracks.iter().find(|t| t.track_no == Some(1)).unwrap();
    let second = tracks.iter().find(|t| t.track_no == Some(2)).unwrap();
    let third = tracks.iter().find(|t| t.track_no == Some(3)).unwrap();
    assert_eq!(first.title, "First");
    assert_eq!(first.artist, "Test Artist");
    assert_eq!(first.segment_start_ms, 0);
    assert_eq!(first.segment_end_ms, Some(1000));
    assert_eq!(second.title, "Second");
    assert_eq!(second.artist, "Guest");
    assert_eq!(second.segment_start_ms, 1000);
    assert_eq!(second.segment_end_ms, Some(2000));
    assert_eq!(third.title, "Third");
    assert_eq!(third.artist, "Test Artist");
    assert_eq!(third.segment_start_ms, 2000);
    assert_eq!(third.segment_end_ms, None);

    // Rescanning the unchanged folder must update in place, not duplicate rows
    // or change the track ids playlists/history point at.
    let before: Vec<i64> = tracks.iter().map(|t| t.id.0).collect();
    let report =
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("rescan");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!((report.added, report.updated, report.removed), (0, 3, 0));
    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    assert_eq!(tracks.len(), 3);
    let mut after: Vec<i64> = tracks.iter().map(|t| t.id.0).collect();
    after.sort();
    let mut before_sorted = before;
    before_sorted.sort();
    assert_eq!(before_sorted, after, "virtual track rows keep their ids");

    // Removing the sheet (and pruning) turns the image back into a normal track.
    std::fs::remove_file(&cue).expect("remove cue");
    let report = scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {})
        .expect("scan after remove");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!((report.added, report.updated, report.removed), (1, 0, 3));
    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    assert_eq!(tracks.len(), 1);
    assert!(!tracks[0].is_virtual());
    assert_eq!(tracks[0].path.as_deref(), Some(image.as_path()));
}

#[test]
fn watched_cue_or_image_changes_reindex_the_sheet_without_creating_a_single() {
    let dir = tempfile::tempdir().expect("tempdir");
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("music");
    let image = music.join("image.wav");
    write_wav(&image, 3);
    let cue = music.join("album.cue");
    std::fs::write(&cue, CUE).expect("cue");
    let mut lib = open_library(&dir.path().join("data"));
    let settings = settings_for(&music);
    scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
    let ids: Vec<i64> = lib
        .tracks(&mm_library::TrackQuery::new())
        .expect("tracks")
        .iter()
        .map(|t| t.id.0)
        .collect();

    assert!(lib.ingest_path(&image).expect("ingest image").is_some());
    assert!(lib.ingest_path(&cue).expect("ingest cue").is_some());
    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    assert_eq!(tracks.len(), 3);
    let mut new_ids: Vec<i64> = tracks.iter().map(|t| t.id.0).collect();
    new_ids.sort();
    let mut sorted_ids = ids;
    sorted_ids.sort();
    assert_eq!(sorted_ids, new_ids);
}

#[test]
fn legacy_encoded_cue_scans_with_warning_and_decoded_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("music");
    write_wav(&music.join("image.wav"), 1);
    let mut cue_bytes = b"PERFORMER \"".to_vec();
    cue_bytes.extend_from_slice(&[0xD6, 0xDC, 0xBD, 0xDC, 0xC2, 0xD7]); // 周杰伦
    cue_bytes.extend_from_slice(b"\"\nTITLE \"");
    cue_bytes.extend_from_slice(&[0xC7, 0xE7, 0xCC, 0xEC]); // 晴天
    cue_bytes.extend_from_slice(b"\"\nFILE \"image.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"");
    cue_bytes.extend_from_slice(&[0xC7, 0xE7, 0xCC, 0xEC]);
    cue_bytes.extend_from_slice(b"\"\n    INDEX 01 00:00:00\n");
    std::fs::write(music.join("legacy.cue"), cue_bytes).expect("cue");

    let mut lib = open_library(&dir.path().join("data"));
    let settings = settings_for(&music);
    let report =
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(
        report.warnings[0].message.contains("GB18030"),
        "{}",
        report.warnings[0].message
    );
    assert!(report.summary().contains("警告 1"), "{}", report.summary());
    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].title, "晴天");
    assert_eq!(tracks[0].album, "晴天");
    assert_eq!(tracks[0].artist, "周杰伦");
}

#[test]
fn cue_with_an_unsupported_image_format_is_rejected_with_a_reason() {
    let dir = tempfile::tempdir().expect("tempdir");
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("music");
    std::fs::write(music.join("image.ape"), b"not really ape").expect("ape");
    let cue = music.join("album.cue");
    std::fs::write(&cue, CUE.replace("image.wav", "image.ape")).expect("cue");
    let mut lib = open_library(&dir.path().join("data"));
    let settings = settings_for(&music);
    let report =
        scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
    assert!(
        report
            .errors
            .iter()
            .any(|err| err.message.contains("不支持解码")),
        "an unsupported image must be reported: {:?}",
        report.errors
    );
    assert_eq!(report.details.unsupported_files, 1);
    assert_eq!(report.errors.len(), 1);
    assert_eq!(
        lib.tracks(&mm_library::TrackQuery::new())
            .expect("tracks")
            .len(),
        0
    );
}

#[test]
fn invalid_sheet_or_unreadable_replacement_keeps_cue_tracks_until_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    let image = music.join("image.wav");
    let cue = music.join("album.cue");
    write_wav(&image, 3);
    std::fs::write(&cue, CUE).unwrap();
    let mut lib = open_library(&dir.path().join("data"));
    lib.set_settings(settings_for(&music));
    lib.scan(&[], &|_| {}).unwrap();
    let original = lib.tracks(&mm_library::TrackQuery::new()).unwrap()[0].id;
    lib.set_favorite(original, true).unwrap();

    std::fs::write(&cue, "FILE \"image.wav\" WAVE\n TRACK 01 AUDIO\n").unwrap();
    let broken = lib.scan(&[], &|_| {}).unwrap();
    assert_eq!(broken.details.cue_parse_errors, 1);
    assert_eq!((broken.added, broken.removed), (0, 0));
    assert_eq!(lib.count_tracks().unwrap(), 3);

    std::fs::write(&cue, CUE.replace("image.wav", "wrong.wav")).unwrap();
    let missing = lib.scan(&[], &|_| {}).unwrap();
    assert_eq!(missing.details.access_errors, 1);
    assert_eq!((missing.added, missing.removed), (0, 0));
    assert!(lib.is_favorite(original).unwrap());
    assert!(lib.ingest_path(&cue).is_err());
    assert!(lib.is_favorite(original).unwrap());

    std::fs::write(&cue, CUE).unwrap();
    let restored = lib.scan(&[], &|_| {}).unwrap();
    assert_eq!(
        (restored.added, restored.updated, restored.removed),
        (0, 3, 0)
    );
    assert!(lib.is_favorite(original).unwrap());
}

#[test]
fn prune_only_confirms_missing_images_under_walked_roots() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    let sheets = music.join("sheets");
    std::fs::create_dir_all(&sheets).unwrap();
    let image = music.join("image.wav");
    let cue = sheets.join("album.cue");
    write_wav(&image, 3);
    std::fs::write(&cue, CUE.replace("image.wav", "../image.wav")).unwrap();
    let mut lib = open_library(&dir.path().join("data"));
    lib.set_settings(settings_for(&music));
    lib.scan(&[], &|_| {}).unwrap();
    std::fs::remove_file(&image).unwrap();
    assert_eq!(lib.scan(&[sheets], &|_| {}).unwrap().removed, 0);
    assert_eq!(lib.count_tracks().unwrap(), 3);
    std::fs::write(&cue, "broken").unwrap();
    assert_eq!(lib.scan(&[], &|_| {}).unwrap().removed, 0);
    std::fs::write(&cue, CUE.replace("image.wav", "../image.wav")).unwrap();
    assert_eq!(lib.scan(&[], &|_| {}).unwrap().removed, 3);
    assert_eq!(lib.count_tracks().unwrap(), 0);
}

#[test]
fn cue_pregap_and_index00_set_segment_boundaries_and_persist_pregap_ms() {
    let dir = tempfile::tempdir().expect("tempdir");
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).expect("music");
    write_wav(&music.join("image.wav"), 4);
    let cue = music.join("album.cue");
    std::fs::write(
        &cue,
        "FILE \"image.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"One\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Two\"\n    INDEX 00 00:00:73\n    INDEX 01 00:01:00\n  TRACK 03 AUDIO\n    TITLE \"Three\"\n    PREGAP 00:01:00\n    INDEX 01 00:02:50\n",
    )
    .expect("cue");
    let mut lib = open_library(&dir.path().join("data"));
    let settings = settings_for(&music);
    scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("scan");
    let tracks = lib.tracks(&mm_library::TrackQuery::new()).expect("tracks");
    let t1 = tracks.iter().find(|t| t.track_no == Some(1)).unwrap();
    let t2 = tracks.iter().find(|t| t.track_no == Some(2)).unwrap();
    let t3 = tracks.iter().find(|t| t.track_no == Some(3)).unwrap();
    // Track 2 INDEX 00 = 73*13 = 973 ms; effective pregap = max(0, 1000-973) = 27 ms.
    assert_eq!(t1.segment_end_ms, Some(973));
    assert_eq!(t1.segment_pregap_ms, 0);
    assert_eq!(t2.segment_pregap_ms, 27);
    assert_eq!(t2.segment_start_ms, 1_000);
    // Track 3 PREGAP 1000 ms with no INDEX 00: INDEX01 is 00:02:50 = 2666 ms, pregap starts at 1666 ms.
    assert_eq!(t2.segment_end_ms, Some(1_666));
    assert_eq!(t3.segment_pregap_ms, 1_000);
    assert!((680..=705).contains(&t2.duration_ms), "{}", t2.duration_ms);
    assert!(
        (2_320..=2_350).contains(&t3.duration_ms),
        "{}",
        t3.duration_ms
    );

    // Rescan updates unchanged CUE rows without duplicating or losing pregap_ms.
    scanner::scan(&mut lib, std::slice::from_ref(&music), &settings, &|_| {}).expect("rescan");
    let after = lib
        .tracks(&mm_library::TrackQuery::new())
        .expect("tracks after");
    assert_eq!(after.len(), 3);
    assert_eq!(
        after
            .iter()
            .find(|t| t.track_no == Some(3))
            .unwrap()
            .segment_pregap_ms,
        1_000
    );
}

#[test]
fn unreadable_cue_image_keeps_links_and_other_images_still_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let music = dir.path().join("music");
    std::fs::create_dir_all(&music).unwrap();
    let image = music.join("a.wav");
    write_wav(&image, 3);
    write_wav(&music.join("b.wav"), 3);
    let cue = music.join("album.cue");
    let sheet = "FILE \"a.wav\" WAVE\n TRACK 01 AUDIO\n  INDEX 01 00:00:00\n TRACK 02 AUDIO\n  INDEX 01 00:01:00\nFILE \"b.wav\" WAVE\n TRACK 03 AUDIO\n  TITLE \"Third\"\n  INDEX 01 00:00:00\n";
    std::fs::write(&cue, sheet).unwrap();
    let mut lib = open_library(&dir.path().join("data"));
    let mut settings = settings_for(&music);
    settings.prune_missing = false;
    lib.set_settings(settings);
    lib.scan(&[], &|_| {}).unwrap();
    let ids: Vec<_> = lib
        .tracks(&mm_library::TrackQuery::new())
        .unwrap()
        .into_iter()
        .filter(|t| t.audio_path.as_ref() == Some(&image))
        .map(|t| t.id)
        .collect();
    assert_eq!(ids.len(), 2);
    let playlist = lib.create_playlist("cue").unwrap();
    lib.add_to_playlist(playlist.id, &ids).unwrap();
    for id in &ids {
        lib.set_favorite(*id, true).unwrap();
        lib.record_play(*id, 100).unwrap();
    }
    let check = |lib: &Library| {
        assert_eq!(
            lib.playlist_tracks(playlist.id)
                .unwrap()
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(lib.favorites().unwrap().len(), 2);
        assert_eq!(lib.history(10).unwrap().len(), 2);
    };
    std::fs::write(&image, b"unreadable audio").unwrap();
    std::fs::write(&cue, sheet.replace("Third", "Updated")).unwrap();
    assert!(!lib.scan(&[], &|_| {}).unwrap().errors.is_empty());
    check(&lib);
    assert_eq!(lib.search("Updated", 5).unwrap().len(), 1);
    let changes = mm_library::watcher::ChangeSet::from_events([
        mm_library::watcher::WatchEvent::Changed(cue.clone()),
        mm_library::watcher::WatchEvent::Changed(image.clone()),
    ]);
    let watched = lib.apply_changes(&changes).unwrap();
    assert!(!watched.errors.is_empty());
    assert_eq!(watched.removed, 0);
    check(&lib);
    std::fs::remove_file(&image).unwrap();
    assert!(!lib.scan(&[], &|_| {}).unwrap().errors.is_empty());
    check(&lib);
    write_wav(&image, 3);
    lib.ingest_path(&image).unwrap();
    check(&lib);
    std::fs::write(
        &cue,
        sheet.replace(" TRACK 02 AUDIO\n  INDEX 01 00:01:00\n", ""),
    )
    .unwrap();
    lib.ingest_path(&cue).unwrap();
    assert_eq!(lib.playlist_tracks(playlist.id).unwrap().len(), 1);
}
