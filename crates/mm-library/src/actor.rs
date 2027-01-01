//! Actor facade: one worker thread owns the [Library] (and therefore the
//! rusqlite connection); the TUI and audio threads talk to it through a
//! [LibraryHandle] that is `Send + Sync + Clone`.
//!
//! Every handle call is a bounded channel round-trip: the worker answers within
//! [CALL_TIMEOUT], otherwise the caller gets `MError::Other("library worker did not
//! answer")`. Nothing here panics when the worker is gone — calls simply fail.
//!
//! ```no_run
//! # use mm_core::{AppPaths, LibrarySettings};
//! # use mm_library::{LibraryWorker, TrackQuery};
//! # fn demo() -> mm_core::Result<()> {
//! let paths = AppPaths::discover();
//! let (lib, events) = LibraryWorker::spawn(&paths, LibrarySettings::default())?;
//! let _ = lib.tracks(TrackQuery::new())?;
//! drop(events);
//! Ok(())
//! # }
//! ```

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use mm_core::{
    AppPaths, Config, LibrarySettings, MError, Playlist, Result, Track, TrackId, TrackTarget,
};

use crate::backup::{ImportOutcome, RestoreReport};
use crate::library::{IncrementalReport, Library, PruneReport};
use crate::lyric_prefs::LyricChoiceRecord;
use crate::playlists;
use crate::query::{AlbumEntry, ArtistEntry, LibraryStats, TrackQuery};
use crate::resume::ResumeBucket;
use crate::scanner::{ScanProgress, ScanReport};
use crate::time;
use crate::watcher::{ChangeSet, WatchEvent, Watcher};

/// How long a handle call waits for the worker before giving up.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long [LibraryHandle::is_alive] waits for a ping.
pub const PING_TIMEOUT: Duration = Duration::from_millis(500);

const DEAD: &str = "library worker is not running";
const NO_ANSWER: &str = "library worker did not answer";

/// Event pushed by the worker towards the UI.
#[derive(Debug, Clone)]
pub enum LibEvent {
    /// Scan progress tick.
    Scan(ScanProgress),
    /// A scan finished.
    ScanDone(ScanReport),
    /// A scan failed before producing its final report.
    ScanFailed(String),
    /// A debounced filesystem change.
    Watch(WatchEvent),
    /// A watched batch was written to the database.
    Indexed(IncrementalReport),
    /// A background watcher failure.
    Error(String),
}

/// Work sent to the worker thread.
type Job = Box<dyn FnOnce(&mut Library) + Send>;

enum Cmd {
    Job(Job),
    Scan(Vec<PathBuf>),
    /// A scan finished on its own thread; run a queued request if any.
    ScanFinished,
    #[cfg(test)]
    TestScan {
        roots: Vec<PathBuf>,
        delay: Duration,
    },
    Watch {
        roots: Vec<PathBuf>,
        reply: Sender<Result<()>>,
    },
    WatchBatch(ChangeSet),
    Ping(Sender<()>),
    Shutdown,
}

/// Builder for a worker plus handle. Never stored in app state.
pub struct LibraryWorker;

impl LibraryWorker {
    /// Open the library and start the worker thread.
    pub fn spawn(
        paths: &AppPaths,
        settings: LibrarySettings,
    ) -> Result<(LibraryHandle, Receiver<LibEvent>)> {
        let (handle, events, _alive) = Self::spawn_monitored(paths, settings)?;
        Ok((handle, events))
    }

    /// Like [LibraryWorker::spawn], but also returns a flag the worker clears on
    /// exit so callers (and tests) can observe shutdown.
    pub fn spawn_monitored(
        paths: &AppPaths,
        settings: LibrarySettings,
    ) -> Result<(LibraryHandle, Receiver<LibEvent>, Arc<AtomicBool>)> {
        let mut lib = Library::open(paths)?;
        lib.set_settings(settings);
        let (cmd_tx, cmd_rx) = unbounded::<Cmd>();
        let (event_tx, event_rx) = unbounded::<LibEvent>();
        let alive = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&alive);
        let worker_cmds = cmd_tx.clone();
        let thread = std::thread::Builder::new()
            .name("mm-library-worker".to_string())
            .spawn(move || run(lib, cmd_rx, worker_cmds, event_tx, flag))
            .map_err(|err| MError::other(format!("无法启动数据库线程：{err}")))?;
        let inner = Arc::new(Inner {
            cmds: cmd_tx,
            paths: paths.clone(),
            closed: AtomicBool::new(false),
            alive: Arc::clone(&alive),
            thread: Mutex::new(Some(thread)),
        });
        Ok((LibraryHandle { inner }, event_rx, alive))
    }
}

/// Shared state behind every handle clone.
struct Inner {
    cmds: Sender<Cmd>,
    paths: AppPaths,
    closed: AtomicBool,
    alive: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.cmds.send(Cmd::Shutdown);
        // The worker exits as soon as the command in flight finishes; the handle
        // is dropped (detached) so a long scan can never block the UI thread.
        if let Ok(mut slot) = self.thread.lock() {
            slot.take();
        }
    }
}

/// `Send + Sync + Clone` proxy for the library worker thread.
#[derive(Clone)]
pub struct LibraryHandle {
    inner: Arc<Inner>,
}

