//! Dynamic EQ: a 4096-point analyser on the EQ output feeding per-band gain
//! targets.
//!
//! The plugin runs this loop at 30 Hz (requestAnimationFrame), reads the
//! analyser magnitude at each band's centre bin and, when the level is above
//! the threshold, reduces that band by
//!
//!   reduction = (level - threshold) * (ratio - 1) / ratio
//!   target    = max(-40, base_gain - reduction)
//!
//! Base gains are always the stereo current gains (a quirk: even in
//! independent or mid/side mode), and attack/release are cosmetic because the
//! gain always glides with a fixed setTargetAtTime time constant of 0.03 s.
//! This module reproduces that: targets update every 1/30 s, gains follow the
//! exponential setTargetAtTime curve, and the caller pushes the resulting
//! gains into the active EQ chains.

#![allow(clippy::needless_range_loop)]
use mm_core::EQ_FREQUENCIES;
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::Arc;

/// Analyser FFT size used by the plugin.
pub const DYNAMIC_EQ_FFT: usize = 4096;

/// Analyser smoothing time constant.
pub const DYNAMIC_EQ_SMOOTHING: f32 = 0.6;

/// Control-rate hop in seconds (30 Hz).
pub const DYNAMIC_EQ_HOP_SECONDS: f32 = 1.0 / 30.0;

/// Gain glide time constant (setTargetAtTime tau).
pub const DYNAMIC_EQ_TAU: f32 = 0.03;

/// Dynamic EQ analyser and gain computer.
pub struct DynamicEq {
    sample_rate: f32,
    fft_size: usize,
    hop: usize,
    hop_count: usize,
    history: Vec<f32>,
    pos: usize,
    filled: usize,
    window: Vec<f32>,
    time: Vec<Complex32>,
    spectrum: Vec<Complex32>,
    scratch: Vec<Complex32>,
    smoothed: Vec<f32>,
    bins_db: Vec<f32>,
    gains: [f32; 31],
    targets: [f32; 31],
    base: [f32; 31],
    started: bool,
    enabled: bool,
    threshold: f32,
    ratio: f32,
    fft: Arc<dyn Fft<f32>>,
}

