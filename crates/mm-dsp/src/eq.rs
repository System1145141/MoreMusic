//! The 31-band equalizer chain and the plugin's channel modes.
//!
//! Band shapes are RBJ peaking biquads evaluated per sample with a fixed
//! Q/gain per band (the plugin steps coefficients with setValueAtTime, so no
//! coefficient ramping happens here either). Mode routing copies the plugin's
//! signal path builders:
//!
//! * Stereo - one chain on both channels.
//! * Left / Right - the selected channel only; the other output is silent.
//! * Independent - separate left/right gain and Q sets.
//! * Mid/Side - 0.5 (L+R) and 0.5 (L-R), then mid + side / mid - side.
//!
//! Linear phase replaces the biquads with a 4096-tap FIR, zeroes every biquad
//! gain and applies the plugin's compensation gain. It is refused in mid/side
//! mode exactly like the plugin.

#![allow(clippy::needless_range_loop)]
use crate::biquad::{Biquad, BiquadKind};
use crate::linear_phase::{LINEAR_PHASE_GROUP_DELAY, LinearPhaseEq};
use mm_core::eq::{GAIN_MAX, GAIN_MIN, Q_DEFAULT, Q_MAX, Q_MIN};
use mm_core::{ChannelMode, EQ_BAND_COUNT, EQ_FREQUENCIES};

/// Number of EQ bands (31).
pub const EQ_BANDS: usize = EQ_BAND_COUNT;

/// A copyable snapshot of every parameter the EQ stage needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqConfig {
    /// Channel routing mode.
    pub mode: ChannelMode,
    /// Plugin's enabled flag: false routes the raw signal through the bypass.
    pub enabled: bool,
    /// Plugin-wide disable: same pass-through as enabled = false.
    pub bypassed: bool,
    /// Mid/side mode (takes priority over mode).
    pub mid_side: bool,
    /// Replace biquads with the linear-phase FIR.
    pub linear_phase: bool,
    /// Stereo gains.
    pub gains: [f32; 31],
    /// Stereo Q values.
    pub qs: [f32; 31],
    /// Independent-mode left gains.
    pub left_gains: [f32; 31],
    /// Independent-mode right gains.
    pub right_gains: [f32; 31],
    /// Independent-mode left Q values.
    pub left_qs: [f32; 31],
    /// Independent-mode right Q values.
    pub right_qs: [f32; 31],
    /// Mid gains for mid/side mode.
    pub mid_gains: [f32; 31],
    /// Side gains for mid/side mode.
    pub side_gains: [f32; 31],
}

impl Default for EqConfig {
    fn default() -> Self {
        Self {
            mode: ChannelMode::Stereo,
            enabled: true,
            bypassed: false,
            mid_side: false,
            linear_phase: false,
            gains: [0.0; 31],
            qs: [Q_DEFAULT; 31],
            left_gains: [0.0; 31],
            right_gains: [0.0; 31],
            left_qs: [Q_DEFAULT; 31],
            right_qs: [Q_DEFAULT; 31],
            mid_gains: [0.0; 31],
            side_gains: [0.0; 31],
        }
    }
}

impl EqConfig {
    /// Read the configuration from an mm-core EqSettings snapshot.
    pub fn from_settings(s: &mm_core::EqSettings) -> Self {
        Self {
            mode: s.channel_mode,
            enabled: s.enabled,
            bypassed: s.plugin_disabled,
            mid_side: s.mid_side_enabled,
            linear_phase: s.linear_phase_enabled,
            gains: s.gains,
            qs: s.q_values,
            left_gains: s.left_gains,
            right_gains: s.right_gains,
            left_qs: s.left_q_values,
            right_qs: s.right_q_values,
            mid_gains: s.mid_gains,
            side_gains: s.side_gains,
        }
    }
}

