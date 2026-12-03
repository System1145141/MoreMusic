//! Reference-spectrum capture and matching, following the plugin's own maths.
//!
//! `docs/research/moekoe-31band-eq-spec.md` §9 is the contract:
//!
//! - **capture** averages **250** frames of `analyserOutput.getFloatFrequencyData()`,
//!   skipping non-finite values, and stores `{sampleRate, fftSize, frequencyData,
//!   timestamp, frameCount}`;
//! - **match** averages **30** frames, refuses to run when `sampleRate`/`fftSize`
//!   differ from the reference (`sample_rate_mismatch`), averages every band over
//!   `centerBin ± 2`, and writes `gain = clamp((ref − cur) * 0.5, ±6)` into the
//!   band gains.
//!
//! The profile stores dBFS per linear FFT bin (`fft_size / 2` values, the
//! analyser array the plugin keeps), so a captured profile is interchangeable
//! with the plugin's JSON instead of being a 64-bar display snapshot.
//!
//! Everything here is pure: the player feeds it windows and it returns values,
//! which is also how the unit tests exercise it with synthetic spectra.

use mm_core::eq::{EQ_BAND_COUNT, EQ_FREQUENCIES, GAIN_MAX, GAIN_MIN, ReferenceProfile};

/// Frames averaged by a capture (spec §9, 250 `requestAnimationFrame` reads).
pub const CAPTURE_FRAMES: u32 = 250;
/// Frames averaged by a match (spec §9, 30 reads).
pub const MATCH_FRAMES: u32 = 30;
/// Half-width of the per-band bin neighbourhood (`centerBin ± 2`, spec §9).
pub const MATCH_HALF_BINS: usize = 2;
/// Share of the dB difference applied as gain (`gain = clamp(diff * 0.5, ±6)`).
pub const MATCH_SCALE: f32 = 0.5;
/// Level written for a bin that never produced a finite value (analyser floor).
pub const SILENCE_DB: f32 = -100.0;

/// Why a match was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchError {
    /// The reference was captured at another sample rate.
    SampleRateMismatch {
        /// Rate stored in the profile.
        reference: u32,
        /// Rate of the live analyser.
        current: u32,
    },
    /// The reference was captured with another FFT size.
    FftSizeMismatch {
        /// Reference FFT size.
        reference: u32,
        /// FFT size of the live analyser.
        current: u32,
    },
    /// The profile carries no usable bins.
    EmptyReference,
}

impl std::fmt::Display for MatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SampleRateMismatch { reference, current } => write!(
                f,
                "参考频谱的采样率 {reference} Hz 与当前 {current} Hz 不一致，未发送匹配（sample_rate_mismatch）"
            ),
            Self::FftSizeMismatch { reference, current } => write!(
                f,
                "参考频谱的 FFT 长度 {reference} 与当前 {current} 不一致，未发送匹配（sample_rate_mismatch）"
            ),
            Self::EmptyReference => write!(f, "参考频谱没有有效数据，先重新捕获一次参考"),
        }
    }
}

/// Running per-bin average of analyser frames.
///
/// Frames are fed as dBFS bins; non-finite bins (`NaN`, `-Infinity`, which a
/// silent `AnalyserNode` reports) are skipped per bin, exactly like the
/// plugin's `!isFinite` guard. A repeated `sequence` is ignored so polling the
/// tap faster than the FFT runs cannot weight a window more than once.
#[derive(Debug, Clone)]
pub struct SpectrumAverage {
    sample_rate: u32,
    fft_size: u32,
    bins: usize,
    want: u32,
    sum: Vec<f32>,
    counts: Vec<u32>,
    frames: u32,
    last_sequence: Option<u64>,
}

