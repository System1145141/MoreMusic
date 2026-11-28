//! 31-band EQ, effects chain and metering DSP.
#![forbid(unsafe_code)]

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-dsp";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
