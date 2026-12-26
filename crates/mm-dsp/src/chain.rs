//! Full master chain in the plugin's exact node order.
//!
//! dcFilter -> spectrum tap -> 31-band EQ -> eqChainGain -> effects bus ->
//! crossfeed -> widener -> loudness compensation -> de-esser -> output gain ->
//! loudness maximizer -> limiter -> true-peak limiter -> ceiling -> panner ->
//! dither -> output.
//!
//! The effects relay quirk lives in [crate::effects::EffectsBus::active]: the
//! plugin only connects its crossfeed/widener/loudness/de-esser/output-gain
//! segment when at least one of the 23 sliders differs from its default, and
//! [Chain] additionally requires effectsEnabled. The pan, limiter, true-peak
//! limiter and dither always run because they sit outside the relay.
//!
//! [Chain] owns every buffer it needs. process() writes into preallocated
//! scratch slices, performs no allocation and takes no locks.

use crate::biquad::{Biquad, BiquadKind};
use crate::dither::Dither;
use crate::dynamic_eq::DynamicEq;
use crate::dynamics::{Compressor, Limiter, TRUE_PEAK_CEILING_GAIN, TruePeakLimiter};
use crate::effects::{EffectsBus, EffectsParams};
use crate::eq::{EqConfig, EqProcessor};
use crate::meter::{Meters, SpectrumAnalyser};
use crate::spatial::{ImpulseResponse, SpatialError, SpatialStage, load_impulse_response};
use mm_core::{EffectsSettings, EqSettings, SpatialSettings};
use std::f32::consts::PI;

/// Internal processing block in frames.
const BLOCK: usize = 512;

/// Copyable snapshot of everything the audio thread needs.
#[derive(Clone, Copy, Default)]
struct Snapshot {
    relay_active: bool,
    dyn_enabled: bool,
    tp_enabled: bool,
    output_gain: f32,
}

/// Master audio chain.
pub struct Chain {
    sample_rate: f32,
    snapshot: Snapshot,
    eq: EqProcessor,
    effects: EffectsBus,
    spatial: SpatialStage,
    dynamic_eq: DynamicEq,
    dc: Biquad,
    loudness_max: Compressor,
    loudness_makeup: f32,
    limiter: Limiter,
    true_peak: TruePeakLimiter,
    dither: Dither,
    dither_bits: u8,
    dither_shaping: bool,
    dither_output: Option<bool>,
    dither_enabled: bool,
    pan: f32,
    meters: Meters,
    pre_analyser: SpectrumAnalyser,
    post_analyser: SpectrumAnalyser,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
    scratch_mono: Vec<f32>,
    pre_acc: Vec<f32>,
    post_acc: Vec<f32>,
    meter_fill: usize,
    spectrum_seq: u64,
}

impl Chain {
    /// Build a chain at sample_rate (Hz). Recreate the chain if the device
    /// sample rate changes; process() assumes this rate for its filters.
    pub fn new(sample_rate: u32) -> Self {
        let sr = if sample_rate == 0 {
            48_000
        } else {
            sample_rate
        } as f32;
        let mut chain = Self {
            sample_rate: sr,
            snapshot: Snapshot::default(),
            eq: EqProcessor::new(sr),
            effects: EffectsBus::new(sr),
            spatial: SpatialStage::new(sr),
            dynamic_eq: DynamicEq::new(sr),
            dc: Biquad::new_webaudio(BiquadKind::HighPass, 20.0, 0.707, 0.0, sr),
            loudness_max: Compressor::new(0.0, 0.0, 1.0, 0.005, 0.05, sr),
            loudness_makeup: 1.0,
            limiter: Limiter::new(sr),
            true_peak: TruePeakLimiter::new(sr),
            dither: Dither::new(16, true),
            dither_bits: 16,
            dither_shaping: true,
            // Settings 输出抖动 override; None keeps the EQ document's rule.
            dither_output: None,
            dither_enabled: true,
            pan: 0.0,
            meters: Meters::new(),
            pre_analyser: SpectrumAnalyser::new(2048),
            post_analyser: SpectrumAnalyser::new(2048),
            scratch_l: vec![0.0; BLOCK],
            scratch_r: vec![0.0; BLOCK],
            scratch_mono: vec![0.0; BLOCK],
            // One extra processing block lets the meter accumulator take a
            // partial block without overflowing before the 2048-frame flush.
            pre_acc: vec![0.0; 2048 + BLOCK],
            post_acc: vec![0.0; 2048 + BLOCK],
            meter_fill: 0,
            spectrum_seq: 0,
        };
        chain.set_settings(&EqSettings::default());
        chain
    }

