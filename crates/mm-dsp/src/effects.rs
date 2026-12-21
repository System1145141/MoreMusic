//! The plugin's 23-slider effects section.
//!
//! The graph is a port of initEffectsNodes / setEffect from the MoeKoe EQ
//! plugin. Two quirks are preserved on purpose:
//!
//! 1. The parallel branches are a summing bus, not a wet/dry crossfade: every
//!    branch adds to the dry signal, so values never act as a "mix" toward the
//!    processed signal.
//! 2. Any slider that differs from AUDIO_EFFECTS_DEFAULT engages the whole
//!    relay segment (crossfeed, widener, loudness compensation, de-esser,
//!    output gain). [EffectsBus::active] reports that condition; the caller
//!    additionally gates it with effects_enabled.
//! 3. The reverb branch reproduces the browser default `ConvolverNode.normalize
//!    = true`: the synthetic 2 s impulse is scaled by the equal-power factor
//!    computed from its RMS before convolution. The raw impulse would make the
//!    wet path tens of times louder than the dry mix and the master limiter
//!    would turn that into a piercing squeal.
//!
//! Everything downstream of outputGainNode (loudness maximizer, limiter,
//! true peak, panner) lives in the master section of [crate::chain].

use crate::biquad::{Biquad, BiquadKind};
use crate::convolver::PartitionedConvolver;
use crate::dynamics::{Compressor, Oversampler4};
use mm_core::EffectsSettings;
use std::f32::consts::PI;

/// Slider keys in the order used by mm-core's EffectsSettings.
pub const EFFECT_KEYS: [&str; 23] = [
    "bassBoost",
    "dynamicBass",
    "warmth",
    "vocalEnhance",
    "presence",
    "clarity",
    "trebleBoost",
    "dynamicEnhance",
    "ambiance",
    "surround",
    "reverb",
    "outputGain",
    "stereoBalance",
    "loudnessCompensation",
    "harmonicExciter",
    "crossfeed",
    "subHarmonic",
    "tubeSaturation",
    "multibandComp",
    "deEsser",
    "stereoWidener",
    "tapeEmulation",
    "loudnessMaximizer",
];

/// The plugin's reverb noise seeds (constants.js REVERB_SEED_VALUES).
pub const REVERB_SEED_VALUES: [f32; 32] = [
    0.327, 0.512, 0.891, 0.234, 0.678, 0.456, 0.123, 0.789, 0.345, 0.567, 0.890, 0.012, 0.456,
    0.678, 0.901, 0.234, 0.567, 0.890, 0.123, 0.456, 0.789, 0.012, 0.345, 0.678, 0.901, 0.234,
    0.567, 0.890, 0.123, 0.456, 0.789, 0.012,
];

/// Number of samples in one reverb convolution block.
pub const REVERB_BLOCK: usize = 1024;

/// A copyable snapshot of the 23 sliders (raw 0..100 values).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectsParams {
    /// 低频增强 slider.
    pub bass_boost: f32,
    /// 动态低频 slider.
    pub dynamic_bass: f32,
    /// 温暖度 slider.
    pub warmth: f32,
    /// 人声增强 slider.
    pub vocal_enhance: f32,
    /// 临场感 slider.
    pub presence: f32,
    /// 清晰度 slider.
    pub clarity: f32,
    /// 高频增强 slider.
    pub treble_boost: f32,
    /// 动态增强 slider.
    pub dynamic_enhance: f32,
    /// 氛围 slider.
    pub ambiance: f32,
    /// 环绕 slider.
    pub surround: f32,
    /// 混响 slider.
    pub reverb: f32,
    /// 输出增益 slider (default 50).
    pub output_gain: f32,
    /// 立体声平衡 slider (default 50).
    pub stereo_balance: f32,
    /// 响度补偿 slider.
    pub loudness_compensation: f32,
    /// 谐波激励 slider.
    pub harmonic_exciter: f32,
    /// 交叉馈送 slider.
    pub crossfeed: f32,
    /// 次谐波 slider.
    pub sub_harmonic: f32,
    /// 电子管饱和 slider.
    pub tube_saturation: f32,
    /// 多段压缩 slider.
    pub multiband_comp: f32,
    /// 去齿音 slider.
    pub de_esser: f32,
    /// 立体声扩展 slider.
    pub stereo_widener: f32,
    /// 磁带模拟 slider.
    pub tape_emulation: f32,
    /// 响度最大化 slider.
    pub loudness_maximizer: f32,
}

impl Default for EffectsParams {
    fn default() -> Self {
        Self {
            bass_boost: 0.0,
            dynamic_bass: 0.0,
            warmth: 0.0,
            vocal_enhance: 0.0,
            presence: 0.0,
            clarity: 0.0,
            treble_boost: 0.0,
            dynamic_enhance: 0.0,
            ambiance: 0.0,
            surround: 0.0,
            reverb: 0.0,
            output_gain: 50.0,
            stereo_balance: 50.0,
            loudness_compensation: 0.0,
            harmonic_exciter: 0.0,
            crossfeed: 0.0,
            sub_harmonic: 0.0,
            tube_saturation: 0.0,
            multiband_comp: 0.0,
            de_esser: 0.0,
            stereo_widener: 0.0,
            tape_emulation: 0.0,
            loudness_maximizer: 0.0,
        }
    }
}

impl EffectsParams {
    /// Snapshot the mm-core effects block.
    pub fn from_settings(s: &EffectsSettings) -> Self {
        Self {
            bass_boost: s.bass_boost,
            dynamic_bass: s.dynamic_bass,
            warmth: s.warmth,
            vocal_enhance: s.vocal_enhance,
            presence: s.presence,
            clarity: s.clarity,
            treble_boost: s.treble_boost,
            dynamic_enhance: s.dynamic_enhance,
            ambiance: s.ambiance,
            surround: s.surround,
            reverb: s.reverb,
            output_gain: s.output_gain,
            stereo_balance: s.stereo_balance,
            loudness_compensation: s.loudness_compensation,
            harmonic_exciter: s.harmonic_exciter,
            crossfeed: s.crossfeed,
            sub_harmonic: s.sub_harmonic,
            tube_saturation: s.tube_saturation,
            multiband_comp: s.multiband_comp,
            de_esser: s.de_esser,
            stereo_widener: s.stereo_widener,
            tape_emulation: s.tape_emulation,
            loudness_maximizer: s.loudness_maximizer,
        }
    }

    /// Read one slider by plugin key.
    pub fn get(&self, key: &str) -> Option<f32> {
        Some(match key {
            "bassBoost" => self.bass_boost,
            "dynamicBass" => self.dynamic_bass,
            "warmth" => self.warmth,
            "vocalEnhance" => self.vocal_enhance,
            "presence" => self.presence,
            "clarity" => self.clarity,
            "trebleBoost" => self.treble_boost,
            "dynamicEnhance" => self.dynamic_enhance,
            "ambiance" => self.ambiance,
            "surround" => self.surround,
            "reverb" => self.reverb,
            "outputGain" => self.output_gain,
            "stereoBalance" => self.stereo_balance,
            "loudnessCompensation" => self.loudness_compensation,
            "harmonicExciter" => self.harmonic_exciter,
            "crossfeed" => self.crossfeed,
            "subHarmonic" => self.sub_harmonic,
            "tubeSaturation" => self.tube_saturation,
            "multibandComp" => self.multiband_comp,
            "deEsser" => self.de_esser,
            "stereoWidener" => self.stereo_widener,
            "tapeEmulation" => self.tape_emulation,
            "loudnessMaximizer" => self.loudness_maximizer,
            _ => return None,
        })
    }

