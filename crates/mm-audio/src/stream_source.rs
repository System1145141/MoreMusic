//! A [`MediaSource`] over a file that another thread is still writing.
//!
//! Online tracks are downloaded by the application into a cache file while playback starts. The
//! decoder therefore has to read a **file that keeps growing**: when it catches up with the bytes
//! that have arrived so far, it must wait for more instead of reporting end of stream, or symphonia
//! would stop at the first chunk.
//!
//! The download side owns a [`StreamProgress`] (published after every write) and the decoder side
//! reads through a [`GrowableFile`]:
//!
//! ```no_run
//! use std::sync::Arc;
//! use mm_audio::stream_source::{GrowableFile, StreamProgress};
//!
//! let progress: Arc<StreamProgress> = StreamProgress::new();
//! // download thread: ...
//! progress.set_len(64 * 1024);
//! progress.finish();
//! // decoding thread: ...
//! let file = GrowableFile::open(std::path::Path::new("/tmp/cache.part"), progress).unwrap();
//! ```
//!
//! ## Contract
//!
//! * Reading at the current end of a stream that is not finished **blocks** (it never returns
//!   `Ok(0)` early). A finished stream reports EOF, a failed one reports an error, and a stream
//!   that stops producing bytes entirely fails after [`STALL_TIMEOUT`] so the player thread can
//!   never wedge forever.
//! * Seeking is only allowed inside the bytes already published. `SeekFrom::End` is rejected
//!   until the download finished, because the final length is unknown before that.
//! * `is_seekable()` and `byte_len()` only become meaningful once the download finished.
//!
//! The file itself is opened read-only: the download thread creates and writes it.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use symphonia::core::io::MediaSource;

/// How long a single wait sleeps before the reader re-checks the shared state.
///
/// The condvar is signalled on every update, so this is only an upper bound: it doubles as the
/// timeout check for [`STALL_TIMEOUT`].
const WAIT_SLICE: Duration = Duration::from_millis(200);

/// Default longest a read stays blocked without a single new byte before it reports
/// [`io::ErrorKind::TimedOut`] (10 s, M5-07 stall detection).
///
/// A download that is merely slow keeps making progress and never hits this. It fires when the
/// download thread died without calling [`StreamProgress::fail`] or when the network stalled, so
/// the player can enter buffering wait and the app layer can re-resolve the stream URL.
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// The stall timeout starts as [`DEFAULT_STALL_TIMEOUT`]; [`StreamProgress::set_stall_timeout`]
/// overrides it for tests or tighter recovery budgets.
const STALL_TIMEOUT: Duration = DEFAULT_STALL_TIMEOUT;

/// Pure stall detector driven by explicit `Instant` values (unit-testable without sleeping).
///
/// Observes a monotonically increasing progress value (bytes written or playback position) and
/// reports stalled once it stops advancing for longer than `timeout`.
#[derive(Debug, Clone)]
pub struct StallDetector {
    timeout: Duration,
    last_activity: Instant,
    last_value: Option<u64>,
}

impl StallDetector {
    /// Create a detector that reports stalled after `timeout` without progress.
    pub fn new(timeout: Duration, now: Instant) -> Self {
        Self {
            timeout,
            last_activity: now,
            last_value: None,
        }
    }

    /// Record the current progress value at `now`; returns `true` when stalled.
    ///
    /// Any increase over the previous value resets the activity timer. A first observation seeds
    /// the value without counting as progress.
    pub fn observe(&mut self, now: Instant, value: u64) -> bool {
        match self.last_value {
            Some(prev) if value > prev => {
                self.last_value = Some(value);
                self.last_activity = now;
            }
            None => {
                self.last_value = Some(value);
                self.last_activity = now;
            }
            Some(_) => {}
        }
        now.saturating_duration_since(self.last_activity) >= self.timeout
    }

    /// True once `timeout` elapsed since the last observed progress at `now`.
    pub fn is_stalled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_activity) >= self.timeout
    }

    /// Reset the timer explicitly (e.g. after a recovery/re-fetch).
    pub fn reset(&mut self, now: Instant, value: u64) {
        self.last_activity = now;
        self.last_value = Some(value);
    }

    /// True when progress advanced between `from` and `to`.
    pub fn advanced(from: u64, to: u64) -> bool {
        to > from
    }
}

