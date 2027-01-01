//! Playback regressions with a throwaway library and no service account.
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use mm_core::{PlaybackState, TrackId};
use mm_ui::{LibraryTab, Screen};

fn app_at(paths: &AppPaths) -> App {
    paths.ensure().unwrap();
    let mut config = Config::load(paths).unwrap();
    config.provider.enabled = false;
    config.lyrics.fetch_online = false;
    config.library.scan_on_start = false;
    config.library.watch = false;
    let mut app = App::new(
        &Cli::default(),
        AppState::with_config(None, &config),
        paths.clone(),
        config.clone(),
        &config,
        EqSettings::default(),
    )
    .unwrap();
    // The deliberately non-decodable ids A/B/C/R1/R2 stop resolution before
    // HTTP. Supply the completion events ourselves, in the order under test.
    app.provider = Some(Arc::new(mm_provider::kugou(&config.provider)));
    app.provider_events = mpsc::channel().1;
    app
}

fn fixture() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let app = app_at(&AppPaths::at(dir.path()));
    // Pure dispatch tests inject events without using a sound device.
    app.player.shutdown();
    (dir, app)
}

fn press(app: &mut App, code: KeyCode) {
    let key = KeyEvent::new(code, KeyModifiers::NONE);
    for action in mm_ui::handle_key(&mut app.state, key, &app.keymap) {
        app.dispatch(action);
    }
}

fn remote(id: &str) -> RemoteTrack {
    RemoteTrack {
        id: id.into(),
        title: id.into(),
        duration_ms: 2_000,
        ..Default::default()
    }
}

fn local(id: i64) -> Track {
    Track {
        id: TrackId(id),
        ..Track::local(format!("song-{id}.wav"))
    }
}

fn remote_event(app: &mut App, attempt: u64, event: PlayerEvent) {
    app.on_player_event(PlayerEvent::Remote {
        attempt,
        event: Box::new(event),
    });
}

fn ready(app: &mut App) -> (String, u64, Track) {
    let (key, _, attempt) = app.pending_remote.clone().unwrap();
    app.on_stream_ready(
        key.clone(),
        attempt,
        "A.wav.part".into(),
        StreamProgress::new(),
    );
    (key, attempt, app.remote_now.clone().unwrap())
}

#[test]
fn stream_promotion_survives_both_start_orders_and_advances_only_once() {
    for early_done in [true, false] {
        let (_dir, mut app) = fixture();
        app.play_remote_queue(vec![remote("A"), remote("B"), remote("C")], 0);
        let (key, attempt, track) = ready(&mut app);
        let done = |app: &mut App| {
            app.on_fetch_done(key.clone(), attempt, "A.wav".into(), track.path.clone())
        };
        if early_done {
            done(&mut app);
        }
        app.state.now.position_ms = 600;
        remote_event(&mut app, attempt, PlayerEvent::Track(Some(track.clone())));
        remote_event(&mut app, attempt, PlayerEvent::Queue(vec![track.clone()]));
        if !early_done {
            done(&mut app);
        }
        assert_eq!(app.state.queue.len(), 3);
        assert_eq!(app.state.now.position_ms, 600);
        assert_eq!(
            app.remote_now.as_ref().unwrap().path.as_deref(),
            Some(Path::new("A.wav"))
        );
        assert_eq!(app.state.now.track, app.remote_now);
        remote_event(&mut app, attempt, PlayerEvent::Eof);
        remote_event(&mut app, attempt, PlayerEvent::Eof);
        remote_event(&mut app, attempt, PlayerEvent::Track(Some(track)));
        assert_eq!(app.current_remote_id.as_deref(), Some("B"));
        assert_eq!(app.remote_queue_index, 1);
    }
}

#[test]
fn stale_attempt_cannot_replace_a_retry_of_the_same_song() {
    let (_dir, mut app) = fixture();
    app.play_remote_queue(vec![remote("A"), remote("B")], 0);
    let (key, old, old_track) = ready(&mut app);
    app.pending_remote = None;
    app.play_remote(remote("A"));
    let (_, new, new_track) = ready(&mut app);
    assert_ne!(old, new);
    app.on_fetch_done(key, old, "old.wav".into(), old_track.path.clone());
    remote_event(&mut app, old, PlayerEvent::Track(Some(old_track)));
    remote_event(&mut app, old, PlayerEvent::Eof);
    assert_eq!(app.remote_now.as_ref(), Some(&new_track));
    assert_eq!(app.stream_attempt, Some(new));
    assert_eq!(app.current_remote_id.as_deref(), Some("A"));
}

