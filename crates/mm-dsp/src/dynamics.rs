//! Dynamics: WebAudio-style compressor, the plugin limiter and the 4x
//! oversampled true-peak limiter.
//!
//! The plugin's DynamicsCompressor nodes are reproduced with a dB-domain gain
//! computer, an optional cubic soft knee, and first-order attack/release
//! smoothing on the *linear* gain (WebAudio behaviour). Attack is used while
//! the gain is falling, release while it is rising.
//!
//! The true-peak limiter is the documented deviation from the browser: the
//! WaveShaper "4x" oversampling is replaced by a polyphase half-band
//! interpolator/decimator with the same transfer curve evaluated
//! analytically per 4x sample (so the 65536-point table is not needed).

use std::f64::consts::PI;

/// Limiter constants from the plugin (shared/constants.js LIMITER_DEFAULT).
pub const LIMITER_THRESHOLD_DB: f32 = -3.0;
/// Soft knee in dB.
pub const LIMITER_KNEE_DB: f32 = 10.0;
/// Compression ratio.
pub const LIMITER_RATIO: f32 = 8.0;
/// Attack time in seconds.
pub const LIMITER_ATTACK_S: f32 = 0.005;
/// Release time in seconds.
pub const LIMITER_RELEASE_S: f32 = 0.5;

/// The plugin's true-peak ceiling gain is hard-wired to 1.0 even though the
/// UI exposes a ceiling value (quirk 8 in the spec).
pub const TRUE_PEAK_CEILING_GAIN: f32 = 1.0;

/// Latency of the 4x oversampled true-peak stage, in base-rate frames.
pub const TRUE_PEAK_LATENCY_FRAMES: u32 = 16;

/// Compressor with a dB-domain gain computer and soft knee.
#[derive(Debug, Clone)]
pub struct Compressor {
    threshold_db: f32,
    knee_db: f32,
    ratio: f32,
    attack_s: f32,
    release_s: f32,
    sample_rate: f32,
    attack_coeff: f32,
    release_coeff: f32,
    envelope: f32,
}

impl Compressor {
    /// Create a compressor. Times are in seconds, level in dBFS.
    pub fn new(
        threshold_db: f32,
        knee_db: f32,
        ratio: f32,
        attack_s: f32,
        release_s: f32,
        sample_rate: f32,
    ) -> Self {
        let mut c = Self {
            threshold_db: 0.0,
            knee_db: 0.0,
            ratio: 1.0,
            attack_s: 0.01,
            release_s: 0.1,
            sample_rate: 48_000.0,
            attack_coeff: 0.0,
            release_coeff: 0.0,
            envelope: 1.0,
        };
        c.set_params(
            threshold_db,
            knee_db,
            ratio,
            attack_s,
            release_s,
            sample_rate,
        );
        c
    }