impl LibraryHandle {
    /// Run `job` on the worker and wait for its answer.
    fn request<T, F>(&self, job: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Library) -> Result<T> + Send + 'static,
    {
        if self.inner.closed.load(Ordering::SeqCst) || !self.inner.alive.load(Ordering::SeqCst) {
            return Err(MError::other(DEAD));
        }
        let (tx, rx) = bounded::<Result<T>>(1);
        let cmd = Cmd::Job(Box::new(move |lib: &mut Library| {
            let out = job(lib);
            let _ = tx.send(out);
        }));
        self.inner.cmds.send(cmd).map_err(|_| MError::other(DEAD))?;
        match rx.recv_timeout(CALL_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(MError::other(NO_ANSWER)),
        }
    }

    /// Send a command that has no reply.
    fn fire(&self, cmd: Cmd) -> Result<()> {
        if self.inner.closed.load(Ordering::SeqCst) || !self.inner.alive.load(Ordering::SeqCst) {
            return Err(MError::other(DEAD));
        }
        self.inner.cmds.send(cmd).map_err(|_| MError::other(DEAD))
    }

    /// Tracks matching `q`.
    pub fn tracks(&self, q: TrackQuery) -> Result<Vec<Track>> {
        self.request(move |lib| lib.tracks(&q))
    }

    /// Number of tracks matching `q`.
    pub fn count(&self, q: TrackQuery) -> Result<usize> {
        self.request(move |lib| {
            lib.count_matching(&q)
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        })
    }

    /// Full-text search (CJK bigrams, FTS5, ranked LIKE fallback).
    pub fn search(&self, text: &str, limit: usize) -> Result<Vec<Track>> {
        let text = text.to_string();
        self.request(move |lib| lib.search(&text, limit))
    }

    /// Alias of [LibraryHandle::search], named after what the UI asks for.
    pub fn search_tracks(&self, text: &str, limit: usize) -> Result<Vec<Track>> {
        self.search(text, limit)
    }

    /// Albums for the browser pane.
    pub fn albums(&self) -> Result<Vec<AlbumEntry>> {
        self.request(|lib| lib.albums())
    }

    /// Tracks of one album.
    pub fn album_tracks(&self, album_id: i64) -> Result<Vec<Track>> {
        self.request(move |lib| lib.album_tracks(album_id))
    }

    /// Artists for the browser pane.
    pub fn artists(&self) -> Result<Vec<ArtistEntry>> {
        self.request(|lib| lib.artists())
    }

    /// Tracks of one artist.
    pub fn artist_tracks(&self, artist_id: i64) -> Result<Vec<Track>> {
        self.request(move |lib| lib.artist_tracks(artist_id))
    }

