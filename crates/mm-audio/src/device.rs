//! Output device enumeration and stream construction (CPAL 0.18).
//!
//! The player asks this module for an interleaved **stereo f32** stream and then only needs to
//! fill stereo blocks. Everything device-specific lives here:
//!
//! - the device list shown in the settings screen (`list_output_devices`),
//! - config resolution (device clause of `AudioSettings`, sample rate, buffer size),
//! - channel fan-out (mono devices get a down-mix, surround devices get L/R plus silence),
//! - one automatic fallback to the system default device when the requested device fails.
//!
//! ## Buffer sizing
//!
//! `config.audio.buffer_ms` is clamped to 10..=500 ms and translated into frames at the chosen
//! rate. When the device publishes a supported buffer range the request is clamped into it; when
//! the backend does not expose buffer sizes at all (`SupportedBufferSize::Unknown`) the
//! backend default is used and a warning is surfaced.
//!
//! ## Exclusive mode
//!
//! On Windows, `AudioSettings::exclusive` opens a WASAPI exclusive stream through
//! [`mm_platform::open_exclusive`] (stereo PCM 16/24/32-bit, event-driven, format negotiated
//! from the requested rate / device mix rate / standard rates). On Linux, it opens a physical
//! ALSA `hw` PCM via the same `open_exclusive` API. When that fails (device busy, missing, or
//! no supported format) a Chinese warning is added and the existing shared CPAL stream is
//! opened instead. On other platforms the request adds a platform notice and stays shared.
//! [`OutputStream::is_exclusive`] and [`OpenOutcome::is_exclusive`] report which backend
//! actually opened the stream; `DeviceInfo::is_exclusive_capable` still describes the *host*
//! in principle.
//!
//! ## Realtime discipline
//!
//! The data callback never allocates and never locks after the first block: the fill closure is
//! moved out of its `Mutex` slot on the first callback, and afterwards the slot is never touched.
//! Only the channel fan-out writes into the device buffer.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    BufferSize, SampleFormat, StreamConfig, SupportedBufferSize, SupportedStreamConfigRange,
};
use mm_core::{AudioSettings, MError, Result as MResult};

/// Lower clamp for `AudioSettings::buffer_ms`.
pub const MIN_BUFFER_MS: u32 = 10;
/// Upper clamp for `AudioSettings::buffer_ms`.
pub const MAX_BUFFER_MS: u32 = 500;
/// Sample rate used when neither the settings nor the device declare one.
pub const FALLBACK_RATE: u32 = 48_000;

/// Standard rates checked against the ranges a device advertises.
const STANDARD_RATES: [u32; 11] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
];

/// How long CPAL may take to bring a stream up before giving up.
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);

/// Frames in the per-callback mapping scratch buffer (never reallocated).
const SCRATCH_FRAMES: usize = 2_048;

/// Public description of one output device, as shown in the settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Human-readable device name (CPAL's display name).
    pub name: String,
    /// Whether this is the system default output device.
    pub is_default: bool,
    /// Highest channel count the device advertises (0 = unknown).
    pub channels: u16,
    /// Standard sample rates inside the advertised ranges (sorted, may be empty when unknown).
    pub sample_rates: Vec<u32>,
    /// Whether the current host can do exclusive mode in principle (see module docs).
    pub is_exclusive_capable: bool,
}

impl DeviceInfo {
    /// Whether the device advertises support for `rate`.
    ///
    /// An empty rate list means "unknown" and accepts everything.
    pub fn supports_rate(&self, rate: u32) -> bool {
        self.sample_rates.is_empty() || self.sample_rates.contains(&rate)
    }

    /// Whether the device can carry two channels.
    pub fn supports_stereo(&self) -> bool {
        self.channels == 0 || self.channels >= 2
    }
}

/// What the player asks for when opening the output stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputConfig {
    /// Preferred device name (`None` = system default).
    pub device: Option<String>,
    /// Requested sample rate (`None` = follow the device default).
    pub sample_rate: Option<u32>,
    /// Requested buffer size in milliseconds (clamped to 10..=500).
    pub buffer_ms: u32,
    /// Whether the user asked for exclusive mode.
    pub exclusive: bool,
}

impl OutputConfig {
    /// Build the request from the persisted audio settings.
    pub fn from_settings(settings: &AudioSettings) -> Self {
        Self {
            device: settings.device.clone(),
            sample_rate: settings.sample_rate,
            buffer_ms: settings.buffer_ms,
            exclusive: settings.exclusive,
        }
    }

    /// `buffer_ms` clamped to the supported 10..=500 ms window.
    pub fn buffer_ms_clamped(&self) -> u32 {
        self.buffer_ms.clamp(MIN_BUFFER_MS, MAX_BUFFER_MS)
    }

    /// Buffer size in frames at `sample_rate` (at least one frame).
    pub fn buffer_frames(&self, sample_rate: u32) -> u32 {
        let frames = u64::from(sample_rate) * u64::from(self.buffer_ms_clamped()) / 1_000;
        frames.clamp(1, u64::from(u32::MAX)) as u32
    }
}

/// Which backend actually opened the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    /// Shared CPAL stream (every platform).
    Shared,
    /// Exclusive stream from `mm-platform` (WASAPI on Windows, ALSA `hw` on Linux).
    Exclusive,
}