    /// Update all parameters (recomputes the smoothing coefficients).
    pub fn set_params(
        &mut self,
        threshold_db: f32,
        knee_db: f32,
        ratio: f32,
        attack_s: f32,
        release_s: f32,
        sample_rate: f32,
    ) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        self.threshold_db = if threshold_db.is_finite() {
            threshold_db
        } else {
            0.0
        };
        self.knee_db = if knee_db.is_finite() {
            knee_db.max(0.0)
        } else {
            0.0
        };
        self.ratio = if ratio.is_finite() {
            ratio.clamp(1.0, 20.0)
        } else {
            1.0
        };
        self.attack_s = if attack_s.is_finite() {
            attack_s.max(1.0e-4)
        } else {
            1.0e-4
        };
        self.release_s = if release_s.is_finite() {
            release_s.max(1.0e-4)
        } else {
            1.0e-4
        };
        self.sample_rate = sr;
        self.attack_coeff = smoothing_coeff(self.attack_s, sr);
        self.release_coeff = smoothing_coeff(self.release_s, sr);
    }

    /// Change the sample rate without touching the other parameters.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.set_params(
            self.threshold_db,
            self.knee_db,
            self.ratio,
            self.attack_s,
            self.release_s,
            sample_rate,
        );
    }

    /// Static gain reduction (dB, <= 0) for an input level.
    pub fn static_reduction_db(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        let slope = 1.0 / self.ratio - 1.0;
        if self.knee_db > 0.0 {
            let half = self.knee_db * 0.5;
            if over <= -half {
                0.0
            } else if over >= half {
                slope * over
            } else {
                slope * (over + half) * (over + half) / (2.0 * self.knee_db)
            }
        } else if over > 0.0 {
            slope * over
        } else {
            0.0
        }
    }

    #[inline]
    fn next_gain(&mut self, x: f32) -> f32 {
        let level = if x.is_finite() { x.abs() } else { 0.0 };
        let level_db = 20.0 * level.max(1.0e-6).log10();
        let target_db = self.static_reduction_db(level_db);
        let target = 10.0_f32.powf(target_db / 20.0);
        let coeff = if target < self.envelope {
            self.attack_coeff
        } else {
            self.release_coeff
        };
        self.envelope = coeff * self.envelope + (1.0 - coeff) * target;
        self.envelope
    }

    /// Process one mono sample.
    pub fn process_mono(&mut self, x: f32) -> f32 {
        if self.ratio <= 1.0 {
            self.envelope = 1.0;
            return x;
        }
        let g = self.next_gain(x);
        x * g
    }

    /// Process a stereo frame; both channels share one gain reduction
    /// (WebAudio computes it from the loudest channel).
    pub fn process_stereo(&mut self, l: f32, r: f32) -> (f32, f32) {
        if self.ratio <= 1.0 {
            self.envelope = 1.0;
            return (l, r);
        }
        let peak = l.abs().max(r.abs());
        let g = self.next_gain(peak);
        (l * g, r * g)
    }

    /// Current gain reduction in dB (0 = none).
    pub fn reduction_db(&self) -> f32 {
        20.0 * self.envelope.max(1.0e-9).log10()
    }

    /// Current linear gain envelope.
    pub fn envelope(&self) -> f32 {
        self.envelope
    }

    /// Threshold in dB.
    pub fn threshold_db(&self) -> f32 {
        self.threshold_db
    }

    /// Ratio (1 = bypass).
    pub fn ratio(&self) -> f32 {
        self.ratio
    }

    /// Clear the envelope.
    pub fn reset(&mut self) {
        self.envelope = 1.0;
    }
}

fn smoothing_coeff(time_s: f32, sample_rate: f32) -> f32 {
    (-1.0 / (time_s.max(1.0e-4) * sample_rate.max(1.0))).exp()
}

/// The plugin's main limiter: DynamicsCompressor with the constants.js values.
#[derive(Debug, Clone)]
pub struct Limiter {
    comp: Compressor,
}

impl Limiter {
    /// Build the limiter for a sample rate.
    pub fn new(sample_rate: f32) -> Self {
        Self {
            comp: Compressor::new(
                LIMITER_THRESHOLD_DB,
                LIMITER_KNEE_DB,
                LIMITER_RATIO,
                LIMITER_ATTACK_S,
                LIMITER_RELEASE_S,
                sample_rate,
            ),
        }
    }

    /// Rebuild for a new sample rate.
    pub fn set_sample_rate(&mut self, sample_rate: f32) {
        self.comp.set_sample_rate(sample_rate);
    }

    /// Process one stereo frame.
    pub fn process_stereo(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.comp.process_stereo(l, r)
    }

    /// Current gain reduction in dB.
    pub fn reduction_db(&self) -> f32 {
        self.comp.reduction_db()
    }

    /// Clear the detector.
    pub fn reset(&mut self) {
        self.comp.reset();
    }
}

/// A ratio-20 compressor (the true-peak stage's gain element).
pub fn ratio20_compressor(threshold_db: f32, release_s: f32, sample_rate: f32) -> Compressor {
    Compressor::new(threshold_db, 0.0, 20.0, 0.001, release_s, sample_rate)
}