#[test]
fn library_enter_uses_the_selected_local_row_and_invalidates_online_work() {
    for started in [false, true] {
        let (_dir, mut app) = fixture();
        app.play_remote_queue(vec![remote("A"), remote("B")], 0);
        let (key, _, attempt) = app.pending_remote.clone().unwrap();
        if started {
            ready(&mut app);
        }
        app.state.navigate(Screen::Library);
        app.state.library.tab = LibraryTab::Tracks;
        app.state.set_tracks(vec![local(7), local(8)]);
        for selection in [0, 1, 0] {
            app.state.library.selection = selection;
            press(&mut app, KeyCode::Enter);
            assert!(app.current_remote_id.is_none() && app.pending_remote.is_none());
            assert_eq!(app.state.queue_selection, selection);
            assert_eq!(app.state.queue[selection].id, TrackId(7 + selection as i64));
        }
        app.on_fetch_done(key, attempt, "A.wav".into(), None);
        assert!(app.remote_now.is_none());
        assert_eq!(app.state.queue, [local(7), local(8)]);
    }
}

#[test]
fn local_search_edits_only_the_selected_song_and_playlist_removal_is_explicit() {
    let (dir, mut app) = fixture();
    let add = |name: &str| {
        app.library
            .upsert(Track::local(dir.path().join(name)))
            .unwrap()
    };
    let background = add("Alpha.wav");
    let selected = add("Sunrise.wav");
    let other = app.library.create_playlist("后台歌单").unwrap();
    let target = app.library.create_playlist("目标歌单").unwrap();
    for id in [background, selected] {
        app.library.add_to_playlist(other, id).unwrap();
    }
    app.library.add_to_playlist(target, selected).unwrap();
    app.library.toggle_favorite(background).unwrap();
    app.refresh_indexed_views();
    app.state.navigate(Screen::Library);
    app.state.library.selection = app
        .state
        .library
        .tracks
        .iter()
        .position(|track| track.id == background)
        .unwrap();
    press(&mut app, KeyCode::Char('d'));
    assert!(!app.state.has_dialog());

    press(&mut app, KeyCode::Char('/'));
    for ch in "Sunrise".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.state.search.results.len(), 1);
    assert_eq!(app.state.search.results[0].id, selected);
    for ch in ['f', 'z', 'z', 'Z'] {
        press(&mut app, KeyCode::Char(ch));
    }
    let favorites = app.library.tracks(TrackQuery::new().favorites()).unwrap();
    assert_eq!(favorites.len(), 2);
    assert!(
        favorites
            .iter()
            .any(|t| t.id == background && t.rating == 0)
    );
    assert!(favorites.iter().any(|t| t.id == selected && t.rating == 1));

    app.state.navigate(Screen::Playlists);
    app.open_playlist(target);
    press(&mut app, KeyCode::Char('d'));
    let message = &app.state.dialog().unwrap().message;
    assert!(message.contains("目标歌单") && message.contains("Sunrise"));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(app.library.playlist_tracks(target).unwrap().is_empty());
    assert_eq!(app.library.playlist_tracks(other).unwrap().len(), 2);

    // The search window is still open behind the playlist. A rescan must
    // drop the deleted hit even if SQLite assigns its id to a different row.
    app.library.delete_track(selected).unwrap();
    let replacement = app
        .library
        .upsert(Track::local(dir.path().join("Other.wav")))
        .unwrap();
    assert_eq!(selected, replacement);
    app.on_library_event(LibEvent::ScanDone(mm_library::ScanReport::default()));
    assert!(app.state.search.results.is_empty());
    app.state.focus_tool_window(Screen::Search);
    press(&mut app, KeyCode::Char('f'));
    let favorites = app.library.tracks(TrackQuery::new().favorites()).unwrap();
    assert_eq!(favorites.len(), 1);
    assert_eq!(favorites[0].id, background);
}

