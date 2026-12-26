//! The DSP hook driven by the player thread, plus a metering-only fallback chain.
//!
//! The real equalizer lives in `mm-dsp` (`mm_dsp::Chain`, described in `docs/contracts.md`).
//! This crate deliberately does **not** depend on `mm-dsp`: it declares [`AudioChain`] and
//! accepts a `Box<dyn AudioChain + Send>` so the application can plug the real chain in with a
//! thin adapter. Until then [`PassthroughChain`] keeps the audio path complete and still
//! publishes real peak/RMS/spectrum metering for the visualiser.
//!
//! The chain is driven from the feeder thread (not the CPAL callback), so an implementation may
//! allocate inside `meters()`; `process()` itself should stay allocation free for a block.

use std::path::PathBuf;

use mm_core::EqSettings;

/// Notifications produced by an [`AudioChain`] for the player thread to drain
/// and forward as `PlayerEvent`s (FIX-08 / FIX-09).
///
/// The chain runs on the player/feeder thread, so notifications are queued
/// synchronously and drained on every player loop iteration — including when
/// `produced == 0`, the output is paused, or playback is stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioChainNotification {
    /// An external DSP provider was loaded and activated (it declared
    /// `FLAG_REPLACES_MAIN_CHAIN`).
    ExternalDspLoaded {
        /// Library path that was loaded.
        path: PathBuf,
        /// Correlating request identifier.
        request_id: u64,
        /// Plugin display name.
        name: String,
        /// Plugin version string.
        version: String,
        /// Always true for activated providers (non-replacing plugins are rejected).
        replaces_main_chain: bool,
    },
    /// External DSP failed to load, reload on rate change, or process (or lacked
    /// the replacement flag); the chain already restored the built-in chain.
    ExternalDspFailed {
        /// Library path involved.
        path: PathBuf,
        /// Correlating request identifier (`0` for unsolicited runtime failures).
        request_id: u64,
        /// Failure description.
        reason: String,
    },
    /// Spatial IR reload/resample failed; spatial has been disabled on the chain.
    SpatialFailed {
        /// Failure description.
        reason: String,
    },
}

/// Number of spectrum bins in every [`Meters`] snapshot (the UI visualiser is 64 bands wide).
pub const SPECTRUM_BINS: usize = 64;

/// Analysis window length used by the built-in spectrum estimator, in frames.
const ANALYSIS_FRAMES: usize = 512;

/// Lowest frequency of the spectrum estimator, in Hz.
const SPECTRUM_MIN_HZ: f32 = 20.0;

/// Highest frequency of the spectrum estimator, in Hz (clamped to Nyquist).
const SPECTRUM_MAX_HZ: f32 = 20_000.0;

/// Metering snapshot published by a chain.
///
/// All levels are linear (0.0..=1.0) except `gain_reduction_db`; `pre` and `post` hold
/// magnitudes in the same units as `SpectrumFrame` (0.0..=1.0, length [`SPECTRUM_BINS`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Meters {
    /// Peak level per channel (L, R) after processing.
    pub peak: [f32; 2],
    /// RMS level per channel (L, R) after processing.
    pub rms: [f32; 2],
    /// Limiter gain reduction in dB (positive means the limiter is pulling the level down).
    pub gain_reduction_db: f32,
    /// Pre-chain spectrum magnitudes.
    pub pre: Vec<f32>,
    /// Post-chain spectrum magnitudes.
    pub post: Vec<f32>,
}

impl Default for Meters {
    fn default() -> Self {
        Self {
            peak: [0.0; 2],
            rms: [0.0; 2],
            gain_reduction_db: 0.0,
            pre: Vec::new(),
            post: Vec::new(),
        }
    }
}

/// Post-EQ analyser spectrum in dBFS, one value per linear FFT bin.
///
/// This is the `analyserOutput.getFloatFrequencyData()` the plugin's reference
/// capture reads: `bins_db.len() == fft_size / 2 + 1` (the Nyquist bin
/// included). The player averages these frames for capture and matching; the
/// tap lives after the 31-band EQ inside the chain, so a chain that has no EQ
/// output to report (for example [`PassthroughChain`]) returns `None` from
/// [`AudioChain::reference_spectrum`] instead of inventing data.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceSpectrum {
    /// Sample rate the analysis was taken at.
    pub sample_rate: u32,
    /// FFT size behind the analysis (2048 for the plugin's analysers).
    pub fft_size: u32,
    /// Per-bin magnitudes in dBFS.
    pub bins_db: Vec<f32>,
    /// Monotonic counter: the same value means "no new analysis since last poll".
    pub sequence: u64,
}

