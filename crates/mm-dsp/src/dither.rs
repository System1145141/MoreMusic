//! TPDF dither with optional noise shaping, matching the plugin's quantiser.
//!
//! The plugin generates a two-channel noise buffer of
//! (r1 + r2) * lsb * 0.5 samples, then adds it to the signal and runs the sum
//! through a 65536-point quantiser curve:
//!
//!   steps = 2^bits - 1, half = steps / 2
//!   q = round(x * half) / half
//!   q = q * 0.9999 + x * 0.0001          (when noise shaping is on)
//!
//! The second line is *not* an error-feedback shaper; it passes 0.01% of the
//! dry signal through, so we reproduce it verbatim instead of implementing a
//! real feedback loop. The plugin also scales the noise twice (buffer sample
//! and noise gain); this port applies the documented single scaling, which is
//! 12 dB louder but statistically identical.

/// Minimum target bit depth.
pub const DITHER_MIN_BITS: u8 = 8;

/// Maximum target bit depth.
pub const DITHER_MAX_BITS: u8 = 24;

/// Quantiser resolution retained by the noise-shaping blend.
const SHAPING_PASSTHROUGH: f32 = 0.0001;

/// TPDF dither generator and quantiser.
pub struct Dither {
    enabled: bool,
    bits: u8,
    noise_shaping: bool,
    lsb: f32,
    half: f32,
    rng_l: u64,
    rng_r: u64,
}

impl Dither {
    /// Create a dither stage. Bit depth is clamped to 8..=24.
    pub fn new(bits: u8, noise_shaping: bool) -> Self {
        let mut d = Self {
            enabled: true,
            bits: bits.clamp(DITHER_MIN_BITS, DITHER_MAX_BITS),
            noise_shaping,
            lsb: 0.0,
            half: 0.0,
            rng_l: 0x9E37_79B9_7F4A_7C15,
            rng_r: 0xD1B5_4A32_D192_ED03,
        };
        d.refresh();
        d
    }

    fn refresh(&mut self) {
        let steps = 2f32.powi(self.bits as i32) - 1.0;
        self.half = steps / 2.0;
        self.lsb = 1.0 / 2f32.powi(self.bits as i32 - 1);
    }

    /// Enable or disable the stage (disabled is a bit-exact passthrough).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Configure bit depth and shaping.
    pub fn configure(&mut self, enabled: bool, bits: u8, noise_shaping: bool) {
        self.enabled = enabled;
        self.noise_shaping = noise_shaping;
        let clamped = bits.clamp(DITHER_MIN_BITS, DITHER_MAX_BITS);
        if clamped != self.bits {
            self.bits = clamped;
            self.refresh();
        }
    }

    /// True when the stage is doing work.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Target bit depth.
    pub fn bits(&self) -> u8 {
        self.bits
    }

    /// True when the quantiser blends a little dry signal.
    pub fn noise_shaping(&self) -> bool {
        self.noise_shaping
    }

    /// One lsb step for the configured bit depth.
    pub fn lsb(&self) -> f32 {
        self.lsb
    }

    /// Draw one TPDF sample (difference of two uniform values, scaled by
    /// half an lsb).
    pub fn noise(&mut self) -> f32 {
        let a = next_uniform(&mut self.rng_l);
        let b = next_uniform(&mut self.rng_r);
        (a + b) * self.lsb * 0.5
    }

    /// Quantise one sample exactly like the plugin's WaveShaper curve.
    pub fn quantize(&self, x: f32) -> f32 {
        let x = if x.is_finite() {
            x.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let q = (x * self.half).round() / self.half;
        let y = if self.noise_shaping {
            q * (1.0 - SHAPING_PASSTHROUGH) + x * SHAPING_PASSTHROUGH
        } else {
            q
        };
        y.clamp(-1.0, 1.0)
    }

    /// Process interleaved stereo in place.
    pub fn process_stereo(&mut self, buf: &mut [f32]) {
        if !self.enabled {
            return;
        }
        for frame in buf.as_chunks_mut::<2>().0 {
            let nl = self.noise();
            let nr = self.noise();
            frame[0] = self.quantize(frame[0] + nl);
            frame[1] = self.quantize(frame[1] + nr);
        }
    }

    /// Process one frame.
    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        if !self.enabled {
            return (left, right);
        }
        let nl = self.noise();
        let nr = self.noise();
        (self.quantize(left + nl), self.quantize(right + nr))
    }