/// Analytic Hermite soft clip used by the true-peak limiter.
///
/// Mirrors createTruePeakCurve in inject.js: linear below the threshold,
/// smooth C1 knee of width (1 - thr), zero slope at the ceiling, never above
/// it.
pub fn true_peak_shape(x: f32, threshold_db: f32, ceiling_db: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let thrust = 10.0_f32.powf(threshold_db.clamp(-12.0, 0.0) / 20.0);
    let ceil = 10.0_f32.powf(ceiling_db.clamp(-12.0, 0.0) / 20.0);
    let range = 1.0 - thrust;
    if range <= 0.0 {
        return x;
    }
    let ax = x.abs();
    if ax <= thrust {
        return x;
    }
    let t = ((ax - thrust) / range).min(1.0);
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let shaped = thrust * h00 + range * h10 + ceil * h01;
    let y = shaped.min(ceil);
    if x < 0.0 { -y } else { y }
}

const POLY_PHASES: usize = 4;
const POLY_TAPS: usize = 64;
const POLY_LEN: usize = POLY_TAPS / POLY_PHASES;

#[derive(Debug, Clone)]
pub(crate) struct Polyphase4 {
    phases: [[f32; POLY_LEN]; POLY_PHASES],
    up_hist: [f32; POLY_LEN],
    up_pos: usize,
    down_hist: [[f32; POLY_LEN]; POLY_PHASES],
    down_pos: [usize; POLY_PHASES],
}

impl Polyphase4 {
    pub(crate) fn new(dc_gain: f32) -> Self {
        let h = design_lowpass(POLY_TAPS, 0.5 / POLY_PHASES as f64, dc_gain as f64);
        let mut phases = [[0.0_f32; POLY_LEN]; POLY_PHASES];
        for (p, phase) in phases.iter_mut().enumerate() {
            for (j, tap) in phase.iter_mut().enumerate() {
                *tap = h[p + POLY_PHASES * j] as f32;
            }
        }
        Self {
            phases,
            up_hist: [0.0; POLY_LEN],
            up_pos: 0,
            down_hist: [[0.0; POLY_LEN]; POLY_PHASES],
            down_pos: [0; POLY_PHASES],
        }
    }

    pub(crate) fn up(&mut self, x: f32) -> [f32; POLY_PHASES] {
        self.up_hist[self.up_pos] = if x.is_finite() { x } else { 0.0 };
        let mut out = [0.0_f32; POLY_PHASES];
        for (p, slot) in out.iter_mut().enumerate() {
            let mut acc = 0.0_f32;
            for j in 0..POLY_LEN {
                let idx = (self.up_pos + POLY_LEN - j) % POLY_LEN;
                acc += self.phases[p][j] * self.up_hist[idx];
            }
            *slot = acc;
        }
        self.up_pos = (self.up_pos + 1) % POLY_LEN;
        out
    }

    pub(crate) fn down(&mut self, y: [f32; POLY_PHASES]) -> f32 {
        for (p, v) in y.iter().enumerate() {
            let pos = self.down_pos[p];
            self.down_hist[p][pos] = if v.is_finite() { *v } else { 0.0 };
            self.down_pos[p] = (pos + 1) % POLY_LEN;
        }
        let mut acc = 0.0_f32;
        for p in 0..POLY_PHASES {
            let newest = (self.down_pos[p] + POLY_LEN - 1) % POLY_LEN;
            for j in 0..POLY_LEN {
                let idx = (newest + POLY_LEN - j) % POLY_LEN;
                acc += self.phases[p][j] * self.down_hist[p][idx];
            }
        }
        acc
    }

    pub(crate) fn reset(&mut self) {
        self.up_hist = [0.0; POLY_LEN];
        self.up_pos = 0;
        self.down_hist = [[0.0; POLY_LEN]; POLY_PHASES];
        self.down_pos = [0; POLY_PHASES];
    }
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let mut k = 1.0_f64;
    while k < 60.0 {
        let factor = x / (2.0 * k);
        term *= factor * factor;
        sum += term;
        if term < 1e-14 * sum {
            break;
        }
        k += 1.0;
    }
    sum
}

