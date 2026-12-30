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
    /// A transport event from one application-owned online load. The same
    /// attempt covers the growing file and its final name.
    Remote {
        /// Unique load sequence assigned by the application.
        attempt: u64,
        /// Underlying track, queue, state, progress or end event.
        event: Box<PlayerEvent>,
    },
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
    /// Non-blocking streaming seek is in progress; the position clock is held
    /// until the seek target is reached (FIX-02).
    StreamSeeking {
        /// Target position in milliseconds being sought.
        target_ms: u64,
    },
    /// An external DSP provider was loaded and activated (`FLAG_REPLACES_MAIN_CHAIN`
    /// verified). Emitted by the player thread from chain notifications (FIX-08/09).
    ExternalDspLoaded {
        /// Library path that was loaded.
        path: std::path::PathBuf,
        /// Request identifier this outcome belongs to.
        request_id: u64,
        /// Plugin display name.
        name: String,
        /// Plugin version string.
        version: String,
        /// Whether the plugin replaces the built-in main chain (always true for
        /// activated providers; false-only providers are rejected at load time).
        replaces_main_chain: bool,
    },
    /// An external DSP provider failed to load, reload, or process (or lacked
    /// `FLAG_REPLACES_MAIN_CHAIN`); the player already fell back to the built-in
    /// chain. Emitted on every path so the app can persist `dsp.enabled = false`.
    ExternalDspFailed {
        /// Library path involved.
        path: std::path::PathBuf,
        /// Request identifier this failure belongs to (0 for unsolicited runtime failures).
        request_id: u64,
        /// Human-readable failure reason.
        reason: String,
    },
    /// Spatial-effect IR load/resample failed on a rebuild path; spatial was
    /// disabled so it never stays half-enabled (FIX-09).
    SpatialFailed {
        /// Human-readable failure reason.
        reason: String,
    },
    /// Fatal error; the player thread is going away.
    Error(String),
}
