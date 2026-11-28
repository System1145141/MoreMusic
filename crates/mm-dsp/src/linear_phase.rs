//! The plugin's linear-phase equalizer (4096-tap FIR).
//!
//! Reproduces generateLinearPhaseImpulse exactly:
//!
//! * 4096-point spectrum, bins 0..=2048 with
//!   gain *= 10^(gain_b/20 * exp(-dist^2 * 2)) for |dist| < 3 where
//!   dist = (log10(max(20,f)) - log10(fc)) / (log10(2) / max(0.1,Q) / 2).
//! * conjugate mirror for bins 2049..4096, inverse FFT with 1/n.
//! * rotate by 2048 samples, 40-point cosine taper at both ends
//!   (taperLen = min(64, floor(4096 * 0.01)) = 40 in the plugin source).
//!
//! The plugin routes the impulse through two ConvolverNodes (left and right,
//! normalize = false); the FIR itself carries a 2048-frame group delay and the
//! overlap-save convolver used here adds no further delay, so
//! latency_frames() = 2048.
//!
//! Linear phase is refused while mid/side mode is active, exactly like the
//! plugin (insertLinearPhaseConvolver early-returns).

#![allow(clippy::manual_memcpy)]
#![allow(clippy::needless_range_loop)]
use crate::convolver::OverlapSaveConvolver;
use mm_core::EQ_FREQUENCIES;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex32;
use std::f64::consts::{LOG10_2, PI};

/// FFT / impulse length used by the plugin.
pub const LINEAR_PHASE_TAPS: usize = 4096;

/// Half length: the impulse is rotated by this much and the FIR group delay.
pub const LINEAR_PHASE_GROUP_DELAY: usize = 2048;

/// Cosine taper length: min(64, floor(4096 * 0.01)).
pub const LINEAR_PHASE_TAPER: usize = 40;

/// FFT size used by the overlap-save convolver (4096 taps + 4096 block).
pub const LINEAR_PHASE_FFT: usize = 8192;

/// Largest block the convolver accepts in one call.
pub const LINEAR_PHASE_MAX_BLOCK: usize = LINEAR_PHASE_FFT - LINEAR_PHASE_TAPS + 1;

/// A generated linear-phase kernel plus the plugin's normalisation helpers.
#[derive(Debug, Clone)]
pub struct LinearPhaseKernel {
    /// 4096 taps, already rotated and tapered.
    pub taps: Vec<f32>,
    /// max(abs(tap)), floored at 1.0 like _moekoePeakAmplitude.
    pub peak_amp: f32,
    /// RMS of the taps, floored at 1.0 like _moekoeRMS.
    pub rms: f32,
}

/// Build the 4096-tap linear-phase impulse for a set of band gains.
///
/// The Q array is always the stereo currentQValues in the plugin, even in
/// independent mode; callers pass it explicitly.
pub fn build_kernel(gains: &[f32; 31], qs: &[f32; 31], sample_rate: f32) -> LinearPhaseKernel {
    let n = LINEAR_PHASE_TAPS;
    let half = n / 2;
    let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        48_000.0
    };
    let mut spec = vec![Complex32::new(0.0, 0.0); n];
    for i in 0..=half {
        let freq = (i as f32 / n as f32) * sr;
        let mut gain_linear = 1.0_f64;
        for b in 0..EQ_FREQUENCIES.len() {
            let gain = gains[b];
            if gain == 0.0 {
                continue;
            }
            let log_freq = (freq.max(20.0) as f64).log10();
            let log_center = (EQ_FREQUENCIES[b] as f64).log10();
            let log_bw = LOG10_2 / (qs[b].max(0.1) as f64);
            let half_log_bw = log_bw / 2.0;
            let dist = (log_freq - log_center) / half_log_bw;
            if dist > -3.0 && dist < 3.0 {
                let weight = (-dist * dist * 2.0).exp();
                gain_linear *= 10.0_f64.powf(gain as f64 / 20.0 * weight);
            }
        }
        spec[i] = Complex32::new(gain_linear as f32, 0.0);
    }
    for i in (half + 1)..n {
        spec[i] = spec[n - i].conj();
    }
    let mut planner = FftPlanner::new();
    let ifft = planner.plan_fft_inverse(n);
    ifft.process(&mut spec);
    let mut taps = vec![0.0_f32; n];
    let mut peak = 0.0_f32;
    let mut rms_sum = 0.0_f64;
    let taper = LINEAR_PHASE_TAPER;
    for (i, slot) in taps.iter_mut().enumerate() {
        let src = (i + half) % n;
        let mut v = spec[src].re / n as f32;
        if i < taper {
            v *= 0.5 * (1.0 - (PI * i as f64 / taper as f64).cos() as f32);
        } else if i >= n - taper {
            v *= 0.5 * (1.0 - (PI * (n - 1 - i) as f64 / taper as f64).cos() as f32);
        }
        *slot = v;
        peak = peak.max(v.abs());
        rms_sum += (v as f64) * (v as f64);
    }
    let rms = (rms_sum / n as f64).sqrt() as f32;
    LinearPhaseKernel {
        taps,
        peak_amp: if peak > 0.001 { peak } else { 1.0 },
        rms: if rms > 0.0001 { rms } else { 1.0 },
    }
}

