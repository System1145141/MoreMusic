//! Dynamic library inspection and path resolution.

use std::ffi::{CStr, c_char};
use std::path::{Path, PathBuf};

use crate::abi::{MM_DSP_ABI_VERSION, MmDspPluginApi};
use crate::host::{DspHostError, LoadOrCallError};

/// Directory under the app config/data dir holding external DSP providers.
pub const DSP_PROVIDERS_DIR: &str = "dsp-providers";

/// Validated metadata copied out of a plugin's static info struct.
pub(crate) struct HostInfo {
    pub name: String,
    pub version: String,
    pub vendor: String,
    pub max_channels: u32,
    pub flags: u32,
}

/// Result of inspecting one candidate library (used by `--list-dsp-providers` / `--inspect-dsp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DspProviderInspection {
    /// Path of the inspected file.
    pub path: PathBuf,
    /// True when the library exports a valid version-1 entry.
    pub ok: bool,
    /// Plugin display name (empty when inspection failed).
    pub name: String,
    /// Plugin version string.
    pub version: String,
    /// Plugin vendor string.
    pub vendor: String,
    /// ABI version found in the returned struct (0 when unavailable).
    pub abi_version: u32,
    /// Maximum channels advertised by the plugin.
    pub max_channels: u32,
    /// Capability flags advertised by the plugin.
    pub flags: u32,
    /// Human-readable failure reason when `ok` is false.
    pub error: Option<String>,
}

impl DspProviderInspection {
    fn failure(path: &Path, error: impl Into<String>) -> Self {
        Self {
            path: path.to_path_buf(),
            ok: false,
            name: String::new(),
            version: String::new(),
            vendor: String::new(),
            abi_version: 0,
            max_channels: 0,
            flags: 0,
            error: Some(error.into()),
        }
    }
}

/// Directory containing user-installed providers for one config dir.
pub fn providers_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(DSP_PROVIDERS_DIR)
}

/// Resolve `provider` (a path or a library stem/file name) to a library path.
///
/// * Absolute or relative paths containing a separator are used verbatim.
/// * Otherwise the `<config_dir>/dsp-providers/` directory is scanned for an
///   exact file name or a file whose stem matches `provider`.
/// * When nothing matches, `<config_dir>/dsp-providers/<provider>` is returned so
///   the load error names the expected location.
pub fn resolve_provider_path(config_dir: &Path, provider: &str) -> PathBuf {
    let provider = provider.trim();
    let raw = Path::new(provider);
    if raw.is_absolute() || provider.contains('/') || provider.contains('\\') {
        return raw.to_path_buf();
    }
    let dir = providers_dir(config_dir);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file())
            .collect();
        candidates.sort();
        for path in &candidates {
            if path.file_name().and_then(|n| n.to_str()) == Some(provider) {
                return path.clone();
            }
        }
        for path in &candidates {
            if path.file_stem().and_then(|n| n.to_str()) == Some(provider) {
                return path.clone();
            }
        }
    }
    dir.join(provider)
}

/// Validate an API struct pointer for the host loader.
///
/// # Safety
/// `api_ptr` must be NULL or point to a readable `MmDspPluginApi` with valid
/// NUL-terminated UTF-8 info strings valid for the library's lifetime.
pub(crate) unsafe fn validate_for_host(
    path: &Path,
    api_ptr: *const MmDspPluginApi,
) -> Result<MmDspPluginApi, DspHostError> {
    if api_ptr.is_null() {
        return Err(DspHostError::call(path, LoadOrCallError::NullApi));
    }
    // SAFETY: caller contract guarantees readability of the returned struct.
    let api = unsafe { *api_ptr };
    if api.abi_version != MM_DSP_ABI_VERSION {
        return Err(DspHostError::call(
            path,
            LoadOrCallError::AbiMismatch {
                found: api.abi_version,
                expected: MM_DSP_ABI_VERSION,
            },
        ));
    }
    let expected_size = std::mem::size_of::<MmDspPluginApi>() as u32;
    if api.struct_size != expected_size {
        return Err(DspHostError::call(
            path,
            LoadOrCallError::StructSizeMismatch {
                found: api.struct_size,
                expected: expected_size,
            },
        ));
    }
    for (name, present) in [
        ("info", !api.info.is_null()),
        ("create", api.create.is_some()),
        ("destroy", api.destroy.is_some()),
        ("process", api.process.is_some()),
        ("set_parameter", api.set_parameter.is_some()),
        ("get_parameter", api.get_parameter.is_some()),
        ("reset", api.reset.is_some()),
    ] {
        if !present {
            return Err(DspHostError::call(
                path,
                LoadOrCallError::MissingFunction(name),
            ));
        }
    }
    Ok(api)
}

