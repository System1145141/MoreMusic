//! Music providers: local library bridge and Kugou online source.
#![forbid(unsafe_code)]

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-provider";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
