use std::path::PathBuf;

use mm_core::{AppPaths, LibrarySettings, RemoteTrack, SourceKind, Track, TrackId};
use mm_library::external_commit::{ExternalPlaylistCommit, ExternalPlaylistTarget};
use mm_library::listening::{
    DayActivity, ListeningDelta, ListeningStats, ListeningTracker, listening_stats_json,
    listening_stats_text, local_day_string,
};
use mm_library::{Library, LibraryWorker, TrackQuery};

fn remote(id: &str, title: &str, artist: &str) -> RemoteTrack {
    RemoteTrack {
        id: id.to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        album: "测试专辑".to_string(),
        duration_ms: 200_000,
        cover_url: Some("https://img.test/cover.jpg".to_string()),
        ..RemoteTrack::default()
    }
}

fn delta(
    day: &str,
    hour: u8,
    key: &str,
    artist: &str,
    album: &str,
    ms: u64,
    plays: u32,
) -> ListeningDelta {
    ListeningDelta {
        day: day.to_string(),
        hour,
        track_key: key.to_string(),
        title: format!("Title-{key}"),
        artist: artist.to_string(),
        album: album.to_string(),
        played_ms: ms,
        play_count: plays,
    }
}

// 2024-06-15T11:20:00Z -> 2024-06-15 19:20 in UTC+8.
const NOW_MS: i64 = 1_718_450_400_000;
const TZ: i32 = 8 * 3600;

fn day_offset(days_back: i64) -> String {
    local_day_string(NOW_MS - days_back * 86_400_000, TZ)
}

#[test]
fn listening_ledger_survives_history_trim_and_track_deletion() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    let mut lib = Library::open(&paths).expect("open");
    assert_eq!(
        lib.schema_version().expect("schema version"),
        mm_library::SCHEMA_VERSION
    );

    // Local track recorded 1050 times (trims history to cap) then history and
    // track deleted; must not affect ledger statistics at all.
    let mut local = Track {
        path: Some(PathBuf::from("/nonexistent/local-song.mp3")),
        title: "Local".to_string(),
        artist: "Someone".to_string(),
        ..Track::default()
    };
    let local_id: TrackId = lib.upsert_track(&mut local).expect("upsert local");
    for i in 0..1_050 {
        lib.record_play(local_id, NOW_MS + i).expect("record_play");
    }
    lib.clear_history().expect("clear history");
    lib.delete_track(local_id).expect("delete track");

    let today = day_offset(0);
    let yesterday = day_offset(1);
    let ten_days = day_offset(10);
    let forty_days = day_offset(40);

    let deltas = vec![
        delta(&today, 9, "t1", "Jay", "AlbumA", 60_000, 2),
        delta(&today, 9, "t2", "Jay", "AlbumA", 30_000, 1),
        delta(&today, 10, "t1", "Jay", "AlbumA", 15_000, 0),
        delta(&yesterday, 22, "t3", "Other", "SameName", 90_000, 3),
        // 10 days before today: outside 7d window, inside 35d heatmap and all-time.
        delta(&ten_days, 7, "old", "OldArtist", "SameName", 120_000, 4),
        // 40 days ago: outside the 35-day heatmap window.
        delta(
            &forty_days,
            3,
            "ancient",
            "Ancient",
            "AncientAlbum",
            10_000,
            1,
        ),
    ];
    lib.record_listening(&deltas).expect("record deltas");
    // Re-recording the first delta accumulates additively.
    lib.record_listening(&deltas[..1]).expect("record twice");

    // Stats must equal stats computed before clearing/deleting local track data
    // (local track was never in the ledger, so exact invariance holds).
    let stats = lib.listening_stats(NOW_MS, TZ).expect("stats");
    assert_eq!(
        stats.total_ms,
        60_000 + 60_000 + 30_000 + 15_000 + 90_000 + 120_000 + 10_000
    );
    assert_eq!(stats.total_plays, 13);
    assert_eq!(stats.generated_at_ms, NOW_MS);

    let before_deletion = stats.clone();
    lib.delete_track(local_id).expect("idempotent delete");
    assert_eq!(lib.listening_stats(NOW_MS, TZ).unwrap(), before_deletion);

    // 7d tracks: 'old' (120k) and 'ancient' excluded; t1 (120k) ranks above t3 (90k).
    let keys_7d: Vec<&str> = stats.top_tracks_7d.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys_7d, vec!["t1", "t3", "t2"]);
    assert_eq!(stats.top_tracks_all[0].key, "t1");
    assert_eq!(stats.top_tracks_all[0].played_ms, 135_000);
    assert_eq!(stats.top_tracks_all.len(), 5);

    // Top artists: Jay has 60k+60k+30k+15k = 165k in 7d -> #1 artist.
    assert_eq!(stats.top_artists_7d[0].key, "Jay");
    assert_eq!(stats.top_artists_7d[0].title, "Jay");
    assert_eq!(stats.top_artists_7d[0].album, "");
    assert_eq!(stats.top_artists_7d[0].played_ms, 165_000);

    // Albums group by (artist, album): Other/SameName and OldArtist/SameName don't merge.
    assert!(
        stats
            .top_albums_all
            .iter()
            .any(|r| r.key == "Other||SameName")
    );
    assert!(
        stats
            .top_albums_all
            .iter()
            .any(|r| r.key == "OldArtist||SameName")
    );

    // Heatmap: 35 entries oldest -> newest ending on local today.
    assert_eq!(stats.heatmap_35d.len(), 35);
    assert_eq!(
        stats.heatmap_35d[34],
        DayActivity {
            day: today.clone(),
            played_ms: 165_000
        }
    );
    assert_eq!(stats.heatmap_35d[0].day, day_offset(34));
    assert_eq!(stats.heatmap_35d[34 - 1].played_ms, 90_000);
    assert_eq!(stats.heatmap_35d[34 - 10].played_ms, 120_000);
    assert_eq!(stats.heatmap_35d[5].played_ms, 0, "empty days zero-filled");

    // 24h clock: hour 9 has 120k+30k = 150k, hour 10 has 15k.
    assert_eq!(stats.clock_24h[9], 150_000);
    assert_eq!(stats.clock_24h[10], 15_000);
    assert_eq!(stats.clock_24h[22], 90_000);
    assert_eq!(stats.clock_24h.iter().sum::<u64>(), stats.total_ms);

    // Export helpers.
    let text = listening_stats_text(&stats);
    assert!(text.contains("听歌统计") && text.contains("24 小时分布"));
    let json = listening_stats_json(&stats).expect("json");
    let roundtrip: ListeningStats = serde_json::from_str(&json).expect("parse json");
    assert_eq!(roundtrip, stats);
}

