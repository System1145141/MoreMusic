//! Audio output, decoding, resampling and the playback state machine.
#![forbid(unsafe_code)]

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-audio";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
