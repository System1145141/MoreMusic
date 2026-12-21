//! RBJ cookbook biquads with transposed direct form II state.
//!
//! The MoeKoe plugin builds every band with
//! BiquadFilterNode(type: 'peaking', frequency: EQ_FREQUENCIES[i], Q: q, gain: g)
//! and writes the AudioParams with setValueAtTime (instant, never ramped).
//! This module reproduces the same cookbook coefficients with no smoothing.
//!
//! Two entry points exist because the browser treats the Q AudioParam
//! differently per filter type:
//!
//! * [Biquad::set_params] uses the classic RBJ quality factor Q (linear).
//!   This is what the 31 peaking bands use and what the spec formulas state.
//! * [Biquad::set_params_webaudio] additionally applies the WebAudio rule that
//!   low-pass and high-pass Q values are expressed in dB
//!   (Q_linear = 10^(Q_db/20)). The plugin DC filter, surround high-pass,
//!   sub-harmonic low-pass, crossfeed low-pass and multiband crossover all pass
//!   their UI value straight into such nodes, so the audible filter uses the
//!   dB interpretation. Frequency, gain and shelving behaviour are unchanged.

use std::f64::consts::PI;

/// Filter shapes used by the plugin (RBJ cookbook).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BiquadKind {
    /// Peaking EQ (b0 = 1 + alpha*A, ...).
    #[default]
    Peaking,
    /// Low shelf with slope S = 1 (WebAudio ignores Q here).
    LowShelf,
    /// High shelf with slope S = 1 (WebAudio ignores Q here).
    HighShelf,
    /// Second-order high-pass.
    HighPass,
    /// Second-order low-pass.
    LowPass,
    /// Constant 0 dB peak gain band-pass.
    BandPass,
}

impl BiquadKind {
    /// Stable name, handy for traces and tests.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Peaking => "peaking",
            Self::LowShelf => "lowshelf",
            Self::HighShelf => "highshelf",
            Self::HighPass => "highpass",
            Self::LowPass => "lowpass",
            Self::BandPass => "bandpass",
        }
    }
}

/// Normalised (a0 == 1) biquad coefficients.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    /// Feed-forward z^0.
    pub b0: f64,
    /// Feed-forward z^-1.
    pub b1: f64,
    /// Feed-forward z^-2.
    pub b2: f64,
    /// Feedback z^-1 (normalised).
    pub a1: f64,
    /// Feedback z^-2 (normalised).
    pub a2: f64,
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }
}

impl BiquadCoeffs {
    /// Evaluate |H(e^{jw})| at freq_hz.
    pub fn magnitude_at(&self, freq_hz: f32, sample_rate: f32) -> f64 {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let f = (freq_hz as f64).clamp(0.0, sr as f64 * 0.5);
        let w = 2.0 * PI * f / sr as f64;
        // z^-1 = e^{-jw}
        let c1 = (-w).cos();
        let s1 = (-w).sin();
        let c2 = (-2.0 * w).cos();
        let s2 = (-2.0 * w).sin();
        let num_re = self.b0 + self.b1 * c1 + self.b2 * c2;
        let num_im = self.b1 * s1 + self.b2 * s2;
        let den_re = 1.0 + self.a1 * c1 + self.a2 * c2;
        let den_im = self.a1 * s1 + self.a2 * s2;
        let num = (num_re * num_re + num_im * num_im).sqrt();
        let den = (den_re * den_re + den_im * den_im).sqrt();
        if den <= f64::MIN_POSITIVE {
            0.0
        } else {
            num / den
        }
    }

    /// Magnitude in dB at freq_hz.
    pub fn magnitude_db_at(&self, freq_hz: f32, sample_rate: f32) -> f64 {
        let m = self.magnitude_at(freq_hz, sample_rate);
        20.0 * m.max(1e-12).log10()
    }
}

/// A stereo biquad: one coefficient set, independent state per channel.
#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    kind: BiquadKind,
    coeffs: BiquadCoeffs,
    z1: [f64; 2],
    z2: [f64; 2],
    freq: f32,
    q: f32,
    gain_db: f32,
    sample_rate: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self::identity()
    }
}

impl Biquad {
    /// Pass-through filter (H(z) = 1).
    pub fn identity() -> Self {
        Self {
            kind: BiquadKind::Peaking,
            coeffs: BiquadCoeffs::default(),
            z1: [0.0; 2],
            z2: [0.0; 2],
            freq: 1_000.0,
            q: 0.707,
            gain_db: 0.0,
            sample_rate: 48_000.0,
        }
    }

    /// Build a filter and compute its coefficients.
    pub fn new(kind: BiquadKind, freq: f32, q: f32, gain_db: f32, sample_rate: f32) -> Self {
        let mut b = Self::identity();
        b.set_params(kind, freq, q, gain_db, sample_rate);
        b
    }

