//! Windows System Media Transport Controls (SMTC) session (M6-05).
//!
//! All WinRT/COM calls run on one dedicated MTA thread that owns every WinRT object created
//! for the session. `start` returns `Ok(None)` (never panics) when SMTC is unavailable.
//!
//! A console/TUI process has no XAML `CoreWindow`, so `GetForCurrentView()` is tried first and
//! falls back to `ISystemMediaTransportControlsInterop::GetForWindow(GetConsoleWindow(), ...)`.
//!
//! SMTC reports absolute scrub positions (`PlaybackPositionChangeRequested`), which map to
//! `MediaCommand::SeekToMs`. Timeline metadata is updated on track changes or large position
//! jumps; thumbnails are only reloaded when `cover_path` changes.

#[cfg(windows)]
mod imp {
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use windows::Foundation::{TimeSpan, TypedEventHandler};
    use windows::Media::{
        MediaPlaybackStatus, MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        SystemMediaTransportControls, SystemMediaTransportControlsButton,
        SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    };
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::RandomAccessStreamReference;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Console::GetConsoleWindow;
    use windows::Win32::System::WinRT::{
        ISystemMediaTransportControlsInterop, RoGetActivationFactory,
    };
    use windows::core::HSTRING;

    use crate::media::{
        MediaCommand, MediaPlayback, MediaSnapshot, effective_position_ms, unix_time_ms,
    };

    const READY_TIMEOUT: Duration = Duration::from_secs(3);
    const LOOP_TICK: Duration = Duration::from_millis(250);

    struct ComGuard;