/// The failure slot, guarded by the same mutex the condvar waits on.
///
/// Keeping the message (and not just a flag) under this mutex is what makes the read side immune
/// to lost wakeups: a waiter re-checks the state while holding the lock, and a writer can only
/// notify after taking it.
#[derive(Debug, Default)]
struct Gate {
    failed: Option<String>,
    /// Where the downloader will move the finished file. Published **before** the first byte is
    /// written, so a reader can never see the growing file disappear without an alternative.
    final_path: Option<PathBuf>,
}

/// Progress of the download feeding a [`GrowableFile`].
///
/// Shared between the download thread (which publishes bytes) and the decoding thread (which
/// waits for them).
#[derive(Debug, Default)]
pub struct StreamProgress {
    /// Total number of bytes written to the file so far (monotonic).
    len: AtomicU64,
    /// Set once the download completed: the file will not grow any more.
    done: AtomicBool,
    /// Set once the download failed: reads must report an error.
    failed: AtomicBool,
    /// Failure message and condvar gate.
    gate: Mutex<Gate>,
    /// Per-stream stall timeout in milliseconds (defaults to `DEFAULT_STALL_TIMEOUT`).
    stall_timeout_ms: AtomicU64,
    /// Signalled after every state change.
    wake: Condvar,
}

#[allow(clippy::new_ret_no_self)] // the contract returns a ready-to-share `Arc`, not a bare value.
impl StreamProgress {
    /// Create a shared, empty progress slot.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Download thread: total bytes written to the file so far (**cumulative**, not a delta).
    pub fn set_len(&self, total: u64) {
        // A late writer must never shrink the published window.
        self.len.fetch_max(total, Ordering::AcqRel);
        self.wake_all();
    }

    /// Download completed: reads at the end return `Ok(0)`, and the source becomes seekable.
    pub fn finish(&self) {
        self.done.store(true, Ordering::Release);
        self.wake_all();
    }

    /// Download thread: announce the name the file will have once complete.
    ///
    /// Call this **before** the first byte is written. The downloader renames `<key>.part` to its
    /// final name when it is done; a download fast enough to finish before the decoder opened the
    /// `.part` file would otherwise leave the decoder with `NotFound` — which is exactly what
    /// happened on the first real-network run. With this published up front, [`GrowableFile::open`]
    /// can fall back to the finished file.
    pub fn set_final_path(&self, path: PathBuf) {
        {
            let mut gate = self.lock();
            gate.final_path = Some(path);
        }
        self.wake_all();
    }

    /// The final name of the file, when the downloader announced one.
    pub fn final_path(&self) -> Option<PathBuf> {
        self.lock().final_path.clone()
    }

    /// Override the stall timeout for this stream (clamped to 10 ms..=600 s).
    pub fn set_stall_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(10, 600_000) as u64;
        self.stall_timeout_ms.store(ms, Ordering::Relaxed);
    }

    /// Current stall timeout for this stream.
    pub fn stall_timeout(&self) -> Duration {
        let ms = self.stall_timeout_ms.load(Ordering::Relaxed);
        if ms == 0 {
            STALL_TIMEOUT
        } else {
            Duration::from_millis(ms)
        }
    }

    /// Download failed: reads return an [`io::Error`] instead of blocking.
    pub fn fail(&self, message: impl Into<String>) {
        {
            let mut gate = self.lock();
            if gate.failed.is_none() {
                gate.failed = Some(message.into());
            }
        }
        self.failed.store(true, Ordering::Release);
        self.wake_all();
    }

    /// Bytes published so far.
    #[allow(clippy::len_without_is_empty)] // not a collection: `is_empty` would be meaningless.
    pub fn len(&self) -> u64 {
        self.len.load(Ordering::Acquire)
    }

    /// True once [`StreamProgress::finish`] ran.
    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// True once [`StreamProgress::fail`] ran.
    pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Wait until at least `bytes` are published, or the stream ended (finished or failed).
    ///
    /// Returns whether the wait succeeded: `true` when enough data is available or nothing more
    /// will ever arrive, `false` on timeout. Callers that got `true` should still check
    /// [`StreamProgress::is_failed`].
    pub fn wait_for(&self, bytes: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut gate = self.lock();
        loop {
            if gate.failed.is_some() || self.is_done() || self.len() >= bytes {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, _) = self
                .wake
                .wait_timeout(gate, deadline - now)
                .unwrap_or_else(PoisonError::into_inner);
            gate = next;
        }
    }

    fn lock(&self) -> MutexGuard<'_, Gate> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notify waiters while holding the gate, so a waiter that already checked the state cannot
    /// miss the update.
    fn wake_all(&self) {
        let _gate = self.lock();
        self.wake.notify_all();
    }
}