    /// Every playlist.
    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        self.request(|lib| lib.playlists())
    }

    /// Ordered tracks of one playlist.
    pub fn playlist_tracks(&self, id: i64) -> Result<Vec<Track>> {
        self.request(move |lib| lib.playlist_tracks(id))
    }

    /// Create a playlist and return its id.
    pub fn create_playlist(&self, name: &str) -> Result<i64> {
        let name = name.to_string();
        self.request(move |lib| lib.create_playlist(&name).map(|playlist| playlist.id))
    }

    /// Delete a playlist.
    pub fn delete_playlist(&self, id: i64) -> Result<()> {
        self.request(move |lib| lib.delete_playlist(id).map(|_| ()))
    }

    /// Rename a playlist (trimmed, unique per library).
    pub fn rename_playlist(&self, id: i64, name: &str) -> Result<()> {
        let name = name.to_string();
        self.request(move |lib| lib.rename_playlist(id, &name))
    }

    /// Append one track to a playlist.
    pub fn add_to_playlist(&self, playlist: i64, track: TrackId) -> Result<()> {
        self.request(move |lib| lib.add_to_playlist(playlist, &[track]).map(|_| ()))
    }

    /// Remove one track from a playlist.
    pub fn remove_from_playlist(&self, playlist: i64, track: TrackId) -> Result<()> {
        self.request(move |lib| lib.remove_from_playlist(playlist, &[track]).map(|_| ()))
    }

    /// Move one playlist item to a new index.
    pub fn move_playlist_item(&self, playlist: i64, from: usize, to: usize) -> Result<()> {
        self.request(move |lib| lib.move_playlist_item(playlist, from, to))
    }

    /// Apply a playlist choice only to the original track.
    pub fn add_to_playlist_checked(&self, playlist: i64, target: TrackTarget) -> Result<()> {
        self.request(move |lib| {
            lib.edit_track(&target, |tx, id| {
                playlists::add_to_playlist_conn(tx, playlist, &[id]).map(|_| ())
            })
        })
    }

    /// Confirm removal only if the selected row still belongs to the playlist.
    pub fn remove_from_playlist_checked(&self, playlist: i64, target: TrackTarget) -> Result<()> {
        self.request(move |lib| {
            lib.edit_track(&target, |tx, id| {
                if playlists::remove_from_playlist_conn(tx, playlist, &[id])? == 0 {
                    return Err(MError::other("曲目已不在该歌单中，请重新选择"));
                }
                Ok(())
            })
        })
    }

    /// Reject a move if a rescan changed the song at the source index.
    pub fn move_playlist_item_checked(
        &self,
        playlist: i64,
        target: TrackTarget,
        from: usize,
        to: usize,
    ) -> Result<()> {
        self.request(move |lib| {
            lib.edit_track(&target, |tx, id| {
                playlists::move_playlist_item_conn(tx, playlist, from, to, Some(id))
            })
        })
    }

    /// Toggle a favorite from a possibly stale UI row.
    pub fn toggle_favorite_checked(&self, target: TrackTarget) -> Result<bool> {
        self.request(move |lib| lib.edit_track(&target, playlists::toggle_favorite_conn))
    }

    /// Rate the track that was selected when the key was pressed.
    pub fn set_rating_checked(&self, target: TrackTarget, stars: u8) -> Result<()> {
        self.request(move |lib| {
            lib.edit_track(&target, |tx, id| playlists::set_rating_conn(tx, id, stars))
        })
    }

    /// Import a .m3u / .m3u8 / .pls file as a new local playlist.
    pub fn import_playlist_file(
        &self,
        file: PathBuf,
    ) -> Result<crate::playlist_import::ImportReport> {
        self.request(move |lib| lib.import_playlist_file(&file))
    }

    /// Export one local playlist to `.m3u8` / `.m3u` / `.pls` (PART-10).
    pub fn export_playlist_file(
        &self,
        playlist: i64,
        path: PathBuf,
        relative: bool,
    ) -> Result<crate::playlist_export::ExportReport> {
        self.request(move |lib| lib.export_playlist_file(playlist, &path, relative))
    }

    /// Atomically write tags to one local file and refresh its library row.
    pub fn edit_track_tags(&self, track: TrackId, edit: crate::tags::TagEdit) -> Result<Track> {
        self.request(move |lib| lib.edit_track_tags(track, &edit))
    }

    /// Toggle a favorite; returns the new state.
    pub fn toggle_favorite(&self, track: TrackId) -> Result<bool> {
        self.request(move |lib| lib.toggle_favorite(track))
    }

    /// Set the star rating (0-5).
    pub fn set_rating(&self, track: TrackId, stars: u8) -> Result<()> {
        self.request(move |lib| lib.set_rating(track, stars))
    }

    /// Bump the play count and add a history row (timestamped now).
    pub fn record_play(&self, track: TrackId) -> Result<()> {
        self.request(move |lib| lib.record_play(track, time::now_ms()))
    }

    /// Persist a batch of listening ledger deltas (M6-03).
    pub fn record_listening(&self, deltas: Vec<crate::listening::ListeningDelta>) -> Result<()> {
        self.request(move |lib| lib.record_listening(&deltas))
    }

    /// Aggregate listening statistics independent of play history (M6-03).
    pub fn listening_stats(
        &self,
        now_ms: i64,
        tz_offset_secs: i32,
    ) -> Result<crate::listening::ListeningStats> {
        self.request(move |lib| lib.listening_stats(now_ms, tz_offset_secs))
    }

    /// Atomically upsert matched provider tracks and link them into a playlist.
    pub fn commit_external_playlist(
        &self,
        target: crate::external_commit::ExternalPlaylistTarget,
        tracks: Vec<mm_core::RemoteTrack>,
    ) -> Result<crate::external_commit::ExternalPlaylistCommit> {
        self.request(move |lib| lib.commit_external_playlist(&target, &tracks))
    }

    /// Most recent plays, newest first (0 means the history cap).
    pub fn history(&self, limit: usize) -> Result<Vec<Track>> {
        self.request(move |lib| lib.history(limit))
    }

    /// Aggregate counts for the status bar.
    pub fn stats(&self) -> Result<LibraryStats> {
        self.request(|lib| lib.stats())
    }

    /// Insert or update a track by path, returning its id.
    pub fn upsert(&self, track: Track) -> Result<TrackId> {
        self.request(move |lib| {
            let mut track = track;
            lib.upsert_track(&mut track)
        })
    }

    /// Delete one track row.
    pub fn delete_track(&self, track: TrackId) -> Result<()> {
        self.request(move |lib| lib.delete_track(track).map(|_| ()))
    }

    /// Remove legacy rows whose format this build cannot decode from the
    /// library index only (files on disk stay untouched).
    pub fn remove_unsupported_from_index(&self) -> Result<u64> {
        self.request(|lib| lib.remove_unsupported_from_index())
    }

    /// Write a JSON backup into `paths.backup_dir()` with default settings.
    pub fn backup(&self) -> Result<PathBuf> {
        let dir = self.inner.paths.backup_dir();
        self.request(move |lib| {
            std::fs::create_dir_all(&dir)
                .map_err(|err| MError::other(format!("无法创建备份目录：{err}")))?;
            lib.backup_to(&dir)
        })
    }

    /// Merge a backup file back into the library.
    pub fn restore(&self, file: PathBuf) -> Result<RestoreReport> {
        self.request(move |lib| lib.restore_from(&file))
    }

    /// Merge a backup file and return its report plus the settings/roots the
    /// document carries (schema v2), so the app can apply them.
    pub fn import_backup_with(&self, file: PathBuf) -> Result<ImportOutcome> {
        self.request(move |lib| lib.import_backup_with(&file))
    }

    /// Same as [LibraryHandle::restore], named after the user-facing action.
    pub fn import_backup(&self, file: PathBuf) -> Result<RestoreReport> {
        self.request(move |lib| lib.import_backup(&file))
    }

    /// Write a schema v2 backup (user data + safe settings + library roots) into
    /// `paths.backup_dir()`.
    pub fn export_backup_with(&self, config: Config) -> Result<PathBuf> {
        let dir = self.inner.paths.backup_dir();
        self.request(move |lib| {
            std::fs::create_dir_all(&dir)
                .map_err(|err| MError::other(format!("无法创建备份目录：{err}")))?;
            lib.export_backup_with(&dir, &config)
        })
    }

    /// Write a backup into `paths.backup_dir()` with default settings (alias of
    /// [LibraryHandle::backup]); prefer [LibraryHandle::export_backup_with].
    pub fn export_backup(&self) -> Result<PathBuf> {
        self.request(|lib| {
            let dir = lib.paths().backup_dir();
            std::fs::create_dir_all(&dir)
                .map_err(|err| MError::other(format!("无法创建备份目录：{err}")))?;
            lib.export_backup(&dir)
        })
    }

    /// Validate a backup file without importing it.
    pub fn preview_backup(&self, file: PathBuf) -> Result<crate::backup::Backup> {
        self.request(move |lib| lib.preview_backup(&file))
    }

    /// Delete rows whose file disappeared from `roots` (all configured roots
    /// when empty) and clean up orphaned album/artist rows.
    pub fn prune_missing(&self, roots: Vec<PathBuf>) -> Result<PruneReport> {
        self.request(move |lib| lib.prune_missing(&roots))
    }

    /// Index one debounced batch of filesystem changes.
    pub fn apply_changes(&self, changes: ChangeSet) -> Result<IncrementalReport> {
        self.request(move |lib| lib.apply_changes(&changes))
    }

    /// Cached embedded lyrics of a local track (`None` = not indexed,
    /// `Some("")` = indexed with no embedded tag).
    pub fn cached_embedded_lyrics(&self, track: TrackId) -> Result<Option<String>> {
        self.request(move |lib| lib.cached_embedded_lyrics(track))
    }

    /// Store the extracted embedded lyric text (empty string = indexed none).
    pub fn cache_embedded_lyrics(&self, track: TrackId, text: String) -> Result<()> {
        self.request(move |lib| lib.cache_embedded_lyrics(track, &text))
    }

    /// Per-track lyric offset for `track_key` (lyric preference kv, M5-04).
    pub fn get_track_lyric_offset(&self, track_key: &str) -> Result<Option<i32>> {
        let key = track_key.to_string();
        self.request(move |lib| lib.get_track_lyric_offset(&key))
    }

    /// Persist a per-track lyric offset.
    pub fn set_track_lyric_offset(&self, track_key: &str, offset_ms: i32) -> Result<()> {
        let key = track_key.to_string();
        self.request(move |lib| lib.set_track_lyric_offset(&key, offset_ms))
    }

    /// Clear a per-track lyric offset.
    pub fn clear_track_lyric_offset(&self, track_key: &str) -> Result<()> {
        let key = track_key.to_string();
        self.request(move |lib| lib.clear_track_lyric_offset(&key))
    }

    /// Remembered manual lyric choice for `track_key` (M5-03).
    pub fn get_lyric_choice(&self, track_key: &str) -> Result<Option<LyricChoiceRecord>> {
        let key = track_key.to_string();
        self.request(move |lib| lib.get_lyric_choice(&key))
    }

    /// Persist a manual lyric choice for `track_key`.
    pub fn set_lyric_choice(&self, track_key: &str, choice: &LyricChoiceRecord) -> Result<()> {
        let key = track_key.to_string();
        let choice = choice.clone();
        self.request(move |lib| lib.set_lyric_choice(&key, &choice))
    }

    /// Forget the manual lyric choice for `track_key` (restore auto matching).
    pub fn clear_lyric_choice(&self, track_key: &str) -> Result<()> {
        let key = track_key.to_string();
        self.request(move |lib| lib.clear_lyric_choice(&key))
    }

    /// All saved multi-bucket resume positions, newest first (M5-08).
    pub fn get_resume_buckets(&self) -> Result<Vec<ResumeBucket>> {
        self.request(|lib| lib.get_resume_buckets())
    }

    /// Insert or update one resume bucket.
    pub fn save_resume_bucket(&self, bucket: &ResumeBucket) -> Result<()> {
        let bucket = bucket.clone();
        self.request(move |lib| lib.save_resume_bucket(&bucket))
    }

    /// Delete one resume bucket by context storage key.
    pub fn delete_resume_bucket(&self, context_storage_key: &str) -> Result<()> {
        let key = context_storage_key.to_string();
        self.request(move |lib| lib.delete_resume_bucket(&key))
    }

    /// Re-read every existing local track's embedded lyrics into the cache.
    pub fn reindex_embedded_lyrics(&self) -> Result<usize> {
        self.request(|lib| lib.reindex_embedded_lyrics())
    }

    /// Re-extract one track's embedded lyrics after its tag was edited.
    pub fn refresh_embedded_lyrics(&self, track: TrackId) -> Result<()> {
        self.request(move |lib| lib.refresh_embedded_lyrics(track))
    }

    /// Background variant of [`LibraryHandle::reindex_embedded_lyrics`]: the job
    /// is queued behind the current worker task and the caller returns at once.
    pub fn reindex_embedded_lyrics_async(&self) -> Result<()> {
        self.fire(Cmd::Job(Box::new(|lib: &mut Library| {
            match lib.reindex_embedded_lyrics() {
                Ok(indexed) => tracing::info!(tracks = indexed, "embedded lyrics cache reindexed"),
                Err(err) => tracing::warn!(error = %err, "embedded lyrics reindex failed"),
            }
        })))
    }

    /// Replace the worker's settings snapshot so changes made in the Settings
    /// screen (hidden files, symlinks, minimum length, prune, embedded lyrics)
    /// apply to the next scan or watched-path ingest without a restart.
    ///
    /// Synchronous: the job runs on the worker before the next scan or watch
    /// batch, so a caller that changes settings and then triggers a scan sees
    /// the new snapshot.
    pub fn set_settings(&self, settings: LibrarySettings) -> Result<()> {
        let settings = Box::new(settings);
        self.request(move |lib| {
            lib.set_settings(*settings);
            Ok(())
        })
    }

    /// Start a scan; progress arrives as [LibEvent::Scan], followed by
    /// [LibEvent::ScanDone] or [LibEvent::ScanFailed].
    pub fn scan(&self, roots: Vec<PathBuf>) {
        let _ = self.fire(Cmd::Scan(roots));
    }

    /// Start (or restart) the debounced watcher over `roots`.
    pub fn start_watch(&self, roots: Vec<PathBuf>) -> Result<()> {
        if self.inner.closed.load(Ordering::SeqCst) || !self.inner.alive.load(Ordering::SeqCst) {
            return Err(MError::other(DEAD));
        }
        let (tx, rx) = bounded::<Result<()>>(1);
        self.inner
            .cmds
            .send(Cmd::Watch { roots, reply: tx })
            .map_err(|_| MError::other(DEAD))?;
        match rx.recv_timeout(CALL_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(MError::other(NO_ANSWER)),
        }
    }

    /// Ask the worker to stop; later calls fail with an error.
    pub fn shutdown(&self) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.inner.cmds.send(Cmd::Shutdown);
    }

    /// True while the worker thread answers pings.
    pub fn is_alive(&self) -> bool {
        if self.inner.closed.load(Ordering::SeqCst) || !self.inner.alive.load(Ordering::SeqCst) {
            return false;
        }
        let (tx, rx) = bounded::<()>(1);
        if self.inner.cmds.send(Cmd::Ping(tx)).is_err() {
            return false;
        }
        rx.recv_timeout(PING_TIMEOUT).is_ok()
    }
}