/// Compensation gain for a kernel.
///
/// The plugin checks the *stereo* currentGains array (never leftGains) for any
/// band above 0.01 dB and only compensates when peakAmp > 2.0, flooring the
/// result at 0.85.
pub fn compensation_gain(peak_amp: f32, stereo_gains: &[f32; 31]) -> f32 {
    let has_gain = stereo_gains.iter().any(|g| g.abs() > 0.01);
    if has_gain && peak_amp > 2.0 {
        (1.0 / peak_amp.sqrt()).max(0.85)
    } else {
        1.0
    }
}

/// Linear-phase EQ stage: two overlap-save convolvers with per-channel kernels.
pub struct LinearPhaseEq {
    sample_rate: f32,
    kernel: LinearPhaseKernel,
    compensation: f32,
    conv_l: OverlapSaveConvolver,
    conv_r: OverlapSaveConvolver,
    scratch_l: Vec<f32>,
    scratch_r: Vec<f32>,
}

impl LinearPhaseEq {
    /// Build the stage for a sample rate and gain set.
    pub fn new(
        sample_rate: f32,
        gains: &[f32; 31],
        qs: &[f32; 31],
        stereo_gains: &[f32; 31],
        right_gains: Option<&[f32; 31]>,
    ) -> Self {
        let kernel = build_kernel(gains, qs, sample_rate);
        let compensation = compensation_gain(kernel.peak_amp, stereo_gains);
        let right = right_gains
            .map(|g| build_kernel(g, qs, sample_rate))
            .unwrap_or_else(|| kernel.clone());
        Self {
            sample_rate,
            compensation,
            conv_l: OverlapSaveConvolver::new(&kernel.taps, LINEAR_PHASE_FFT),
            conv_r: OverlapSaveConvolver::new(&right.taps, LINEAR_PHASE_FFT),
            kernel,
            scratch_l: vec![0.0; LINEAR_PHASE_MAX_BLOCK],
            scratch_r: vec![0.0; LINEAR_PHASE_MAX_BLOCK],
        }
    }

    /// Rebuild both kernels after a gain/Q change.
    pub fn update(
        &mut self,
        gains: &[f32; 31],
        qs: &[f32; 31],
        stereo_gains: &[f32; 31],
        right_gains: Option<&[f32; 31]>,
    ) {
        let kernel = build_kernel(gains, qs, self.sample_rate);
        self.compensation = compensation_gain(kernel.peak_amp, stereo_gains);
        self.conv_l = OverlapSaveConvolver::new(&kernel.taps, LINEAR_PHASE_FFT);
        let right = right_gains
            .map(|g| build_kernel(g, qs, self.sample_rate))
            .unwrap_or_else(|| kernel.clone());
        self.conv_r = OverlapSaveConvolver::new(&right.taps, LINEAR_PHASE_FFT);
        self.kernel = kernel;
    }

    /// Current compensation gain applied after the convolvers.
    pub fn compensation(&self) -> f32 {
        self.compensation
    }

    /// Peak amplitude of the left/primary impulse.
    pub fn peak_amp(&self) -> f32 {
        self.kernel.peak_amp
    }

    /// RMS of the left/primary impulse.
    pub fn rms(&self) -> f32 {
        self.kernel.rms
    }

    /// Group delay of the FIR in frames.
    pub fn latency_frames(&self) -> u32 {
        LINEAR_PHASE_GROUP_DELAY as u32
    }

    /// A copy of the generated taps (tests / diagnostics).
    pub fn taps(&self) -> &[f32] {
        &self.kernel.taps
    }

    /// Linear phase cannot be used in mid/side mode (the plugin refuses it).
    pub fn allows_mid_side() -> bool {
        false
    }

    /// Convolve one block. All slices must have the same length (<= 4097).
    pub fn process_block(
        &mut self,
        left: &[f32],
        right: &[f32],
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) {
        let n = left
            .len()
            .min(right.len())
            .min(out_l.len())
            .min(out_r.len());
        let mut off = 0;
        while off < n {
            let chunk = (n - off).min(LINEAR_PHASE_MAX_BLOCK);
            let src_l = &left[off..off + chunk];
            let src_r = &right[off..off + chunk];
            let dst_l = &mut self.scratch_l[..chunk];
            let dst_r = &mut self.scratch_r[..chunk];
            self.conv_l.process(src_l, dst_l);
            self.conv_r.process(src_r, dst_r);
            for i in 0..chunk {
                out_l[off + i] = dst_l[i];
                out_r[off + i] = dst_r[i];
            }
            off += chunk;
        }
    }

