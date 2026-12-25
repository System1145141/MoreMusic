//! Messages the playback engine sends back to the UI.

use crate::types::{PlaybackState, Track};

/// A snapshot of the spectrum analyser, pre- and post-EQ.
#[derive(Debug, Clone, Default)]
pub struct SpectrumFrame {
    /// Magnitudes before the EQ chain (0.0..=1.0), `bins` long.
    pub input: Vec<f32>,
    /// Magnitudes after the EQ chain (0.0..=1.0), `bins` long.
    pub output: Vec<f32>,
    /// Sample rate the frame was measured at.
    pub sample_rate: u32,
}

/// Everything the player reports to the UI.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum PlayerEvent {
    /// Transport state changed.
    State(PlaybackState),
    /// A different track became current.
    Track(Option<Track>),
    /// Position/duration update (throttled to ~10 Hz).
    Position {
        /// Current position in milliseconds.
        position_ms: u64,
        /// Duration in milliseconds (0 when unknown).
        duration_ms: u64,
    },
    /// The queue changed (after enqueue/remove/move/shuffle).
    Queue(Vec<Track>),
    /// Volume changed (0.0..=1.0).
    Volume(f32),
    /// Mute flag changed.
    Muted(bool),
    /// Playback speed changed.
    Speed(f32),
    /// Repeat/shuffle changed.
    Mode {
        /// Current repeat mode.
        repeat: crate::types::RepeatMode,
        /// Whether shuffle is on.
        shuffle: bool,
    },
    /// EQ state was replaced by the engine (reference matching, import).
    Eq(Box<crate::eq::EqSettings>),
    /// A reference profile was captured.
    ReferenceCaptured,
    /// Spectrum data for the visualiser (throttled to ~30 Hz).
    Spectrum(SpectrumFrame),
    /// Output device actually in use.
    Device(Option<String>),
    /// End of the queue/track reached without a follow-up.
    Eof,
    /// Non-fatal error to surface in the status bar.
    Warning(String),
    /// Streaming playback ran dry and is waiting for buffering/re-fetch (M5-07).
    StreamStalled {
        /// Position in milliseconds when the stall was detected.
        position_ms: u64,
        /// Track duration in milliseconds (0 when unknown).
        duration_ms: u64,
    },
    /// Fatal error; the player thread is going away.
    Error(String),
}
