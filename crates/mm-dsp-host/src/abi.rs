//! The MoreMusic DSP provider C ABI (version 1).
//!
//! This is a deliberately tiny, flat, versioned C interface: the dynamic
//! library exports exactly one symbol, [`ENTRY_SYMBOL`], returning a pointer to
//! a static [`MmDspPluginApi`]. The host validates `abi_version` and
//! `struct_size` before calling any function pointer. See
//! `docs/dsp-provider-abi.md` and `moremusic_dsp.h` for the C-side contract.

use std::ffi::{c_char, c_void};

/// ABI version understood by this host.
pub const MM_DSP_ABI_VERSION: u32 = 1;
/// Exported entry symbol name (without the trailing NUL).
pub const ENTRY_SYMBOL: &str = "moremusic_dsp_entry_v1";
/// `flags` bit 0: the provider replaces the built-in EQ/effects main chain.
pub const FLAG_REPLACES_MAIN_CHAIN: u32 = 1;

/// Static descriptive metadata returned by the plugin.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MmDspPluginInfo {
    /// UTF-8, NUL-terminated plugin display name (must be non-empty).
    pub name: *const c_char,
    /// UTF-8, NUL-terminated plugin version string (may be empty).
    pub version: *const c_char,
    /// UTF-8, NUL-terminated vendor string (may be empty).
    pub vendor: *const c_char,
    /// Maximum interleaved channels the plugin accepts (must be >= 2).
    pub max_channels: u32,
    /// Capability bits (see [`FLAG_REPLACES_MAIN_CHAIN`]).
    pub flags: u32,
}

/// Function table + metadata returned by `moremusic_dsp_entry_v1()`.
///
/// Field order must stay identical to `MmDspPluginApi` in `moremusic_dsp.h`.
/// All function pointers are required except `latency_frames`, which may be
/// NULL when the plugin introduces no latency.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MmDspPluginApi {
    /// Must equal [`MM_DSP_ABI_VERSION`].
    pub abi_version: u32,
    /// Must equal `size_of::<MmDspPluginApi>()` as compiled by the plugin.
    pub struct_size: u32,
    /// Static info struct; must remain valid for the plugin's lifetime.
    pub info: *const MmDspPluginInfo,
    /// Create an instance for `sample_rate`/`channels`; NULL = failure.
    pub create: Option<unsafe extern "C" fn(sample_rate: u32, channels: u32) -> *mut c_void>,
    /// Destroy an instance created by `create`.
    pub destroy: Option<unsafe extern "C" fn(handle: *mut c_void)>,
    /// Process interleaved stereo f32 in place. Returns 0 on success, non-zero on failure.
    pub process: Option<
        unsafe extern "C" fn(
            handle: *mut c_void,
            interleaved: *mut f32,
            frames: u32,
            channels: u32,
        ) -> i32,
    >,
    /// Set a float parameter by UTF-8 key. Returns 0 on success.
    pub set_parameter:
        Option<unsafe extern "C" fn(handle: *mut c_void, key: *const c_char, value: f32) -> i32>,
    /// Read a float parameter by UTF-8 key into `out_value`. Returns 0 on success.
    pub get_parameter: Option<
        unsafe extern "C" fn(handle: *mut c_void, key: *const c_char, out_value: *mut f32) -> i32,
    >,
    /// Reported processing latency in frames (optional, may be NULL = 0).
    pub latency_frames: Option<unsafe extern "C" fn(handle: *mut c_void) -> u32>,
    /// Clear internal delay/convolution state (seek, track change, device switch).
    pub reset: Option<unsafe extern "C" fn(handle: *mut c_void)>,
}