#[test]
fn stale_queue_search_and_dialog_cannot_edit_a_recycled_track_id() {
    let (dir, mut app) = fixture();
    let mut old = Track::local(dir.path().join("old.wav"));
    old.id = app.library.upsert(old.clone()).unwrap();
    let list = app.library.create_playlist("操作目标").unwrap();
    app.library.add_to_playlist(list, old.id).unwrap();
    app.refresh_indexed_views();
    app.state.navigate(Screen::Playlists);
    app.open_playlist(list);
    press(&mut app, KeyCode::Char('d'));
    assert!(app.state.dialog().unwrap().message.contains("old"));

    // Simulate a completed database write before the UI receives ScanDone.
    app.library.delete_track(old.id).unwrap();
    let new_id = app
        .library
        .upsert(Track::local(dir.path().join("new.wav")))
        .unwrap();
    assert_eq!(old.id, new_id);
    app.library.add_to_playlist(list, new_id).unwrap();
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(app.state.toast.as_ref().unwrap().0.contains("移除失败"));

    app.state.open_tool_window(Screen::Search);
    app.state.search.editing = false;
    app.state.search.tab = SearchTab::Local;
    app.state.set_search_results(vec![old.clone()], false);
    press(&mut app, KeyCode::Char('z'));
    assert!(app.state.toast.as_ref().unwrap().0.contains("评分失败"));

    // A queue can outlive a full reload, even after stale search hits are gone.
    app.on_library_event(LibEvent::ScanDone(mm_library::ScanReport::default()));
    app.state.open_tool_window(Screen::Queue);
    app.state.set_queue(vec![old]);
    press(&mut app, KeyCode::Char('f'));
    assert!(app.state.toast.as_ref().unwrap().0.contains("收藏失败"));

    let tracks = app.library.tracks(TrackQuery::new()).unwrap();
    let favorites = app.library.tracks(TrackQuery::new().favorites()).unwrap();
    let playlist = app.library.playlist_tracks(list).unwrap();
    assert_eq!(
        (tracks[0].rating, favorites.len(), playlist.len()),
        (0, 0, 1)
    );
    assert_eq!(playlist[0].title, "new");
}

#[test]
fn local_enqueue_never_writes_to_the_hidden_online_cache_queue() {
    let (_dir, mut app) = fixture();
    app.play_remote_queue(vec![remote("A"), remote("B")], 0);
    let before = app.state.queue.clone();
    for command in [
        PlayerCommand::Enqueue(vec![local(1)]),
        PlayerCommand::InsertNext(vec![local(2)]),
    ] {
        app.state.toast = None;
        app.on_player_command(command);
        assert!(
            app.state
                .toast
                .as_ref()
                .unwrap()
                .0
                .contains("在线队列无法加入本地曲目")
        );
        assert_eq!(app.state.queue, before);
        assert_eq!(app.current_remote_id.as_deref(), Some("A"));
    }
}

#[test]
fn ordinary_queue_displaces_brush_for_next_eof_and_late_batches() {
    for manual in [false, true] {
        let (_dir, mut app) = fixture();
        app.brush.start(Vec::new(), 0);
        app.on_provider_event(ProviderEvent::BrushTracks {
            seq: app.recommendation_seq,
            result: Ok(vec![remote("R1"), remote("R2")]),
        });
        app.play_remote_queue(vec![remote("A"), remote("B")], 0);
        assert!(!app.brush.is_active() && !app.state.online.brush.active);
        app.on_provider_event(ProviderEvent::BrushTracks {
            seq: app.recommendation_seq,
            result: Ok(vec![remote("R2")]),
        });
        let (_, attempt, _) = ready(&mut app);
        if manual {
            app.on_player_command(PlayerCommand::Next);
        } else {
            remote_event(&mut app, attempt, PlayerEvent::Eof);
        }
        assert_eq!(app.current_remote_id.as_deref(), Some("B"));
        assert_eq!(app.remote_queue_index, 1);
    }
}

#[test]
fn fm_continues_until_an_explicit_single_track_is_chosen() {
    let (_dir, mut app) = fixture();
    app.fm.start(Vec::new(), 0);
    app.on_provider_event(ProviderEvent::FmTracks {
        seq: app.recommendation_seq,
        result: Ok(vec![remote("R1"), remote("R2")]),
    });
    app.on_player_command(PlayerCommand::Next);
    assert_eq!(app.current_remote_id.as_deref(), Some("R2"));
    app.on_provider_action(ProviderAction::PlayTrack(remote("A")));
    assert!(!app.fm.is_active());
    assert_eq!(app.current_remote_id.as_deref(), Some("A"));
}

#[test]
fn brush_jump_uses_requested_slot_while_exit_keeps_saved_slot() {
    let (_dir, mut app) = fixture();
    let queue = vec![local(1), local(2)];
    for requested in [1, 20] {
        app.brush.start(queue.clone(), 0);
        app.on_player_command(PlayerCommand::JumpTo(requested));
        assert_eq!(app.state.queue_selection, 1);
        assert_eq!(app.state.queue, queue);
        assert!(!app.brush.is_active());
    }
    app.brush.start(queue.clone(), 0);
    app.exit_brush();
    assert_eq!(app.state.queue_selection, 0);
    app.brush.start(Vec::new(), 0);
    app.on_player_command(PlayerCommand::JumpTo(3));
    assert!(app.state.queue.is_empty());
}