impl SpectrumAverage {
    /// Start averaging `want` frames of an `fft_size` analyser at `sample_rate`.
    ///
    /// Only `fft_size / 2` bins are kept: that is the length of the plugin's
    /// `frequencyData` array (`getFloatFrequencyData()` excludes Nyquist).
    pub fn new(sample_rate: u32, fft_size: u32, want: u32) -> Self {
        let bins = (fft_size as usize / 2).max(1);
        Self {
            sample_rate,
            fft_size,
            bins,
            want: want.max(1),
            sum: vec![0.0; bins],
            counts: vec![0; bins],
            frames: 0,
            last_sequence: None,
        }
    }

    /// Sample rate the average was started for.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// FFT size the average was started for.
    pub fn fft_size(&self) -> u32 {
        self.fft_size
    }

    /// Frames accepted so far.
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Frames the average still needs.
    pub fn want(&self) -> u32 {
        self.want
    }

    /// True once enough frames were averaged.
    pub fn is_ready(&self) -> bool {
        self.frames >= self.want
    }

    /// Add one analyser frame. Returns `true` when it counted.
    pub fn push(&mut self, bins_db: &[f32], sequence: Option<u64>) -> bool {
        if let Some(sequence) = sequence
            && self.last_sequence == Some(sequence)
        {
            return false;
        }
        if sequence.is_some() {
            self.last_sequence = sequence;
        }
        let mut valid = 0u32;
        for (bin, value) in bins_db.iter().take(self.bins).enumerate() {
            if value.is_finite() {
                self.sum[bin] += *value;
                self.counts[bin] += 1;
                valid += 1;
            }
        }
        if valid == 0 {
            return false;
        }
        self.frames += 1;
        true
    }

    /// Per-bin average in dBFS; bins that never produced a value fall back to
    /// [`SILENCE_DB`]. Length is `fft_size / 2` (the plugin's array length).
    pub fn average(&self) -> Vec<f32> {
        self.sum
            .iter()
            .zip(self.counts.iter())
            .map(|(sum, count)| {
                if *count == 0 {
                    SILENCE_DB
                } else {
                    sum / *count as f32
                }
            })
            .collect()
    }

    /// Freeze the average into the profile the plugin stores with the settings.
    pub fn finish(&self, timestamp: u64) -> ReferenceProfile {
        ReferenceProfile {
            sample_rate: self.sample_rate,
            fft_size: self.fft_size,
            frequency_data: self.average(),
            timestamp,
            frame_count: self.frames,
        }
    }
}

/// Bin index of `frequency` on the analyser's linear grid.
///
/// Matches the plugin's `round(f / nyquist * binCount)` with
/// `binCount = fftSize / 2` (spec §13.1), i.e. `round(f * fftSize / sampleRate)`.
fn center_bin(frequency: f32, fft_size: u32, sample_rate: u32, bins: usize) -> usize {
    if bins == 0 || sample_rate == 0 {
        return 0;
    }
    let bin = (f64::from(frequency) * f64::from(fft_size) / f64::from(sample_rate)).round();
    (bin.max(0.0) as usize).min(bins - 1)
}

/// Mean of `values[lo..=hi]` (`lo <= hi`, both in range).
fn mean(values: &[f32], lo: usize, hi: usize) -> f32 {
    let lo = lo.min(values.len().saturating_sub(1));
    let hi = hi.min(values.len().saturating_sub(1)).max(lo);
    let slice = &values[lo..=hi];
    if slice.is_empty() {
        return SILENCE_DB;
    }
    slice.iter().sum::<f32>() / slice.len() as f32
}

