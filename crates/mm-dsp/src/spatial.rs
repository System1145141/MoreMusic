//! Local impulse-response (IR) convolution for the spatial effect (M5-09).
//!
//! # Supported IR formats
//!
//! * Standard RIFF little-endian WAVE (`.wav` and `.irs` files containing a WAV
//!   container): PCM 16/24/32-bit integer, IEEE float 32-bit, and WAVE_FORMAT_EXTENSIBLE
//!   wrapping PCM/float. Non-word-aligned chunk sizes (odd sizes skip one pad byte),
//!   extended `fmt ` (`cbSize`) and unknown chunks are handled. RIFX (big-endian) and
//!   non-WAV `.irs` text files are rejected with a clear error.
//! * Channel layouts:
//!   * **1 ch (mono)**: dual-mono application — `outL = inL * h`, `outR = inR * h`.
//!   * **2 ch (stereo)**: `outL = inL * ch0`, `outR = inR * ch1` (no crossfeed).
//!   * **4 ch (true stereo)**: input-major speaker-pair order `[L->L, L->R, R->L, R->R]`:
//!     `outL = inL * ch0 + inR * ch2`, `outR = inL * ch1 + inR * ch3`.
//!     Equivalently in [`ImpulseResponse`]: `left = ch0` (L->L), `left_to_right = ch1` (L->R),
//!     `right_to_left = ch2` (R->L), `right = ch3` (R->R).
//! * Maximum duration: **8 seconds** measured at the IR's own sample rate; longer IRs
//!   are rejected with [`SpatialError::TooLong`].
//! * Sample rates different from the chain rate are resampled with linear interpolation.
//!
//! # Convolution engine
//!
//! [`HybridConvolver`] gives **zero algorithmic latency** (a delta at tap 0 produces wet
//! output at frame 0) for arbitrary call sizes without allocating in `process_frame`.
//! Taps `0..B` run as a direct time-domain FIR over an input ring; taps `B..` run through
//! [`crate::PartitionedConvolver`] on a kernel shifted earlier by `B` taps. Because a
//! `B`-sample uniform block transform only completes a block after `B` inputs have
//! arrived, the tail block convolver naturally emits `y_g[t - B]` at frame `t`; shifting
//! `g[k] = h[k + B]` cancels exactly that block latency so tail taps land on time.
//! All rings, FDLs and FFT scratch buffers are allocated when building the stage on the
//! cold path.

use crate::convolver::PartitionedConvolver;
use mm_core::{SpatialPreset, SpatialSettings};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Maximum accepted impulse response duration (8 seconds).
pub const MAX_IR_SECONDS: f64 = 8.0;

/// Directory name under the app data dir holding imported IR presets.
pub const SPATIAL_PRESETS_DIR: &str = "spatial-presets";

/// Internal convolution partition / direct-head size in frames.
pub(crate) const CONV_BLOCK: usize = 512;

/// Crossfade duration in milliseconds when enabling, disabling or swapping IRs.
pub const SPATIAL_FADE_MS: f32 = 10.0;

/// Errors returned while loading an IR or managing spatial presets.
#[derive(Debug, Error)]
pub enum SpatialError {
    #[error("无法读取 IR 文件 {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("IR 文件不是有效的 RIFF/WAVE 容器（.irs 也必须是 WAV 格式；不支持 RIFX 或文本）: {0}")]
    NotWav(&'static str),
    #[error("WAV 结构损坏: {0}")]
    MalformedWav(&'static str),
    #[error("WAV 缺少必需的 {0} chunk")]
    MissingChunk(&'static str),
    #[error(
        "不支持的 WAV 编码: format_tag={format_tag}, bits={bits}（仅支持 PCM 16/24/32-bit 或 float32）"
    )]
    UnsupportedEncoding { format_tag: u16, bits: u16 },
    #[error("不支持的 IR 声道数 {0}（支持 1 单声道、2 立体声、4 真立体声）")]
    UnsupportedChannels(u16),
    #[error("无效的 IR 采样率 {0} Hz")]
    InvalidSampleRate(u32),
    #[error("IR 时长 {duration_ms} ms 超过上限 {max_ms} ms（最长 8 秒）")]
    TooLong { duration_ms: u32, max_ms: u32 },
    #[error("IR 文件不包含任何采样帧")]
    EmptyIr,
    #[error(
        "IR 采样率 {ir_rate} Hz 与链采样率 {chain_rate} Hz 不一致（请用 load_impulse_response 自动重采样）"
    )]
    SampleRateMismatch { ir_rate: u32, chain_rate: u32 },
    #[error("预置操作失败: {0}")]
    Preset(String),
}