#[test]
fn external_commit_create_existing_dedup_rollback_and_prune() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    let mut lib = Library::open(&paths).expect("open");

    // Empty tracks rejected.
    let err = lib
        .commit_external_playlist(&ExternalPlaylistTarget::CreateNamed("空".into()), &[])
        .expect_err("empty rejected");
    assert!(err.to_string().contains("没有可写入歌单的已匹配曲目"));

    // Blank name rejected.
    assert!(
        lib.commit_external_playlist(
            &ExternalPlaylistTarget::CreateNamed("   ".into()),
            &[remote("h1", "晴天", "周杰伦")],
        )
        .is_err()
    );

    // CreateNamed with mixed remote tracks (including duplicate id in batch).
    let batch = vec![
        remote("hash-1", "晴天", "周杰伦"),
        remote("hash-2", "七里香", "周杰伦"),
        remote("hash-1", "晴天", "周杰伦"),
    ];
    let commit: ExternalPlaylistCommit = lib
        .commit_external_playlist(
            &ExternalPlaylistTarget::CreateNamed(" 酷狗歌单 ".into()),
            &batch,
        )
        .expect("create commit");
    assert_eq!(commit.playlist_name, "酷狗歌单");
    assert_eq!(commit.total_matched, 3);
    assert_eq!(commit.added, 2);
    assert_eq!(commit.duplicates, 1);
    assert!(commit.summary().contains("酷狗歌单"));

    let items: Vec<Track> = lib
        .playlist_tracks(commit.playlist_id)
        .expect("playlist tracks");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].title, "晴天");
    assert_eq!(items[1].title, "七里香");
    for track in &items {
        assert_eq!(track.source, SourceKind::Remote);
        assert!(track.remote_id.as_deref().is_some_and(|id| !id.is_empty()));
        assert_eq!(track.provider.as_deref(), Some("kugou"));
        assert!(track.id.is_persisted());
        let expected_path = format!("kugou:{}", track.remote_id.as_deref().unwrap_or(""));
        assert_eq!(
            track.path.as_deref().and_then(|p| p.to_str()),
            Some(expected_path.as_str())
        );
    }

    // Existing: add a new remote plus an existing one -> dedup counts.
    let existing_commit = lib
        .commit_external_playlist(
            &ExternalPlaylistTarget::Existing(commit.playlist_id),
            &[
                remote("hash-2", "七里香", "周杰伦"),
                remote("hash-3", "告白气球", "周杰伦"),
            ],
        )
        .expect("existing commit");
    assert_eq!(existing_commit.added, 1);
    assert_eq!(existing_commit.duplicates, 1);
    assert_eq!(lib.playlist_tracks(commit.playlist_id).unwrap().len(), 3);

    // Duplicate CreateNamed rolls back everything (no orphan remote tracks inserted).
    let before_count = lib.tracks(&TrackQuery::new()).expect("count before").len();
    let playlist_count_before = lib.playlists().unwrap().len();
    let dup_err = lib
        .commit_external_playlist(
            &ExternalPlaylistTarget::CreateNamed("酷狗歌单".to_string()),
            &[remote("hash-unique-never", "新歌", "新人")],
        )
        .expect_err("duplicate name must fail");
    assert!(dup_err.to_string().contains("歌单「酷狗歌单」已存在"));
    assert_eq!(
        lib.tracks(&TrackQuery::new()).expect("count after").len(),
        before_count
    );
    assert_eq!(lib.playlists().unwrap().len(), playlist_count_before);
    assert_eq!(lib.playlist_tracks(commit.playlist_id).unwrap().len(), 3);

    // Missing Existing playlist id fails cleanly without partial upserts.
    assert!(
        lib.commit_external_playlist(
            &ExternalPlaylistTarget::Existing(999_999),
            &[remote("hash-missing", "无", "人")],
        )
        .is_err()
    );
    assert_eq!(lib.tracks(&TrackQuery::new()).unwrap().len(), before_count);

    // prune_missing with an existing root directory keeps remote rows (and playlist items).
    let missing_dir = dir.path().join("music");
    std::fs::create_dir_all(&missing_dir).unwrap();
    let mut fake_local = Track {
        path: Some(missing_dir.join("gone.mp3")),
        title: "Gone".into(),
        ..Track::default()
    };
    lib.upsert_track(&mut fake_local).unwrap();
    let report = lib
        .prune_missing(std::slice::from_ref(&missing_dir))
        .expect("prune");
    assert_eq!(report.removed, 1, "fake local track pruned");
    assert_eq!(
        lib.playlist_tracks(commit.playlist_id).unwrap().len(),
        3,
        "remote rows survive prune"
    );
}