impl DynamicEq {
    /// Build the analyser for a sample rate.
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let fft_size = DYNAMIC_EQ_FFT;
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(fft_size);
        let scratch_len = fft.get_inplace_scratch_len();
        let window: Vec<f32> = (0..fft_size)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / fft_size as f32).cos())
            .collect();
        let hop = ((sr * DYNAMIC_EQ_HOP_SECONDS).round() as usize).max(1);
        Self {
            sample_rate: sr,
            fft_size,
            hop,
            hop_count: 0,
            history: vec![0.0; fft_size],
            pos: 0,
            filled: 0,
            window,
            time: vec![Complex32::new(0.0, 0.0); fft_size],
            spectrum: vec![Complex32::new(0.0, 0.0); fft_size],
            scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
            smoothed: vec![0.0; fft_size / 2 + 1],
            bins_db: vec![-120.0; fft_size / 2 + 1],
            gains: [0.0; 31],
            targets: [0.0; 31],
            base: [0.0; 31],
            started: false,
            enabled: false,
            threshold: -30.0,
            ratio: 6.0,
            fft,
        }
    }

    /// Apply the dynamic EQ settings and the current stereo base gains.
    pub fn configure(
        &mut self,
        enabled: bool,
        threshold: f32,
        ratio: f32,
        base: &[f32; 31],
        sample_rate: f32,
    ) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        if (sr - self.sample_rate).abs() > 0.5 {
            *self = Self::new(sr);
        }
        let was_enabled = self.enabled;
        self.enabled = enabled;
        self.threshold = if threshold.is_finite() {
            threshold.clamp(-60.0, 0.0)
        } else {
            -30.0
        };
        self.ratio = if ratio.is_finite() {
            ratio.clamp(1.0, 20.0)
        } else {
            6.0
        };
        self.base = *base;
        // A disabled detector holds the base curve; switching it on starts
        // from that curve and then glides (setTargetAtTime semantics).
        if !enabled || !was_enabled {
            self.gains = *base;
            self.targets = *base;
        }
        self.started = self.started || enabled;
    }

    /// True when dynamic EQ is engaged.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Push a stereo block into the analyser. When the 1/30 s hop elapses the
    /// band targets are recomputed.
    pub fn push(&mut self, left: &[f32], right: &[f32]) {
        if !self.enabled {
            return;
        }
        let n = left.len().min(right.len());
        for i in 0..n {
            let mono = 0.5 * (left[i] + right[i]);
            if mono.is_finite() {
                self.history[self.pos] = mono;
            }
            self.pos = (self.pos + 1) % self.fft_size;
            if self.filled < self.fft_size {
                self.filled += 1;
            }
            self.hop_count += 1;
            if self.hop_count >= self.hop {
                self.hop_count = 0;
                self.analyse();
            }
        }
    }

    fn analyse(&mut self) {
        if self.filled == 0 {
            return;
        }
        // The analyser window is zero-padded before the graph has produced a
        // full FFT worth of samples: the newest filled frames sit at the end
        // of the window, exactly like a WebAudio AnalyserNode reading its
        // partially filled time-domain buffer.
        let valid_from = self.fft_size.saturating_sub(self.filled);
        for i in 0..self.fft_size {
            let idx = (self.pos + i) % self.fft_size;
            let s = if i >= valid_from {
                self.history[idx]
            } else {
                0.0
            };
            self.time[i] = Complex32::new(s * self.window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.time, &mut self.scratch);
        self.spectrum.copy_from_slice(&self.time);
        let norm = 2.0 / self.fft_size as f32;
        let bins = self.smoothed.len();
        for k in 0..bins {
            let mag = self.spectrum[k].norm() * norm;
            self.smoothed[k] =
                DYNAMIC_EQ_SMOOTHING * self.smoothed[k] + (1.0 - DYNAMIC_EQ_SMOOTHING) * mag;
            self.bins_db[k] = 20.0 * self.smoothed[k].max(1e-9).log10();
        }
        let bin_hz = self.sample_rate / self.fft_size as f32;
        for band in 0..31 {
            let center = (EQ_FREQUENCIES[band] / bin_hz).round() as usize;
            let base = self.base[band];
            self.targets[band] = if center < bins && center > 0 {
                let level = self.bins_db[center];
                if level > self.threshold {
                    let over = level - self.threshold;
                    let reduction = over * (self.ratio - 1.0) / self.ratio;
                    (base - reduction).max(-40.0)
                } else {
                    base
                }
            } else {
                base
            };
        }
    }

    /// Advance the setTargetAtTime glide by samples frames.
    ///
    /// Returns true when any band moved enough to justify a coefficient
    /// refresh. Callers should step in small chunks (32 frames) to match
    /// AudioParam automation closely.
    pub fn glide(&mut self, samples: usize) -> bool {
        if !self.enabled {
            return false;
        }
        let n = samples.max(1) as f32;
        let alpha = (-n / (DYNAMIC_EQ_TAU * self.sample_rate)).exp();
        let mut changed = false;
        for band in 0..31 {
            let next = self.targets[band] + (self.gains[band] - self.targets[band]) * alpha;
            if (next - self.gains[band]).abs() > 1e-4 {
                changed = true;
            }
            self.gains[band] = next;
        }
        changed
    }

    /// Current glided band gains.
    pub fn gains(&self) -> &[f32; 31] {
        &self.gains
    }

    /// Latest smoothed analyser magnitudes in dBFS.
    pub fn bins_db(&self) -> &[f32] {
        &self.bins_db
    }

    /// Control-rate hop size in samples.
    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Sample rate of the analyser.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// Clear history, targets and gains.
    pub fn reset(&mut self) {
        for v in self.history.iter_mut() {
            *v = 0.0;
        }
        for v in self.smoothed.iter_mut() {
            *v = 0.0;
        }
        for v in self.bins_db.iter_mut() {
            *v = -120.0;
        }
        self.pos = 0;
        self.filled = 0;
        self.hop_count = 0;
        self.gains = self.base;
        self.targets = self.base;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn tone(n: usize, freq: f32, amp: f32, sr: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * PI * freq * i as f32 / sr).sin())
            .collect()
    }

    fn settle(eq: &mut DynamicEq, left: &[f32], right: &[f32], base: &[f32; 31]) -> [f32; 31] {
        let n = left.len();
        let step = eq.hop();
        let mut off = 0;
        while off < n {
            let chunk = (n - off).min(step);
            eq.push(&left[off..off + chunk], &right[off..off + chunk]);
            eq.glide(chunk);
            off += chunk;
        }
        let mut out = [0.0_f32; 31];
        out.copy_from_slice(eq.gains());
        let _ = base;
        out
    }

    #[test]
    fn loud_tone_reduces_only_its_own_band() {
        let sr = 48_000.0;
        let base = [0.0_f32; 31];
        let mut eq = DynamicEq::new(sr);
        eq.configure(true, -30.0, 4.0, &base, sr);
        let l = tone(24_000, 1000.0, 1.0, sr);
        let r = l.clone();
        let gains = settle(&mut eq, &l, &r, &base);
        let band = 17; // 1000 Hz
        assert!(gains[band] < -3.0, "1000 Hz band gain {}", gains[band]);
        assert!(gains[0].abs() < 1e-3, "20 Hz band gain {}", gains[0]);
        assert!(gains[30].abs() < 1e-3, "20 kHz band gain {}", gains[30]);
    }

    #[test]
    fn quiet_tone_stays_at_the_base_gain() {
        let sr = 48_000.0;
        let mut base = [0.0_f32; 31];
        base[17] = 2.0;
        let mut eq = DynamicEq::new(sr);
        eq.configure(true, -20.0, 4.0, &base, sr);
        let l = tone(24_000, 1000.0, 0.001, sr);
        let r = l.clone();
        let gains = settle(&mut eq, &l, &r, &base);
        for band in 0..31 {
            assert!(
                (gains[band] - base[band]).abs() < 1e-3,
                "band {band}: {}",
                gains[band]
            );
        }
    }

    #[test]
    fn disabled_dynamic_eq_never_moves_gains() {
        let sr = 48_000.0;
        let base = [1.0_f32; 31];
        let mut eq = DynamicEq::new(sr);
        eq.configure(false, -60.0, 20.0, &base, sr);
        let l = tone(4096, 1000.0, 1.0, sr);
        eq.push(&l, &l);
        assert!(!eq.glide(32));
        assert_eq!(eq.gains(), &base);
    }

    #[test]
    fn gains_glide_with_a_30ms_time_constant() {
        let sr = 48_000.0;
        let mut base = [0.0_f32; 31];
        base[17] = 6.0;
        let mut eq = DynamicEq::new(sr);
        eq.configure(true, -60.0, 20.0, &base, sr);
        let l = tone(24_000, 1000.0, 1.0, sr);
        eq.push(&l, &l);
        assert!(eq.gains()[17] > 5.9);
        for _ in 0..20 {
            eq.glide(32);
        }
        let after = eq.gains()[17];
        assert!(after < 5.9, "gain after glide {after}");
        assert!(after > -40.0);
    }

    #[test]
    fn hop_is_one_thirtieth_of_a_second() {
        let eq = DynamicEq::new(48_000.0);
        assert_eq!(eq.hop(), 1600);
        assert_eq!(eq.bins_db().len(), DYNAMIC_EQ_FFT / 2 + 1);
    }

    #[test]
    fn first_analysis_uses_the_partially_filled_window() {
        let sr = 48_000.0;
        let base = [0.0_f32; 31];
        let mut eq = DynamicEq::new(sr);
        eq.configure(true, -60.0, 20.0, &base, sr);
        let l = tone(1600, 1000.0, 0.5, sr);
        eq.push(&l, &l);
        let bin = (1000.0_f32 / (sr / DYNAMIC_EQ_FFT as f32)).round() as usize;
        assert!(
            eq.bins_db()[bin] > -80.0,
            "first partial window should see the tone, got {} dB",
            eq.bins_db()[bin]
        );
    }
}