/// A stereo `f32` DSP chain processed in place on an interleaved buffer.
///
/// This mirrors `mm_dsp::DspChain` from `docs/contracts.md` one-for-one, so the adapter the
/// application writes forwards one method per method:
///
/// `struct DspAdapter(mm_dsp::Chain);`
///
/// - `process(buf, sr)` forwards to `Chain::process`
/// - `set_settings(&EqSettings)` forwards to `Chain::set_settings`
/// - `meters()` maps the chain meters onto [`Meters`]
/// - `reset()` forwards to `Chain::reset`
pub trait AudioChain: Send {
    /// Process one interleaved stereo block in place (`buf.len() / 2` frames).
    fn process(&mut self, buf: &mut [f32], sample_rate: u32);

    /// Apply a new settings snapshot. Called off the audio callback, so cloning is fine.
    fn set_settings(&mut self, eq: &EqSettings);

    /// Latest metering snapshot (called about 30 times per second).
    fn meters(&self) -> Meters;

    /// Post-EQ analyser spectrum in dBFS, when the chain can expose one.
    ///
    /// Reference-profile capture and matching (`docs/research/moekoe-31band-eq-spec.md`
    /// §9) need the linear-bin analyser data the plugin reads from
    /// `analyserOutput`, not the 64 display bars in [`Meters`]. Called from the
    /// player thread, never from the audio callback, so allocating is fine.
    fn reference_spectrum(&self) -> Option<ReferenceSpectrum> {
        None
    }

    /// Apply the Audio settings 输出抖动 switch to the dither stage.
    ///
    /// Chains without a configurable dither stage ignore it.
    fn set_dither_output(&mut self, enabled: bool) {
        let _ = enabled;
    }

    /// Apply local spatial-effect settings and an optional IR path (M5-09).
    /// The default implementation ignores them (passthrough/test chains).
    fn apply_spatial(
        &mut self,
        settings: &mm_core::SpatialSettings,
        ir_path: Option<&std::path::Path>,
    ) -> Result<(), String> {
        let _ = (settings, ir_path);
        Ok(())
    }

    /// Load (Some) or unload (None) an external DSP provider library (M5-10).
    ///
    /// `request_id` correlates notifications with the caller's request.
    fn apply_external_dsp(
        &mut self,
        path: Option<&std::path::Path>,
        request_id: u64,
    ) -> Result<(), String> {
        let _ = (path, request_id);
        Ok(())
    }

    /// Prepare the chain for a new device sample rate on the **control thread**
    /// (before `process` is called at the new rate). Implementations may reload
    /// filters, spatial IRs and external DSP hosts here; failure should disable
    /// the failing stage and push an [`AudioChainNotification`] rather than
    /// stopping audio playback.
    fn prepare_sample_rate(&mut self, sample_rate: u32) -> Result<(), String> {
        let _ = sample_rate;
        Ok(())
    }

    /// Drain queued [`AudioChainNotification`]s (called on every player loop).
    fn drain_notifications(&mut self) -> Vec<AudioChainNotification> {
        Vec::new()
    }

    /// Reset all order-sensitive state (seek, track change, device change).
    fn reset(&mut self);

    /// Output latency of look-ahead/linear-phase paths, in frames.
    fn latency_frames(&self, sample_rate: u32) -> u32 {
        let _ = sample_rate;
        0
    }
}

/// A DSP chain that passes audio through untouched and only measures it.
///
/// Used when `mm-dsp` is not wired in yet (and in tests). It still fills `pre`/`post` with a
/// real 64-band magnitude spectrum so the visualiser is never blank.
#[derive(Debug, Clone)]
pub struct PassthroughChain {
    bins: usize,
    peak: [f32; 2],
    rms: [f32; 2],
    pre: Vec<f32>,
    post: Vec<f32>,
    window: Vec<f32>,
    analysis: Vec<f32>,
    enabled: bool,
}

impl Default for PassthroughChain {
    fn default() -> Self {
        Self::new(SPECTRUM_BINS)
    }
}