#[test]
fn remote_remove_and_move_follow_the_current_entry() {
    let (_dir, mut app) = fixture();
    app.play_remote_queue(vec![remote("A"), remote("B"), remote("C")], 0);
    let (key, attempt, _) = ready(&mut app);
    app.state.now.state = PlaybackState::Paused;
    app.on_player_command(PlayerCommand::RemoveAt(1));
    assert_eq!(
        app.remote_queue
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["A", "C"]
    );
    assert_eq!(app.state.queue.len(), 2);
    assert_eq!(app.state.queue[1].remote_id.as_deref(), Some("C"));
    assert_eq!(app.state.now.state, PlaybackState::Paused);
    assert_eq!(app.stream_attempt, Some(attempt));
    app.on_player_command(PlayerCommand::Next);
    assert_eq!(app.current_remote_id.as_deref(), Some("C"));
    app.on_player_command(PlayerCommand::Move { from: 1, to: 0 });
    assert_eq!(app.state.queue_selection, 0);
    app.on_player_command(PlayerCommand::Move { from: 1, to: 0 });
    assert_eq!(app.state.queue_selection, 1);
    app.on_player_command(PlayerCommand::RemoveAt(0));
    assert_eq!(app.remote_queue_index, 0);
    assert_eq!(app.current_remote_id.as_deref(), Some("C"));
    app.enqueue_remote(remote("B"));
    app.on_player_command(PlayerCommand::RemoveAt(0));
    assert_eq!(app.current_remote_id.as_deref(), Some("B"));
    app.on_player_command(PlayerCommand::RemoveAt(0));
    app.on_fetch_done(key, attempt, "A.wav".into(), None);
    assert!(app.state.queue.is_empty() && app.remote_queue.is_empty());
    assert!(app.state.now.track.is_none() && !app.remote_control_active());
}

#[test]
fn cloud_comment_modal_and_hash_use_album_audio_id_and_file_hash() {
    let (_dir, mut app) = fixture();
    app.provider = None;
    let id = "cloud:123:456:789:abc123:artist - title.mp3";
    app.open_comments(remote(id));
    assert_eq!(app.state.online.comments.unwrap().mixsongid, "789");
    assert_eq!(playback_hash_of(id).as_deref(), Some("abc123"));
}

#[test]
fn session_does_not_resume_a_new_track_with_a_recycled_row_id() {
    let dir = tempfile::tempdir().unwrap();
    let paths = AppPaths::at(dir.path());
    let mut app = app_at(&paths);
    let mut a = Track::local(dir.path().join("A.wav"));
    a.id = app.library.upsert(a.clone()).unwrap();
    app.state.set_queue(vec![a.clone()]);
    app.state.set_now_track(Some(a.clone()));
    app.state.now.position_ms = 50_000;
    app.shutdown();
    drop(app);
    let mut lib = mm_library::Library::open(&paths).unwrap();
    lib.remove_path(a.path.as_deref().unwrap()).unwrap();
    let mut b = Track::local(dir.path().join("B.wav"));
    assert_eq!(lib.upsert_track(&mut b).unwrap(), a.id);
    drop(lib);
    let mut app = app_at(&paths);
    app.player.shutdown();
    app.resume_session(true);
    assert!(app.state.queue.is_empty() && app.state.now.track.is_none());
}

#[test]
fn shuffle_round_trips_from_commands_settings_and_old_configs() {
    let (_dir, mut app) = fixture();
    let check = |app: &App, repeat, shuffle| {
        let disk = Config::load(&app.paths).unwrap().playback;
        let raw = std::fs::read_to_string(app.paths.config_file()).unwrap();
        assert!(
            raw.lines()
                .any(|line| line == format!("shuffle = {shuffle}"))
        );
        assert_eq!((disk.repeat, disk.shuffle), (repeat, shuffle));
        assert_eq!((app.state.repeat, app.state.shuffle), (repeat, shuffle));
    };
    // The library binds r to refresh. Home uses the global repeat shortcut.
    app.state.navigate(Screen::Home);
    app.on_player_command(PlayerCommand::SetRepeat(RepeatMode::One));
    for action in mm_ui::handle_key(
        &mut app.state,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
        &app.keymap,
    ) {
        app.dispatch(action);
    }
    check(&app, RepeatMode::Shuffle, true);
    app.on_player_command(PlayerCommand::SetShuffle(false));
    check(&app, RepeatMode::All, false);
    app.apply_setting(SettingsKey::Repeat, "shuffle");
    check(&app, RepeatMode::Shuffle, true);
    app.apply_setting(SettingsKey::Repeat, "one");
    check(&app, RepeatMode::One, false);
    app.apply_setting(SettingsKey::Shuffle, "true");
    check(&app, RepeatMode::One, true);
    app.config.playback.repeat = RepeatMode::Shuffle;
    app.config.playback.shuffle = false;
    app.config.save(&app.paths).unwrap();
    let paths = app.paths.clone();
    drop(app);
    let mut app = app_at(&paths);
    app.restore_session();
    app.save_config();
    check(&app, RepeatMode::Shuffle, true);
}

