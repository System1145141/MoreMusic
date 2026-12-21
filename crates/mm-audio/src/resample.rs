//! Sample-rate conversion and speed changes.
//!
//! One structure covers both jobs because the reference app does the same thing: changing the
//! playback speed multiplies the resampling ratio, exactly like the HTML5 `Audio.playbackRate`
//! property that MoeKoe Music and EchoMusic use. **Speed changes therefore alter pitch** (it is
//! chipmunk-style time compression, not a pitch-preserving time stretch). At 2x a 1 kHz tone is
//! heard as 2 kHz, which is what the reference apps do and what the tests pin down.
//!
//! The resampling itself is done by [`rubato::Async`] with sinc interpolation. The
//! [`Resampler`] wrapper accepts input of *any* length: it buffers whatever does not fill a whole
//! internal chunk and returns every output frame that is ready, so the player can hand it
//! arbitrary decode-block sizes.
//!
//! When the rates match and the speed is 1.0 the wrapper is a true bypass and copies the input,
//! which makes gapless playback bit-exact for the common case (44.1/48 kHz source on a device
//! running at the same rate).

use mm_core::{MError, Result as MResult};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler as _Resampler, SincInterpolationParameters,
    SincInterpolationType, WindowFunction,
};

/// Frames per internal resampling chunk. Small enough to keep latency low, large enough that the
/// sinc filter stays efficient.
const CHUNK_FRAMES: usize = 512;

/// How far the ratio may move relative to the creation ratio. Speed 0.1 needs 10x, speed 5 needs
/// 0.2x, so 32 leaves generous head-room for a source rate that is itself far from the device.
const MAX_RELATIVE_RATIO: f64 = 32.0;

/// Lowest playback speed accepted, matching `Audio.playbackRate` clamps in the reference app.
pub const MIN_SPEED: f32 = 0.1;
/// Highest playback speed accepted.
pub const MAX_SPEED: f32 = 5.0;

/// A stereo (or n-channel) interleaved resampler from `in_rate` to `out_rate`, with an extra
/// speed multiplier.
pub struct Resampler {
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    speed: f32,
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
            .field("speed", &self.speed)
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
            speed: 1.0,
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

    /// Current speed multiplier.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Effective ratio (output frames per input frame including the speed factor).
    pub fn ratio(&self) -> f64 {
        self.base_ratio / f64::from(self.speed)
    }

    /// True when audio passes through untouched (same rates, speed 1.0).
    pub fn is_bypass(&self) -> bool {
        !self.faulted && self.in_rate == self.out_rate && (self.speed - 1.0).abs() < f32::EPSILON
    }

    /// Interleaved input frames currently buffered inside the wrapper.
    pub fn pending_frames(&self) -> usize {
        self.pending.len() / self.channels
    }

    /// Approximate filter latency in device frames, useful for A/V sync reporting.
    pub fn latency_frames(&self) -> u32 {
        if self.is_bypass() {
            0
        } else {
            (64.0 / f64::from(self.speed)).round() as u32
        }
    }

    /// Change the playback speed (clamped to [`MIN_SPEED`]..=[`MAX_SPEED`]).
    ///
    /// Like `Audio.playbackRate` a faster speed raises the pitch; the caller is responsible for
    /// re-anchoring its position clock, which the player does.
    pub fn set_speed(&mut self, speed: f32) -> MResult<()> {
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        if (speed - self.speed).abs() < f32::EPSILON && !self.faulted {
            return Ok(());
        }
        self.speed = speed;
        if self.is_bypass() {
            return Ok(());
        }
        self.inner
            .set_resample_ratio(self.ratio(), false)
            .map_err(|err| MError::Audio(format!("resampler ratio change failed: {err}")))
    }

    /// Drop internal state (used on seek).
    ///
    /// rubato's `reset()` also restores the resample ratio to the one the
    /// resampler was built with, so a non-1.0 playback speed has to be pushed
    /// back afterwards; otherwise audio silently returns to 1.0× after every
    /// seek / reopen while `speed()` still reports the old value.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.inner.reset();
        if !self.is_bypass() {
            let ratio = self.ratio();
            if let Err(err) = self.inner.set_resample_ratio(ratio, false) {
                tracing::warn!(error = %err, "cannot restore the resample ratio after reset");
            }
        }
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
    fn reset_keeps_the_speed_ratio() {
        let mut resampler = Resampler::new(48_000, 48_000, 2).expect("resampler");
        resampler.set_speed(2.0).expect("speed");
        let mono: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut interleaved = Vec::with_capacity(mono.len() * 2);
        for s in &mono {
            interleaved.push(*s);
            interleaved.push(*s);
        }
        let before = resampler.process(&interleaved).len();
        resampler.reset();
        assert_eq!(resampler.speed(), 2.0);
        assert!(
            (resampler.ratio() - 0.5).abs() < 1e-9,
            "ratio() is out/in / speed = 0.5 at 2x, got {}",
            resampler.ratio()
        );
        // After reset the output must still be produced at the 2x rate: about
        // half the interleaved samples of a 1x resampler (4096 input frames ->
        // ~2047 frames at 2x, i.e. ~4094 samples).
        let after = resampler.process(&interleaved).len();
        let mut plain = Resampler::new(48_000, 48_000, 2).expect("plain");
        let samples_1x = plain.process(&interleaved).len();
        assert!(after > 0 && samples_1x > 0);
        assert!(
            (after as f64) < (samples_1x as f64) * 0.7,
            "after reset the ratio must not snap back to 1x (1x {samples_1x} samples, after {after})"
        );
        assert!(
            (before as f64) < (samples_1x as f64) * 0.7,
            "the pre-reset output is also at 2x (before {before}, 1x {samples_1x})"
        );
    }

    #[test]
    fn speed_change_scales_the_frame_count() {
        let mut resampler = Resampler::new(48_000, 48_000, 2).expect("resampler");
        resampler.set_speed(2.0).expect("speed");
        assert!(
            !resampler.is_bypass(),
            "speed change must engage the resampler"
        );
        assert!((resampler.ratio() - 0.5).abs() < 1e-9);
        let input_frames = 8_192;
        let input = sine_interleaved(input_frames, 48_000, 440.0);
        let mut out = resampler.process(&input);
        out.extend_from_slice(&resampler.flush());
        let out_frames = out.len() / 2;
        let expected = input_frames / 2;
        let error = (out_frames as f64 - expected as f64).abs() / expected as f64;
        assert!(
            error < 0.05,
            "2x speed should halve the frame count, got {out_frames}"
        );

        resampler.set_speed(0.0).expect("clamped");
        assert!(
            (resampler.speed() - MIN_SPEED).abs() < f32::EPSILON,
            "speed is clamped"
        );
        resampler.set_speed(99.0).expect("clamped");
        assert!((resampler.speed() - MAX_SPEED).abs() < f32::EPSILON);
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
        let mut resampler = Resampler::new(48_000, 48_000, 2).expect("resampler");
        resampler.set_speed(1.5).expect("speed");
        let input = sine_interleaved(3_000, 48_000, 500.0);
        let mut produced = 0;
        for chunk in input.chunks(2 * 100) {
            produced += resampler.process(chunk).len() / 2;
        }
        produced += resampler.flush().len() / 2;
        assert!(produced > 0);
        assert_eq!(resampler.pending_frames(), 0, "flush drains the buffer");
        let expected = (3_000.0 / 1.5) as usize;
        let error = (produced as f64 - expected as f64).abs() / expected as f64;
        assert!(
            error < 0.1,
            "expected about {expected} frames, got {produced}"
        );
    }
}