impl PassthroughChain {
    /// Build a passthrough chain publishing `bins` spectrum bins (clamped to 8..=512).
    pub fn new(bins: usize) -> Self {
        let bins = bins.clamp(8, 512);
        Self {
            bins,
            peak: [0.0; 2],
            rms: [0.0; 2],
            pre: vec![0.0; bins],
            post: vec![0.0; bins],
            window: hann_window(ANALYSIS_FRAMES),
            analysis: Vec::with_capacity(ANALYSIS_FRAMES),
            enabled: true,
        }
    }

    /// Whether the (bypassed) EQ is conceptually engaged; kept for parity with the real chain.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
}

impl AudioChain for PassthroughChain {
    fn process(&mut self, buf: &mut [f32], sample_rate: u32) {
        let frames = buf.len() / 2;
        if frames == 0 {
            return;
        }
        let mut block_peak = [0.0_f32; 2];
        let mut block_sum = [0.0_f32; 2];
        for frame in buf.as_chunks::<2>().0 {
            for (ch, sample) in frame.iter().enumerate() {
                let abs = sample.abs();
                if abs > block_peak[ch] {
                    block_peak[ch] = abs;
                }
                block_sum[ch] += sample * sample;
            }
            self.analysis.push(0.5 * (frame[0] + frame[1]));
            if self.analysis.len() >= ANALYSIS_FRAMES {
                let magnitudes =
                    spectrum_magnitudes(&self.analysis, &self.window, self.bins, sample_rate);
                for (slot, value) in self.pre.iter_mut().zip(magnitudes.iter()) {
                    // Fast attack, slow release, so the bars do not flicker.
                    *slot = value.max(*slot * 0.72);
                }
                self.analysis.clear();
            }
        }
        let inv_frames = 1.0 / frames as f32;
        for ch in 0..2 {
            self.peak[ch] = block_peak[ch].max(self.peak[ch] * 0.80);
            let block_rms = (block_sum[ch] * inv_frames).max(0.0).sqrt();
            // Instant attack, exponential release: the meter tracks the first block exactly and
            // then falls at a readable rate instead of averaging a transient away.
            self.rms[ch] = block_rms.max(self.rms[ch] * 0.80);
        }
        // The passthrough does not change the signal, so post == pre.
        self.post.clear();
        self.post.extend_from_slice(&self.pre);
    }

    fn set_settings(&mut self, eq: &EqSettings) {
        self.enabled = eq.enabled && !eq.plugin_disabled;
    }

    fn meters(&self) -> Meters {
        Meters {
            peak: self.peak,
            rms: self.rms,
            gain_reduction_db: 0.0,
            pre: self.pre.clone(),
            post: self.post.clone(),
        }
    }

    fn reset(&mut self) {
        self.peak = [0.0; 2];
        self.rms = [0.0; 2];
        self.pre.iter_mut().for_each(|v| *v = 0.0);
        self.post.iter_mut().for_each(|v| *v = 0.0);
        self.analysis.clear();
    }
}

/// A periodic Hann window of `len` samples.
pub fn hann_window(len: usize) -> Vec<f32> {
    if len < 2 {
        return vec![1.0; len];
    }
    let tau = std::f32::consts::TAU;
    (0..len)
        .map(|n| 0.5 - 0.5 * (tau * n as f32 / len as f32).cos())
        .collect()
}

/// Log-spaced frequency of spectrum bin `bin` of `bins`, bounded by Nyquist.
pub fn bin_frequency(bin: usize, bins: usize, sample_rate: u32) -> f32 {
    let nyquist = (sample_rate as f32) * 0.5;
    let high = SPECTRUM_MAX_HZ.min(nyquist.max(SPECTRUM_MIN_HZ));
    if bins <= 1 {
        return SPECTRUM_MIN_HZ;
    }
    let ratio = (high / SPECTRUM_MIN_HZ).powf(bin as f32 / (bins - 1) as f32);
    (SPECTRUM_MIN_HZ * ratio).clamp(SPECTRUM_MIN_HZ, high)
}