    /// Build a filter with WebAudio's Q rule (low/high-pass take Q in dB).
    pub fn new_webaudio(
        kind: BiquadKind,
        freq: f32,
        q_db: f32,
        gain_db: f32,
        sample_rate: f32,
    ) -> Self {
        let mut b = Self::identity();
        b.set_params_webaudio(kind, freq, q_db, gain_db, sample_rate);
        b
    }

    /// RBJ coefficients with a **linear** quality factor.
    pub fn set_params(
        &mut self,
        kind: BiquadKind,
        freq: f32,
        q: f32,
        gain_db: f32,
        sample_rate: f32,
    ) {
        self.set_params_inner(kind, freq, q, gain_db, sample_rate);
    }

    /// WebAudio coefficients: low-pass and high-pass interpret q_db as dB.
    pub fn set_params_webaudio(
        &mut self,
        kind: BiquadKind,
        freq: f32,
        q_db: f32,
        gain_db: f32,
        sample_rate: f32,
    ) {
        let q_linear = match kind {
            BiquadKind::LowPass | BiquadKind::HighPass => 10.0_f32.powf(q_db / 20.0),
            _ => q_db,
        };
        self.set_params_inner(kind, freq, q_linear, gain_db, sample_rate);
    }

    fn set_params_inner(
        &mut self,
        kind: BiquadKind,
        freq: f32,
        q: f32,
        gain_db: f32,
        sample_rate: f32,
    ) {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let nyquist = sr * 0.5;
        let f = freq.clamp(0.1, (nyquist * 0.999).max(0.1));
        let q = q.clamp(1.0e-4, 1.0e3);
        let gain_db = if gain_db.is_finite() { gain_db } else { 0.0 };
        let w0 = 2.0 * PI * f as f64 / sr as f64;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let a = 10.0_f64.powf(gain_db as f64 / 40.0);
        let alpha = match kind {
            BiquadKind::LowShelf | BiquadKind::HighShelf => {
                // WebAudio fixes the shelf slope at S = 1.
                sin_w0 / 2.0 * std::f64::consts::SQRT_2
            }
            _ => sin_w0 / (2.0 * q as f64),
        };
        let (b0, b1, b2, a0, a1, a2) = match kind {
            BiquadKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            BiquadKind::LowShelf => {
                let beta = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + beta),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - beta),
                    (a + 1.0) + (a - 1.0) * cos_w0 + beta,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - beta,
                )
            }
            BiquadKind::HighShelf => {
                let beta = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + beta),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - beta),
                    (a + 1.0) - (a - 1.0) * cos_w0 + beta,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - beta,
                )
            }
            BiquadKind::HighPass => (
                (1.0 + cos_w0) / 2.0,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadKind::LowPass => (
                (1.0 - cos_w0) / 2.0,
                1.0 - cos_w0,
                (1.0 - cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            BiquadKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha),
        };
        if a0.abs() <= f64::MIN_POSITIVE || !a0.is_finite() {
            self.coeffs = BiquadCoeffs::default();
        } else {
            self.coeffs = BiquadCoeffs {
                b0: b0 / a0,
                b1: b1 / a0,
                b2: b2 / a0,
                a1: a1 / a0,
                a2: a2 / a0,
            };
        }
        self.kind = kind;
        self.freq = f;
        self.q = q;
        self.gain_db = gain_db;
        self.sample_rate = sr;
    }

    /// Process one sample of ch (0 = left, 1 = right) through the filter.
    ///
    /// A non-finite input (or a state that has gone non-finite from an
    /// upstream NaN) is treated as silence: without this single NaN sample
    /// poisons `z1`/`z2` for every following sample, silencing the track
    /// until the next `reset()`.
    #[inline]
    pub fn process(&mut self, ch: usize, x: f32) -> f32 {
        let ch = ch & 1;
        let x = if x.is_finite() { x as f64 } else { 0.0 };
        let c = &self.coeffs;
        let y = c.b0 * x + self.z1[ch];
        let z1 = c.b1 * x - c.a1 * y + self.z2[ch];
        let z2 = c.b2 * x - c.a2 * y;
        if !y.is_finite() || !z1.is_finite() || !z2.is_finite() {
            self.z1[ch] = 0.0;
            self.z2[ch] = 0.0;
            return 0.0;
        }
        self.z1[ch] = z1;
        self.z2[ch] = z2;
        y as f32
    }

    /// Process the left channel (convenience for mono chains).
    #[inline]
    pub fn process_mono(&mut self, x: f32) -> f32 {
        self.process(0, x)
    }

    /// Clear the delay state (seek / track change).
    pub fn reset(&mut self) {
        self.z1 = [0.0; 2];
        self.z2 = [0.0; 2];
    }

    /// Current coefficients.
    pub fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }

    /// Filter kind.
    pub fn kind(&self) -> BiquadKind {
        self.kind
    }

    /// Centre / corner frequency in Hz (clamped).
    pub fn freq(&self) -> f32 {
        self.freq
    }

    /// Requested quality factor (linear, after any dB conversion).
    pub fn q(&self) -> f32 {
        self.q
    }

    /// Requested gain in dB.
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// Sample rate the coefficients were built for.
    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// True when the filter has no audible effect.
    ///
    /// A peaking or shelving band with 0 dB gain still carries non-trivial
    /// biquad coefficients (the poles cancel the zeros), so the check is on the
    /// requested gain rather than on the normalised coefficients.
    pub fn is_identity(&self) -> bool {
        match self.kind {
            BiquadKind::Peaking | BiquadKind::LowShelf | BiquadKind::HighShelf => {
                self.gain_db.abs() < 1e-9
            }
            BiquadKind::HighPass | BiquadKind::LowPass | BiquadKind::BandPass => false,
        }
    }

    /// |H(f)| using the current coefficients.
    pub fn magnitude_at(&self, freq_hz: f32, sample_rate: f32) -> f64 {
        self.coeffs.magnitude_at(freq_hz, sample_rate)
    }

    /// 20 log10 |H(f)|.
    pub fn magnitude_db_at(&self, freq_hz: f32, sample_rate: f32) -> f64 {
        self.coeffs.magnitude_db_at(freq_hz, sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(m: f64) -> f64 {
        20.0 * m.max(1e-12).log10()
    }

    #[test]
    fn peaking_hits_requested_gain_at_centre() {
        for gain in [-6.0_f32, -3.5, -0.5, 0.5, 3.0, 6.0] {
            for q in [0.3_f32, 1.4, 8.0] {
                let b = Biquad::new(BiquadKind::Peaking, 1_000.0, q, gain, 48_000.0);
                let m_db = db(b.magnitude_at(1_000.0, 48_000.0));
                assert!(
                    (m_db - gain as f64).abs() < 0.01,
                    "gain {gain} q {q} => {m_db} dB"
                );
            }
        }
    }

    #[test]
    fn highpass_is_minus_three_db_at_cutoff() {
        let b = Biquad::new(BiquadKind::HighPass, 120.0, 0.707, 0.0, 48_000.0);
        let m_db = db(b.magnitude_at(120.0, 48_000.0));
        assert!((m_db + 3.0103).abs() < 0.05, "highpass at fc = {m_db} dB");
        let low = db(b.magnitude_at(7.5, 48_000.0));
        assert!(low < -40.0, "highpass 16x below fc = {low} dB");
    }

    #[test]
    fn lowpass_is_minus_three_db_at_cutoff() {
        let b = Biquad::new(BiquadKind::LowPass, 8_000.0, 0.707, 0.0, 48_000.0);
        let m_db = db(b.magnitude_at(8_000.0, 48_000.0));
        assert!((m_db + 3.0103).abs() < 0.05, "lowpass at fc = {m_db} dB");
    }

    #[test]
    fn shelves_move_the_extremes() {
        let low = Biquad::new(BiquadKind::LowShelf, 200.0, 1.0, 6.0, 48_000.0);
        assert!((db(low.magnitude_at(20.0, 48_000.0)) - 6.0).abs() < 0.4);
        assert!((db(low.magnitude_at(10_000.0, 48_000.0))).abs() < 0.4);
        let high = Biquad::new(BiquadKind::HighShelf, 6_000.0, 1.0, -6.0, 48_000.0);
        assert!((db(high.magnitude_at(18_000.0, 48_000.0)) + 6.0).abs() < 0.8);
    }

    #[test]
    fn bandpass_peaks_at_zero_db() {
        let b = Biquad::new(BiquadKind::BandPass, 1_500.0, 2.0, 0.0, 48_000.0);
        let peak = db(b.magnitude_at(1_500.0, 48_000.0));
        assert!(peak.abs() < 0.02, "bandpass peak = {peak} dB");
    }

    #[test]
    fn webaudio_q_is_decibels_for_highpass() {
        let linear = Biquad::new(BiquadKind::HighPass, 120.0, 0.707, 0.0, 48_000.0);
        let mut webaudio = Biquad::identity();
        webaudio.set_params_webaudio(BiquadKind::HighPass, 120.0, 0.707, 0.0, 48_000.0);
        let expected_q = 10.0_f32.powf(0.707 / 20.0);
        assert!((webaudio.q() - expected_q).abs() < 1e-5);
        let m_linear = linear.magnitude_at(120.0, 48_000.0);
        let m_web = webaudio.magnitude_at(120.0, 48_000.0);
        assert!((m_web - m_linear).abs() > 1e-3);
    }

    #[test]
    fn zero_gain_peaking_is_identity() {
        let b = Biquad::new(BiquadKind::Peaking, 2_000.0, 1.4, 0.0, 48_000.0);
        assert!(b.is_identity());
        let mut b = b;
        let mut x = 1.0_f32;
        for _ in 0..8 {
            x = b.process(0, x);
            assert!((x - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn reset_clears_state() {
        let mut b = Biquad::new(BiquadKind::Peaking, 1_000.0, 1.4, 6.0, 48_000.0);
        for _ in 0..32 {
            let _ = b.process(0, 1.0);
        }
        b.reset();
        let y = b.process(0, 0.0);
        assert_eq!(y, 0.0);
    }
}