impl HostInfo {
    /// Read and validate the metadata strings/channel limits.
    ///
    /// # Safety
    /// `api.info` must point to a readable static `MmDspPluginInfo` whose string
    /// pointers are NULL or valid NUL-terminated UTF-8 strings for the library lifetime.
    pub(crate) unsafe fn read(path: &Path, api: &MmDspPluginApi) -> Result<Self, DspHostError> {
        // SAFETY: validate_for_host checked info is non-null; ABI guarantees a static struct.
        let info = unsafe { &*api.info };
        // SAFETY: ABI guarantees each pointer is NULL or a NUL-terminated UTF-8 string.
        let read_str = |ptr: *const c_char, field: &str| -> Result<String, DspHostError> {
            if ptr.is_null() {
                return Err(DspHostError::call(
                    path,
                    LoadOrCallError::InvalidInfo(format!("info.{field} 为 NULL")),
                ));
            }
            // SAFETY: caller guarantees NUL termination for the library lifetime.
            let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
            std::str::from_utf8(bytes).map(str::to_string).map_err(|_| {
                DspHostError::call(
                    path,
                    LoadOrCallError::InvalidInfo(format!("info.{field} 不是有效 UTF-8")),
                )
            })
        };
        let name = read_str(info.name, "name")?;
        if name.trim().is_empty() {
            return Err(DspHostError::call(
                path,
                LoadOrCallError::InvalidInfo("info.name 不能为空".to_string()),
            ));
        }
        let version = read_str(info.version, "version")?;
        let vendor = read_str(info.vendor, "vendor")?;
        if info.max_channels < 2 {
            return Err(DspHostError::call(
                path,
                LoadOrCallError::InvalidInfo(format!(
                    "info.max_channels={} 不支持立体声（至少 2）",
                    info.max_channels
                )),
            ));
        }
        Ok(Self {
            name,
            version,
            vendor,
            max_channels: info.max_channels,
            flags: info.flags,
        })
    }
}

/// Inspect one candidate library without keeping it loaded afterwards.
///
/// Never panics; any failure is reported in [`DspProviderInspection::error`].
pub fn inspect_provider(path: &Path) -> DspProviderInspection {
    if !path.is_file() {
        return DspProviderInspection::failure(path, "文件不存在");
    }
    // SAFETY: opening a foreign library runs its initializers; only trusted
    // providers should live in the providers directory. All returned pointers
    // are validated before use; the library is dropped at the end of this block.
    unsafe {
        let library = match libloading::Library::new(path) {
            Ok(library) => library,
            Err(err) => {
                return DspProviderInspection::failure(path, format!("无法加载动态库：{err}"));
            }
        };
        let entry: libloading::Symbol<unsafe extern "C" fn() -> *const MmDspPluginApi> =
            match library.get(b"moremusic_dsp_entry_v1\0") {
                Ok(symbol) => symbol,
                Err(err) => {
                    return DspProviderInspection::failure(
                        path,
                        format!("缺少导出符号 moremusic_dsp_entry_v1：{err}"),
                    );
                }
            };
        let api_ptr = entry();
        let api = match validate_for_host(path, api_ptr) {
            Ok(api) => api,
            Err(err) => return DspProviderInspection::failure(path, err.kind.to_string()),
        };
        let info = match HostInfo::read(path, &api) {
            Ok(info) => info,
            Err(err) => return DspProviderInspection::failure(path, err.kind.to_string()),
        };
        DspProviderInspection {
            path: path.to_path_buf(),
            ok: true,
            name: info.name,
            version: info.version,
            vendor: info.vendor,
            abi_version: api.abi_version,
            max_channels: info.max_channels,
            flags: info.flags,
            error: None,
        }
    }
}

/// Scan `dir` for dynamic libraries (`.dll`/`.so`/`.dylib`) and inspect each.
///
/// Results are sorted by path; missing directories yield an empty list.
pub fn scan_providers(dir: &Path) -> Vec<DspProviderInspection> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .as_deref(),
                    Some("dll" | "so" | "dylib")
                )
        })
        .collect();
    paths.sort();
    paths.iter().map(|path| inspect_provider(path)).collect()
}
