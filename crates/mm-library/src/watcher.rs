//! Directory watcher: debounced filesystem notifications for the library roots.
//!
//! `notify` is noisy (a single file write can emit several events), so events are
//! buffered and released only after [DEFAULT_DEBOUNCE] of quiet. Events are
//! delivered on a crossbeam channel to decouple the watcher thread from the UI.
//!
//! Two APIs exist:
//!
//! * [spawn_watcher] / [spawn_watcher_with] hand the caller a raw
//!   `Receiver<WatchEvent>` (one event at a time, no grouping);
//! * [Watcher] is the one to use for incremental indexing:
//!   [Watcher::try_recv_changes] returns a whole debounced batch as a
//!   [ChangeSet], which [crate::Library::apply_changes] turns into database
//!   writes.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use mm_core::{MError, Result};
use notify::{RecursiveMode, Watcher as _};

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

/// One debounced batch of changes, one entry per path.
///
/// Grouping matters for the indexer: a burst of writes to the same file becomes a
/// single "index this path" action, and a create-then-delete becomes a delete.
/// [crate::Library::apply_changes] consumes one of these.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeSet {
    events: Vec<WatchEvent>,
}

impl ChangeSet {
    /// An empty batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a batch from events, merging duplicates.
    pub fn from_events(events: impl IntoIterator<Item = WatchEvent>) -> Self {
        let mut set = Self::new();
        for event in events {
            set.push(event);
        }
        set.sort();
        set
    }

    /// True when the batch has no paths.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Number of changed paths.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Every event, sorted by path.
    pub fn events(&self) -> &[WatchEvent] {
        &self.events
    }

    /// Paths that appeared.
    pub fn added(&self) -> impl Iterator<Item = &PathBuf> {
        self.events.iter().filter_map(|event| match event {
            WatchEvent::Added(path) => Some(path),
            _ => None,
        })
    }

    /// Paths that were modified in place.
    pub fn changed(&self) -> impl Iterator<Item = &PathBuf> {
        self.events.iter().filter_map(|event| match event {
            WatchEvent::Changed(path) => Some(path),
            _ => None,
        })
    }

    /// Paths that disappeared.
    pub fn removed(&self) -> impl Iterator<Item = &PathBuf> {
        self.events.iter().filter_map(|event| match event {
            WatchEvent::Removed(path) => Some(path),
            _ => None,
        })
    }

    /// Merge one event: a deletion always wins, and a create outranks a modify.
    pub fn push(&mut self, event: WatchEvent) {
        let path = event.path().clone();
        match self.events.iter_mut().find(|slot| *slot.path() == path) {
            None => self.events.push(event),
            Some(slot) => {
                // A later delete always wins; a later create/change supersedes
                // an earlier delete (delete+recreate leaves the file present).
                // Otherwise keep the first classification (create then writes
                // is still "added").
                let kept = match (&*slot, &event) {
                    (_, WatchEvent::Removed(_)) => event,
                    (WatchEvent::Removed(_), _) => event,
                    (WatchEvent::Added(_), _) => slot.clone(),
                    (_, WatchEvent::Added(_)) => event,
                    _ => slot.clone(),
                };
                *slot = kept;
            }
        }
    }

    /// Sort by path so a batch is deterministic.
    pub fn sort(&mut self) {
        self.events.sort_by(|a, b| a.path().cmp(b.path()));
    }
}

impl FromIterator<WatchEvent> for ChangeSet {
    fn from_iter<I: IntoIterator<Item = WatchEvent>>(iter: I) -> Self {
        Self::from_events(iter)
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
    start(roots, tx, extensions, debounce)
}

/// A watcher that hands back whole debounced batches.
///
/// ```no_run
/// # use std::path::PathBuf;
/// # use mm_library::Watcher;
/// # fn demo(root: PathBuf) -> mm_core::Result<()> {
/// let mut watcher = Watcher::watch(&[root])?;
/// if let Some(changes) = watcher.try_recv_changes() {
///     println!("{} paths changed", changes.len());
/// }
/// # Ok(())
/// # }
/// ```
pub struct Watcher {
    handle: WatcherHandle,
    rx: Receiver<WatchEvent>,
    pending: Vec<WatchEvent>,
}

impl Watcher {
    /// Watch `roots` with the default debounce and the audio extension filter.
    pub fn watch(roots: &[PathBuf]) -> Result<Self> {
        Self::watch_with(roots, None, DEFAULT_DEBOUNCE)
    }

    /// Watch `roots` with an explicit extension filter and debounce period.
    pub fn watch_with(
        roots: &[PathBuf],
        extensions: Option<Vec<String>>,
        debounce: Duration,
    ) -> Result<Self> {
        let (tx, rx) = crossbeam_channel::unbounded::<WatchEvent>();
        let handle = start(roots, tx, extensions, debounce)?;
        Ok(Self {
            handle,
            rx,
            pending: Vec::new(),
        })
    }

    /// Roots being watched.
    pub fn roots(&self) -> &[PathBuf] {
        self.handle.roots()
    }

    /// True while the background thread is running.
    pub fn is_running(&self) -> bool {
        self.handle.is_running()
    }

    /// Non-blocking: a [ChangeSet] when something is pending, `None` otherwise.
    ///
    /// A batch appears once the filesystem has been quiet for the debounce
    /// period, so this is meant to be called from the UI tick.
    pub fn try_recv_changes(&mut self) -> Option<ChangeSet> {
        while let Ok(event) = self.rx.try_recv() {
            self.pending.push(event);
        }
        self.take_pending()
    }

