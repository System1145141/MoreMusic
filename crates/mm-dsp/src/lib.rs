//! 31-band equalizer, effects bus and metering DSP.
//!
//! This crate is a 1:1 port of the MoeKoe 31-band EQ browser plugin
//! (WebAudio graph) into offline Rust DSP. The plugin's quirks are part of the
//! contract and are reproduced on purpose; see the module docs for the ones
//! that change the sound.
//!
//! Entry point for the audio thread is [Chain], which implements [DspChain].

#![forbid(unsafe_code)]

pub mod biquad;
pub mod chain;
pub mod convolver;
pub mod dither;
pub mod dynamic_eq;
pub mod dynamics;
pub mod effects;
pub mod eq;
pub mod linear_phase;
pub mod lzstring;
pub mod meter;
pub mod presets_store;
pub mod sharecode;
pub mod spatial;

pub use biquad::{Biquad, BiquadCoeffs, BiquadKind};
pub use chain::Chain;
pub use convolver::{OverlapSaveConvolver, PartitionedConvolver};
pub use dither::Dither;
pub use dynamic_eq::DynamicEq;
pub use dynamics::{Compressor, Limiter, TruePeakLimiter};
pub use linear_phase::{LinearPhaseEq, LinearPhaseKernel};
pub use meter::{Meters, SPECTRUM_BARS, SpectrumAnalyser};
pub use presets_store::{CustomPreset, PresetError, PresetStore};
pub use sharecode::{ALL_SHARE_GROUPS, ShareCodeError, ShareGroup, decode, encode};
pub use spatial::{
    ImpulseResponse, SPATIAL_FADE_MS, SPATIAL_PRESETS_DIR, SpatialError, delete_spatial_preset,
    import_spatial_preset, load_impulse_response, rename_spatial_preset, resample_impulse_response,
    spatial_presets_dir,
};

/// Crate identity, useful in the --selftest output.
pub const CRATE: &str = "mm-dsp";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The audio-thread contract shared with mm-app and mm-audio.
///
/// Implementations are stereo, interleaved f32, allocation free at block
/// rate once constructed, and sample-exactly reproducible for identical input.
pub trait DspChain: Send {
    /// Process interleaved stereo samples in place.
    fn process(&mut self, buf: &mut [f32], sample_rate: u32);
    /// Apply a new settings snapshot. Must not allocate on the audio path.
    fn set_settings(&mut self, eq: &mm_core::EqSettings);
    /// Latest meters snapshot.
    fn meters(&self) -> Meters;
    /// Clear all filter, delay and convolution state.
    fn reset(&mut self);
    /// Total latency of the active graph in frames at sample_rate.
    fn latency_frames(&self, sample_rate: u32) -> u32;
}