/// One 31-band peaking filter chain.
#[derive(Debug, Clone)]
pub struct EqBandChain {
    /// Current band gains in dB.
    pub gains: [f32; 31],
    /// Current band Q values.
    pub qs: [f32; 31],
    /// The 31 biquads, in ascending frequency order.
    pub filters: [Biquad; 31],
    active: [bool; 31],
}

impl EqBandChain {
    /// Create a flat chain at sample_rate.
    pub fn new(sample_rate: f32) -> Self {
        let mut filters = [Biquad::identity(); 31];
        for (band, filter) in filters.iter_mut().enumerate() {
            *filter = Biquad::new(
                BiquadKind::Peaking,
                EQ_FREQUENCIES[band],
                Q_DEFAULT,
                0.0,
                sample_rate,
            );
        }
        Self {
            gains: [0.0; 31],
            qs: [Q_DEFAULT; 31],
            filters,
            active: [false; 31],
        }
    }

    /// Replace all band gains (clamped to +/-6 dB).
    pub fn set_gains(&mut self, gains: &[f32; 31], sample_rate: f32) {
        for band in 0..31 {
            self.gains[band] = sanitize_gain(gains[band]);
            self.refresh_band(band, sample_rate);
        }
    }

    /// Replace all Q values (clamped to 0.1..18).
    pub fn set_qs(&mut self, qs: &[f32; 31], sample_rate: f32) {
        for band in 0..31 {
            self.qs[band] = sanitize_q(qs[band]);
            self.refresh_band(band, sample_rate);
        }
    }

    /// Update one band.
    pub fn set_band(&mut self, band: usize, gain_db: f32, q: f32, sample_rate: f32) {
        if band >= 31 {
            return;
        }
        self.gains[band] = sanitize_gain(gain_db);
        self.qs[band] = sanitize_q(q);
        self.refresh_band(band, sample_rate);
    }

    /// Apply the dynamic EQ target gains without touching the stored values.
    pub fn set_dynamic_gains(&mut self, gains: &[f32; 31], sample_rate: f32) {
        for band in 0..31 {
            let g = sanitize_dynamic_gain(gains[band]);
            self.filters[band].set_params(
                BiquadKind::Peaking,
                EQ_FREQUENCIES[band],
                self.qs[band],
                g,
                sample_rate,
            );
            self.active[band] = g.abs() > 1e-6;
        }
    }

    fn refresh_band(&mut self, band: usize, sample_rate: f32) {
        if band >= 31 {
            return;
        }
        let gain = self.gains[band];
        self.filters[band].set_params(
            BiquadKind::Peaking,
            EQ_FREQUENCIES[band],
            self.qs[band],
            gain,
            sample_rate,
        );
        self.active[band] = gain.abs() > 1e-6;
    }

    /// Process a stereo block in place.
    pub fn process_block(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        for i in 0..n {
            let mut l = left[i];
            let mut r = right[i];
            for band in 0..31 {
                if self.active[band] {
                    l = self.filters[band].process(0, l);
                    r = self.filters[band].process(1, r);
                }
            }
            left[i] = l;
            right[i] = r;
        }
    }

    /// Process one mono sample on channel ch.
    pub fn process_mono(&mut self, ch: usize, x: f32) -> f32 {
        let mut v = x;
        for band in 0..31 {
            if self.active[band] {
                v = self.filters[band].process(ch, v);
            }
        }
        v
    }

    /// Combined magnitude in dB at freq_hz.
    pub fn magnitude_db(&self, freq_hz: f32, sample_rate: f32) -> f64 {
        let mut sum = 0.0_f64;
        for band in 0..31 {
            if self.active[band] {
                sum += self.filters[band].magnitude_db_at(freq_hz, sample_rate);
            }
        }
        sum
    }

    /// Clear filter state.
    pub fn reset(&mut self) {
        for band in 0..31 {
            self.filters[band].reset();
        }
    }

    /// True when every band is flat.
    pub fn is_flat(&self) -> bool {
        !self.active.iter().any(|a| *a)
    }
}

