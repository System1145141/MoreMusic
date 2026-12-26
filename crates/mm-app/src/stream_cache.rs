//! Progressive download cache for provider streams.
//!
//! symphonia can only decode local files, so a provider track is fetched into the cache directory
//! first and then handed to the player as a normal local file. The cache key is derived from the
//! provider id and remote track id, so a replayed track reuses the download until it is evicted.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crossbeam_channel::Sender;
use md5::{Digest, Md5};
use mm_audio::StreamProgress;
use mm_core::config::ProviderSettings;
use mm_core::{AppPaths, StreamInfo};

/// Bytes that must be on disk before playback starts from the growing file.
///
/// Covers the FLAC header plus roughly ten seconds of 320 kbps audio: symphonia
/// must be able to parse the header before it can report a duration, and the
/// decoder must not catch up with the download on its first read.
pub const READY_BYTES: u64 = 384 * 1024;

/// Environment switch that turns progressive playback off (`MOREMUSIC_NO_STREAMING=1`).
///
/// The natural home for this is `config.provider.streaming`, but
/// `ProviderSettings` lives in `mm-core` and the app layer must not change it;
/// the environment switch is the least invasive equivalent until that field
/// exists (see the hand-off note in the commit message).
pub const NO_STREAMING_ENV: &str = "MOREMUSIC_NO_STREAMING";

/// True unless the user asked for whole-file downloads.
pub fn streaming_enabled() -> bool {
    match std::env::var(NO_STREAMING_ENV) {
        Ok(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on" | "yes"
        ),
        Err(_) => true,
    }
}

/// Numbers each download inside this process, so two fetches for one cache
/// key get separate growing files and cannot corrupt each other.
static NEXT_PART: AtomicU64 = AtomicU64::new(1);

/// Progress of one background fetch.
///
/// Every event carries the caller's `attempt` alongside `key`: when the user
/// leaves a track mid-download and clicks it again, the old fetch's late
/// `Ready`/`Done`/`Failed` must not be mistaken for the new one.
#[derive(Debug, Clone)]
pub enum FetchEvent {
    /// Bytes written so far (total is 0 when the server sent no length).
    Progress {
        key: String,
        attempt: u64,
        received: u64,
        total: u64,
    },
    /// Enough bytes arrived to start decoding the growing `.part` file.
    ///
    /// Sent at most once per download, and never for a format that has to be
    /// downloaded whole. The [`StreamProgress`] is carried along because the
    /// decoder side needs the very same slot the download thread publishes into.
    Ready {
        key: String,
        attempt: u64,
        path: PathBuf,
        progress: Arc<StreamProgress>,
    },
    /// Download finished and the file was moved to its final name.
    ///
    /// `part` is the growing `.part` name that was announced by [`FetchEvent::Ready`],
    /// when there was one: the player queue still holds that name and has to be
    /// pointed at `path` before a loop/preload can reopen the track.
    Done {
        key: String,
        attempt: u64,
        path: PathBuf,
        part: Option<PathBuf>,
    },
    /// Download failed; the message is user facing.
    Failed {
        key: String,
        attempt: u64,
        message: String,
    },
}

/// Directory holding downloaded provider streams.
#[derive(Debug, Clone)]
pub struct StreamCache {
    dir: PathBuf,
    /// HTTP agent carrying the provider's timeout and proxy settings.
    agent: ureq::Agent,
}

/// Label describing what a resolved stream will deliver.
///
/// `StreamInfo` already carries the requested tier, the tier the provider
/// actually returned and (when the service only gave an excerpt) the trial
/// length. `spawn_fetch` keeps only the URL and headers, so the caller has to
/// copy this label into its own state before starting the download — that is
/// what the online screen should show instead of silently playing whatever
/// arrived.
#[allow(dead_code)] // Waiting for the online screen to display it (app.rs wiring).
pub fn stream_label(info: &StreamInfo) -> String {
    info.describe_quality()
}

impl StreamCache {
    /// Create (or reuse) the cache under the app cache directory with default
    /// HTTP settings (tests use this).
    #[cfg(test)]
    pub fn new(paths: &AppPaths) -> Self {
        Self::with_provider(paths, &ProviderSettings::default())
    }