#[test]
fn library_handle_exposes_listening_and_external_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::at(dir.path());
    let (handle, _events) =
        LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");

    let commit = handle
        .commit_external_playlist(
            ExternalPlaylistTarget::CreateNamed("Actor 歌单".to_string()),
            vec![remote("actor-1", "歌", "手")],
        )
        .expect("handle commit");
    assert_eq!(commit.added, 1);

    let day = local_day_string(NOW_MS, TZ);
    handle
        .record_listening(vec![delta(&day, 8, "actor-1", "手", "专", 42_000, 1)])
        .expect("handle record_listening");
    let stats: ListeningStats = handle.listening_stats(NOW_MS, TZ).expect("handle stats");
    assert_eq!(stats.total_ms, 42_000);
    assert_eq!(stats.total_plays, 1);
    let _: Vec<DayActivity> = stats.heatmap_35d.clone();

    handle.shutdown();
}

#[test]
fn pure_tracker_deltas_persist_to_sqlite_consistently() {
    let dir = tempfile::tempdir().unwrap();
    let mut lib = Library::open(&AppPaths::at(dir.path())).expect("open");

    let mut tracker = ListeningTracker::new(TZ, 5_000);
    let start = NOW_MS;
    // 6 seconds of playback at 1s cadence -> threshold 5000 crossed on tick 6.
    for i in 0..7 {
        tracker.on_sample(
            start + i * 1_000,
            i as u64 * 1_000,
            true,
            false,
            Some("stream-hash"),
            "在线歌曲",
            "歌手",
            "专辑",
            240_000,
        );
    }
    // Stop -> flush.
    let deltas = tracker.on_sample(
        start + 7_000,
        7_000,
        false,
        false,
        Some("stream-hash"),
        "在线歌曲",
        "歌手",
        "专辑",
        240_000,
    );
    lib.record_listening(&deltas)
        .expect("persist tracker deltas");
    let stats = lib.listening_stats(start, TZ).expect("stats");
    assert_eq!(stats.total_ms, 6_000);
    assert_eq!(stats.total_plays, 1);
    assert_eq!(stats.top_tracks_all[0].title, "在线歌曲");
    assert_eq!(stats.top_artists_all[0].key, "歌手");
}

#[test]
fn imported_identity_survives_library_search_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::at(dir.path());
    let mut lib = Library::open(&paths).unwrap();
    let id = "789|abc123||||55";
    let commit = lib
        .commit_external_playlist(
            &ExternalPlaylistTarget::CreateNamed("test".into()),
            &[remote(id, "Ocean", "Artist")],
        )
        .unwrap();
    drop(lib);
    let lib = Library::open(&paths).unwrap();
    for tracks in [
        lib.playlist_tracks(commit.playlist_id).unwrap(),
        lib.tracks(&mm_library::TrackQuery::new()).unwrap(),
        lib.search("Ocean", 5).unwrap(),
    ] {
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].provider.as_deref(), Some("kugou"));
        assert_eq!(tracks[0].remote_id.as_deref(), Some(id));
    }
}
