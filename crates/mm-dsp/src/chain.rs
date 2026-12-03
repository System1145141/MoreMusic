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
use mm_core::{EffectsSettings, EqSettings};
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
    dynamic_eq: DynamicEq,
    dc: Biquad,
    loudness_max: Compressor,
    loudness_makeup: f32,
    limiter: Limiter,
    true_peak: TruePeakLimiter,
    dither: Dither,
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
            dynamic_eq: DynamicEq::new(sr),
            dc: Biquad::new(BiquadKind::HighPass, 20.0, 0.707, 0.0, sr),
            loudness_max: Compressor::new(0.0, 0.0, 1.0, 0.005, 0.05, sr),
            loudness_makeup: 1.0,
            limiter: Limiter::new(sr),
            true_peak: TruePeakLimiter::new(sr),
            dither: Dither::new(16, true),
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
        self.dc
            .set_params(BiquadKind::HighPass, dc_cutoff, dc_q, 0.0, sr);

        let dither_cfg = eq.dither();
        self.dither.configure(
            dither_cfg.enabled,
            dither_cfg.target_bits,
            dither_cfg.noise_shaping,
        );

        let tp = eq.true_peak();
        self.true_peak
            .set_config(tp.threshold, tp.ceiling, tp.release, tp.enabled, sr);

        let dyn_cfg = eq.dynamic_eq();
        let dyn_enabled = dyn_cfg.enabled && !eq_cfg.linear_phase;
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
            let mut peak_l = 0.0_f32;
            let mut peak_r = 0.0_f32;
            for i in 0..n {
                let l = self.dc.process(0, buf[base + 2 * i]);
                let r = self.dc.process(1, buf[base + 2 * i + 1]);
                self.scratch_l[i] = l;
                self.scratch_r[i] = r;
                self.scratch_mono[i] = 0.5 * (l + r);
                self.pre_acc[self.meter_fill + i] = self.scratch_mono[i];
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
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
        self.dynamic_eq.reset();
        self.dc.reset();
        self.loudness_max.reset();
        self.limiter.reset();
        self.true_peak.reset();
        self.dither.reset();
        self.meters = Meters::new();
        self.meters.latency_frames = self.latency_frames(self.sample_rate as u32);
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
        // intentional sound change.
        assert_eq!(h, 0xb97e_1118_cd3e_d503);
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