/// Deinterleaved impulse response prepared for convolution at `sample_rate`.
#[derive(Debug, Clone)]
pub struct ImpulseResponse {
    /// L->L kernel (for 1ch mono IR this is the mono kernel, applied to both inputs).
    pub left: Vec<f32>,
    /// R->R kernel (for 1ch mono IR this equals `left`).
    pub right: Vec<f32>,
    /// True-stereo L->R cross kernel (ch1); empty for 1ch/2ch IRs.
    pub left_to_right: Vec<f32>,
    /// True-stereo R->L cross kernel (ch2); empty for 1ch/2ch IRs.
    pub right_to_left: Vec<f32>,
    /// Source channel count (1, 2 or 4). A 1ch IR is applied dual-mono.
    pub channels: usize,
    /// Sample rate of `left`/`right` (the target sample rate passed to the loader).
    pub sample_rate: u32,
    /// Duration in milliseconds after resampling.
    pub duration_ms: u32,
}

impl ImpulseResponse {
    /// Whether this IR carries true-stereo cross-coupling (4ch source).
    pub fn is_true_stereo(&self) -> bool {
        self.channels == 4 && !self.left_to_right.is_empty() && !self.right_to_left.is_empty()
    }
}

struct WavSpec {
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    block_align: usize,
    bits_per_sample: u16,
}

fn parse_wav(bytes: &[u8]) -> Result<(WavSpec, &[u8]), SpatialError> {
    if bytes.len() < 12 {
        return Err(SpatialError::NotWav("文件小于 12 字节 RIFF 头"));
    }
    if &bytes[0..4] == b"RIFX" {
        return Err(SpatialError::NotWav("不支持大端 RIFX"));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(SpatialError::NotWav("缺少 RIFF/WAVE 标识"));
    }
    let mut pos = 12usize;
    let mut spec: Option<WavSpec> = None;
    let mut data: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let start = pos + 8;
        let end = start
            .checked_add(size)
            .ok_or(SpatialError::MalformedWav("chunk 长度溢出"))?;
        if end > bytes.len() {
            return Err(SpatialError::MalformedWav("chunk 数据超出文件末尾"));
        }
        let payload = &bytes[start..end];
        if id == b"fmt " && spec.is_none() {
            if size < 16 {
                return Err(SpatialError::MalformedWav("fmt chunk 小于 16 字节"));
            }
            let tag = u16::from_le_bytes([payload[0], payload[1]]);
            let channels = u16::from_le_bytes([payload[2], payload[3]]);
            let sample_rate = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
            let block_align = u16::from_le_bytes([payload[12], payload[13]]) as usize;
            let bits = u16::from_le_bytes([payload[14], payload[15]]);
            if size >= 18 {
                let cb_size = u16::from_le_bytes([payload[16], payload[17]]) as usize;
                if 18 + cb_size > size {
                    return Err(SpatialError::MalformedWav("fmt cbSize 超出 chunk"));
                }
            }
            let effective_tag = if tag == 0xFFFE {
                // WAVE_FORMAT_EXTENSIBLE: SubFormat GUID starts at payload offset 24.
                if size < 40 {
                    return Err(SpatialError::MalformedWav("EXTENSIBLE fmt 不足 40 字节"));
                }
                u16::from_le_bytes([payload[24], payload[25]])
            } else {
                tag
            };
            let ok_encoding = match effective_tag {
                1 => matches!(bits, 16 | 24 | 32),
                3 => bits == 32,
                _ => false,
            };
            if !ok_encoding {
                return Err(SpatialError::UnsupportedEncoding {
                    format_tag: tag,
                    bits,
                });
            }
            let expected_align = (channels as usize).saturating_mul((bits / 8) as usize);
            if channels == 0 || block_align == 0 || block_align != expected_align {
                return Err(SpatialError::MalformedWav(
                    "block_align 与声道数/位深不匹配",
                ));
            }
            spec = Some(WavSpec {
                format_tag: effective_tag,
                channels,
                sample_rate,
                block_align,
                bits_per_sample: bits,
            });
        } else if id == b"data" && data.is_none() {
            data = Some(payload);
        }
        if spec.is_some() && data.is_some() {
            break;
        }
        // RIFF chunks are word-aligned: odd sizes are followed by one pad byte.
        pos = end + (size & 1);
    }
    let spec = spec.ok_or(SpatialError::MissingChunk("fmt "))?;
    let data = data.ok_or(SpatialError::MissingChunk("data"))?;
    Ok((spec, data))
}

fn decode_sample(payload: &[u8], format_tag: u16, bits: u16) -> f32 {
    match (format_tag, bits) {
        (1, 16) => {
            let v = i16::from_le_bytes([payload[0], payload[1]]);
            v as f32 / 32_768.0
        }
        (1, 24) => {
            let raw =
                (payload[0] as i32) | ((payload[1] as i32) << 8) | ((payload[2] as i32) << 16);
            let signed = if raw & 0x80_0000 != 0 {
                raw | !0xFF_FFFF
            } else {
                raw
            };
            signed as f32 / 8_388_608.0
        }
        (1, 32) => {
            let v = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            v as f32 / 2_147_483_648.0
        }
        (3, 32) => {
            let v = f32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            if v.is_finite() { v } else { 0.0 }
        }
        _ => 0.0,
    }
}