/// Magnitude spectrum (0.0..=1.0) of `samples` at `bins` log-spaced frequencies.
///
/// A full-scale sine at a bin centre yields about 1.0; the result is floored at -90 dB so
/// silence maps to 0.0. The window is truncated to the sample block length.
pub fn spectrum_magnitudes(
    samples: &[f32],
    window: &[f32],
    bins: usize,
    sample_rate: u32,
) -> Vec<f32> {
    let bins = bins.max(1);
    let n = samples.len().min(window.len());
    if n == 0 || sample_rate == 0 {
        return vec![0.0; bins];
    }
    let mut out = Vec::with_capacity(bins);
    for bin in 0..bins {
        let freq = bin_frequency(bin, bins, sample_rate);
        let omega = std::f32::consts::TAU * freq / sample_rate as f32;
        let mut re = 0.0_f32;
        let mut im = 0.0_f32;
        let mut normaliser = 0.0_f32;
        for i in 0..n {
            let w = window.get(i).copied().unwrap_or(1.0);
            let sample = samples.get(i).copied().unwrap_or(0.0) * w;
            normaliser += w;
            let phase = omega * i as f32;
            re += sample * phase.cos();
            im -= sample * phase.sin();
        }
        let norm = if normaliser > 0.0 {
            2.0 / normaliser
        } else {
            0.0
        };
        let magnitude = ((re * re + im * im).sqrt() * norm).max(0.0);
        out.push(db_to_unit(magnitude));
    }
    out
}

/// Map a linear magnitude to a 0.0..=1.0 bar value with a -90 dB floor.
fn db_to_unit(magnitude: f32) -> f32 {
    let db = 20.0 * magnitude.max(1.0e-9).log10();
    ((db + 90.0) / 90.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sample_rate: u32, len: usize) -> Vec<f32> {
        (0..len)
            .map(|n| (std::f32::consts::TAU * freq * n as f32 / sample_rate as f32).sin() * 0.9)
            .collect()
    }

    fn argmax(values: &[f32]) -> usize {
        let mut best = 0;
        for (i, v) in values.iter().enumerate() {
            if *v > values[best] {
                best = i;
            }
        }
        best
    }

    #[test]
    fn spectrum_peak_lands_on_the_played_frequency() {
        let sr = 48_000;
        let window = hann_window(ANALYSIS_FRAMES);
        let block = sine(1_000.0, sr, ANALYSIS_FRAMES);
        let mags = spectrum_magnitudes(&block, &window, SPECTRUM_BINS, sr);
        assert_eq!(mags.len(), SPECTRUM_BINS);
        let peak_bin = argmax(&mags);
        let expected = (0..SPECTRUM_BINS)
            .min_by(|a, b| {
                let fa = (bin_frequency(*a, SPECTRUM_BINS, sr) - 1_000.0).abs();
                let fb = (bin_frequency(*b, SPECTRUM_BINS, sr) - 1_000.0).abs();
                fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(0);
        assert!(
            peak_bin.abs_diff(expected) <= 1,
            "peak bin {peak_bin} expected near {expected}"
        );
        assert!(
            mags[peak_bin] > 0.6,
            "1 kHz tone should be near full scale: {}",
            mags[peak_bin]
        );
    }

    #[test]
    fn silence_maps_to_zero_and_passthrough_reports_levels() {
        let sr = 44_100;
        let window = hann_window(ANALYSIS_FRAMES);
        let silence = vec![0.0_f32; ANALYSIS_FRAMES];
        assert!(
            spectrum_magnitudes(&silence, &window, 8, sr)
                .iter()
                .all(|v| *v == 0.0)
        );

        let mut chain = PassthroughChain::new(SPECTRUM_BINS);
        let mut buf = sine(440.0, sr, 4_096);
        for sample in buf.iter_mut() {
            *sample *= 0.5;
        }
        chain.process(&mut buf, sr);
        let meters = chain.meters();
        assert!(
            meters.peak[0] > 0.4 && meters.peak[0] <= 0.51,
            "peak {}",
            meters.peak[0]
        );
        assert!(
            meters.rms[0] > 0.2 && meters.rms[0] < 0.5,
            "rms {}",
            meters.rms[0]
        );
        assert_eq!(meters.pre.len(), SPECTRUM_BINS);
        assert_eq!(meters.pre, meters.post);
        assert!(meters.pre.iter().any(|v| *v > 0.0));
        chain.reset();
        assert_eq!(chain.meters().peak, [0.0; 2]);
    }
}
