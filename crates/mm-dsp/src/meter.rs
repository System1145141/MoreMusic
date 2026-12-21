//! Metering: stereo peak/RMS, spectrum bars and the 31-point EQ curve.
//!
//! The plugin draws 64 log-spaced spectrum bars from 20 Hz to
//! min(20000, sr/2) and a 31-point equalizer curve with
//! x = (log10(f) - log10(20)) / (log10(20000) - log10(20)) * width and
//! y = height/2 - (gain/6) * (height/2).

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Number of spectrum bars drawn by the plugin UI.
pub const SPECTRUM_BARS: usize = 64;

/// Lowest frequency of the spectrum display.
pub const SPECTRUM_MIN_HZ: f32 = 20.0;

/// Highest frequency of the spectrum display (clamped to Nyquist).
pub const SPECTRUM_MAX_HZ: f32 = 20_000.0;

/// Snapshot of everything the meters screen needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Meters {
    /// 64 pre-EQ spectrum bars, normalised to 0..1.
    pub pre: Vec<f32>,
    /// 64 post-EQ spectrum bars, normalised to 0..1.
    pub post: Vec<f32>,
    /// Left channel peak in dBFS.
    pub peak_l_db: f32,
    /// Right channel peak in dBFS.
    pub peak_r_db: f32,
    /// RMS of both channels in dBFS.
    pub rms_db: f32,
    /// Current limiter gain reduction in dB (0 = none, negative = reduction).
    pub gain_reduction_db: f32,
    /// Latency of the active graph in frames.
    pub latency_frames: u32,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            pre: vec![0.0; SPECTRUM_BARS],
            post: vec![0.0; SPECTRUM_BARS],
            peak_l_db: -120.0,
            peak_r_db: -120.0,
            rms_db: -120.0,
            gain_reduction_db: 0.0,
            latency_frames: 0,
        }
    }
}

impl Meters {
    /// Empty meter snapshot.
    pub fn new() -> Self {
        Self::default()
    }

    /// Convert into the shared mm_core::SpectrumFrame used by the UI.
    pub fn spectrum_frame(&self, sample_rate: u32) -> mm_core::SpectrumFrame {
        mm_core::SpectrumFrame {
            input: self.pre.clone(),
            output: self.post.clone(),
            sample_rate,
        }
    }
}

/// Log-spaced [low, high) frequency edges of every spectrum bar.
pub fn bar_ranges(sample_rate: u32) -> [(f32, f32); SPECTRUM_BARS] {
    let nyquist = sample_rate.max(1) as f32 * 0.5;
    let high = SPECTRUM_MAX_HZ.min(nyquist).max(SPECTRUM_MIN_HZ * 1.01);
    let log_ratio = (high / SPECTRUM_MIN_HZ).ln() / SPECTRUM_BARS as f32;
    let mut out = [(0.0_f32, 0.0_f32); SPECTRUM_BARS];
    for (i, slot) in out.iter_mut().enumerate() {
        let f0 = SPECTRUM_MIN_HZ * (log_ratio * i as f32).exp();
        let f1 = SPECTRUM_MIN_HZ * (log_ratio * (i + 1) as f32).exp();
        *slot = (f0.min(high), f1.min(high));
    }
    out
}

/// Real-input spectrum analyser with a Hann window.
pub struct SpectrumAnalyser {
    size: usize,
    window: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
    mags_db: Vec<f32>,
}

