//! Sample-rate conversion only (pitch-preserving speed lives in [`crate::tempo`]).
//!
//! The [`Resampler`] converts interleaved audio from the source sample rate to the device sample
//! rate using [`rubato::Async`] with sinc interpolation. Playback speed is deliberately *not*
//! accepted here: multiplying the resampling ratio by the speed changes pitch (chipmunk-style
//! time compression), so the player applies a pitch-preserving [`crate::tempo::TempoStretcher`]
//! at the source rate before this resampler. The effective ratio is therefore pure sample-rate
//! conversion, `out_rate / in_rate`.
//!
//! The [`Resampler`] wrapper accepts input of *any* length: it buffers whatever does not fill a
//! whole internal chunk and returns every output frame that is ready, so the player can hand it
//! arbitrary decode-block sizes.
//!
//! When the rates match the wrapper is a true bypass and copies the input, which makes gapless
//! playback bit-exact for the common case (44.1/48 kHz source on a device running at the same
//! rate), and keeps the 1.0x tempo bypass bit-exact end to end.

use mm_core::{MError, Result as MResult};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Resampler as _Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

/// Frames per internal resampling chunk. Small enough to keep latency low, large enough that the
/// sinc filter stays efficient.
const CHUNK_FRAMES: usize = 512;

/// Head-room around the creation ratio. The clamped rate range spans 8 kHz..384 kHz (ratio up
/// to 48x), so 64 keeps every accepted rate pair inside rubato's adjustable window.
const MAX_RELATIVE_RATIO: f64 = 64.0;

/// Lowest playback speed accepted by the tempo stage (re-exported for the `mm-audio` API).
pub use crate::tempo::{MAX_SPEED, MIN_SPEED};

/// A stereo (or n-channel) interleaved resampler from `in_rate` to `out_rate`.
///
/// This is pure sample-rate conversion: playback speed is handled upstream by
/// [`crate::tempo::TempoStretcher`] and never changes the ratio here.
pub struct Resampler {
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    base_ratio: f64,
    inner: Async<f32>,
    /// Interleaved input-rate samples not yet handed to the resampler.
    pending: Vec<f32>,
    /// Reusable output chunk buffer (interleaved, device rate).
    scratch: Vec<f32>,
    /// Set after an internal error so a broken resampler degrades to silence instead of spamming
    /// the log every chunk.
    faulted: bool,
}

impl std::fmt::Debug for Resampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resampler")
            .field("channels", &self.channels)
            .field("in_rate", &self.in_rate)
            .field("out_rate", &self.out_rate)
            .field("pending_frames", &self.pending_frames())
            .field("faulted", &self.faulted)
            .finish()
    }
}

impl Resampler {
    /// Create a resampler for `channels` interleaved channels, both rates in Hz.
    ///
    /// Rates are clamped to `8_000..=384_000` so a corrupt file can not make rubato allocate an
    /// absurd filter.
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> MResult<Self> {
        let in_rate = in_rate.clamp(8_000, 384_000);
        let out_rate = out_rate.clamp(8_000, 384_000);
        let channels = channels.clamp(1, 8);
        let base_ratio = f64::from(out_rate) / f64::from(in_rate);
        let inner = Self::build(base_ratio, channels)?;
        Ok(Self {
            channels,
            in_rate,
            out_rate,
            base_ratio,
            inner,
            pending: Vec::with_capacity(CHUNK_FRAMES * channels * 2),
            scratch: vec![0.0; CHUNK_FRAMES * channels * 2],
            faulted: false,
        })
    }