    /// Create the cache configured like the provider client: a per-read / connect
    /// timeout so a stalled CDN cannot wedge a download thread forever, and the
    /// configured HTTP proxy.
    pub fn with_provider(paths: &AppPaths, provider: &ProviderSettings) -> Self {
        let dir = paths.cache_dir().join("streams");
        let _ = std::fs::create_dir_all(&dir);
        let timeout = Duration::from_secs(provider.timeout_secs.max(1));
        let mut builder = ureq::Agent::config_builder()
            .http_status_as_error(true)
            .user_agent(USER_AGENT)
            .timeout_connect(Some(timeout))
            .timeout_resolve(Some(timeout))
            .timeout_recv_response(Some(timeout))
            // Restarts for every transport read, so a slow but steady download
            // may take minutes while a silent stall fails after `timeout`.
            .timeout_per_read(Some(timeout));
        if let Some(proxy) = provider
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|proxy| !proxy.is_empty())
        {
            match ureq::Proxy::new(proxy) {
                Ok(parsed) => builder = builder.proxy(Some(parsed)),
                // Do not log the proxy URL itself: it may embed user:password.
                Err(err) => tracing::warn!(%err, "ignoring invalid stream proxy"),
            }
        }
        let agent: ureq::Agent = builder.build().into();
        Self { dir, agent }
    }

    /// Cache directory.
    #[allow(dead_code)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Existing download for this key, if any.
    pub fn cached(&self, key: &str) -> Option<PathBuf> {
        let base = sanitise(key);
        for ext in ["mp3", "flac", "m4a", "ogg", "wav", "bin"] {
            let file = self.dir.join(format!("{base}.{ext}"));
            if file.exists() && file.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                return Some(file);
            }
        }
        None
    }

    /// Download synchronously (used by tests and by the blocking worker).
    #[allow(dead_code)]
    pub fn fetch(&self, key: &str, info: &StreamInfo) -> Result<PathBuf, String> {
        self.fetch_with(key, info, &mut |_, _| {})
    }

    /// Download synchronously, reporting progress.
    pub fn fetch_with(
        &self,
        key: &str,
        info: &StreamInfo,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<PathBuf, String> {
        self.fetch_inner(key, info, None, progress, &mut |_| {})
    }

    /// Download synchronously while a decoder reads the growing `.part` file.
    ///
    /// `progress` is published after every write, so the decoder blocks on the
    /// end of the file instead of seeing an early end of stream. `on_ready` is
    /// called once, as soon as enough bytes are on disk (see
    /// [`should_emit_ready`]); the final path is returned once the file is
    /// complete and renamed.
    pub fn fetch_streaming(
        &self,
        key: &str,
        info: &StreamInfo,
        progress: Arc<StreamProgress>,
        on_progress: &mut dyn FnMut(u64, u64),
        on_ready: &mut dyn FnMut(&Path),
    ) -> Result<PathBuf, String> {
        self.fetch_inner(key, info, Some(progress), on_progress, on_ready)
    }

    /// Shared download loop. `streaming` is `Some` only when the caller wants
    /// progressive playback, which also gates [`FetchEvent::Ready`].
    fn fetch_inner(
        &self,
        key: &str,
        info: &StreamInfo,
        streaming: Option<Arc<StreamProgress>>,
        progress: &mut dyn FnMut(u64, u64),
        on_ready: &mut dyn FnMut(&Path),
    ) -> Result<PathBuf, String> {
        if let Some(hit) = self.cached(key) {
            // Earlier builds stored a 60 s trial clip under the full track's own
            // name, so a hit is not proof that the whole song is there. A file far
            // smaller than the announced duration is a leftover excerpt.
            if !looks_truncated(&hit, info) {
                return Ok(hit);
            }
            let _ = std::fs::remove_file(&hit);
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let ext = extension_for(info);
        let final_path = self.dir.join(format!("{}.{ext}", sanitise(key)));
        // Unique per download: a second fetch for the same cache key (leaving
        // a track mid-download and clicking it again) would otherwise truncate
        // and rename the first fetch's growing file while a decoder reads it.
        let part_path = unique_part_path(&final_path, ext);
        if let Some(stream) = streaming.as_ref() {
            // Announce the name the file gets after the rename *before* writing anything, so a
            // reader that finds `.part` already gone can open the finished file instead of
            // failing with NotFound (see `GrowableFile::open`).
            stream.set_final_path(final_path.clone());
        }

        let mut request = self.agent.get(&info.url);
        for (name, value) in &info.headers {
            request = request.header(name, value);
        }
        let response = request.call().map_err(describe)?;
        let mut response = response;
        let total = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let mut body = response.body_mut().as_reader();
        let mut file = std::fs::File::create(&part_path).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut received = 0u64;
        let mut ready_sent = false;
        loop {
            let n = body.read(&mut buf).map_err(|e| {
                let _ = std::fs::remove_file(&part_path);
                e.to_string()
            })?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n]).map_err(|e| {
                let _ = std::fs::remove_file(&part_path);
                e.to_string()
            })?;
            received += n as u64;
            // Publish before announcing: the decoder must never seek past the
            // bytes the download thread claims to have written. `File` writes go
            // straight to the OS, so the reader sees them without a flush.
            if let Some(stream) = streaming.as_ref() {
                stream.set_len(received);
                if ready_allowed(info, received, total, ready_sent) {
                    ready_sent = true;
                    on_ready(&part_path);
                }
            }
            progress(received, total);
        }
        file.flush().map_err(|e| e.to_string())?;
        drop(file);
        if received == 0 {
            let _ = std::fs::remove_file(&part_path);
            return Err("服务器返回了空数据".to_string());
        }
        if let Some(stream) = streaming.as_ref() {
            // The file stops growing *before* the rename: a reader that is still
            // inside the file must see a normal end of track, not a stall.
            stream.set_len(received);
            stream.finish();
        }
        std::fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;
        Ok(final_path)
    }

    /// Remove cached downloads older than the given age.
    #[allow(dead_code)]
    pub fn evict_older_than(&self, max_age: std::time::Duration) -> usize {
        let mut removed = 0;
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(modified) = meta.modified() else {
                continue;
            };
            if modified.elapsed().map(|age| age > max_age).unwrap_or(false)
                && std::fs::remove_file(entry.path()).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }
}

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) MoreMusic/0.1";