impl SpectrumAnalyser {
    /// Create an analyser for a fixed FFT size (2048 for the UI tap).
    pub fn new(size: usize) -> Self {
        let size = size.max(16).next_power_of_two();
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(size);
        let scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];
        let window: Vec<f32> = (0..size)
            .map(|i| {
                let x = std::f32::consts::TAU * i as f32 / size as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        Self {
            size,
            window,
            fft,
            buf: vec![Complex32::new(0.0, 0.0); size],
            scratch,
            mags_db: vec![-100.0; size / 2 + 1],
        }
    }

    /// FFT size in samples.
    pub fn size(&self) -> usize {
        self.size
    }

    /// Analyse the last size samples of the mono slice (older samples are zero
    /// padded). Returns one dB value per non-negative frequency bin.
    pub fn analyse(&mut self, mono: &[f32]) -> &[f32] {
        let n = self.size;
        // A short slice is left-zero-padded inside the FFT window (its last
        // samples sit at the end of the window, older samples are zero), as
        // the doc comment says. The old code zeroed *everything* when
        // `mono.len() < n`, turning every short analysis into -120 dB.
        let pad = n.saturating_sub(mono.len());
        let src_start = mono.len().saturating_sub(n);
        for (i, slot) in self.buf.iter_mut().enumerate() {
            let src = if i < pad {
                0.0
            } else {
                mono[src_start + (i - pad)]
            };
            let w = self.window[i];
            *slot = Complex32::new(if src.is_finite() { src * w } else { 0.0 }, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        let norm = 1.0 / (n as f32 * 0.5);
        for (i, m) in self.mags_db.iter_mut().enumerate() {
            let mag = self.buf[i].norm() * norm;
            *m = 20.0 * mag.max(1e-6).log10();
        }
        &self.mags_db
    }

    /// Most recent per-bin magnitudes in dBFS (`fft_size / 2 + 1` values).
    ///
    /// This is the linear FFT grid the reference-profile capture/matching code
    /// needs (`getFloatFrequencyData()` in the plugin), as opposed to the
    /// 64 log-spaced display bars returned by [`SpectrumAnalyser::bars`].
    pub fn db(&self) -> &[f32] {
        &self.mags_db
    }

    /// Fold the most recent analysis into 64 normalised bars.
    pub fn bars(&self, sample_rate: u32, out: &mut [f32]) {
        let ranges = bar_ranges(sample_rate);
        let bin_hz = sample_rate.max(1) as f32 / self.size as f32;
        let bins = self.mags_db.len();
        for (i, slot) in out.iter_mut().enumerate().take(SPECTRUM_BARS) {
            let (f0, f1) = ranges[i];
            let lo = ((f0 / bin_hz).floor() as usize).min(bins - 1);
            let hi = ((f1 / bin_hz).ceil() as usize).clamp(lo + 1, bins);
            let sum: f32 = self.mags_db[lo..hi].iter().sum();
            let mean = sum / (hi - lo) as f32;
            *slot = ((mean + 100.0) / 100.0).clamp(0.0, 1.0);
        }
    }

    /// Analyse a mono slice and write normalised bars directly.
    pub fn analyse_to_bars(&mut self, mono: &[f32], sample_rate: u32, out: &mut [f32]) {
        let _ = self.analyse(mono);
        self.bars(sample_rate, out);
    }

    /// Forget the last analysed spectrum (track change / seek): the next
    /// `db()` read before a fresh window is silence, not the old track.
    pub fn reset(&mut self) {
        self.mags_db.fill(-120.0);
    }
}

/// The 31-point equalizer curve the plugin strokes on its canvas.
///
/// Points are ordered from 20 Hz to 20 kHz; y grows downward (screen space).
pub fn curve_points(gains: &[f32], width: f32, height: f32) -> Vec<(f32, f32)> {
    let freqs = mm_core::EQ_FREQUENCIES;
    let log_min = SPECTRUM_MIN_HZ.log10();
    let log_max = SPECTRUM_MAX_HZ.log10();
    let span = (log_max - log_min).max(1e-6);
    let half = height * 0.5;
    gains
        .iter()
        .take(freqs.len())
        .enumerate()
        .map(|(i, g)| {
            let f = freqs[i].max(SPECTRUM_MIN_HZ);
            let x = (f.log10() - log_min) / span * width;
            let gain = if g.is_finite() {
                g.clamp(-6.0, 6.0)
            } else {
                0.0
            };
            let y = half - (gain / 6.0) * half;
            (x, y)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_ranges_span_twenty_to_twenty_k() {
        let r = bar_ranges(48_000);
        assert!((r[0].0 - 20.0).abs() < 1e-3);
        assert!((r[SPECTRUM_BARS - 1].1 - 20_000.0).abs() < 1.0);
        for pair in r.windows(2) {
            assert!(pair[1].0 >= pair[0].1 - 1e-3);
        }
    }

    #[test]
    fn bar_ranges_clamp_to_nyquist() {
        let r = bar_ranges(32_000);
        assert!((r[SPECTRUM_BARS - 1].1 - 16_000.0).abs() < 1.0);
    }

    #[test]
    fn curve_points_follow_plugin_mapping() {
        let mut gains = [0.0_f32; 31];
        gains[0] = 6.0;
        gains[30] = -6.0;
        let pts = curve_points(&gains, 310.0, 100.0);
        assert_eq!(pts.len(), 31);
        assert!((pts[0].0).abs() < 1e-3);
        assert!((pts[30].0 - 310.0).abs() < 1e-3);
        assert!((pts[0].1 - 0.0).abs() < 1e-3);
        assert!((pts[30].1 - 100.0).abs() < 1e-3);
        let mid = curve_points(&[0.0; 31], 310.0, 100.0);
        assert!((mid[15].1 - 50.0).abs() < 1e-3);
    }

    #[test]
    fn spectrum_peaks_on_a_bin_centred_sine() {
        let sr = 48_000u32;
        let mut a = SpectrumAnalyser::new(2048);
        let f = 1_000.0_f32;
        let mono: Vec<f32> = (0..2048)
            .map(|i| (std::f32::consts::TAU * f * i as f32 / sr as f32).sin() * 0.5)
            .collect();
        let db = a.analyse(&mono).to_vec();
        let bin = (f * 2048.0 / sr as f32).round() as usize;
        let peak = db[bin];
        // 0.5 amplitude sine on a Hann window is about -12 dB before
        // scalloping loss (1000 Hz falls between bins at 48 kHz / 2048).
        assert!(peak > -14.0 && peak < -11.0, "peak bin {peak} dB");
        let far = db[bin + 200];
        assert!(far < peak - 30.0);
        let mut bars = [0.0_f32; SPECTRUM_BARS];
        a.bars(sr, &mut bars);
        let loud = bars.iter().filter(|v| **v > 0.5).count();
        assert!((1..=6).contains(&loud), "loud bars {loud}");
    }

    #[test]
    fn a_short_slice_is_zero_padded_not_silenced() {
        let sr = 48_000u32;
        let mut a = SpectrumAnalyser::new(2048);
        let f = 1_000.0_f32;
        // 512 samples (a quarter of the FFT window) at bin-centred frequency.
        let mono: Vec<f32> = (0..512)
            .map(|i| (std::f32::consts::TAU * f * i as f32 / sr as f32).sin() * 0.5)
            .collect();
        let db = a.analyse(&mono).to_vec();
        let bin = (f * 2048.0 / sr as f32).round() as usize;
        // The Hann window tapers the first quarter of the window heavily, so
        // the peak is attenuated (~-33 dB) — but the old zero-fill made every
        // bin -120 dB. Any clearly visible peak proves the samples were kept.
        assert!(
            db[bin] > -60.0,
            "a short slice must still show its tone, got {} dB",
            db[bin]
        );
        assert!(db[bin] > -100.0 + 30.0);
        // A short all-zero slice still reads silence, not garbage.
        let silent = a.analyse(&vec![0.0_f32; 128]);
        assert!(silent.iter().all(|v| *v <= -100.0));
    }

    #[test]
    fn reset_forgets_the_last_spectrum() {
        let sr = 48_000u32;
        let mut a = SpectrumAnalyser::new(2048);
        let mono: Vec<f32> = (0..2048)
            .map(|i| (std::f32::consts::TAU * 1_000.0 * i as f32 / sr as f32).sin() * 0.5)
            .collect();
        a.analyse(&mono);
        let bin = (1_000.0 * 2048.0 / sr as f32).round() as usize;
        assert!(a.db()[bin] > -20.0);
        a.reset();
        assert!(
            a.db().iter().all(|v| *v <= -100.0),
            "after reset the old track's spectrum must not linger"
        );
    }

    #[test]
    fn meters_default_and_frame() {
        let m = Meters::new();
        assert_eq!(m.pre.len(), SPECTRUM_BARS);
        assert_eq!(m.post.len(), SPECTRUM_BARS);
        assert_eq!(m.peak_l_db, -120.0);
        let sf = m.spectrum_frame(44_100);
        assert_eq!(sf.sample_rate, 44_100);
        assert_eq!(sf.input.len(), SPECTRUM_BARS);
    }
}