impl OutputMode {
    fn is_exclusive(self) -> bool {
        matches!(self, Self::Exclusive)
    }
}

/// Per-stream notifications. Only the player thread reads the clock.
#[derive(Default)]
struct StreamSignals {
    xrun: AtomicBool,
    recovery: AtomicU8,
    failed: AtomicBool,
}

impl StreamSignals {
    // A new burst must be distinguishable from an ongoing one even if both
    // the successful callback and the next error arrive between player ticks.
    const HEALTHY: u8 = 0;
    const REPORTED: u8 = 1;
    const TIMING: u8 = 2;

    fn underrun(&self) {
        if self
            .recovery
            .compare_exchange(
                Self::HEALTHY,
                Self::REPORTED,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            self.xrun.store(true, Ordering::Relaxed);
        }
    }

    fn report(&self, err: cpal::Error, on_error: &dyn Fn(String)) {
        use cpal::ErrorKind;
        match err.kind() {
            // CPAL re-primes the stream itself and reports a separate error
            // if that fails. No need to reopen the decoder on an underrun.
            ErrorKind::Xrun => self.underrun(),
            ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied => {}
            // ALSA can report a burst of unclassified I/O errors from
            // snd_pcm_avail_delay during recovery. Its worker keeps polling.
            // Give it a chance to deliver audio before declaring the stream lost.
            #[cfg(target_os = "linux")]
            ErrorKind::BackendError
                if err.message().is_some_and(|message| {
                    message.contains("'snd_pcm_avail_delay'") && message.ends_with(" (5)'")
                }) =>
            {
                self.underrun();
            }
            _ => {
                if !self.failed.swap(true, Ordering::Relaxed) {
                    on_error(format!("音频流错误：{err}"));
                }
            }
        }
    }

    fn data_ready(&self) {
        self.recovery.store(Self::HEALTHY, Ordering::Relaxed);
    }

    fn stalled(&self, since: &mut Option<Instant>, now: Instant, grace: Duration) -> bool {
        match self.recovery.compare_exchange(
            Self::REPORTED,
            Self::TIMING,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => *since = Some(now),
            Err(Self::TIMING) => return now.duration_since(*since.get_or_insert(now)) >= grace,
            Err(_) => *since = None,
        }
        false
    }
}

/// The opened backend: shared CPAL or WASAPI/ALSA exclusive from `mm-platform`.
enum Backend {
    Shared {
        stream: cpal::Stream,
        signals: Arc<StreamSignals>,
        error_since: Option<Instant>,
    },
    Exclusive(mm_platform::ExclusiveStream),
}

/// A successfully opened stereo f32 output stream.
///
/// The fill callback contract is always interleaved stereo `f32`; the exclusive WASAPI backend
/// converts to the negotiated PCM format on its render thread. Use [`Self::is_exclusive`] to
/// see which backend actually opened.
pub struct OutputStream {
    backend: Backend,
    info: DeviceInfo,
    mode: OutputMode,
    sample_rate: u32,
    channels: u16,
    buffer_frames: u32,
    paused: AtomicBool,
}

impl std::fmt::Debug for OutputStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputStream")
            .field("device", &self.info.name)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("buffer_frames", &self.buffer_frames)
            .field("exclusive", &self.is_exclusive())
            .field("paused", &self.paused.load(Ordering::Relaxed))
            .finish()
    }
}

impl OutputStream {
    /// Description of the device actually opened (may differ from the requested one after a
    /// fallback; check `OpenOutcome::fallback_error`).
    pub fn device(&self) -> &DeviceInfo {
        &self.info
    }

    /// Name of the device actually opened.
    pub fn device_name(&self) -> &str {
        &self.info.name
    }

    /// Sample rate the hardware runs at.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channel count of the hardware buffer (1, 2 or more).
    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Output buffer size in frames, using the accepted request when the backend
    /// cannot report the negotiated size (0 = unknown).
    pub fn buffer_frames(&self) -> u32 {
        self.buffer_frames
    }

    /// Coalesce backend underruns until the player thread next refills the ring.
    pub(crate) fn take_xrun(&self) -> bool {
        match &self.backend {
            Backend::Shared { signals, .. } => signals.xrun.swap(false, Ordering::Relaxed),
            Backend::Exclusive(_) => false,
        }
    }

    /// Only the player thread times recovery. A paused stream cannot provide
    /// evidence of progress, so start a fresh interval when playback resumes.
    pub(crate) fn backend_stalled(&mut self, now: Instant) -> bool {
        let Backend::Shared {
            signals,
            error_since,
            ..
        } = &mut self.backend
        else {
            return false;
        };
        if self.paused.load(Ordering::Relaxed) {
            *error_since = None;
            return false;
        }
        let two_periods = Duration::from_secs_f64(
            2.0 * f64::from(self.buffer_frames) / f64::from(self.sample_rate.max(1)),
        );
        signals.stalled(
            error_since,
            now,
            two_periods.max(Duration::from_millis(500)),
        )
    }