    impl ComGuard {
        fn init() -> bool {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok()
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    enum ThreadMsg {
        Update(MediaSnapshot),
        Stop,
    }

    /// Cross-platform SMTC session handle (real implementation on Windows).
    pub struct SmtcSession {
        tx: Sender<ThreadMsg>,
        thread: Option<JoinHandle<()>>,
    }

    impl SmtcSession {
        /// Start SMTC on a dedicated MTA thread. Returns `Ok(None)` when SMTC cannot be attached.
        pub fn start(command_tx: Sender<MediaCommand>) -> Result<Option<Self>, String> {
            let (tx, rx) = mpsc::channel();
            let (ready_tx, ready_rx) = mpsc::channel();
            let handle = thread::Builder::new()
                .name("moremusic-smtc".to_string())
                .spawn(move || run_thread(rx, ready_tx, command_tx))
                .map_err(|e| format!("创建 SMTC 线程失败：{e}"))?;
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

        /// Push the latest snapshot to SMTC (non-blocking; intermediate updates are coalesced).
        pub fn update(&self, snapshot: &MediaSnapshot) {
            let _ = self.tx.send(ThreadMsg::Update(snapshot.clone()));
        }

        /// Stop the session, disable SMTC and join the worker (best-effort, never hangs).
        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            let _ = self.tx.send(ThreadMsg::Stop);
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

    impl Drop for SmtcSession {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }

    fn get_smtc() -> Option<SystemMediaTransportControls> {
        if let Ok(smtc) = SystemMediaTransportControls::GetForCurrentView() {
            return Some(smtc);
        }
        let hwnd: HWND = unsafe { GetConsoleWindow() };
        if hwnd.0.is_null() {
            return None;
        }
        let interop: ISystemMediaTransportControlsInterop = unsafe {
            RoGetActivationFactory(&HSTRING::from("Windows.Media.SystemMediaTransportControls"))
        }
        .ok()?;
        unsafe { interop.GetForWindow(hwnd) }.ok()
    }

    fn ms_ticks(ms: u64) -> i64 {
        let clamped = ms.min((i64::MAX / 10_000) as u64);
        (clamped as i64) * 10_000
    }

    fn playback_status(pb: MediaPlayback) -> MediaPlaybackStatus {
        match pb {
            MediaPlayback::Playing => MediaPlaybackStatus::Playing,
            MediaPlayback::Paused => MediaPlaybackStatus::Paused,
            MediaPlayback::Stopped => MediaPlaybackStatus::Stopped,
        }
    }

    fn build_thumbnail(path: &Path) -> Option<RandomAccessStreamReference> {
        if !path.is_file() {
            return None;
        }
        let hpath = HSTRING::from(path.to_string_lossy().as_ref());
        let file = StorageFile::GetFileFromPathAsync(&hpath).ok()?.get().ok()?;
        RandomAccessStreamReference::CreateFromFile(&file).ok()
    }

    fn push_timeline(
        smtc: &SystemMediaTransportControls,
        snapshot: &MediaSnapshot,
        now_ms: u64,
    ) -> bool {
        let Ok(props) = SystemMediaTransportControlsTimelineProperties::new() else {
            return false;
        };
        let duration = snapshot.duration_ms;
        let position = effective_position_ms(snapshot, now_ms).min(if duration > 0 {
            duration
        } else {
            u64::MAX
        });
        let pos_ticks = ms_ticks(position);
        let dur_ticks = ms_ticks(duration);
        if props.SetStartTime(TimeSpan { Duration: 0 }).is_err()
            || props
                .SetEndTime(TimeSpan {
                    Duration: dur_ticks,
                })
                .is_err()
            || props.SetMinSeekTime(TimeSpan { Duration: 0 }).is_err()
            || props
                .SetMaxSeekTime(TimeSpan {
                    Duration: dur_ticks,
                })
                .is_err()
            || props
                .SetPosition(TimeSpan {
                    Duration: pos_ticks,
                })
                .is_err()
        {
            return false;
        }
        smtc.UpdateTimelineProperties(&props).is_ok()
    }

    #[allow(clippy::type_complexity)]
    fn run_thread(
        rx: Receiver<ThreadMsg>,
        ready_tx: Sender<bool>,
        command_tx: Sender<MediaCommand>,
    ) {
        let com_guard = if ComGuard::init() {
            Some(ComGuard)
        } else {
            None
        };
        let Some(smtc) = get_smtc() else {
            let _ = ready_tx.send(false);
            return;
        };
        let _ = smtc.SetIsEnabled(true);
        let _ = smtc.SetIsPlayEnabled(true);
        let _ = smtc.SetIsPauseEnabled(true);
        let _ = smtc.SetIsStopEnabled(true);
        let _ = smtc.SetIsNextEnabled(true);
        let _ = smtc.SetIsPreviousEnabled(true);

        let btn_tx = command_tx.clone();
        let btn_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            SystemMediaTransportControlsButtonPressedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args {
                let cmd = match args.Button() {
                    Ok(b) if b == SystemMediaTransportControlsButton::Play => {
                        Some(MediaCommand::Play)
                    }
                    Ok(b) if b == SystemMediaTransportControlsButton::Pause => {
                        Some(MediaCommand::Pause)
                    }
                    Ok(b) if b == SystemMediaTransportControlsButton::Stop => {
                        Some(MediaCommand::Stop)
                    }
                    Ok(b) if b == SystemMediaTransportControlsButton::Next => {
                        Some(MediaCommand::Next)
                    }
                    Ok(b) if b == SystemMediaTransportControlsButton::Previous => {
                        Some(MediaCommand::Previous)
                    }
                    _ => None,
                };
                if let Some(cmd) = cmd {
                    let _ = btn_tx.send(cmd);
                }
            }
            Ok(())
        });
        let btn_token = smtc.ButtonPressed(&btn_handler);

        let pos_handler = TypedEventHandler::<
            SystemMediaTransportControls,
            PlaybackPositionChangeRequestedEventArgs,
        >::new(move |_sender, args| {
            if let Some(args) = args
                && let Ok(ts) = args.RequestedPlaybackPosition()
            {
                let ms = (ts.Duration.max(0) / 10_000) as u64;
                let _ = command_tx.send(MediaCommand::SeekToMs(ms));
            }
            Ok(())
        });
        let pos_token = smtc.PlaybackPositionChangeRequested(&pos_handler).ok();
        let Ok(btn_token) = btn_token else {
            if let Some(token) = &pos_token {
                let _ = smtc.RemovePlaybackPositionChangeRequested(*token);
            }
            let _ = smtc.SetIsEnabled(false);
            let _ = ready_tx.send(false);
            drop(com_guard);
            return;
        };
        if ready_tx.send(true).is_err() {
            let _ = smtc.RemoveButtonPressed(btn_token);
            if let Some(token) = &pos_token {
                let _ = smtc.RemovePlaybackPositionChangeRequested(*token);
            }
            let _ = smtc.SetIsEnabled(false);
            return;
        }

        let Ok(updater) = smtc.DisplayUpdater() else {
            let _ = smtc.RemoveButtonPressed(btn_token);
            if let Some(token) = &pos_token {
                let _ = smtc.RemovePlaybackPositionChangeRequested(*token);
            }
            let _ = smtc.SetIsEnabled(false);
            return;
        };
        let _ = updater.SetType(MediaPlaybackType::Music);

        let mut last_snapshot: Option<MediaSnapshot> = None;
        let mut last_cover: Option<Option<PathBuf>> = None;
        let mut last_timeline_pos: u64 = 0;
        let mut last_timeline_push = Instant::now() - Duration::from_secs(10);

        'outer: loop {
            let first = match rx.recv_timeout(LOOP_TICK) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break 'outer,
            };
            let mut next = match first {
                ThreadMsg::Update(snap) => snap,
                ThreadMsg::Stop => break 'outer,
            };
            loop {
                match rx.try_recv() {
                    Ok(ThreadMsg::Update(snap)) => next = snap,
                    Ok(ThreadMsg::Stop) | Err(mpsc::TryRecvError::Disconnected) => break 'outer,
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }

            let metadata_changed = match &last_snapshot {
                Some(prev) => {
                    prev.title != next.title
                        || prev.artist != next.artist
                        || prev.album != next.album
                        || prev.duration_ms != next.duration_ms
                }
                None => true,
            };
            let cover_changed = last_cover.as_ref() != Some(&next.cover_path);
            let playback_changed = last_snapshot
                .as_ref()
                .map(|prev| prev.playback != next.playback)
                .unwrap_or(true);

            if playback_changed {
                let _ = smtc.SetPlaybackStatus(playback_status(next.playback));
            }
            if metadata_changed || cover_changed {
                if let Ok(props) = updater.MusicProperties() {
                    let _ = props.SetTitle(&HSTRING::from(next.title.as_str()));
                    let _ = props.SetArtist(&HSTRING::from(next.artist.as_str()));
                    let _ = props.SetAlbumTitle(&HSTRING::from(next.album.as_str()));
                    let _ = props.SetAlbumArtist(&HSTRING::from(next.artist.as_str()));
                }
                if cover_changed {
                    match next.cover_path.as_deref().and_then(build_thumbnail) {
                        Some(thumb) => {
                            let _ = updater.SetThumbnail(&thumb);
                        }
                        None => {
                            let _ = updater.SetThumbnail(None::<&RandomAccessStreamReference>);
                        }
                    }
                    last_cover = Some(next.cover_path.clone());
                }
                let _ = updater.Update();
            }

            let now_ms = unix_time_ms();
            let jump = next.position_ms.abs_diff(last_timeline_pos) > 1_500;
            let periodic = next.playback == MediaPlayback::Playing
                && last_timeline_push.elapsed() >= Duration::from_secs(2);
            if (metadata_changed || jump || periodic) && push_timeline(&smtc, &next, now_ms) {
                last_timeline_pos = next.position_ms;
                last_timeline_push = Instant::now();
            }
            last_snapshot = Some(next);
        }

        let _ = smtc.RemoveButtonPressed(btn_token);
        if let Some(token) = pos_token {
            let _ = smtc.RemovePlaybackPositionChangeRequested(token);
        }
        let _ = updater.ClearAll();
        let _ = updater.Update();
        let _ = smtc.SetIsEnabled(false);
        drop(com_guard);
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::mpsc::Sender;

    use crate::media::{MediaCommand, MediaSnapshot};

    /// SMTC stub on non-Windows platforms; `start` always returns `Ok(None)`.
    #[derive(Debug)]
    pub struct SmtcSession;

    impl SmtcSession {
        /// SMTC is only available on Windows; always returns `Ok(None)`.
        pub fn start(_command_tx: Sender<MediaCommand>) -> Result<Option<Self>, String> {
            Ok(None)
        }

        /// No-op on non-Windows platforms.
        pub fn update(&self, _snapshot: &MediaSnapshot) {}

        /// No-op on non-Windows platforms.
        pub fn shutdown(self) {}
    }
}

pub use imp::SmtcSession;

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    #[test]
    fn smtc_unavailable_off_windows_returns_none() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let session = super::SmtcSession::start(tx).expect("non-Windows start is Ok");
        assert!(session.is_none());
    }
}