fn resample_linear(input: &[f32], from_sr: u32, to_sr: u32) -> Vec<f32> {
    if from_sr == to_sr || input.is_empty() {
        return input.to_vec();
    }
    let new_len = ((input.len() as f64 * to_sr as f64 / from_sr as f64).round() as usize).max(1);
    let ratio = from_sr as f64 / to_sr as f64;
    let mut out = Vec::with_capacity(new_len);
    for i in 0..new_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(input.len() - 1);
        let next = (idx + 1).min(input.len() - 1);
        let frac = (pos - idx as f64) as f32;
        out.push(input[idx] + (input[next] - input[idx]) * frac);
    }
    out
}

/// Load and decode a local WAV or .irs (WAV container) impulse response.
///
/// The IR is checked against the 8-second duration limit at its own sample rate,
/// deinterleaved according to the 1/2/4-channel convention documented on the module,
/// and resampled to `target_sr` if needed. Safe to call on a worker thread.
pub fn load_impulse_response(path: &Path, target_sr: u32) -> Result<ImpulseResponse, SpatialError> {
    if target_sr == 0 {
        return Err(SpatialError::InvalidSampleRate(target_sr));
    }
    let bytes = fs::read(path).map_err(|source| SpatialError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let (spec, data) = parse_wav(&bytes)?;
    if !matches!(spec.channels, 1 | 2 | 4) {
        return Err(SpatialError::UnsupportedChannels(spec.channels));
    }
    if spec.sample_rate == 0 {
        return Err(SpatialError::InvalidSampleRate(spec.sample_rate));
    }
    let frames = data.len() / spec.block_align;
    if frames == 0 {
        return Err(SpatialError::EmptyIr);
    }
    let duration_secs = frames as f64 / spec.sample_rate as f64;
    if duration_secs > MAX_IR_SECONDS + 1e-9 {
        return Err(SpatialError::TooLong {
            duration_ms: (duration_secs * 1000.0).round() as u32,
            max_ms: (MAX_IR_SECONDS * 1000.0) as u32,
        });
    }

    let ch_count = spec.channels as usize;
    let bytes_per_sample = (spec.bits_per_sample / 8) as usize;
    let mut planar = vec![Vec::with_capacity(frames); ch_count];
    for f in 0..frames {
        let base = f * spec.block_align;
        for (c, plane) in planar.iter_mut().enumerate() {
            let off = base + c * bytes_per_sample;
            plane.push(decode_sample(
                &data[off..off + bytes_per_sample],
                spec.format_tag,
                spec.bits_per_sample,
            ));
        }
    }
    for plane in &mut planar {
        *plane = resample_linear(plane, spec.sample_rate, target_sr);
    }

    let duration_ms = ((frames as f64 * 1000.0) / spec.sample_rate as f64).round() as u32;
    let (left, right, left_to_right, right_to_left) = match spec.channels {
        1 => (planar[0].clone(), planar[0].clone(), Vec::new(), Vec::new()),
        2 => (planar[0].clone(), planar[1].clone(), Vec::new(), Vec::new()),
        // True-stereo input-major layout [L->L, L->R, R->L, R->R]:
        // ch0 = LL, ch1 = LR, ch2 = RL, ch3 = RR.
        _ => (
            planar[0].clone(),
            planar[3].clone(),
            planar[1].clone(),
            planar[2].clone(),
        ),
    };

    Ok(ImpulseResponse {
        left,
        right,
        left_to_right,
        right_to_left,
        channels: ch_count,
        sample_rate: target_sr,
        duration_ms,
    })
}

/// Resample an already-decoded [`ImpulseResponse`] to `target_sr` entirely in
/// memory (FIX-09): used on rate-change paths so spatial IRs are never re-read
/// from disk by the audio feeder. Returns `None` for `target_sr == 0` or an empty
/// kernel.
pub fn resample_impulse_response(ir: &ImpulseResponse, target_sr: u32) -> Option<ImpulseResponse> {
    if target_sr == 0 || ir.sample_rate == 0 || ir.left.is_empty() || ir.right.is_empty() {
        return None;
    }
    if ir.sample_rate == target_sr {
        let mut same = ir.clone();
        same.duration_ms =
            ((same.left.len() as f64 * 1_000.0) / f64::from(target_sr)).round() as u32;
        return Some(same);
    }
    let resample = |plane: &Vec<f32>| {
        if plane.is_empty() {
            Vec::new()
        } else {
            resample_linear(plane, ir.sample_rate, target_sr)
        }
    };
    let left = resample(&ir.left);
    if left.is_empty() {
        return None;
    }
    let duration_ms = ((left.len() as f64 * 1_000.0) / f64::from(target_sr)).round() as u32;
    Some(ImpulseResponse {
        left,
        right: resample(&ir.right),
        left_to_right: resample(&ir.left_to_right),
        right_to_left: resample(&ir.right_to_left),
        channels: ir.channels,
        sample_rate: target_sr,
        duration_ms,
    })
}

/// Zero-latency hybrid convolver: direct time-domain head (first B taps) plus a
/// partition-aligned uniform FFT tail (`PartitionedConvolver`). No allocation in
/// `process_sample`.
struct HybridConvolver {
    head: Vec<f32>,
    hist: Vec<f32>,
    hist_pos: usize,
    tail: Option<PartitionedConvolver>,
    tail_in: Vec<f32>,
    tail_block_out: Vec<f32>,
    tail_ring: Vec<f32>,
    tail_fill: usize,
    tail_written: u64,
    total_in: u64,
}

impl HybridConvolver {
    fn new(kernel: &[f32]) -> Self {
        let head_len = kernel.len().min(CONV_BLOCK);
        let head = kernel[..head_len]
            .iter()
            .map(|v| if v.is_finite() { *v } else { 0.0 })
            .collect();
        let tail = if kernel.len() > CONV_BLOCK {
            Some(PartitionedConvolver::new(&kernel[CONV_BLOCK..], CONV_BLOCK))
        } else {
            None
        };
        Self {
            head,
            hist: vec![0.0; CONV_BLOCK],
            hist_pos: 0,
            tail,
            tail_in: vec![0.0; CONV_BLOCK],
            tail_block_out: vec![0.0; CONV_BLOCK],
            tail_ring: vec![0.0; 2 * CONV_BLOCK],
            tail_fill: 0,
            tail_written: 0,
            total_in: 0,
        }
    }

    fn reset(&mut self) {
        self.hist.fill(0.0);
        self.hist_pos = 0;
        if let Some(t) = &mut self.tail {
            t.reset();
        }
        self.tail_in.fill(0.0);
        self.tail_block_out.fill(0.0);
        self.tail_ring.fill(0.0);
        self.tail_fill = 0;
        self.tail_written = 0;
        self.total_in = 0;
    }

    #[inline]
    fn process_sample(&mut self, input: f32) -> f32 {
        let x = if input.is_finite() { input } else { 0.0 };
        self.hist[self.hist_pos] = x;
        self.hist_pos += 1;
        if self.hist_pos == CONV_BLOCK {
            self.hist_pos = 0;
        }

        // Direct FIR over taps 0..head_len (includes sample x itself at k = 0).
        let mut acc = 0.0f32;
        let mut idx = if self.hist_pos == 0 {
            CONV_BLOCK - 1
        } else {
            self.hist_pos - 1
        };
        for &h in &self.head {
            acc += h * self.hist[idx];
            idx = if idx == 0 { CONV_BLOCK - 1 } else { idx - 1 };
        }

        if self.tail.is_some() {
            let t = self.total_in;
            let mut tail_y = 0.0;
            if t >= CONV_BLOCK as u64 {
                let j = (t - CONV_BLOCK as u64) as usize;
                tail_y = self.tail_ring[j % (2 * CONV_BLOCK)];
            }
            self.tail_in[self.tail_fill] = x;
            self.tail_fill += 1;
            if self.tail_fill == CONV_BLOCK {
                if let Some(tail) = &mut self.tail {
                    tail.process(&self.tail_in, &mut self.tail_block_out);
                }
                let base = self.tail_written as usize % (2 * CONV_BLOCK);
                if base + CONV_BLOCK <= 2 * CONV_BLOCK {
                    self.tail_ring[base..base + CONV_BLOCK].copy_from_slice(&self.tail_block_out);
                } else {
                    let first = 2 * CONV_BLOCK - base;
                    self.tail_ring[base..].copy_from_slice(&self.tail_block_out[..first]);
                    self.tail_ring[..CONV_BLOCK - first]
                        .copy_from_slice(&self.tail_block_out[first..]);
                }
                self.tail_written += CONV_BLOCK as u64;
                self.tail_fill = 0;
            }
            self.total_in += 1;
            let out = acc + tail_y;
            if out.is_finite() { out } else { 0.0 }
        } else {
            self.total_in += 1;
            if acc.is_finite() { acc } else { 0.0 }
        }
    }
}

struct ConvolverBank {
    ll: HybridConvolver,
    rr: HybridConvolver,
    lr: Option<HybridConvolver>,
    rl: Option<HybridConvolver>,
}

impl ConvolverBank {
    fn new(ir: &ImpulseResponse) -> Self {
        Self {
            ll: HybridConvolver::new(&ir.left),
            rr: HybridConvolver::new(&ir.right),
            lr: if ir.is_true_stereo() {
                Some(HybridConvolver::new(&ir.left_to_right))
            } else {
                None
            },
            rl: if ir.is_true_stereo() {
                Some(HybridConvolver::new(&ir.right_to_left))
            } else {
                None
            },
        }
    }

    fn reset(&mut self) {
        self.ll.reset();
        self.rr.reset();
        if let Some(c) = &mut self.lr {
            c.reset();
        }
        if let Some(c) = &mut self.rl {
            c.reset();
        }
    }

    #[inline]
    fn process_frame(&mut self, in_l: f32, in_r: f32) -> (f32, f32) {
        let l = self.ll.process_sample(in_l);
        let mut r = self.rr.process_sample(in_r);
        let mut cross_l = 0.0;
        if let Some(lr) = &mut self.lr {
            r += lr.process_sample(in_l);
        }
        if let Some(rl) = &mut self.rl {
            cross_l = rl.process_sample(in_r);
        }
        (l + cross_l, r)
    }
}

/// Spatial stage inserted after main EQ/effects/loudness-max and before the
/// master limiter / true-peak limiter / dither safety tail.
pub(crate) struct SpatialStage {
    sample_rate: f32,
    target_enabled: bool,
    target_wet: f32,
    current_mix: f32,
    fade_step: f32,
    bank: Option<Box<ConvolverBank>>,
    old_bank: Option<Box<ConvolverBank>>,
    switch_mix: f32,
    switch_step: f32,
    ir: Option<ImpulseResponse>,
    ir_path: Option<PathBuf>,
}

impl SpatialStage {
    pub fn new(sample_rate: f32) -> Self {
        let fade_frames = (sample_rate * SPATIAL_FADE_MS / 1000.0).max(1.0);
        Self {
            sample_rate,
            target_enabled: false,
            target_wet: 0.5,
            current_mix: 0.0,
            fade_step: 1.0 / fade_frames,
            bank: None,
            old_bank: None,
            switch_mix: 0.0,
            switch_step: 1.0 / fade_frames,
            ir: None,
            ir_path: None,
        }
    }

    pub fn set_settings(&mut self, settings: &SpatialSettings) {
        self.target_enabled = settings.enabled;
        let wet = if settings.wet_percent.is_finite() {
            settings.wet_percent.clamp(0.0, 100.0)
        } else {
            0.0
        };
        self.target_wet = wet / 100.0;
    }

    pub fn set_ir(
        &mut self,
        ir: ImpulseResponse,
        path: Option<PathBuf>,
    ) -> Result<(), SpatialError> {
        let chain_sr = self.sample_rate as u32;
        if ir.sample_rate != chain_sr {
            return Err(SpatialError::SampleRateMismatch {
                ir_rate: ir.sample_rate,
                chain_rate: chain_sr,
            });
        }
        let new_bank = Box::new(ConvolverBank::new(&ir));
        if self.bank.is_some() && self.current_mix > 0.0 {
            // Crossfade from the old IR's tail to the new IR over 10 ms.
            self.old_bank = self.bank.take();
            self.switch_mix = 1.0;
        } else {
            self.old_bank = None;
            self.switch_mix = 0.0;
        }
        self.bank = Some(new_bank);
        self.ir = Some(ir);
        self.ir_path = path;
        Ok(())
    }

    pub fn clear_ir(&mut self) {
        self.bank = None;
        self.old_bank = None;
        self.switch_mix = 0.0;
        self.current_mix = 0.0;
        self.ir = None;
        self.ir_path = None;
    }

    pub fn ir(&self) -> Option<&ImpulseResponse> {
        self.ir.as_ref()
    }

    pub fn ir_path(&self) -> Option<&Path> {
        self.ir_path.as_deref()
    }

    pub fn is_bypassed(&self) -> bool {
        let target = if self.target_enabled && self.bank.is_some() {
            self.target_wet
        } else {
            0.0
        };
        self.current_mix == 0.0 && target == 0.0 && self.old_bank.is_none()
    }

    pub fn reset(&mut self) {
        if let Some(b) = &mut self.bank {
            b.reset();
        }
        if let Some(b) = &mut self.old_bank {
            b.reset();
        }
        self.old_bank = None;
        self.switch_mix = 0.0;
        self.current_mix = if self.target_enabled && self.bank.is_some() {
            self.target_wet
        } else {
            0.0
        };
    }

    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let target = if self.target_enabled && self.bank.is_some() {
            self.target_wet
        } else {
            0.0
        };
        if self.current_mix == 0.0 && target == 0.0 && self.old_bank.is_none() {
            return (l, r);
        }
        if (self.current_mix - target).abs() <= self.fade_step {
            self.current_mix = target;
        } else if self.current_mix < target {
            self.current_mix += self.fade_step;
        } else {
            self.current_mix -= self.fade_step;
        }

        let (mut wet_l, mut wet_r) = match &mut self.bank {
            Some(bank) => bank.process_frame(l, r),
            None => (0.0, 0.0),
        };
        if let Some(old) = &mut self.old_bank {
            if self.switch_mix > 0.0 {
                let (ol, or) = old.process_frame(l, r);
                wet_l = ol * self.switch_mix + wet_l * (1.0 - self.switch_mix);
                wet_r = or * self.switch_mix + wet_r * (1.0 - self.switch_mix);
            }
            self.switch_mix -= self.switch_step;
            if self.switch_mix <= 0.0 {
                self.switch_mix = 0.0;
                self.old_bank = None;
            }
        }
        if self.current_mix <= 0.0 {
            return (l, r);
        }
        let mix = self.current_mix;
        let out_l = (1.0 - mix) * l + mix * wet_l;
        let out_r = (1.0 - mix) * r + mix * wet_r;
        (
            if out_l.is_finite() { out_l } else { 0.0 },
            if out_r.is_finite() { out_r } else { 0.0 },
        )
    }
}