fn sanitize_gain(gain_db: f32) -> f32 {
    if gain_db.is_finite() {
        gain_db.clamp(GAIN_MIN, GAIN_MAX)
    } else {
        0.0
    }
}

/// Dynamic EQ targets can cut down to -40 dB (spec §7); only the static
/// sliders are limited to ±6 dB.
fn sanitize_dynamic_gain(gain_db: f32) -> f32 {
    if gain_db.is_finite() {
        gain_db.clamp(-40.0, GAIN_MAX)
    } else {
        0.0
    }
}

fn sanitize_q(q: f32) -> f32 {
    if q.is_finite() {
        q.clamp(Q_MIN, Q_MAX)
    } else {
        Q_DEFAULT
    }
}

/// The complete EQ stage: channel routing plus the optional linear-phase FIR.
pub struct EqProcessor {
    sample_rate: f32,
    config: EqConfig,
    stereo: EqBandChain,
    left: EqBandChain,
    right: EqBandChain,
    mid: EqBandChain,
    side: EqBandChain,
    linear: Option<LinearPhaseEq>,
    compensation: f32,
    bypass: bool,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl EqProcessor {
    /// Build a flat stereo EQ stage.
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let cfg = EqConfig::default();
        Self {
            sample_rate: sr,
            config: cfg,
            stereo: EqBandChain::new(sr),
            left: EqBandChain::new(sr),
            right: EqBandChain::new(sr),
            mid: EqBandChain::new(sr),
            side: EqBandChain::new(sr),
            linear: None,
            compensation: 1.0,
            bypass: false,
            scratch_l: vec![0.0; 8192],
            scratch_r: vec![0.0; 8192],
        }
    }

    /// Apply a full configuration snapshot.
    pub fn configure(&mut self, cfg: &EqConfig) {
        let sr = self.sample_rate;
        let prev = self.config;
        self.config = *cfg;
        let bypass = !cfg.enabled || cfg.bypassed;
        self.bypass = bypass;
        if bypass {
            self.linear = None;
            self.compensation = 1.0;
            return;
        }
        if cfg.linear_phase && !cfg.mid_side {
            let gains = if cfg.mode == ChannelMode::Independent {
                &cfg.left_gains
            } else {
                &cfg.gains
            };
            let right = if cfg.mode == ChannelMode::Independent {
                Some(&cfg.right_gains)
            } else {
                None
            };
            let need_rebuild = self.linear.is_none()
                || prev.linear_phase != cfg.linear_phase
                || prev.mid_side != cfg.mid_side
                || prev.mode != cfg.mode
                || prev.gains != cfg.gains
                || prev.qs != cfg.qs
                || prev.left_gains != cfg.left_gains
                || prev.right_gains != cfg.right_gains;
            if need_rebuild {
                match &mut self.linear {
                    Some(lp) => lp.update(gains, &cfg.qs, &cfg.gains, right),
                    None => {
                        self.linear =
                            Some(LinearPhaseEq::new(sr, gains, &cfg.qs, &cfg.gains, right))
                    }
                }
            }
            self.compensation = self
                .linear
                .as_ref()
                .map(|l| l.compensation())
                .unwrap_or(1.0);
            for band in 0..31 {
                self.stereo.filters[band].set_params(
                    BiquadKind::Peaking,
                    EQ_FREQUENCIES[band],
                    cfg.qs[band].clamp(Q_MIN, Q_MAX),
                    0.0,
                    sr,
                );
                self.stereo.active[band] = false;
                self.stereo.gains[band] = 0.0;
            }
            return;
        }
        if cfg.linear_phase && cfg.mid_side {
            tracing::warn!("线性相位与 M/S 模式不兼容（卷积会破坏 M/S 解码），跳过线性相位插入");
        }
        self.linear = None;
        self.compensation = 1.0;
        self.stereo.set_gains(&cfg.gains, sr);
        self.stereo.set_qs(&cfg.qs, sr);
        self.left.set_gains(&cfg.left_gains, sr);
        self.left.set_qs(&cfg.left_qs, sr);
        self.right.set_gains(&cfg.right_gains, sr);
        self.right.set_qs(&cfg.right_qs, sr);
        self.mid.set_gains(&cfg.mid_gains, sr);
        self.side.set_gains(&cfg.side_gains, sr);
        self.mid.set_qs(&cfg.qs, sr);
        self.side.set_qs(&cfg.qs, sr);
    }

