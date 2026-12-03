//! Progressive download cache for provider streams.
//!
//! symphonia can only decode local files, so a provider track is fetched into the cache directory
//! first and then handed to the player as a normal local file. The cache key is derived from the
//! provider id and remote track id, so a replayed track reuses the download until it is evicted.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::Sender;
use mm_core::{AppPaths, StreamInfo};

/// Progress of one background fetch.
#[derive(Debug, Clone, PartialEq)]
pub enum FetchEvent {
    /// Bytes written so far (total is 0 when the server sent no length).
    Progress {
        key: String,
        received: u64,
        total: u64,
    },
    /// Download finished; the file is ready for the decoder.
    Done { key: String, path: PathBuf },
    /// Download failed; the message is user facing.
    Failed { key: String, message: String },
}

/// Directory holding downloaded provider streams.
#[derive(Debug, Clone)]
pub struct StreamCache {
    dir: PathBuf,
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
    /// Create (or reuse) the cache under the app cache directory.
    pub fn new(paths: &AppPaths) -> Self {
        let dir = paths.cache_dir().join("streams");
        let _ = std::fs::create_dir_all(&dir);
        Self { dir }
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
        if let Some(hit) = self.cached(key) {
            return Ok(hit);
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let ext = extension_for(info);
        let final_path = self.dir.join(format!("{}.{ext}", sanitise(key)));
        let part_path = final_path.with_extension(format!("{ext}.part"));

        let mut request = ureq::get(&info.url).header("User-Agent", USER_AGENT);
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
            progress(received, total);
        }
        file.flush().map_err(|e| e.to_string())?;
        drop(file);
        if received == 0 {
            let _ = std::fs::remove_file(&part_path);
            return Err("服务器返回了空数据".to_string());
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

fn sanitise(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.len() > 80 {
        out.truncate(80);
    }
    if out.is_empty() {
        return "stream".to_string();
    }
    out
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

/// Fetch in a background thread, reporting progress on a channel.
pub fn spawn_fetch(
    cache: Arc<StreamCache>,
    key: String,
    info: StreamInfo,
    tx: Sender<FetchEvent>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let key_for_thread = key.clone();
    std::thread::Builder::new()
        .name(format!("fetch-{key_for_thread}"))
        .spawn(move || {
            let progress_tx = tx.clone();
            let progress_key = key.clone();
            let mut last = 0u64;
            let result = cache.fetch_with(&key, &info, &mut |received, total| {
                if received.saturating_sub(last) >= 256 * 1024 || received == total {
                    last = received;
                    let _ = progress_tx.try_send(FetchEvent::Progress {
                        key: progress_key.clone(),
                        received,
                        total,
                    });
                }
            });
            match result {
                Ok(path) => {
                    let _ = tx.send(FetchEvent::Done { key, path });
                }
                Err(message) => {
                    let _ = tx.send(FetchEvent::Failed { key, message });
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
    fn sanitiser_keeps_safe_characters() {
        assert_eq!(sanitise("kugou:12/34"), "kugou_12_34");
        assert_eq!(sanitise(""), "stream");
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
