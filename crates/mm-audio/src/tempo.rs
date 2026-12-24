//! Pitch-preserving time stretching (playback speed without changing pitch).
//!
//! The playback speed is no longer folded into the Rubato resampling ratio (which changed pitch
//! like Audio.playbackRate). Instead the pipeline is:
//!
//! Decoder -> TempoStretcher (source rate, speed) -> Resampler (source -> device rate) -> pending.
//!
//! Two engines cover the whole 0.1-5.0x range:
//!
//! - WSOLA (Wsola) for the common 0.5-2.0x window. It overlap-adds Hann-windowed grains, choosing
//!   each grain start within a small search window by normalized cross-correlation with the
//!   natural continuation of the previous grain, so the waveform period (and therefore the
//!   pitch) is preserved.
//! - Phase vocoder (PhaseVocoder) for the extreme 0.1-0.5x and 2.0-5.0x ranges. It uses a
//!   sqrt-Hann STFT with rustfft, propagates phase per bin (phase accumulation) and overlap-adds
//!   the inverse transforms. The analysis hop never exceeds N/4, which keeps phase unwrapping
//!   unambiguous.
//!
//! At exactly 1.0x the stretcher is a bit-exact bypass: TempoStretcher::process returns the input
//! samples untouched and TempoStretcher::flush returns nothing. Both engines keep an ideal_out
//! frame budget (input frames / speed accumulated per chunk), and trim or pad their final tail at
//! flush to that exact frame count, so the total output duration is input / speed (within one
//! frame per speed segment) for arbitrary streaming chunk sizes.
//!
//! Switching between modes (or changing speed inside the phase vocoder, whose analysis and
//! synthesis hops depend on speed) finishes the old engine with a short fade-out and starts the
//! new one with a matching fade-in, which avoids clicks at the boundary. WSOLA speed changes stay
//! inside the same engine and need no restart. TempoStretcher::reset (used on seek) drops all
//! buffered audio and stale tails but keeps the current speed.

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

/// Lowest playback speed accepted (10% of normal speed).
pub const MIN_SPEED: f32 = 0.1;
/// Highest playback speed accepted (5x normal speed).
pub const MAX_SPEED: f32 = 5.0;

/// Speeds inside this inclusive window use WSOLA; the extremes use the phase vocoder.
const WSOLA_MIN_SPEED: f32 = 0.5;
const WSOLA_MAX_SPEED: f32 = 2.0;

/// Duration of the fade-out/fade-in used when the engine is replaced, in milliseconds.
const SWITCH_FADE_MS: u32 = 12;

/// Clamp speed to MIN_SPEED..=MAX_SPEED; non-finite values fall back to 1.0.
pub fn normalize_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

/// Which time-stretch engine handles a given (already normalised or raw) speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StretchMode {
    /// 1.0x: bit-exact pass-through, no latency, no tail.
    Bypass,
    /// Common 0.5-2.0x range (except exact 1.0x).
    Wsola,
    /// Extreme ranges 0.1-0.5x and 2.0-5.0x.
    PhaseVocoder,
}

/// Select the engine for speed (normalising and clamping it first).
pub fn mode_for_speed(speed: f32) -> StretchMode {
    let speed = normalize_speed(speed);
    if (speed - 1.0).abs() < f32::EPSILON {
        StretchMode::Bypass
    } else if (WSOLA_MIN_SPEED..=WSOLA_MAX_SPEED).contains(&speed) {
        StretchMode::Wsola
    } else {
        StretchMode::PhaseVocoder
    }
}

/// Pitch-preserving time stretcher for interleaved audio at one sample rate.
pub struct TempoStretcher {
    sample_rate: u32,
    channels: usize,
    speed: f32,
    engine: Engine,
    /// Finished audio from an engine that was flushed on a mode switch; emitted first.
    pending_out: Vec<f32>,
    /// Frames left of the fade-in applied to a freshly started engine.
    fade_remaining: usize,
    /// Total frames of that fade-in.
    fade_total: usize,
}

enum Engine {
    Bypass,
    Wsola(Wsola),
    Phase(PhaseVocoder),
}

impl std::fmt::Debug for TempoStretcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TempoStretcher")
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("speed", &self.speed)
            .field("mode", &self.mode())
            .field("latency_frames", &self.latency_frames())
            .finish()
    }
}

impl TempoStretcher {
    /// Create a stretcher for channels interleaved channels at sample_rate.
    ///
    /// speed is clamped to MIN_SPEED..=MAX_SPEED and non-finite values fall back to 1.0
    /// (bit-exact bypass).
    pub fn new(sample_rate: u32, channels: usize, speed: f32) -> Self {
        let sample_rate = sample_rate.clamp(8_000, 384_000);
        let channels = channels.clamp(1, 8);
        let speed = normalize_speed(speed);
        let engine = build_engine(sample_rate, channels, speed);
        Self {
            sample_rate,
            channels,
            speed,
            engine,
            pending_out: Vec::new(),
            fade_remaining: 0,
            fade_total: 0,
        }
    }

    /// Source sample rate in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channel count of interleaved input/output.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Current (sanitised, clamped) playback speed.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Engine currently selected for the current speed.
    pub fn mode(&self) -> StretchMode {
        mode_for_speed(self.speed)
    }

    /// True when audio passes through bit-exact (speed 1.0).
    pub fn is_bypass(&self) -> bool {
        self.mode() == StretchMode::Bypass
    }