    /// Block up to `timeout` for the first event, then take everything pending.
    pub fn recv_changes(&mut self, timeout: Duration) -> Option<ChangeSet> {
        if let Ok(event) = self.rx.recv_timeout(timeout) {
            self.pending.push(event);
            while let Ok(event) = self.rx.try_recv() {
                self.pending.push(event);
            }
        }
        self.take_pending()
    }

    /// Stop watching and join the debounce thread.
    pub fn stop(&mut self) {
        self.handle.stop();
    }

    fn take_pending(&mut self) -> Option<ChangeSet> {
        if self.pending.is_empty() {
            return None;
        }
        let changes = ChangeSet::from_events(self.pending.drain(..));
        if changes.is_empty() {
            None
        } else {
            Some(changes)
        }
    }
}

/// Start the notify watcher plus the debounce thread.
fn start(
    roots: &[PathBuf],
    tx: Sender<WatchEvent>,
    extensions: Option<Vec<String>>,
    debounce: Duration,
) -> Result<WatcherHandle> {
    let existing: Vec<PathBuf> = roots
        .iter()
        .map(|r| crate::scanner::lexical_abs(r))
        .filter(|r| r.exists())
        .collect();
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
    use notify::event::ModifyKind;
    // Renames arrive as Modify(Name(From/To/Both)) and usually carry only the
    // directory path; a removed folder has no audio extension either. Those
    // paths must pass the filter so the library can drop the old subtree and
    // index the new one.
    let rename = matches!(&event.kind, EventKind::Modify(ModifyKind::Name(_)));
    let kind = match event.kind {
        EventKind::Create(_) => 0u8,
        EventKind::Modify(_) => 1u8,
        EventKind::Remove(_) => 2u8,
        _ => return,
    };
    let directory_event = rename || kind == 2;
    for path in event.paths {
        if path.is_dir() && !directory_event {
            continue;
        }
        if !directory_event && !has_supported_extension(&path, extensions) {
            continue;
        }
        let candidate = match kind {
            0 => WatchEvent::Added(path.clone()),
            2 => WatchEvent::Removed(path.clone()),
            _ if path.is_dir() => WatchEvent::Added(path.clone()),
            _ => WatchEvent::Changed(path.clone()),
        };
        match pending.entry(path) {
            Entry::Vacant(slot) => {
                slot.insert(candidate);
            }
            Entry::Occupied(mut slot) => {
                // A later delete always wins; a later create/change supersedes
                // an earlier delete (delete+recreate leaves the file present).
                // Keep the first classification otherwise (create then writes
                // is still "added").
                let replace = matches!(candidate, WatchEvent::Removed(_))
                    || matches!(slot.get(), WatchEvent::Removed(_))
                    || (matches!(candidate, WatchEvent::Added(_))
                        && !matches!(slot.get(), WatchEvent::Added(_)));
                if replace {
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
        assert!(Watcher::watch(&[PathBuf::from("Z:/definitely/not/here")]).is_err());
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

    #[test]
    fn change_set_batches_paths_and_merges_duplicates() {
        let mut set = ChangeSet::new();
        assert!(set.is_empty());
        let a = PathBuf::from("C:/m/a.flac");
        let b = PathBuf::from("C:/m/b.flac");
        set.push(WatchEvent::Changed(a.clone()));
        set.push(WatchEvent::Added(a.clone()));
        set.push(WatchEvent::Added(b.clone()));
        set.push(WatchEvent::Removed(b.clone()));
        set.push(WatchEvent::Added(PathBuf::from("C:/m/c.flac")));
        assert_eq!(set.len(), 3, "one entry per path");
        // A create outranks a modify, a delete outranks everything.
        assert_eq!(
            set.events()
                .iter()
                .find(|event| event.path() == &a)
                .map(WatchEvent::label),
            Some("新增")
        );
        assert_eq!(
            set.events()
                .iter()
                .find(|event| event.path() == &b)
                .map(WatchEvent::label),
            Some("移除")
        );
        assert_eq!(set.added().count(), 2);
        assert_eq!(set.removed().count(), 1);
        assert!(set.changed().next().is_none());

        let collected: ChangeSet = vec![WatchEvent::Changed(a.clone())].into_iter().collect();
        assert_eq!(collected.len(), 1);
    }

    #[test]
    fn watcher_hands_back_whole_batches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut watcher = Watcher::watch_with(
            &[dir.path().to_path_buf()],
            None,
            Duration::from_millis(120),
        )
        .expect("watch");
        assert!(watcher.try_recv_changes().is_none(), "nothing yet");
        std::fs::write(dir.path().join("one.mp3"), b"id3").expect("write");
        std::fs::write(dir.path().join("two.flac"), b"fLaC").expect("write");
        let changes = watcher
            .recv_changes(Duration::from_secs(10))
            .expect("batch");
        assert!(
            changes
                .added()
                .any(|path| path.file_name().is_some_and(|name| name == "one.mp3"))
        );
        assert!(
            changes
                .events()
                .iter()
                .all(|event| event.path().is_absolute())
        );
        assert_eq!(watcher.roots().len(), 1);
        watcher.stop();
        assert!(!watcher.is_running());
    }
}
