//! Unified cross-platform media session facade.
//!
//! [`SmtcSession`] and [`MprisSession`] have identical signatures on every operating system:
//! - Windows implements [`SmtcSession`] via System Media Transport Controls (`smtc` module);
//!   on other platforms [`SmtcSession::start`] returns `Ok(None)`.
//! - Linux implements [`MprisSession`] via D-Bus MPRIS (`mpris` module); on other platforms
//!   [`MprisSession::start`] returns `Ok(None)`.
//!
//! Callers (e.g. `mm-app`) construct the session(s) for their platform without `#[cfg]` blocks,
//! push [`MediaSnapshot`] updates, and drain [`MediaCommand`] values from the channel passed to
//! `start`. Both session types emit commands through non-blocking channel sends and never panic
//! on backend/OS errors.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub use crate::mpris::MprisSession;
pub use crate::smtc::SmtcSession;

/// A playback/media control command requested by an OS media surface.
///
/// `Eq` is intentionally not derived because `SetVolume` carries an `f32`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    SeekByMs(i64),
    SeekToMs(u64),
    SetVolume(f32),
    Raise,
    Quit,
}

/// Playback state reported to the OS media surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaPlayback {
    Playing,
    Paused,
    #[default]
    Stopped,
}

/// Immutable snapshot of playback state pushed to the OS media surface.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaSnapshot {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub position_ms: u64,
    pub playback: MediaPlayback,
    pub volume: f32,
    pub muted: bool,
    pub can_seek: bool,
    pub cover_path: Option<std::path::PathBuf>,
    /// Unix milliseconds when `position_ms` was captured (0 = unknown). MPRIS uses it to
    /// extrapolate the current position without needing a D-Bus property update per tick.
    pub position_updated_at_ms: u64,
}

impl Default for MediaSnapshot {
    fn default() -> Self {
        Self {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            position_ms: 0,
            playback: MediaPlayback::Stopped,
            volume: 1.0,
            muted: false,
            can_seek: false,
            cover_path: None,
            position_updated_at_ms: 0,
        }
    }
}

/// Compute the live position in milliseconds at `now_ms`, extrapolating forward while playing
/// from `position_ms` / `position_updated_at_ms` and clamping to `duration_ms` when known.
pub fn effective_position_ms(snapshot: &MediaSnapshot, now_ms: u64) -> u64 {
    let mut pos = snapshot.position_ms;
    if snapshot.playback == MediaPlayback::Playing && snapshot.position_updated_at_ms > 0 {
        let elapsed = now_ms.saturating_sub(snapshot.position_updated_at_ms);
        pos = pos.saturating_add(elapsed);
    }
    if snapshot.duration_ms > 0 {
        pos = pos.min(snapshot.duration_ms);
    }
    pos
}

/// Current Unix timestamp in milliseconds (0 if the system clock precedes the epoch).
pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Convert a local cover path into a percent-encoded `file://` URI for MPRIS `mpris:artUrl`.
pub fn file_uri_from_path(path: &Path) -> String {
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    let mut out = String::from("file://");
    for byte in bytes {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn defaults_are_sane_and_stopped() {
        let snap = MediaSnapshot::default();
        assert_eq!(snap.playback, MediaPlayback::Stopped);
        assert_eq!(MediaPlayback::default(), MediaPlayback::Stopped);
        assert_eq!(snap.volume, 1.0);
        assert_eq!(snap.duration_ms, 0);
        assert_eq!(snap.position_ms, 0);
        assert!(!snap.muted);
        assert!(!snap.can_seek);
        assert!(snap.cover_path.is_none());
    }

    #[test]
    fn effective_position_extrapolates_only_when_playing_and_clamps() {
        let mut snap = MediaSnapshot {
            position_ms: 1_000,
            position_updated_at_ms: 10_000,
            duration_ms: 2_000,
            playback: MediaPlayback::Playing,
            ..MediaSnapshot::default()
        };
        assert_eq!(effective_position_ms(&snap, 10_500), 1_500);
        assert_eq!(
            effective_position_ms(&snap, 12_000),
            2_000,
            "clamped to duration"
        );
        assert_eq!(
            effective_position_ms(&snap, 9_000),
            1_000,
            "clock skew never subtracts"
        );
        snap.playback = MediaPlayback::Paused;
        assert_eq!(
            effective_position_ms(&snap, 10_800),
            1_000,
            "paused does not advance"
        );
        snap.playback = MediaPlayback::Playing;
        snap.position_updated_at_ms = 0;
        assert_eq!(
            effective_position_ms(&snap, 10_800),
            1_000,
            "no anchor means no extrapolation"
        );
        snap.position_updated_at_ms = 10_000;
        snap.duration_ms = 0;
        assert_eq!(
            effective_position_ms(&snap, 15_000),
            6_000,
            "unknown duration has no upper clamp"
        );
    }

    #[test]
    fn file_uri_percent_encodes_spaces_and_non_ascii() {
        let uri = file_uri_from_path(&PathBuf::from("/tmp/My Cover 测试.jpg"));
        assert!(uri.starts_with("file:///tmp/My%20Cover%20"));
        assert!(uri.ends_with(".jpg"));
        assert!(!uri.contains(' '));
        assert_eq!(
            file_uri_from_path(&PathBuf::from("/a/b-c_d~1.png")),
            "file:///a/b-c_d~1.png"
        );
    }

    #[test]
    fn commands_support_partialeq() {
        assert_eq!(MediaCommand::Play, MediaCommand::Play);
        assert_ne!(MediaCommand::SeekByMs(5), MediaCommand::SeekToMs(5));
        assert_eq!(MediaCommand::SetVolume(0.5), MediaCommand::SetVolume(0.5));
    }
}