    /// Write one slider by plugin key, clamped to 0..100.
    pub fn set(&mut self, key: &str, value: f32) -> bool {
        let v = if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            0.0
        };
        let slot = match key {
            "bassBoost" => &mut self.bass_boost,
            "dynamicBass" => &mut self.dynamic_bass,
            "warmth" => &mut self.warmth,
            "vocalEnhance" => &mut self.vocal_enhance,
            "presence" => &mut self.presence,
            "clarity" => &mut self.clarity,
            "trebleBoost" => &mut self.treble_boost,
            "dynamicEnhance" => &mut self.dynamic_enhance,
            "ambiance" => &mut self.ambiance,
            "surround" => &mut self.surround,
            "reverb" => &mut self.reverb,
            "outputGain" => &mut self.output_gain,
            "stereoBalance" => &mut self.stereo_balance,
            "loudnessCompensation" => &mut self.loudness_compensation,
            "harmonicExciter" => &mut self.harmonic_exciter,
            "crossfeed" => &mut self.crossfeed,
            "subHarmonic" => &mut self.sub_harmonic,
            "tubeSaturation" => &mut self.tube_saturation,
            "multibandComp" => &mut self.multiband_comp,
            "deEsser" => &mut self.de_esser,
            "stereoWidener" => &mut self.stereo_widener,
            "tapeEmulation" => &mut self.tape_emulation,
            "loudnessMaximizer" => &mut self.loudness_maximizer,
            _ => return false,
        };
        *slot = v;
        true
    }

    /// True when every slider equals the plugin default.
    pub fn is_default(&self) -> bool {
        EFFECT_KEYS.iter().all(|k| {
            self.get(k)
                .zip(EffectsParams::default().get(k))
                .is_some_and(|(a, b)| (a - b).abs() < 1e-6)
        })
    }
}

/// Exciter transfer: (1 + k) x - k x^3, x clamped to the WaveShaper domain.
pub fn exciter_shape(k: f32, x: f32) -> f32 {
    let x = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if k <= 0.0 {
        return x;
    }
    (1.0 + k) * x - k * x * x * x
}

/// Sub-harmonic transfer: sign(x) * (|x| (1 - k) + x^2 k).
pub fn sub_harmonic_shape(k: f32, x: f32) -> f32 {
    let x = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if k <= 0.0 {
        return x;
    }
    let a = x.abs();
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    sign * (a * (1.0 - k) + x * x * k)
}

/// Tube transfer: (1 + k) tanh(x (1 + k)) / tanh(1 + k).
pub fn tube_shape(k: f32, x: f32) -> f32 {
    let x = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if k <= 0.0 {
        return x;
    }
    let drive = 1.0 + k;
    drive * (x * drive).tanh() / drive.tanh().max(1e-9)
}

/// Tape transfer: x + 0.15 k (sin(pi x) - x).
pub fn tape_shape(k: f32, x: f32) -> f32 {
    let x = if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if k <= 0.0 {
        return x;
    }
    x + 0.15 * k * ((PI * x).sin() - x)
}

/// Stereo widener matrix (positive diagonal, negative cross term).
pub fn widener_matrix(value: f32) -> (f32, f32) {
    let value = if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let v = value / 100.0;
    let w = 1.0 + 0.5 * v;
    ((1.0 + w) / 2.0, (1.0 - w) / 2.0)
}

/// dynamicEnhance mapping: (input gain, ratio, threshold dB).
pub fn dynamic_enhance_params(value: f32) -> (f32, f32, f32) {
    let value = if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let v = value / 100.0;
    let input = 1.0 + 0.5 * v;
    if value <= 0.0 {
        (input, 1.0, 0.0)
    } else {
        (input, 1.0 + 11.0 * v, -20.0 + 20.0 * v)
    }
}

/// multibandComp mapping: (threshold dB, ratio, linear makeup per band).
pub fn multiband_params(value: f32) -> (f32, f32, f32) {
    let value = if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let c = value / 100.0;
    (-20.0 + 10.0 * c, 1.0 + 4.0 * c, 0.5 * c)
}

/// loudnessMaximizer mapping: (threshold dB, ratio, linear makeup).
///
/// The makeup gain is applied even at value 0 (10^0 = 1), matching setEffect.
pub fn loudness_maximizer_params(value: f32) -> (f32, f32, f32) {
    let v = if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    };
    let f = v / 100.0;
    let (threshold, ratio) = if v <= 0.0 {
        (0.0, 1.0)
    } else {
        (-10.0 - 20.0 * f, 1.0 + 7.0 * f)
    };
    (threshold, ratio, 10.0_f32.powf(f * 6.0 / 20.0))
}

/// Build the plugin's 2 s synthetic reverb impulse.
pub fn reverb_impulse(sample_rate: f32) -> Vec<f32> {
    let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    };
    let len = (sr * 2.0).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let noise = REVERB_SEED_VALUES[i % REVERB_SEED_VALUES.len()] * 2.0 - 1.0;
        out.push(noise * (-3.0 * i as f32 / len as f32).exp());
    }
    out
}

/// Chromium's ConvolverNode gain calibration, in dB (reverb.cc
/// `kGainCalibration = -58`).
const REVERB_GAIN_CALIBRATION_DB: f32 = -58.0;
/// Sample rate the gain calibration was measured at.
const REVERB_GAIN_CALIBRATION_SR: f32 = 44_100.0;
/// Power floor for silent or near-silent impulse responses (`kMinPower`).
const REVERB_MIN_POWER: f32 = 0.000_125;

/// Equal-power scale Web Audio applies to a ConvolverNode impulse response.
///
/// The plugin leaves `normalize` at its default (true) on the reverb node, so
/// the browser scales the 2 s synthetic IR by
/// `10^(-58/20) * (44100 / sample_rate) / rms`. The raw kernel has an RMS of
/// about 0.2 at 48 kHz; without this factor its convolution output is roughly
/// 31x the dry level in broadband power (and far more on the IR's 1.5 kHz
/// comb peaks), which the master limiter turns into a piercing squeal.
///
/// The plugin's buffer is 2 channels with identical data, so the per-channel
/// RMS equals the mono RMS used here.
pub fn reverb_normalization_scale(impulse: &[f32], sample_rate: f32) -> f32 {
    let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    };
    let mut sum_sq = 0.0_f64;
    for v in impulse {
        if v.is_finite() {
            let s = f64::from(*v);
            sum_sq += s * s;
        }
    }
    let length = impulse.len().max(1);
    let rms = (sum_sq / length as f64).sqrt() as f32;
    let power = if rms.is_finite() && rms >= REVERB_MIN_POWER {
        rms
    } else {
        REVERB_MIN_POWER
    };
    let calibration = 10.0_f32.powf(REVERB_GAIN_CALIBRATION_DB * 0.05);
    (1.0 / power) * calibration * (REVERB_GAIN_CALIBRATION_SR / sr)
}