/// A read-only handle to a file that is still being written by the download thread.
///
/// Implements [`Read`], [`Seek`] and [`MediaSource`] so symphonia can decode from it directly.
#[derive(Debug)]
pub struct GrowableFile {
    /// The file itself, opened read-only and never truncated.
    file: File,
    /// Published progress of the writer.
    progress: Arc<StreamProgress>,
    /// Our own read cursor (kept in step with the file cursor).
    pos: u64,
    /// When set, reads and seeks past the published window return
    /// `WouldBlock` immediately instead of waiting on the condvar (FIX-02).
    nonblocking: Arc<AtomicBool>,
}

impl GrowableFile {
    /// Open `path` read-only; never creates or truncates it (the download thread owns writing).
    ///
    /// If `path` is already gone because the downloader finished and renamed it, the file is
    /// opened under the name announced by [`StreamProgress::set_final_path`]. A download can beat
    /// the decoder to the rename (a 1 MB file over a fast line takes about a hundred milliseconds,
    /// less than it takes to spawn the player thread), and failing there would mean the very
    /// feature this module exists for never starts.
    pub fn open(path: &Path, progress: Arc<StreamProgress>) -> io::Result<Self> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match progress
                    .final_path()
                    .filter(|final_path| final_path.exists())
                {
                    Some(final_path) => File::open(final_path)?,
                    None => return Err(error),
                }
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            file,
            progress,
            pos: 0,
            nonblocking: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Enable or disable non-blocking reads and seeks (`WouldBlock` when the
    /// published bytes run out before the download finished).
    pub fn set_nonblocking(&mut self, enabled: bool) {
        self.nonblocking.store(enabled, Ordering::Release);
    }

    /// Shared non-blocking flag handle, so [`crate::decode::Decoder`] can toggle
    /// this file's mode after the source was moved into Symphonia.
    pub fn nonblocking_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.nonblocking)
    }

    /// Replace the non-blocking flag with a shared handle owned by the caller.
    pub fn set_nonblocking_flag(&mut self, flag: Arc<AtomicBool>) {
        self.nonblocking = flag;
    }

    /// True when non-blocking mode is active.
    pub fn is_nonblocking(&self) -> bool {
        self.nonblocking.load(Ordering::Acquire)
    }

    /// Bytes the download thread has published so far.
    pub fn available(&self) -> u64 {
        self.progress.len()
    }

    /// True while the download is still running.
    pub fn is_streaming(&self) -> bool {
        !self.progress.is_done()
    }

    /// Current read offset.
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Reported when a seek leaves the published window.
    fn seek_out_of_range(target: u64, len: u64) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("seek to {target} is outside the {len} buffered bytes"),
        )
    }
}