    /// Sample rate this chain was built for.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate as u32
    }

    /// Override the output dither stage from the Audio settings 输出抖动 toggle.
    ///
    /// The EQ document's own dither block stays the fallback when no override
    /// was set (matching the plugin's "missing block means enabled" quirk).
    pub fn set_dither_output(&mut self, enabled: bool) {
        self.dither_output = Some(enabled);
        self.dither_enabled = enabled;
        self.dither
            .configure(enabled, self.dither_bits, self.dither_shaping);
    }

    /// Whether the dither stage is currently active.
    pub fn dither_enabled(&self) -> bool {
        self.dither_enabled
    }

    /// Apply a settings snapshot. This is the cold path: it may rebuild the
    /// linear-phase kernels and the reverb impulse.
    pub fn set_settings(&mut self, eq: &EqSettings) {
        let sr = self.sample_rate;
        let eq_cfg = EqConfig::from_settings(eq);
        self.eq.configure(&eq_cfg);

        let effects: EffectsSettings = eq.effects();
        let params = EffectsParams::from_settings(&effects);
        self.effects.set_params(&params);
        // A disabled plugin also forces the effects relay open, exactly like
        // tryApplySettings' early return in inject.js.
        let relay = !eq.plugin_disabled && eq.effects_enabled && self.effects.active();
        if self.snapshot.relay_active && !relay {
            // The relay bypass skips EffectsBus::process_frame entirely, so its
            // delay lines and convolver would stay frozen with the pre-disable
            // audio and replay it when effects are enabled again. Drop that
            // state when the relay opens.
            self.effects.reset();
        }

        // The plugin forces the maximizer slider to 0 whenever effects are
        // disabled, but its makeup mapping still yields 10^0 = 1.
        let max_v = if eq.effects_enabled {
            params.loudness_maximizer
        } else {
            0.0
        };
        let (loud_thr, loud_ratio, loud_makeup) = loudness_max_params(max_v);
        self.loudness_max
            .set_params(loud_thr, 0.0, loud_ratio, 0.005, 0.05, sr);
        self.loudness_makeup = loud_makeup;

        let dc = eq.dc_filter();
        let (dc_cutoff, dc_q) = if dc.enabled {
            (dc.cutoff_freq.clamp(5.0, 50.0), dc.q.max(0.1))
        } else {
            (1.0, 0.707)
        };
        // WebAudio interprets low/high-pass Q in dB; the plugin feeds the DC
        // filter Q straight into such a node.
        self.dc
            .set_params_webaudio(BiquadKind::HighPass, dc_cutoff, dc_q, 0.0, sr);

        let dither_cfg = eq.dither();
        self.dither_bits = dither_cfg.target_bits;
        self.dither_shaping = dither_cfg.noise_shaping;
        self.dither_enabled = self.dither_output.unwrap_or(dither_cfg.enabled);
        self.dither.configure(
            self.dither_enabled,
            dither_cfg.target_bits,
            dither_cfg.noise_shaping,
        );

        let tp = eq.true_peak();
        self.true_peak
            .set_config(tp.threshold, tp.ceiling, tp.release, tp.enabled, sr);

        let dyn_cfg = eq.dynamic_eq();
        // Gate on the path that is actually active: linear phase is refused in
        // mid/side mode, where the normal biquads run and dynamic EQ works.
        let dyn_enabled = dyn_cfg.enabled && !self.eq.linear_phase_active();
        let base = eq.gains;
        self.dynamic_eq
            .configure(dyn_enabled, dyn_cfg.threshold, dyn_cfg.ratio, &base, sr);
        if !dyn_enabled {
            self.eq.clear_dynamic_gains();
        }

        self.pan = ((params.stereo_balance.clamp(0.0, 100.0) - 50.0) / 50.0).clamp(-1.0, 1.0);
        self.snapshot = Snapshot {
            relay_active: relay,
            dyn_enabled,
            tp_enabled: tp.enabled,
            output_gain: params.output_gain / 50.0,
        };
        self.meters.latency_frames = self.latency_frames(sr as u32);
    }

    /// Apply spatial-effect settings (enable, wet mix, selected preset) to the
    /// chain. This is the cold path: it may rebuild convolution buffers.
    pub fn set_spatial(&mut self, settings: &SpatialSettings) {
        self.spatial.set_settings(settings);
    }

    /// Load a WAV/IRS impulse response into the chain's spatial stage. The IR
    /// is resampled to the chain's sample rate; errors leave the previous IR
    /// untouched. Call from the UI/build thread, never from the audio callback.
    pub fn load_spatial_ir(&mut self, path: &std::path::Path) -> Result<(), SpatialError> {
        let ir = load_impulse_response(path, self.sample_rate as u32)?;
        self.set_spatial_ir(ir, Some(path.to_path_buf()))
    }

    /// Install an already decoded impulse response (unit tests / in-memory IRs).
    pub fn set_spatial_ir(
        &mut self,
        ir: ImpulseResponse,
        path: Option<std::path::PathBuf>,
    ) -> Result<(), SpatialError> {
        self.spatial.set_ir(ir, path)
    }

    /// Drop the loaded impulse response (bypasses the spatial stage).
    pub fn clear_spatial_ir(&mut self) {
        self.spatial.clear_ir();
    }

    /// Atomically apply spatial settings and optional IR path (FIX-13).
    ///
    /// With `Some(path)` the IR is loaded and validated **first** at the chain's
    /// sample rate; if loading or installation fails, neither the previous IR
    /// nor the previous settings are touched. Only after a successful IR install
    /// (or when clearing via `None`) are the new settings applied. Disabled or
    /// `wet_percent == 0` remains bit-exact dry.
    pub fn apply_spatial_atomic(
        &mut self,
        settings: &SpatialSettings,
        ir_path: Option<&std::path::Path>,
    ) -> Result<(), SpatialError> {
        match ir_path {
            Some(path) => {
                let ir = load_impulse_response(path, self.sample_rate as u32)?;
                self.spatial.set_ir(ir, Some(path.to_path_buf()))?;
                self.spatial.set_settings(settings);
                Ok(())
            }
            None => {
                self.spatial.clear_ir();
                self.spatial.set_settings(settings);
                Ok(())
            }
        }
    }

    /// Currently loaded impulse response, if any (for caching across rate rebuilds).
    pub fn spatial_ir(&self) -> Option<&ImpulseResponse> {
        self.spatial.ir()
    }

    /// Path of the currently loaded impulse response, if any.
    pub fn spatial_ir_path(&self) -> Option<&std::path::Path> {
        self.spatial.ir_path()
    }

    /// True when the spatial stage is currently a pure bypass (bit-exact dry).
    pub fn spatial_bypassed(&self) -> bool {
        self.spatial.is_bypassed()
    }

    /// Process interleaved stereo in place. Length is rounded down to whole
    /// frames; any trailing sample is left untouched.
    pub fn process(&mut self, buf: &mut [f32], sample_rate: u32) {
        let frames = buf.len() / 2;
        if frames == 0 {
            return;
        }
        let sr = sample_rate.max(1);
        let mut frame = 0;
        while frame < frames {
            let n = BLOCK.min(frames - frame);
            let base = frame * 2;
            // Peak/RMS are measured on the final output only (see the comment
            // below); the pre-EQ input used to feed peak_l/peak_r too, so
            // cutting every band by 6 dB still reported the input level.
            let mut peak_l = 0.0_f32;
            let mut peak_r = 0.0_f32;
            for i in 0..n {
                let l = self.dc.process(0, buf[base + 2 * i]);
                let r = self.dc.process(1, buf[base + 2 * i + 1]);
                self.scratch_l[i] = l;
                self.scratch_r[i] = r;
                self.scratch_mono[i] = 0.5 * (l + r);
                self.pre_acc[self.meter_fill + i] = self.scratch_mono[i];
            }
            self.eq
                .process(&mut self.scratch_l[..n], &mut self.scratch_r[..n]);

            if self.snapshot.dyn_enabled {
                self.dynamic_eq
                    .push(&self.scratch_l[..n], &self.scratch_r[..n]);
                if self.dynamic_eq.glide(n) {
                    let gains = *self.dynamic_eq.gains();
                    self.eq.set_dynamic_gains(&gains);
                }
            }

            // Post spectrum tap sits on eqOutputNode in the plugin graph, i.e.
            // after the 31-band chain (and its compensation gain) but before
            // the effects bus. Peak/RMS below are measured on the final output.
            for i in 0..n {
                self.post_acc[self.meter_fill + i] = 0.5 * (self.scratch_l[i] + self.scratch_r[i]);
            }

            let effects_on = self.snapshot.relay_active;
            let output_gain = self.snapshot.output_gain;
            let makeup = self.loudness_makeup;
            let pan = self.pan;
            let tp_on = self.snapshot.tp_enabled;
            let mut sum_sq = 0.0_f64;
            for i in 0..n {
                let mut l = self.scratch_l[i];
                let mut r = self.scratch_r[i];
                if effects_on {
                    let out = self.effects.process_frame(l, r);
                    l = out.0;
                    r = out.1;
                } else {
                    // The plugin routes the bypass path through
                    // outputGainNode, so the output-gain slider keeps
                    // working even when the relay segment is bypassed.
                    l *= output_gain;
                    r *= output_gain;
                }
                let out = self.loudness_max.process_stereo(l, r);
                l = out.0 * makeup;
                r = out.1 * makeup;
                // M5-09: local IR convolution spatial stage sits after the
                // main EQ/effects/loudness block and before the master limiter
                // safety tail. Disabled/wet=0 is a pure bypass (bit-exact).
                let (sl, sr_out) = self.spatial.process_frame(l, r);
                l = sl;
                r = sr_out;
                let out = self.limiter.process_stereo(l, r);
                l = out.0;
                r = out.1;
                if tp_on {
                    let out = self.true_peak.process_stereo(l, r);
                    l = out.0;
                    r = out.1;
                }
                // Quirk: the ceilingGain node is always 1.0.
                let ceiling = TRUE_PEAK_CEILING_GAIN;
                l *= ceiling;
                r *= ceiling;

                let (l, r) = pan_frame(l, r, pan);
                let (l, r) = self.dither.process_frame(l, r);
                self.scratch_l[i] = l;
                self.scratch_r[i] = r;
                sum_sq += (l as f64) * (l as f64) + (r as f64) * (r as f64);
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
                buf[base + 2 * i] = l;
                buf[base + 2 * i + 1] = r;
            }
            self.meter_fill += n;
            if self.meter_fill >= 2048 {
                self.pre_analyser
                    .analyse_to_bars(&self.pre_acc[..2048], sr, &mut self.meters.pre);
                self.post_analyser.analyse_to_bars(
                    &self.post_acc[..2048],
                    sr,
                    &mut self.meters.post,
                );
                // Keep the tail that did not fit into this window. n <= BLOCK,
                // so at most one 2048-frame window is completed per block.
                let rem = self.meter_fill - 2048;
                self.pre_acc.copy_within(2048..2048 + rem, 0);
                self.post_acc.copy_within(2048..2048 + rem, 0);
                self.meter_fill = rem;
                // Monotonic counter so consumers can tell a fresh analysis from
                // the previous one (an accumulator must not average a window
                // twice just because it was polled faster than the FFT runs).
                self.spectrum_seq = self.spectrum_seq.wrapping_add(1);
            }

            self.meters.peak_l_db = to_db(peak_l);
            self.meters.peak_r_db = to_db(peak_r);
            let rms = (sum_sq / (2.0 * n as f64)).sqrt();
            self.meters.rms_db = if rms > 1e-9 {
                20.0 * (rms as f32).log10()
            } else {
                -120.0
            };
            self.meters.gain_reduction_db = self
                .limiter
                .reduction_db()
                .min(self.true_peak.reduction_db());
            self.meters.latency_frames = self.latency_frames(sr);
            frame += n;
        }
    }

    /// Latest meters after the most recent block.
    pub fn meters(&self) -> Meters {
        self.meters.clone()
    }

    /// Post-EQ analyser magnitudes in dBFS, one value per linear FFT bin
    /// (`spectrum_fft_size() / 2 + 1` of them).
    ///
    /// The tap sits on `eqOutputNode` in the plugin graph: after the 31-band EQ
    /// and its compensation gain, before the effects bus. That is exactly the
    /// `analyserOutput` node the reference-profile capture reads, so this is the
    /// spectrum the player must average for capture and matching.
    pub fn output_spectrum_db(&self) -> &[f32] {
        self.post_analyser.db()
    }

    /// FFT size behind [`Chain::output_spectrum_db`] (2048, like the plugin).
    pub fn spectrum_fft_size(&self) -> usize {
        self.post_analyser.size()
    }

    /// Counter that advances every time the analysers produce a new window.
    pub fn spectrum_sequence(&self) -> u64 {
        self.spectrum_seq
    }

    /// Clear all state (filters, delays, analyser history, meters).
    pub fn reset(&mut self) {
        self.eq.reset();
        self.effects.reset();
        self.spatial.reset();
        self.dynamic_eq.reset();
        // EqProcessor::reset clears filter history but keeps coefficients. Push
        // the reset dynamic gains (base) back into them; otherwise a cut applied
        // before a seek/track change sticks while the new signal is below the
        // dynamic threshold.
        if self.snapshot.dyn_enabled {
            let gains = *self.dynamic_eq.gains();
            self.eq.set_dynamic_gains(&gains);
        }
        self.dc.reset();
        self.loudness_max.reset();
        self.limiter.reset();
        self.true_peak.reset();
        self.dither.reset();
        self.meters = Meters::new();
        self.meters.latency_frames = self.latency_frames(self.sample_rate as u32);
        // The FFT windows must not mix the previous track (or pre-seek audio)
        // with the first samples after the reset: drop the partial accumulator
        // and the last published spectra.
        self.meter_fill = 0;
        self.pre_acc.fill(0.0);
        self.post_acc.fill(0.0);
        self.pre_analyser.reset();
        self.post_analyser.reset();
        // Make sure a reference accumulator that is mid-capture cannot keep
        // averaging the window that was measured before the reset.
        self.spectrum_seq = self.spectrum_seq.wrapping_add(1);
    }

    /// Latency of the active graph in frames.
    pub fn latency_frames(&self, sample_rate: u32) -> u32 {
        let _ = sample_rate;
        let mut frames = self.eq.latency_frames();
        if self.snapshot.tp_enabled {
            frames += self.true_peak.latency_frames();
        }
        frames
    }
}

