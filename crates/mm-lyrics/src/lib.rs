//! LRC/KRC parsing, translation, offset and script conversion.
#![forbid(unsafe_code)]

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-lyrics";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