    /// Whether the stream is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Whether the stream opened in real exclusive mode (Windows WASAPI or Linux ALSA `hw`).
    /// Shared CPAL streams report `false`.
    pub fn is_exclusive(&self) -> bool {
        self.mode.is_exclusive()
    }

    /// Start (or resume) the data callback. Returns `false` when the backend refused.
    pub fn resume(&self) -> bool {
        let resumed = match &self.backend {
            Backend::Shared { stream, .. } => match stream.play() {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!("failed to resume output stream: {err}");
                    false
                }
            },
            Backend::Exclusive(stream) => {
                let ok = stream.resume();
                if !ok {
                    tracing::warn!("failed to resume exclusive output stream");
                }
                ok
            }
        };
        if resumed {
            self.paused.store(false, Ordering::Relaxed);
        }
        resumed
    }

    /// Pause the data callback. Returns `false` when the backend refused.
    pub fn pause(&self) -> bool {
        // A newly opened ALSA output is still PREPARED. Pausing it before its
        // first play (or pausing it again on close) can fail with EBADFD.
        if self.is_paused() {
            return true;
        }
        let paused = match &self.backend {
            Backend::Shared { stream, .. } => match stream.pause() {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!("failed to pause output stream: {err}");
                    false
                }
            },
            Backend::Exclusive(stream) => {
                let ok = stream.pause();
                if !ok {
                    tracing::warn!("failed to pause exclusive output stream");
                }
                ok
            }
        };
        if paused {
            self.paused.store(true, Ordering::Relaxed);
        }
        paused
    }
}

/// Result of opening the output stream.
#[derive(Debug)]
pub struct OpenOutcome {
    /// The open stream.
    pub stream: OutputStream,
    /// Non-fatal adjustments (buffer clamped, exclusive fallback, platform notice, ...).
    pub warnings: Vec<String>,
    /// Set when the requested device failed and the system default was used instead.
    ///
    /// The player turns this into a `PlayerEvent::Error` while continuing playback on the
    /// fallback device, as required by the device contract.
    pub fallback_error: Option<String>,
}

impl OpenOutcome {
    /// Whether the opened stream is in exclusive mode (`false` = shared CPAL output).
    pub fn is_exclusive(&self) -> bool {
        self.stream.is_exclusive()
    }
}

/// All output devices the current host reports, default device first.
pub fn list_output_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default_name = host.default_output_device().map(|d| d.to_string());
    let mut devices = Vec::new();
    match host.output_devices() {
        Ok(iter) => {
            for device in iter {
                let name = device.to_string();
                let is_default = default_name.as_deref() == Some(name.as_str());
                devices.push(describe(&device, name, is_default));
            }
        }
        Err(err) => tracing::warn!("failed to enumerate output devices: {err}"),
    }
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    append_hardware_pcm_entries(&mut devices, mm_platform::hardware_pcm_devices());
    devices
}

/// Append physical ALSA `hw` devices (Linux) so users can pick one explicitly for exclusive mode.
/// Labels embed `hw:...` in brackets so `mm-platform` can extract the exact PCM id.
fn append_hardware_pcm_entries(
    devices: &mut Vec<DeviceInfo>,
    hw_devices: Vec<mm_platform::HardwarePcmDevice>,
) {
    let capable = exclusive_capable_host();
    for hw in hw_devices {
        let name = format!("{} [ALSA {}]", hw.description, hw.pcm_id);
        if devices.iter().any(|existing| existing.name == name) {
            continue;
        }
        devices.push(DeviceInfo {
            name,
            is_default: false,
            channels: 2,
            sample_rates: Vec::new(),
            is_exclusive_capable: capable,
        });
    }
}

/// Name of the system default output device, if any.
pub fn default_device_name() -> Option<String> {
    cpal::default_host()
        .default_output_device()
        .map(|d| d.to_string())
}

/// Find an output device by exact name, then by case-insensitive substring.
pub fn find_output_device(name: &str) -> Option<cpal::Device> {
    let needle = name.trim();
    if needle.is_empty() {
        return None;
    }
    let host = cpal::default_host();
    let mut devices: Vec<(String, cpal::Device)> = host
        .output_devices()
        .ok()?
        .map(|device| (device.to_string(), device))
        .collect();
    if let Some(pos) = devices.iter().position(|(n, _)| n == needle) {
        return Some(devices.swap_remove(pos).1);
    }
    let lower = needle.to_lowercase();
    let pos = devices
        .iter()
        .position(|(n, _)| n.to_lowercase().contains(&lower))?;
    Some(devices.swap_remove(pos).1)
}

/// Whether the active host can do exclusive mode in principle.
///
/// Advisory only: real exclusive output is implemented on Windows (WASAPI) and Linux (ALSA
/// `hw`) through `mm-platform`; other hosts still play shared (see module docs).
pub fn exclusive_capable_host() -> bool {
    let id = format!("{:?}", cpal::default_host().id()).to_ascii_lowercase();
    matches!(
        id.as_str(),
        "wasapi" | "asio" | "coreaudio" | "alsa" | "jack"
    )
}

/// How `open_output_stream` should treat an `AudioSettings::exclusive` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExclusiveAttempt {
    /// Exclusive mode was not requested; open the shared stream directly.
    Shared,
    /// Exclusive mode was requested but this platform has no exclusive backend.
    PlatformUnsupported,
    /// Try the platform exclusive backend (`mm-platform`) first.
    Try,
}

