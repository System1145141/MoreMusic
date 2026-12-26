//! Messages the UI sends to the playback engine.

use std::path::PathBuf;

use crate::eq::EqSettings;
use crate::types::{RepeatMode, Track, TrackId};

/// One command for the player thread. The UI never touches audio state directly.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum PlayerCommand {
    /// Replace the queue with a single track and start playing it.
    Load(Track),
    /// Replace the queue with a single track and start it at `position_ms`
    /// (seek is applied on the new source before playback starts).
    LoadWithSeek {
        /// Track to load.
        track: Track,
        /// Initial position in milliseconds.
        position_ms: u64,
    },
    /// Replace the queue and start at `start`.
    PlayQueue {
        /// New queue contents.
        tracks: Vec<Track>,
        /// Index to start at (clamped).
        start: usize,
    },
    /// Replace the queue and start at `start`, seeking atomically to `position_ms`
    /// before the first audible frame (FIX-05).
    PlayQueueWithSeek {
        /// New queue contents.
        tracks: Vec<Track>,
        /// Index to start at (clamped).
        start: usize,
        /// Initial position in milliseconds.
        position_ms: u64,
    },
    /// Append tracks to the queue.
    Enqueue(Vec<Track>),
    /// Insert tracks at `index`.
    InsertAt {
        /// Insertion index (clamped to len).
        index: usize,
        /// Tracks to insert.
        tracks: Vec<Track>,
    },
    /// Insert tracks immediately after the currently playing entry (or at the end when nothing plays).
    InsertNext(Vec<Track>),
    /// Remove the entry at `index`.
    RemoveAt(usize),
    /// Move an entry from `from` to `to`.
    Move {
        /// Source index.
        from: usize,
        /// Destination index.
        to: usize,
    },
    /// Drop the whole queue.
    ClearQueue,
    /// Jump to a queue index and play it.
    JumpTo(usize),
    /// Start/resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Toggle play/pause.
    Toggle,
    /// Stop and unload.
    Stop,
    /// Seek to an absolute position.
    Seek(std::time::Duration),
    /// Seek by a relative delta (may be negative).
    SeekBy(i64),
    /// Advance to the next track.
    Next,
    /// Go back to the previous track.
    Prev,
    /// Set the output volume, 0.0..=1.0 (pre-EQ, pre-limiter).
    SetVolume(f32),
    /// Mute/unmute.
    SetMuted(bool),
    /// Set the playback rate, 0.1..=5.0.
    SetSpeed(f32),
    /// Set the repeat mode.
    SetRepeat(RepeatMode),
    /// Turn shuffle on/off.
    SetShuffle(bool),
    /// Arm or cancel "stop after the current track" (one-shot, honoured in
    /// every repeat mode; the current track finishes and the player emits Eof).
    SetStopAfterCurrent(bool),
    /// Arm or cancel "stop at the end of the current queue pass" (persistent
    /// playback setting; takes precedence over Repeat-All/Shuffle wrapping and
    /// Repeat-One looping, without modifying `SetRepeat`). Manual track skips
    /// keep working and do not clear the setting.
    SetStopAfterQueue(bool),
    /// Set the normalization gain in dB (None disables it).
    SetNormalization(Option<f32>),
    /// Replace the whole EQ state (cloned into the audio callback).
    ApplyEq(Box<EqSettings>),
    /// Enable/disable the EQ chain without losing its settings.
    SetEqEnabled(bool),
    /// Capture a reference spectrum from the live signal.
    CaptureReference,
    /// Match the current EQ against the stored reference profile.
    MatchReference,
    /// Forget the stored reference profile (`清除参考` in the plugin's advanced tab).
    ClearReference,
    /// Select the audio output device by name.
    SetDevice(Option<String>),
    /// Replace the audio output settings (sample rate, buffer, exclusive mode,
    /// crossfade, gapless, dither) so Settings changes take effect without a
    /// restart. Volume and normalization travel separately.
    SetAudioSettings(Box<crate::config::AudioSettings>),
    /// Apply local IR spatial-effect settings and an optional impulse response
    /// path (None clears the loaded IR) (M5-09).
    ApplySpatial {
        /// Spatial enable/wet/preset settings.
        settings: Box<crate::config::SpatialSettings>,
        /// Path of the selected WAV/IRS impulse response, when any.
        ir_path: Option<PathBuf>,
    },
    /// Enable or disable an external C-ABI DSP provider library; None restores
    /// the built-in chain (M5-10). `request_id` correlates the outcome events
    /// (`PlayerEvent::ExternalDspLoaded` / `ExternalDspFailed`) with the request.
    SetExternalDsp {
        /// Provider library path (`None` unloads and restores the built-in chain).
        path: Option<PathBuf>,
        /// Monotonic request identifier assigned by the caller.
        request_id: u64,
    },
    /// Seek within the current stream, loading a new source file if needed.
    SwitchSource(PathBuf),
    /// Shut the player thread down and flush state.
    Shutdown,
}

/// Identifies a queue entry regardless of reordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QueueEntryId(pub u64);

/// Acknowledgement that a command was accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAck {
    /// Command accepted.
    Ok,
    /// Command accepted but has no effect right now.
    NoOp,
    /// Command was rejected (see the accompanying message).
    Rejected,
}

/// Convenience: commands that carry a track id instead of a full track.
impl PlayerCommand {
    /// Track id affected by this command, when it is a removal-style command.
    pub fn affected(&self) -> Option<TrackId> {
        match self {
            Self::RemoveAt(_) => None,
            _ => None,
        }
    }
}