impl Read for GrowableFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        let mut stalled_since: Option<Instant> = None;
        let stall_timeout = self.progress.stall_timeout();
        loop {
            // Everything that decides whether we wait is checked under the gate, so a writer
            // that publishes between our check and the wait still wakes us.
            let want = {
                let gate = self.progress.lock();
                if let Some(message) = &gate.failed {
                    return Err(io::Error::other(message.clone()));
                }
                let available = self.progress.len().saturating_sub(self.pos);
                if available > 0 {
                    buf.len()
                        .min(usize::try_from(available).unwrap_or(usize::MAX))
                } else if self.progress.is_done() {
                    return Ok(0);
                } else if self.nonblocking.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        format!(
                            "stream produced no data at offset {}; non-blocking read yields",
                            self.pos
                        ),
                    ));
                } else {
                    let since = *stalled_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= stall_timeout {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "stream produced no data for {} ms; reporting stall",
                                stall_timeout.as_millis()
                            ),
                        ));
                    }
                    let (_gate, _timeout) = self
                        .progress
                        .wake
                        .wait_timeout(gate, WAIT_SLICE)
                        .unwrap_or_else(PoisonError::into_inner);
                    // The guarded state may have changed: re-check from the top. `wait_timeout`
                    // deliberately releases the lock, so `gate` is re-acquired next iteration.
                    continue;
                }
            };

            let read = self.file.read(&mut buf[..want])?;
            if read == 0 {
                // The file is shorter than the published length (the writer has not flushed yet,
                // or the file was replaced). Wait instead of reporting a premature end of stream,
                // but keep checking the failure/end/stall conditions here too: the top-of-loop
                // checks are bypassed for as long as `available > 0` remains true.
                let gate = self.progress.lock();
                if let Some(message) = &gate.failed {
                    return Err(io::Error::other(message.clone()));
                }
                if self.progress.is_done() {
                    // Finished yet still shorter than published: clean EOF, not a hang.
                    return Ok(0);
                }
                if self.nonblocking.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "writer has not flushed published bytes; non-blocking read yields",
                    ));
                }
                let since = *stalled_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= stall_timeout {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "stream file made no progress for {} ms; reporting stall",
                            stall_timeout.as_millis()
                        ),
                    ));
                }
                let _ = self
                    .progress
                    .wake
                    .wait_timeout(gate, WAIT_SLICE)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            self.pos += read as u64;
            return Ok(read);
        }
    }
}

impl Seek for GrowableFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let len = self.progress.len();
        let target = match position {
            SeekFrom::Start(offset) => offset,
            SeekFrom::Current(delta) => {
                let target = i128::from(self.pos) + i128::from(delta);
                if target < 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "seek before the start of the stream",
                    ));
                }
                u64::try_from(target).map_err(|_| Self::seek_out_of_range(u64::MAX, len))?
            }
            SeekFrom::End(delta) => {
                // The final length is unknown until the download finished.
                if !self.progress.is_done() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot seek from the end of a stream that is still downloading",
                    ));
                }
                let target = i128::from(len) + i128::from(delta);
                if target < 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "seek before the start of the stream",
                    ));
                }
                u64::try_from(target).map_err(|_| Self::seek_out_of_range(u64::MAX, len))?
            }
        };

        // M5-07: a refetched stream can start playing from a growing file and
        // then seek to the saved position before that many bytes arrived. Wait
        // for the download to publish the target offset (bounded by the stall
        // timeout) instead of failing the resume; a finished file shorter than
        // the target is still an out-of-range seek.
        if target > len {
            if self.progress.is_done() {
                return Err(Self::seek_out_of_range(target, self.progress.len()));
            }
            if self.nonblocking.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!(
                        "seek target {target} is beyond the {len} published bytes (non-blocking)"
                    ),
                ));
            }
            let stall_timeout = self.progress.stall_timeout();
            let started = Instant::now();
            loop {
                let gate = self.progress.lock();
                if let Some(message) = &gate.failed {
                    return Err(io::Error::other(message.clone()));
                }
                if self.progress.len() >= target {
                    break;
                }
                if self.progress.is_done() {
                    return Err(Self::seek_out_of_range(target, self.progress.len()));
                }
                if started.elapsed() >= stall_timeout {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!(
                            "seek target {target} is not downloaded within {} ms",
                            stall_timeout.as_millis()
                        ),
                    ));
                }
                let (_gate, _timeout) = self
                    .progress
                    .wake
                    .wait_timeout(gate, WAIT_SLICE)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        let pos = self.file.seek(SeekFrom::Start(target))?;
        self.pos = pos;
        Ok(pos)
    }
}