    fn build(ratio: f64, channels: usize) -> MResult<Async<f32>> {
        let params = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2)
            .oversampling_factor(256)
            .interpolation(SincInterpolationType::Cubic);
        Async::<f32>::new_sinc(
            ratio,
            MAX_RELATIVE_RATIO,
            &params,
            CHUNK_FRAMES,
            channels,
            FixedAsync::Input,
        )
        .map_err(|err| MError::Audio(format!("resampler init failed: {err}")))
    }

    /// Source sample rate in Hz.
    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    /// Device sample rate in Hz.
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Channel count of both sides.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Resampling ratio: output frames per input frame (`out_rate / in_rate`).
    ///
    /// Independent of playback speed; speed is applied upstream by
    /// [`crate::tempo::TempoStretcher`].
    pub fn ratio(&self) -> f64 {
        self.base_ratio
    }

    /// True when audio passes through untouched (same rates).
    pub fn is_bypass(&self) -> bool {
        !self.faulted && self.in_rate == self.out_rate
    }

    /// Interleaved input frames currently buffered inside the wrapper.
    pub fn pending_frames(&self) -> usize {
        self.pending.len() / self.channels
    }

    /// Approximate filter latency in device frames, useful for A/V sync reporting.
    pub fn latency_frames(&self) -> u32 {
        if self.is_bypass() { 0 } else { 64 }
    }

    /// Drop internal state (used on seek).
    ///
    /// rubato's `reset()` restores the creation ratio, which is exactly this
    /// resampler's fixed sample-rate ratio, so there is no speed ratio to push
    /// back afterwards any more.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.inner.reset();
    }

    /// Resample `input` (interleaved at [`Resampler::in_rate`]) and return every ready output frame
    /// as interleaved samples at [`Resampler::out_rate`].
    ///
    /// The returned vector may be empty when the input did not fill a whole internal chunk. A
    /// broken resampler degrades to silence after logging once rather than panicking.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.faulted || input.is_empty() {
            return Vec::new();
        }
        if self.is_bypass() {
            return input.to_vec();
        }
        self.pending.extend_from_slice(input);
        let mut out: Vec<f32> = Vec::with_capacity(input.len() + CHUNK_FRAMES * self.channels);
        loop {
            let need_frames = self.inner.input_frames_next();
            let need_samples = need_frames * self.channels;
            if self.pending.len() < need_samples {
                break;
            }
            let chunk: Vec<f32> = self.pending.drain(..need_samples).collect();
            match self.run_chunk(&chunk, need_frames, None) {
                Ok(frames) => {
                    let samples = (frames * self.channels).min(self.scratch.len());
                    out.extend_from_slice(&self.scratch[..samples]);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "resampler chunk failed; muting output");
                    self.faulted = true;
                    return Vec::new();
                }
            }
        }
        out
    }

    /// Emit the tail that is still buffered, padding the last partial chunk with silence.
    ///
    /// The returned frames include the filter delay (about [`Resampler::latency_frames`]) of
    /// trailing silence, which the player sends to the device before switching tracks.
    pub fn flush(&mut self) -> Vec<f32> {
        if self.faulted || self.pending.is_empty() {
            return Vec::new();
        }
        let frames = self.pending_frames();
        let chunk = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        if self.is_bypass() {
            return chunk;
        }
        match self.run_chunk(&chunk, frames, Some(frames)) {
            Ok(produced) => {
                let samples = (produced * self.channels).min(self.scratch.len());
                out.extend_from_slice(&self.scratch[..samples]);
            }
            Err(err) => {
                tracing::warn!(error = %err, "resampler flush failed");
                self.faulted = true;
            }
        }
        out
    }

    /// Run one internal chunk. `partial` is the number of valid input frames when the chunk is
    /// shorter than [`Resampler::input_frames_next`].
    fn run_chunk(
        &mut self,
        chunk: &[f32],
        frames: usize,
        partial: Option<usize>,
    ) -> MResult<usize> {
        let out_frames = self.inner.output_frames_next();
        let needed = out_frames * self.channels;
        if self.scratch.len() < needed {
            self.scratch.resize(needed, 0.0);
        }
        let input = InterleavedSlice::new(chunk, self.channels, frames)
            .map_err(|err| MError::Audio(format!("resampler input buffer: {err}")))?;
        let mut output = InterleavedSlice::new_mut(&mut self.scratch, self.channels, out_frames)
            .map_err(|err| MError::Audio(format!("resampler output buffer: {err}")))?;
        let indexing = partial.map(|len| rubato::Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(len),
            active_channels_mask: None,
        });
        let (_consumed, produced) = self
            .inner
            .process_into_buffer(&input, &mut output, indexing.as_ref())
            .map_err(|err| MError::Audio(format!("resampler process failed: {err}")))?;
        let produced = produced.min(out_frames);
        Ok(produced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_interleaved(frames: usize, rate: u32, hz: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let phase = 2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32;
            let sample = phase.sin() * 0.5;
            out.push(sample);
            out.push(sample);
        }
        out
    }

    #[test]
    fn identity_when_rates_match() {
        let mut resampler = Resampler::new(48_000, 48_000, 2).expect("resampler");
        assert!(resampler.is_bypass());
        let input = sine_interleaved(1_000, 48_000, 440.0);
        let output = resampler.process(&input);
        assert_eq!(
            output.len(),
            input.len(),
            "bypass must not change the frame count"
        );
        assert_eq!(output, input, "bypass must be bit exact");
        assert!(resampler.flush().is_empty());
    }

    #[test]
    fn upsampling_roughly_doubles_the_frame_count() {
        let mut resampler = Resampler::new(44_100, 88_200, 2).expect("resampler");
        let input_frames = 8_192;
        let input = sine_interleaved(input_frames, 44_100, 1_000.0);
        let mut out = resampler.process(&input);
        out.extend_from_slice(&resampler.flush());
        let out_frames = out.len() / 2;
        let expected = input_frames * 2;
        let error = (out_frames as f64 - expected as f64).abs() / expected as f64;
        assert!(
            error < 0.05,
            "expected about {expected} frames, got {out_frames}"
        );
    }

    #[test]
    fn ratio_is_pure_sample_rate_conversion() {
        // The resampler has no speed control: its ratio only depends on the two rates. Playback
        // speed is a pitch-preserving tempo change upstream (see crate::tempo).
        let up = Resampler::new(44_100, 48_000, 2).expect("resampler");
        assert!(!up.is_bypass());
        assert!(
            (up.ratio() - 48_000.0 / 44_100.0).abs() < 1e-9,
            "ratio must be out/in, got {}",
            up.ratio()
        );
        assert_eq!(up.latency_frames(), 64);
        let same = Resampler::new(48_000, 48_000, 2).expect("same");
        assert!(same.is_bypass());
        assert_eq!(same.latency_frames(), 0);
        assert!((same.ratio() - 1.0).abs() < 1e-9);
        let down = Resampler::new(96_000, 48_000, 2).expect("down");
        assert!((down.ratio() - 0.5).abs() < 1e-9);
        assert_eq!(MIN_SPEED, 0.1);
        assert_eq!(MAX_SPEED, 5.0);
    }

    #[test]
    fn reset_clears_buffered_input_and_keeps_the_rate_ratio() {
        let mut resampler = Resampler::new(44_100, 48_000, 2).expect("resampler");
        let input = sine_interleaved(7_000, 44_100, 1_000.0);
        // Feed a partial internal chunk so data is buffered inside the wrapper.
        let _ = resampler.process(&input[..5_990]);
        assert!(
            resampler.pending_frames() > 0,
            "partial chunks stay buffered until reset/flush"
        );
        let ratio = resampler.ratio();
        resampler.reset();
        assert_eq!(resampler.pending_frames(), 0, "reset drops buffered input");
        assert!(
            (resampler.ratio() - ratio).abs() < 1e-12,
            "reset must keep the rate ratio"
        );
        let mut out = resampler.process(&input);
        out.extend_from_slice(&resampler.flush());
        let out_frames = out.len() / 2;
        let expected = 7_000.0 * 48_000.0 / 44_100.0;
        let error = (out_frames as f64 - expected).abs() / expected;
        assert!(
            error < 0.05,
            "after reset the output must still be produced at 48k/44.1k: got {out_frames}, expected about {expected}"
        );
    }

    #[test]
    fn downsampling_roughly_halves_the_frame_count() {
        let mut resampler = Resampler::new(48_000, 24_000, 2).expect("resampler");
        let input = sine_interleaved(8_192, 48_000, 440.0);
        let mut out = resampler.process(&input);
        out.extend_from_slice(&resampler.flush());
        let out_frames = out.len() / 2;
        let expected = 8_192 / 2;
        let error = (out_frames as f64 - expected as f64).abs() / expected as f64;
        assert!(
            error < 0.05,
            "downsampling by 2 should halve the frame count, got {out_frames}"
        );
    }

    #[test]
    fn channels_stay_separated() {
        let mut resampler = Resampler::new(44_100, 48_000, 2).expect("resampler");
        let frames = 4_096;
        let mut input = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            input.push(0.5);
            input.push(-0.5);
        }
        let mut out = resampler.process(&input);
        out.extend_from_slice(&resampler.flush());
        // Skip the filter warm-up, then every left/right sample must keep its sign and level.
        let skip = 400 * 2;
        assert!(out.len() > skip + 100, "not enough output");
        for pair in out[skip..].as_chunks::<2>().0 {
            assert!((pair[0] - 0.5).abs() < 0.05, "left leaked: {}", pair[0]);
            assert!((pair[1] + 0.5).abs() < 0.05, "right leaked: {}", pair[1]);
        }
        assert_eq!(resampler.channels(), 2);
        assert_eq!(resampler.in_rate(), 44_100);
        assert_eq!(resampler.out_rate(), 48_000);
    }

    #[test]
    fn partial_input_is_buffered_across_calls() {
        let mut resampler = Resampler::new(44_100, 48_000, 2).expect("resampler");
        let input = sine_interleaved(3_000, 44_100, 500.0);
        let mut produced = 0;
        for chunk in input.chunks(2 * 100) {
            produced += resampler.process(chunk).len() / 2;
        }
        produced += resampler.flush().len() / 2;
        assert!(produced > 0);
        assert_eq!(resampler.pending_frames(), 0, "flush drains the buffer");
        let expected = 3_000.0 * 48_000.0 / 44_100.0;
        let error = (produced as f64 - expected).abs() / expected;
        assert!(
            error < 0.1,
            "expected about {expected} frames, got {produced}"
        );
    }
}