    /// Dynamic EQ target gains (base gains are always the stereo array, a
    /// plugin quirk; the active chains all receive the same targets).
    pub fn set_dynamic_gains(&mut self, gains: &[f32; 31]) {
        if self.bypass {
            return;
        }
        if self.linear.is_some() {
            return;
        }
        let sr = self.sample_rate;
        match self.effective_mode() {
            ChannelMode::Independent => {
                self.left.set_dynamic_gains(gains, sr);
                self.right.set_dynamic_gains(gains, sr);
            }
            _ if self.config.mid_side => {
                self.mid.set_dynamic_gains(gains, sr);
                self.side.set_dynamic_gains(gains, sr);
            }
            _ => self.stereo.set_dynamic_gains(gains, sr),
        }
    }

    /// Restore the static gains after dynamic EQ is switched off.
    pub fn clear_dynamic_gains(&mut self) {
        let cfg = self.config;
        let sr = self.sample_rate;
        self.stereo.set_gains(&cfg.gains, sr);
        if cfg.mode == ChannelMode::Independent {
            self.left.set_gains(&cfg.left_gains, sr);
            self.right.set_gains(&cfg.right_gains, sr);
        }
        if cfg.mid_side {
            self.mid.set_gains(&cfg.mid_gains, sr);
            self.side.set_gains(&cfg.side_gains, sr);
        }
    }

    /// Mode after applying the plugin's priority order.
    pub fn effective_mode(&self) -> ChannelMode {
        if self.config.mid_side {
            ChannelMode::Stereo
        } else {
            self.config.mode
        }
    }