/// Windowed-sinc low-pass, linear phase, odd/even length, normalised DC gain.
fn design_lowpass(taps: usize, fc: f64, dc_gain: f64) -> Vec<f64> {
    let mid = (taps as f64 - 1.0) / 2.0;
    let beta = 8.0_f64;
    let denom = bessel_i0(beta);
    let mut h = vec![0.0_f64; taps];
    let mut sum = 0.0_f64;
    for (n, slot) in h.iter_mut().enumerate() {
        let t = n as f64 - mid;
        let arg = 2.0 * fc * t;
        let sinc = if arg.abs() < 1e-9 {
            1.0
        } else {
            (PI * arg).sin() / (PI * arg)
        };
        let x = 2.0 * n as f64 / (taps as f64 - 1.0) - 1.0;
        let w = bessel_i0(beta * (1.0 - x * x).max(0.0).sqrt()) / denom;
        let v = 2.0 * fc * sinc * w;
        *slot = v;
        sum += v;
    }
    if sum.abs() > 1e-12 {
        for v in h.iter_mut() {
            *v *= dc_gain / sum;
        }
    }
    h
}

/// 4x oversampled true-peak limiter.
#[derive(Debug, Clone)]
pub struct TruePeakLimiter {
    up: [Polyphase4; 2],
    down: [Polyphase4; 2],
    comp: Compressor,
    threshold_db: f32,
    ceiling_db: f32,
    release_s: f32,
    enabled: bool,
    sample_rate: f32,
}

impl TruePeakLimiter {
    /// Create a limiter for a base sample rate.
    pub fn new(sample_rate: f32) -> Self {
        let mut tp = Self {
            up: [Polyphase4::new(4.0), Polyphase4::new(4.0)],
            down: [Polyphase4::new(1.0), Polyphase4::new(1.0)],
            comp: ratio20_compressor(-1.0, 0.1, sample_rate * 4.0),
            threshold_db: -1.0,
            ceiling_db: -0.5,
            release_s: 0.1,
            enabled: true,
            sample_rate: 48_000.0,
        };
        tp.set_config(-1.0, -0.5, 0.1, true, sample_rate);
        tp
    }

    /// Apply the plugin's applyTruePeakConfig semantics.
    pub fn set_config(
        &mut self,
        threshold_db: f32,
        ceiling_db: f32,
        release_s: f32,
        enabled: bool,
        sample_rate: f32,
    ) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        self.threshold_db = threshold_db.clamp(-12.0, 0.0);
        self.ceiling_db = ceiling_db.clamp(-12.0, 0.0);
        if self.threshold_db > self.ceiling_db {
            self.threshold_db = self.ceiling_db;
        }
        self.release_s = if release_s.is_finite() {
            release_s.clamp(0.001, 2.0)
        } else {
            0.1
        };
        self.enabled = enabled;
        self.sample_rate = sr;
        self.comp = ratio20_compressor(self.threshold_db, self.release_s, sr * 4.0);
    }

    /// True when the stage is engaged.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Latency in base-rate frames (0 when disabled).
    pub fn latency_frames(&self) -> u32 {
        if self.enabled {
            TRUE_PEAK_LATENCY_FRAMES
        } else {
            0
        }
    }

    /// Process one stereo frame.
    pub fn process_stereo(&mut self, l: f32, r: f32) -> (f32, f32) {
        if !self.enabled {
            return (l, r);
        }
        let ul = self.up[0].up(l);
        let ur = self.up[1].up(r);
        let mut dl = [0.0_f32; POLY_PHASES];
        let mut dr = [0.0_f32; POLY_PHASES];
        for i in 0..POLY_PHASES {
            let sl = true_peak_shape(ul[i], self.threshold_db, self.ceiling_db);
            let sr = true_peak_shape(ur[i], self.threshold_db, self.ceiling_db);
            let (a, b) = self.comp.process_stereo(sl, sr);
            dl[i] = a;
            dr[i] = b;
        }
        let out_l = self.down[0].down(dl) * TRUE_PEAK_CEILING_GAIN;
        let out_r = self.down[1].down(dr) * TRUE_PEAK_CEILING_GAIN;
        (out_l, out_r)
    }

    /// Current gain reduction in dB (from the ratio-20 stage).
    pub fn reduction_db(&self) -> f32 {
        self.comp.reduction_db()
    }

    /// Clear filter and detector state.
    pub fn reset(&mut self) {
        self.up[0].reset();
        self.up[1].reset();
        self.down[0].reset();
        self.down[1].reset();
        self.comp.reset();
    }

    /// Base sample rate the stage was configured for.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }
}

