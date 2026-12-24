//! Platform-specific audio output backends for MoreMusic.
//!
//! Today this crate provides one capability: opening a **Windows WASAPI exclusive-mode**
//! render stream with format negotiation, while every other platform compiles to a stub that
//! reports [`ExclusiveErrorKind::Unsupported`].
//!
//! `mm-audio::device` owns device selection and shared-mode playback (CPAL). When
//! `AudioSettings::exclusive` is on and the platform is Windows, it asks this crate first and
//! falls back to the shared CPAL stream when exclusive mode is unavailable (device busy,
//! unsupported format, no device, ...). The fallback reason is a human-readable Chinese message.
//!
//! ## Safety boundary
//!
//! The crate allows `unsafe` at the crate root, but all OS calls live in the
//! `#[cfg(windows)]` module `windows` (source: `src/windows.rs`). Everything exported here —
//! [`open_exclusive`], [`ExclusiveStream`], the request/error types and the pure format/PCM
//! helpers — is a safe API. All COM objects (`IMMDeviceEnumerator`, `IAudioClient`,
//! `IAudioRenderClient`) are created, used and dropped on the dedicated render thread (MTA),
//! so no COM interface pointer crosses a thread boundary.
//!
//! ## Platform support
//!
//! - **Windows**: WASAPI exclusive mode, stereo PCM 16/24/32-bit, event-driven render thread,
//!   format candidates derived from the requested rate / device mix rate / standard rates.
//! - **Other platforms**: [`open_exclusive`] returns [`ExclusiveErrorKind::Unsupported`] with
//!   [`PLATFORM_SHARED_NOTICE`]; shared output remains the only option (Linux ALSA exclusive is
//!   planned for v0.6.0).
//!
//! ## Real-time discipline
//!
//! The render thread's audio callback path does no allocation, performs no locking and writes
//! no log lines. Errors are delivered once through the `on_error` callback (outside the fill
//! call) and the stream thread then exits.
//!
//! ## Example (Windows)
//!
//! ```no_run
//! use mm_platform::{ExclusiveRequest, open_exclusive};
//!
//! let stream = open_exclusive(
//!     ExclusiveRequest {
//!         device_name: None,
//!         sample_rate: Some(48_000),
//!         buffer_ms: 40,
//!     },
//!     |block| block.fill(0.0),
//!     |message| eprintln!("独占输出错误：{message}"),
//! )
//! .expect("exclusive stream");
//! assert!(stream.is_exclusive());
//! assert_eq!(stream.channels(), 2);
//! let _ = stream.resume();
//! let _ = stream.pause();
//! ```
#![allow(unsafe_code)]

use std::fmt;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::StreamInner as ImpStream;

#[cfg(not(windows))]
use stub::StreamInner as ImpStream;

/// Crate identity, reported by `--selftest`.
pub const CRATE: &str = "mm-platform";

/// Semantic version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Lower clamp for `ExclusiveRequest::buffer_ms` (matches `mm-audio::device::MIN_BUFFER_MS`).
pub const MIN_BUFFER_MS: u32 = 10;

/// Upper clamp for `ExclusiveRequest::buffer_ms` (matches `mm-audio::device::MAX_BUFFER_MS`).
pub const MAX_BUFFER_MS: u32 = 500;

/// Channel count negotiated for exclusive output (interleaved stereo).
pub const EXCLUSIVE_CHANNELS: u16 = 2;

/// Bit depths tried for exclusive PCM, highest quality first.
pub const BIT_DEPTHS: [u16; 3] = [32, 24, 16];

/// Standard sample rates tried after the requested rate and the device mix rate.
pub const STANDARD_RATES: [u32; 11] = [
    48_000, 44_100, 96_000, 192_000, 88_200, 176_400, 32_000, 16_000, 22_050, 11_025, 8_000,
];

/// Explanation surfaced when exclusive output is requested on a platform without it.
pub const PLATFORM_SHARED_NOTICE: &str =
    "当前平台仅支持共享输出；Windows 支持 WASAPI 独占，Linux ALSA 独占计划见 v0.6.0";