/// Directory used for imported spatial IR presets: `<data_dir>/spatial-presets/`.
pub fn spatial_presets_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(SPATIAL_PRESETS_DIR)
}

fn sanitize_stem(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .take(80)
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "ir".to_string()
    } else {
        trimmed.to_string()
    }
}

fn preset_extension(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("irs") => "irs",
        _ => "wav",
    }
}

/// Copy and validate an external WAV/IRS into `<data_dir>/spatial-presets/`.
///
/// On a filename collision with an existing different file, a `-2`, `-3`... suffix
/// is appended. The caller updates `SpatialSettings::presets` and `selected`.
pub fn import_spatial_preset(
    data_dir: &Path,
    source: &Path,
    name: Option<&str>,
) -> Result<SpatialPreset, SpatialError> {
    // Validate on the cold path so presets can never fail IR decoding later.
    load_impulse_response(source, 48_000)?;
    let dir = spatial_presets_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|source| SpatialError::Io {
        path: dir.clone(),
        source,
    })?;
    let ext = preset_extension(source);
    let raw_name = name.map(str::to_string).unwrap_or_else(|| {
        source
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("ir")
            .to_string()
    });
    let stem = sanitize_stem(&raw_name);
    let mut final_name = stem.clone();
    let mut candidate = dir.join(format!("{final_name}.{ext}"));
    let mut counter = 2usize;
    while candidate.exists() {
        final_name = format!("{stem}-{counter}");
        candidate = dir.join(format!("{final_name}.{ext}"));
        counter += 1;
    }
    fs::copy(source, &candidate).map_err(|source| SpatialError::Io {
        path: candidate.clone(),
        source,
    })?;
    Ok(SpatialPreset {
        name: final_name,
        path: candidate,
    })
}