/// Decide the exclusive-mode path for a request on a platform (`is_windows`/`is_linux` are
/// parameters so the rule is unit-testable without a real audio device).
fn exclusive_attempt(exclusive: bool, is_windows: bool, is_linux: bool) -> ExclusiveAttempt {
    if !exclusive {
        ExclusiveAttempt::Shared
    } else if is_windows || is_linux {
        ExclusiveAttempt::Try
    } else {
        ExclusiveAttempt::PlatformUnsupported
    }
}

/// Chinese warning emitted when an exclusive attempt fails and shared mode takes over.
#[cfg(any(windows, target_os = "linux", test))]
fn exclusive_fallback_warning(err: &mm_platform::ExclusiveError) -> String {
    err.fallback_warning()
}

/// Open the configured output stream and fill it from `fill`.
///
/// `fill` receives an interleaved stereo block (`frames * 2` samples, zeroed) and must write
/// the samples to play. It is called from CPAL's realtime thread, so it must not allocate, log or
/// block. The closure is taken out of its slot on the first callback; when the stream cannot be
/// built it stays available for the automatic fallback to the default device.
///
/// `on_error` receives asynchronous failures (device unplugged, invalidated stream) as
/// human-readable Chinese messages. Recoverable backend notifications leave playback running.
pub fn open_output_stream<F, E>(cfg: &OutputConfig, fill: F, on_error: E) -> MResult<OpenOutcome>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    let host = cpal::default_host();
    let default_device = host.default_output_device();
    let default_name = default_device.as_ref().map(|d| d.to_string());
    let shared = Arc::new(Mutex::new(Some(fill)));
    let on_error: Arc<dyn Fn(String) + Send + Sync> = Arc::new(on_error);
    let mut warnings = Vec::new();
    let mut fallback_error = None;

    match exclusive_attempt(cfg.exclusive, cfg!(windows), cfg!(target_os = "linux")) {
        ExclusiveAttempt::Shared => {}
        ExclusiveAttempt::PlatformUnsupported => {
            warnings.push(mm_platform::PLATFORM_SHARED_NOTICE.to_string());
        }
        ExclusiveAttempt::Try => {
            #[cfg(any(windows, target_os = "linux"))]
            match try_open_exclusive(cfg, &shared, &on_error) {
                Ok((stream, exclusive_warnings)) => {
                    warnings.extend(exclusive_warnings);
                    return Ok(OpenOutcome {
                        stream,
                        warnings,
                        fallback_error,
                    });
                }
                Err(err) => warnings.push(exclusive_fallback_warning(&err)),
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                // `exclusive_attempt` never returns `Try` elsewhere; keep the arm total.
                warnings.push(mm_platform::PLATFORM_SHARED_NOTICE.to_string());
            }
        }
    }

    if let Some(name) = cfg
        .device
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        match find_output_device(name) {
            Some(device) => {
                let is_default = default_name.as_deref() == Some(device.to_string().as_str());
                match try_open(&device, cfg, &shared, &on_error, &mut warnings) {
                    Ok(stream) => {
                        return Ok(OpenOutcome {
                            stream,
                            warnings,
                            fallback_error,
                        });
                    }
                    Err(err) if is_default => return Err(err),
                    Err(err) => {
                        fallback_error = Some(format!("打开音频输出设备“{name}”失败：{err}"));
                    }
                }
            }
            None => {
                fallback_error = Some(format!("找不到音频输出设备“{name}”，已改用系统默认设备"));
            }
        }
    }

    let Some(device) = default_device else {
        return Err(MError::Audio("系统中没有可用的音频输出设备".to_string()));
    };
    match try_open(&device, cfg, &shared, &on_error, &mut warnings) {
        Ok(stream) => Ok(OpenOutcome {
            stream,
            warnings,
            fallback_error,
        }),
        Err(err) => Err(MError::Audio(match fallback_error {
            Some(previous) => format!("{previous}；系统默认设备也无法打开：{err}"),
            None => format!("无法打开系统默认音频输出设备：{err}"),
        })),
    }
}

/// Describe one device: channels, standard rates and default flag.
fn describe(device: &cpal::Device, name: String, is_default: bool) -> DeviceInfo {
    let mut channels = 0_u16;
    let mut rates: BTreeSet<u32> = BTreeSet::new();
    if let Ok(configs) = device.supported_output_configs() {
        for range in configs {
            channels = channels.max(range.channels());
            let mut matched = false;
            for rate in STANDARD_RATES {
                if range.contains_rate(rate) {
                    rates.insert(rate);
                    matched = true;
                }
            }
            if !matched {
                rates.insert(range.min_sample_rate());
                rates.insert(range.max_sample_rate());
            }
        }
    }
    if channels == 0
        && let Ok(config) = device.default_output_config()
    {
        channels = config.channels();
        rates.insert(config.sample_rate());
    }
    DeviceInfo {
        name,
        is_default,
        channels,
        sample_rates: rates.into_iter().collect(),
        is_exclusive_capable: exclusive_capable_host(),
    }
}

