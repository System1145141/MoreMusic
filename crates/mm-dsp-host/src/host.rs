//! Safe loaded-provider instance used by the audio pipeline.

use std::ffi::{CString, c_void};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::abi::{FLAG_REPLACES_MAIN_CHAIN, MmDspPluginApi};
use crate::loader::{HostInfo, validate_for_host};

/// Errors from loading or driving an external DSP provider.
#[derive(Debug, Error)]
#[error("DSP 插件错误（{path}）：{kind}")]
pub struct DspHostError {
    /// Library path involved (empty for call-time errors).
    pub path: PathBuf,
    /// Error kind.
    pub kind: LoadOrCallError,
}

/// Inner error kinds.
#[derive(Debug, Error)]
pub enum LoadOrCallError {
    /// The library could not be opened.
    #[error("无法加载动态库：{0}")]
    Open(String),
    /// The entry symbol is missing.
    #[error("缺少导出符号 moremusic_dsp_entry_v1：{0}")]
    MissingSymbol(String),
    /// The entry returned NULL.
    #[error("插件入口返回了 NULL")]
    NullApi,
    /// ABI version mismatch.
    #[error("ABI 版本不匹配：插件为 {found}，宿主支持 {expected}")]
    AbiMismatch {
        /// ABI version returned by the library.
        found: u32,
        /// ABI version supported by this host.
        expected: u32,
    },
    /// Struct size mismatch.
    #[error("ABI 结构大小不匹配：插件为 {found} 字节，宿主期望 {expected} 字节")]
    StructSizeMismatch {
        /// Struct size reported by the library.
        found: u32,
        /// Struct size expected by this host.
        expected: u32,
    },
    /// A required function pointer is NULL.
    #[error("ABI 缺少必需的函数指针：{0}")]
    MissingFunction(&'static str),
    /// Invalid metadata string/field.
    #[error("插件元数据无效：{0}")]
    InvalidInfo(String),
    /// `create` returned NULL.
    #[error("插件实例创建失败（create 返回 NULL）")]
    CreateFailed,
    /// `process` returned a non-zero status (instance is now disabled).
    #[error("插件处理失败（process 返回 {0}）；已自动禁用")]
    ProcessFailed(i32),
    /// The instance already failed and stays disabled until reloaded.
    #[error("插件已因先前失败被禁用，需重新加载")]
    Disabled,
    /// Parameter key contained a NUL byte.
    #[error("参数名包含非法 NUL 字符")]
    InvalidParameterName,
    /// `set_parameter`/`get_parameter` returned non-zero.
    #[error("插件参数操作失败（返回 {0}）")]
    ParameterFailed(i32),
    /// Invalid sample rate or channel count.
    #[error("无效的音频格式：{0} Hz / {1} 声道")]
    InvalidFormat(u32, u32),
}

/// A loaded external DSP provider instance (safe wrapper over the C ABI).
///
/// The instance is owned by one thread at a time (`Send`, not `Sync`): create it
/// on the UI/build thread, then move it into the audio feeder thread. The C
/// contract forbids concurrent calls on one handle.
pub struct DspHost {
    api: MmDspPluginApi,
    handle: *mut c_void,
    library: Option<libloading::Library>,
    path: PathBuf,
    name: String,
    version: String,
    vendor: String,
    max_channels: u32,
    flags: u32,
    sample_rate: u32,
    channels: u32,
    failed: bool,
}

// SAFETY: the handle is only ever accessed through `&mut self`/`&self` on one
// thread at a time (the struct is not `Sync`); ownership may move between
// threads during audio hand-off as long as the plugin's contract permits it.
unsafe impl Send for DspHost {}

impl DspHost {
    /// Load `path` and create an instance for `sample_rate` / `channels`.
    pub fn load(path: &Path, sample_rate: u32, channels: u32) -> Result<Self, DspHostError> {
        if sample_rate < 8_000 || channels == 0 {
            return Err(DspHostError::call(
                path,
                LoadOrCallError::InvalidFormat(sample_rate, channels),
            ));
        }
        // SAFETY: opening a foreign library runs its initializers; only trusted
        // providers belong in the providers directory. All returned pointers are
        // validated (NULL/ABI/size/function table/UTF-8) before use.
        unsafe {
            let library = libloading::Library::new(path)
                .map_err(|err| DspHostError::call(path, LoadOrCallError::Open(err.to_string())))?;
            let entry: libloading::Symbol<unsafe extern "C" fn() -> *const MmDspPluginApi> =
                library.get(b"moremusic_dsp_entry_v1\0").map_err(|err| {
                    DspHostError::call(path, LoadOrCallError::MissingSymbol(err.to_string()))
                })?;
            let api_ptr = entry();
            let api = validate_for_host(path, api_ptr)?;
            let HostInfo {
                name,
                version,
                vendor,
                max_channels,
                flags,
            } = HostInfo::read(path, &api)?;
            if channels > max_channels {
                return Err(DspHostError::call(
                    path,
                    LoadOrCallError::InvalidInfo(format!(
                        "请求 {} 声道超过插件上限 {} 声道",
                        channels, max_channels
                    )),
                ));
            }
            let create = api.create.expect("validated");
            let handle = create(sample_rate, channels);
            if handle.is_null() {
                return Err(DspHostError::call(path, LoadOrCallError::CreateFailed));
            }
            Ok(Self {
                api,
                handle,
                library: Some(library),
                path: path.to_path_buf(),
                name,
                version,
                vendor,
                max_channels,
                flags,
                sample_rate,
                channels,
                failed: false,
            })
        }
    }

