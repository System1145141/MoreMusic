//! Isolated host for MoreMusic C-ABI DSP provider dynamic libraries (M5-10).
//!
//! # Safety boundary
//!
//! This is the **only** crate in the workspace that allows `unsafe`: loading and
//! calling a foreign dynamic library cannot be expressed safely. Every `unsafe`
//! block lives in `loader.rs` / `host.rs`, and the public API exposes only safe
//! types ([`DspHost`], [`inspect_provider`], [`scan_providers`]). Callers in mm-app
//! and mm-audio never write `unsafe`.
//!
//! A provider runs in-process: a crash inside plugin code cannot be caught. Only
//! trusted libraries should be placed in `<config_dir>/dsp-providers/`. The host
//! validates the ABI version/size and required symbols on load, and every
//! non-zero return from `process`/parameter calls disables the instance
//! (`DspHost::is_failed`) so the app layer can fall back to the built-in chain.
#![warn(missing_docs)]
#![deny(unsafe_op_in_unsafe_fn)]

pub mod abi;
mod host;
mod loader;

#[cfg(test)]
mod tests;

pub use abi::{
    ENTRY_SYMBOL, FLAG_REPLACES_MAIN_CHAIN, MM_DSP_ABI_VERSION, MmDspPluginApi, MmDspPluginInfo,
};
pub use host::{DspHost, DspHostError, LoadOrCallError};
pub use loader::{
    DspProviderInspection, inspect_provider, providers_dir, resolve_provider_path, scan_providers,
};

/// Crate identity reported by `--selftest`.
pub const CRATE: &str = "mm-dsp-host";
/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