/// Resolved stream parameters for one device.
struct Resolved {
    config: StreamConfig,
    buffer_frames: Option<u32>,
}

/// Pick the range we should open: f32 preferred, stereo preferred, rate match preferred.
fn pick_range(
    ranges: &[SupportedStreamConfigRange],
    rate: u32,
) -> Option<SupportedStreamConfigRange> {
    let prefer_f32 = ranges
        .iter()
        .any(|r| r.sample_format() == SampleFormat::F32);
    let pool: Vec<SupportedStreamConfigRange> = ranges
        .iter()
        .filter(|r| !prefer_f32 || r.sample_format() == SampleFormat::F32)
        .copied()
        .collect();
    pool.iter()
        .find(|r| r.channels() == 2 && r.contains_rate(rate))
        .or_else(|| pool.iter().find(|r| r.channels() == 2))
        .or_else(|| pool.iter().find(|r| r.contains_rate(rate)))
        .or_else(|| pool.first())
        .copied()
}

/// Choose the stream rate: requested, else the device default, else clamped to the range.
fn choose_rate(
    range: &SupportedStreamConfigRange,
    desired: u32,
    device_default: Option<u32>,
    warnings: &mut Vec<String>,
) -> u32 {
    let chosen = if range.contains_rate(desired) {
        desired
    } else if let Some(rate) = device_default.filter(|r| range.contains_rate(*r)) {
        rate
    } else {
        desired.clamp(range.min_sample_rate(), range.max_sample_rate())
    };
    if chosen != desired {
        warnings.push(format!("设备不支持 {desired} Hz，已改用 {chosen} Hz"));
    }
    chosen
}

/// Resolve channels, rate and buffer frames for `device`.
fn resolve_config(
    device: &cpal::Device,
    cfg: &OutputConfig,
    warnings: &mut Vec<String>,
) -> MResult<Resolved> {
    let default_config = device.default_output_config().ok();
    let device_default_rate = default_config.as_ref().map(|c| c.sample_rate());
    let desired = cfg
        .sample_rate
        .or(device_default_rate)
        .unwrap_or(FALLBACK_RATE);
    let ranges: Vec<SupportedStreamConfigRange> = device
        .supported_output_configs()
        .map(|iter| iter.collect())
        .unwrap_or_default();

    let Some(range) = pick_range(&ranges, desired) else {
        warnings.push("设备未提供输出格式列表，按立体声尝试打开".to_string());
        return Ok(Resolved {
            config: StreamConfig {
                channels: 2,
                sample_rate: desired,
                buffer_size: BufferSize::Default,
            },
            buffer_frames: Some(cfg.buffer_frames(desired)),
        });
    };

    if range.sample_format() != SampleFormat::F32 {
        warnings.push("设备未声明 f32 输出格式，仍按 f32 打开".to_string());
    }
    let rate = choose_rate(&range, desired, device_default_rate, warnings);
    let requested_frames = cfg.buffer_frames(rate);
    let buffer_frames = match range.buffer_size() {
        SupportedBufferSize::Range { min, max } => {
            let clamped = requested_frames.clamp(*min, *max);
            if clamped != requested_frames {
                warnings.push(format!(
                    "缓冲 {requested_frames} 帧超出设备范围 {min}..={max}，已调整为 {clamped} 帧"
                ));
            }
            Some(clamped)
        }
        SupportedBufferSize::Unknown => {
            warnings.push("设备未声明缓冲大小范围，使用后端默认缓冲".to_string());
            None
        }
    };
    Ok(Resolved {
        config: StreamConfig {
            channels: range.channels(),
            sample_rate: rate,
            buffer_size: BufferSize::Default,
        },
        buffer_frames,
    })
}

/// Try the platform exclusive backend (WASAPI on Windows, ALSA `hw` on Linux) and adapt it to
/// [`OutputStream`].
///
/// The `fill` closure is wrapped so it only removes the caller's closure from `shared` on its
/// first block: if opening fails before playback the closure stays available for the shared
/// CPAL fallback.
#[cfg(any(windows, target_os = "linux"))]
fn try_open_exclusive<F>(
    cfg: &OutputConfig,
    shared: &Arc<Mutex<Option<F>>>,
    on_error: &Arc<dyn Fn(String) + Send + Sync>,
) -> std::result::Result<(OutputStream, Vec<String>), mm_platform::ExclusiveError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let request = mm_platform::ExclusiveRequest {
        device_name: cfg
            .device
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string),
        sample_rate: cfg.sample_rate,
        buffer_ms: cfg.buffer_ms_clamped(),
    };
    let requested_default = request.device_name.is_none();
    let slot = Arc::clone(shared);
    let mut local: Option<F> = None;
    let fill = move |block: &mut [f32]| {
        if local.is_none() {
            let mut guard = match slot.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            local = guard.take();
        }
        if let Some(fill) = local.as_mut() {
            fill(block);
        } else {
            block.fill(0.0);
        }
    };
    let on_error = {
        let callback = Arc::clone(on_error);
        move |message: String| callback(message)
    };
    let stream = mm_platform::open_exclusive(request, fill, on_error)?;
    let sample_rate = stream.sample_rate();
    let channels = stream.channels();
    let buffer_frames = stream.buffer_frames();
    let mut warnings = Vec::new();
    if let Some(requested) = cfg.sample_rate.filter(|rate| *rate != sample_rate) {
        warnings.push(format!(
            "独占模式设备不支持 {requested} Hz，已改用 {sample_rate} Hz"
        ));
    }
    let requested_frames = cfg.buffer_frames(sample_rate);
    if buffer_frames > 0 && buffer_frames != requested_frames {
        warnings.push(format!(
            "独占模式缓冲 {requested_frames} 帧已调整为 {buffer_frames} 帧"
        ));
    }
    let name = stream.device_name().to_string();
    let is_default = requested_default || default_device_name().as_deref() == Some(name.as_str());
    let info = DeviceInfo {
        name,
        is_default,
        channels,
        sample_rates: vec![sample_rate],
        is_exclusive_capable: exclusive_capable_host(),
    };
    let stream = OutputStream {
        backend: Backend::Exclusive(stream),
        info,
        mode: OutputMode::Exclusive,
        sample_rate,
        channels,
        buffer_frames,
        paused: AtomicBool::new(true),
    };
    Ok((stream, warnings))
}