/// Rename a preset's display name and its on-disk file stem (keeps the extension).
///
/// `name` is set to the **sanitized file stem** (FIX-13), matching how
/// [`import_spatial_preset`] names presets so `preset.name` always corresponds to
/// `preset.path`'s file stem. Returns the updated preset; on error `preset` is unchanged.
pub fn rename_spatial_preset(
    preset: &mut SpatialPreset,
    new_name: &str,
) -> Result<SpatialPreset, SpatialError> {
    if new_name.trim().is_empty() {
        return Err(SpatialError::Preset("预置名称不能为空".to_string()));
    }
    let stem = sanitize_stem(new_name);
    let ext = preset_extension(&preset.path);
    let parent = preset
        .path
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| SpatialError::Preset("预置路径无父目录".to_string()))?;
    let target = parent.join(format!("{stem}.{ext}"));
    if target != preset.path && target.exists() {
        return Err(SpatialError::Preset(format!(
            "目标文件已存在: {}",
            target.display()
        )));
    }
    if preset.path.exists() && target != preset.path {
        fs::rename(&preset.path, &target).map_err(|source| SpatialError::Io {
            path: target.clone(),
            source,
        })?;
    }
    preset.name = stem;
    preset.path = target;
    Ok(preset.clone())
}

/// Delete a preset's backing file (missing files are ignored).
pub fn delete_spatial_preset(preset: &SpatialPreset) -> Result<(), SpatialError> {
    match fs::remove_file(&preset.path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SpatialError::Io {
            path: preset.path.clone(),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::SpatialSettings;

    fn lcg(n: usize, seed: &mut u32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((*seed >> 8) as f32 / 8_388_608.0 - 1.0) * 0.5
            })
            .collect()
    }

    fn direct(kernel: &[f32], input: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0_f32; input.len()];
        for (n, slot) in out.iter_mut().enumerate() {
            let mut acc = 0.0_f32;
            for (k, &h) in kernel.iter().enumerate().take(n + 1) {
                acc += h * input[n - k];
            }
            *slot = acc;
        }
        out
    }

    #[test]
    fn hybrid_convolver_is_zero_latency_for_arbitrary_chunks() {
        let mut seed = 99u32;
        let kernel = lcg(2500, &mut seed); // > CONV_BLOCK, exercises FFT tail
        let input = lcg(6000, &mut seed);
        let want = direct(&kernel, &input);
        let mut conv = HybridConvolver::new(&kernel);
        let chunk_sizes = [1usize, 7, 513, 33, 512, 1000, 2, 999, 64];
        let mut offset = 0;
        let mut step = 0;
        while offset < input.len() {
            let len = chunk_sizes[step % chunk_sizes.len()].min(input.len() - offset);
            for i in 0..len {
                let got = conv.process_sample(input[offset + i]);
                assert!(
                    (got - want[offset + i]).abs() < 1e-4,
                    "sample {} got {got} want {}",
                    offset + i,
                    want[offset + i]
                );
            }
            offset += len;
            step += 1;
        }
    }

    #[test]
    fn spatial_stage_starts_and_ends_bit_exact_at_zero_mix() {
        let ir = ImpulseResponse {
            left: vec![0.8, 0.3],
            right: vec![0.7, 0.2],
            left_to_right: Vec::new(),
            right_to_left: Vec::new(),
            channels: 2,
            sample_rate: 48_000,
            duration_ms: 1,
        };
        let mut stage = SpatialStage::new(48_000.0);
        assert!(stage.is_bypassed());
        assert_eq!(stage.process_frame(0.25, -0.5), (0.25, -0.5));

        let mut on = SpatialSettings {
            enabled: true,
            wet_percent: 100.0,
            ..Default::default()
        };
        stage.set_settings(&on);
        stage.set_ir(ir, None).unwrap();
        for _ in 0..1000 {
            stage.process_frame(0.1, 0.1);
        }
        assert!(!stage.is_bypassed());

        on.enabled = false;
        stage.set_settings(&on);
        for _ in 0..1000 {
            stage.process_frame(0.1, 0.1);
        }
        assert!(stage.is_bypassed());
        assert_eq!(stage.process_frame(0.3, -0.7), (0.3, -0.7));
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    fn wav_bytes(rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let data_len = frames * channels as usize * 2;
        let mut out = Vec::with_capacity(44 + data_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_len as u32).to_le_bytes());
        for i in 0..frames {
            let v = if i == 0 {
                6000i16
            } else {
                (300 / (i as i32 + 1)).min(4000) as i16
            };
            for _ in 0..channels {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn import_copies_validates_and_deduplicates_presets() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("hall.wav");
        std::fs::write(&source, wav_bytes(48_000, 2, 2_400)).unwrap();
        let data_dir = dir.path().join("data");
        let preset = import_spatial_preset(&data_dir, &source, None).expect("import");
        assert_eq!(preset.name, "hall");
        assert!(preset.path.starts_with(spatial_presets_dir(&data_dir)));
        assert!(preset.path.is_file());
        assert_eq!(
            preset.path.extension().and_then(|e| e.to_str()),
            Some("wav")
        );
        // Importing again never overwrites: a -2 suffix is generated.
        let second = import_spatial_preset(&data_dir, &source, None).expect("second import");
        assert_eq!(second.name, "hall-2");
        assert!(second.path.is_file() && second.path != preset.path);
        // A custom display name is sanitised.
        let named = import_spatial_preset(&data_dir, &source, Some("My/Hall IR")).expect("named");
        assert_eq!(named.name, "My_Hall IR");
    }

    #[test]
    fn import_rejects_non_wav_and_over_eight_second_ir() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let text = dir.path().join("fake.irs");
        std::fs::write(&text, "this is not a wav").unwrap();
        let err = import_spatial_preset(&data_dir, &text, None).expect_err("must reject");
        assert!(matches!(err, SpatialError::NotWav(_)), "{err:?}");
        // 9 seconds at 8 kHz = 72 000 mono frames -> TooLong.
        let long = dir.path().join("long.wav");
        std::fs::write(&long, wav_bytes(8_000, 1, 72_000)).unwrap();
        let err = import_spatial_preset(&data_dir, &long, None).expect_err("too long");
        assert!(matches!(err, SpatialError::TooLong { .. }), "{err:?}");
        assert!(
            !spatial_presets_dir(&data_dir).exists()
                || std::fs::read_dir(spatial_presets_dir(&data_dir))
                    .unwrap()
                    .next()
                    .is_none()
        );
    }

    #[test]
    fn rename_moves_file_and_delete_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("studio.wav");
        std::fs::write(&source, wav_bytes(48_000, 2, 1_200)).unwrap();
        let data_dir = dir.path().join("data");
        let mut preset = import_spatial_preset(&data_dir, &source, None).expect("import");
        let old_path = preset.path.clone();
        let renamed = rename_spatial_preset(&mut preset, "大教堂").expect("rename");
        assert_eq!(preset.name, "大教堂");
        assert_eq!(renamed, preset);
        assert!(!old_path.exists(), "old file moved");
        assert!(preset.path.is_file());
        assert_eq!(
            preset.path.file_name().and_then(|n| n.to_str()),
            Some("大教堂.wav")
        );
        // Empty rename is rejected and leaves the preset intact.
        let err = rename_spatial_preset(&mut preset, "   ").expect_err("empty name");
        assert!(matches!(err, SpatialError::Preset(_)), "{err:?}");
        delete_spatial_preset(&preset).expect("delete");
        assert!(!preset.path.exists());
        // Deleting again (missing file) is a no-op success.
        delete_spatial_preset(&preset).expect("missing ok");
    }

    #[test]
    fn rename_rejects_existing_target_and_sanitizes_to_matching_stem() {
        let dir = tempfile::tempdir().unwrap();
        let source_a = dir.path().join("a.wav");
        let source_b = dir.path().join("b.wav");
        std::fs::write(&source_a, wav_bytes(48_000, 2, 1_200)).unwrap();
        std::fs::write(&source_b, wav_bytes(48_000, 2, 1_200)).unwrap();
        let data_dir = dir.path().join("data");
        let mut first =
            import_spatial_preset(&data_dir, &source_a, Some("Hall")).expect("import a");
        let mut second =
            import_spatial_preset(&data_dir, &source_b, Some("Room")).expect("import b");

        // Renaming onto another preset's existing file is rejected, leaving both intact.
        let before = first.clone();
        let err = rename_spatial_preset(&mut first, &second.name).expect_err("duplicate target");
        assert!(matches!(err, SpatialError::Preset(_)), "{err:?}");
        assert_eq!(first, before, "failed rename keeps the preset unchanged");
        assert!(first.path.is_file());
        assert!(second.path.is_file());

        // Same-stem rename is a no-op success (file stays put).
        let same = rename_spatial_preset(&mut first, "Hall").expect("same stem");
        assert_eq!(same, first);

        // Special characters are sanitized and the display name matches the file stem.
        let renamed = rename_spatial_preset(&mut first, "My/Hall IR").expect("sanitize");
        assert_eq!(renamed.name, "My_Hall IR");
        assert_eq!(first.name, "My_Hall IR");
        assert_eq!(
            first.path.file_stem().and_then(|s| s.to_str()),
            Some("My_Hall IR")
        );
        assert!(first.path.is_file());

        // A name that sanitizes to an existing stem collides and is rejected.
        let err =
            rename_spatial_preset(&mut second, "My_Hall IR").expect_err("sanitized collision");
        assert!(matches!(err, SpatialError::Preset(_)), "{err:?}");
        assert_eq!(second.name, "Room");
    }

    #[test]
    fn delete_preset_reports_real_io_errors_and_ignores_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("not-a-file");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("child"), b"keep").unwrap();
        let preset = SpatialPreset {
            name: "folder".to_string(),
            path: folder.clone(),
        };
        let err =
            delete_spatial_preset(&preset).expect_err("directory cannot be removed as a file");
        assert!(matches!(err, SpatialError::Io { .. }), "{err:?}");
        assert!(folder.is_dir() && folder.join("child").is_file());

        let missing = SpatialPreset {
            name: "gone".to_string(),
            path: dir.path().join("gone.wav"),
        };
        delete_spatial_preset(&missing).expect("NotFound is treated as already deleted");
    }

    #[test]
    fn resample_impulse_response_keeps_duration_and_rate() {
        let ir = ImpulseResponse {
            left: vec![0.8, 0.4, 0.2, 0.1],
            right: vec![0.7, 0.3, 0.15, 0.05],
            left_to_right: Vec::new(),
            right_to_left: Vec::new(),
            channels: 2,
            sample_rate: 48_000,
            duration_ms: 1,
        };
        let up = resample_impulse_response(&ir, 96_000).expect("upsample");
        assert_eq!(up.sample_rate, 96_000);
        assert!(
            up.left.len() >= 7 && up.left.len() <= 9,
            "len {}",
            up.left.len()
        );
        assert!(up.left.iter().all(|s| s.is_finite()));
        assert!(up.duration_ms <= 1);

        let down = resample_impulse_response(&ir, 24_000).expect("downsample");
        assert_eq!(down.sample_rate, 24_000);
        assert!(
            !down.left.is_empty() && down.left.len() <= 3,
            "len {}",
            down.left.len()
        );
        assert!(down.left.iter().all(|s| s.is_finite()));

        let same = resample_impulse_response(&ir, 48_000).expect("same rate");
        assert_eq!(same.sample_rate, 48_000);
        assert_eq!(same.left.len(), ir.left.len());
    }
}