/// Band gains for matching `current` against `reference`.
///
/// Refuses a mismatched sample rate or FFT size before anything is sent to the
/// EQ, then computes every band as `clamp((ref − cur) * 0.5, −6, +6)` from the
/// `centerBin ± 2` neighbourhood. The result replaces the 31 gains, like the
/// plugin's `setEQGains`.
pub fn matched_gains(
    reference: &ReferenceProfile,
    current: &SpectrumAverage,
) -> Result<[f32; EQ_BAND_COUNT], MatchError> {
    if reference.sample_rate != current.sample_rate {
        return Err(MatchError::SampleRateMismatch {
            reference: reference.sample_rate,
            current: current.sample_rate,
        });
    }
    if reference.fft_size != current.fft_size {
        return Err(MatchError::FftSizeMismatch {
            reference: reference.fft_size,
            current: current.fft_size,
        });
    }
    let bins = current.bins;
    if bins == 0 || reference.frequency_data.len() < bins {
        return Err(MatchError::EmptyReference);
    }
    let reference_bins = &reference.frequency_data[..bins];
    let current_bins = current.average();

    let mut gains = [0.0_f32; EQ_BAND_COUNT];
    for (band, frequency) in EQ_FREQUENCIES.iter().enumerate().take(EQ_BAND_COUNT) {
        let center = center_bin(*frequency, current.fft_size, current.sample_rate, bins);
        let lo = center.saturating_sub(MATCH_HALF_BINS);
        let hi = (center + MATCH_HALF_BINS).min(bins - 1);
        let diff = mean(reference_bins, lo, hi) - mean(&current_bins, lo, hi);
        gains[band] = (diff * MATCH_SCALE).clamp(GAIN_MIN, GAIN_MAX);
    }
    Ok(gains)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;
    const FFT: u32 = 2048;

    fn flat(level: f32) -> Vec<f32> {
        vec![level; FFT as usize / 2]
    }

    fn average_of(frames: &[Vec<f32>], want: u32) -> SpectrumAverage {
        let mut acc = SpectrumAverage::new(SR, FFT, want);
        for (i, frame) in frames.iter().enumerate() {
            assert!(acc.push(frame, Some(i as u64)), "frame {i} was rejected");
        }
        acc
    }

    #[test]
    fn capture_averages_250_frames_and_reports_the_count() {
        let frames = vec![flat(-20.0); CAPTURE_FRAMES as usize];
        let acc = average_of(&frames, CAPTURE_FRAMES);
        assert!(acc.is_ready());
        assert_eq!(acc.frames(), CAPTURE_FRAMES);

        let profile = acc.finish(1_700_000_000);
        assert_eq!(profile.sample_rate, SR);
        assert_eq!(profile.fft_size, FFT);
        assert_eq!(profile.frame_count, CAPTURE_FRAMES);
        // The plugin's array is fftSize / 2 long (Nyquist bin excluded).
        assert_eq!(profile.frequency_data.len(), FFT as usize / 2);
        assert!(
            profile
                .frequency_data
                .iter()
                .all(|v| (*v + 20.0).abs() < 1e-3)
        );
    }

    #[test]
    fn capture_skips_non_finite_bins_and_repeated_sequences() {
        let mut acc = SpectrumAverage::new(SR, FFT, CAPTURE_FRAMES);

        // A silent AnalyserNode reports NaN / -Infinity: neither may poison a
        // bin, and a frame with no finite value at all does not count.
        let mut silent = flat(f32::NEG_INFINITY);
        silent[0] = f32::NAN;
        assert!(!acc.push(&silent, Some(0)));
        assert_eq!(acc.frames(), 0);

        // Same sequence twice: the second read is the same analysis window.
        assert!(acc.push(&flat(-30.0), Some(1)));
        assert!(!acc.push(&flat(-10.0), Some(1)));
        assert_eq!(acc.frames(), 1);

        // A frame with one bad bin still counts once, and the bad bin stays out
        // of that bin's average.
        let mut mixed = flat(-30.0);
        mixed[5] = f32::NAN;
        assert!(acc.push(&mixed, Some(2)));
        assert_eq!(acc.frames(), 2);

        let avg = acc.average();
        assert!((avg[0] + 30.0).abs() < 1e-3, "bin 0 = {}", avg[0]);
        assert!((avg[5] + 30.0).abs() < 1e-3, "bin 5 = {}", avg[5]);
    }

    #[test]
    fn match_clamps_the_half_diff_to_the_plugin_range() {
        // Reference 20 dB louder than the live signal: raw correction would be
        // +10 dB, the plugin clamps to +6.
        let reference = average_of(&[flat(-10.0)], 1).finish(0);
        let live = vec![flat(-30.0); MATCH_FRAMES as usize];
        let current = average_of(&live, MATCH_FRAMES);
        let gains = matched_gains(&reference, &current).expect("match");
        assert!(gains.iter().all(|g| (*g - 6.0).abs() < 1e-6), "{gains:?}");

        let reference = average_of(&[flat(-50.0)], 1).finish(0);
        let gains = matched_gains(&reference, &current).expect("match");
        assert!(gains.iter().all(|g| (*g + 6.0).abs() < 1e-6), "{gains:?}");

        // Inside the clamp the scale really is 0.5, not the old *90 dB.
        let reference = average_of(&[flat(-26.0)], 1).finish(0);
        let gains = matched_gains(&reference, &current).expect("match");
        assert!(gains.iter().all(|g| (*g - 2.0).abs() < 1e-6), "{gains:?}");
    }

    #[test]
    fn match_averages_the_center_bin_plus_minus_two() {
        let mut reference = flat(-40.0);
        let center = center_bin(1_000.0, FFT, SR, FFT as usize / 2);
        // Only the outer edge of the neighbourhood carries signal: with a ±2
        // average it contributes one fifth of a +50 dB bump to the band.
        reference[center - MATCH_HALF_BINS] = 10.0;
        let reference = average_of(&[reference], 1).finish(0);
        let live = vec![flat(-40.0); MATCH_FRAMES as usize];
        let current = average_of(&live, MATCH_FRAMES);

        let gains = matched_gains(&reference, &current).expect("match");
        let band = EQ_FREQUENCIES
            .iter()
            .position(|f| (f - 1_000.0).abs() < 1e-3)
            .expect("1 kHz band");
        // diff = (10 + 4 * -40) / 5 - (-40) = 10 dB -> 5 dB.
        assert!(
            (gains[band] - 5.0).abs() < 1e-3,
            "1 kHz band = {} dB, expected 5",
            gains[band]
        );
        // A band far away is unaffected.
        assert!(gains[0].abs() < 1e-6, "20 Hz band = {}", gains[0]);
    }

    #[test]
    fn match_refuses_a_rate_or_fft_mismatch() {
        let reference = average_of(&[flat(-20.0)], 1).finish(0);
        let mut other_rate = SpectrumAverage::new(44_100, FFT, MATCH_FRAMES);
        other_rate.push(&flat(0.0), Some(0));
        assert_eq!(
            matched_gains(&reference, &other_rate),
            Err(MatchError::SampleRateMismatch {
                reference: SR,
                current: 44_100
            })
        );

        let mut other_fft = SpectrumAverage::new(SR, 4096, MATCH_FRAMES);
        other_fft.push(&flat(0.0), Some(0));
        assert_eq!(
            matched_gains(&reference, &other_fft),
            Err(MatchError::FftSizeMismatch {
                reference: FFT,
                current: 4096
            })
        );
    }

    #[test]
    fn empty_reference_is_rejected() {
        let mut reference = average_of(&[flat(-20.0)], 1).finish(0);
        reference.frequency_data.clear();
        let live = vec![flat(-20.0); MATCH_FRAMES as usize];
        let current = average_of(&live, MATCH_FRAMES);
        assert_eq!(
            matched_gains(&reference, &current),
            Err(MatchError::EmptyReference)
        );
    }

    #[test]
    fn bands_map_onto_the_linear_bin_grid() {
        // 20 Hz sits on bin 1 and 20 kHz on bin 853 at 48 kHz / 2048.
        assert_eq!(center_bin(20.0, FFT, SR, 1024), 1);
        assert_eq!(center_bin(1_000.0, FFT, SR, 1024), 43);
        assert_eq!(center_bin(20_000.0, FFT, SR, 1024), 853);
        // Out-of-range requests clamp instead of panicking.
        assert_eq!(center_bin(40_000.0, FFT, SR, 1024), 1023);
    }
}