    /// Algorithmic latency in input frames: the first output frame can only be produced after
    /// this many source frames arrived. Zero in bypass mode.
    ///
    /// The latency is compensated at the end of the stream: flush emits the buffered tail so the
    /// total output length still matches input / speed.
    pub fn latency_frames(&self) -> usize {
        match &self.engine {
            Engine::Bypass => 0,
            Engine::Wsola(wsola) => wsola.grain,
            Engine::Phase(vocoder) => vocoder.n,
        }
    }

    /// Approximate latency expressed in output frames at the current speed.
    pub fn latency_output_frames(&self) -> usize {
        let latency = self.latency_frames();
        if latency == 0 {
            0
        } else {
            ((latency as f64 / f64::from(self.speed)).ceil() as usize).max(1)
        }
    }

    /// Change the playback speed (clamped to MIN_SPEED..=MAX_SPEED, non-finite -> 1.0).
    ///
    /// Mode changes (WSOLA <-> phase vocoder, bypass <-> stretch) finish the current engine with
    /// a short fade-out and start the next one with a fade-in. Speed changes inside WSOLA keep
    /// the running grain history, so they stay continuous without a restart.
    pub fn set_speed(&mut self, speed: f32) {
        let new_speed = normalize_speed(speed);
        if (new_speed - self.speed).abs() < f32::EPSILON {
            return;
        }
        let old_mode = self.mode();
        let new_mode = mode_for_speed(new_speed);
        if old_mode == StretchMode::Wsola
            && new_mode == StretchMode::Wsola
            && let Engine::Wsola(wsola) = &mut self.engine
        {
            wsola.set_speed(new_speed);
            self.speed = new_speed;
            return;
        }
        // Finish the old segment with a fade-out so its last sample reaches silence.
        let mut tail = match &mut self.engine {
            Engine::Bypass => Vec::new(),
            Engine::Wsola(wsola) => wsola.flush(),
            Engine::Phase(vocoder) => vocoder.flush(),
        };
        if !tail.is_empty() {
            apply_fade_out(&mut tail, self.channels, self.switch_fade_frames());
            self.pending_out.extend_from_slice(&tail);
        }
        self.speed = new_speed;
        self.engine = build_engine(self.sample_rate, self.channels, new_speed);
        if new_mode == StretchMode::Bypass {
            self.fade_remaining = 0;
            self.fade_total = 0;
        } else {
            let frames = self.switch_fade_frames();
            self.fade_total = frames;
            self.fade_remaining = frames;
        }
    }

    /// Drop all buffered audio and restart the engine from scratch, keeping the current speed.
    pub fn reset(&mut self) {
        self.pending_out.clear();
        self.fade_remaining = 0;
        self.fade_total = 0;
        match &mut self.engine {
            Engine::Bypass => {}
            Engine::Wsola(wsola) => wsola.reset(),
            Engine::Phase(vocoder) => vocoder.reset(),
        }
    }

    /// Feed interleaved source-rate frames and return every finished output frame.
    ///
    /// Output may lag the input by up to latency_frames() input frames. At speed 1.0 the input is
    /// returned bit-exact (unless a mode switch left a short faded tail, which is emitted first
    /// and is followed by the untouched input).
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let channels = self.channels;
        let frames = input.len() / channels;
        let mut out = std::mem::take(&mut self.pending_out);
        if frames == 0 {
            return out;
        }
        let input = &input[..frames * channels];
        let bypass = matches!(self.engine, Engine::Bypass);
        if bypass {
            if out.is_empty() {
                return input.to_vec();
            }
            out.extend_from_slice(input);
            return out;
        }
        let mut produced = match &mut self.engine {
            Engine::Bypass => Vec::new(),
            Engine::Wsola(wsola) => wsola.process(input),
            Engine::Phase(vocoder) => vocoder.process(input),
        };
        if self.fade_remaining > 0 {
            apply_fade_in(
                &mut produced,
                channels,
                self.fade_total,
                &mut self.fade_remaining,
            );
        }
        sanitize(&mut produced);
        out.extend_from_slice(&produced);
        out
    }

    /// Emit the remaining tail at end of stream, trimmed/padded to the exact frame budget.
    ///
    /// The engine resets itself afterwards so the stretcher can be reused for a new segment.
    pub fn flush(&mut self) -> Vec<f32> {
        let channels = self.channels;
        let mut out = std::mem::take(&mut self.pending_out);
        let mut tail = match &mut self.engine {
            Engine::Bypass => Vec::new(),
            Engine::Wsola(wsola) => wsola.flush(),
            Engine::Phase(vocoder) => vocoder.flush(),
        };
        if self.fade_remaining > 0 {
            apply_fade_in(
                &mut tail,
                channels,
                self.fade_total,
                &mut self.fade_remaining,
            );
        }
        sanitize(&mut tail);
        out.extend_from_slice(&tail);
        self.fade_remaining = 0;
        out
    }

    fn switch_fade_frames(&self) -> usize {
        ((u64::from(self.sample_rate) * u64::from(SWITCH_FADE_MS)) / 1_000).max(1) as usize
    }
}

fn build_engine(sample_rate: u32, channels: usize, speed: f32) -> Engine {
    match mode_for_speed(speed) {
        StretchMode::Bypass => Engine::Bypass,
        StretchMode::Wsola => Engine::Wsola(Wsola::new(sample_rate, channels, speed)),
        StretchMode::PhaseVocoder => Engine::Phase(PhaseVocoder::new(sample_rate, channels, speed)),
    }
}