/// A fractional delay line with linear interpolation (WebAudio DelayNode).
#[derive(Debug, Clone)]
pub struct DelayLine {
    buf: Vec<f32>,
    idx: usize,
}

impl DelayLine {
    /// Create a line that can hold delay_seconds of audio at sample_rate.
    pub fn new(delay_seconds: f32, sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let len = ((delay_seconds.max(0.001) * sr).ceil() as usize + 4).max(4);
        Self {
            buf: vec![0.0; len],
            idx: 0,
        }
    }

    /// Capacity in samples.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// True when the line has no storage (never).
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// Push one sample.
    pub fn push(&mut self, x: f32) {
        self.buf[self.idx] = if x.is_finite() { x } else { 0.0 };
        self.idx = (self.idx + 1) % self.buf.len();
    }

    /// Read with a fractional delay in samples (0 = most recent sample).
    pub fn read(&self, delay_samples: f32) -> f32 {
        let len = self.buf.len();
        let max = (len - 2) as f32;
        let d = if delay_samples.is_finite() {
            delay_samples.clamp(0.0, max)
        } else {
            0.0
        };
        let i0 = d.floor() as usize;
        let frac = d - i0 as f32;
        let a = self.buf[(self.idx + len - 1 - i0) % len];
        let b = self.buf[(self.idx + len - 2 - i0) % len];
        a + (b - a) * frac
    }

    /// Clear the line.
    pub fn reset(&mut self) {
        for v in self.buf.iter_mut() {
            *v = 0.0;
        }
        self.idx = 0;
    }
}

/// The full effects relay segment.
pub struct EffectsBus {
    sample_rate: f32,
    params: EffectsParams,
    clarity: Biquad,
    presence: Biquad,
    bass_boost: Biquad,
    treble_boost: Biquad,
    vocal_enhance: Biquad,
    warmth: Biquad,
    dynamic_bass: Biquad,
    dynamic_in_gain: f32,
    dynamic_enhancer: Compressor,
    ambiance: [DelayLine; 2],
    ambiance_samples: f32,
    ambiance_gain: f32,
    surround_delay: [DelayLine; 2],
    surround_samples: [f32; 2],
    surround_hp: [Biquad; 2],
    surround_gain: f32,
    reverb_l: PartitionedConvolver,
    reverb_r: PartitionedConvolver,
    reverb_in_l: Vec<f32>,
    reverb_in_r: Vec<f32>,
    reverb_out_l: Vec<f32>,
    reverb_out_r: Vec<f32>,
    reverb_fill: usize,
    reverb_pos: usize,
    reverb_gain: f32,
    exciter_hp: Biquad,
    exciter_k: f32,
    exciter_mix: f32,
    exciter_shaper: [Oversampler4; 2],
    sub_lp: Biquad,
    sub_k: f32,
    sub_mix: f32,
    sub_shaper: [Oversampler4; 2],
    tube_k: f32,
    tube_mix: f32,
    tube_shaper: [Oversampler4; 2],
    mb_low: Biquad,
    mb_mid: Biquad,
    mb_high: Biquad,
    mb_comps: [Compressor; 3],
    mb_gain: f32,
    tape_k: f32,
    tape_mix: f32,
    tape_shaper: [Oversampler4; 2],
    tape_ls: Biquad,
    tape_hs: Biquad,
    xf_delay: [DelayLine; 2],
    xf_samples: f32,
    xf_lp: [Biquad; 2],
    xf_gain: f32,
    wid_pos: f32,
    wid_neg: f32,
    loud_ls: Biquad,
    loud_hs: Biquad,
    de_esser: Biquad,
    output_gain: f32,
    pan: f32,
}