/// WASAPI / COM `AUDCLNT_E_DEVICE_IN_USE`.
pub const HRESULT_DEVICE_IN_USE: u32 = 0x8889_000A;
/// WASAPI `AUDCLNT_E_UNSUPPORTED_FORMAT`.
pub const HRESULT_UNSUPPORTED_FORMAT: u32 = 0x8889_0008;
/// WASAPI `AUDCLNT_E_DEVICE_INVALIDATED` (endpoint removed).
pub const HRESULT_DEVICE_INVALIDATED: u32 = 0x8889_0004;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)`.
pub const HRESULT_NOT_FOUND: u32 = 0x8007_0490;
/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`.
pub const HRESULT_FILE_NOT_FOUND: u32 = 0x8007_0002;

/// What the caller asks the exclusive backend for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveRequest {
    /// Preferred device name. `None` / empty selects the system default render device.
    ///
    /// Matching mirrors `mm-audio::device::find_output_device`: exact name first, then a
    /// case-insensitive substring match.
    pub device_name: Option<String>,
    /// Preferred sample rate. `None` follows the device mix rate; unsupported requests fall
    /// back to other candidates (reported by [`ExclusiveStream::sample_rate`]).
    pub sample_rate: Option<u32>,
    /// Requested buffer length in milliseconds (clamped to 10..=500).
    pub buffer_ms: u32,
}

/// Coarse failure category for exclusive-mode negotiation and streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusiveErrorKind {
    /// The platform (or the WASAPI host) has no exclusive-mode backend.
    Unsupported,
    /// The device is held in exclusive mode by another application.
    Busy,
    /// The device does not accept any stereo 16/24/32-bit PCM candidate.
    UnsupportedFormat,
    /// The requested/default render device does not exist or was removed.
    DeviceNotFound,
    /// Anything else (COM, initialization or driver failure); the message carries the raw code.
    Other,
}

/// An exclusive-mode failure with a user-facing Chinese `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveError {
    /// Failure category.
    pub kind: ExclusiveErrorKind,
    /// Human-readable Chinese description (includes the raw HRESULT/error text in `Other`).
    pub message: String,
}

impl ExclusiveError {
    /// Construct an error from a category and message.
    pub fn new(kind: ExclusiveErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Error used on platforms without an exclusive backend.
    pub fn platform_unsupported() -> Self {
        Self::new(ExclusiveErrorKind::Unsupported, PLATFORM_SHARED_NOTICE)
    }

    /// Generic failure (COM/initialization/driver).
    pub fn other(message: impl Into<String>) -> Self {
        Self::new(ExclusiveErrorKind::Other, message)
    }

    /// Warning line for `mm-audio`'s shared-mode fallback.
    pub fn fallback_warning(&self) -> String {
        format!("独占模式不可用（{}），已回退共享输出", self.message)
    }
}

impl fmt::Display for ExclusiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExclusiveError {}

/// One negotiable exclusive-mode output format (stereo PCM).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Bit depth: 16, 24 or 32 (signed integer PCM, little-endian in memory).
    pub bits_per_sample: u16,
}

impl PcmFormat {
    /// Channel count (always 2 for exclusive output).
    pub fn channels(&self) -> u16 {
        EXCLUSIVE_CHANNELS
    }

    /// Bytes per sample (2, 3 or 4).
    pub fn bytes_per_sample(&self) -> usize {
        usize::from(self.bits_per_sample) / 8
    }

    /// Bytes per stereo frame (`channels * bytes_per_sample`).
    pub fn block_align(&self) -> u16 {
        EXCLUSIVE_CHANNELS * self.bits_per_sample / 8
    }

    /// `nAvgBytesPerSec` for WAVEFORMATEX.
    pub fn avg_bytes_per_sec(&self) -> u32 {
        self.sample_rate * u32::from(self.block_align())
    }
}

/// Internal metadata reported by an opened stream.
#[derive(Debug, Clone)]
pub(crate) struct StreamInfo {
    pub(crate) device_name: String,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) bits_per_sample: u16,
    pub(crate) buffer_frames: u32,
}