/// Worker main loop: owns the library until shutdown or channel close.
fn run(
    mut lib: Library,
    cmds: Receiver<Cmd>,
    cmd_tx: Sender<Cmd>,
    events: Sender<LibEvent>,
    alive: Arc<AtomicBool>,
) {
    let mut watch_stop: Option<Arc<AtomicBool>> = None;
    let mut watch_thread: Option<JoinHandle<()>> = None;
    let mut scan_running = false;
    let mut pending_scan: Option<Vec<PathBuf>> = None;
    while let Ok(cmd) = cmds.recv() {
        match cmd {
            Cmd::Shutdown => break,
            Cmd::Job(job) => job(&mut lib),
            Cmd::Ping(reply) => {
                let _ = reply.send(());
            }
            Cmd::Scan(roots) => {
                if scan_running {
                    pending_scan = Some(roots);
                } else {
                    scan_running = start_scan(&lib, roots, &events, &cmd_tx, Duration::ZERO);
                }
            }
            Cmd::ScanFinished => {
                scan_running = pending_scan
                    .take()
                    .is_some_and(|roots| start_scan(&lib, roots, &events, &cmd_tx, Duration::ZERO));
            }
            #[cfg(test)]
            Cmd::TestScan { roots, delay } => {
                if scan_running {
                    pending_scan = Some(roots);
                } else {
                    scan_running = start_scan(&lib, roots, &events, &cmd_tx, delay);
                }
            }
            Cmd::WatchBatch(changes) => match lib.apply_changes(&changes) {
                Ok(report) => {
                    let _ = events.try_send(LibEvent::Indexed(report));
                }
                Err(err) => {
                    let _ = events.try_send(LibEvent::Error(err.to_string()));
                }
            },
            Cmd::Watch { roots, reply } => {
                // Tear the previous watch down before starting a new one.
                stop_watch(&mut watch_stop, &mut watch_thread);
                // The watcher's extension filter is case-insensitive on the file
                // extension, so it must receive normalised entries (lowercase, no
                // leading dot) exactly like the scanner does.
                let extensions = Some(crate::scanner::normalised_extensions(lib.settings()))
                    .filter(|list: &Vec<String>| !list.is_empty());
                match Watcher::watch_with(&roots, extensions, crate::watcher::DEFAULT_DEBOUNCE) {
                    Ok(mut new_watcher) => {
                        let stop = Arc::new(AtomicBool::new(false));
                        let relay_stop = Arc::clone(&stop);
                        let relay_events = events.clone();
                        let relay_cmds = cmd_tx.clone();
                        let relay = std::thread::Builder::new()
                            .name("mm-library-watch-relay".to_string())
                            .spawn(move || {
                                while !relay_stop.load(Ordering::Relaxed) {
                                    let Some(changes) =
                                        new_watcher.recv_changes(Duration::from_millis(250))
                                    else {
                                        continue;
                                    };
                                    // Keep the per-path event stream for the UI...
                                    for event in changes.events() {
                                        let _ =
                                            relay_events.try_send(LibEvent::Watch(event.clone()));
                                    }
                                    // ...and let the worker write the batch to SQLite.
                                    if relay_cmds.send(Cmd::WatchBatch(changes)).is_err() {
                                        break;
                                    }
                                }
                                new_watcher.stop();
                            });
                        match relay {
                            Ok(handle) => {
                                watch_thread = Some(handle);
                                watch_stop = Some(stop);
                                let _ = reply.send(Ok(()));
                            }
                            Err(err) => {
                                let _ = reply.send(Err(MError::other(format!(
                                    "无法启动监视转发线程：{err}"
                                ))));
                            }
                        }
                    }
                    Err(err) => {
                        let _ = reply.send(Err(err));
                    }
                }
            }
        }
    }
    stop_watch(&mut watch_stop, &mut watch_thread);
    alive.store(false, Ordering::SeqCst);
}

