//! Local library database, scanner, playlists and backups.
#![forbid(unsafe_code)]

/// Crate identity, useful in `--selftest` output.
pub const CRATE: &str = "mm-library";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