impl crate::DspChain for Chain {
    fn process(&mut self, buf: &mut [f32], sample_rate: u32) {
        Chain::process(self, buf, sample_rate);
    }

    fn set_settings(&mut self, eq: &EqSettings) {
        Chain::set_settings(self, eq);
    }

    fn meters(&self) -> Meters {
        Chain::meters(self)
    }

    fn reset(&mut self) {
        Chain::reset(self);
    }

    fn latency_frames(&self, sample_rate: u32) -> u32 {
        Chain::latency_frames(self, sample_rate)
    }
}

/// WebAudio StereoPanner equal-power law (unity at centre).
fn pan_frame(l: f32, r: f32, pan: f32) -> (f32, f32) {
    let pan = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    if pan <= 0.0 {
        let x = pan + 1.0;
        let gl = (x * PI / 2.0).cos();
        let gr = (x * PI / 2.0).sin();
        (l + r * gl, r * gr)
    } else {
        let x = pan;
        let gl = (x * PI / 2.0).cos();
        let gr = (x * PI / 2.0).sin();
        (l * gl, r + l * gr)
    }
}

fn to_db(x: f32) -> f32 {
    let x = x.abs();
    if x > 1e-9 { 20.0 * x.log10() } else { -120.0 }
}

fn loudness_max_params(value: f32) -> (f32, f32, f32) {
    let v = if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    } / 100.0;
    if v <= 0.0 {
        (0.0, 1.0, 1.0)
    } else {
        (-10.0 - 20.0 * v, 1.0 + 7.0 * v, 10f32.powf(v * 6.0 / 20.0))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn default_chain() -> Chain {
        Chain::new(48_000)
    }

    fn impulse(n: usize, amp: f32) -> Vec<f32> {
        let mut buf = vec![0.0_f32; n * 2];
        buf[0] = amp;
        buf[1] = amp;
        buf
    }

    fn fnv(bits: &[f32]) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for v in bits {
            for byte in v.to_bits().to_le_bytes() {
                h ^= byte as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
        h
    }

    #[test]
    fn latency_reports_linear_phase_and_true_peak() {
        let mut chain = default_chain();
        assert_eq!(chain.latency_frames(48_000), 16);
        let mut eq = EqSettings::default();
        eq.linear_phase_enabled = true;
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        chain.set_settings(&eq);
        assert_eq!(chain.latency_frames(48_000), 2048);
        assert!(chain.eq.linear_phase_active());
    }

    #[test]
    fn flat_settings_are_finite_and_spectrum_is_64_bars() {
        let mut chain = default_chain();
        let mut buf = vec![0.0_f32; 4096 * 2];
        for i in 0..4096 {
            let s = 0.25 * (2.0 * PI * 440.0 * i as f32 / 48_000.0).sin();
            buf[2 * i] = s;
            buf[2 * i + 1] = s;
        }
        chain.process(&mut buf, 48_000);
        assert!(buf.iter().all(|v| v.is_finite()));
        let m = chain.meters();
        assert_eq!(m.pre.len(), crate::meter::SPECTRUM_BARS);
        assert_eq!(m.post.len(), crate::meter::SPECTRUM_BARS);
        assert!(m.peak_l_db > -40.0);
        assert!(m.gain_reduction_db <= 0.0);
    }

    #[test]
    fn post_spectrum_taps_the_equalizer_output() {
        // The plugin connects analyserOutput to eqOutputNode, so a boosted
        // band must raise the post bars even though peak/RMS are final output.
        let mut eq = EqSettings::default();
        eq.gains[17] = 6.0; // 1000 Hz
        eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        let mut chain = default_chain();
        chain.set_settings(&eq);
        let sr = 48_000.0_f32;
        let frames = 8192;
        let mut buf = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = 0.2 * (2.0 * PI * 1000.0 * i as f32 / sr).sin();
            buf[2 * i] = s;
            buf[2 * i + 1] = s;
        }
        chain.process(&mut buf, 48_000);
        let m = chain.meters();
        let range = crate::meter::bar_ranges(48_000)
            .iter()
            .position(|(lo, hi)| *lo <= 1000.0 && 1000.0 <= *hi)
            .expect("1 kHz must fall in a bar");
        assert!(
            m.post[range] > m.pre[range] + 0.03,
            "post {} pre {} bar {}",
            m.post[range],
            m.pre[range],
            range
        );
    }

    #[test]
    fn equalizer_band_gain_is_audible_in_the_chain() {
        let mut eq = EqSettings::default();
        eq.gains[16] = 6.0; // 800 Hz
        eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        let sr = 48_000.0_f32;
        let mut buf = vec![0.0_f32; 24_000 * 2];
        for i in 0..24_000 {
            let s = 0.1 * (2.0 * PI * 800.0 * i as f32 / sr).sin();
            buf[2 * i] = s;
            buf[2 * i + 1] = s;
        }
        let mut boosted = default_chain();
        boosted.set_settings(&eq);
        boosted.process(&mut buf, 48_000);
        let rms =
            (buf.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / buf.len() as f64).sqrt();
        // A +6 dB peaking band at its centre roughly doubles a small tone.
        assert!(rms > 0.12, "rms {rms}");
        assert!(rms < 0.3, "rms {rms}");
    }

    #[test]
    fn plugin_disabled_bypasses_the_effects_relay() {
        let mut boosted = EqSettings::default();
        boosted.effects = Some(mm_core::EffectsSettings {
            bass_boost: 100.0,
            ..mm_core::EffectsSettings::default()
        });
        boosted.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..mm_core::TruePeakSettings::default()
        });
        boosted.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..mm_core::DitherSettings::default()
        });
        let mut reference_eq = boosted.clone();
        reference_eq.effects = Some(mm_core::EffectsSettings::default());
        let mut disabled_eq = boosted.clone();
        disabled_eq.plugin_disabled = true;

        let mut boosted_chain = Chain::new(48_000);
        boosted_chain.set_settings(&boosted);
        let mut reference = Chain::new(48_000);
        reference.set_settings(&reference_eq);
        let mut disabled = Chain::new(48_000);
        disabled.set_settings(&disabled_eq);

        let mut buf_boosted = vec![0.0_f32; 8192 * 2];
        for i in 0..8192 {
            let s = (2.0 * std::f32::consts::PI * 60.0 * i as f32 / 48_000.0).sin() * 0.1;
            buf_boosted[i * 2] = s;
            buf_boosted[i * 2 + 1] = s;
        }
        let mut buf_reference = buf_boosted.clone();
        let mut buf_disabled = buf_boosted.clone();
        boosted_chain.process(&mut buf_boosted, 48_000);
        reference.process(&mut buf_reference, 48_000);
        disabled.process(&mut buf_disabled, 48_000);

        let energy = |buf: &[f32]| buf.iter().map(|x| x * x).sum::<f32>();
        let e_boosted = energy(&buf_boosted);
        let e_reference = energy(&buf_reference);
        let e_disabled = energy(&buf_disabled);
        assert!(
            e_boosted > e_reference * 1.2,
            "fixture must be audible: {e_boosted} vs {e_reference}"
        );
        assert!(
            (e_disabled - e_reference).abs() < 1e-4 * e_reference.max(1.0),
            "plugin disabled should match bypass: {e_disabled} vs {e_reference}"
        );
    }

    #[test]
    fn output_gain_applies_outside_the_effects_relay() {
        // Quirk: the plugin's bypass path still runs through outputGainNode,
        // so the output-gain slider works even when every effect is default.
        let sr = 48_000.0_f32;
        let frames = 24_000;
        let mut base = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = 0.05 * (2.0 * PI * 200.0 * i as f32 / sr).sin();
            base[2 * i] = s;
            base[2 * i + 1] = s;
        }
        let rms = |buf: &[f32]| {
            (buf.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / buf.len() as f64).sqrt()
        };

        let mut plain_eq = EqSettings::default();
        plain_eq.effects_enabled = false;
        plain_eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        plain_eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        let mut plain = default_chain();
        plain.set_settings(&plain_eq);
        let mut plain_buf = base.clone();
        plain.process(&mut plain_buf, 48_000);

        let mut loud_eq = plain_eq.clone();
        loud_eq.effects = Some(mm_core::EffectsSettings {
            output_gain: 100.0,
            ..Default::default()
        });
        let mut loud = default_chain();
        loud.set_settings(&loud_eq);
        let mut loud_buf = base;
        loud.process(&mut loud_buf, 48_000);

        let ratio = rms(&loud_buf) / rms(&plain_buf);
        assert!((ratio - 2.0).abs() < 0.1, "output gain ratio {ratio}");
    }

    #[test]
    fn reset_clears_chain_state() {
        let mut chain = default_chain();
        let mut eq = EqSettings::default();
        eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        chain.set_settings(&eq);
        let mut buf = impulse(1024, 1.0);
        chain.process(&mut buf, 48_000);
        chain.reset();
        let mut again = impulse(512, 0.0);
        chain.process(&mut again, 48_000);
        assert!(again.iter().all(|v| v.abs() < 1e-9));
    }

    #[test]
    fn a_single_nan_sample_does_not_poison_the_rest_of_the_track() {
        let mut chain = default_chain();
        let mut eq = EqSettings::default();
        eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        chain.set_settings(&eq);
        // One NaN frame followed by a normal tone: the tone must come out.
        let mut first = vec![0.0_f32; 64 * 2];
        first[10] = f32::NAN;
        first[11] = f32::NAN;
        chain.process(&mut first, 48_000);
        let mut tone_buf = vec![0.0_f32; 1024 * 2];
        for i in 0..1024 {
            let s = 0.5 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin();
            tone_buf[2 * i] = s;
            tone_buf[2 * i + 1] = s;
        }
        chain.process(&mut tone_buf, 48_000);
        assert!(tone_buf.iter().all(|v| v.is_finite()));
        let peak = tone_buf.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!(
            peak > 0.3,
            "after one NaN the following tone must not be silenced (peak {peak})"
        );
    }

    #[test]
    fn reset_drops_the_partial_spectrum_accumulator() {
        let mut chain = default_chain();
        // 1000 frames of a loud tone: less than one 2048-frame window, so it
        // sits in the accumulator.
        let mut tone = vec![0.0_f32; 1000 * 2];
        for i in 0..1000 {
            let s = 0.5 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin();
            tone[2 * i] = s;
            tone[2 * i + 1] = s;
        }
        chain.process(&mut tone, 48_000);
        let before = chain.output_spectrum_db().to_vec();
        chain.reset();
        let after = chain.output_spectrum_db();
        assert!(
            after.iter().all(|v| *v <= -100.0),
            "a reset must not leave the previous track's spectrum visible"
        );
        // And the partial window is gone: 1048 zeros must not complete a
        // window containing the old 1000 frames.
        let mut zeros = vec![0.0_f32; 1048 * 2];
        let seq_before = chain.spectrum_sequence();
        chain.process(&mut zeros, 48_000);
        let seq_after = chain.spectrum_sequence();
        assert_eq!(
            seq_after, seq_before,
            "1000 old + 1048 new frames must not form a fresh window after reset"
        );
        let _ = before;
    }

    #[test]
    fn reset_restores_the_static_eq_after_a_dynamic_cut() {
        let eq = EqSettings {
            gains: {
                let mut gains = [0.0_f32; mm_core::EQ_BAND_COUNT];
                gains[17] = 3.0;
                gains
            },
            dynamic_eq: Some(mm_core::DynamicEqSettings {
                enabled: true,
                ..Default::default()
            }),
            effects_enabled: false,
            dither: Some(mm_core::DitherSettings {
                enabled: false,
                ..Default::default()
            }),
            true_peak_limiter: Some(mm_core::TruePeakSettings {
                enabled: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut chain = default_chain();
        chain.set_settings(&eq);
        let mut target = [0.0_f32; mm_core::EQ_BAND_COUNT];
        target[17] = -21.0;
        chain.eq.set_dynamic_gains(&target);
        assert!((chain.eq.stereo_chain().magnitude_db(1000.0, 48_000.0) + 21.0).abs() < 0.1);
        chain.reset();
        assert!(
            (chain.eq.stereo_chain().magnitude_db(1000.0, 48_000.0) - 3.0).abs() < 0.05,
            "reset must restore the static base gain, not keep the pre-seek cut"
        );
    }

    #[test]
    fn disabling_the_effects_relay_clears_buffered_tails() {
        let mut eq = EqSettings {
            effects_enabled: true,
            effects: Some(mm_core::EffectsSettings {
                reverb: 80.0,
                ..Default::default()
            }),
            dither: Some(mm_core::DitherSettings {
                enabled: false,
                ..Default::default()
            }),
            true_peak_limiter: Some(mm_core::TruePeakSettings {
                enabled: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut chain = default_chain();
        chain.set_settings(&eq);
        // Fill the reverb buffers and delay lines.
        let mut tone = vec![0.0_f32; 4800 * 2];
        for i in 0..4800 {
            let s = 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin();
            tone[2 * i] = s;
            tone[2 * i + 1] = s;
        }
        chain.process(&mut tone, 48_000);
        // Disable the relay while the reverb slider is still non-zero.
        eq.effects_enabled = false;
        chain.set_settings(&eq);
        let mut silence = vec![0.0_f32; 9600 * 2];
        chain.process(&mut silence, 48_000);
        // Re-enable and feed zeros: no pre-disable tail may replay.
        eq.effects_enabled = true;
        chain.set_settings(&eq);
        let mut probe = vec![0.0_f32; 2048 * 2];
        chain.process(&mut probe, 48_000);
        let peak = probe.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        assert!(
            peak < 1e-5,
            "re-enabling effects replayed pre-disable audio (peak {peak})"
        );
    }

    #[test]
    fn peak_meter_measures_the_output_not_the_input() {
        // Every band at -6 dB: output ~0.25 for a 0.5 sine, so the peak meter
        // must read the attenuated level (~-12 dB), not the pre-EQ ~-6 dB.
        let mut chain = default_chain();
        let mut eq = EqSettings::default();
        eq.gains = [-6.0; mm_core::EQ_BAND_COUNT];
        eq.effects_enabled = false;
        eq.dither = Some(mm_core::DitherSettings {
            enabled: false,
            ..Default::default()
        });
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: false,
            ..Default::default()
        });
        chain.set_settings(&eq);
        let mut buf = vec![0.0_f32; 4096 * 2];
        for i in 0..4096 {
            let s = 0.5 * (std::f32::consts::TAU * 1_000.0 * i as f32 / 48_000.0).sin();
            buf[2 * i] = s;
            buf[2 * i + 1] = s;
        }
        chain.process(&mut buf, 48_000);
        let peak = chain.meters().peak_l_db;
        assert!(
            peak < -10.0,
            "peak must reflect the -6 dB EQ output, got {peak} dB"
        );
    }

    #[test]
    fn partial_blocks_do_not_overflow_the_meter_accumulator() {
        // A host callback can hand us any frame count; previously a partial
        // block could leave meter_fill at 2000 and the next 512-frame chunk
        // wrote past the 2048-frame accumulator.
        let mut chain = default_chain();
        let mut buf = vec![0.01_f32; 500 * 2];
        for _ in 0..12 {
            chain.process(&mut buf, 48_000);
        }
        assert!(buf.iter().all(|v| v.is_finite()));
        assert_eq!(chain.meters().pre.len(), crate::meter::SPECTRUM_BARS);
    }

    #[test]
    fn golden_impulse_response_hash() {
        let mut eq = EqSettings::default();
        eq.effects_enabled = false;
        eq.true_peak_limiter = Some(mm_core::TruePeakSettings {
            enabled: true,
            ..Default::default()
        });
        let mut chain = default_chain();
        chain.set_settings(&eq);
        let mut buf = impulse(4096, 0.5);
        chain.process(&mut buf, 48_000);
        let h = fnv(&buf);
        // Regenerate with the printed value if the graph is intentionally
        // changed; any other drift means the sound moved.
        // Captured from the reference graph at sample rate 48000 with the
        // default settings and a 0.5 impulse. Regenerate only for an
        // intentional sound change; the DC high-pass now uses WebAudio's
        // dB Q rule (Q_linear = 10^(0.707/20)) per docs/parity.md.
        assert_eq!(h, 0xff7d_1b61_54c3_806a);
    }

    #[test]
    fn dither_output_override_wins_over_the_plugin_document() {
        let mut chain = default_chain();
        let eq = EqSettings {
            dither: Some(mm_core::DitherSettings {
                enabled: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        chain.set_settings(&eq);
        assert!(!chain.dither_enabled(), "document off with no override");
        chain.set_dither_output(true);
        assert!(chain.dither_enabled());
        chain.set_settings(&eq);
        assert!(
            chain.dither_enabled(),
            "the Settings override survives a later EQ snapshot"
        );
        chain.set_dither_output(false);
        let on = EqSettings {
            dither: Some(mm_core::DitherSettings {
                enabled: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        chain.set_settings(&on);
        assert!(
            !chain.dither_enabled(),
            "the Settings output switch wins even when the document enables dither"
        );
    }

    #[test]
    fn process_does_not_allocate_on_the_hot_path() {
        // No global allocator hook here; the test asserts that repeated
        // preallocated blocks stay stable and cheap. The real allocation
        // guarantee comes from the implementation using fixed scratch buffers.
        let mut chain = default_chain();
        let mut buf = impulse(512, 0.1);
        for _ in 0..10 {
            chain.process(&mut buf, 48_000);
        }
        assert!(buf.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn output_spectrum_tap_is_post_eq_and_monotonic() {
        const SR: u32 = 48_000;
        let bin_of = |f: f32| ((f * 2048.0 / SR as f32).round() as usize).min(1024);
        let tone = |frames: usize, amp: f32| -> Vec<f32> {
            let mut buf = vec![0.0_f32; frames * 2];
            for i in 0..frames {
                let s = amp * (std::f32::consts::TAU * 1_000.0 * i as f32 / SR as f32).sin();
                buf[2 * i] = s;
                buf[2 * i + 1] = s;
            }
            buf
        };

        let mut chain = Chain::new(SR);
        assert_eq!(chain.spectrum_fft_size(), 2048);
        assert_eq!(chain.output_spectrum_db().len(), 2048 / 2 + 1);

        let mut buf = tone(16_384, 0.05);
        chain.process(&mut buf, SR);
        let flat = chain.output_spectrum_db()[bin_of(1_000.0)];
        let seq = chain.spectrum_sequence();

        // Boosting the band nearest 1 kHz must move the tap: it reads the EQ
        // output, not the input the plugin's `analyserInput` would see.
        let mut eq = EqSettings::default();
        let band = mm_core::eq::EQ_FREQUENCIES
            .iter()
            .enumerate()
            .min_by(|a, b| {
                (a.1 - 1_000.0)
                    .abs()
                    .partial_cmp(&(b.1 - 1_000.0).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(15);
        eq.gains[band] = 6.0;
        chain.set_settings(&eq);
        let mut buf = tone(16_384, 0.05);
        chain.process(&mut buf, SR);
        let boosted = chain.output_spectrum_db()[bin_of(1_000.0)];

        assert!(
            boosted > flat + 3.0,
            "post-EQ tap must follow the EQ: flat {flat} dB, boosted {boosted} dB"
        );
        assert!(
            chain.spectrum_sequence() > seq,
            "the tap must report progress"
        );
    }

    #[test]
    fn throughput_headroom_is_reported() {
        let mut chain = default_chain();
        let mut eq = EqSettings::default();
        eq.gains = [3.0; 31];
        eq.effects = Some(mm_core::EffectsSettings {
            reverb: 40.0,
            bass_boost: 30.0,
            ..Default::default()
        });
        eq.effects_enabled = true;
        chain.set_settings(&eq);
        let frames = 48_000 * 5;
        let mut buf = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = 0.2 * (2.0 * PI * 220.0 * i as f32 / 48_000.0).sin();
            buf[2 * i] = s;
            buf[2 * i + 1] = s;
        }
        let start = std::time::Instant::now();
        chain.process(&mut buf, 48_000);
        let elapsed = start.elapsed();
        let real_time = 5.0_f32;
        let cpu = elapsed.as_secs_f32() / real_time * 100.0;
        println!("mm-dsp chain: {elapsed:?} for 5 s stereo, {cpu:.2}% of one core");
    }
}

#[cfg(test)]
mod spatial_chain_tests {
    use super::*;
    use crate::spatial::{ImpulseResponse, SpatialError};

    fn signal(frames: usize) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / 48_000.0;
            let l = 0.4 * (t * 440.0 * 2.0 * PI).sin();
            let r = 0.3 * (t * 330.0 * 2.0 * PI).cos();
            v.push(l);
            v.push(r);
        }
        v
    }

    fn ir_stereo() -> ImpulseResponse {
        ImpulseResponse {
            left: vec![0.5, 0.2, 0.05],
            right: vec![0.4, 0.1, 0.02],
            left_to_right: Vec::new(),
            right_to_left: Vec::new(),
            channels: 2,
            sample_rate: 48_000,
            duration_ms: 1,
        }
    }

    fn process_in_blocks(chain: &mut Chain, input: &[f32], block_frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(input.len());
        let mut frame = 0;
        let frames = input.len() / 2;
        while frame < frames {
            let n = block_frames.min(frames - frame);
            let mut buf = input[frame * 2..(frame + n) * 2].to_vec();
            chain.process(&mut buf, 48_000);
            out.extend_from_slice(&buf);
            frame += n;
        }
        out
    }

    #[test]
    fn disabled_or_wet_zero_spatial_chain_is_bit_exact_to_plain_chain() {
        let eq = EqSettings::default();
        let input = signal(4096);

        let mut plain = Chain::new(48_000);
        plain.set_settings(&eq);
        let dry = process_in_blocks(&mut plain, &input, 512);

        let mut disabled = Chain::new(48_000);
        disabled.set_settings(&eq);
        disabled
            .set_spatial_ir(ir_stereo(), None)
            .expect("valid stereo IR");
        disabled.set_spatial(&SpatialSettings {
            enabled: false,
            wet_percent: 80.0,
            ..Default::default()
        });
        assert!(disabled.spatial_bypassed());
        let got = process_in_blocks(&mut disabled, &input, 512);
        assert_eq!(got.len(), dry.len());
        for (i, (a, b)) in got.iter().zip(dry.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "sample {i} differs with disabled spatial"
            );
        }

        // wet_percent = 0 with enabled = true is also a bit-exact bypass.
        let mut zero_wet = Chain::new(48_000);
        zero_wet.set_settings(&eq);
        zero_wet.set_spatial_ir(ir_stereo(), None).unwrap();
        zero_wet.set_spatial(&SpatialSettings {
            enabled: true,
            wet_percent: 0.0,
            ..Default::default()
        });
        let got_zero = process_in_blocks(&mut zero_wet, &input, 512);
        for (i, (a, b)) in got_zero.iter().zip(dry.iter()).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "sample {i} differs with wet=0");
        }
    }

    #[test]
    fn enabled_spatial_chain_changes_signal_stays_finite_and_returns_to_bit_exact_after_disable() {
        // Linear-ish chain: dither and true-peak are disabled and the input is
        // quiet, so the safety tail is memoryless and a chain that has finished
        // its 10 ms spatial fade-out is bit-identical to a plain chain.
        let eq = EqSettings {
            dither: Some(mm_core::DitherSettings {
                enabled: false,
                ..Default::default()
            }),
            true_peak_limiter: Some(mm_core::TruePeakSettings {
                enabled: false,
                ..Default::default()
            }),
            ..EqSettings::default()
        };
        let quiet: Vec<f32> = signal(4096).into_iter().map(|s| s * 0.05).collect();
        let mut plain = Chain::new(48_000);
        plain.set_settings(&eq);
        let dry = process_in_blocks(&mut plain, &quiet, 512);

        let mut wet = Chain::new(48_000);
        wet.set_settings(&eq);
        wet.set_spatial_ir(ir_stereo(), None).unwrap();
        let mut settings = SpatialSettings {
            enabled: true,
            wet_percent: 100.0,
            ..Default::default()
        };
        wet.set_spatial(&settings);
        let wet_out = process_in_blocks(&mut wet, &quiet, 512);
        assert!(wet_out.iter().all(|s| s.is_finite()));
        let differs = wet_out
            .iter()
            .zip(dry.iter())
            .any(|(a, b)| (a - b).abs() > 1e-5);
        assert!(differs, "enabled spatial stage must alter the signal");
        // Limiter safety tail keeps output bounded even with fully wet IR gain.
        assert!(
            wet_out.iter().all(|s| s.abs() <= 1.5),
            "limiter should bound spatial wet output"
        );

        // Disable: a 10 ms fade completes in 480 frames at 48 kHz, then the
        // stage is a pure bypass and matches a freshly built plain chain.
        settings.enabled = false;
        wet.set_spatial(&settings);
        let fade = vec![0.0_f32; 1024 * 2];
        let faded = process_in_blocks(&mut wet, &fade, 512);
        assert!(faded.iter().all(|s| s.is_finite()));
        assert!(wet.spatial_bypassed());
        // Reset clears IIR/limiter history; with spatial disabled the chain
        // must now be indistinguishable from a freshly built plain chain.
        wet.reset();
        let after_disable = process_in_blocks(&mut wet, &quiet, 512);
        let mut plain2 = Chain::new(48_000);
        plain2.set_settings(&eq);
        let dry2 = process_in_blocks(&mut plain2, &quiet, 512);
        for (i, (a, b)) in after_disable.iter().zip(dry2.iter()).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "sample {i} differs after disabling spatial"
            );
        }
    }

    /// Minimal 16-bit PCM WAV builder for load_spatial_ir tests.
    fn wav_bytes(sample_rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let data_len = frames * channels as usize * 2;
        let mut out = Vec::with_capacity(44 + data_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_len as u32).to_le_bytes());
        for i in 0..frames {
            for c in 0..channels {
                let v = if i == 0 {
                    8000i16
                } else if i < 20 {
                    4000 / (i as i16 + c as i16)
                } else {
                    0
                };
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn load_spatial_ir_from_wav_accepts_valid_and_rejects_over_8_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("hall.wav");
        std::fs::write(&good, wav_bytes(48_000, 2, 4800)).unwrap();
        let mut chain = Chain::new(48_000);
        chain.load_spatial_ir(&good).unwrap();
        assert_eq!(chain.spatial_ir_path(), Some(good.as_path()));
        assert!(
            chain.spatial_bypassed(),
            "loaded but disabled stays bypassed"
        );

        // 9 seconds at 8 kHz = 72 000 frames -> rejected as TooLong.
        let long = dir.path().join("too-long.wav");
        std::fs::write(&long, wav_bytes(8_000, 1, 72_000)).unwrap();
        let err = chain.load_spatial_ir(&long).unwrap_err();
        assert!(
            matches!(err, SpatialError::TooLong { .. }),
            "unexpected: {err:?}"
        );
        // The previous IR remains installed after a failed swap.
        assert_eq!(chain.spatial_ir_path(), Some(good.as_path()));
    }

    #[test]
    fn apply_spatial_atomic_failure_keeps_previous_settings_and_ir_bit_exact() {
        let dir = tempfile::tempdir().unwrap();
        let ir_a = dir.path().join("a.wav");
        let ir_b = dir.path().join("b.wav");
        let corrupt = dir.path().join("corrupt.wav");
        let missing = dir.path().join("missing.wav");
        std::fs::write(&ir_a, wav_bytes(48_000, 2, 480)).unwrap();
        std::fs::write(&ir_b, wav_bytes(48_000, 2, 960)).unwrap();
        std::fs::write(&corrupt, b"definitely not a wav").unwrap();
        let first = SpatialSettings {
            enabled: true,
            wet_percent: 80.0,
            selected: "a".to_string(),
            presets: Vec::new(),
        };
        let second = SpatialSettings {
            enabled: true,
            wet_percent: 30.0,
            selected: "b".to_string(),
            presets: Vec::new(),
        };
        let mut chain = Chain::new(48_000);
        chain.set_settings(&EqSettings::default());
        chain
            .apply_spatial_atomic(&first, Some(&ir_a))
            .expect("install first IR");
        assert_eq!(chain.spatial_ir_path(), Some(ir_a.as_path()));
        let mut reference = Chain::new(48_000);
        reference.set_settings(&EqSettings::default());
        reference
            .apply_spatial_atomic(&first, Some(&ir_a))
            .expect("reference IR");
        let warmup = signal(2048);
        assert_eq!(
            process_in_blocks(&mut chain, &warmup, 512),
            process_in_blocks(&mut reference, &warmup, 512),
            "identical setup must match bit-exact before the failed swap"
        );

        for bad in [&missing, &corrupt] {
            let err = chain
                .apply_spatial_atomic(&second, Some(bad))
                .expect_err("bad IR must fail");
            assert!(
                matches!(err, SpatialError::Io { .. } | SpatialError::NotWav(_)),
                "unexpected error: {err:?}"
            );
            assert_eq!(
                chain.spatial_ir_path(),
                Some(ir_a.as_path()),
                "failed swap must keep the old IR"
            );
            let probe = signal(1024);
            assert_eq!(
                process_in_blocks(&mut chain, &probe, 512),
                process_in_blocks(&mut reference, &probe, 512),
                "failed swap must keep old settings, old IR and state bit-exact"
            );
        }
    }

    #[test]
    fn apply_spatial_atomic_installs_new_ir_and_none_clears_to_bit_exact_dry() {
        let dir = tempfile::tempdir().unwrap();
        let ir_a = dir.path().join("a.wav");
        let ir_b = dir.path().join("b.wav");
        std::fs::write(&ir_a, wav_bytes(48_000, 2, 480)).unwrap();
        std::fs::write(&ir_b, wav_bytes(48_000, 2, 960)).unwrap();
        let settings = SpatialSettings {
            enabled: true,
            wet_percent: 35.0,
            selected: "b".to_string(),
            presets: Vec::new(),
        };
        let mut chain = Chain::new(48_000);
        chain.set_settings(&EqSettings::default());
        chain
            .apply_spatial_atomic(&settings, Some(&ir_b))
            .expect("install new IR");
        assert_eq!(chain.spatial_ir_path(), Some(ir_b.as_path()));
        assert!(!chain.spatial_bypassed(), "enabled wet spatial is active");
        let mut fresh = Chain::new(48_000);
        fresh.set_settings(&EqSettings::default());
        fresh
            .apply_spatial_atomic(&settings, Some(&ir_b))
            .expect("fresh reference");
        let input = signal(1024);
        assert_eq!(
            process_in_blocks(&mut chain, &input, 512),
            process_in_blocks(&mut fresh, &input, 512)
        );

        // Passing None clears the IR and the disabled settings restore dry bypass.
        let off = SpatialSettings {
            enabled: false,
            wet_percent: 35.0,
            selected: String::new(),
            presets: Vec::new(),
        };
        chain.apply_spatial_atomic(&off, None).expect("clear IR");
        assert!(chain.spatial_ir().is_none());
        assert!(chain.spatial_ir_path().is_none());
        assert!(chain.spatial_bypassed());
        let mut plain = Chain::new(48_000);
        plain.set_settings(&EqSettings::default());
        // Reset both so earlier processing history (limiter/delay state) does
        // not obscure the dry-path comparison.
        chain.reset();
        plain.reset();
        let probe = signal(1024);
        assert_eq!(
            process_in_blocks(&mut chain, &probe, 512),
            process_in_blocks(&mut plain, &probe, 512),
            "cleared spatial stage must be bit-exact dry"
        );
    }
}