    /// Plugin display name.
    pub fn name(&self) -> &str {
        &self.name
    }
    /// Plugin version string.
    pub fn version(&self) -> &str {
        &self.version
    }
    /// Plugin vendor string.
    pub fn vendor(&self) -> &str {
        &self.vendor
    }
    /// Path the library was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Channels the instance was created for.
    pub fn channels(&self) -> u32 {
        self.channels
    }
    /// Sample rate the instance was created for.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    /// Maximum channels advertised by the plugin.
    pub fn max_channels(&self) -> u32 {
        self.max_channels
    }
    /// True when the plugin advertises that it replaces the built-in main chain.
    pub fn replaces_main_chain(&self) -> bool {
        self.flags & FLAG_REPLACES_MAIN_CHAIN != 0
    }
    /// True after a process/parameter failure disabled this instance.
    pub fn is_failed(&self) -> bool {
        self.failed
    }
    /// ABI version reported by the plugin (always 1 once loaded).
    pub fn abi_version(&self) -> u32 {
        self.api.abi_version
    }

    /// Process one interleaved block in place.
    pub fn process(&mut self, buf: &mut [f32]) -> Result<(), DspHostError> {
        if self.failed {
            return Err(DspHostError::call(&self.path, LoadOrCallError::Disabled));
        }
        let channels = self.channels as usize;
        let frames = buf.len() / channels.max(1);
        if frames == 0 {
            return Ok(());
        }
        let process = self.api.process.expect("validated");
        // SAFETY: `handle` was created by `create`; `buf` is valid for
        // `frames * channels` f32 values (a trailing partial frame is excluded).
        let code = unsafe { process(self.handle, buf.as_mut_ptr(), frames as u32, self.channels) };
        if code != 0 {
            self.failed = true;
            tracing::error!(plugin = %self.name, path = %self.path.display(), code, "external DSP process failed; disabling provider");
            return Err(DspHostError::call(
                &self.path,
                LoadOrCallError::ProcessFailed(code),
            ));
        }
        Ok(())
    }

    /// Set one float parameter by key.
    pub fn set_parameter(&mut self, key: &str, value: f32) -> Result<(), DspHostError> {
        self.ensure_enabled()?;
        let c_key = CString::new(key)
            .map_err(|_| DspHostError::call(&self.path, LoadOrCallError::InvalidParameterName))?;
        let f = self.api.set_parameter.expect("validated");
        // SAFETY: handle valid; c_key is NUL-terminated UTF-8.
        let code = unsafe { f(self.handle, c_key.as_ptr(), value) };
        if code != 0 {
            return Err(DspHostError::call(
                &self.path,
                LoadOrCallError::ParameterFailed(code),
            ));
        }
        Ok(())
    }

    /// Read one float parameter by key.
    pub fn get_parameter(&self, key: &str) -> Result<f32, DspHostError> {
        if self.failed {
            return Err(DspHostError::call(&self.path, LoadOrCallError::Disabled));
        }
        let c_key = CString::new(key)
            .map_err(|_| DspHostError::call(&self.path, LoadOrCallError::InvalidParameterName))?;
        let f = self.api.get_parameter.expect("validated");
        let mut out = 0.0f32;
        // SAFETY: handle valid; c_key NUL-terminated; out is a valid f32 slot.
        let code = unsafe { f(self.handle, c_key.as_ptr(), &mut out) };
        if code != 0 {
            return Err(DspHostError::call(
                &self.path,
                LoadOrCallError::ParameterFailed(code),
            ));
        }
        Ok(out)
    }

    /// Reported latency in frames (0 when the plugin has no `latency_frames`).
    pub fn latency_frames(&self) -> u32 {
        match self.api.latency_frames {
            // SAFETY: handle valid while self is alive.
            Some(f) => unsafe { f(self.handle) },
            None => 0,
        }
    }

    /// Clear the plugin's internal delay/convolution state.
    pub fn reset(&mut self) {
        if let Some(f) = self.api.reset {
            // SAFETY: handle valid while self is alive.
            unsafe { f(self.handle) };
        }
    }

    fn ensure_enabled(&self) -> Result<(), DspHostError> {
        if self.failed {
            Err(DspHostError::call(&self.path, LoadOrCallError::Disabled))
        } else {
            Ok(())
        }
    }
}

impl std::fmt::Debug for DspHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DspHost")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("path", &self.path)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("failed", &self.failed)
            .finish()
    }
}

impl Drop for DspHost {
    fn drop(&mut self) {
        if let Some(destroy) = self.api.destroy {
            // SAFETY: `handle` was returned by `create` and is destroyed once here.
            unsafe { destroy(self.handle) };
        }
        self.handle = std::ptr::null_mut();
        // The `library` field is dropped after this method returns, i.e. only
        // after the plugin instance was destroyed.
        let _ = self.library.take();
    }
}

impl DspHostError {
    pub(crate) fn call(path: &Path, kind: LoadOrCallError) -> Self {
        Self {
            path: path.to_path_buf(),
            kind,
        }
    }
}