impl MediaSource for GrowableFile {
    /// Only a finished file can be seeked reliably.
    fn is_seekable(&self) -> bool {
        self.progress.is_done()
    }

    /// The final length is unknown until the download finished.
    fn byte_len(&self) -> Option<u64> {
        if self.progress.is_done() {
            Some(self.progress.len())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::sync::mpsc;
    use std::thread;

    /// Run `body` on a helper thread and fail the test if it does not finish in time, so a
    /// regression in the blocking logic cannot hang the test suite.
    fn within<T: Send + 'static>(
        timeout: Duration,
        body: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(body());
        });
        rx.recv_timeout(timeout)
            .expect("the read must not block forever")
    }

    #[test]
    fn read_blocks_until_bytes_arrive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("growing.bin");
        File::create(&path).expect("create empty file");

        let progress = StreamProgress::new();
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");

        let writer = {
            let progress = Arc::clone(&progress);
            let path = path.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                let mut handle = OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .expect("open for append");
                handle.write_all(&[0xAB; 4096]).expect("write");
                handle.flush().expect("flush");
                progress.set_len(4096);
            })
        };

        let mut buf = vec![0u8; 4096];
        let mut read = 0;
        while read < 4096 {
            let n = file.read(&mut buf[read..]).expect("read");
            assert!(
                n > 0,
                "a growing stream must never report EOF before finish()"
            );
            read += n;
        }
        writer.join().expect("writer");
        assert_eq!(read, 4096, "the read must see every published byte");
        assert!(buf.iter().all(|byte| *byte == 0xAB));
    }

    #[test]
    fn eof_only_after_finish() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("empty.bin");
        File::create(&path).expect("create empty file");

        let progress = StreamProgress::new();
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        assert_eq!(progress.len(), 0);

        let reader = thread::spawn(move || {
            let mut buf = [0u8; 64];
            file.read(&mut buf).map_err(|err| err.to_string())
        });
        thread::sleep(Duration::from_millis(300));
        progress.finish();

        let result = within(Duration::from_secs(5), move || {
            reader.join().expect("reader thread")
        });
        assert_eq!(result.expect("finished stream must report EOF"), 0);
    }

    #[test]
    fn open_survives_the_rename_that_ends_a_fast_download() {
        // The first real-network run failed here: the download finished and renamed the file
        // before the player thread got to `open`, so the decoder saw NotFound and nothing played.
        let dir = tempfile::tempdir().expect("tempdir");
        let part = dir.path().join("track.mp3.part");
        let final_path = dir.path().join("track.mp3");
        std::fs::write(&part, vec![7u8; 4096]).expect("write part file");

        let progress = StreamProgress::new();
        progress.set_final_path(final_path.clone());
        // The downloader completes and renames, all before anyone opens the file.
        progress.set_len(4096);
        progress.finish();
        std::fs::rename(&part, &final_path).expect("rename");

        let mut file = GrowableFile::open(&part, Arc::clone(&progress))
            .expect("a renamed file must still open through the final path");
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).expect("read the whole file");
        assert_eq!(buf.len(), 4096);
        assert_eq!(buf, vec![7u8; 4096]);
    }

    #[test]
    fn open_still_fails_when_nothing_was_announced() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("never-written.mp3.part");
        let error = GrowableFile::open(&missing, StreamProgress::new()).expect_err("must fail");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn failure_surfaces_as_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("broken.bin");
        File::create(&path).expect("create empty file");

        let progress = StreamProgress::new();
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut buf = [0u8; 64];
            let _ = tx.send(file.read(&mut buf).map_err(|err| err.to_string()));
        });
        thread::sleep(Duration::from_millis(50));
        progress.fail("boom");

        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("fail() must not leave the reader blocked");
        let message = result.expect_err("a failed stream must report an error");
        assert!(message.contains("boom"), "got {message}");
        assert!(progress.is_failed());
    }

    #[test]
    fn seek_outside_buffered_range_is_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("small.bin");
        File::create(&path).expect("create empty file");

        let progress = StreamProgress::new();
        progress.set_len(100);
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");

        assert!(file.seek(SeekFrom::Start(200)).is_err());
        assert!(file.seek(SeekFrom::Current(200)).is_err());
        assert!(file.seek(SeekFrom::End(0)).is_err(), "End needs a finish");
        assert_eq!(
            file.seek(SeekFrom::Start(100)).expect("inside the window"),
            100
        );
        assert_eq!(file.seek(SeekFrom::Start(0)).expect("start"), 0);
        assert_eq!(file.seek(SeekFrom::Current(50)).expect("current"), 50);

        progress.finish();
        assert_eq!(file.seek(SeekFrom::End(0)).expect("End after finish"), 100);
        assert!(file.seek(SeekFrom::End(1)).is_err());
    }

    #[test]
    fn seekable_only_when_done() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.bin");
        File::create(&path).expect("create empty file");

        let progress = StreamProgress::new();
        let file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");

        assert!(!file.is_seekable());
        assert_eq!(file.byte_len(), None);

        progress.set_len(1_234);
        assert!(
            !file.is_seekable(),
            "bytes alone do not make a stream seekable"
        );
        assert_eq!(file.byte_len(), None);

        progress.finish();
        assert!(file.is_seekable());
        assert_eq!(file.byte_len(), Some(1_234));
        assert_eq!(file.available(), 1_234);
        assert!(!file.is_streaming());
    }
}