/// Open one device, retrying once with the backend buffer when a fixed buffer is rejected.
fn try_open<F>(
    device: &cpal::Device,
    cfg: &OutputConfig,
    shared: &Arc<Mutex<Option<F>>>,
    on_error: &Arc<dyn Fn(String) + Send + Sync>,
    warnings: &mut Vec<String>,
) -> MResult<OutputStream>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let name = device.to_string();
    let resolved = resolve_config(device, cfg, warnings)?;
    let channels = resolved.config.channels;
    let sample_rate = resolved.config.sample_rate;
    let mut stream_config = resolved.config;
    stream_config.buffer_size = match resolved.buffer_frames {
        Some(frames) => BufferSize::Fixed(frames),
        None => BufferSize::Default,
    };
    let scratch = usize::try_from(resolved.buffer_frames.unwrap_or(SCRATCH_FRAMES as u32))
        .unwrap_or(SCRATCH_FRAMES);
    let signals = Arc::new(StreamSignals::default());
    let report = {
        let signals = Arc::clone(&signals);
        let on_error = Arc::clone(on_error);
        move |err| signals.report(err, on_error.as_ref())
    };
    let stream = match build_stream(
        device,
        &stream_config,
        Arc::clone(shared),
        Arc::clone(&signals),
        report.clone(),
        scratch,
    ) {
        Ok(stream) => stream,
        Err(err)
            if err.kind() == cpal::ErrorKind::UnsupportedConfig
                && resolved.buffer_frames.is_some() =>
        {
            warnings.push(format!("设备拒绝了固定缓冲，改用后端默认缓冲（{err}）"));
            stream_config.buffer_size = BufferSize::Default;
            build_stream(
                device,
                &stream_config,
                Arc::clone(shared),
                Arc::clone(&signals),
                report,
                scratch,
            )
            .map_err(|err| MError::Audio(format!("无法打开音频输出设备“{name}”：{err}")))?
        }
        Err(err) => {
            return Err(MError::Audio(format!(
                "无法打开音频输出设备“{name}”：{err}"
            )));
        }
    };
    let buffer_frames = stream
        .buffer_size()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(match stream_config.buffer_size {
            BufferSize::Fixed(frames) => frames,
            BufferSize::Default => 0,
        });
    let is_default = default_device_name().as_deref() == Some(name.as_str());
    Ok(OutputStream {
        backend: Backend::Shared {
            stream,
            signals,
            error_since: None,
        },
        info: DeviceInfo {
            name,
            is_default,
            channels,
            sample_rates: Vec::new(),
            is_exclusive_capable: exclusive_capable_host(),
        },
        mode: OutputMode::Shared,
        sample_rate,
        channels,
        buffer_frames,
        paused: AtomicBool::new(true),
    })
}

/// Build the CPAL stream with a realtime-safe channel fan-out.
fn build_stream<F>(
    device: &cpal::Device,
    config: &StreamConfig,
    fill: Arc<Mutex<Option<F>>>,
    signals: Arc<StreamSignals>,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
    scratch_frames: usize,
) -> std::result::Result<cpal::Stream, cpal::Error>
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let channels = usize::from(config.channels.max(1));
    let scratch_frames = if channels == 2 {
        0
    } else {
        scratch_frames.clamp(64, 16_384)
    };
    let mut scratch = vec![0.0_f32; scratch_frames * 2];
    let mut local: Option<F> = None;
    let mut taken = false;
    device.build_output_stream::<f32, _, _>(
        *config,
        move |data: &mut [f32], _info| {
            signals.data_ready();
            if !taken {
                // Once only: move the fill closure out of its slot, then never lock again.
                let mut slot = match fill.lock() {
                    Ok(slot) => slot,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some(closure) = slot.take() {
                    local = Some(closure);
                    taken = true;
                }
            }
            let Some(closure) = local.as_mut() else {
                data.fill(0.0);
                return;
            };
            if channels == 2 {
                data.fill(0.0);
                closure(data);
                return;
            }
            let frames = data.len() / channels;
            let mut written = 0;
            while written < frames {
                let block_frames = (frames - written).min(scratch.len() / 2);
                let block = &mut scratch[..block_frames * 2];
                block.fill(0.0);
                closure(block);
                let start = written * channels;
                let end = (written + block_frames) * channels;
                interleave_to_device(block, &mut data[start..end], channels);
                written += block_frames;
            }
        },
        on_error,
        Some(OPEN_TIMEOUT),
    )
}