fn describe(err: ureq::Error) -> String {
    format!("下载失败：{err}")
}

/// Stable, filesystem-safe cache name for a full key.
///
/// Key strings are long (a `TrackId` wire form is already >100 characters) and
/// carry meaningful suffixes (`-{quality}`, `-trial`, `-probe`). Truncating a
/// sanitised prefix silently dropped those suffixes and made different
/// renditions share one file, so the whole key is hashed instead.
fn sanitise(key: &str) -> String {
    let digest = Md5::digest(key.as_bytes());
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Unique growing-file name for one download attempt.
///
/// Stays next to the final cache file (same directory, `.part` suffix) but
/// carries the process id and a monotonic id so two concurrent downloads for
/// the same key never write the same file.
fn unique_part_path(final_path: &Path, ext: &str) -> PathBuf {
    let part_id = NEXT_PART.fetch_add(1, Ordering::Relaxed) + 1;
    final_path.with_extension(format!("{ext}.{}.{part_id}.part", std::process::id()))
}

fn extension_for(info: &StreamInfo) -> &'static str {
    let declared = info.format.to_ascii_lowercase();
    let from_url = info
        .url
        .split('?')
        .next()
        .and_then(|u| u.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    for (needle, ext) in [
        ("flac", "flac"),
        ("m4a", "m4a"),
        ("aac", "m4a"),
        ("mp4", "m4a"),
        ("ogg", "ogg"),
        ("wav", "wav"),
        ("mp3", "mp3"),
    ] {
        if declared.contains(needle) || from_url == needle {
            return ext;
        }
    }
    "mp3"
}

/// Formats that can be decoded from a file that is still growing.
///
/// AIFF is enabled since v0.7.0 after its streaming spike test proved probe and
/// decoding work from the leading COMM/SSND headers
/// (`aiff_streams_incrementally_from_growing_file_before_complete`).
/// MP4 keeps its `moov` index at the end more often than not, and Symphonia's
/// non-seekable MP4 reader rejects a growing file at `mdat` without `moov`, so
/// m4a/mp4/aac stay on the whole-file route.
fn streamable_format(ext: &str) -> bool {
    matches!(ext, "mp3" | "flac" | "ogg" | "wav" | "aiff")
}

/// Whether playback may start from the bytes received so far.
///
/// `total` is the announced `content-length` (0 when the server sent none). A
/// file shorter than [`READY_BYTES`] would never reach the threshold, so it is
/// announced once it is complete instead of waiting forever.
fn should_emit_ready(received: u64, total: u64, already_emitted: bool) -> bool {
    if already_emitted || received == 0 {
        return false;
    }
    received >= READY_BYTES || (total > 0 && total < READY_BYTES && received >= total)
}

/// [`should_emit_ready`] for a resolved stream, format policy included: a
/// container that may not be playable incrementally never emits `Ready`.
fn ready_allowed(info: &StreamInfo, received: u64, total: u64, already_emitted: bool) -> bool {
    streamable(info) && should_emit_ready(received, total, already_emitted)
}

/// Whether this stream may be decoded while it is still being downloaded.
///
/// Exposed so the command line probe (`--play-online`) applies exactly the same
/// format policy as the TUI instead of keeping its own copy.
pub fn streamable(info: &StreamInfo) -> bool {
    streamable_format(extension_for(info))
}

/// True when a cached file cannot possibly hold the announced duration.
///
/// Only used to drop leftovers: a cached 60 s excerpt stored under the full
/// track's name (what older builds did), or a download that was cut short. The
/// bar is deliberately loose — less than half of the smallest plausible size —
/// because a reported bitrate is an average, not an exact frame rate, and FLAC
/// and VBR files vary. Any answer here costs one re-download, so a false
/// negative (keeping a suspicious file) would be the worse mistake.
fn looks_truncated(path: &Path, info: &StreamInfo) -> bool {
    let Some(duration) = info.duration_secs.filter(|secs| *secs > 0) else {
        return false;
    };
    if info.bitrate_kbps == 0 {
        return false;
    }
    let actual = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if actual == 0 {
        return false;
    }
    let expected = u64::from(info.bitrate_kbps) * 1000 / 8 * u64::from(duration);
    actual < expected / 2
}

/// Report download progress, throttled to one event per quarter megabyte.
fn report_progress(
    tx: &Sender<FetchEvent>,
    key: &str,
    attempt: u64,
    last: &mut u64,
    received: u64,
    total: u64,
) {
    if received.saturating_sub(*last) >= 256 * 1024 || received == total {
        *last = received;
        let _ = tx.try_send(FetchEvent::Progress {
            key: key.to_string(),
            attempt,
            received,
            total,
        });
    }
}

/// Cache key for a resolved stream.
///
/// A trial rendition (`IsFreePart=1`, or a 60 s clip the server handed out because
/// the track needs a membership) is stored under its own key. Sharing one key would
/// mean that the first play of a restricted track leaves a 60-second file behind,
/// and every later play — including one after signing in with a member account —
/// would be served from that stale clip instead of asking the server again.
pub fn cache_key(key: &str, info: &StreamInfo) -> String {
    if info.is_audition() {
        format!("{key}-trial")
    } else {
        key.to_string()
    }
}

/// Fetch in a background thread, reporting progress on a channel.
///
/// `streaming` starts playback from the growing `.part` file as soon as
/// [`READY_BYTES`] arrived (`FetchEvent::Ready`). It is only honoured for
/// formats that tolerate it; a stream that cannot be played incrementally
/// merely sends `Done` at the end, exactly like before.
///
/// `key` is the identity the caller matches events against; the cache stores the
/// bytes under [`cache_key`], which separates a trial clip from the full track.
pub fn spawn_fetch(
    cache: Arc<StreamCache>,
    key: String,
    attempt: u64,
    info: StreamInfo,
    tx: Sender<FetchEvent>,
    streaming: bool,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let key_for_thread = key.clone();
    std::thread::Builder::new()
        .name(format!("fetch-{key_for_thread}"))
        .spawn(move || {
            // Where the bytes are stored vs. which key the events carry: the caller
            // matches events against `key`, while a trial clip is stored apart.
            let store_key = cache_key(&key, &info);
            let event_key = key;
            let progress_tx = tx.clone();
            let mut last = 0u64;
            let mut ready_part: Option<PathBuf> = None;
            let stream = (streaming && streamable(&info)).then(StreamProgress::new);
            let result = match stream.clone() {
                Some(progress) => {
                    let ready_tx = tx.clone();
                    let ready_key = event_key.clone();
                    cache.fetch_streaming(
                        &store_key,
                        &info,
                        Arc::clone(&progress),
                        &mut |received, total| {
                            report_progress(
                                &progress_tx,
                                &event_key,
                                attempt,
                                &mut last,
                                received,
                                total,
                            );
                        },
                        &mut |part| {
                            ready_part = Some(part.to_path_buf());
                            let _ = ready_tx.try_send(FetchEvent::Ready {
                                key: ready_key.clone(),
                                attempt,
                                path: part.to_path_buf(),
                                progress: Arc::clone(&progress),
                            });
                        },
                    )
                }
                None => cache.fetch_with(&store_key, &info, &mut |received, total| {
                    report_progress(
                        &progress_tx,
                        &event_key,
                        attempt,
                        &mut last,
                        received,
                        total,
                    );
                }),
            };
            match result {
                Ok(path) => {
                    let _ = tx.send(FetchEvent::Done {
                        key: event_key,
                        attempt,
                        path,
                        part: ready_part,
                    });
                }
                Err(message) => {
                    // Unblock the decoder immediately: otherwise a stream that
                    // failed mid-download would keep the player thread waiting
                    // until its stall timeout.
                    if let Some(progress) = stream.as_ref() {
                        progress.fail(message.clone());
                    }
                    let _ = tx.send(FetchEvent::Failed {
                        key: event_key,
                        attempt,
                        message,
                    });
                }
            }
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn serve_once(
        body: &'static [u8],
        expect_ua: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut seen_ua = String::new();
            let mut line = String::new();
            let mut first = true;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if first {
                    first = false;
                }
                if line.to_ascii_lowercase().starts_with("user-agent:") {
                    seen_ua = line.trim().to_string();
                }
                if line == "\r\n" {
                    break;
                }
            }
            assert!(seen_ua.contains(expect_ua), "unexpected UA: {seen_ua}");
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(header.as_bytes()).unwrap();
            socket.write_all(body).unwrap();
            socket.flush().unwrap();
            seen_ua
        });
        (format!("http://{addr}/song.mp3"), handle)
    }

    #[test]
    fn downloads_with_headers_and_reuses_cache() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let cache = StreamCache::new(&paths);
        let (url, server) = serve_once(b"ID3-fake-mp3-bytes", "MoreMusic");
        let mut info = StreamInfo::default();
        info.url = url;
        info.format = "mp3".into();
        info.headers = vec![("Referer".into(), "https://www.kugou.com/".into())];
        let mut updates = Vec::new();
        let path = cache
            .fetch_with("kugou:abc", &info, &mut |r, t| updates.push((r, t)))
            .unwrap();
        let seen = server.join().unwrap();
        assert!(seen.contains("MoreMusic"));
        assert_eq!(std::fs::read(&path).unwrap(), b"ID3-fake-mp3-bytes");
        assert_eq!(updates.last().copied(), Some((18, 18)));
        assert_eq!(cache.cached("kugou:abc").as_deref(), Some(path.as_path()));
        assert_eq!(
            cache
                .fetch_with("kugou:abc", &info, &mut |_, _| {})
                .unwrap(),
            path
        );
    }

    #[test]
    fn concurrent_downloads_get_distinct_part_files() {
        let base = Path::new("/tmp/cache/abc.mp3");
        let first = unique_part_path(base, "mp3");
        let second = unique_part_path(base, "mp3");
        assert_ne!(first, second, "two downloads must not share a part file");
        assert_eq!(first.parent(), base.parent());
        assert!(first.to_string_lossy().ends_with(".part"));
        assert!(second.to_string_lossy().ends_with(".part"));
    }

    #[test]
    fn extension_prefers_codec() {
        let mut info = StreamInfo::default();
        info.url = "https://example.com/path?x=1".into();
        info.format = "flac".into();
        assert_eq!(extension_for(&info), "flac");
        info.format = String::new();
        info.url = "https://example.com/a.m4a?token=1".into();
        assert_eq!(extension_for(&info), "m4a");
    }

    #[test]
    fn ready_fires_once_after_threshold() {
        // One byte short of the threshold is not enough...
        assert!(!should_emit_ready(READY_BYTES - 1, 0, false));
        // ...the threshold itself is.
        assert!(should_emit_ready(READY_BYTES, 0, false));
        assert!(should_emit_ready(READY_BYTES * 4, 20 * 1024 * 1024, false));
        // Never a second time, however much has arrived since.
        assert!(!should_emit_ready(READY_BYTES * 4, 20 * 1024 * 1024, true));
        // A file smaller than the threshold is announced when it is complete,
        // otherwise it would wait for bytes that never come.
        assert!(!should_emit_ready(1_000, 900 * 1024, false));
        assert!(should_emit_ready(1_000, 1_000, false));
        // No length from the server and too few bytes: keep waiting.
        assert!(!should_emit_ready(1_000, 0, false));
        assert!(!should_emit_ready(0, 0, false));
    }

    #[test]
    fn m4a_never_emits_ready() {
        let mut info = StreamInfo::default();
        info.url = "https://example.com/song.m4a".into();
        info.format = "m4a".into();
        assert_eq!(extension_for(&info), "m4a");
        assert!(!ready_allowed(
            &info,
            READY_BYTES * 8,
            8 * 1024 * 1024,
            false
        ));
        assert!(!ready_allowed(&info, 4_096, 4_096, false));
        assert!(!streamable_format("m4a"));
        // The formats that do stream are the ones the policy lists.
        assert!(streamable_format("aiff"));
        for ext in ["mp3", "flac", "ogg", "wav"] {
            assert!(streamable_format(ext), "{ext} must stream");
        }
    }

    #[test]
    fn streaming_download_publishes_ready_then_renames() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let cache = StreamCache::new(&paths);
        let body: &'static [u8] =
            Box::leak(vec![0x5A; (READY_BYTES + 128 * 1024) as usize].into_boxed_slice());
        let (url, server) = serve_once(body, "MoreMusic");
        let info = StreamInfo {
            url,
            format: "mp3".into(),
            ..StreamInfo::default()
        };

        let progress = StreamProgress::new();
        let mut ready_paths = Vec::new();
        let mut seen = (0u64, 0u64);
        let path = cache
            .fetch_streaming(
                "kugou:stream",
                &info,
                Arc::clone(&progress),
                &mut |received, total| {
                    seen = (received, total);
                    // The decoder can read everything the download published.
                    assert!(progress.len() >= received || progress.is_done());
                },
                &mut |part| ready_paths.push(part.to_path_buf()),
            )
            .unwrap();
        server.join().unwrap();

        assert_eq!(ready_paths.len(), 1, "exactly one Ready per download");
        assert!(
            ready_paths[0].to_string_lossy().ends_with(".part"),
            "Ready must point at the growing file: {:?}",
            ready_paths[0]
        );
        assert!(
            !ready_paths[0].exists(),
            "the part file is renamed away when the download ends"
        );
        assert!(progress.is_done());
        assert_eq!(progress.len(), body.len() as u64);
        assert_eq!(seen, (body.len() as u64, body.len() as u64));
        assert_eq!(std::fs::read(&path).unwrap().len(), body.len());
    }

    #[test]
    fn a_cache_hit_never_emits_ready() {
        // The trap `--play-online` fell into: a complete file returns before the
        // threshold, so no Ready is sent and the caller sees a "download" that
        // took a few milliseconds. Only a growing file may announce itself.
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let cache = StreamCache::new(&paths);
        let body: &'static [u8] =
            Box::leak(vec![0x5A; (READY_BYTES + 64 * 1024) as usize].into_boxed_slice());
        let (url, server) = serve_once(body, "MoreMusic");
        let info = StreamInfo {
            url,
            format: "mp3".into(),
            ..StreamInfo::default()
        };
        let cached = cache.fetch("kugou:cached", &info).unwrap();
        server.join().unwrap();

        let progress = StreamProgress::new();
        let mut ready = 0u32;
        let path = cache
            .fetch_streaming(
                "kugou:cached",
                &info,
                Arc::clone(&progress),
                &mut |_, _| {},
                &mut |_| ready += 1,
            )
            .unwrap();

        assert_eq!(path, cached);
        assert_eq!(ready, 0, "a cache hit must not announce a stream");
        assert!(
            !progress.is_done(),
            "nothing was downloaded, so the slot stays untouched"
        );
    }

    #[test]
    fn a_fast_download_still_leaves_the_ready_path_openable() {
        // Real-network sequence that failed once: the download is faster than the player thread,
        // so by the time the decoder opens the `Ready` path the file has been renamed to its
        // final name. `GrowableFile::open` must follow the announced final path instead of
        // reporting NotFound.
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let cache = StreamCache::new(&paths);
        let body: &'static [u8] =
            Box::leak(vec![0x33; (READY_BYTES + 8 * 1024) as usize].into_boxed_slice());
        let (url, server) = serve_once(body, "MoreMusic");
        let info = StreamInfo {
            url,
            format: "mp3".into(),
            ..StreamInfo::default()
        };

        let progress = StreamProgress::new();
        let mut ready = Vec::new();
        let final_path = cache
            .fetch_streaming(
                "kugou:fast",
                &info,
                Arc::clone(&progress),
                &mut |_, _| {},
                &mut |part| ready.push(part.to_path_buf()),
            )
            .unwrap();
        server.join().unwrap();

        assert_eq!(ready.len(), 1);
        assert!(!ready[0].exists(), "the part file was renamed away");
        assert!(progress.is_done());

        // Exactly what the decoder does after the ready event, only later in time.
        let mut source =
            mm_audio::stream_source::GrowableFile::open(&ready[0], Arc::clone(&progress))
                .expect("a renamed file must open through the announced final path");
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut source, &mut data).unwrap();
        assert_eq!(data.len(), body.len());
        assert_eq!(final_path, cache.cached("kugou:fast").unwrap());
    }

    #[test]
    fn a_trial_clip_is_cached_apart_from_the_full_track() {
        // The 60-second clip a non-member receives must not occupy the full
        // track's cache slot: after signing in with a member account the same
        // track has to be fetched again, not replayed from the clip.
        let full = StreamInfo {
            format: "mp3".into(),
            bitrate_kbps: 320,
            ..StreamInfo::default()
        };
        let mut trial = full.clone();
        trial.audition_secs = Some(60);

        assert_eq!(cache_key("id-320", &full), "id-320");
        assert_eq!(cache_key("id-320", &trial), "id-320-trial");
        assert_ne!(cache_key("id-320", &full), cache_key("id-320", &trial));
        // A rendition with no known length is still a full track.
        assert_eq!(cache_key("id-320", &full), "id-320");
    }

    #[test]
    fn a_leftover_trial_is_not_served_as_the_whole_song() {
        // What the streams directory actually contained: a 960 KB file stored
        // under the full track's name, because the 60 s excerpt used to be cached
        // as if it were the song. Playing it again must re-download, not replay
        // 60 seconds of it.
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        paths.ensure().unwrap();
        let cache = StreamCache::new(&paths);

        let full = StreamInfo {
            format: "mp3".into(),
            bitrate_kbps: 128,
            duration_secs: Some(269),
            ..StreamInfo::default()
        };
        let leftover = cache.dir.join(format!("{}.mp3", sanitise("id-full")));
        std::fs::write(&leftover, vec![0u8; 960_116]).unwrap();
        assert!(
            looks_truncated(&leftover, &full),
            "269 s at 128 kbps is ~4 MB"
        );

        // A real 4 MB file, and an excerpt whose own length was reported as 60 s,
        // are both plausible.
        std::fs::write(&leftover, vec![0u8; 4_083_257]).unwrap();
        assert!(!looks_truncated(&leftover, &full));
        let mut excerpt = full.clone();
        excerpt.duration_secs = Some(60);
        std::fs::write(&leftover, vec![0u8; 960_116]).unwrap();
        assert!(!looks_truncated(&leftover, &excerpt));

        // Nothing to compare against: keep the file rather than thrash.
        let mut unknown = full.clone();
        unknown.duration_secs = None;
        assert!(!looks_truncated(&leftover, &unknown));
    }

    #[test]
    fn sanitiser_hashes_the_whole_key() {
        let base = "a".repeat(120);
        let full = format!("{base}-320");
        let high = format!("{base}-flac");
        let trial = format!("{full}-trial");
        assert_eq!(sanitise("kugou:12/34").len(), 32);
        assert!(
            sanitise("kugou:12/34")
                .chars()
                .all(|c| c.is_ascii_hexdigit())
        );
        assert_eq!(sanitise("kugou:12/34"), sanitise("kugou:12/34"));
        assert_ne!(
            sanitise(&full),
            sanitise(&high),
            "a long shared prefix must not swallow the quality suffix"
        );
        assert_ne!(
            sanitise(&full),
            sanitise(&trial),
            "the trial suffix must survive hashing"
        );
        assert_ne!(sanitise(""), sanitise("x"));
    }

    #[test]
    fn stream_label_reports_requested_delivered_and_trial() {
        let info = StreamInfo {
            quality: mm_core::AudioQuality::Standard,
            requested: Some(mm_core::AudioQuality::Lossless),
            bitrate_kbps: 128,
            format: "mp3".into(),
            duration_secs: Some(60),
            audition_secs: Some(60),
            ..StreamInfo::default()
        };
        let label = stream_label(&info);
        assert!(label.contains("请求 无损"), "{label}");
        assert!(label.contains("实得 标准"), "{label}");
        assert!(label.contains("试听 60 秒"), "{label}");
    }
}