/// A running (initially stopped) exclusive-mode stereo output stream.
///
/// The stream starts **stopped**; call [`Self::resume`] to start rendering. `pause`/`resume`
/// map to WASAPI `Stop`/`Start` on Windows (buffered audio is kept across a pause). Dropping
/// the stream stops and resets the device, joins the render thread and closes the event
/// handles.
///
/// The fill callback supplied to [`open_exclusive`] receives interleaved stereo `f32` blocks
/// (`frames * 2` samples) and is invoked on the realtime render thread; it must not allocate,
/// log or block.
pub struct ExclusiveStream {
    info: StreamInfo,
    inner: ImpStream,
}

impl ExclusiveStream {
    /// Start (or resume) rendering. Returns `false` when the stream/thread is no longer usable.
    pub fn resume(&self) -> bool {
        self.inner.resume()
    }

    /// Pause rendering (`Stop`, keeping the device position). Returns `false` on backend refusal.
    pub fn pause(&self) -> bool {
        self.inner.pause()
    }

    /// Negotiated sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }

    /// Negotiated channel count (always 2).
    pub fn channels(&self) -> u16 {
        self.info.channels
    }

    /// Negotiated bit depth (16, 24 or 32).
    pub fn bits_per_sample(&self) -> u16 {
        self.info.bits_per_sample
    }

    /// Device buffer size in frames reported by the backend (WASAPI `GetBufferSize`).
    pub fn buffer_frames(&self) -> u32 {
        self.info.buffer_frames
    }

    /// Friendly name of the device that was actually opened.
    pub fn device_name(&self) -> &str {
        &self.info.device_name
    }

    /// Whether this stream is a real exclusive-mode handle (always `true` on Windows; a stub
    /// stream can never be constructed on other platforms).
    pub fn is_exclusive(&self) -> bool {
        self.inner.is_exclusive()
    }
}

impl fmt::Debug for ExclusiveStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExclusiveStream")
            .field("device", &self.info.device_name)
            .field("sample_rate", &self.info.sample_rate)
            .field("channels", &self.info.channels)
            .field("bits_per_sample", &self.info.bits_per_sample)
            .field("buffer_frames", &self.info.buffer_frames)
            .finish()
    }
}

/// Open a stereo exclusive-mode output stream.
///
/// `fill` receives zeroed interleaved stereo `f32` blocks on the realtime thread; `on_error`
/// receives human-readable Chinese messages when the stream is invalidated (device removed,
/// exclusive grab, driver reset). The stream starts stopped; use [`ExclusiveStream::resume`].
///
/// On non-Windows platforms this always returns an [`ExclusiveErrorKind::Unsupported`] error.
pub fn open_exclusive<F, E>(
    req: ExclusiveRequest,
    fill: F,
    on_error: E,
) -> Result<ExclusiveStream, ExclusiveError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: Fn(String) + Send + Sync + 'static,
{
    #[cfg(windows)]
    {
        let (info, inner) = windows::open_inner(req, fill, on_error)?;
        Ok(ExclusiveStream { info, inner })
    }
    #[cfg(not(windows))]
    {
        let (info, inner) = stub::open_inner(req, fill, on_error)?;
        Ok(ExclusiveStream { info, inner })
    }
}

/// Clamp a requested buffer length to the documented 10..=500 ms window.
pub fn buffer_ms_clamped(buffer_ms: u32) -> u32 {
    buffer_ms.clamp(MIN_BUFFER_MS, MAX_BUFFER_MS)
}

/// Convert a buffer length in milliseconds to WASAPI 100-ns units (clamped).
pub fn buffer_duration_hns(buffer_ms: u32) -> i64 {
    i64::from(buffer_ms_clamped(buffer_ms)) * 10_000
}

/// Build the ordered format candidate list for negotiation.
///
/// Order: requested rate (if any), then the device mix rate, then [`STANDARD_RATES`]
/// (`48k, 44.1k, 96k, 192k, ...`), with bit depths [`BIT_DEPTHS`] (`32, 24, 16`) per rate.
/// Out-of-range or duplicate rates are skipped.
pub fn format_candidates(requested: Option<u32>, mix_rate: u32) -> Vec<PcmFormat> {
    fn push_rate(rates: &mut Vec<u32>, rate: u32) {
        if (8_000..=384_000).contains(&rate) && !rates.contains(&rate) {
            rates.push(rate);
        }
    }
    let mut rates = Vec::with_capacity(STANDARD_RATES.len() + 2);
    if let Some(rate) = requested {
        push_rate(&mut rates, rate);
    }
    push_rate(&mut rates, mix_rate);
    for rate in STANDARD_RATES {
        push_rate(&mut rates, rate);
    }
    let mut out = Vec::with_capacity(rates.len() * BIT_DEPTHS.len());
    for rate in rates {
        for bits in BIT_DEPTHS {
            out.push(PcmFormat {
                sample_rate: rate,
                bits_per_sample: bits,
            });
        }
    }
    out
}