/// Expand an interleaved stereo block into `channels` interleaved device samples.
///
/// - mono: `(L + R) / 2`
/// - stereo: copied
/// - more than stereo: L/R in the first two channels, silence elsewhere
///
/// Returns the number of frames written. Exposed so the fan-out is unit-testable without a
/// physical device.
pub fn interleave_to_device(stereo: &[f32], out: &mut [f32], channels: usize) -> usize {
    if channels == 0 {
        return 0;
    }
    let frames = (stereo.len() / 2).min(out.len() / channels);
    for frame in 0..frames {
        let left = stereo[frame * 2];
        let right = stereo[frame * 2 + 1];
        let base = frame * channels;
        if channels == 1 {
            out[base] = 0.5 * (left + right);
        } else {
            out[base] = left;
            out[base + 1] = right;
            for slot in &mut out[base + 2..base + channels] {
                *slot = 0.0;
            }
        }
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_notifications_do_not_trigger_device_recovery() {
        use cpal::ErrorKind;
        let signals = StreamSignals::default();
        let (tx, rx) = crossbeam_channel::unbounded();
        let send = |message| tx.send(message).expect("listener");
        signals.report(ErrorKind::RealtimeDenied.into(), &send);
        signals.report(ErrorKind::DeviceChanged.into(), &send);
        assert!(!signals.xrun.load(Ordering::Relaxed));
        for _ in 0..10 {
            signals.report(ErrorKind::Xrun.into(), &send);
        }
        assert!(signals.xrun.swap(false, Ordering::Relaxed));
        assert!(rx.is_empty());

        // A real failure immediately after an xrun must still reach the player.
        for kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::BackendError,
        ] {
            let signals = StreamSignals::default();
            signals.report(ErrorKind::Xrun.into(), &send);
            signals.report(kind.into(), &send);
            signals.report(kind.into(), &send);
            assert_eq!(rx.try_recv().unwrap(), format!("音频流错误：{kind}"));
            assert!(rx.is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn alsa_error_bursts_allow_progress_but_cannot_extend_the_deadline() {
        let signals = StreamSignals::default();
        let report = || {
            signals.report(
                cpal::Error::with_message(
                    cpal::ErrorKind::BackendError,
                    "ALSA function 'snd_pcm_avail_delay' failed with error 'I/O error (5)'",
                ),
                &|_| panic!("premature fallback"),
            )
        };
        let now = Instant::now();
        let grace = Duration::from_millis(500);
        let mut since = None;
        report();
        assert!(!signals.stalled(&mut since, now, grace));
        signals.data_ready();
        assert!(!signals.stalled(&mut since, now + grace, grace));
        assert!(since.is_none());
        for _ in 0..1_000 {
            report();
        }
        assert!(signals.xrun.swap(false, Ordering::Relaxed));
        assert!(!signals.stalled(&mut since, now + grace, grace));
        report();
        assert!(signals.stalled(&mut since, now + grace * 2, grace));
        let (tx, rx) = crossbeam_channel::unbounded();
        signals.report(cpal::ErrorKind::DeviceNotAvailable.into(), &|e| {
            tx.send(e).unwrap()
        });
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn progress_between_polls_gives_the_next_underrun_its_own_deadline() {
        let signals = StreamSignals::default();
        let report = || {
            signals.report(cpal::ErrorKind::Xrun.into(), &|_| {
                panic!("unexpected fallback")
            })
        };
        let now = Instant::now();
        let grace = Duration::from_millis(500);
        let mut since = None;
        report();
        assert!(!signals.stalled(&mut since, now, grace));
        assert!(signals.xrun.swap(false, Ordering::Relaxed));
        signals.data_ready();
        report();
        assert!(!signals.stalled(&mut since, now + grace, grace));
        assert!(signals.xrun.swap(false, Ordering::Relaxed));
        report();
        assert!(signals.stalled(&mut since, now + grace * 2, grace));
        assert!(!signals.xrun.load(Ordering::Relaxed));
        signals.data_ready();
        assert!(!signals.stalled(&mut since, now + grace * 3, grace));
    }

    #[test]
    fn buffer_frames_clamp_to_the_documented_window() {
        let mut config = OutputConfig {
            device: None,
            sample_rate: None,
            buffer_ms: 0,
            exclusive: false,
        };
        // 0 ms is clamped up to 10 ms.
        assert_eq!(config.buffer_ms_clamped(), MIN_BUFFER_MS);
        assert_eq!(config.buffer_frames(48_000), 480);
        // 4000 ms is clamped down to 500 ms.
        config.buffer_ms = 4_000;
        assert_eq!(config.buffer_ms_clamped(), MAX_BUFFER_MS);
        assert_eq!(config.buffer_frames(48_000), 24_000);
        // The default 40 ms at 44.1 kHz.
        config.buffer_ms = 40;
        assert_eq!(config.buffer_frames(44_100), 1_764);
        // Never zero, even at absurd rates.
        assert_eq!(config.buffer_frames(1), 1);
    }

    #[test]
    fn stereo_expands_to_a_mono_device_as_a_downmix() {
        let stereo = [1.0, 0.0, 0.0, 0.0];
        let mut out = [9.0_f32; 2];
        assert_eq!(interleave_to_device(&stereo, &mut out, 1), 2);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[1] - 0.0).abs() < 1e-6);
    }

    #[test]
    fn stereo_is_copied_verbatim_to_a_stereo_device() {
        let stereo = [0.25, -0.25, 0.5, -0.5];
        let mut out = [0.0_f32; 4];
        assert_eq!(interleave_to_device(&stereo, &mut out, 2), 2);
        assert_eq!(out, [0.25, -0.25, 0.5, -0.5]);
    }

    #[test]
    fn surround_devices_get_lr_and_silence_in_the_extra_channels() {
        let stereo = [1.0, 0.5];
        let mut out = [9.0_f32; 6];
        assert_eq!(interleave_to_device(&stereo, &mut out, 6), 1);
        assert_eq!(out, [1.0, 0.5, 0.0, 0.0, 0.0, 0.0]);
        // A short output buffer limits how many frames are written.
        let mut short = [0.0_f32; 2];
        assert_eq!(interleave_to_device(&stereo, &mut short, 6), 0);
    }

    #[test]
    fn device_info_rate_support_is_unknown_when_empty() {
        let info = DeviceInfo {
            name: "测试设备".to_string(),
            is_default: true,
            channels: 2,
            sample_rates: vec![44_100, 48_000],
            is_exclusive_capable: false,
        };
        assert!(info.supports_rate(44_100));
        assert!(!info.supports_rate(96_000));
        assert!(info.supports_stereo());
        let unknown = DeviceInfo {
            sample_rates: Vec::new(),
            channels: 0,
            ..info
        };
        assert!(unknown.supports_rate(192_000));
        assert!(unknown.supports_stereo());
    }

    #[test]
    fn exclusive_request_plan_depends_on_platform() {
        assert_eq!(
            exclusive_attempt(false, true, false),
            ExclusiveAttempt::Shared
        );
        assert_eq!(
            exclusive_attempt(false, false, true),
            ExclusiveAttempt::Shared
        );
        assert_eq!(exclusive_attempt(true, true, false), ExclusiveAttempt::Try);
        assert_eq!(exclusive_attempt(true, false, true), ExclusiveAttempt::Try);
        assert_eq!(
            exclusive_attempt(true, false, false),
            ExclusiveAttempt::PlatformUnsupported
        );
        assert!(mm_platform::PLATFORM_SHARED_NOTICE.contains("当前平台支持共享输出"));
        assert!(mm_platform::PLATFORM_SHARED_NOTICE.contains("Windows 支持 WASAPI 独占"));
        assert!(mm_platform::PLATFORM_SHARED_NOTICE.contains("Linux 支持 ALSA hw 独占"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hardware_pcm_entries_are_appended_with_extractable_hw_labels() {
        let mut devices = vec![DeviceInfo {
            name: "Default CPAL Device".to_string(),
            is_default: true,
            channels: 2,
            sample_rates: vec![48_000],
            is_exclusive_capable: true,
        }];
        append_hardware_pcm_entries(
            &mut devices,
            vec![
                mm_platform::HardwarePcmDevice {
                    pcm_id: "hw:0,0".to_string(),
                    description: "内置音频".to_string(),
                },
                mm_platform::HardwarePcmDevice {
                    pcm_id: "hw:0,0".to_string(),
                    description: "内置音频".to_string(),
                },
            ],
        );
        assert_eq!(devices.len(), 2);
        assert!(devices[0].is_default);
        assert_eq!(devices[1].name, "内置音频 [ALSA hw:0,0]");
        assert_eq!(
            mm_platform::extract_hw_token(&devices[1].name),
            Some("hw:0,0".to_string())
        );
        assert!(devices[1].supports_rate(48_000));
    }

    #[test]
    fn shared_mode_is_never_reported_as_exclusive() {
        assert!(!OutputMode::Shared.is_exclusive());
        assert!(OutputMode::Exclusive.is_exclusive());
    }

    #[test]
    fn exclusive_fallback_warning_names_reason_and_shared_fallback() {
        let busy = mm_platform::ExclusiveError::new(
            mm_platform::ExclusiveErrorKind::Busy,
            "音频输出设备“USB DAC”被其他程序独占占用",
        );
        let line = exclusive_fallback_warning(&busy);
        assert!(line.starts_with("独占模式不可用（"), "{line}");
        assert!(line.contains("被其他程序独占占用"), "{line}");
        assert!(line.ends_with("），已回退共享输出"), "{line}");

        let format = mm_platform::ExclusiveError::new(
            mm_platform::ExclusiveErrorKind::UnsupportedFormat,
            "设备不支持独占格式",
        );
        let line = exclusive_fallback_warning(&format);
        assert!(line.contains("设备不支持独占格式"), "{line}");
        assert!(line.contains("已回退共享输出"), "{line}");
    }
}