impl EffectsBus {
    /// Build the relay for a sample rate.
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        // The plugin leaves ConvolverNode.normalize at its default (true), so
        // the browser pre-scales the impulse by its equal-power factor before
        // convolution. Without it the wet branch runs at the raw IR energy
        // (~+30 dB broadband, far higher at the IR's comb peaks).
        let mut impulse = reverb_impulse(sr);
        let reverb_scale = reverb_normalization_scale(&impulse, sr);
        for v in impulse.iter_mut() {
            *v *= reverb_scale;
        }
        let mut bus = Self {
            sample_rate: sr,
            params: EffectsParams::default(),
            clarity: Biquad::new(BiquadKind::HighShelf, 8000.0, 1.0, 0.0, sr),
            presence: Biquad::new(BiquadKind::Peaking, 4000.0, 1.0, 0.0, sr),
            bass_boost: Biquad::new(BiquadKind::Peaking, 60.0, 1.5, 0.0, sr),
            treble_boost: Biquad::new(BiquadKind::HighShelf, 6000.0, 1.0, 0.0, sr),
            vocal_enhance: Biquad::new(BiquadKind::Peaking, 3000.0, 1.2, 0.0, sr),
            warmth: Biquad::new(BiquadKind::Peaking, 250.0, 1.0, 0.0, sr),
            dynamic_bass: Biquad::new(BiquadKind::LowShelf, 100.0, 1.0, 0.0, sr),
            dynamic_in_gain: 1.0,
            dynamic_enhancer: Compressor::new(0.0, 0.0, 1.0, 0.01, 0.3, sr),
            ambiance: [DelayLine::new(0.15, sr), DelayLine::new(0.15, sr)],
            ambiance_samples: 0.035 * sr,
            ambiance_gain: 0.0,
            surround_delay: [DelayLine::new(0.1, sr), DelayLine::new(0.1, sr)],
            surround_samples: [0.025 * sr, 0.045 * sr],
            surround_hp: [
                Biquad::new_webaudio(BiquadKind::HighPass, 200.0, 1.0, 0.0, sr),
                Biquad::new_webaudio(BiquadKind::HighPass, 200.0, 1.0, 0.0, sr),
            ],
            surround_gain: 0.0,
            reverb_l: PartitionedConvolver::new(&impulse, REVERB_BLOCK),
            reverb_r: PartitionedConvolver::new(&impulse, REVERB_BLOCK),
            reverb_in_l: vec![0.0; REVERB_BLOCK],
            reverb_in_r: vec![0.0; REVERB_BLOCK],
            reverb_out_l: vec![0.0; REVERB_BLOCK],
            reverb_out_r: vec![0.0; REVERB_BLOCK],
            reverb_fill: 0,
            reverb_pos: 0,
            reverb_gain: 0.0,
            exciter_hp: Biquad::new_webaudio(BiquadKind::HighPass, 4000.0, 1.0, 0.0, sr),
            exciter_k: 0.0,
            exciter_mix: 0.0,
            exciter_shaper: [Oversampler4::new(), Oversampler4::new()],
            sub_lp: Biquad::new_webaudio(BiquadKind::LowPass, 120.0, 1.0, 0.0, sr),
            sub_k: 0.0,
            sub_mix: 0.0,
            sub_shaper: [Oversampler4::new(), Oversampler4::new()],
            tube_k: 0.0,
            tube_mix: 0.0,
            tube_shaper: [Oversampler4::new(), Oversampler4::new()],
            mb_low: Biquad::new_webaudio(BiquadKind::LowPass, 300.0, 0.7, 0.0, sr),
            mb_mid: Biquad::new(BiquadKind::BandPass, 1000.0, 0.5, 0.0, sr),
            mb_high: Biquad::new_webaudio(BiquadKind::HighPass, 3000.0, 0.7, 0.0, sr),
            mb_comps: [
                Compressor::new(-20.0, 30.0, 1.0, 0.01, 0.1, sr),
                Compressor::new(-20.0, 30.0, 1.0, 0.005, 0.05, sr),
                Compressor::new(-20.0, 30.0, 1.0, 0.001, 0.05, sr),
            ],
            mb_gain: 0.0,
            tape_k: 0.0,
            tape_mix: 0.0,
            tape_shaper: [Oversampler4::new(), Oversampler4::new()],
            tape_ls: Biquad::new(BiquadKind::LowShelf, 80.0, 1.0, 0.0, sr),
            tape_hs: Biquad::new(BiquadKind::HighShelf, 10_000.0, 1.0, 0.0, sr),
            xf_delay: [DelayLine::new(0.01, sr), DelayLine::new(0.01, sr)],
            xf_samples: 0.00025 * sr,
            xf_lp: [
                Biquad::new_webaudio(BiquadKind::LowPass, 2000.0, 0.7, 0.0, sr),
                Biquad::new_webaudio(BiquadKind::LowPass, 2000.0, 0.7, 0.0, sr),
            ],
            xf_gain: 0.0,
            wid_pos: 0.5,
            wid_neg: 0.5,
            loud_ls: Biquad::new(BiquadKind::LowShelf, 200.0, 1.0, 0.0, sr),
            loud_hs: Biquad::new(BiquadKind::HighShelf, 6000.0, 1.0, 0.0, sr),
            de_esser: Biquad::new(BiquadKind::Peaking, 6500.0, 2.0, 0.0, sr),
            output_gain: 1.0,
            pan: 0.0,
        };
        bus.set_params(&EffectsParams::default());
        bus
    }

    /// Apply all 23 slider values (no allocation unless the sample rate changed).
    pub fn set_params(&mut self, p: &EffectsParams) {
        self.params = *p;
        let sr = self.sample_rate;
        let v = |x: f32| {
            if x.is_finite() {
                x.clamp(0.0, 100.0) / 100.0
            } else {
                0.0
            }
        };
        self.clarity
            .set_params(BiquadKind::HighShelf, 8000.0, 1.0, v(p.clarity) * 12.0, sr);
        self.presence
            .set_params(BiquadKind::Peaking, 4000.0, 1.0, v(p.presence) * 10.0, sr);
        self.bass_boost
            .set_params(BiquadKind::Peaking, 60.0, 1.5, v(p.bass_boost) * 12.0, sr);
        self.treble_boost.set_params(
            BiquadKind::HighShelf,
            6000.0,
            1.0,
            v(p.treble_boost) * 10.0,
            sr,
        );
        self.vocal_enhance.set_params(
            BiquadKind::Peaking,
            3000.0,
            1.2,
            v(p.vocal_enhance) * 8.0,
            sr,
        );
        self.warmth
            .set_params(BiquadKind::Peaking, 250.0, 1.0, v(p.warmth) * 8.0, sr);
        self.dynamic_bass.set_params(
            BiquadKind::LowShelf,
            100.0,
            1.0,
            v(p.dynamic_bass) * 15.0,
            sr,
        );
        let (din, ratio, thr) = dynamic_enhance_params(p.dynamic_enhance);
        self.dynamic_in_gain = din;
        self.dynamic_enhancer
            .set_params(thr, 0.0, ratio, 0.01, 0.3, sr);
        self.ambiance_samples = 0.035 * sr;
        self.ambiance_gain = 0.8 * v(p.ambiance);
        self.surround_samples = [0.025 * sr, 0.045 * sr];
        self.surround_gain = 0.85 * v(p.surround);
        let reverb_gain = 0.5 * v(p.reverb);
        if reverb_gain <= 0.0 && self.reverb_gain > 0.0 {
            // Turning the reverb off drops its buffered wet block and convolver
            // history; keeping them frozen replayed stale audio when it came
            // back on later.
            self.clear_reverb();
        }
        self.reverb_gain = reverb_gain;
        self.exciter_k = 2.0 * v(p.harmonic_exciter);
        self.exciter_mix = 0.5 * v(p.harmonic_exciter);
        self.sub_k = v(p.sub_harmonic);
        self.sub_mix = 0.4 * v(p.sub_harmonic);
        self.tube_k = 4.0 * v(p.tube_saturation);
        self.tube_mix = 0.6 * v(p.tube_saturation);
        let (mb_thr, mb_ratio, mb_makeup) = multiband_params(p.multiband_comp);
        self.mb_gain = mb_makeup;
        self.mb_comps[0].set_params(mb_thr, 30.0, mb_ratio, 0.01, 0.1, sr);
        self.mb_comps[1].set_params(mb_thr, 30.0, mb_ratio, 0.005, 0.05, sr);
        self.mb_comps[2].set_params(mb_thr, 30.0, mb_ratio, 0.001, 0.05, sr);
        self.tape_k = 3.0 * v(p.tape_emulation);
        self.tape_mix = 0.5 * v(p.tape_emulation);
        self.tape_ls.set_params(
            BiquadKind::LowShelf,
            80.0,
            1.0,
            3.0 * v(p.tape_emulation),
            sr,
        );
        self.tape_hs.set_params(
            BiquadKind::HighShelf,
            10_000.0,
            1.0,
            -3.0 * v(p.tape_emulation),
            sr,
        );
        self.xf_samples = 0.00025 * sr;
        self.xf_gain = 0.35 * v(p.crossfeed);
        self.xf_lp[0].set_params_webaudio(BiquadKind::LowPass, 2000.0, 0.7, 0.0, sr);
        self.xf_lp[1].set_params_webaudio(BiquadKind::LowPass, 2000.0, 0.7, 0.0, sr);
        let (pos, neg) = widener_matrix(p.stereo_widener);
        self.wid_pos = pos;
        self.wid_neg = neg;
        self.loud_ls.set_params(
            BiquadKind::LowShelf,
            200.0,
            1.0,
            15.0 * v(p.loudness_compensation),
            sr,
        );
        self.loud_hs.set_params(
            BiquadKind::HighShelf,
            6000.0,
            1.0,
            10.0 * v(p.loudness_compensation),
            sr,
        );
        self.de_esser
            .set_params(BiquadKind::Peaking, 6500.0, 2.0, -12.0 * v(p.de_esser), sr);
        self.output_gain = (if p.output_gain.is_finite() {
            p.output_gain
        } else {
            50.0
        }) / 50.0;
        self.pan = ((if p.stereo_balance.is_finite() {
            p.stereo_balance
        } else {
            50.0
        }) - 50.0)
            / 50.0;
    }

    /// True when any slider differs from the plugin default: the relay segment
    /// (crossfeed .. output gain) is then engaged as a whole.
    pub fn active(&self) -> bool {
        !self.params.is_default()
    }

    /// Primary mapped coefficient per slider, for UI display and parity tests.
    pub fn mapped(&self, key: &str) -> Option<f32> {
        Some(match key {
            "bassBoost" => self.bass_boost.gain_db(),
            "dynamicBass" => self.dynamic_bass.gain_db(),
            "warmth" => self.warmth.gain_db(),
            "vocalEnhance" => self.vocal_enhance.gain_db(),
            "presence" => self.presence.gain_db(),
            "clarity" => self.clarity.gain_db(),
            "trebleBoost" => self.treble_boost.gain_db(),
            "dynamicEnhance" => self.dynamic_in_gain,
            "ambiance" => self.ambiance_gain,
            "surround" => self.surround_gain,
            "reverb" => self.reverb_gain,
            "outputGain" => self.output_gain,
            "stereoBalance" => self.pan,
            "loudnessCompensation" => self.loud_ls.gain_db(),
            "harmonicExciter" => self.exciter_k,
            "crossfeed" => self.xf_gain,
            "subHarmonic" => self.sub_k,
            "tubeSaturation" => self.tube_k,
            "multibandComp" => self.mb_comps[0].threshold_db(),
            "deEsser" => self.de_esser.gain_db(),
            "stereoWidener" => self.wid_pos,
            "tapeEmulation" => self.tape_k,
            "loudnessMaximizer" => loudness_maximizer_params(self.params.loudness_maximizer).2,
            _ => return None,
        })
    }

    /// Sample rate of the current graph.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// Ambiance delay in samples.
    pub fn ambiance_delay_samples(&self) -> f32 {
        self.ambiance_samples
    }

    /// Surround delays in samples (left, right branch).
    pub fn surround_delay_samples(&self) -> [f32; 2] {
        self.surround_samples
    }

    /// Crossfeed delay in samples.
    pub fn crossfeed_delay_samples(&self) -> f32 {
        self.xf_samples
    }

    /// Output gain (linear).
    pub fn output_gain(&self) -> f32 {
        self.output_gain
    }

    /// Stereo balance pan in -1..1.
    pub fn pan(&self) -> f32 {
        self.pan
    }

    /// Widener matrix (positive, negative).
    pub fn widener(&self) -> (f32, f32) {
        (self.wid_pos, self.wid_neg)
    }

    /// Current parameter snapshot.
    pub fn params(&self) -> EffectsParams {
        self.params
    }

    /// Process one stereo frame.
    pub fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let mut l = if l.is_finite() { l } else { 0.0 };
        let mut r = if r.is_finite() { r } else { 0.0 };
        if !self.clarity.is_identity() {
            l = self.clarity.process(0, l);
            r = self.clarity.process(1, r);
        }
        if !self.presence.is_identity() {
            l = self.presence.process(0, l);
            r = self.presence.process(1, r);
        }
        if !self.bass_boost.is_identity() {
            l = self.bass_boost.process(0, l);
            r = self.bass_boost.process(1, r);
        }
        if !self.treble_boost.is_identity() {
            l = self.treble_boost.process(0, l);
            r = self.treble_boost.process(1, r);
        }
        if !self.vocal_enhance.is_identity() {
            l = self.vocal_enhance.process(0, l);
            r = self.vocal_enhance.process(1, r);
        }
        if !self.warmth.is_identity() {
            l = self.warmth.process(0, l);
            r = self.warmth.process(1, r);
        }
        if !self.dynamic_bass.is_identity() {
            l = self.dynamic_bass.process(0, l);
            r = self.dynamic_bass.process(1, r);
        }
        let dry = self
            .dynamic_enhancer
            .process_stereo(l * self.dynamic_in_gain, r * self.dynamic_in_gain);
        let (mut mix_l, mut mix_r) = dry;

        self.ambiance[0].push(dry.0);
        self.ambiance[1].push(dry.1);
        if self.ambiance_gain > 0.0 {
            mix_l += self.ambiance[0].read(self.ambiance_samples) * self.ambiance_gain;
            mix_r += self.ambiance[1].read(self.ambiance_samples) * self.ambiance_gain;
        }
        // Two delay branches: left gets 25 ms, right gets 45 ms (spec §5).
        // Feeding both channels into both branches summed two echoes into each
        // output and destroyed the inter-channel delay difference.
        self.surround_delay[0].push(dry.0);
        self.surround_delay[1].push(dry.1);
        if self.surround_gain > 0.0 {
            let sl = self.surround_delay[0].read(self.surround_samples[0]);
            let sr = self.surround_delay[1].read(self.surround_samples[1]);
            let hl = self.surround_hp[0].process(0, sl);
            let hr = self.surround_hp[1].process(1, sr);
            mix_l += hl * self.surround_gain;
            mix_r += hr * self.surround_gain;
        }
        if self.exciter_mix > 0.0 {
            let hl = self.exciter_hp.process(0, dry.0);
            let hr = self.exciter_hp.process(1, dry.1);
            let k = self.exciter_k;
            let el = self.exciter_shaper[0].process(hl, |x| exciter_shape(k, x));
            let er = self.exciter_shaper[1].process(hr, |x| exciter_shape(k, x));
            mix_l += el * self.exciter_mix;
            mix_r += er * self.exciter_mix;
        }
        if self.sub_mix > 0.0 {
            let k = self.sub_k;
            let sl = self.sub_shaper[0].process(dry.0, |x| sub_harmonic_shape(k, x));
            let sr = self.sub_shaper[1].process(dry.1, |x| sub_harmonic_shape(k, x));
            let fl = self.sub_lp.process(0, sl);
            let fr = self.sub_lp.process(1, sr);
            mix_l += fl * self.sub_mix;
            mix_r += fr * self.sub_mix;
        }
        if self.tube_mix > 0.0 {
            let k = self.tube_k;
            let tl = self.tube_shaper[0].process(dry.0, |x| tube_shape(k, x));
            let tr = self.tube_shaper[1].process(dry.1, |x| tube_shape(k, x));
            mix_l += tl * self.tube_mix;
            mix_r += tr * self.tube_mix;
        }
        if self.mb_gain > 0.0 {
            let low = (self.mb_low.process(0, dry.0), self.mb_low.process(1, dry.1));
            let mid = (self.mb_mid.process(0, dry.0), self.mb_mid.process(1, dry.1));
            let high = (
                self.mb_high.process(0, dry.0),
                self.mb_high.process(1, dry.1),
            );
            let (a_l, a_r) = self.mb_comps[0].process_stereo(low.0, low.1);
            let (b_l, b_r) = self.mb_comps[1].process_stereo(mid.0, mid.1);
            let (c_l, c_r) = self.mb_comps[2].process_stereo(high.0, high.1);
            mix_l += (a_l + b_l + c_l) * self.mb_gain;
            mix_r += (a_r + b_r + c_r) * self.mb_gain;
        }
        if self.tape_mix > 0.0 {
            let k = self.tape_k;
            let tl = self.tape_shaper[0].process(dry.0, |x| tape_shape(k, x));
            let tr = self.tape_shaper[1].process(dry.1, |x| tape_shape(k, x));
            let sl = self.tape_ls.process(0, tl);
            let sr = self.tape_ls.process(1, tr);
            let hl = self.tape_hs.process(0, sl);
            let hr = self.tape_hs.process(1, sr);
            mix_l += hl * self.tape_mix;
            mix_r += hr * self.tape_mix;
        }
        let wet = self.reverb_frame(mix_l, mix_r);

        self.xf_delay[0].push(mix_l);
        self.xf_delay[1].push(mix_r);
        let delayed_l = self.xf_delay[0].read(self.xf_samples);
        let delayed_r = self.xf_delay[1].read(self.xf_samples);
        let from_l = self.xf_lp[0].process(0, delayed_l);
        let from_r = self.xf_lp[1].process(0, delayed_r);
        let cross_l = mix_l + from_r * self.xf_gain;
        let cross_r = mix_r + from_l * self.xf_gain;

        let wide_l = self.wid_pos * cross_l + self.wid_neg * cross_r;
        let wide_r = self.wid_neg * cross_l + self.wid_pos * cross_r;

        let loud_l = self.loud_hs.process(0, self.loud_ls.process(0, wide_l));
        let loud_r = self.loud_hs.process(1, self.loud_ls.process(1, wide_r));
        let out_l = self.de_esser.process(0, loud_l);
        let out_r = self.de_esser.process(1, loud_r);

        let gain = self.output_gain;
        ((out_l + wet.0) * gain, (out_r + wet.1) * gain)
    }

    /// Block-aligned reverb send with a fixed 1024-frame wet delay.
    fn reverb_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.reverb_gain <= 0.0 {
            return (0.0, 0.0);
        }
        let wet = (
            self.reverb_out_l[self.reverb_pos],
            self.reverb_out_r[self.reverb_pos],
        );
        self.reverb_in_l[self.reverb_fill] = if l.is_finite() { l } else { 0.0 };
        self.reverb_in_r[self.reverb_fill] = if r.is_finite() { r } else { 0.0 };
        self.reverb_fill += 1;
        self.reverb_out_pos_step();
        if self.reverb_fill == REVERB_BLOCK {
            self.reverb_l
                .process(&self.reverb_in_l, &mut self.reverb_out_l);
            self.reverb_r
                .process(&self.reverb_in_r, &mut self.reverb_out_r);
            self.reverb_fill = 0;
            self.reverb_pos = 0;
        }
        (wet.0 * self.reverb_gain, wet.1 * self.reverb_gain)
    }

    fn reverb_out_pos_step(&mut self) {
        self.reverb_pos += 1;
        if self.reverb_pos >= REVERB_BLOCK {
            self.reverb_pos = 0;
        }
    }

    /// Process interleaved stereo in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let mut i = 0;
        while i + 1 < buf.len() {
            let (l, r) = self.process_frame(buf[i], buf[i + 1]);
            buf[i] = l;
            buf[i + 1] = r;
            i += 2;
        }
    }

    /// Clear every filter, delay and convolution state.
    pub fn reset(&mut self) {
        for f in [
            &mut self.clarity,
            &mut self.presence,
            &mut self.bass_boost,
            &mut self.treble_boost,
            &mut self.vocal_enhance,
            &mut self.warmth,
            &mut self.dynamic_bass,
            &mut self.exciter_hp,
            &mut self.sub_lp,
            &mut self.tape_ls,
            &mut self.tape_hs,
            &mut self.loud_ls,
            &mut self.loud_hs,
            &mut self.de_esser,
            &mut self.mb_low,
            &mut self.mb_mid,
            &mut self.mb_high,
        ] {
            f.reset();
        }
        for f in self.surround_hp.iter_mut().chain(self.xf_lp.iter_mut()) {
            f.reset();
        }
        for d in self.ambiance.iter_mut() {
            d.reset();
        }
        for d in self.surround_delay.iter_mut() {
            d.reset();
        }
        for d in self.xf_delay.iter_mut() {
            d.reset();
        }
        for c in self.mb_comps.iter_mut() {
            c.reset();
        }
        self.dynamic_enhancer.reset();
        for s in self.exciter_shaper.iter_mut() {
            s.reset();
        }
        for s in self.sub_shaper.iter_mut() {
            s.reset();
        }
        for s in self.tube_shaper.iter_mut() {
            s.reset();
        }
        for s in self.tape_shaper.iter_mut() {
            s.reset();
        }
        self.clear_reverb();
    }

    /// Drop the reverb's convolver history and buffered dry/wet blocks.
    fn clear_reverb(&mut self) {
        self.reverb_l.reset();
        self.reverb_r.reset();
        self.reverb_fill = 0;
        self.reverb_pos = 0;
        self.reverb_in_l.fill(0.0);
        self.reverb_in_r.fill(0.0);
        self.reverb_out_l.fill(0.0);
        self.reverb_out_r.fill(0.0);
    }

    /// Rebuild sample-rate dependent state (cold path; allocates).
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        if (sr - self.sample_rate).abs() < 0.5 {
            return;
        }
        let params = self.params;
        *self = Self::new(sr);
        self.set_params(&params);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus_with(key: &str, value: f32) -> EffectsBus {
        let mut p = EffectsParams::default();
        assert!(p.set(key, value));
        let mut bus = EffectsBus::new(48_000.0);
        bus.set_params(&p);
        bus
    }

    #[test]
    fn defaults_are_inactive_and_engage_as_a_relay() {
        let mut bus = EffectsBus::new(48_000.0);
        assert!(!bus.active());
        assert!((bus.output_gain() - 1.0).abs() < 1e-9);
        assert!(bus.pan().abs() < 1e-9);
        for key in EFFECT_KEYS {
            let default_value = EffectsParams::default().get(key).unwrap_or(0.0);
            let probe = if (default_value - 50.0).abs() < 1e-6 {
                0.0
            } else {
                1.0
            };
            let mut p = EffectsParams::default();
            assert!(p.set(key, probe));
            bus.set_params(&p);
            assert!(bus.active(), "key {key} should engage the relay");
        }
    }

    #[test]
    fn every_effect_maps_at_half_and_full_scale() {
        for key in EFFECT_KEYS {
            for value in [50.0_f32, 100.0_f32] {
                let bus = bus_with(key, value);
                let got = bus.mapped(key).unwrap_or(f32::NAN);
                let v = value / 100.0;
                let want = match key {
                    "bassBoost" => 12.0 * v,
                    "dynamicBass" => 15.0 * v,
                    "warmth" => 8.0 * v,
                    "vocalEnhance" => 8.0 * v,
                    "presence" => 10.0 * v,
                    "clarity" => 12.0 * v,
                    "trebleBoost" => 10.0 * v,
                    "dynamicEnhance" => 1.0 + 0.5 * v,
                    "ambiance" => 0.8 * v,
                    "surround" => 0.85 * v,
                    "reverb" => 0.5 * v,
                    "outputGain" => value / 50.0,
                    "stereoBalance" => (value - 50.0) / 50.0,
                    "loudnessCompensation" => 15.0 * v,
                    "harmonicExciter" => 2.0 * v,
                    "crossfeed" => 0.35 * v,
                    "subHarmonic" => v,
                    "tubeSaturation" => 4.0 * v,
                    "multibandComp" => -20.0 + 10.0 * v,
                    "deEsser" => -12.0 * v,
                    "stereoWidener" => (1.0 + 1.0 + 0.5 * v) / 2.0,
                    "tapeEmulation" => 3.0 * v,
                    "loudnessMaximizer" => 10.0_f32.powf(v * 6.0 / 20.0),
                    _ => f32::NAN,
                };
                assert!(
                    (got - want).abs() < 1e-4,
                    "{key} at {value}: mapped {got}, want {want}"
                );
            }
        }
    }

    #[test]
    fn dynamic_enhance_compressor_params_match_plugin() {
        let (input, ratio, thr) = dynamic_enhance_params(0.0);
        assert!((input - 1.0).abs() < 1e-6);
        assert!((ratio - 1.0).abs() < 1e-6);
        assert!(thr.abs() < 1e-6);
        let (input, ratio, thr) = dynamic_enhance_params(100.0);
        assert!((input - 1.5).abs() < 1e-6);
        assert!((ratio - 12.0).abs() < 1e-6);
        assert!(thr.abs() < 1e-6);
        let (_, ratio, thr) = dynamic_enhance_params(50.0);
        assert!((ratio - 6.5).abs() < 1e-6);
        assert!((thr + 10.0).abs() < 1e-6);
        let bus = bus_with("dynamicEnhance", 100.0);
        assert!((bus.dynamic_enhancer.ratio() - 12.0).abs() < 1e-6);
    }

    #[test]
    fn multiband_mapping_and_linear_makeup() {
        let (thr, ratio, makeup) = multiband_params(0.0);
        assert!((thr + 20.0).abs() < 1e-6);
        assert!((ratio - 1.0).abs() < 1e-6);
        assert!(makeup.abs() < 1e-6);
        let (thr, ratio, makeup) = multiband_params(100.0);
        assert!((thr + 10.0).abs() < 1e-6);
        assert!((ratio - 5.0).abs() < 1e-6);
        assert!((makeup - 0.5).abs() < 1e-9);
        let (_, ratio, makeup) = multiband_params(50.0);
        assert!((ratio - 3.0).abs() < 1e-6);
        assert!((makeup - 0.25).abs() < 1e-9);
    }

    #[test]
    fn output_gain_and_balance_follow_the_sliders() {
        assert!((bus_with("outputGain", 100.0).output_gain() - 2.0).abs() < 1e-6);
        assert!((bus_with("outputGain", 25.0).output_gain() - 0.5).abs() < 1e-6);
        assert!((bus_with("stereoBalance", 100.0).pan() - 1.0).abs() < 1e-6);
        assert!((bus_with("stereoBalance", 0.0).pan() + 1.0).abs() < 1e-6);
    }

    #[test]
    fn widener_matrix_matches_set_effect() {
        // w = 1 + 0.5v, pos = (1 + w)/2, neg = (1 - w)/2.
        let (pos, neg) = widener_matrix(50.0);
        assert!((pos - 1.125).abs() < 1e-6);
        assert!((neg + 0.125).abs() < 1e-6);
        let (pos, neg) = widener_matrix(100.0);
        assert!((pos - 1.25).abs() < 1e-6);
        assert!((neg + 0.25).abs() < 1e-6);
        let (pos, neg) = widener_matrix(0.0);
        assert!((pos - 1.0).abs() < 1e-6 && neg.abs() < 1e-6);
    }

    #[test]
    fn shaper_transfers_hit_their_formulas() {
        for x in [-1.0_f32, -0.5, 0.0, 0.25, 0.9] {
            assert!((exciter_shape(0.0, x) - x).abs() < 1e-7);
            let k = 1.2;
            let want = (1.0 + k) * x - k * x * x * x;
            assert!((exciter_shape(k, x) - want).abs() < 1e-6);
            let k = 0.4;
            let sign = if x < 0.0 { -1.0_f32 } else { 1.0 };
            let want = sign * (x.abs() * (1.0 - k) + x * x * k);
            assert!((sub_harmonic_shape(k, x) - want).abs() < 1e-6);
            let k = 0.8;
            let drive = 1.0 + k;
            let want = drive * (x * drive).tanh() / drive.tanh();
            assert!((tube_shape(k, x) - want).abs() < 1e-6);
            let k = 0.5;
            let want = x + 0.15 * k * ((PI * x).sin() - x);
            assert!((tape_shape(k, x) - want).abs() < 1e-6);
        }
        assert!((exciter_shape(2.0, 2.0) - (3.0 * 1.0 - 2.0)).abs() < 1e-6);
    }

    #[test]
    fn delay_times_match_plugin_seconds() {
        let bus = bus_with("ambiance", 100.0);
        assert!((bus.ambiance_delay_samples() - 0.035 * 48_000.0).abs() < 1e-3);
        assert!((bus.surround_delay_samples()[0] - 0.025 * 48_000.0).abs() < 1e-3);
        assert!((bus.surround_delay_samples()[1] - 0.045 * 48_000.0).abs() < 1e-3);
        assert!((bus.crossfeed_delay_samples() - 0.00025 * 48_000.0).abs() < 1e-3);
    }

    #[test]
    fn reverb_impulse_follows_seed_and_decay_formula() {
        let ir = reverb_impulse(48_000.0);
        assert_eq!(ir.len(), 96_000);
        for i in [0, 1, 31, 32, 40, 1000, 95_999] {
            let want = (REVERB_SEED_VALUES[i % 32] * 2.0 - 1.0)
                * (-3.0 * i as f32 / ir.len() as f32).exp();
            assert!((ir[i] - want).abs() < 1e-6, "tap {i}: {} vs {want}", ir[i]);
        }
        assert!(ir.last().unwrap().abs() < 0.1);
    }

    #[test]
    fn reverb_normalization_matches_convolver_node() {
        let sr = 48_000.0_f32;
        let raw = reverb_impulse(sr);
        let energy = raw
            .iter()
            .map(|v| f64::from(*v) * f64::from(*v))
            .sum::<f64>();
        let rms = (energy / raw.len() as f64).sqrt() as f32;
        // Chromium: 10^(-58/20) / rms * 44100/sampleRate.
        let want = 10.0_f32.powf(-58.0 * 0.05) / rms * (44_100.0 / 48_000.0);
        let got = reverb_normalization_scale(&raw, sr);
        assert!((got - want).abs() < 1e-6, "scale {got} vs {want}");

        // The wet branch is convolver -> gain 0.5 * v/100. At slider 100 the
        // normalised tail carries about -15 dB of the dry signal.
        let wet = 0.5 * got * energy.sqrt() as f32;
        assert!((0.15..=0.20).contains(&wet), "wet gain {wet}");

        // A silent IR must clamp to kMinPower instead of dividing by zero.
        let silent = [0.0_f32; 32];
        let floor = reverb_normalization_scale(&silent, sr);
        let want = 10.0_f32.powf(-58.0 * 0.05) / 0.000_125 * (44_100.0 / 48_000.0);
        assert!((floor - want).abs() < 0.01, "floor {floor} vs {want}");
    }

    #[test]
    fn reverb_wet_does_not_swamp_the_dry_mix() {
        // The plugin leaves ConvolverNode.normalize at its default (true). Drop
        // the equal-power scale and the raw 2 s IR makes the wet branch ~31x
        // the dry level in broadband power (and far more on its 1.5 kHz comb
        // peaks), which the master limiter renders as the reported screech.
        let frames = 96_000; // long enough for the whole IR to enter
        let mut src = vec![0.0_f32; frames * 2];
        let mut state = 0x1234_5678_u32;
        for v in src.iter_mut() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v = ((state >> 8) as f32 / 8_388_608.0 - 1.0) * 0.1;
        }

        let mut dry = EffectsBus::new(48_000.0);
        dry.set_params(&EffectsParams::default());
        let mut dry_buf = src.clone();
        dry.process(&mut dry_buf);

        let mut wet = bus_with("reverb", 100.0);
        let mut wet_buf = src;
        wet.process(&mut wet_buf);

        // Only the reverb branch differs, so subtracting the dry output leaves
        // the wet return on its own (the fixed 1024-frame delay cancels).
        let wet_only: Vec<f32> = wet_buf
            .iter()
            .zip(dry_buf.iter())
            .map(|(w, d)| w - d)
            .collect();
        let rms = |b: &[f32]| {
            (b.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / b.len() as f64).sqrt()
        };
        let ratio = rms(&wet_only) / rms(&dry_buf);
        assert!(
            (0.15..=0.21).contains(&ratio),
            "normalised reverb 100 should return about 0.18x the dry level, got {ratio}"
        );
    }

    #[test]
    fn turning_reverb_off_clears_its_buffered_tail() {
        let mut bus = EffectsBus::new(48_000.0);
        let mut params = EffectsParams {
            reverb: 80.0,
            ..Default::default()
        };
        bus.set_params(&params);
        // Fill the convolver history and the 1024-frame priming buffers.
        for _ in 0..3_000 {
            let _ = bus.process_frame(0.7, -0.7);
        }
        params.reverb = 0.0;
        bus.set_params(&params);
        for _ in 0..128 {
            let _ = bus.process_frame(0.0, 0.0);
        }
        params.reverb = 80.0;
        bus.set_params(&params);
        for frame in 0..1024 {
            let (l, r) = bus.process_frame(0.0, 0.0);
            assert!(
                l.abs() < 1e-6 && r.abs() < 1e-6,
                "re-enabling reverb replayed stale audio at frame {frame}: {l}, {r}"
            );
        }
    }

    #[test]
    fn surround_delays_left_and_right_by_their_own_times() {
        let mut bus = EffectsBus::new(48_000.0);
        let params = EffectsParams {
            surround: 100.0,
            ..Default::default()
        };
        bus.set_params(&params);
        let sr = 48_000.0_f32;
        let left_at = (0.025 * sr) as usize;
        let right_at = (0.045 * sr) as usize;
        let mut left = vec![0.0_f32; right_at + 512];
        let mut right = left.clone();
        for frame in 0..left.len() {
            let impulse = if frame == 0 { 1.0 } else { 0.0 };
            let (l, r) = bus.process_frame(impulse, impulse);
            left[frame] = l;
            right[frame] = r;
        }
        let energy = |buf: &[f32], center: usize| -> f32 {
            let lo = center.saturating_sub(160);
            let hi = (center + 160).min(buf.len());
            buf[lo..hi].iter().map(|v| v * v).sum()
        };
        assert!(
            energy(&left, left_at) > 0.05,
            "left must keep its 25 ms surround echo"
        );
        assert!(
            energy(&right, right_at) > 0.05,
            "right must keep its 45 ms surround echo"
        );
        assert!(
            energy(&left, right_at) < 1e-6,
            "left must not receive the right delay branch"
        );
        assert!(
            energy(&right, left_at) < 1e-6,
            "right must not receive the left delay branch"
        );
    }

    #[test]
    fn non_finite_slider_mappings_do_not_poison_the_bus() {
        let mut bus = EffectsBus::new(48_000.0);
        let params = EffectsParams {
            dynamic_enhance: f32::NAN,
            multiband_comp: f32::NAN,
            loudness_maximizer: f32::NAN,
            stereo_widener: f32::NAN,
            output_gain: 50.0,
            stereo_balance: 50.0,
            ..Default::default()
        };
        bus.set_params(&params);
        assert!(bus.dynamic_in_gain.is_finite());
        let (l, r) = bus.process_frame(0.25, -0.25);
        assert!(l.is_finite() && r.is_finite(), "{l}, {r}");
    }

    #[test]
    fn series_filters_reach_their_target_gain() {
        // Shelves reach half their gain at the corner (RBJ sqrt(A)); measure
        // them in the shelf plateau instead.
        let cases = [
            ("clarity", 20_000.0, 12.0),
            ("presence", 4000.0, 10.0),
            ("bassBoost", 60.0, 12.0),
            ("trebleBoost", 20_000.0, 10.0),
            ("vocalEnhance", 3000.0, 8.0),
            ("warmth", 250.0, 8.0),
            ("dynamicBass", 20.0, 15.0),
        ];
        for (key, freq, gain) in cases {
            let bus = bus_with(key, 100.0);
            let filter = match key {
                "clarity" => &bus.clarity,
                "presence" => &bus.presence,
                "bassBoost" => &bus.bass_boost,
                "trebleBoost" => &bus.treble_boost,
                "vocalEnhance" => &bus.vocal_enhance,
                "warmth" => &bus.warmth,
                _ => &bus.dynamic_bass,
            };
            let measured = filter.magnitude_db_at(freq, 48_000.0);
            let tol = if gain > 10.0 { 1.2 } else { 0.6 };
            assert!(
                (measured - gain).abs() < tol,
                "{key}: magnitude at {freq} Hz = {measured} dB, want {gain}"
            );
        }
    }

    #[test]
    fn bus_processes_stereo_without_nan_and_respects_output_gain() {
        let mut bus = bus_with("outputGain", 100.0);
        let mut buf = [0.0_f32; 512];
        for (i, v) in buf.iter_mut().enumerate() {
            *v = if i % 2 == 0 { 0.25 } else { -0.25 };
        }
        bus.process(&mut buf);
        for v in buf {
            assert!(v.is_finite());
        }
        let mut dc = EffectsBus::new(48_000.0);
        dc.set_params(&EffectsParams::default());
        let (l, r) = dc.process_frame(0.5, -0.5);
        assert!((l - 0.5).abs() < 1e-5 && (r + 0.5).abs() < 1e-5);
    }
}