/// Raised-cosine fade-in applied to the first frames of a freshly started engine.
fn apply_fade_in(samples: &mut [f32], channels: usize, total: usize, remaining: &mut usize) {
    if *remaining == 0 || samples.is_empty() {
        return;
    }
    let total = total.max(1);
    let frames = samples.len() / channels;
    let done = total - *remaining;
    let apply = frames.min(*remaining);
    for i in 0..apply {
        let pos = (done + i) as f32 / total as f32;
        let gain = 0.5 * (1.0 - (std::f32::consts::PI * pos).cos());
        let idx = i * channels;
        for c in 0..channels {
            samples[idx + c] *= gain;
        }
    }
    *remaining = remaining.saturating_sub(frames);
}

/// Raised-cosine fade-out over the last frames; the final frame is exactly zero.
fn apply_fade_out(samples: &mut [f32], channels: usize, frames: usize) {
    let total = samples.len() / channels;
    if total == 0 {
        return;
    }
    let ramp = frames.max(1).min(total);
    let start = total - ramp;
    for i in 0..ramp {
        let pos = i as f32 / ramp as f32;
        let gain = 0.5 * (1.0 + (std::f32::consts::PI * pos).cos());
        let idx = (start + i) * channels;
        for c in 0..channels {
            samples[idx + c] *= gain;
        }
    }
    let last = (total - 1) * channels;
    for c in 0..channels {
        samples[last + c] = 0.0;
    }
}

/// Replace any non-finite sample with silence.
fn sanitize(samples: &mut [f32]) {
    for sample in samples {
        if !sample.is_finite() {
            *sample = 0.0;
        }
    }
}

/// Average all channels of one frame into a mono value for correlation.
#[inline]
fn frame_mono(buf: &[f32], frame_offset: usize, channels: usize) -> f32 {
    let start = frame_offset * channels;
    let mut sum = 0.0_f32;
    for c in 0..channels {
        sum += buf[start + c];
    }
    sum / channels as f32
}

/// WSOLA time-domain stretcher (0.5-2.0x): Hann grains, 50% overlap, correlation search.
struct Wsola {
    channels: usize,
    speed: f32,
    /// Grain length N in frames.
    grain: usize,
    /// Synthesis hop Hs = N / 2.
    hop: usize,
    /// Search radius around the nominal analysis position.
    delta: usize,
    window: Vec<f32>,
    /// Interleaved input frames [in_base, in_base + len/channels).
    in_buf: Vec<f32>,
    in_base: usize,
    /// Total real input frames received in this segment (excluding flush padding).
    total_in: usize,
    /// Nominal next analysis start in frames (advances by Hs * speed per grain).
    next_nominal: f64,
    prev_start: Option<usize>,
    /// Overlap-add accumulator, length grain * channels.
    ola: Vec<f32>,
    /// Frame budget: sum of input_frames / speed over all process calls.
    ideal_out: f64,
    /// Output frames emitted by process so far.
    emitted: usize,
}

impl Wsola {
    fn new(sample_rate: u32, channels: usize, speed: f32) -> Self {
        let target = (sample_rate as usize * 21) / 1_000;
        let grain = target.next_power_of_two().clamp(256, 4_096);
        let hop = grain / 2;
        let delta = hop / 2;
        let window = (0..grain)
            .map(|i| {
                let t = std::f32::consts::TAU * i as f32 / grain as f32;
                0.5 * (1.0 - t.cos())
            })
            .collect();
        Self {
            channels,
            speed,
            grain,
            hop,
            delta,
            window,
            in_buf: Vec::new(),
            in_base: 0,
            total_in: 0,
            next_nominal: 0.0,
            prev_start: None,
            ola: vec![0.0; grain * channels],
            ideal_out: 0.0,
            emitted: 0,
        }
    }

    fn set_speed(&mut self, speed: f32) {
        self.speed = speed;
    }

    fn reset(&mut self) {
        self.in_buf.clear();
        self.in_base = 0;
        self.total_in = 0;
        self.next_nominal = 0.0;
        self.prev_start = None;
        self.ola.fill(0.0);
        self.ideal_out = 0.0;
        self.emitted = 0;
    }

    fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let channels = self.channels;
        let frames = input.len() / channels;
        if frames == 0 {
            return Vec::new();
        }
        self.ideal_out += frames as f64 / f64::from(self.speed);
        self.in_buf.extend_from_slice(&input[..frames * channels]);
        self.total_in += frames;
        let mut out = Vec::new();
        while let Some(candidate) = self.choose_candidate() {
            self.emit_grain(candidate, &mut out);
            self.next_nominal += self.hop as f64 * f64::from(self.speed);
            self.prev_start = Some(candidate);
        }
        self.drain();
        self.emitted += out.len() / channels;
        out
    }

    fn flush(&mut self) -> Vec<f32> {
        let channels = self.channels;
        let expected = self.ideal_out.round() as usize;
        let mut out = Vec::new();
        if self.total_in > 0 {
            // Zero-pad the tail so the final grain can always be built; total_in stays the real
            // input length so the loop does not start grains past the end.
            let pad = self.grain * channels;
            self.in_buf.resize(self.in_buf.len() + pad, 0.0);
            while self.next_nominal < self.total_in as f64 {
                let Some(candidate) = self.choose_candidate() else {
                    break;
                };
                self.emit_grain(candidate, &mut out);
                self.next_nominal += self.hop as f64 * f64::from(self.speed);
                self.prev_start = Some(candidate);
            }
            // The last grain's second half (its fade-out) is still sitting in ola[..hop].
            out.extend_from_slice(&self.ola[..self.hop * channels]);
        }
        let want = expected.saturating_sub(self.emitted);
        let produced = out.len() / channels;
        if produced < want {
            out.resize(want * channels, 0.0);
        } else {
            out.truncate(want * channels);
        }
        self.reset();
        out
    }

    /// Overlap-add one Hann-windowed grain starting at input frame candidate and emit the hop
    /// output frames that are finalized by it.
    fn emit_grain(&mut self, candidate: usize, out: &mut Vec<f32>) {
        let channels = self.channels;
        let grain = self.grain;
        let hop = self.hop;
        let offset = (candidate - self.in_base) * channels;
        for i in 0..grain {
            let w = self.window[i];
            let dst = i * channels;
            let src = offset + dst;
            for c in 0..channels {
                self.ola[dst + c] += self.in_buf[src + c] * w;
            }
        }
        let hop_samples = hop * channels;
        out.extend_from_slice(&self.ola[..hop_samples]);
        self.ola.copy_within(hop_samples.., 0);
        let len = self.ola.len();
        self.ola[len - hop_samples..].fill(0.0);
    }

    /// Pick the next grain start (or None when more input is needed).
    fn choose_candidate(&self) -> Option<usize> {
        let grain = self.grain;
        let channels = self.channels;
        let avail_end = self.in_base + self.in_buf.len() / channels;
        if avail_end < grain {
            return None;
        }
        let hi_full = avail_end - grain;
        let center = self.next_nominal.round() as usize;
        if center > hi_full {
            return None;
        }
        let mut lo = center.saturating_sub(self.delta).max(self.in_base);
        if let Some(prev) = self.prev_start {
            lo = lo.max(prev + 1);
        }
        let hi = (center + self.delta).min(hi_full);
        if lo > hi {
            return None;
        }
        let nominal = center.clamp(lo, hi);
        let Some(prev) = self.prev_start else {
            return Some(nominal);
        };
        // Template: the natural continuation of the previous grain (its second half).
        let template_start = prev + self.hop;
        if template_start < self.in_base || template_start + self.hop > avail_end {
            return Some(nominal);
        }
        let template: Vec<f32> = (0..self.hop)
            .map(|i| frame_mono(&self.in_buf, template_start - self.in_base + i, channels))
            .collect();
        let template_energy: f32 = template.iter().map(|v| v * v).sum();
        if template_energy <= 1e-9 {
            return Some(nominal);
        }
        let score = |candidate: usize| -> f32 {
            let base = candidate - self.in_base;
            let mut dot = 0.0_f64;
            let mut energy = 0.0_f64;
            for (i, t) in template.iter().enumerate() {
                let m = f64::from(frame_mono(&self.in_buf, base + i, channels));
                dot += m * f64::from(*t);
                energy += m * m;
            }
            if energy <= 1e-18 {
                0.0
            } else {
                (dot / energy.sqrt()) as f32
            }
        };
        let mut best = nominal;
        let mut best_score = score(nominal);
        let step = if hi - lo >= 64 { 2 } else { 1 };
        let mut candidate = lo;
        while candidate <= hi {
            if candidate != nominal {
                let current = score(candidate);
                if current > best_score {
                    best_score = current;
                    best = candidate;
                }
            }
            candidate += step;
        }
        Some(best)
    }

    /// Drop input frames no future grain can reference.
    fn drain(&mut self) {
        let channels = self.channels;
        let buffered = self.in_buf.len() / channels;
        let next_min = (self.next_nominal - self.delta as f64).max(0.0) as usize;
        let keep = match self.prev_start {
            Some(prev) => (prev + 1).min(next_min),
            None => next_min,
        };
        let drop = keep.saturating_sub(self.in_base).min(buffered);
        if drop > 0 {
            self.in_buf.drain(..drop * channels);
            self.in_base += drop;
        }
    }
}

/// Phase-vocoder time stretcher for the extreme ranges (0.1-0.5x and 2.0-5.0x).
struct PhaseVocoder {
    channels: usize,
    speed: f32,
    /// FFT size N.
    n: usize,
    /// Base hop N / 4.
    base_hop: usize,
    /// Analysis hop in input frames.
    ha: usize,
    /// Synthesis hop in output frames.
    hs: usize,
    window: Vec<f32>,
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    freq_per_bin: Vec<f64>,
    in_buf: Vec<f32>,
    in_base: usize,
    total_in: usize,
    next_start: usize,
    ideal_out: f64,
    emitted: usize,
    ola: Vec<f32>,
    prev_phase: Vec<f64>,
    sum_phase: Vec<f64>,
    has_prev: bool,
    fft_buf: Vec<Complex<f32>>,
    frame_out: Vec<f32>,
}

impl PhaseVocoder {
    fn new(sample_rate: u32, channels: usize, speed: f32) -> Self {
        let target = sample_rate as usize * 42 / 1_000;
        let n = target.next_power_of_two().clamp(512, 8_192);
        let base_hop = n / 4;
        let window: Vec<f32> = (0..n)
            .map(|i| {
                let t = std::f32::consts::TAU * i as f32 / n as f32;
                (0.5 * (1.0 - t.cos())).max(0.0).sqrt()
            })
            .collect();
        let mut planner = FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let freq_per_bin = (0..n)
            .map(|k| std::f64::consts::TAU * k as f64 / n as f64)
            .collect();
        let mut vocoder = Self {
            channels,
            speed,
            n,
            base_hop,
            ha: base_hop,
            hs: base_hop,
            window,
            forward,
            inverse,
            freq_per_bin,
            in_buf: Vec::new(),
            in_base: 0,
            total_in: 0,
            next_start: 0,
            ideal_out: 0.0,
            emitted: 0,
            ola: vec![0.0; n * channels],
            prev_phase: vec![0.0; channels * n],
            sum_phase: vec![0.0; channels * n],
            has_prev: false,
            fft_buf: vec![Complex::new(0.0, 0.0); n],
            frame_out: vec![0.0; channels * n],
        };
        vocoder.recompute_hops();
        vocoder
    }