// ALSA reads its config process-wide. Run this one case in a child so the
// null sink never changes the output of a concurrent test or desktop player.
#[cfg(target_os = "linux")]
#[test]
fn fast_rename_keeps_the_online_queue_on_the_real_player_thread() {
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os("MOREMUSIC_TEST_NULL_SINK").is_none() {
        let alsa = dir.path().join("alsa.conf");
        std::fs::write(&alsa, "pcm.!default { type null }\n").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env("ALSA_CONFIG_PATH", alsa)
            .env("MOREMUSIC_TEST_NULL_SINK", "1")
            .args([
                "--exact",
                "app::playback_tests::fast_rename_keeps_the_online_queue_on_the_real_player_thread",
            ])
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}{}",
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        return;
    }
    let mut app = app_at(&AppPaths::at(dir.path()));
    app.play_remote_queue(vec![remote("A"), remote("B")], 0);
    let (key, _, attempt) = app.pending_remote.clone().unwrap();
    let part = dir.path().join("A.wav.part");
    let path = dir.path().join("A.wav");
    // Two seconds of 8 kHz mono PCM silence.
    let mut wav = b"RIFF".to_vec();
    wav.extend(32_036u32.to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(8_000u32.to_le_bytes());
    wav.extend(16_000u32.to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(32_000u32.to_le_bytes());
    wav.resize(32_044, 0);
    std::fs::write(&part, &wav).unwrap();
    let progress = StreamProgress::new();
    progress.set_len(wav.len() as u64);
    app.fetch_tx
        .send(FetchEvent::Ready {
            key: key.clone(),
            attempt,
            path: part.clone(),
            progress: progress.clone(),
        })
        .unwrap();
    std::fs::rename(&part, &path).unwrap();
    progress.set_final_path(path.clone());
    progress.finish();
    app.fetch_tx
        .send(FetchEvent::Done {
            key,
            attempt,
            path: path.clone(),
            part: Some(part),
        })
        .unwrap();
    app.pump();
    let mut started = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let event = app
            .player_events
            .recv_deadline(deadline)
            .expect("missing player event");
        if let PlayerEvent::Error(message) = &event {
            panic!("{message}");
        }
        if let PlayerEvent::Remote { event, .. } = &event
            && matches!(**event, PlayerEvent::Track(Some(_)))
        {
            started = true;
        }
        app.on_player_event(event);
        assert_eq!(app.state.queue.len(), 2);
        assert_eq!(
            app.state.now.track.as_ref().unwrap().path.as_ref(),
            Some(&path)
        );
        if app.remote_queue_index == 1 {
            break;
        }
    }
    assert!(started);
    assert_eq!(app.current_remote_id.as_deref(), Some("B"));
    app.shutdown();
}

#[test]
fn brush_restores_the_full_online_queue_for_jump_and_escape() {
    for jump in [false, true] {
        let (_dir, mut app) = fixture();
        app.play_remote_queue(vec![remote("A"), remote("B")], 0);
        let (queue, index) = app.ordinary_queue_snapshot();
        app.brush.start(queue, index);
        app.start_brush_track(remote("R1"));
        if jump {
            app.on_player_command(PlayerCommand::JumpTo(1));
            assert_eq!(app.current_remote_id.as_deref(), Some("B"));
            assert_eq!(app.state.queue_selection, 1);
            assert_eq!(app.pause_on_load, None);
        } else {
            app.exit_brush();
            assert_eq!(app.current_remote_id.as_deref(), Some("A"));
            assert_eq!(app.state.queue_selection, 0);
            assert_eq!(app.pause_on_load, Some(app.next_fetch));
        }
        assert_eq!(app.state.queue.len(), 2);
    }
}