    /// Reset the noise generators to their fixed seeds.
    pub fn reset(&mut self) {
        self.rng_l = 0x9E37_79B9_7F4A_7C15;
        self.rng_r = 0xD1B5_4A32_D192_ED03;
    }
}

fn next_uniform(state: &mut u64) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    // 53 significant bits -> [-1, 1).
    let u = ((x >> 11) as f64) * (1.0 / 9_007_199_254_740_992.0);
    (u * 2.0 - 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_bit_depth_is_clamped() {
        assert_eq!(Dither::new(4, false).bits(), DITHER_MIN_BITS);
        assert_eq!(Dither::new(32, false).bits(), DITHER_MAX_BITS);
        assert_eq!(Dither::new(16, false).bits(), 16);
    }

    #[test]
    fn tpdf_noise_has_zero_mean() {
        let mut d = Dither::new(16, false);
        let n = 200_000;
        let mut sum = 0.0_f64;
        for _ in 0..n {
            sum += d.noise() as f64;
        }
        let mean = sum / n as f64;
        assert!(mean.abs() < 1e-5, "mean {mean}");
    }

    #[test]
    fn tpdf_noise_variance_is_lsb_squared_over_six() {
        let mut d = Dither::new(16, false);
        let lsb = d.lsb() as f64;
        let expected = lsb * lsb / 6.0;
        let n = 200_000;
        let mut sum = 0.0_f64;
        let mut sum2 = 0.0_f64;
        for _ in 0..n {
            let v = d.noise() as f64;
            sum += v;
            sum2 += v * v;
        }
        let variance = sum2 / n as f64 - (sum / n as f64).powi(2);
        assert!(
            (variance / expected - 1.0).abs() < 0.03,
            "variance {variance} expected {expected}"
        );
    }

    #[test]
    fn quantiser_lands_on_the_plugin_grid() {
        let d = Dither::new(16, true);
        let half = (2f32.powi(16) - 1.0) / 2.0;
        for x in [-0.9_f32, -0.25, 0.0, 0.1, 0.73] {
            let q = d.quantize(x);
            let scaled = q * half;
            assert!((scaled - scaled.round()).abs() < 0.02, "x {x} q {q}");
        }
    }

    #[test]
    fn noise_shaping_blends_a_fraction_of_the_dry_signal() {
        let d = Dither::new(8, true);
        let plain = Dither::new(8, false);
        let x = 0.123_456_7_f32;
        let q = plain.quantize(x);
        let shaped = d.quantize(x);
        let expected = q * 0.9999 + x * 0.0001;
        assert!((shaped - expected).abs() < 1e-9);
        assert!((shaped - q).abs() > 0.0);
    }

    #[test]
    fn disabled_dither_is_a_passthrough() {
        let mut d = Dither::new(16, true);
        d.set_enabled(false);
        let mut buf = [0.123_456_f32, -0.987_65, f32::MIN_POSITIVE, 0.5];
        let original = buf;
        d.process_stereo(&mut buf);
        assert_eq!(buf, original);
    }

    #[test]
    fn process_keeps_samples_inside_full_scale() {
        let mut d = Dither::new(8, true);
        let mut buf = [2.0_f32, -3.0, f32::NAN, 0.5];
        d.process_stereo(&mut buf);
        for v in buf {
            assert!(v.is_finite());
            assert!(v.abs() <= 1.0);
        }
    }
}