    /// Process a stereo block in place.
    pub fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        if self.bypass || !self.config.enabled {
            return;
        }
        if self.linear.is_some() {
            let mut off = 0;
            while off < n {
                let chunk = (n - off).min(self.scratch_l.len());
                {
                    let dst_l = &mut self.scratch_l[..chunk];
                    let dst_r = &mut self.scratch_r[..chunk];
                    if let Some(lp) = &mut self.linear {
                        lp.process_block(
                            &left[off..off + chunk],
                            &right[off..off + chunk],
                            dst_l,
                            dst_r,
                        );
                    }
                }
                let gain = self.compensation;
                for i in 0..chunk {
                    left[off + i] = self.scratch_l[i] * gain;
                    right[off + i] = self.scratch_r[i] * gain;
                }
                off += chunk;
            }
            return;
        }
        if self.config.mid_side {
            for i in 0..n {
                let mid = 0.5 * (left[i] + right[i]);
                let side = 0.5 * (left[i] - right[i]);
                let m = self.mid.process_mono(0, mid);
                let s = self.side.process_mono(0, side);
                left[i] = m + s;
                right[i] = m - s;
            }
            return;
        }
        match self.config.mode {
            ChannelMode::Stereo => self.stereo.process_block(&mut left[..n], &mut right[..n]),
            ChannelMode::Left => {
                // Only the left input reaches the chain; the right channel is
                // unconnected, so its filter state must not advance either.
                for i in 0..n {
                    left[i] = self.stereo.process_mono(0, left[i]);
                    right[i] = 0.0;
                }
            }
            ChannelMode::Right => {
                for i in 0..n {
                    right[i] = self.stereo.process_mono(1, right[i]);
                    left[i] = 0.0;
                }
            }
            ChannelMode::Independent => {
                for i in 0..n {
                    left[i] = self.left.process_mono(0, left[i]);
                    right[i] = self.right.process_mono(1, right[i]);
                }
            }
        }
    }

    /// Latency added by the stage in frames.
    pub fn latency_frames(&self) -> u32 {
        if self.linear.is_some() {
            LINEAR_PHASE_GROUP_DELAY as u32
        } else {
            0
        }
    }

    /// Compensation gain currently applied (1.0 unless linear phase).
    pub fn compensation(&self) -> f32 {
        self.compensation
    }

    /// True when the linear-phase FIR is active.
    pub fn linear_phase_active(&self) -> bool {
        self.linear.is_some()
    }

    /// Read-only view of the stereo chain (tests / metering).
    pub fn stereo_chain(&self) -> &EqBandChain {
        &self.stereo
    }

    /// Read-only view of the mid chain.
    pub fn mid_chain(&self) -> &EqBandChain {
        &self.mid
    }

    /// Sample rate of the stage.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// Clear all filter and convolution state.
    pub fn reset(&mut self) {
        self.stereo.reset();
        self.left.reset();
        self.right.reset();
        self.mid.reset();
        self.side.reset();
        if let Some(lp) = &mut self.linear {
            lp.reset();
        }
    }

    /// Rebuild for a new sample rate (cold path; allocates).
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        if (sr - self.sample_rate).abs() < 0.5 {
            return;
        }
        let cfg = self.config;
        *self = Self::new(sr);
        self.configure(&cfg);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn sine(n: usize, freq: f32, sr: f32, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr).sin())
            .collect()
    }

    fn chain_db(gains: &[f32; 31], probe: f32, sr: f32) -> f64 {
        let mut chain = EqBandChain::new(sr);
        chain.set_gains(gains, sr);
        chain.magnitude_db(probe, sr)
    }

    #[test]
    fn peaking_band_hits_its_gain_at_center() {
        let mut gains = [0.0_f32; 31];
        gains[17] = 6.0;
        let measured = chain_db(&gains, 1000.0, 48_000.0);
        assert!((measured - 6.0).abs() < 0.01, "band gain {measured}");
        let off_center = chain_db(&gains, 20.0, 48_000.0);
        assert!(off_center.abs() < 0.01);
    }

    #[test]
    fn left_mode_mutes_the_right_channel() {
        let mut eq = EqProcessor::new(48_000.0);
        let mut cfg = EqConfig::default();
        cfg.mode = ChannelMode::Left;
        cfg.gains[0] = 6.0;
        eq.configure(&cfg);
        let mut l = vec![0.5_f32; 128];
        let mut r = vec![0.5_f32; 128];
        eq.process(&mut l, &mut r);
        assert!(r.iter().all(|v| *v == 0.0));
        assert!(l.iter().any(|v| (*v - 0.5).abs() > 1e-4));
    }

    #[test]
    fn independent_mode_uses_separate_gain_sets() {
        let mut eq = EqProcessor::new(48_000.0);
        let cfg = EqConfig {
            mode: ChannelMode::Independent,
            left_gains: [6.0; 31],
            right_gains: [0.0; 31],
            ..EqConfig::default()
        };
        eq.configure(&cfg);
        let sr = 48_000.0;
        let mut l = sine(2048, 1000.0, sr, 0.1);
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        let peak_l = l.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        let peak_r = r.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(peak_l > peak_r * 1.5, "left {peak_l} right {peak_r}");
    }

    #[test]
    fn mid_side_encode_decode_is_transparent_when_flat() {
        let mut eq = EqProcessor::new(48_000.0);
        let cfg = EqConfig {
            mid_side: true,
            ..EqConfig::default()
        };
        eq.configure(&cfg);
        let mut l = vec![0.2_f32, -0.4, 0.6, 0.0];
        let mut r = vec![0.1_f32, 0.3, -0.2, 0.5];
        let (l0, r0) = (l.clone(), r.clone());
        eq.process(&mut l, &mut r);
        for i in 0..l.len() {
            assert!((l[i] - l0[i]).abs() < 1e-6 && (r[i] - r0[i]).abs() < 1e-6);
        }
    }

    #[test]
    fn disabled_eq_is_a_passthrough() {
        let mut eq = EqProcessor::new(48_000.0);
        let cfg = EqConfig {
            enabled: false,
            gains: [6.0; 31],
            ..EqConfig::default()
        };
        eq.configure(&cfg);
        let mut l = vec![0.3_f32; 64];
        let mut r = vec![-0.2_f32; 64];
        let (l0, r0) = (l.clone(), r.clone());
        eq.process(&mut l, &mut r);
        assert_eq!(l, l0);
        assert_eq!(r, r0);
    }

    #[test]
    fn linear_phase_bypasses_biquad_gains_and_reports_latency() {
        let mut eq = EqProcessor::new(48_000.0);
        let mut cfg = EqConfig::default();
        cfg.linear_phase = true;
        cfg.gains[17] = 6.0;
        eq.configure(&cfg);
        assert!(eq.linear_phase_active());
        assert_eq!(eq.latency_frames(), 2048);
        assert!(eq.stereo_chain().is_flat());
        let comp = eq.compensation();
        assert!((0.85..=1.0).contains(&comp), "comp {comp}");
    }

    #[test]
    fn linear_phase_is_refused_in_mid_side() {
        let mut eq = EqProcessor::new(48_000.0);
        let mut cfg = EqConfig::default();
        cfg.linear_phase = true;
        cfg.mid_side = true;
        cfg.mid_gains[17] = 6.0;
        eq.configure(&cfg);
        assert!(!eq.linear_phase_active());
        assert_eq!(eq.latency_frames(), 0);
        assert!(!eq.mid_chain().is_flat());
    }

    #[test]
    fn dynamic_gains_replace_static_band_gains() {
        let mut eq = EqProcessor::new(48_000.0);
        let mut cfg = EqConfig::default();
        cfg.gains[17] = 3.0;
        eq.configure(&cfg);
        let mut target = cfg.gains;
        target[17] = -6.0;
        eq.set_dynamic_gains(&target);
        assert!((eq.stereo_chain().magnitude_db(1000.0, 48_000.0) + 6.0).abs() < 0.01);
        eq.clear_dynamic_gains();
        assert!((eq.stereo_chain().magnitude_db(1000.0, 48_000.0) - 3.0).abs() < 0.01);
    }

    #[test]
    fn dynamic_gains_cut_deeper_than_the_static_six_db_limit() {
        let mut eq = EqProcessor::new(48_000.0);
        eq.configure(&EqConfig::default());
        let mut target = [0.0_f32; 31];
        target[17] = -21.0;
        eq.set_dynamic_gains(&target);
        let measured = eq.stereo_chain().magnitude_db(1000.0, 48_000.0);
        assert!(
            (measured + 21.0).abs() < 0.1,
            "dynamic target must not be clamped to -6 dB: measured {measured}"
        );
    }

    #[test]
    fn reset_clears_filter_history() {
        let mut eq = EqProcessor::new(48_000.0);
        let mut cfg = EqConfig::default();
        cfg.gains[17] = 3.0;
        eq.configure(&cfg);
        let mut l = vec![0.5_f32; 256];
        let mut r = l.clone();
        eq.process(&mut l, &mut r);
        eq.reset();
        let mut l2 = vec![0.0_f32; 16];
        let mut r2 = vec![0.0_f32; 16];
        eq.process(&mut l2, &mut r2);
        assert!(l2.iter().all(|v| v.abs() < 1e-12));
        assert!(r2.iter().all(|v| v.abs() < 1e-12));
    }
}
