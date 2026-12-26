//! Linux MPRIS2 D-Bus session (`org.mpris.MediaPlayer2.moremusic`, M6-06).
//!
//! Interface methods are synchronous and non-blocking: they only read/update a cached
//! `Arc<Mutex<_>>` snapshot and forward `MediaCommand`s over a non-blocking `mpsc` sender.
//! A dedicated worker thread owns the `zbus::blocking::Connection` and emits
//! `org.freedesktop.DBus.Properties.PropertiesChanged` and `Seeked` signals when snapshots
//! arrive via `update`, avoiding any async/blocking deadlock inside interface callbacks.

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use zbus::blocking::connection::Builder;
    use zbus::zvariant::{ObjectPath, Value};

    use crate::media::{
        MediaCommand, MediaPlayback, MediaSnapshot, effective_position_ms, file_uri_from_path,
        unix_time_ms,
    };

    const BUS_NAME: &str = "org.mpris.MediaPlayer2.moremusic";
    const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
    const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
    const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
    const TRACK_PATH: &str = "/org/mpris/MediaPlayer2/track/1";
    const READY_TIMEOUT: Duration = Duration::from_secs(3);

    struct MprisShared {
        snapshot: MediaSnapshot,
        command_tx: Sender<MediaCommand>,
    }

    fn lock_shared(shared: &Arc<Mutex<MprisShared>>) -> std::sync::MutexGuard<'_, MprisShared> {
        shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn send_command(shared: &Arc<Mutex<MprisShared>>, cmd: MediaCommand) {
        let tx = { lock_shared(shared).command_tx.clone() };
        let _ = tx.send(cmd);
    }

    fn current_snapshot(shared: &Arc<Mutex<MprisShared>>) -> MediaSnapshot {
        lock_shared(shared).snapshot.clone()
    }

    fn playback_label(pb: MediaPlayback) -> &'static str {
        match pb {
            MediaPlayback::Playing => "Playing",
            MediaPlayback::Paused => "Paused",
            MediaPlayback::Stopped => "Stopped",
        }
    }

    struct RootIface {
        shared: Arc<Mutex<MprisShared>>,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2")]
    impl RootIface {
        fn quit(&self) {
            send_command(&self.shared, MediaCommand::Quit);
        }

        fn raise(&self) {
            // TUI has no separate window to raise; intentionally a no-op.
        }

        #[zbus(property)]
        fn identity(&self) -> String {
            "MoreMusic".to_string()
        }

        #[zbus(property)]
        fn can_quit(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_raise(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn can_set_fullscreen(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn fullscreen(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn has_track_list(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn supported_uri_schemes(&self) -> Vec<String> {
            vec!["file".to_string()]
        }

        #[zbus(property)]
        fn supported_mime_types(&self) -> Vec<String> {
            [
                "audio/mpeg",
                "audio/flac",
                "audio/ogg",
                "audio/mp4",
                "audio/aac",
                "audio/wav",
            ]
            .iter()
            .map(|s| (*s).to_string())
            .collect()
        }
    }

    struct PlayerIface {
        shared: Arc<Mutex<MprisShared>>,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl PlayerIface {
        fn next(&self) {
            send_command(&self.shared, MediaCommand::Next);
        }

        fn previous(&self) {
            send_command(&self.shared, MediaCommand::Previous);
        }

        fn pause(&self) {
            send_command(&self.shared, MediaCommand::Pause);
        }

        fn play_pause(&self) {
            send_command(&self.shared, MediaCommand::Toggle);
        }

        fn stop(&self) {
            send_command(&self.shared, MediaCommand::Stop);
        }

        fn play(&self) {
            send_command(&self.shared, MediaCommand::Play);
        }

        fn seek(&self, offset_us: i64) {
            send_command(&self.shared, MediaCommand::SeekByMs(offset_us / 1_000));
        }

        fn set_position(&self, _track_id: ObjectPath<'_>, position_us: i64) {
            let ms = (position_us.max(0) / 1_000) as u64;
            let target = match lock_shared(&self.shared).snapshot.duration_ms {
                0 => ms,
                duration => ms.min(duration),
            };
            send_command(&self.shared, MediaCommand::SeekToMs(target));
        }

        fn open_uri(&self, _uri: &str) {}

        #[zbus(property)]
        fn playback_status(&self) -> String {
            playback_label(current_snapshot(&self.shared).playback).to_string()
        }

        #[zbus(property)]
        fn loop_status(&self) -> String {
            "None".to_string()
        }

        #[zbus(property)]
        fn shuffle(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, Value<'static>> {
            build_metadata(&current_snapshot(&self.shared))
        }

        #[zbus(property)]
        fn volume(&self) -> f64 {
            let snap = current_snapshot(&self.shared);
            if snap.muted {
                0.0
            } else {
                f64::from(snap.volume).max(0.0)
            }
        }

        #[zbus(property)]
        fn set_volume(&self, value: f64) {
            send_command(&self.shared, MediaCommand::SetVolume(value as f32));
        }

        #[zbus(property)]
        fn position(&self) -> i64 {
            let snap = current_snapshot(&self.shared);
            let ms = effective_position_ms(&snap, unix_time_ms());
            (ms.min((i64::MAX / 1_000) as u64) as i64) * 1_000
        }

        #[zbus(property)]
        fn can_go_next(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_go_previous(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_play(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_pause(&self) -> bool {
            true
        }

        #[zbus(property)]
        fn can_seek(&self) -> bool {
            current_snapshot(&self.shared).can_seek
        }

        #[zbus(property)]
        fn can_control(&self) -> bool {
            true
        }
    }

    fn build_metadata(snap: &MediaSnapshot) -> HashMap<String, Value<'static>> {
        let mut map: HashMap<String, Value<'static>> = HashMap::new();
        if let Ok(op) = ObjectPath::try_from(TRACK_PATH.to_string()) {
            map.insert("mpris:trackid".to_string(), Value::from(op));
        }
        let length_us = (snap.duration_ms.min((i64::MAX / 1_000) as u64) as i64) * 1_000;
        map.insert("mpris:length".to_string(), Value::from(length_us));
        map.insert("xesam:title".to_string(), Value::from(snap.title.clone()));
        let artists = if snap.artist.trim().is_empty() {
            Vec::new()
        } else {
            vec![snap.artist.clone()]
        };
        map.insert("xesam:artist".to_string(), Value::from(artists));
        map.insert("xesam:album".to_string(), Value::from(snap.album.clone()));
        if let Some(cover) = snap.cover_path.as_ref() {
            map.insert(
                "mpris:artUrl".to_string(),
                Value::from(file_uri_from_path(cover)),
            );
        }
        map
    }

    fn emit_properties_changed(
        conn: &zbus::blocking::Connection,
        iface: &str,
        changed: HashMap<&'static str, Value<'_>>,
    ) {
        let body = (iface, changed, Vec::<&str>::new());
        let _ = conn.emit_signal(
            None::<&str>,
            OBJECT_PATH,
            PROPERTIES_IFACE,
            "PropertiesChanged",
            &body,
        );
    }

    fn emit_snapshot_signals(
        conn: &zbus::blocking::Connection,
        prev: Option<&MediaSnapshot>,
        next: &MediaSnapshot,
    ) {
        let mut player_props: HashMap<&'static str, Value<'_>> = HashMap::new();
        let playback_changed = prev.map(|p| p.playback != next.playback).unwrap_or(true);
        if playback_changed {
            player_props.insert("PlaybackStatus", Value::from(playback_label(next.playback)));
        }
        let metadata_changed = prev
            .map(|p| {
                p.title != next.title
                    || p.artist != next.artist
                    || p.album != next.album
                    || p.duration_ms != next.duration_ms
                    || p.cover_path != next.cover_path
            })
            .unwrap_or(true);
        if metadata_changed {
            player_props.insert("Metadata", Value::from(build_metadata(next)));
        }
        if prev.map(|p| (p.volume, p.muted)) != Some((next.volume, next.muted)) {
            let vol = if next.muted {
                0.0
            } else {
                f64::from(next.volume).max(0.0)
            };
            player_props.insert("Volume", Value::from(vol));
        }
        if prev.map(|p| p.can_seek).unwrap_or(true) != next.can_seek {
            player_props.insert("CanSeek", Value::from(next.can_seek));
        }
        if !player_props.is_empty() {
            emit_properties_changed(conn, PLAYER_IFACE, player_props);
        }

        let now_ms = unix_time_ms();
        let new_ms = effective_position_ms(next, now_ms);
        let jumped = match prev {
            Some(p) => {
                let expected_ms = effective_position_ms(p, now_ms);
                new_ms.abs_diff(expected_ms) > 2_000
            }
            None => false,
        };
        if jumped || playback_changed {
            let pos_us = (new_ms.min((i64::MAX / 1_000) as u64) as i64) * 1_000;
            let body = (pos_us,);
            let _ = conn.emit_signal(None::<&str>, OBJECT_PATH, PLAYER_IFACE, "Seeked", &body);
        }
    }

    enum WorkerCmd {
        Update(MediaSnapshot),
        Stop,
    }

    /// MPRIS2 session handle on Linux.
    pub struct MprisSession {
        tx: Sender<WorkerCmd>,
        thread: Option<JoinHandle<()>>,
    }

    impl MprisSession {
        /// Start an MPRIS2 service on the session bus. Returns `Ok(None)` (not an error) when
        /// the D-Bus session bus is unavailable.
        pub fn start(command_tx: Sender<MediaCommand>) -> Result<Option<Self>, String> {
            let shared = Arc::new(Mutex::new(MprisShared {
                snapshot: MediaSnapshot::default(),
                command_tx,
            }));
            let (tx, rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::channel();
            let thread_shared = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name("moremusic-mpris".to_string())
                .spawn(move || run_worker(rx, thread_shared, ready_tx))
                .map_err(|e| format!("创建 MPRIS 线程失败：{e}"))?;
            let mut session = Self {
                tx,
                thread: Some(handle),
            };
            match ready_rx.recv_timeout(READY_TIMEOUT) {
                Ok(true) => Ok(Some(session)),
                _ => {
                    session.stop_inner();
                    Ok(None)
                }
            }
        }

        /// Update the cached MPRIS properties (non-blocking; coalesced by the worker thread).
        pub fn update(&self, snapshot: &MediaSnapshot) {
            let _ = self.tx.send(WorkerCmd::Update(snapshot.clone()));
        }

        /// Stop the session, release the bus name and close the D-Bus connection.
        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            let _ = self.tx.send(WorkerCmd::Stop);
            if let Some(handle) = self.thread.take() {
                let deadline = Instant::now() + Duration::from_millis(800);
                while !handle.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                if handle.is_finished() {
                    let _ = handle.join();
                }
            }
        }
    }

    impl Drop for MprisSession {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }

    fn run_worker(
        rx: Receiver<WorkerCmd>,
        shared: Arc<Mutex<MprisShared>>,
        ready_tx: Sender<bool>,
    ) {
        let built = Builder::session()
            .and_then(|b| b.name(BUS_NAME))
            .and_then(|b| {
                b.serve_at(
                    OBJECT_PATH,
                    RootIface {
                        shared: Arc::clone(&shared),
                    },
                )
            })
            .and_then(|b| {
                b.serve_at(
                    OBJECT_PATH,
                    PlayerIface {
                        shared: Arc::clone(&shared),
                    },
                )
            })
            .and_then(|b| b.build());
        let Ok(conn) = built else {
            let _ = ready_tx.send(false);
            return;
        };
        if ready_tx.send(true).is_err() {
            let _ = conn.release_name(BUS_NAME);
            let _ = conn.close();
            return;
        }

        let mut last_sent: Option<MediaSnapshot> = None;
        'outer: loop {
            let first = match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(cmd) => cmd,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break 'outer,
            };
            let mut latest = match first {
                WorkerCmd::Update(snap) => snap,
                WorkerCmd::Stop => break 'outer,
            };
            loop {
                match rx.try_recv() {
                    Ok(WorkerCmd::Update(snap)) => latest = snap,
                    Ok(WorkerCmd::Stop) | Err(mpsc::TryRecvError::Disconnected) => break 'outer,
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            {
                let mut guard = lock_shared(&shared);
                guard.snapshot = latest.clone();
            }
            emit_snapshot_signals(&conn, last_sent.as_ref(), &latest);
            last_sent = Some(latest);
        }

        let _ = conn.release_name(BUS_NAME);
        let _ = conn.close();
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::sync::mpsc::Sender;

    use crate::media::{MediaCommand, MediaSnapshot};

    /// MPRIS stub on non-Linux platforms; `start` always returns `Ok(None)`.
    #[derive(Debug)]
    pub struct MprisSession;

    impl MprisSession {
        /// MPRIS is only available on Linux; always returns `Ok(None)`.
        pub fn start(_command_tx: Sender<MediaCommand>) -> Result<Option<Self>, String> {
            Ok(None)
        }

        /// No-op on non-Linux platforms.
        pub fn update(&self, _snapshot: &MediaSnapshot) {}

        /// No-op on non-Linux platforms.
        pub fn shutdown(self) {}
    }
}

pub use imp::MprisSession;

#[cfg(test)]
mod tests {
    /// Verifies graceful degradation without a session bus and real D-Bus MPRIS method/property
    /// round-trips when a session bus is available (normal test, no `#[ignore]`).
    #[cfg(target_os = "linux")]
    #[test]
    fn mpris_gracefully_degrades_or_serves_commands_when_bus_present() {
        use crate::media::{MediaCommand, MediaPlayback, MediaSnapshot, unix_time_ms};
        use std::time::Duration;
        use zbus::blocking::{Connection, Proxy};
        use zbus::zvariant::ObjectPath;

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let session = super::MprisSession::start(cmd_tx).expect("start returns Ok");
        let Some(session) = session else {
            assert_eq!(
                crate::media::MediaPlayback::default(),
                MediaPlayback::Stopped
            );
            return;
        };

        let snap = MediaSnapshot {
            title: "Test Track".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            duration_ms: 180_000,
            playback: MediaPlayback::Playing,
            can_seek: true,
            position_ms: 1_000,
            position_updated_at_ms: unix_time_ms(),
            ..MediaSnapshot::default()
        };
        session.update(&snap);
        std::thread::sleep(Duration::from_millis(50));

        let conn = Connection::session().expect("session bus reachable");
        let player = Proxy::new(
            &conn,
            "org.mpris.MediaPlayer2.moremusic",
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2.Player",
        )
        .expect("player proxy");
        player
            .call::<_, _, ()>("PlayPause", &())
            .expect("PlayPause call");
        assert_eq!(
            cmd_rx.recv_timeout(Duration::from_secs(2)),
            Ok(MediaCommand::Toggle)
        );
        player
            .call::<_, _, ()>("Seek", &(-5_000_000_i64,))
            .expect("Seek call");
        assert_eq!(
            cmd_rx.recv_timeout(Duration::from_secs(2)),
            Ok(MediaCommand::SeekByMs(-5_000))
        );
        let track_path =
            ObjectPath::try_from("/org/mpris/MediaPlayer2/track/1".to_string()).unwrap();
        player
            .call::<_, _, ()>("SetPosition", &(track_path, 30_000_000_i64))
            .expect("SetPosition call");
        assert_eq!(
            cmd_rx.recv_timeout(Duration::from_secs(2)),
            Ok(MediaCommand::SeekToMs(30_000))
        );
        let status: String = player
            .get_property("PlaybackStatus")
            .expect("PlaybackStatus");
        assert_eq!(status, "Playing");
        let pos_us: i64 = player.get_property("Position").expect("Position");
        assert!(
            pos_us >= 1_000_000,
            "position should extrapolate from anchor: {pos_us}"
        );

        let root = Proxy::new(
            &conn,
            "org.mpris.MediaPlayer2.moremusic",
            "/org/mpris/MediaPlayer2",
            "org.mpris.MediaPlayer2",
        )
        .expect("root proxy");
        let identity: String = root.get_property("Identity").expect("Identity");
        assert_eq!(identity, "MoreMusic");
        root.call::<_, _, ()>("Quit", &()).expect("Quit call");
        assert_eq!(
            cmd_rx.recv_timeout(Duration::from_secs(2)),
            Ok(MediaCommand::Quit)
        );
        session.shutdown();
    }
}
