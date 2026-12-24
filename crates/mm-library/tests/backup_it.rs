//! Integration tests for backup schema v2 (M3-09): v1 compatibility, v2
//! round-trip with settings/roots, credential stripping and merge counts.

use std::path::{Path, PathBuf};

use mm_core::{AppPaths, Config, Track, TrackId};
use mm_library::Library;
use mm_library::backup::BACKUP_SCHEMA_VERSION;

fn temp_library() -> (tempfile::TempDir, Library) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    paths.ensure().expect("paths");
    let lib = Library::open(&paths).expect("open library");
    (dir, lib)
}

fn track(path: &Path, title: &str) -> Track {
    let mut track = Track::local(path);
    track.title = title.to_string();
    track.artist = "Artist".to_string();
    track.album_artist = "Artist".to_string();
    track.album = "Album".to_string();
    track.duration_ms = 60_000;
    track.format = Some("flac".to_string());
    track
}

#[test]
fn v1_fixture_parses_and_restores_without_touching_settings_or_roots() {
    let (dir, mut lib) = temp_library();
    let keep0 = dir.path().join("keep0.flac");
    let keep1 = dir.path().join("keep1.flac");
    std::fs::write(&keep0, b"x").expect("touch");
    std::fs::write(&keep1, b"x").expect("touch");
    let id0 = {
        let mut t = track(&keep0, "Keep 0");
        lib.upsert_track(&mut t).expect("insert 0")
    };
    let id1 = {
        let mut t = track(&keep1, "Keep 1");
        lib.upsert_track(&mut t).expect("insert 1")
    };
    let missing = dir.path().join("missing.flac");
    let (p0, p1, pm) = (
        keep0.to_string_lossy().into_owned(),
        keep1.to_string_lossy().into_owned(),
        missing.to_string_lossy().into_owned(),
    );

    // A hand-written schema v1 document with an unknown future field.
    let fixture = serde_json::json!({
        "schemaVersion": 1,
        "appVersion": "0.2.1",
        "createdAt": "2026-11-29T00:00:00Z",
        "futureField": { "nested": [1, 2, 3] },
        "playlists": [{
            "name": "旧歌单",
            "description": "来自 v1",
            "tracks": [
                { "path": p0, "title": "Keep 0", "artist": "Artist" },
                { "path": pm, "title": "Missing", "artist": "Artist" }
            ]
        }],
        "favorites": [
            { "path": p1, "addedAt": 100 },
            { "path": pm, "addedAt": 101 }
        ],
        "history": [
            { "path": p1, "playedAt": 200 },
            { "path": pm, "playedAt": 201 }
        ],
        "ratings": [
            { "path": p0, "rating": 4 },
            { "path": pm, "rating": 5 }
        ]
    });
    let file = dir.path().join("v1-backup.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&fixture).expect("json")).expect("write");

    let doc = lib.preview_backup(&file).expect("v1 parses");
    assert_eq!(doc.schema_version, 1);
    assert!(doc.settings.is_none(), "v1 has no settings");
    assert!(doc.library_roots.is_empty(), "v1 has no roots");

    let outcome = lib.import_backup_with(&file).expect("v1 restores");
    assert!(outcome.settings.is_none());
    assert!(outcome.roots.is_empty());
    let report = outcome.report;
    assert_eq!(report.playlists, 1);
    assert_eq!(report.tracks_linked, 1);
    assert_eq!(
        report.missing, 4,
        "missing playlist track/favorite/history/rating"
    );
    assert_eq!(report.favorites, 1);
    assert_eq!(report.history, 1);
    assert_eq!(report.ratings, 1);

    let playlist = lib
        .playlist_by_name("旧歌单")
        .expect("by name")
        .expect("playlist");
    assert_eq!(lib.playlist_tracks(playlist.id).expect("tracks").len(), 1);
    assert!(lib.is_favorite(id1).expect("favorite"));
    assert_eq!(lib.get_track(id0).expect("get").expect("track").rating, 4);
    assert_eq!(lib.history(10).expect("history").len(), 1);
}

#[test]
fn v2_round_trip_carries_settings_roots_and_user_data() {
    let (dir, mut lib) = temp_library();
    let mut files = Vec::new();
    for index in 0..3 {
        let file = dir.path().join(format!("song{index}.flac"));
        std::fs::write(&file, b"x").expect("touch");
        let mut t = track(&file, &format!("Song {index}"));
        files.push((file, lib.upsert_track(&mut t).expect("insert")));
    }
    let ids: Vec<TrackId> = files.iter().map(|(_, id)| *id).collect();
    let playlist = lib.create_playlist("驾驶").expect("playlist");
    lib.add_to_playlist(playlist.id, &ids[..2]).expect("add");
    lib.set_favorite(ids[0], true).expect("fav");
    lib.set_rating(ids[2], 5).expect("rating");
    lib.record_play(ids[1], 42).expect("play");

    let mut cfg = Config::default();
    cfg.ui.theme = "ocean".into();
    cfg.audio.volume = 0.42;
    cfg.audio.crossfade_ms = 900;
    cfg.playback.speed = 1.25;
    cfg.keys.insert("playPause".into(), "ctrl+p".into());
    cfg.eq_preset = Some("warm".into());
    cfg.lyrics.offset_ms = 250;
    cfg.library.watch = false;
    cfg.library.roots = vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")];
    cfg.provider.cookie = Some("SECRET_COOKIE_X".into());
    cfg.provider.proxy = Some("http://secret-proxy:8080".into());
    cfg.audio.device = Some("SECRET_DEVICE".into());
    cfg.session.queue = vec![777_777];
    cfg.session.screen = Some("SECRET_SCREEN".into());
    cfg.session.windows.insert(
        "secret-window".into(),
        mm_core::WindowLayout {
            x: 1,
            y: 2,
            width: 3,
            height: 4,
        },
    );

    let file = lib.export_backup_with(dir.path(), &cfg).expect("export");
    let text = std::fs::read_to_string(&file).expect("read backup");
    assert!(text.contains("\"schemaVersion\": 2"), "{text}");
    assert!(text.contains("\"libraryRoots\""), "{text}");
    assert!(!text.contains("account"), "{text}");
    assert!(!text.contains("token"), "{text}");
    for secret in [
        "SECRET_COOKIE_X",
        "secret-proxy",
        "SECRET_DEVICE",
        "SECRET_SCREEN",
        "secret-window",
        "777777",
    ] {
        assert!(!text.contains(secret), "backup leaked {secret}: {text}");
    }

    let doc = lib.preview_backup(&file).expect("preview");
    assert_eq!(doc.schema_version, BACKUP_SCHEMA_VERSION);
    assert_eq!(doc.library_roots, vec!["/music/a", "/music/b"]);
    let settings = doc.settings.expect("v2 carries settings");
    assert!(settings["provider"]["cookie"].is_null());
    assert!(settings["provider"]["proxy"].is_null());
    assert!(settings["audio"]["device"].is_null());
    assert_eq!(settings["session"]["queue"], serde_json::json!([]));
    assert_eq!(settings["session"]["windows"], serde_json::json!({}));
    assert_eq!(settings["ui"]["theme"], "ocean");
    assert_eq!(settings["audio"]["crossfadeMs"], 900);
    assert_eq!(settings["library"]["watch"], false);

    // Restore into a fresh library that knows the same files.
    let other_dir = tempfile::tempdir().expect("tempdir");
    let other_paths = AppPaths::at(other_dir.path());
    other_paths.ensure().expect("paths");
    let mut fresh = Library::open(&other_paths).expect("open fresh");
    let mut fresh_ids = Vec::new();
    for (file, _) in &files {
        let mut t = track(file, "restored");
        fresh_ids.push(fresh.upsert_track(&mut t).expect("insert fresh"));
    }

    let outcome = fresh.import_backup_with(&file).expect("import v2");
    let report = outcome.report;
    assert_eq!(report.playlists, 1);
    assert_eq!(report.tracks_linked, 2);
    assert_eq!(report.missing, 0);
    assert_eq!(report.favorites, 1);
    assert_eq!(report.history, 1);
    assert_eq!(report.ratings, 1);
    assert_eq!(outcome.roots, vec!["/music/a", "/music/b"]);
    let restored_settings = outcome.settings.expect("settings from import");

    // Apply settings/roots as the app does, onto a target with its own secrets.
    let mut target = Config::default();
    target.provider.cookie = Some("TARGET_COOKIE".into());
    target.provider.proxy = Some("TARGET_PROXY".into());
    target.audio.device = Some("TARGET_DEVICE".into());
    target.session.queue = vec![11];
    target.session.screen = Some("target-screen".into());
    target.library.roots = vec![PathBuf::from("/target/root")];
    mm_core::config_export::import_settings(&mut target, &restored_settings)
        .expect("import settings");
    assert_eq!(target.ui.theme, "ocean");
    assert!((target.audio.volume - 0.42).abs() < 1e-6);
    assert_eq!(target.audio.crossfade_ms, 900);
    assert!((target.playback.speed - 1.25).abs() < 1e-6);
    assert_eq!(
        target.keys.get("playPause").map(String::as_str),
        Some("ctrl+p")
    );
    assert_eq!(target.eq_preset.as_deref(), Some("warm"));
    assert_eq!(target.lyrics.offset_ms, 250);
    assert!(!target.library.watch);
    assert_eq!(target.provider.cookie.as_deref(), Some("TARGET_COOKIE"));
    assert_eq!(target.provider.proxy.as_deref(), Some("TARGET_PROXY"));
    assert_eq!(target.audio.device.as_deref(), Some("TARGET_DEVICE"));
    assert_eq!(target.session.queue, vec![11]);
    assert_eq!(target.session.screen.as_deref(), Some("target-screen"));
    assert_eq!(target.library.roots, vec![PathBuf::from("/target/root")]);
    // The caller adopts libraryRoots when the backup has any.
    if !outcome.roots.is_empty() {
        target.library.roots = outcome.roots.iter().map(PathBuf::from).collect();
    }
    assert_eq!(
        target.library.roots,
        vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")]
    );
    let target_text = serde_json::to_string(&target).expect("serialize");
    for secret in [
        "SECRET_COOKIE_X",
        "secret-proxy",
        "SECRET_DEVICE",
        "SECRET_SCREEN",
        "secret-window",
        "777777",
    ] {
        assert!(
            !target_text.contains(secret),
            "imported config leaked {secret}: {target_text}"
        );
    }
    assert!(target_text.contains("TARGET_COOKIE"));

    // User data landed.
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
    assert_eq!(fresh.history(10).expect("history").len(), 1);
}

#[test]
fn empty_and_read_only_roots_are_recorded_verbatim() {
    let (dir, mut lib) = temp_library();

    // No roots: the document records an empty list so the caller keeps its own.
    let empty_file = lib
        .export_backup_with(dir.path(), &Config::default())
        .expect("export with empty roots");
    let doc = lib.preview_backup(&empty_file).expect("preview");
    assert!(doc.library_roots.is_empty());
    let outcome = lib
        .import_backup_with(&empty_file)
        .expect("import empty roots");
    assert!(outcome.roots.is_empty());

    // A read-only root (and a root that does not exist) is recorded verbatim;
    // export/import never writes into or creates a scan root.
    let readonly = dir.path().join("readonly-root");
    std::fs::create_dir_all(&readonly).expect("mkdir");
    let sentinel = readonly.join("existing.flac");
    std::fs::write(&sentinel, b"keep").expect("sentinel");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o555))
            .expect("chmod readonly");
    }
    let missing = dir.path().join("missing-root");
    let mut cfg = Config::default();
    cfg.library.roots = vec![readonly.clone(), missing.clone()];
    let file = lib
        .export_backup_with(dir.path(), &cfg)
        .expect("export with readonly root");
    let doc = lib.preview_backup(&file).expect("preview");
    assert_eq!(
        doc.library_roots,
        vec![
            readonly.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned()
        ]
    );
    let outcome = lib.import_backup_with(&file).expect("import");
    assert_eq!(outcome.roots, doc.library_roots);
    assert_eq!(std::fs::read(&sentinel).expect("sentinel"), b"keep");
    assert!(!missing.exists(), "export/import never creates scan roots");

    // A destination that cannot be a directory fails cleanly instead of panicking.
    let blocker = dir.path().join("not-a-dir");
    std::fs::write(&blocker, b"x").expect("blocker");
    assert!(lib.export_backup_with(&blocker, &cfg).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o755));
    }
}

#[test]
fn newer_schema_is_rejected_and_v2_unknown_fields_are_tolerated() {
    let (dir, mut lib) = temp_library();
    let newer = dir.path().join("newer.json");
    std::fs::write(&newer, br#"{"schemaVersion": 3, "playlists": []}"#).expect("write");
    let err = lib
        .import_backup_with(&newer)
        .expect_err("newer schema must be rejected");
    assert!(err.to_string().contains("newer"), "{err}");

    let bare = dir.path().join("bare-v2.json");
    std::fs::write(
        &bare,
        br#"{"schemaVersion": 2, "unknown": true, "playlists": [], "favorites": [], "history": [], "ratings": []}"#,
    )
    .expect("write");
    let doc = lib.preview_backup(&bare).expect("preview bare v2");
    assert_eq!(doc.schema_version, 2);
    assert!(doc.settings.is_none());
    assert!(doc.library_roots.is_empty());
    let outcome = lib.import_backup_with(&bare).expect("import bare v2");
    assert!(outcome.settings.is_none());
    assert!(outcome.roots.is_empty());
}