/// Run a scan on its own thread and SQLite connection so UI queries and
/// watch batches do not queue behind a large folder tree.
///
/// WAL mode plus the busy timeout lets the worker keep reading while the scan
/// writes; progress and completion still arrive as [LibEvent] events. A scan
/// requested while one is running is remembered (latest roots win) and starts
/// as soon as the current one finishes.
fn start_scan(
    lib: &Library,
    roots: Vec<PathBuf>,
    events: &Sender<LibEvent>,
    cmd_tx: &Sender<Cmd>,
    delay: Duration,
) -> bool {
    let paths = lib.paths().clone();
    let settings = lib.settings().clone();
    let events = events.clone();
    let fail_events = events.clone();
    let cmds = cmd_tx.clone();
    let spawned = std::thread::Builder::new()
        .name("mm-library-scan".to_string())
        .spawn(move || {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let result = Library::open(&paths).and_then(|mut scan_lib| {
                scan_lib.set_settings(settings);
                scan_lib.scan(&roots, &|progress| {
                    let _ = events.try_send(LibEvent::Scan(progress));
                })
            });
            let terminal = match result {
                Ok(report) => LibEvent::ScanDone(report),
                Err(err) => LibEvent::ScanFailed(err.to_string()),
            };
            let _ = events.try_send(terminal);
            let _ = cmds.send(Cmd::ScanFinished);
        });
    match spawned {
        Ok(_) => true,
        Err(err) => {
            let _ = fail_events.try_send(LibEvent::ScanFailed(format!("无法启动扫描线程：{err}")));
            false
        }
    }
}