#[cfg(test)]
mod stall_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn stall_detector_uses_explicit_time_and_resets_on_progress() {
        let t0 = Instant::now();
        let mut det = StallDetector::new(Duration::from_secs(10), t0);
        assert!(!det.observe(t0, 100));
        assert!(!det.observe(t0 + Duration::from_secs(5), 100));
        assert!(det.observe(t0 + Duration::from_secs(10), 100));
        // Progress resets the timer.
        assert!(!det.observe(t0 + Duration::from_secs(11), 200));
        assert!(!det.observe(t0 + Duration::from_secs(20), 200));
        assert!(det.observe(t0 + Duration::from_secs(21), 200));
        det.reset(t0 + Duration::from_secs(22), 300);
        assert!(!det.is_stalled(t0 + Duration::from_secs(22)));
        assert!(StallDetector::advanced(1, 2));
        assert!(!StallDetector::advanced(2, 2));
    }

    #[test]
    fn growable_file_reports_stall_without_advancing_and_resumes_from_same_position() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("part.bin");
        {
            let mut f = File::create(&path).expect("create");
            f.write_all(b"hello").expect("write");
        }
        let progress = StreamProgress::new();
        progress.set_len(5);
        progress.set_stall_timeout(Duration::from_millis(60));
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        let mut buf = [0u8; 16];
        assert_eq!(file.read(&mut buf).expect("first read"), 5);
        assert_eq!(&buf[..5], b"hello");
        assert_eq!(file.position(), 5);

        // Reader catches up with the writer: after the (short) stall timeout it
        // reports TimedOut, but position stays exactly at 5 (no bytes consumed).
        let err = file.read(&mut buf).expect_err("should report stall");
        assert_eq!(
            err.kind(),
            io::ErrorKind::TimedOut,
            "unexpected error: {err}"
        );
        assert_eq!(
            file.position(),
            5,
            "stalled read must not move the read position"
        );

        // Writer resumes: bytes published later are read from the same offset.
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("append");
            f.write_all(b" world").expect("append bytes");
        }
        progress.set_len(11);
        progress.finish();
        let n = file.read(&mut buf).expect("resume read");
        assert_eq!(n, 6);
        assert_eq!(&buf[..6], b" world");
        assert_eq!(file.position(), 11);
    }

    #[test]
    fn stall_timeout_override_is_clamped() {
        let progress = StreamProgress::new();
        assert_eq!(progress.stall_timeout(), DEFAULT_STALL_TIMEOUT);
        progress.set_stall_timeout(Duration::from_millis(1));
        assert_eq!(progress.stall_timeout(), Duration::from_millis(10));
        progress.set_stall_timeout(Duration::from_secs(9_999));
        assert_eq!(progress.stall_timeout(), Duration::from_secs(600));
    }
}

