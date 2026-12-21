//! Minimal file-backed logging for the CLI `--log-level` option.
//!
//! The rest of the workspace emits `tracing` events; without a subscriber they
//! were dropped, so `--log-level` was a dead flag. Logs are appended to
//! `<config-dir>/logs/moremusic.log` (never stderr, which would corrupt the
//! alternate-screen TUI). One rotated previous file is kept once the log
//! exceeds [MAX_LOG_BYTES].

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::level_filters::LevelFilter;
use tracing::span;
use tracing::{Event, Level, Metadata, Subscriber};

/// Log file name inside `AppPaths::logs_dir()`.
pub(crate) const LOG_FILE: &str = "moremusic.log";

/// Rotate the log once it grows past 2 MiB.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Parse the CLI level name; absence keeps the documented `warn` default.
pub(crate) fn level_from_name(name: Option<&str>) -> Level {
    match name {
        Some("error") => Level::ERROR,
        Some("info") => Level::INFO,
        Some("debug") => Level::DEBUG,
        Some("trace") => Level::TRACE,
        _ => Level::WARN,
    }
}

/// Install the process-wide subscriber writing to `logs_dir/moremusic.log`.
pub(crate) fn init(logs_dir: &Path, level: Option<&str>) -> std::io::Result<()> {
    std::fs::create_dir_all(logs_dir)?;
    let path = logs_dir.join(LOG_FILE);
    if std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let rotated = logs_dir.join(format!("{LOG_FILE}.1"));
        let _ = std::fs::remove_file(&rotated);
        let _ = std::fs::rename(&path, rotated);
    }
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let subscriber = FileSubscriber {
        level: level_from_name(level),
        file: Mutex::new(file),
        next_span: AtomicU64::new(1),
    };
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|err| std::io::Error::other(err.to_string()))
}

struct FileSubscriber {
    level: Level,
    file: Mutex<File>,
    next_span: AtomicU64,
}

impl Subscriber for FileSubscriber {
    fn register_callsite(
        &self,
        metadata: &'static Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if self.enabled(metadata) {
            tracing::subscriber::Interest::always()
        } else {
            tracing::subscriber::Interest::never()
        }
    }

    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= &self.level
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::from_level(self.level))
    }

    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(self.next_span.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let meta = event.metadata();
        let mut line = format!("{millis} {} {}: ", meta.level().as_str(), meta.target());
        if let Some(message) = fields.message {
            line.push_str(&message);
        }
        for extra in fields.extras {
            if line.ends_with(": ") {
                line.push_str(&extra);
            } else {
                line.push(' ');
                line.push_str(&extra);
            }
        }
        line.push('\n');
        if let Ok(mut file) = self.file.lock() {
            let _ = file.write_all(line.as_bytes());
        }
    }

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}
}

#[derive(Default)]
struct Fields {
    message: Option<String>,
    extras: Vec<String>,
}

impl Fields {
    fn push(&mut self, field: &tracing::field::Field, rendered: String) {
        if field.name() == "message" {
            self.message = Some(rendered);
        } else {
            self.extras.push(format!("{}={}", field.name(), rendered));
        }
    }
}

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.push(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.push(field, value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_level_filters_events_and_keeps_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        init(dir.path(), Some("warn")).expect("install logger");
        tracing::debug!("hidden debug line");
        tracing::warn!(answer = 42, "hello warning");
        let text = std::fs::read_to_string(dir.path().join(LOG_FILE)).expect("log file");
        assert!(text.contains("WARN"), "{text}");
        assert!(text.contains("hello warning"), "{text}");
        assert!(text.contains("answer=42"), "{text}");
        assert!(!text.contains("hidden debug line"), "{text}");
    }

    #[test]
    fn level_names_map_to_tracing_levels() {
        assert_eq!(level_from_name(None), Level::WARN);
        assert_eq!(level_from_name(Some("error")), Level::ERROR);
        assert_eq!(level_from_name(Some("info")), Level::INFO);
        assert_eq!(level_from_name(Some("debug")), Level::DEBUG);
        assert_eq!(level_from_name(Some("trace")), Level::TRACE);
    }
}