/// Match `requested` against friendly device names: exact match first, then a case-insensitive
/// substring match (mirrors `mm-audio::device::find_output_device`).
pub fn select_device_index(names: &[String], requested: &str) -> Option<usize> {
    let needle = requested.trim();
    if needle.is_empty() {
        return None;
    }
    if let Some(index) = names.iter().position(|name| name == needle) {
        return Some(index);
    }
    let lower = needle.to_lowercase();
    names
        .iter()
        .position(|name| name.to_lowercase().contains(&lower))
}

/// Classify a raw HRESULT (as `u32`) into an [`ExclusiveErrorKind`].
pub fn classify_hresult(code: u32) -> ExclusiveErrorKind {
    match code {
        HRESULT_DEVICE_IN_USE => ExclusiveErrorKind::Busy,
        HRESULT_UNSUPPORTED_FORMAT => ExclusiveErrorKind::UnsupportedFormat,
        HRESULT_DEVICE_INVALIDATED | HRESULT_NOT_FOUND | HRESULT_FILE_NOT_FOUND => {
            ExclusiveErrorKind::DeviceNotFound
        }
        _ => ExclusiveErrorKind::Other,
    }
}

/// Encode interleaved stereo `f32` samples into signed little-endian PCM bytes.
///
/// `bits` selects 16, 24 or 32-bit PCM (`out` must hold `samples.len() * bits / 8` bytes).
/// Samples are clamped to -1.0..=1.0; NaN is written as silence (0). Returns the number of
/// samples written (not frames); an unsupported bit depth or short output buffer yields fewer.
pub fn encode_f32_to_pcm(samples: &[f32], bits: u16, out: &mut [u8]) -> usize {
    if !matches!(bits, 16 | 24 | 32) {
        return 0;
    }
    let bytes_per_sample = usize::from(bits) / 8;
    let count = samples.len().min(out.len() / bytes_per_sample);
    match bits {
        16 => {
            for (index, &sample) in samples[..count].iter().enumerate() {
                let value = quantize(sample, 16) as i16;
                out[index * 2..index * 2 + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
        24 => {
            for (index, &sample) in samples[..count].iter().enumerate() {
                let value = quantize(sample, 24) as i32;
                let bytes = (value as u32).to_le_bytes();
                out[index * 3..index * 3 + 3].copy_from_slice(&bytes[..3]);
            }
        }
        _ => {
            for (index, &sample) in samples[..count].iter().enumerate() {
                let value = quantize(sample, 32) as i32;
                out[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    count
}

/// Scale and clamp one `f32` sample to a signed `bits`-bit integer.
fn quantize(sample: f32, bits: u16) -> i64 {
    if sample.is_nan() {
        return 0;
    }
    let clamped = f64::from(sample.clamp(-1.0, 1.0));
    let scale = (1_u64 << (bits - 1)) as f64;
    let min = -scale;
    let max = scale - 1.0;
    (clamped * scale).round().clamp(min, max) as i64
}

#[cfg(not(windows))]
mod stub {
    use super::{ExclusiveError, ExclusiveRequest, StreamInfo};

    pub(crate) struct StreamInner;

    impl StreamInner {
        pub(crate) fn pause(&self) -> bool {
            false
        }

        pub(crate) fn resume(&self) -> bool {
            false
        }

        pub(crate) fn is_exclusive(&self) -> bool {
            false
        }
    }

    pub(crate) fn open_inner<F, E>(
        req: ExclusiveRequest,
        fill: F,
        on_error: E,
    ) -> Result<(StreamInfo, StreamInner), ExclusiveError>
    where
        F: FnMut(&mut [f32]) + Send + 'static,
        E: Fn(String) + Send + Sync + 'static,
    {
        let _ = (req, fill, on_error);
        Err(ExclusiveError::platform_unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_identity_and_version() {
        assert_eq!(CRATE, "mm-platform");
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn buffer_clamp_and_hns_conversion() {
        assert_eq!(buffer_ms_clamped(0), MIN_BUFFER_MS);
        assert_eq!(buffer_ms_clamped(40), 40);
        assert_eq!(buffer_ms_clamped(9_999), MAX_BUFFER_MS);
        assert_eq!(buffer_duration_hns(0), 100_000);
        assert_eq!(buffer_duration_hns(40), 400_000);
        assert_eq!(buffer_duration_hns(9_999), 5_000_000);
    }

    #[test]
    fn format_candidates_prefer_requested_then_mix_rate_then_standard_rates() {
        let requested = format_candidates(Some(44_100), 48_000);
        assert_eq!(
            requested[0],
            PcmFormat {
                sample_rate: 44_100,
                bits_per_sample: 32,
            }
        );
        assert_eq!(
            requested[1],
            PcmFormat {
                sample_rate: 44_100,
                bits_per_sample: 24,
            }
        );
        assert_eq!(
            requested[2],
            PcmFormat {
                sample_rate: 44_100,
                bits_per_sample: 16,
            }
        );
        assert_eq!(requested[3].sample_rate, 48_000);
        let rates: Vec<u32> = requested.iter().map(|format| format.sample_rate).collect();
        let mut distinct = rates.clone();
        distinct.dedup();
        assert_eq!(&distinct[..4], &[44_100, 48_000, 96_000, 192_000]);
        for rate in &distinct {
            assert_eq!(
                rates.iter().filter(|candidate| *candidate == rate).count(),
                BIT_DEPTHS.len(),
                "each rate must try every bit depth exactly once"
            );
        }

        let default = format_candidates(None, 0);
        let rates: Vec<u32> = default.iter().map(|format| format.sample_rate).collect();
        let mut distinct = rates.clone();
        distinct.dedup();
        assert_eq!(&distinct[..4], &[48_000, 44_100, 96_000, 192_000]);
        assert_eq!(default[0].bits_per_sample, 32);
        assert_eq!(default[1].bits_per_sample, 24);
        assert_eq!(default[2].bits_per_sample, 16);

        let ignored = format_candidates(Some(0), 0);
        assert_eq!(ignored[0].sample_rate, 48_000);
    }

    #[test]
    fn pcm_format_layout_matches_waveformatex_fields() {
        let pcm16 = PcmFormat {
            sample_rate: 48_000,
            bits_per_sample: 16,
        };
        assert_eq!(pcm16.channels(), 2);
        assert_eq!(pcm16.bytes_per_sample(), 2);
        assert_eq!(pcm16.block_align(), 4);
        assert_eq!(pcm16.avg_bytes_per_sec(), 192_000);
        let pcm24 = PcmFormat {
            sample_rate: 48_000,
            bits_per_sample: 24,
        };
        assert_eq!(pcm24.block_align(), 6);
        assert_eq!(pcm24.avg_bytes_per_sec(), 288_000);
        let pcm32 = PcmFormat {
            sample_rate: 44_100,
            bits_per_sample: 32,
        };
        assert_eq!(pcm32.block_align(), 8);
        assert_eq!(pcm32.avg_bytes_per_sec(), 352_800);
    }

    #[test]
    fn pcm_encoding_16_bit_matches_expected_full_scale() {
        let mut out = [0_u8; 8];
        let samples = [0.0_f32, 0.5, 1.0, -1.0];
        assert_eq!(encode_f32_to_pcm(&samples, 16, &mut out), 4);
        let values: Vec<i16> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| i16::from_le_bytes(*chunk))
            .collect();
        assert_eq!(values, vec![0, 16384, 32767, -32768]);
    }

    #[test]
    fn pcm_encoding_24_bit_is_packed_little_endian() {
        let mut out = [0_u8; 12];
        let samples = [0.5_f32, -0.5, 1.0, -1.0];
        assert_eq!(encode_f32_to_pcm(&samples, 24, &mut out), 4);
        assert_eq!(&out[0..3], &[0x00, 0x00, 0x40]);
        assert_eq!(&out[3..6], &[0x00, 0x00, 0xC0]);
        assert_eq!(&out[6..9], &[0xFF, 0xFF, 0x7F]);
        assert_eq!(&out[9..12], &[0x00, 0x00, 0x80]);
    }

    #[test]
    fn pcm_encoding_32_bit_clamps_and_handles_nan_and_short_buffers() {
        let mut out = [0_u8; 16];
        let samples = [1.0_f32, -1.0, 2.0, f32::NAN];
        assert_eq!(encode_f32_to_pcm(&samples, 32, &mut out), 4);
        let values: Vec<i32> = out
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| i32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(values, vec![i32::MAX, i32::MIN, i32::MAX, 0]);
        let mut short = [0_u8; 3];
        assert_eq!(encode_f32_to_pcm(&samples, 32, &mut short), 0);
        let mut partial = [0_u8; 5];
        assert_eq!(encode_f32_to_pcm(&samples, 16, &mut partial), 2);
        let mut unsupported = [0_u8; 4];
        assert_eq!(encode_f32_to_pcm(&samples, 8, &mut unsupported), 0);
    }

    #[test]
    fn hresult_classification_distinguishes_busy_format_and_missing_device() {
        assert_eq!(
            classify_hresult(HRESULT_DEVICE_IN_USE),
            ExclusiveErrorKind::Busy
        );
        assert_eq!(
            classify_hresult(HRESULT_UNSUPPORTED_FORMAT),
            ExclusiveErrorKind::UnsupportedFormat
        );
        assert_eq!(
            classify_hresult(HRESULT_DEVICE_INVALIDATED),
            ExclusiveErrorKind::DeviceNotFound
        );
        assert_eq!(
            classify_hresult(HRESULT_NOT_FOUND),
            ExclusiveErrorKind::DeviceNotFound
        );
        assert_eq!(
            classify_hresult(HRESULT_FILE_NOT_FOUND),
            ExclusiveErrorKind::DeviceNotFound
        );
        assert_eq!(classify_hresult(0x8000_4005), ExclusiveErrorKind::Other);
        assert_eq!(classify_hresult(0), ExclusiveErrorKind::Other);
    }

    #[test]
    fn device_selection_matches_exact_before_substring_and_is_case_insensitive() {
        let names = vec![
            "Speakers (Realtek)".to_string(),
            "Headphones USB".to_string(),
            "Speakers Pro".to_string(),
        ];
        assert_eq!(select_device_index(&names, "Speakers (Realtek)"), Some(0));
        assert_eq!(select_device_index(&names, "speakers pro"), Some(2));
        assert_eq!(select_device_index(&names, "headphones"), Some(1));
        assert_eq!(select_device_index(&names, "REALTEK"), Some(0));
        assert_eq!(select_device_index(&names, "nonexistent"), None);
        assert_eq!(select_device_index(&names, "  "), None);
    }

    #[test]
    fn error_fallback_warning_is_the_shared_fallback_line() {
        let busy = ExclusiveError::new(ExclusiveErrorKind::Busy, "设备被占用");
        assert_eq!(
            busy.fallback_warning(),
            "独占模式不可用（设备被占用），已回退共享输出"
        );
        assert_eq!(busy.to_string(), "设备被占用");
        let unsupported = ExclusiveError::platform_unsupported();
        assert_eq!(unsupported.kind, ExclusiveErrorKind::Unsupported);
        assert!(unsupported.message.contains("当前平台仅支持共享输出"));
        assert!(unsupported.message.contains("Windows 支持 WASAPI 独占"));
        assert!(unsupported.message.contains("v0.6.0"));
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_open_exclusive_reports_unsupported() {
        let err = open_exclusive(
            ExclusiveRequest {
                device_name: None,
                sample_rate: Some(48_000),
                buffer_ms: 40,
            },
            |block: &mut [f32]| block.fill(0.0),
            |_message: String| {},
        )
        .unwrap_err();
        assert_eq!(err.kind, ExclusiveErrorKind::Unsupported);
        assert_eq!(err.message, PLATFORM_SHARED_NOTICE);
    }
}