/// Ask the watch relay thread to finish and wait for it.
fn stop_watch(stop: &mut Option<Arc<AtomicBool>>, thread: &mut Option<JoinHandle<()>>) {
    if let Some(flag) = stop.take() {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(handle) = thread.take() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::at(dir.path());
        paths.ensure().expect("paths");
        (dir, paths)
    }

    fn track(name: &str, title: &str) -> Track {
        let mut track = Track::local(Path::new(&format!("C:/Music/{name}.flac")));
        track.title = title.to_string();
        track.artist = "周杰伦".to_string();
        track.album_artist = "周杰伦".to_string();
        track.album = "叶惠美".to_string();
        track.duration_ms = 200_000;
        track
    }

    fn write_wav(path: &Path, seconds: u32) {
        const RATE: u32 = 8_000;
        let data_len = RATE * seconds * 2;
        let mut bytes: Vec<u8> = Vec::new();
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

    #[test]
    fn round_trips_tracks_search_and_albums() {
        let (_dir, paths) = temp_paths();
        let (lib, _events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        for (index, title) in ["晴天", "七里香", "Sunny Day"].iter().enumerate() {
            let id = lib
                .upsert(track(&format!("t{index}"), title))
                .expect("upsert");
            assert!(id.is_persisted());
        }
        assert_eq!(lib.tracks(TrackQuery::new()).expect("tracks").len(), 3);
        assert_eq!(lib.count(TrackQuery::new()).expect("count"), 3);
        assert_eq!(lib.search("晴天", 10).expect("search").len(), 1);
        assert_eq!(lib.search("周杰伦", 10).expect("search artist").len(), 3);
        let albums = lib.albums().expect("albums");
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].track_count, 3);
        assert_eq!(
            lib.album_tracks(albums[0].id).expect("album tracks").len(),
            3
        );
        let artists = lib.artists().expect("artists");
        assert_eq!(artists.len(), 1);
        assert_eq!(
            lib.artist_tracks(artists[0].id)
                .expect("artist tracks")
                .len(),
            3
        );
        assert_eq!(lib.stats().expect("stats").tracks, 3);
        lib.shutdown();
    }

    #[test]
    fn checked_playlist_edits_require_the_original_track_and_position() {
        let (_dir, paths) = temp_paths();
        let (lib, _events) = LibraryWorker::spawn(&paths, LibrarySettings::default()).unwrap();
        let list = lib.create_playlist("selected").unwrap();
        let mut first = track("a", "A");
        first.id = lib.upsert(first.clone()).unwrap();
        let target = TrackTarget::of(&first).unwrap();
        lib.add_to_playlist_checked(list, target.clone()).unwrap();
        let second = lib.upsert(track("b", "B")).unwrap();
        lib.add_to_playlist(list, second).unwrap();
        lib.move_playlist_item_checked(list, target.clone(), 0, 1)
            .unwrap();
        assert!(
            lib.move_playlist_item_checked(list, target.clone(), 0, 1)
                .is_err()
        );
        let rows = lib.playlist_tracks(list).unwrap();
        assert_eq!((rows[0].id, rows[1].id), (second, first.id));

        lib.remove_from_playlist_checked(list, target.clone())
            .unwrap();
        assert!(
            lib.remove_from_playlist_checked(list, target.clone())
                .is_err()
        );
        // An edited CUE may keep the same synthetic path and id but point
        // to a different sheet. Its old picker must no longer apply.
        first.cue_path = Some("changed.cue".into());
        assert_eq!(lib.upsert(first.clone()).unwrap(), first.id);
        assert!(lib.add_to_playlist_checked(list, target).is_err());
        assert_eq!(lib.playlist_tracks(list).unwrap().len(), 1);
        lib.shutdown();
    }

    #[test]
    fn playlist_crud_through_the_handle() {
        let (_dir, paths) = temp_paths();
        let (lib, _events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        let a = lib.upsert(track("a", "A")).expect("a");
        let b = lib.upsert(track("b", "B")).expect("b");
        let playlist = lib.create_playlist("通勤").expect("create");
        assert!(playlist > 0);
        lib.add_to_playlist(playlist, a).expect("add a");
        lib.add_to_playlist(playlist, b).expect("add b");
        assert_eq!(lib.playlist_tracks(playlist).expect("tracks").len(), 2);
        assert_eq!(lib.playlists().expect("list").len(), 1);
        lib.remove_from_playlist(playlist, a).expect("remove");
        let left = lib.playlist_tracks(playlist).expect("tracks");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].title, "B");
        lib.add_to_playlist(playlist, a).expect("re-add");
        lib.move_playlist_item(playlist, 1, 0).expect("move");
        let ordered = lib.playlist_tracks(playlist).expect("tracks");
        assert_eq!(ordered[0].title, "A");
        lib.delete_playlist(playlist).expect("delete");
        assert!(lib.playlists().expect("list").is_empty());
        lib.shutdown();
    }

    #[test]
    fn favorite_toggle_flips_back_and_forth() {
        let (_dir, paths) = temp_paths();
        let (lib, _events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        let id = lib.upsert(track("fav", "Fav")).expect("upsert");
        assert!(lib.toggle_favorite(id).expect("on"));
        assert!(!lib.toggle_favorite(id).expect("off"));
        lib.set_rating(id, 4).expect("rate");
        lib.record_play(id).expect("play");
        assert_eq!(lib.history(10).expect("history").len(), 1);
        lib.shutdown();
    }

    #[test]
    fn scan_reports_progress_and_completion() {
        let (dir, paths) = temp_paths();
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("mkdir");
        write_wav(&music.join("one.wav"), 1);
        let settings = LibrarySettings {
            min_duration_secs: 0,
            ..LibrarySettings::default()
        };
        let (lib, events) = LibraryWorker::spawn(&paths, settings).expect("spawn");
        lib.scan(vec![music]);
        let mut progress = 0usize;
        let mut done = None;
        for _ in 0..64 {
            match events.recv_timeout(Duration::from_secs(20)) {
                Ok(LibEvent::Scan(_)) => progress += 1,
                Ok(LibEvent::ScanDone(report)) => {
                    done = Some(report);
                    break;
                }
                Ok(_) => {}
                Err(err) => panic!("no scan events: {err}"),
            }
        }
        let report = done.expect("ScanDone");
        assert!(progress >= 1, "at least one progress event");
        assert_eq!(report.indexed, 1);
        assert_eq!(lib.count(TrackQuery::new()).expect("count"), 1);
        lib.shutdown();
    }

    #[test]
    fn failed_scan_reports_failure_and_allows_a_retry() {
        let (dir, paths) = temp_paths();
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).unwrap();
        write_wav(&music.join("retry.wav"), 6);
        let (lib, events) = LibraryWorker::spawn(&paths, LibrarySettings::default()).unwrap();
        // Force a fatal scan setup error without relying on OS permissions.
        let covers = paths.covers_dir();
        std::fs::remove_dir(&covers).unwrap();
        std::fs::write(&covers, b"not a directory").unwrap();
        lib.scan(vec![music.clone()]);
        let timeout = Duration::from_secs(10);
        assert!(matches!(
            events.recv_timeout(timeout).unwrap(),
            LibEvent::ScanFailed(message) if !message.is_empty()
        ));

        std::fs::remove_file(covers).unwrap();
        lib.scan(vec![music]);
        loop {
            match events.recv_timeout(timeout).unwrap() {
                LibEvent::Scan(_) => continue,
                LibEvent::ScanDone(report) => {
                    assert_eq!(report.added, 1);
                    break;
                }
                event => panic!("unexpected retry event {event:?}"),
            }
        }
        lib.shutdown();
    }

    #[test]
    fn a_long_scan_does_not_block_other_requests() {
        let (dir, paths) = temp_paths();
        let music = dir.path().join("music");
        std::fs::create_dir_all(&music).expect("mkdir");
        let (lib, events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        let started = std::time::Instant::now();
        lib.inner
            .cmds
            .send(Cmd::TestScan {
                roots: vec![music],
                delay: Duration::from_millis(800),
            })
            .expect("send scan");
        let stats = lib.stats().expect("a query must not wait for the scan");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(600),
            "stats waited {elapsed:?} behind the scan"
        );
        assert_eq!(stats.tracks, 0);
        let mut done = false;
        for _ in 0..8 {
            match events.recv_timeout(Duration::from_secs(5)) {
                Ok(LibEvent::ScanDone(_)) => {
                    done = true;
                    break;
                }
                Ok(_) => {}
                Err(err) => panic!("no scan completion: {err}"),
            }
        }
        assert!(done, "the scan still finishes after serving the query");
        lib.shutdown();
    }

    #[test]
    fn calls_after_shutdown_fail() {
        let (_dir, paths) = temp_paths();
        let (lib, _events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        assert!(lib.is_alive());
        lib.shutdown();
        assert!(!lib.is_alive());
        let err = lib.tracks(TrackQuery::new()).expect_err("must fail");
        assert!(err.to_string().contains("not running"), "{err}");
        assert!(lib.start_watch(vec![PathBuf::from("Z:/nope")]).is_err());
        // A clone stays dead as well.
        let clone = lib.clone();
        assert!(clone.stats().is_err());
    }

    #[test]
    fn dropping_the_last_handle_stops_the_worker() {
        let (_dir, paths) = temp_paths();
        let (lib, _events, alive) =
            LibraryWorker::spawn_monitored(&paths, LibrarySettings::default()).expect("spawn");
        let clone = lib.clone();
        drop(lib);
        assert!(alive.load(Ordering::SeqCst), "clone keeps the worker alive");
        assert!(clone.stats().is_ok());
        drop(clone);
        for _ in 0..100 {
            if !alive.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive.load(Ordering::SeqCst),
            "worker exited after last handle"
        );
    }

    #[test]
    fn backup_restore_and_watch_round_trip() {
        let (dir, paths) = temp_paths();
        let (lib, events) =
            LibraryWorker::spawn(&paths, LibrarySettings::default()).expect("spawn");
        let id = lib.upsert(track("b1", "Backup One")).expect("upsert");
        let playlist = lib.create_playlist("备份").expect("playlist");
        lib.add_to_playlist(playlist, id).expect("add");
        let file = lib.backup().expect("backup");
        assert!(file.exists());
        assert!(file.starts_with(paths.backup_dir()));
        let report = lib.restore(file).expect("restore");
        assert_eq!(report.missing, 0);
        assert!(report.playlists >= 1);

        let music = dir.path().join("watched");
        std::fs::create_dir_all(&music).expect("mkdir");
        lib.start_watch(vec![music.clone()]).expect("watch");
        std::fs::write(music.join("new.mp3"), b"id3").expect("write");
        let mut seen = false;
        for _ in 0..8 {
            match events.recv_timeout(Duration::from_secs(15)) {
                Ok(LibEvent::Watch(event)) => {
                    assert_eq!(event.label(), "新增");
                    seen = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(seen, "watcher event forwarded as LibEvent::Watch");
        lib.shutdown();
    }

    #[test]
    fn watched_files_are_indexed_without_a_rescan() {
        let (dir, paths) = temp_paths();
        let music = dir.path().join("watched");
        std::fs::create_dir_all(&music).expect("mkdir");
        let settings = LibrarySettings {
            min_duration_secs: 0,
            ..LibrarySettings::default()
        };
        let (lib, events) = LibraryWorker::spawn(&paths, settings).expect("spawn");
        lib.start_watch(vec![music.clone()]).expect("watch");
        write_wav(&music.join("dropped.wav"), 1);

        let mut indexed = None;
        for _ in 0..32 {
            match events.recv_timeout(Duration::from_secs(20)) {
                Ok(LibEvent::Indexed(report)) => {
                    indexed = Some(report);
                    break;
                }
                Ok(_) => {}
                Err(err) => panic!("no watch events: {err}"),
            }
        }
        let report = indexed.expect("Indexed event");
        assert_eq!(report.indexed, 1, "the dropped file was indexed");
        assert_eq!(lib.count(TrackQuery::new()).expect("count"), 1);
        lib.shutdown();
    }
}