    /// Clear both convolution histories.
    pub fn reset(&mut self) {
        self.conv_l.reset();
        self.conv_r.reset();
    }

    /// Sample rate the kernels were built for.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::field_reassign_with_default)]
    use super::*;

    fn zero() -> [f32; 31] {
        [0.0; 31]
    }

    fn ones() -> [f32; 31] {
        [1.4; 31]
    }

    #[test]
    fn flat_kernel_is_unit_impulse_at_group_delay() {
        let k = build_kernel(&zero(), &ones(), 48_000.0);
        assert_eq!(k.taps.len(), LINEAR_PHASE_TAPS);
        let peak_idx = k
            .taps
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1.abs()
                    .partial_cmp(&b.1.abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);
        assert_eq!(peak_idx, LINEAR_PHASE_GROUP_DELAY);
        assert!(
            (k.taps[peak_idx] - 1.0).abs() < 1e-3,
            "peak {}",
            k.taps[peak_idx]
        );
        assert!((k.peak_amp - 1.0).abs() < 1e-3);
        for (i, v) in k.taps.iter().enumerate() {
            if i.abs_diff(LINEAR_PHASE_GROUP_DELAY) > 2 {
                assert!(v.abs() < 1e-4, "tap {i} = {v}");
            }
        }
    }

    #[test]
    fn kernel_response_hits_the_band_gain() {
        let mut gains = zero();
        gains[17] = 6.0; // 1000 Hz
        let qs = ones();
        let k = build_kernel(&gains, &qs, 48_000.0);
        let mut spec: Vec<Complex32> = k.taps.iter().map(|t| Complex32::new(*t, 0.0)).collect();
        spec.resize(16384, Complex32::new(0.0, 0.0));
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(16384);
        fft.process(&mut spec);
        let bin = (1000.0_f64 * 16384.0 / 48_000.0).round() as usize;
        let mag = 20.0_f64 * (spec[bin].norm() as f64).max(1e-9).log10();
        assert!(
            (mag - 6.0).abs() < 0.8,
            "kernel magnitude at 1 kHz = {mag} dB"
        );
    }

    #[test]
    fn compensation_only_when_peak_exceeds_two() {
        let mut gains = zero();
        assert_eq!(compensation_gain(3.0, &gains), 1.0);
        gains[0] = 6.0;
        let small = compensation_gain(1.5, &gains);
        assert_eq!(small, 1.0);
        // 1/sqrt(4) = 0.5 is floored at 0.85, exactly like the plugin.
        let big = compensation_gain(4.0, &gains);
        assert!((big - 0.85).abs() < 1e-6);
        let floored = compensation_gain(100.0, &gains);
        assert!((floored - 0.85).abs() < 1e-6);
        let tiny_band = compensation_gain(4.0, &[0.005; 31]);
        assert_eq!(tiny_band, 1.0);
    }

    #[test]
    fn rotation_and_taper_match_the_plugin_shape() {
        let k = build_kernel(&zero(), &ones(), 48_000.0);
        assert!(k.taps[0].abs() < 1e-6);
        assert!(k.taps[LINEAR_PHASE_TAPS - 1].abs() < 1e-6);
        assert!((k.taps[LINEAR_PHASE_GROUP_DELAY] - 1.0).abs() < 1e-3);
        for offset in 1..LINEAR_PHASE_GROUP_DELAY {
            let left = k.taps[LINEAR_PHASE_GROUP_DELAY - offset];
            let right = k.taps[LINEAR_PHASE_GROUP_DELAY + offset];
            assert!(
                (left - right).abs() < 1e-6,
                "kernel is not symmetric at {offset}: {left} vs {right}"
            );
        }
    }

    #[test]
    fn convolver_keeps_group_delay_and_reports_2048() {
        let mut gains = zero();
        gains[17] = 3.0;
        let qs = ones();
        let mut lp = LinearPhaseEq::new(48_000.0, &gains, &qs, &gains, None);
        assert_eq!(lp.latency_frames(), 2048);
        assert!(!LinearPhaseEq::allows_mid_side());
        let n = 4096;
        let mut left = vec![0.0_f32; n];
        left[0] = 1.0;
        let right = left.clone();
        let mut out_l = vec![0.0_f32; n];
        let mut out_r = vec![0.0_f32; n];
        lp.process_block(&left, &right, &mut out_l, &mut out_r);
        let peak_idx = out_l
            .iter()
            .enumerate()
            .max_by(|a, b| {
                a.1.abs()
                    .partial_cmp(&b.1.abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0);
        assert!((peak_idx as i64 - 2048).abs() < 4, "peak at {peak_idx}");
    }
}