/// 4x oversampler wrapper for the plugin's WaveShaper stages.
///
/// WebAudio's WaveShaperNode(oversample = '4x') upsamples, applies the curve
/// and downsamples internally; this is the same shape with a polyphase
/// halfband filter pair. The curve itself is evaluated analytically.
#[derive(Debug, Clone)]
pub(crate) struct Oversampler4 {
    up: Polyphase4,
    down: Polyphase4,
}

impl Oversampler4 {
    /// Build a shaper oversampler (unity DC gain in both directions).
    pub(crate) fn new() -> Self {
        Self {
            up: Polyphase4::new(4.0),
            down: Polyphase4::new(1.0),
        }
    }

    /// Shape one sample through the 4x oversampled path.
    pub(crate) fn process(&mut self, x: f32, shape: impl Fn(f32) -> f32) -> f32 {
        let up = self.up.up(x);
        let mut shaped = [0.0_f32; POLY_PHASES];
        for i in 0..POLY_PHASES {
            shaped[i] = shape(up[i]);
        }
        self.down.down(shaped)
    }

    /// Clear filter history.
    pub(crate) fn reset(&mut self) {
        self.up.reset();
        self.down.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(x: f32) -> f32 {
        20.0 * x.max(1e-9).log10()
    }

    #[test]
    fn compressor_static_curve_matches_formula() {
        let c = Compressor::new(-20.0, 0.0, 4.0, 0.001, 0.05, 48_000.0);
        assert!((c.static_reduction_db(-30.0)).abs() < 1e-6);
        assert!((c.static_reduction_db(-20.0)).abs() < 1e-6);
        assert!((c.static_reduction_db(-10.0) + 7.5).abs() < 1e-5);
        assert!((c.static_reduction_db(0.0) + 15.0).abs() < 1e-5);
    }

    #[test]
    fn compressor_soft_knee_is_continuous() {
        let c = Compressor::new(-20.0, 10.0, 4.0, 0.001, 0.05, 48_000.0);
        let at_thr = c.static_reduction_db(-20.0);
        // (1/4 - 1) * (0 + 5)^2 / (2 * 10) = -0.9375 dB
        assert!((at_thr + 0.9375).abs() < 1e-4, "knee centre {at_thr}");
        let below = c.static_reduction_db(-25.0);
        assert!(below.abs() < 1e-6);
        let above = c.static_reduction_db(-15.0);
        assert!((above + 3.75).abs() < 1e-4);
        let just_below_edge = c.static_reduction_db(-25.01);
        assert!(just_below_edge.abs() < 1e-3);
    }

    #[test]
    fn compressor_reaches_steady_state_reduction() {
        let mut c = Compressor::new(-20.0, 0.0, 4.0, 0.002, 0.05, 48_000.0);
        let amp = 10.0_f32.powf(-10.0 / 20.0);
        for _ in 0..48_000 {
            let _ = c.process_mono(amp);
        }
        assert!(
            (c.reduction_db() + 7.5).abs() < 0.2,
            "reduction {}",
            c.reduction_db()
        );
    }

    #[test]
    fn compressor_ratio_one_is_transparent() {
        let mut c = Compressor::new(-30.0, 10.0, 1.0, 0.001, 0.1, 48_000.0);
        for _ in 0..1000 {
            let y = c.process_mono(0.9);
            assert!((y - 0.9).abs() < 1e-6);
        }
        assert_eq!(c.reduction_db(), 0.0);
    }

    #[test]
    fn limiter_clamps_hot_signal() {
        let mut lim = Limiter::new(48_000.0);
        assert_eq!(lim.reduction_db(), 0.0);
        let mut peak = 0.0_f32;
        for i in 0..96_000 {
            let x = (i as f32 * 0.01).sin() * 1.5;
            let (l, r) = lim.process_stereo(x, x);
            if i > 24_000 {
                peak = peak.max(l.abs()).max(r.abs());
            }
        }
        assert!(peak < 1.5 * 0.9, "limiter peak {peak}");
        assert!(
            lim.reduction_db() < -1.5,
            "reduction {}",
            lim.reduction_db()
        );
    }

    #[test]
    fn true_peak_curve_is_linear_then_soft() {
        let thr = -1.0_f32;
        let ceil = -0.5_f32;
        let thr_lin = 10.0_f32.powf(thr / 20.0);
        let ceil_lin = 10.0_f32.powf(ceil / 20.0);
        for x in [-0.5_f32, 0.0, 0.5, thr_lin * 0.99] {
            assert!((true_peak_shape(x, thr, ceil) - x).abs() < 1e-7);
        }
        assert!(true_peak_shape(0.9, thr, ceil) < 0.9);
        assert!(true_peak_shape(0.9, thr, ceil) <= ceil_lin + 1e-6);
        assert!((true_peak_shape(99.0, thr, ceil) - ceil_lin).abs() < 1e-5);
        let neg = true_peak_shape(-99.0, thr, ceil);
        assert!((neg + ceil_lin).abs() < 1e-5);
    }

    #[test]
    fn true_peak_curve_has_c1_tangent_and_zero_slope() {
        let thr = -1.0_f32;
        let ceil = -0.5_f32;
        let thrust = 10.0_f32.powf(thr / 20.0);
        let ceil_lin = 10.0_f32.powf(ceil / 20.0);
        let dx = 1e-4_f32;
        let slope_at_thr = (true_peak_shape(thrust + dx, thr, ceil)
            - true_peak_shape(thrust - dx, thr, ceil))
            / (2.0 * dx);
        assert!(
            (slope_at_thr - 1.0).abs() < 0.05,
            "slope at threshold {slope_at_thr}"
        );
        // The Hermite curve is parameterised by t = (|x| - thr) / (1 - thr), so
        // full scale (t = 1) is the point with zero slope.
        let top = 1.0_f32;
        let slope_at_ceil = (true_peak_shape(top, thr, ceil)
            - true_peak_shape(top - 2.0 * dx, thr, ceil))
            / (2.0 * dx);
        assert!(
            slope_at_ceil.abs() < 0.2,
            "slope at full scale {slope_at_ceil}"
        );
        // Below the ceiling the curve is already clamped, so it never exceeds it.
        assert!(true_peak_shape(ceil_lin + 0.05, thr, ceil) <= ceil_lin + 1e-6);
    }

    #[test]
    fn true_peak_latency_is_reported_when_enabled() {
        let mut tp = TruePeakLimiter::new(48_000.0);
        assert_eq!(tp.latency_frames(), TRUE_PEAK_LATENCY_FRAMES);
        tp.set_config(-1.0, -0.5, 0.1, false, 48_000.0);
        assert_eq!(tp.latency_frames(), 0);
        let (l, r) = tp.process_stereo(0.25, -0.25);
        assert_eq!((l, r), (0.25, -0.25));
    }

    #[test]
    fn true_peak_round_trip_preserves_level_and_limits_peaks() {
        let mut tp = TruePeakLimiter::new(48_000.0);
        tp.set_config(-1.0, -0.5, 0.1, true, 48_000.0);
        let mut peak = 0.0_f32;
        for i in 0..48_000 {
            let x = (i as f32 * 0.05).sin() * 0.5;
            let (l, _) = tp.process_stereo(x, x);
            if i > 16_000 {
                peak = peak.max(l.abs());
            }
        }
        assert!(peak > 0.4 && peak < 0.55, "round-trip peak {peak}");
    }

    #[test]
    fn polyphase_dc_gain_is_unity_through_the_pair() {
        let mut up = Polyphase4::new(4.0);
        let mut down = Polyphase4::new(1.0);
        let mut last = 0.0_f32;
        for _ in 0..200 {
            let y = up.up(0.5);
            last = down.down(y);
        }
        assert!((last - 0.5).abs() < 1e-3, "dc through pair {last}");
    }

    #[test]
    fn ratio20_compressor_has_the_documented_ratio() {
        let c = ratio20_compressor(-6.0, 0.1, 48_000.0);
        assert_eq!(c.ratio(), 20.0);
        let red = c.static_reduction_db(0.0);
        assert!((red + 5.7).abs() < 1e-4, "ratio20 reduction {red}");
        let _ = db(0.5);
    }
}
