//! Audio output, decoding, resampling and the playback state machine.
//!
//! The crate is split into six layers:
//!
//! - [`device`] — enumerate output devices and open the CPAL stream (f32 stereo,
//!   ring-buffered, opened once and never restarted for gapless playback).
//! - [`decode`] — Symphonia-backed decoding into interleaved f32 stereo, with
//!   accurate seeking.
//! - [`tempo`] — pitch-preserving time stretching for playback speed (WSOLA for 0.5–2.0×,
//!   phase vocoder for the extremes, bit-exact bypass at 1.0×).
//! - [`resample`] — Rubato-backed sample-rate conversion only.
//! - [`queue`] — pure queue/shuffle/repeat logic (no audio, fully unit tested).
//! - [`player`] — the player thread that ties them together and serves
//!   [`PlayerCommand`]s as [`PlayerEvent`]s.
//!
//! [`dsp`] holds the [`AudioChain`] boundary: the application plugs
//! the 31-band EQ in through it, so this crate never depends on a concrete DSP implementation.
//!
//! ## Queue logic
//!
//! ```
//! use mm_audio::queue::{shuffle_order, Queue};
//! use mm_core::types::Track;
//!
//! let mut queue = Queue::with_seed(7);
//! queue.replace(vec![Track::local("a.flac"), Track::local("b.flac")]);
//! assert_eq!(queue.len(), 2);
//! assert_eq!(queue.jump(0), Some(0));
//! assert_eq!(queue.next_index(), Some(1));
//! assert_eq!(shuffle_order(2, 7), shuffle_order(2, 7));
//! ```
//!
//! ## Playing something
//!
//! ```no_run
//! use mm_audio::spawn;
//! use mm_core::{AppPaths, AudioSettings, EqSettings, PlaybackState, PlayerEvent};
//!
//! let (handle, events) = spawn(AppPaths::default(), AudioSettings::default(), EqSettings::default());
//! handle.play();
//! while let Ok(event) = events.try_recv() {
//!     if let PlayerEvent::State(PlaybackState::Playing) = event {
//!         break;
//!     }
//! }
//! handle.shutdown();
//! ```
#![forbid(unsafe_code)]

pub mod decode;
pub mod device;
pub mod dsp;
pub mod player;
pub mod queue;
pub mod reference;
pub mod resample;
pub mod stream_source;
pub mod tempo;

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-audio";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use decode::{Decoder, to_stereo};
pub use device::{
    DeviceInfo, OpenOutcome, OutputConfig, OutputStream, default_device_name, find_output_device,
    list_output_devices, open_output_stream,
};
pub use dsp::{
    AudioChain, AudioChainNotification, Meters, PassthroughChain, ReferenceSpectrum, SPECTRUM_BINS,
};
pub use player::{
    FADE_MS, FadeEnvelope, PlayerHandle, PrefetchOutcome, crossfade_gains, fade_frames,
    frames_to_ms, is_stream_seek_retryable, is_stream_starvation, spawn, spawn_with_chain,
};
pub use queue::{DEFAULT_SEED, Queue, shuffle_order};
pub use reference::{CAPTURE_FRAMES, MATCH_FRAMES, MatchError, SpectrumAverage, matched_gains};
pub use resample::{MAX_SPEED, MIN_SPEED, Resampler};
pub use stream_source::{GrowableFile, StreamProgress};
pub use tempo::{StretchMode, TempoStretcher, mode_for_speed, normalize_speed};