    fn recompute_hops(&mut self) {
        let base = self.base_hop;
        if self.speed >= 1.0 {
            // Compression: keep the analysis hop at N/4 so phase unwrapping stays unambiguous,
            // shrink the synthesis hop.
            self.ha = base;
            self.hs = ((base as f64 / f64::from(self.speed)).round() as usize).clamp(1, base);
        } else {
            // Expansion: keep the synthesis hop at N/4 (COLA holds), shrink the analysis hop.
            self.hs = base;
            self.ha = ((base as f64 * f64::from(self.speed)).round() as usize).clamp(1, base);
        }
    }

    fn reset(&mut self) {
        self.in_buf.clear();
        self.in_base = 0;
        self.total_in = 0;
        self.next_start = 0;
        self.ideal_out = 0.0;
        self.emitted = 0;
        self.ola.fill(0.0);
        self.prev_phase.fill(0.0);
        self.sum_phase.fill(0.0);
        self.has_prev = false;
    }

    fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let channels = self.channels;
        let frames = input.len() / channels;
        if frames == 0 {
            return Vec::new();
        }
        self.ideal_out += frames as f64 / f64::from(self.speed);
        self.in_buf.extend_from_slice(&input[..frames * channels]);
        self.total_in += frames;
        let mut out = Vec::new();
        while self.next_start + self.n <= self.total_in {
            self.process_frame(&mut out);
        }
        self.drain();
        self.emitted += out.len() / channels;
        out
    }

    fn flush(&mut self) -> Vec<f32> {
        let channels = self.channels;
        let n = self.n;
        let expected = self.ideal_out.round() as usize;
        let mut out = Vec::new();
        if self.total_in > 0 {
            let mut guard = 0usize;
            while self.next_start < self.total_in {
                // Zero-pad so the analysis window of the last frame is available.
                let need_end = self.next_start + n;
                let avail_end = self.in_base + self.in_buf.len() / channels;
                if need_end > avail_end {
                    let pad_frames = need_end - avail_end;
                    self.in_buf
                        .resize(self.in_buf.len() + pad_frames * channels, 0.0);
                }
                self.process_frame(&mut out);
                guard += 1;
                if guard > expected.max(1) + n + 8 {
                    break;
                }
            }
            // The hanging overlap-add tail after the last synthesis hop.
            let tail_frames = n - self.hs;
            out.extend_from_slice(&self.ola[..tail_frames * channels]);
        }
        let want = expected.saturating_sub(self.emitted);
        let produced = out.len() / channels;
        if produced < want {
            out.resize(want * channels, 0.0);
        } else {
            out.truncate(want * channels);
        }
        self.reset();
        out
    }

    /// Analyze one input frame starting at next_start, propagate phases, synthesize and
    /// overlap-add the hs frames that become final.
    fn process_frame(&mut self, out: &mut Vec<f32>) {
        let first = !self.has_prev;
        let Self {
            channels,
            n,
            ha,
            hs,
            window,
            in_buf,
            in_base,
            next_start,
            frame_out,
            fft_buf,
            forward,
            inverse,
            prev_phase,
            sum_phase,
            freq_per_bin,
            ola,
            ..
        } = self;
        let ch = *channels;
        let n = *n;
        let ha = *ha;
        let hs = *hs;
        let in_off = (*next_start - *in_base) * ch;
        // Forward FFT is unnormalised and rustfft's inverse is unnormalised too (factor n).
        // sqrt-Hann * sqrt-Hann = Hann, whose overlap-add sum at hop hs is n / (2 * hs).
        let scale = 2.0 * hs as f32 / (n as f32 * n as f32);
        for c in 0..ch {
            for i in 0..n {
                let x = in_buf[in_off + i * ch + c];
                let x = if x.is_finite() { x } else { 0.0 };
                fft_buf[i] = Complex::new(x * window[i], 0.0);
            }
            forward.process(fft_buf);
            let base = c * n;
            for k in 0..n {
                let x = fft_buf[k];
                let mag = x.norm();
                let mag = if mag.is_finite() { mag } else { 0.0 };
                let phase = if x.re.is_finite() && x.im.is_finite() {
                    f64::from(x.im.atan2(x.re))
                } else {
                    0.0
                };
                let psi = if first {
                    let p = phase.rem_euclid(std::f64::consts::TAU);
                    sum_phase[base + k] = p;
                    p
                } else {
                    let expected = freq_per_bin[k] * ha as f64;
                    let mut delta = phase - prev_phase[base + k] - expected;
                    delta -= std::f64::consts::TAU * (delta / std::f64::consts::TAU).round();
                    if !delta.is_finite() {
                        delta = 0.0;
                    }
                    let freq = freq_per_bin[k] + delta / ha as f64;
                    let mut p = sum_phase[base + k] + freq * hs as f64;
                    if !p.is_finite() {
                        p = phase;
                    }
                    p = p.rem_euclid(std::f64::consts::TAU);
                    sum_phase[base + k] = p;
                    p
                };
                prev_phase[base + k] = phase;
                let (sin, cos) = psi.sin_cos();
                fft_buf[k] = Complex::new(mag * cos as f32, mag * sin as f32);
            }
            inverse.process(fft_buf);
            for i in 0..n {
                let v = fft_buf[i].re * window[i] * scale;
                frame_out[base + i] = if v.is_finite() { v } else { 0.0 };
            }
        }
        for i in 0..n {
            for c in 0..ch {
                ola[i * ch + c] += frame_out[c * n + i];
            }
        }
        let hop_samples = hs * ch;
        out.extend_from_slice(&ola[..hop_samples]);
        ola.copy_within(hop_samples.., 0);
        let len = ola.len();
        ola[len - hop_samples..].fill(0.0);
        *next_start += ha;
        self.has_prev = true;
    }

    fn drain(&mut self) {
        let channels = self.channels;
        let buffered = self.in_buf.len() / channels;
        let drop = self.next_start.saturating_sub(self.in_base).min(buffered);
        if drop > 0 {
            self.in_buf.drain(..drop * channels);
            self.in_base += drop;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    fn sine_stereo(frames: usize, rate: u32, hz: f32, amp: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let phase = std::f32::consts::TAU * hz * i as f32 / rate as f32;
            let sample = phase.sin() * amp;
            out.push(sample);
            out.push(sample);
        }
        out
    }

    fn multitone_stereo(frames: usize, rate: u32, tones: &[(f32, f32)]) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let mut sample = 0.0_f32;
            for (hz, amp) in tones {
                sample += (std::f32::consts::TAU * hz * t).sin() * amp;
            }
            out.push(sample);
            out.push(sample);
        }
        out
    }

    fn mono(samples: &[f32]) -> Vec<f32> {
        samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| 0.5 * (pair[0] + pair[1]))
            .collect()
    }

    fn run(stretcher: &mut TempoStretcher, input: &[f32], chunk_frames: usize) -> Vec<f32> {
        let step = chunk_frames.max(1) * stretcher.channels();
        let mut out = Vec::new();
        for chunk in input.chunks(step) {
            out.extend_from_slice(&stretcher.process(chunk));
        }
        out.extend_from_slice(&stretcher.flush());
        out
    }

    fn rms(samples: &[f32]) -> f64 {
        let sum: f64 = samples.iter().map(|s| f64::from(*s) * f64::from(*s)).sum();
        (sum / samples.len().max(1) as f64).sqrt()
    }

    /// Dominant frequency in the search range (Hz) of the middle of signal, using a zero-padded
    /// Hann FFT so the peak frequency is not quantised to coarse FFT bins.
    fn peak_hz(signal: &[f32], rate: u32, search: std::ops::Range<f32>) -> f32 {
        let take = signal
            .len()
            .min(32_768)
            .min(signal.len() * 3 / 4)
            .max(1_024);
        let start = (signal.len() - take) / 2;
        let seg = &signal[start..start + take];
        let nfft = (take * 4).next_power_of_two().max(65_536);
        let mut buf = vec![Complex::new(0.0_f32, 0.0_f32); nfft];
        for (i, sample) in seg.iter().enumerate() {
            let w = 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / take as f32).cos());
            buf[i] = Complex::new(*sample * w, 0.0);
        }
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(nfft);
        fft.process(&mut buf);
        let lo = ((search.start as f64 * nfft as f64 / f64::from(rate)).floor() as usize).max(1);
        let hi =
            ((search.end as f64 * nfft as f64 / f64::from(rate)).ceil() as usize).min(nfft / 2 - 1);
        let mut best = lo;
        let mut best_mag = -1.0_f32;
        for (k, bin) in buf.iter().enumerate().take(hi + 1).skip(lo) {
            let mag = bin.norm_sqr();
            if mag > best_mag {
                best_mag = mag;
                best = k;
            }
        }
        let m0 = buf[best - 1].norm();
        let m1 = buf[best].norm();
        let m2 = buf[best + 1].norm();
        let denom = m0 - 2.0 * m1 + m2;
        let offset = if denom.abs() > 1e-12 {
            (0.5 * (m0 - m2) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        ((best as f64 + f64::from(offset)) * f64::from(rate) / nfft as f64) as f32
    }

    fn assert_all_finite(samples: &[f32], context: &str) {
        assert!(
            samples.iter().all(|s| s.is_finite()),
            "{context}: output contains non-finite samples"
        );
    }

    #[test]
    fn sine_pitch_and_duration_survive_wsola_and_phase_vocoder() {
        let frames = RATE as usize * 2;
        let input = sine_stereo(frames, RATE, 440.0, 0.5);
        for speed in [0.5_f32, 2.0, 5.0] {
            let mut stretcher = TempoStretcher::new(RATE, 2, speed);
            let expected_mode = if speed <= 2.0 {
                StretchMode::Wsola
            } else {
                StretchMode::PhaseVocoder
            };
            assert_eq!(stretcher.mode(), expected_mode, "speed {speed}");
            let out = run(&mut stretcher, &input, 1_024);
            assert_all_finite(&out, &format!("speed {speed}"));
            let out_frames = out.len() / 2;
            let expected = frames as f64 / f64::from(speed);
            let error = (out_frames as f64 - expected).abs() / expected;
            assert!(
                error < 0.10,
                "speed {speed}: {out_frames} frames vs expected {expected}"
            );
            let m = mono(&out);
            let level = rms(&m);
            assert!(
                level > 0.05,
                "speed {speed}: output too quiet (rms {level})"
            );
            let hz = peak_hz(&m, RATE, 200.0..800.0);
            assert!(
                (hz - 440.0).abs() <= 10.0,
                "speed {speed}: main peak moved to {hz} Hz (pitch must stay 440)"
            );
        }
    }

    #[test]
    fn slowest_speed_does_not_crash_and_stays_finite_and_in_tune() {
        let frames = RATE as usize; // 1 s in, 10 s out at 0.1x
        let input = sine_stereo(frames, RATE, 440.0, 0.5);
        let mut stretcher = TempoStretcher::new(RATE, 2, 0.1);
        assert_eq!(stretcher.mode(), StretchMode::PhaseVocoder);
        let out = run(&mut stretcher, &input, 2_048);
        assert_all_finite(&out, "0.1x");
        let out_frames = out.len() / 2;
        let expected = frames as f64 / 0.1;
        let error = (out_frames as f64 - expected).abs() / expected;
        assert!(error < 0.10, "0.1x: {out_frames} frames vs {expected}");
        let m = mono(&out);
        assert!(rms(&m) > 0.05, "0.1x output too quiet");
        let hz = peak_hz(&m, RATE, 200.0..800.0);
        assert!(
            (hz - 440.0).abs() <= 10.0,
            "0.1x: main peak moved to {hz} Hz"
        );
    }

    #[test]
    fn multitone_keeps_every_pitch_in_both_engines() {
        let frames = RATE as usize * 2;
        let input = multitone_stereo(frames, RATE, &[(440.0, 0.35), (660.0, 0.35)]);
        for speed in [0.35_f32, 1.6, 3.0] {
            let mut stretcher = TempoStretcher::new(RATE, 2, speed);
            let out = run(&mut stretcher, &input, 1_024);
            assert_all_finite(&out, &format!("multitone {speed}"));
            let out_frames = out.len() / 2;
            let expected = frames as f64 / f64::from(speed);
            let error = (out_frames as f64 - expected).abs() / expected;
            assert!(
                error < 0.10,
                "multitone {speed}: {out_frames} vs {expected}"
            );
            let m = mono(&out);
            let low = peak_hz(&m, RATE, 380.0..520.0);
            let high = peak_hz(&m, RATE, 600.0..740.0);
            assert!(
                (low - 440.0).abs() <= 10.0,
                "speed {speed}: 440 Hz tone landed at {low} Hz"
            );
            assert!(
                (high - 660.0).abs() <= 10.0,
                "speed {speed}: 660 Hz tone landed at {high} Hz"
            );
        }
    }

    #[test]
    fn switching_between_wsola_and_phase_vocoder_is_finite_and_click_free() {
        let frames = RATE as usize * 2;
        let input = sine_stereo(frames, RATE, 440.0, 0.5);
        let chunk = RATE as usize / 4; // 0.25 s per chunk
        let speeds = [2.5_f32, 1.5, 0.45, 0.8, 3.0, 0.5, 2.0, 0.2];
        let mut stretcher = TempoStretcher::new(RATE, 2, 2.5);
        assert_eq!(stretcher.mode(), StretchMode::PhaseVocoder);
        let mut out = Vec::new();
        let mut expected_frames = 0.0_f64;
        for (i, chunk_samples) in input.chunks(chunk * 2).enumerate() {
            let speed = speeds[i % speeds.len()];
            stretcher.set_speed(speed);
            assert_eq!(stretcher.speed(), speed);
            expected_frames += (chunk_samples.len() / 2) as f64 / f64::from(speed);
            let produced = stretcher.process(chunk_samples);
            assert_all_finite(&produced, &format!("chunk {i} at {speed}x"));
            out.extend_from_slice(&produced);
        }
        let tail = stretcher.flush();
        assert_all_finite(&tail, "flush after switches");
        out.extend_from_slice(&tail);
        let out_frames = out.len() / 2;
        let error = (out_frames as f64 - expected_frames).abs() / expected_frames;
        assert!(
            error < 0.02,
            "switch test: {out_frames} frames vs expected {expected_frames:.0}"
        );
        // A 440 Hz sine of amplitude 0.5 rises at most ~0.032 per sample at 44.1 kHz; a click
        // would show up as a much larger sample-to-sample jump at an engine boundary.
        let m = mono(&out);
        let max_step = m
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_step < 0.1,
            "click at a stretch-mode switch: max sample step {max_step}"
        );
        let hz = peak_hz(&m, RATE, 200.0..800.0);
        assert!((hz - 440.0).abs() <= 10.0, "pitch after switches: {hz} Hz");
    }

    #[test]
    fn arbitrary_chunk_sizes_stream_with_the_same_result() {
        let frames = RATE as usize / 2; // 0.5 s
        let input = sine_stereo(frames, RATE, 440.0, 0.5);
        let sizes = [1usize, 2, 7, 64, 333, 1_024, 4_096];
        for speed in [1.8_f32, 0.4, 3.0] {
            let mut stretcher = TempoStretcher::new(RATE, 2, speed);
            let mut out = Vec::new();
            let mut pos = 0usize;
            let mut index = 0usize;
            while pos < frames {
                let n = sizes[index % sizes.len()].min(frames - pos);
                let chunk = &input[pos * 2..(pos + n) * 2];
                out.extend_from_slice(&stretcher.process(chunk));
                pos += n;
                index += 1;
            }
            out.extend_from_slice(&stretcher.flush());
            assert_all_finite(&out, &format!("streaming {speed}"));
            let out_frames = out.len() / 2;
            let expected = frames as f64 / f64::from(speed);
            let error = (out_frames as f64 - expected).abs() / expected;
            assert!(
                error < 0.02,
                "streaming {speed}: {out_frames} vs {expected}"
            );
            let m = mono(&out);
            assert!(rms(&m) > 0.05, "streaming {speed}: quiet output");
            let hz = peak_hz(&m, RATE, 200.0..800.0);
            assert!(
                (hz - 440.0).abs() <= 10.0,
                "streaming {speed}: peak {hz} Hz"
            );
        }
    }

    #[test]
    fn latency_is_reported_and_flush_compensates_short_inputs() {
        let frames = 300usize;
        let input = sine_stereo(frames, RATE, 440.0, 0.5);
        let mut bypass = TempoStretcher::new(RATE, 2, 1.0);
        assert!(bypass.is_bypass());
        assert_eq!(bypass.latency_frames(), 0);
        assert_eq!(bypass.latency_output_frames(), 0);
        let out = bypass.process(&input);
        assert_eq!(out, input, "1.0x must be bit-exact");
        assert!(bypass.flush().is_empty());

        for speed in [0.5_f32, 2.0, 0.1, 0.25, 3.0, 5.0] {
            let mut stretcher = TempoStretcher::new(RATE, 2, speed);
            let latency = stretcher.latency_frames();
            let output_latency = stretcher.latency_output_frames();
            assert!(latency > 0, "speed {speed}: latency must be reported");
            assert!(output_latency > 0);
            if speed > 1.0 {
                assert!(
                    output_latency < latency,
                    "speed {speed}: faster playback shortens latency"
                );
            } else {
                assert!(output_latency > latency);
            }
            let out = run(&mut stretcher, &input, 64);
            assert_all_finite(&out, &format!("short input {speed}"));
            let expected = (frames as f64 / f64::from(speed)).round() as usize;
            assert_eq!(
                out.len() / 2,
                expected,
                "speed {speed}: flush must preserve the exact duration"
            );
            assert!(
                out.iter().any(|s| s.abs() > 1e-6),
                "speed {speed}: short input must not become silence"
            );
        }
    }

    #[test]
    fn reset_drops_state_keeps_speed_and_is_deterministic() {
        let chunk = sine_stereo(4_096, RATE, 440.0, 0.5);
        for speed in [0.7_f32, 2.0, 0.3, 4.0] {
            let mut stretcher = TempoStretcher::new(RATE, 2, speed);
            let first = stretcher.process(&chunk[..chunk.len() / 2]);
            assert_all_finite(&first, "before reset");
            stretcher.reset();
            assert_eq!(stretcher.speed(), speed);
            let after = stretcher.process(&chunk[..chunk.len() / 2]);
            let mut fresh = TempoStretcher::new(RATE, 2, speed);
            let expected = fresh.process(&chunk[..chunk.len() / 2]);
            assert_eq!(after, expected, "speed {speed}: reset must restart cleanly");
            let tail = stretcher.flush();
            let expected_tail = fresh.flush();
            assert_eq!(tail, expected_tail, "speed {speed}: flush after reset");
        }
    }

    #[test]
    fn switching_back_to_one_x_is_bit_exact_bypass() {
        let mut stretcher = TempoStretcher::new(RATE, 2, 1.0);
        let input = sine_stereo(4_096, RATE, 440.0, 0.5);
        assert_eq!(stretcher.process(&input), input);
        assert!(stretcher.flush().is_empty());

        stretcher.set_speed(2.0);
        let stretched = stretcher.process(&input);
        assert_all_finite(&stretched, "2x before bypass");
        stretcher.set_speed(1.0);
        assert!(stretcher.is_bypass());
        let later = sine_stereo(2_048, RATE, 300.0, 0.4);
        let out = stretcher.process(&later);
        assert!(
            out.len() >= later.len(),
            "the faded 2x tail is followed by the new input"
        );
        assert_eq!(
            &out[out.len() - later.len()..],
            &later[..],
            "input after switching back to 1.0x must be bit-exact"
        );
        assert!(stretcher.flush().is_empty(), "bypass has no tail left");
    }

    #[test]
    fn speed_is_clamped_and_non_finite_falls_back_to_one() {
        assert_eq!(MIN_SPEED, 0.1);
        assert_eq!(MAX_SPEED, 5.0);
        let mut stretcher = TempoStretcher::new(RATE, 2, f32::NAN);
        assert_eq!(stretcher.speed(), 1.0);
        assert!(stretcher.is_bypass());
        for (raw, expected) in [
            (f32::NAN, 1.0_f32),
            (f32::INFINITY, 1.0),
            (f32::NEG_INFINITY, 1.0),
            (0.0, MIN_SPEED),
            (-3.0, MIN_SPEED),
            (99.0, MAX_SPEED),
            (2.5, 2.5),
        ] {
            stretcher.set_speed(raw);
            assert_eq!(stretcher.speed(), expected, "raw speed {raw}");
            assert_all_finite(
                &stretcher.process(&sine_stereo(2_048, RATE, 440.0, 0.3)),
                "clamp",
            );
        }
        assert_eq!(mode_for_speed(0.49), StretchMode::PhaseVocoder);
        assert_eq!(mode_for_speed(0.5), StretchMode::Wsola);
        assert_eq!(mode_for_speed(1.0), StretchMode::Bypass);
        assert_eq!(mode_for_speed(2.0), StretchMode::Wsola);
        assert_eq!(mode_for_speed(2.01), StretchMode::PhaseVocoder);
    }
}
