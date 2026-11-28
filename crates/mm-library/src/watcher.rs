//! Directory watcher: debounced filesystem notifications for the library roots.
//!
//! `notify` is noisy (a single file write can emit several events), so events are
//! buffered and released only after [DEFAULT_DEBOUNCE] of quiet. Events are
//! delivered on a crossbeam channel to decouple the watcher thread from the UI.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use mm_core::{MError, Result};
use notify::{RecursiveMode, Watcher};

use crate::scanner::{DEFAULT_EXTENSIONS, has_supported_extension};

/// Quiet period after the last change before events are published.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_secs(2);

/// Upper bound: a busy directory still reports something at this interval.
pub const MAX_DELAY: Duration = Duration::from_secs(10);

/// A debounced change inside a watched root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// A new file appeared.
    Added(PathBuf),
    /// A file disappeared.
    Removed(PathBuf),
    /// An existing file was modified.
    Changed(PathBuf),
}

impl WatchEvent {
    /// Path the event refers to.
    pub fn path(&self) -> &PathBuf {
        match self {
            WatchEvent::Added(path) | WatchEvent::Removed(path) | WatchEvent::Changed(path) => path,
        }
    }

    /// Chinese label used by the status bar.
    pub fn label(&self) -> &'static str {
        match self {
            WatchEvent::Added(_) => "新增",
            WatchEvent::Removed(_) => "移除",
            WatchEvent::Changed(_) => "变更",
        }
    }
}

/// Keeps the watch alive; dropping it stops the background thread.
pub struct WatcherHandle {
    watcher: Option<notify::RecommendedWatcher>,
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    roots: Vec<PathBuf>,
}

impl WatcherHandle {
    /// Roots being watched.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// True while the background thread is running.
    pub fn is_running(&self) -> bool {
        self.thread.is_some() && !self.stop.load(Ordering::Relaxed)
    }

    /// Stop watching and join the debounce thread.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Dropping the notify watcher drops its callback, which disconnects the
        // raw channel and wakes the debounce thread.
        self.watcher.take();
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            tracing::warn!("library watcher thread panicked");
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Watch `roots` recursively with the default debounce and audio filter.
pub fn spawn_watcher(roots: &[PathBuf], tx: Sender<WatchEvent>) -> Result<WatcherHandle> {
    spawn_watcher_with(roots, tx, None, DEFAULT_DEBOUNCE)
}

/// Watch `roots`, filtering by `extensions` (defaults to the audio whitelist).
pub fn spawn_watcher_with(
    roots: &[PathBuf],
    tx: Sender<WatchEvent>,
    extensions: Option<Vec<String>>,
    debounce: Duration,
) -> Result<WatcherHandle> {
    let existing: Vec<PathBuf> = roots.iter().filter(|r| r.exists()).cloned().collect();
    if existing.is_empty() {
        return Err(MError::other("没有可监视的目录"));
    }
    let extensions = extensions.unwrap_or_else(|| {
        DEFAULT_EXTENSIONS
            .iter()
            .map(|e| (*e).to_string())
            .collect()
    });

    let (raw_tx, raw_rx) = crossbeam_channel::unbounded::<notify::Result<notify::Event>>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let _ = raw_tx.send(res);
    })
    .map_err(|e| MError::other(format!("无法启动文件监视：{e}")))?;
    for root in &existing {
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| MError::other(format!("无法监视 {}：{e}", root.display())))?;
    }

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("mm-library-watch".to_string())
        .spawn(move || debounce_loop(&raw_rx, &tx, &stop_flag, &extensions, debounce))
        .map_err(|e| MError::other(format!("无法启动监视线程：{e}")))?;

    Ok(WatcherHandle {
        watcher: Some(watcher),
        thread: Some(thread),
        stop,
        roots: existing,
    })
}

/// Buffer raw notify events and publish them once the filesystem goes quiet.
fn debounce_loop(
    raw: &crossbeam_channel::Receiver<notify::Result<notify::Event>>,
    out: &Sender<WatchEvent>,
    stop: &AtomicBool,
    extensions: &[String],
    debounce: Duration,
) {
    let mut pending: HashMap<PathBuf, WatchEvent> = HashMap::new();
    let mut first_pending: Option<Instant> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match raw.recv_timeout(debounce) {
            Ok(Ok(event)) => {
                accumulate(&mut pending, event, extensions);
                first_pending.get_or_insert_with(Instant::now);
                if let Some(start) = first_pending
                    && start.elapsed() >= MAX_DELAY
                {
                    flush(&mut pending, out);
                    first_pending = None;
                }
            }
            Ok(Err(err)) => tracing::debug!(error = %err, "library watcher error"),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                flush(&mut pending, out);
                first_pending = None;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                flush(&mut pending, out);
                break;
            }
        }
    }
}

/// Classify one raw event into pending per-path changes.
fn accumulate(
    pending: &mut HashMap<PathBuf, WatchEvent>,
    event: notify::Event,
    extensions: &[String],
) {
    use notify::EventKind;
    let kind = match event.kind {
        EventKind::Create(_) => 0u8,
        EventKind::Modify(_) => 1,
        EventKind::Remove(_) => 2,
        _ => return,
    };
    for path in event.paths {
        if path.is_dir() {
            continue;
        }
        if !has_supported_extension(&path, extensions) {
            continue;
        }
        let candidate = match kind {
            0 => WatchEvent::Added(path.clone()),
            2 => WatchEvent::Removed(path.clone()),
            _ => WatchEvent::Changed(path.clone()),
        };
        match pending.entry(path) {
            Entry::Vacant(slot) => {
                slot.insert(candidate);
            }
            Entry::Occupied(mut slot) => {
                // Keep the first classification (a create followed by writes is
                // still "added"), but a deletion always wins: the file is gone.
                if matches!(candidate, WatchEvent::Removed(_)) {
                    slot.insert(candidate);
                }
            }
        }
    }
}

/// Publish and clear the pending buffer.
fn flush(pending: &mut HashMap<PathBuf, WatchEvent>, out: &Sender<WatchEvent>) {
    if pending.is_empty() {
        return;
    }
    let mut events: Vec<WatchEvent> = pending.drain().map(|(_, ev)| ev).collect();
    events.sort_by(|a, b| a.path().cmp(b.path()));
    for event in events {
        if out.send(event).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_rejects_missing_roots() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let err = match spawn_watcher(&[PathBuf::from("Z:/definitely/not/here")], tx) {
            Ok(_) => panic!("missing roots must fail"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("没有可监视的目录"));
    }

    #[test]
    fn added_file_is_reported_after_debounce() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut handle = spawn_watcher_with(
            &[dir.path().to_path_buf()],
            tx,
            None,
            Duration::from_millis(120),
        )
        .expect("spawn");

        std::fs::write(dir.path().join("track.mp3"), b"id3").expect("write");
        let event = rx.recv_timeout(Duration::from_secs(10)).expect("event");
        assert_eq!(event, WatchEvent::Added(dir.path().join("track.mp3")));
        handle.stop();
        assert!(!handle.is_running());
    }

    #[test]
    fn unsupported_extensions_are_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut handle = spawn_watcher_with(
            &[dir.path().to_path_buf()],
            tx,
            Some(vec!["flac".to_string()]),
            Duration::from_millis(80),
        )
        .expect("spawn");
        std::fs::write(dir.path().join("notes.txt"), b"hello").expect("write");
        assert!(rx.recv_timeout(Duration::from_millis(600)).is_err());
        handle.stop();
    }
}