#[cfg(test)]
mod seek_wait_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn seeking_ahead_on_a_growing_stream_waits_for_bytes_then_resumes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("part2.bin");
        {
            let mut f = File::create(&path).expect("create");
            f.write_all(b"hello").expect("write");
        }
        let progress = StreamProgress::new();
        progress.set_len(5);
        progress.set_stall_timeout(Duration::from_millis(500));
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        let writer = {
            let path = path.clone();
            let progress = Arc::clone(&progress);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .expect("append");
                f.write_all(b" world").expect("write rest");
                progress.set_len(11);
            })
        };
        let pos = file
            .seek(SeekFrom::Start(8))
            .expect("seek waits for download");
        assert_eq!(pos, 8);
        writer.join().expect("writer");
        let mut buf = [0u8; 8];
        let n = file.read(&mut buf).expect("read after seek");
        assert_eq!(n, 3);
        assert_eq!(&buf[..3], b"rld");
    }

    #[test]
    fn seeking_beyond_an_unfinished_stalled_stream_reports_timed_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("part3.bin");
        {
            let mut f = File::create(&path).expect("create");
            f.write_all(b"abc").expect("write");
        }
        let progress = StreamProgress::new();
        progress.set_len(3);
        progress.set_stall_timeout(Duration::from_millis(50));
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        let err = file.seek(SeekFrom::Start(20)).expect_err("must time out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
        progress.set_len(30);
        progress.finish();
        assert_eq!(file.position(), 0, "failed seek did not move the cursor");
    }
}

#[cfg(test)]
mod nonblocking_tests {
    use super::*;
    use std::io::Write;
    use std::time::Instant;

    #[test]
    fn nonblocking_read_and_seek_yield_immediately_with_would_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("part.bin");
        {
            let mut f = File::create(&path).expect("create");
            f.write_all(b"hello").expect("write");
        }
        let progress = StreamProgress::new();
        progress.set_len(5);
        // A long stall timeout would block for 10 s if the non-blocking flag were ignored.
        progress.set_stall_timeout(Duration::from_secs(10));
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        assert!(!file.is_nonblocking());
        file.set_nonblocking(true);
        assert!(file.is_nonblocking());

        let mut buf = [0u8; 8];
        let n = file.read(&mut buf).expect("published bytes are readable");
        assert_eq!(n, 5);
        assert_eq!(&buf[..5], b"hello");

        let started = Instant::now();
        let err = file.read(&mut buf).expect_err("no more published bytes");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "{err:?}");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "non-blocking read must not wait for the stall timeout"
        );

        let started = Instant::now();
        let err = file
            .seek(SeekFrom::Start(20))
            .expect_err("seek beyond published bytes");
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "{err:?}");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "non-blocking seek must not wait for the stall timeout"
        );
        assert_eq!(file.position(), 5, "failed seek keeps the cursor");

        // A finished stream still reports clean EOF and exact seeks in non-blocking mode.
        progress.set_len(11);
        progress.finish();
        assert_eq!(file.seek(SeekFrom::Start(5)).expect("seek finished"), 5);
        let n = file.read(&mut buf).expect("read finished");
        assert_eq!(n, 0, "finished stream reports EOF");

        // Switching back to blocking mode restores the waiting semantics.
        file.set_nonblocking(false);
        assert!(!file.is_nonblocking());
    }

    #[test]
    fn nonblocking_shared_flag_is_visible_through_decoder_handle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("part.bin");
        std::fs::write(&path, b"abc").expect("write");
        let progress = StreamProgress::new();
        progress.set_len(3);
        let mut file = GrowableFile::open(&path, Arc::clone(&progress)).expect("open");
        let flag = file.nonblocking_flag();
        assert!(!flag.load(Ordering::Acquire));
        flag.store(true, Ordering::Release);
        assert!(file.is_nonblocking());
        let mut buf = [0u8; 4];
        assert_eq!(file.read(&mut buf).expect("read"), 3);
        assert_eq!(
            file.read(&mut buf).expect_err("starved").kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
