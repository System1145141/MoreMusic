//! The playback engine: one thread owns the decoder, resampler, DSP chain and CPAL stream.
//!
//! ## Threading
//!
//! `spawn` starts a single *player thread*. It owns:
//!
//! - the current `Source` (decoder + resampler) and the pre-opened next `Source`,
//! - the `Queue` (pure logic), the `EqSettings` and the DSP chain (`AudioChain`),
//! - the CPAL stream and the producer side of the lock-free ring buffer that feeds it.
//!
//! The command channel (`PlayerCommand`) is the only way the UI touches playback;
//! `PlayerEvent`s are the only way playback talks back.
//!
//! The audio callback owns only the ring buffer's consumer side and a few atomics
//! (gain, mute, frame counter, flush epoch). It never allocates, never locks and never logs, so
//! the realtime path stays safe. The DSP chain normally runs `200 ms` ahead of playback on the
//! player thread, which keeps the callback free of 31 cascaded biquads and FFT work while
//! still producing the meters the spectrum widget needs. This is a documented deviation from the
//! "chain inside the callback" wording in `docs/architecture.md`: the observable behaviour (audio
//! is EQ'd, spectrum is pre/post EQ) is identical, and the callback is stricter than the contract
//! asked for.
//!
//! ## Gapless and crossfade
//!
//! The next decoder is opened `2` seconds before the current track ends (`GAPLESS_LEAD_MS`), or
//! `crossfade_ms` before it when a crossfade is configured. At the boundary the sources are swapped
//! without touching the CPAL stream, so gapless playback has no audible gap. With
//! `crossfade_ms > 0` the tail of the current track and the head of the next are mixed with an
//! equal-power ramp (`crossfade_gains`).
//!
//! ## Position bookkeeping
//!
//! The audible position is derived from the callback's frame counter, not from what the decoder
//! has already produced, so changing the ring fill target does not move the playback clock.
//! `base_ms` + frames since `base_played` scaled by speed gives the
//! position; `base_played` is deliberately placed *ahead* of the counter when a new track starts
//! behind already queued audio (gapless switch), so the new track reports `0` until its first
//! sample is actually audible.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use mm_core::command::PlayerCommand;
use mm_core::config::AudioSettings;
use mm_core::eq::EqSettings;
use mm_core::error::{MError, Result as MResult};
use mm_core::event::{PlayerEvent, SpectrumFrame};
use mm_core::paths::AppPaths;
use mm_core::types::{PlaybackState, RepeatMode, Track};

use crate::decode::{Decoder, STREAM_PROBE_BYTES};
use crate::device::{self, OutputConfig, OutputStream};
use crate::dsp::{AudioChain, AudioChainNotification, PassthroughChain, SPECTRUM_BINS};
use crate::queue::Queue;
use crate::reference::{self, SpectrumAverage};
use crate::resample::Resampler;
use crate::stream_source::StreamProgress;
use crate::tempo::{MAX_SPEED, MIN_SPEED, TempoStretcher};

/// Stereo frames the ring buffer holds (about 1 s at 96 kHz, 0.5 s at 192 kHz).
const RING_FRAMES: usize = 96_000;
/// Frames produced per pump iteration.
const BLOCK_FRAMES: usize = 512;
/// How much audio the feeder keeps queued, in milliseconds.
const TARGET_MS: u64 = 200;
/// Absorb further scheduling delays for a short period after an underrun.
const RECOVERY_TARGET_MS: u64 = 400;
const RECOVERY_WINDOW: Duration = Duration::from_secs(10);
/// Source frames decoded per decoder read.
const DECODE_FRAMES: usize = 4_096;
/// How far ahead of the end of the track the next decoder is opened (gapless).
const GAPLESS_LEAD_MS: u64 = 2_000;
/// Position update interval (10 Hz).
const POSITION_INTERVAL: Duration = Duration::from_millis(100);
/// Spectrum update interval (~30 Hz).
const SPECTRUM_INTERVAL: Duration = Duration::from_millis(33);
/// Volume smoothing per frame, so gain changes never click.
const GAIN_SMOOTHING: f32 = 0.002;
/// Sanity clamp for the ring capacity computation.
const MIN_TARGET_FRAMES: usize = 1_024;
/// Scheduling slack in addition to the device period for a flush acknowledgement.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
/// Length of the built-in pause / resume / play / stop fade in milliseconds.
pub const FADE_MS: u32 = 12;
/// How long the player thread waits for the callback to finish a fade-out before pausing or
/// flushing the stream anyway.
const FADE_TIMEOUT: Duration = Duration::from_millis(250);

/// Some backends request two blocks back to back at startup or after an xrun.
/// Cap both preroll and steady-state targets at the actual ring capacity.
fn buffer_goal(rate: u32, ms: u64, device_frames: u32) -> usize {
    let frames = u64::from(rate) * ms / 1_000;
    frames
        .max(2 * u64::from(device_frames))
        .min(RING_FRAMES as u64) as usize
}

/// Equal-power crossfade gains for fade progress `t` (`0.0..=1.0`).
///
/// Returns `(outgoing, incoming)`. The gains satisfy `out² + in² == 1`, so the mix keeps a
/// constant perceived loudness through the fade. Exposed for tests and for the UI preview.
pub fn crossfade_gains(t: f32) -> (f32, f32) {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let angle = t * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Effective overlap in milliseconds for the automatic end-of-track transition.
///
/// * Plain crossfade (`natural_transition == false`): `crossfade_ms` (0 = off → gapless).
/// * Natural transition: `crossfade_ms` when non-zero, else `natural_transition_ms`.
///
/// Clamped to [`MAX_TRANSITION_MS`]. Guided only by energy envelopes; no BPM/beat analysis.
pub fn transition_overlap_ms(settings: &AudioSettings) -> u32 {
    let ms = if settings.natural_transition {
        if settings.crossfade_ms > 0 {
            settings.crossfade_ms
        } else {
            settings.natural_transition_ms
        }
    } else {
        settings.crossfade_ms
    };
    ms.min(MAX_TRANSITION_MS)
}

/// Mix one overlap frame for the natural transition (M5-06).
///
/// `t` is the equal-power fade progress `0.0..=1.0`; `a`/`b` are the outgoing/incoming
/// stereo frames; `env_a`/`env_b` are smoothed energy envelopes updated in place (seeded
/// from the first frame when `started` is false). The fade progress is advanced toward
/// the louder side (`t_eff = t + 0.15 * max(bias, 0) * sin(pi t)` where
/// `bias = (env_b - env_a) / (env_a + env_b)`), so a quiet tail or hot start breathes
/// naturally while the curve still hits 0/1 at the edges. When both tracks have similar
/// energy the bias is ~0 and the result matches the plain equal-power crossfade. A
/// per-frame peak guard guarantees `|out| <= 1.0` (no inter-sample clipping). No BPM or
/// beat analysis is involved.
pub fn mix_natural_frame(
    t: f32,
    a: (f32, f32),
    b: (f32, f32),
    env_a: &mut f32,
    env_b: &mut f32,
    started: &mut bool,
) -> (f32, f32) {
    let ea = a.0 * a.0 + a.1 * a.1;
    let eb = b.0 * b.0 + b.1 * b.1;
    if !*started {
        *env_a = ea;
        *env_b = eb;
        *started = true;
    } else {
        let alpha = 0.05;
        *env_a += (ea - *env_a) * alpha;
        *env_b += (eb - *env_b) * alpha;
    }
    let sum = *env_a + *env_b + 1e-12;
    let bias = ((*env_b - *env_a) / sum).clamp(-1.0, 1.0);
    let sin = (std::f32::consts::PI * t).sin();
    let t_eff = (t + 0.15 * bias.max(0.0) * sin).clamp(0.0, 1.0);
    let (o, i) = crossfade_gains(t_eff);
    let mut l = a.0 * o + b.0 * i;
    let mut r = a.1 * o + b.1 * i;
    let peak = l.abs().max(r.abs());
    if peak > 1.0 {
        let g = 1.0 / peak;
        l *= g;
        r *= g;
    }
    (
        if l.is_finite() { l } else { 0.0 },
        if r.is_finite() { r } else { 0.0 },
    )
}

/// Convert device frames into elapsed track milliseconds at playback `speed`.
///
/// At `speed = 2.0` a track advances twice as fast as the device clock, because the
/// pitch-preserving tempo stage consumes source frames twice as quickly (the output device clock
/// itself stays at real time, so output frames per track millisecond shrink with 1 / speed).
pub fn frames_to_ms(frames: u64, sample_rate: u32, speed: f32) -> f64 {
    if sample_rate == 0 {
        return 0.0;
    }
    frames as f64 * 1_000.0 * f64::from(speed) / f64::from(sample_rate)
}

/// Clock anchor after a speed change with `queued` frames already in the ring.
///
/// The queued frames were produced at `old_speed` and still play at that rate,
/// so the anchor compensates for the difference between the old and new frame
/// clock before the new speed takes over.
fn speed_anchor_ms(
    position_ms: f64,
    queued: u64,
    sample_rate: u32,
    old_speed: f32,
    new_speed: f32,
) -> f64 {
    let old_queued = frames_to_ms(queued, sample_rate, old_speed);
    let new_queued = frames_to_ms(queued, sample_rate, new_speed);
    (position_ms + old_queued - new_queued).max(0.0)
}

/// Length in frames of a full 0.0→1.0 fade at `sample_rate` (at least one frame).
pub fn fade_frames(sample_rate: u32) -> u32 {
    ((u64::from(sample_rate) * u64::from(FADE_MS)) / 1_000).max(1) as u32
}

/// Length in frames for a fade of `ms` milliseconds at `sample_rate`.
///
/// `0` milliseconds means an immediate step (no fade ramp). Non-zero durations
/// round to at least one frame. This is the parameterised fade used by
/// `audio.pauseFadeMs` (pause/resume/stop) and `audio.startFadeMs` (start of a
/// new track/stream).
pub fn fade_frames_ms(sample_rate: u32, ms: u32) -> u32 {
    if ms == 0 {
        0
    } else {
        ((u64::from(sample_rate) * u64::from(ms)) / 1_000).max(1) as u32
    }
}

/// Maximum fade length accepted for pause/resume/stop (ms).
pub const MAX_PAUSE_FADE_MS: u32 = 500;
/// Maximum start-of-track fade-in length accepted (ms).
pub const MAX_START_FADE_MS: u32 = 2_000;
/// Maximum natural-transition / crossfade overlap accepted (ms).
pub const MAX_TRANSITION_MS: u32 = 12_000;

/// Offline-testable linear gain envelope for the realtime callback.
///
/// The envelope moves from its current value toward [`FadeEnvelope::target`] by `1 / frames` per
/// frame, so a full 0→1 or 1→0 ramp takes exactly `frames` calls to [`FadeEnvelope::next_value`].
/// It is used for the short fade-in/fade-out around play, resume, pause and stop, and can also be
/// stepped offline in unit tests. Non-finite targets or envelope values fall back to safe values
/// (0.0 for a bad target, immediate full ramp to the target for an envelope reset), and the value
/// is always clamped to `0.0..=1.0`.
#[derive(Debug, Clone, Copy)]
pub struct FadeEnvelope {
    // The ramp is accumulated in f64 so that adding 1/frames exactly frames times really lands
    // on the target (f32 accumulation could fall a few ulps short and need an extra frame).
    value: f64,
    target: f64,
    frames: u32,
}

impl FadeEnvelope {
    /// A new envelope at 0.0 heading for 1.0 over `frames` frames (`0` means immediate).
    pub fn new(frames: u32) -> Self {
        Self {
            value: 0.0,
            target: 1.0,
            frames,
        }
    }

    /// Change the ramp length in frames (`0` means a single step reaches the target).
    pub fn set_frames(&mut self, frames: u32) {
        self.frames = frames;
    }

    /// Ramp length in frames.
    pub fn frames(&self) -> u32 {
        self.frames
    }

    /// Aim for `target` (clamped to `0.0..=1.0`; non-finite values fall back to 0.0).
    pub fn set_target(&mut self, target: f32) {
        self.target = if target.is_finite() {
            f64::from(target.clamp(0.0, 1.0))
        } else {
            0.0
        };
    }

    /// Current target.
    pub fn target(&self) -> f32 {
        self.target as f32
    }

    /// Jump the envelope to `value` (clamped to `0.0..=1.0`; non-finite values become 0.0).
    pub fn reset(&mut self, value: f32) {
        self.value = if value.is_finite() {
            f64::from(value.clamp(0.0, 1.0))
        } else {
            0.0
        };
    }

    /// Current envelope value.
    pub fn value(&self) -> f32 {
        if self.value.is_finite() {
            self.value.clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// True once the envelope has reached its target.
    pub fn is_at_target(&self) -> bool {
        if !self.value.is_finite() || !self.target.is_finite() {
            return true;
        }
        (self.value - self.target).abs() <= 1e-9
    }

    /// Advance one frame and return the new envelope value.
    ///
    /// The step is monotonic toward the target, never overshoots and always lands exactly on the
    /// target after `frames` steps (or one step when `frames == 0`).
    pub fn next_value(&mut self) -> f32 {
        if !self.value.is_finite() {
            self.value = 0.0;
        }
        if !self.target.is_finite() {
            self.target = 0.0;
        }
        let step = if self.frames == 0 {
            1.0
        } else {
            1.0 / f64::from(self.frames)
        };
        if self.value < self.target {
            let next = self.value + step;
            self.value = if next >= self.target - 1e-9 {
                self.target
            } else {
                next
            };
        } else if self.value > self.target {
            let next = self.value - step;
            self.value = if next <= self.target + 1e-9 {
                self.target
            } else {
                next
            };
        }
        self.value()
    }
}

/// State shared with the realtime callback.
#[derive(Debug)]
struct SharedOutput {
    /// Linear gain (volume × normalization) as `f32` bits.
    gain_bits: AtomicU32,
    /// Mute flag; the callback still consumes frames so the position keeps advancing.
    muted: AtomicBool,
    /// Frames written to the device since the stream was opened.
    frames_played: AtomicU64,
    /// Number of callbacks that ran dry.
    underruns: AtomicU64,
    /// Suppress expected short reads during a stream seek or a wait for missing bytes.
    /// A download that is still growing can already have plenty of playable audio.
    waiting_for_data: AtomicBool,
    /// Flush epoch requested by the player thread.
    flush_seq: AtomicU64,
    /// Highest flush epoch the callback has applied.
    flush_ack: AtomicU64,
    /// Set by the CPAL error callback when the stream breaks (device unplugged, exclusive grab).
    stream_lost: AtomicBool,
    /// Fade gate target: 1.0 = play at full gain (fading in if needed), 0.0 = fade out and hold
    /// silence without consuming the ring.
    fade_target_bits: AtomicU32,
    /// Incremented whenever a new segment must restart its fade-in from zero (new track/stream).
    fade_reset_seq: AtomicU64,
    /// Incremented on every close-gate request; the callback acknowledges it when silence is
    /// reached in [`SharedOutput::fade_zero_epoch`].
    fade_close_seq: AtomicU64,
    /// Highest close epoch the callback has faded down to zero for.
    fade_zero_epoch: AtomicU64,
    /// Device sample rate, used by the callback to size the fade in frames.
    sample_rate: AtomicU32,
    /// Pause/resume/stop fade duration in milliseconds (clamped to 0..=500).
    pause_fade_ms: AtomicU32,
    /// Start-of-track fade-in duration in milliseconds (clamped to 0..=2000).
    start_fade_ms: AtomicU32,
}

impl SharedOutput {
    fn new() -> Self {
        Self {
            gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            muted: AtomicBool::new(false),
            frames_played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            waiting_for_data: AtomicBool::new(false),
            flush_seq: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            stream_lost: AtomicBool::new(false),
            fade_target_bits: AtomicU32::new(1.0_f32.to_bits()),
            fade_reset_seq: AtomicU64::new(0),
            fade_close_seq: AtomicU64::new(0),
            fade_zero_epoch: AtomicU64::new(0),
            sample_rate: AtomicU32::new(device::FALLBACK_RATE),
            pause_fade_ms: AtomicU32::new(FADE_MS),
            start_fade_ms: AtomicU32::new(FADE_MS),
        }
    }

    fn set_gain(&self, gain: f32) {
        let gain = if gain.is_finite() {
            gain.clamp(0.0, 4.0)
        } else {
            1.0
        };
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    fn played(&self) -> u64 {
        self.frames_played.load(Ordering::Relaxed)
    }

    fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate.max(8_000), Ordering::Relaxed);
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed).max(8_000)
    }

    fn reset_gate_ack(&self) {
        let seq = self.fade_close_seq.load(Ordering::Acquire);
        self.fade_zero_epoch.store(seq, Ordering::Release);
    }

    fn set_fade_target(&self, target: f32) {
        let target = if target.is_finite() {
            target.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.fade_target_bits
            .store(target.to_bits(), Ordering::SeqCst);
    }

    fn fade_target(&self) -> f32 {
        let target = f32::from_bits(self.fade_target_bits.load(Ordering::SeqCst));
        if target.is_finite() {
            target.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Set the pause/resume/stop fade duration in milliseconds (0 = immediate).
    fn set_pause_fade_ms(&self, ms: u32) {
        self.pause_fade_ms
            .store(ms.min(MAX_PAUSE_FADE_MS), Ordering::Relaxed);
    }

    fn pause_fade_ms(&self) -> u32 {
        self.pause_fade_ms
            .load(Ordering::Relaxed)
            .min(MAX_PAUSE_FADE_MS)
    }

    /// Set the start-of-track fade-in duration in milliseconds (0 = immediate).
    fn set_start_fade_ms(&self, ms: u32) {
        self.start_fade_ms
            .store(ms.min(MAX_START_FADE_MS), Ordering::Relaxed);
    }

    fn start_fade_ms(&self) -> u32 {
        self.start_fade_ms
            .load(Ordering::Relaxed)
            .min(MAX_START_FADE_MS)
    }

    /// Open the gate and fade back to full gain. `reset_ramp` restarts the envelope at zero
    /// (new track, fresh stream, replay after end); a plain resume continues from silence.
    fn open_gate(&self, reset_ramp: bool) {
        if reset_ramp {
            self.fade_reset_seq.fetch_add(1, Ordering::SeqCst);
        }
        self.set_fade_target(1.0);
    }

    /// Close the gate: the callback ramps to silence, then stops consuming the ring. Returns the
    /// epoch to wait for with [`SharedOutput::gate_closed`].
    fn close_gate(&self) -> u64 {
        self.set_fade_target(0.0);
        self.fade_close_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn gate_closed(&self, epoch: u64) -> bool {
        self.fade_zero_epoch.load(Ordering::Acquire) >= epoch
    }
}

/// Everything the player thread accepts.
///
/// [`PlayerCommand`] lives in `mm-core`, which cannot name [`StreamProgress`] (this crate depends
/// on `mm-core`, not the other way round), so the progressive-playback load is a player-local
/// variant of the same command channel. The public surface is [`PlayerHandle::load_stream`].
#[derive(Debug)]
enum Control {
    /// A command from the public [`PlayerCommand`] set.
    Command(PlayerCommand),
    /// One app-owned load, either a growing file or an already complete cache hit.
    LoadRemote {
        attempt: u64,
        track: Track,
        progress: Option<Arc<StreamProgress>>,
        initial_seek_ms: Option<u64>,
    },
    /// Replace the queue with one track backed by a growing file and start playing it.
    LoadStream {
        /// The queue entry to play.
        track: Track,
        /// Download progress of the file behind `track`.
        progress: Arc<StreamProgress>,
        /// Optional initial position (resume / recovery seek) in milliseconds.
        initial_seek_ms: Option<u64>,
    },
    /// Promote a streaming queue entry from its growing `.part` path to the
    /// cache file's final name once the download has been renamed.
    UpdateTrackPath { from: PathBuf, to: PathBuf },
}

/// Handle to the player thread. Cheap to clone and safe to send to the UI thread.
#[derive(Debug, Clone)]
pub struct PlayerHandle {
    tx: Sender<Control>,
    shared: Arc<SharedOutput>,
}

impl PlayerHandle {
    /// Send a raw command. Returns `false` when the player thread is gone.
    pub fn send(&self, command: PlayerCommand) -> bool {
        self.tx.send(Control::Command(command)).is_ok()
    }

    /// Device frames written since the stream was opened (diagnostics).
    pub fn played_frames(&self) -> u64 {
        self.shared.played()
    }

    /// Number of callbacks that ran out of audio (should stay at zero).
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    /// Replace the queue with one track and start it.
    pub fn load(&self, track: Track) -> bool {
        self.send(PlayerCommand::Load(track))
    }

    /// Replace the queue with one track whose file is still being downloaded, and start it.
    ///
    /// The decoder blocks when it catches up with the downloaded bytes instead of stopping, so
    /// playback starts as soon as the header is readable. [`StreamProgress::finish`] turns the end
    /// of the file into a normal end of track; [`StreamProgress::fail`] surfaces as a
    /// [`PlayerEvent::Error`].
    pub fn load_stream(
        &self,
        track: Track,
        progress: Arc<StreamProgress>,
        initial_seek_ms: Option<u64>,
    ) -> bool {
        self.tx
            .send(Control::LoadStream {
                track,
                progress,
                initial_seek_ms,
            })
            .is_ok()
    }

    /// Replace the queue with one track and start it atomically at `position_ms`
    /// (no intermediate position-0 audio; FIX-05).
    pub fn load_with_seek(&self, track: Track, position_ms: u64) -> bool {
        self.send(PlayerCommand::LoadWithSeek { track, position_ms })
    }

    /// Load a remote cache entry and correlate its transport events with this
    /// attempt, including after the file is promoted or the song is retried.
    pub fn load_remote(
        &self,
        attempt: u64,
        track: Track,
        progress: Option<Arc<StreamProgress>>,
        initial_seek_ms: Option<u64>,
    ) -> bool {
        self.tx
            .send(Control::LoadRemote {
                attempt,
                track,
                progress,
                initial_seek_ms,
            })
            .is_ok()
    }

    /// Point a streaming queue entry at the cache file's final name after the
    /// download's `.part` file was renamed, without restarting playback.
    pub fn update_track_path(&self, from: PathBuf, to: PathBuf) -> bool {
        self.tx.send(Control::UpdateTrackPath { from, to }).is_ok()
    }

    /// Replace the queue and start at `start`.
    pub fn play_queue(&self, tracks: Vec<Track>, start: usize) -> bool {
        self.send(PlayerCommand::PlayQueue { tracks, start })
    }

    /// Replace the queue and start at `start`, atomically seeking to `position_ms`.
    pub fn play_queue_with_seek(&self, tracks: Vec<Track>, start: usize, position_ms: u64) -> bool {
        self.send(PlayerCommand::PlayQueueWithSeek {
            tracks,
            start,
            position_ms,
        })
    }

    /// Append tracks to the queue.
    pub fn enqueue(&self, tracks: Vec<Track>) -> bool {
        self.send(PlayerCommand::Enqueue(tracks))
    }

    /// Insert tracks at `index`.
    pub fn insert_at(&self, index: usize, tracks: Vec<Track>) -> bool {
        self.send(PlayerCommand::InsertAt { index, tracks })
    }

    /// Remove the queue entry at `index`.
    pub fn remove_at(&self, index: usize) -> bool {
        self.send(PlayerCommand::RemoveAt(index))
    }

    /// Move a queue entry.
    pub fn move_entry(&self, from: usize, to: usize) -> bool {
        self.send(PlayerCommand::Move { from, to })
    }

    /// Drop the queue.
    pub fn clear_queue(&self) -> bool {
        self.send(PlayerCommand::ClearQueue)
    }

    /// Jump to a queue index and play it.
    pub fn jump_to(&self, index: usize) -> bool {
        self.send(PlayerCommand::JumpTo(index))
    }

    /// Start or resume playback.
    pub fn play(&self) -> bool {
        self.send(PlayerCommand::Play)
    }

    /// Pause playback.
    pub fn pause(&self) -> bool {
        self.send(PlayerCommand::Pause)
    }

    /// Toggle play/pause.
    pub fn toggle(&self) -> bool {
        self.send(PlayerCommand::Toggle)
    }

    /// Stop and unload.
    pub fn stop(&self) -> bool {
        self.send(PlayerCommand::Stop)
    }

    /// Seek to an absolute position.
    pub fn seek(&self, position: Duration) -> bool {
        self.send(PlayerCommand::Seek(position))
    }

    /// Seek by a relative number of milliseconds.
    pub fn seek_by(&self, delta_ms: i64) -> bool {
        self.send(PlayerCommand::SeekBy(delta_ms))
    }

    /// Next track.
    pub fn next(&self) -> bool {
        self.send(PlayerCommand::Next)
    }

    /// Previous track.
    pub fn prev(&self) -> bool {
        self.send(PlayerCommand::Prev)
    }

    /// Set the volume (0.0..=1.0).
    pub fn set_volume(&self, volume: f32) -> bool {
        self.send(PlayerCommand::SetVolume(volume))
    }

    /// Mute or unmute.
    pub fn set_muted(&self, muted: bool) -> bool {
        self.send(PlayerCommand::SetMuted(muted))
    }

    /// Toggle mute.
    pub fn toggle_mute(&self) -> bool {
        self.send(PlayerCommand::SetMuted(
            !self.shared.muted.load(Ordering::Relaxed),
        ))
    }

    /// Set the playback speed (0.1..=5.0, pitch-preserving; non-finite falls back to 1.0).
    pub fn set_speed(&self, speed: f32) -> bool {
        self.send(PlayerCommand::SetSpeed(speed))
    }

    /// Set the repeat mode.
    pub fn set_repeat(&self, repeat: RepeatMode) -> bool {
        self.send(PlayerCommand::SetRepeat(repeat))
    }

    /// Turn shuffle on or off.
    pub fn set_shuffle(&self, shuffle: bool) -> bool {
        self.send(PlayerCommand::SetShuffle(shuffle))
    }

    /// Arm or cancel the one-shot "stop after the current track" action.
    pub fn set_stop_after_current(&self, enabled: bool) -> bool {
        self.send(PlayerCommand::SetStopAfterCurrent(enabled))
    }

    /// Enable or disable the persistent "stop after queue" setting (PART-01).
    pub fn set_stop_after_queue(&self, enabled: bool) -> bool {
        self.send(PlayerCommand::SetStopAfterQueue(enabled))
    }

    /// Set the normalization gain in dB.
    pub fn set_normalization(&self, gain_db: Option<f32>) -> bool {
        self.send(PlayerCommand::SetNormalization(gain_db))
    }

    /// Replace the whole EQ state.
    pub fn apply_eq(&self, eq: EqSettings) -> bool {
        self.send(PlayerCommand::ApplyEq(Box::new(eq)))
    }

    /// Enable or disable the EQ without losing its settings.
    pub fn set_eq_enabled(&self, enabled: bool) -> bool {
        self.send(PlayerCommand::SetEqEnabled(enabled))
    }

    /// Capture the current spectrum as the reference profile.
    pub fn capture_reference(&self) -> bool {
        self.send(PlayerCommand::CaptureReference)
    }

    /// Match the current EQ to the captured reference profile.
    pub fn match_reference(&self) -> bool {
        self.send(PlayerCommand::MatchReference)
    }

    /// Forget the captured reference profile (`清除参考`).
    pub fn clear_reference(&self) -> bool {
        self.send(PlayerCommand::ClearReference)
    }

    /// Select the output device by name (`None` = system default).
    pub fn set_device(&self, device: Option<String>) -> bool {
        self.send(PlayerCommand::SetDevice(device))
    }

    /// Replace the audio output settings (sample rate, buffer, exclusive mode,
    /// crossfade, gapless, dither) at runtime. The output stream is reopened
    /// only when one of the stream-shaping fields changed.
    pub fn set_audio_settings(&self, settings: AudioSettings) -> bool {
        self.send(PlayerCommand::SetAudioSettings(Box::new(settings)))
    }

    /// Apply spatial-effect settings and an optional IR path (M5-09).
    pub fn apply_spatial(
        &self,
        settings: mm_core::SpatialSettings,
        ir_path: Option<PathBuf>,
    ) -> bool {
        self.send(PlayerCommand::ApplySpatial {
            settings: Box::new(settings),
            ir_path,
        })
    }

    /// Load (Some) or unload (None) an external DSP provider library (M5-10).
    ///
    /// `request_id` correlates `PlayerEvent::ExternalDspLoaded` / `ExternalDspFailed`.
    pub fn apply_external_dsp(&self, path: Option<PathBuf>, request_id: u64) -> bool {
        self.send(PlayerCommand::SetExternalDsp { path, request_id })
    }

    /// Play a different file inside the current queue entry.
    pub fn switch_source(&self, path: PathBuf) -> bool {
        self.send(PlayerCommand::SwitchSource(path))
    }

    /// Shut the player thread down.
    pub fn shutdown(&self) -> bool {
        self.send(PlayerCommand::Shutdown)
    }
}

/// Start the player with the default passthrough chain (meters only).
pub fn spawn(
    paths: AppPaths,
    cfg: AudioSettings,
    eq: EqSettings,
) -> (PlayerHandle, Receiver<PlayerEvent>) {
    spawn_with_chain(
        paths,
        cfg,
        eq,
        Box::new(PassthroughChain::new(SPECTRUM_BINS)),
    )
}

/// Start the player with a custom DSP chain.
///
/// The application plugs `mm_dsp::Chain` in here through the `AudioChain` adapter, so this crate
/// never depends on `mm-dsp`.
pub fn spawn_with_chain(
    paths: AppPaths,
    cfg: AudioSettings,
    eq: EqSettings,
    chain: Box<dyn AudioChain + Send>,
) -> (PlayerHandle, Receiver<PlayerEvent>) {
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<Control>();
    let (event_tx, event_rx) = crossbeam_channel::unbounded();
    let shared = Arc::new(SharedOutput::new());
    let handle = PlayerHandle {
        tx: cmd_tx,
        shared: Arc::clone(&shared),
    };
    let error_tx = event_tx.clone();
    let thread_shared = Arc::clone(&shared);
    let spawned = std::thread::Builder::new()
        .name("mm-audio-player".to_string())
        .spawn(move || {
            let mut player = Player::new(paths, cfg, eq, chain, cmd_rx, event_tx, thread_shared);
            player.run();
        });
    if let Err(err) = spawned {
        let _ = error_tx.send(PlayerEvent::Error(format!("无法启动播放线程：{err}")));
    }
    (handle, event_rx)
}

/// Direction chosen for an incremental non-blocking streaming seek (FIX-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekDirection {
    /// Target is ahead of the current decoder position: decode and discard forward.
    Forward,
    /// Target is behind (or restart requested): decode from a fresh non-blocking source.
    Restart,
}

/// In-progress incremental streaming seek on [`Source`]. `scan` is boxed so the
/// recursive `Source` type has a finite size.
struct StreamSeekState {
    target_ms: u64,
    direction: SeekDirection,
    /// Temporary scan source for `Restart` seeks (None while header bytes are still arriving).
    scan: Option<Box<Source>>,
}

/// Non-blocking prefetch outcome for crossfade mixing (FIX-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefetchOutcome {
    /// Audio is buffered; `frames` is how many stereo frames are immediately readable.
    Ready {
        /// Immediately readable device-rate stereo frames.
        frames: usize,
    },
    /// Decoder reached end of stream and all buffered audio has been consumed.
    Eof,
    /// No frames are available right now (stream starved / bytes not downloaded yet).
    Waiting,
}

/// Maximum decode blocks per non-blocking seek / prefetch slice (keeps each feeder
/// step well under a few milliseconds).
const SEEK_BLOCKS_PER_PUMP: usize = 2;
const PREFETCH_BLOCKS_PER_CALL: usize = 8;

/// One playable file: decoder → pitch-preserving tempo stage (source rate) → sample-rate
/// resampler → device-rate stereo frames.
struct Source {
    decoder: Decoder,
    /// Pitch-preserving playback-speed stage at the decoded source rate.
    tempo: TempoStretcher,
    /// Pure sample-rate conversion from the source rate to the device rate.
    resampler: Resampler,
    /// Device-rate interleaved stereo frames produced but not yet queued.
    pending: Vec<f32>,
    /// Read cursor into `pending` (in samples).
    offset: usize,
    /// Scratch for decoded source frames.
    raw: Vec<f32>,
    /// True once the decoder reported end of stream.
    eof: bool,
    /// True once [`TempoStretcher::flush`] and [`Resampler::flush`] have handed over the tails.
    tail_flushed: bool,
    /// Track duration in milliseconds (container value, else the queue entry's).
    duration_ms: u64,
    /// ReplayGain pre-gain from the file's tags, in dB (0 when untagged).
    replay_gain_db: f32,
    /// Download progress when this source plays a file that is still being written.
    stream: Option<Arc<StreamProgress>>,
    /// The file this source plays.
    path: PathBuf,
    /// Track template this source was opened from (used by non-blocking restart seeks).
    track: Track,
    /// Output device rate this source resamples into.
    device_rate: u32,
    /// Active non-blocking streaming seek, if any (FIX-02).
    seek_state: Option<StreamSeekState>,
}

impl Source {
    /// Open `track` and prepare a resampler into `device_rate`.
    fn new(track: &Track, device_rate: u32, speed: f32) -> MResult<Self> {
        let decoder = Decoder::open_track(track)?;
        Self::from_decoder(track, device_rate, speed, decoder, None)
    }

    /// Open `track` from a file the download thread is still writing.
    ///
    /// Initial probing is blocking (bounded by `STREAM_PROBE_TIMEOUT`), then the
    /// underlying `GrowableFile` is switched to non-blocking mode so feeder reads
    /// and seeks never block the player loop waiting for bytes (FIX-02).
    fn new_stream(
        track: &Track,
        device_rate: u32,
        speed: f32,
        progress: Arc<StreamProgress>,
    ) -> MResult<Self> {
        let path = track.playback_path().ok_or_else(|| {
            MError::Unsupported(format!("track {} has no local file", track.title))
        })?;
        let decoder = Decoder::open_stream(path, Arc::clone(&progress))?;
        Self::build_stream(track, device_rate, speed, progress, decoder)
    }

    /// Non-blocking stream open from byte 0 (used by Restart incremental seeks).
    fn new_stream_nonblocking(
        path: &Path,
        track: &Track,
        device_rate: u32,
        speed: f32,
        progress: Arc<StreamProgress>,
    ) -> MResult<Self> {
        let decoder = Decoder::open_stream_nonblocking(path, Arc::clone(&progress))?;
        Self::build_stream(track, device_rate, speed, progress, decoder)
    }

    fn build_stream(
        track: &Track,
        device_rate: u32,
        speed: f32,
        progress: Arc<StreamProgress>,
        mut decoder: Decoder,
    ) -> MResult<Self> {
        decoder.apply_track_hints(track);
        decoder.set_nonblocking(true);
        Self::from_decoder(track, device_rate, speed, decoder, Some(progress))
    }

    /// Build the resampler and the bookkeeping around an already opened decoder.
    fn from_decoder(
        track: &Track,
        device_rate: u32,
        speed: f32,
        decoder: Decoder,
        stream: Option<Arc<StreamProgress>>,
    ) -> MResult<Self> {
        let in_rate = decoder.sample_rate().clamp(8_000, 384_000);
        // The tempo stage operates at the source rate and keeps the pitch; rubato only converts
        // the rate to the device afterwards. Speed 1.0 (or a non-finite value) is a bit-exact
        // bypass in the stretcher, so same-rate playback stays bit-exact end to end.
        let tempo = TempoStretcher::new(in_rate, 2, speed);
        let resampler = Resampler::new(in_rate, device_rate, 2)?;
        let duration_ms = if decoder.duration_ms() > 0 {
            decoder.duration_ms()
        } else {
            track.duration_ms
        };
        let replay_gain_db = track
            .path
            .as_deref()
            .and_then(track_replay_gain)
            .unwrap_or(0.0);
        Ok(Self {
            decoder,
            tempo,
            resampler,
            pending: Vec::new(),
            offset: 0,
            raw: Vec::new(),
            eof: false,
            tail_flushed: false,
            duration_ms,
            replay_gain_db,
            stream,
            path: track
                .playback_path()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
            track: track.clone(),
            device_rate,
            seek_state: None,
        })
    }

    /// Duration of the source in milliseconds.
    fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// File currently playing.
    fn path(&self) -> &Path {
        &self.path
    }

    /// Frames buffered and not handed out yet.
    fn buffered_frames(&self) -> usize {
        (self.pending.len().saturating_sub(self.offset)) / 2
    }

    /// True when the decoder is done and everything has been read out.
    fn exhausted(&self) -> bool {
        self.seek_state.is_none() && self.eof && self.buffered_frames() == 0
    }

    fn is_seeking(&self) -> bool {
        self.seek_state.is_some()
    }

    /// Decode, time-stretch and resample one source block into `self.pending`.
    fn decode_into_pending(&mut self) -> MResult<usize> {
        self.raw.clear();
        let got = self.decoder.read(&mut self.raw)?;
        if got == 0 {
            self.eof = true;
            self.flush_tail();
            return Ok(0);
        }
        let stretched = self.tempo.process(&self.raw);
        if !stretched.is_empty() {
            let produced = self.resampler.process(&stretched);
            self.pending.extend_from_slice(&produced);
        }
        Ok(got)
    }

    /// Decode, time-stretch and resample until `frames` device frames are buffered or the file
    /// ends.
    fn ensure(&mut self, frames: usize) -> MResult<()> {
        let target = frames.max(DECODE_FRAMES);
        let mut guard = 0;
        while self.buffered_frames() < target && !self.eof {
            guard += 1;
            if guard > 4_096 {
                break;
            }
            if self.decode_into_pending()? == 0 {
                break;
            }
        }
        Ok(())
    }

    /// Non-blocking prefetch for crossfade (FIX-04): decodes into `self.pending`
    /// without consuming any frames. Returns `Waiting` when no frames can be
    /// produced right now, `Eof` only when the source truly reached end of stream
    /// (`exhausted`), and `Ready { frames }` with the immediately available count.
    fn try_prefetch(&mut self, frames: usize) -> MResult<PrefetchOutcome> {
        if self.seek_state.is_some() {
            return Ok(PrefetchOutcome::Waiting);
        }
        if self.stream.is_some() {
            self.decoder.set_nonblocking(true);
        }
        let target = frames.max(1);
        for _ in 0..PREFETCH_BLOCKS_PER_CALL {
            if self.eof || self.buffered_frames() >= target {
                break;
            }
            match self.decode_into_pending() {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) if self.stream.is_some() && is_stream_starvation(&err) => break,
                Err(err) => return Err(err),
            }
        }
        if self.exhausted() {
            return Ok(PrefetchOutcome::Eof);
        }
        let available = self.buffered_frames();
        if available > 0 {
            Ok(PrefetchOutcome::Ready {
                frames: available.min(target),
            })
        } else {
            Ok(PrefetchOutcome::Waiting)
        }
    }

    /// Copy already-buffered frames without running the decoder (used after `try_prefetch`).
    fn read_buffered(&mut self, want: usize, out: &mut [f32]) -> usize {
        let n = want.min(self.buffered_frames()).min(out.len() / 2);
        if n > 0 {
            let start = self.offset;
            let end = start + n * 2;
            out[..n * 2].copy_from_slice(&self.pending[start..end]);
            self.offset = end;
            if self.offset >= 8_192 && self.offset * 2 >= self.pending.len() {
                self.pending.drain(..self.offset);
                self.offset = 0;
            }
        }
        n
    }

    /// Hand over the tempo stage's and then the resampler's buffered tails once the decoder hit
    /// end of stream.
    ///
    /// The stretcher holds up to its grain/FFT latency and emits its exact duration-compensated
    /// tail at flush; that tail is fed through the resampler, whose own last partial chunk
    /// (up to one `CHUNK_FRAMES`, about 10.7 ms at 44.1 → 48 kHz) is then flushed as well.
    /// Without this the end of every track is cut short (and gapless playback loses that slice),
    /// and the stretched output would be shorter than `input / speed`.
    fn flush_tail(&mut self) {
        if self.tail_flushed {
            return;
        }
        self.tail_flushed = true;
        let stretched_tail = self.tempo.flush();
        if !stretched_tail.is_empty() {
            let resampled = self.resampler.process(&stretched_tail);
            self.pending.extend_from_slice(&resampled);
        }
        let tail = self.resampler.flush();
        if !tail.is_empty() {
            self.pending.extend_from_slice(&tail);
        }
    }

    /// Read up to `want` frames into `out` (interleaved stereo). Returns the frames written.
    fn read(&mut self, want: usize, out: &mut [f32]) -> MResult<usize> {
        let want = want.min(out.len() / 2);
        if want == 0 || self.seek_state.is_some() {
            return Ok(0);
        }
        self.ensure(want)?;
        let available = self.buffered_frames();
        let n = want.min(available);
        if n > 0 {
            let start = self.offset;
            let end = start + n * 2;
            out[..n * 2].copy_from_slice(&self.pending[start..end]);
            self.offset = end;
            if self.offset >= 8_192 && self.offset * 2 >= self.pending.len() {
                self.pending.drain(..self.offset);
                self.offset = 0;
            }
        }
        Ok(n)
    }

    /// Synchronous seek to `ms` (local files and finished downloads). Clears any
    /// in-progress incremental stream seek and restores the non-blocking default
    /// afterwards (FIX-02 / FIX-04).
    fn seek(&mut self, ms: u64) -> MResult<()> {
        self.seek_state = None;
        self.decoder.set_nonblocking(false);
        let result = self.decoder.seek(ms);
        self.decoder
            .set_nonblocking(self.stream.as_ref().is_some_and(|p| !p.is_done()));
        result?;
        self.tempo.reset();
        self.resampler.reset();
        self.pending.clear();
        self.offset = 0;
        self.eof = false;
        self.tail_flushed = false;
        Ok(())
    }

    /// Start a non-blocking incremental stream seek (FIX-02).
    ///
    /// Drops pre-seek `pending` samples immediately so no old audio plays after the
    /// seek, then decodes and discards in small slices from `pump_stream_seek`.
    fn start_stream_seek(&mut self, target_ms: u64) {
        let target = if self.duration_ms > 0 {
            target_ms.min(self.duration_ms)
        } else {
            target_ms
        };
        let cur = self.decoder.position_ms();
        let direction = if target >= cur {
            SeekDirection::Forward
        } else {
            SeekDirection::Restart
        };
        self.decoder.set_nonblocking(true);
        self.pending.clear();
        self.offset = 0;
        self.eof = false;
        self.tail_flushed = false;
        self.seek_state = Some(StreamSeekState {
            target_ms: target,
            direction,
            scan: None,
        });
    }

    fn seek_target_ms(&self) -> u64 {
        self.seek_state
            .as_ref()
            .map(|state| state.target_ms)
            .unwrap_or(self.decoder.position_ms())
    }

    /// Advance an in-progress streaming seek by one bounded slice. Returns `Ok(true)`
    /// once the seek completed (decoder positioned at target, tempo/resampler reset).
    fn pump_stream_seek(&mut self) -> MResult<bool> {
        let Some(state) = self.seek_state.as_ref() else {
            return Ok(true);
        };
        let target_ms = state.target_ms;
        let direction = state.direction;
        match direction {
            SeekDirection::Forward => {
                self.decoder.set_nonblocking(true);
                if self.decoder.discard_to(target_ms, SEEK_BLOCKS_PER_PUMP)? {
                    self.tempo.reset();
                    self.resampler.reset();
                    self.pending.clear();
                    self.offset = 0;
                    self.eof = false;
                    self.tail_flushed = false;
                    self.seek_state = None;
                    return Ok(true);
                }
                Ok(false)
            }
            SeekDirection::Restart => {
                let needs_open = self
                    .seek_state
                    .as_ref()
                    .is_none_or(|state| state.scan.is_none());
                if needs_open {
                    let Some(progress) = self.stream.clone() else {
                        // Not a streaming source after all: sync seek once.
                        self.seek(target_ms)?;
                        return Ok(true);
                    };
                    let scan_path = self.path.clone();
                    let speed = self.tempo.speed();
                    match Self::new_stream_nonblocking(
                        &scan_path,
                        &self.track,
                        self.device_rate,
                        speed,
                        Arc::clone(&progress),
                    ) {
                        Ok(scan) => {
                            if let Some(state) = self.seek_state.as_mut() {
                                state.scan = Some(Box::new(scan));
                            }
                        }
                        Err(err) => {
                            if progress.is_done() {
                                // Download finished and still cannot open: real error.
                                self.seek_state = None;
                                return Err(err);
                            }
                            if is_stream_seek_retryable(&err)
                                || is_stream_starvation(&err)
                                || progress.len() < STREAM_PROBE_BYTES * 8
                            {
                                return Ok(false);
                            }
                            self.seek_state = None;
                            return Err(err);
                        }
                    }
                }
                let done = match self
                    .seek_state
                    .as_mut()
                    .and_then(|state| state.scan.as_mut())
                {
                    Some(scan) => {
                        scan.decoder.set_nonblocking(true);
                        scan.decoder.discard_to(target_ms, SEEK_BLOCKS_PER_PUMP)?
                    }
                    None => false,
                };
                if done
                    && let Some(mut state) = self.seek_state.take()
                    && let Some(scan) = state.scan.take()
                {
                    let mut fresh = *scan;
                    fresh.tempo.reset();
                    fresh.resampler.reset();
                    fresh.pending.clear();
                    fresh.offset = 0;
                    fresh.eof = false;
                    fresh.tail_flushed = false;
                    fresh.seek_state = None;
                    fresh.track = self.track.clone();
                    fresh.path = self.path.clone();
                    *self = fresh;
                    return Ok(true);
                }
                Ok(false)
            }
        }
    }

    /// Apply a new playback speed (pitch-preserving, clamped to `MIN_SPEED`..=`MAX_SPEED`).
    fn set_speed(&mut self, speed: f32) -> MResult<()> {
        self.tempo.set_speed(speed);
        Ok(())
    }

    /// Current playback speed of this source.
    #[cfg(test)]
    fn speed(&self) -> f32 {
        self.tempo.speed()
    }
}

/// An in-progress equal-power crossfade.
#[derive(Debug, Clone, Copy)]
struct Crossfade {
    /// Frames mixed so far.
    done: usize,
    /// Total frames in the fade.
    total: usize,
    /// Natural transition: energy-envelope guided overlap instead of a plain
    /// equal-power ramp (M5-06).
    natural: bool,
    /// Smoothed energy envelope of the outgoing track (natural mode).
    env_a: f32,
    /// Smoothed energy envelope of the incoming track (natural mode).
    env_b: f32,
    /// True once the envelopes were seeded from the first frame.
    env_started: bool,
}

/// A reference-spectrum task waiting for enough analyser frames.
///
/// The plugin reads one `requestAnimationFrame` per frame (250 for a capture,
/// 30 for a match); the player polls the chain's analyser on its spectrum tick
/// and feeds the same [`SpectrumAverage`] until it is ready.
#[derive(Debug)]
enum ReferenceJob {
    /// Collecting the 250-frame average that becomes the profile.
    Capture(SpectrumAverage),
    /// Collecting the 30-frame average a match is computed from.
    Match(SpectrumAverage),
}

impl ReferenceJob {
    fn average(&mut self) -> &mut SpectrumAverage {
        match self {
            Self::Capture(average) | Self::Match(average) => average,
        }
    }
}

/// Everything the player thread owns.
struct Player {
    paths: AppPaths,
    settings: AudioSettings,
    eq: EqSettings,
    queue: Queue,
    remote_attempt: Option<u64>,
    chain: Box<dyn AudioChain + Send>,
    out: Option<OutputStream>,
    producer: Option<rtrb::Producer<f32>>,
    device: Option<String>,
    device_rate: u32,
    shared: Arc<SharedOutput>,
    events: Sender<PlayerEvent>,
    cmds: Receiver<Control>,
    src: Option<Source>,
    next: Option<Source>,
    next_index: Option<usize>,
    next_blocked: Option<usize>,
    crossfade: Option<Crossfade>,
    pending_eof: bool,
    /// True while a streaming source is stalled and we already emitted StreamStalled.
    stream_stalled: bool,
    /// One-shot "stop after the current track" armed from the sleep-timer UI.
    stop_after_current: bool,
    state: PlaybackState,
    speed: f32,
    base_ms: f64,
    base_played: u64,
    pending_device: Option<String>,
    flush_started: Option<Instant>,
    last_underruns: u64,
    extra_buffer_until: Option<Instant>,
    /// Set by `PlayerCommand::Shutdown`; makes `handle` return `true` so the
    /// main loop exits even while a `PlayerHandle` is still alive.
    shutdown_requested: bool,
    reference_job: Option<ReferenceJob>,
    last_position: Instant,
    last_spectrum: Instant,
    block_mix: Vec<f32>,
    block_a: Vec<f32>,
    block_b: Vec<f32>,
}

impl Player {
    #[allow(clippy::too_many_arguments)]
    fn new(
        paths: AppPaths,
        settings: AudioSettings,
        eq: EqSettings,
        chain: Box<dyn AudioChain + Send>,
        cmds: Receiver<Control>,
        events: Sender<PlayerEvent>,
        shared: Arc<SharedOutput>,
    ) -> Self {
        let mut chain = chain;
        chain.set_settings(&eq);
        let device_rate = settings.sample_rate.unwrap_or(device::FALLBACK_RATE);
        let gain = gain_for(&settings);
        shared.set_gain(gain);
        shared.set_sample_rate(device_rate);
        shared.set_pause_fade_ms(settings.pause_fade_ms);
        shared.set_start_fade_ms(settings.start_fade_ms);
        shared.muted.store(false, Ordering::Relaxed);
        Self {
            paths,
            settings,
            eq,
            queue: Queue::new(),
            remote_attempt: None,
            chain,
            out: None,
            producer: None,
            device: None,
            device_rate,
            shared,
            events,
            cmds,
            src: None,
            next: None,
            next_index: None,
            next_blocked: None,
            crossfade: None,
            pending_eof: false,
            stream_stalled: false,
            stop_after_current: false,
            state: PlaybackState::Stopped,
            speed: 1.0,
            base_ms: 0.0,
            base_played: 0,
            pending_device: None,
            flush_started: None,
            last_underruns: 0,
            extra_buffer_until: None,
            shutdown_requested: false,
            reference_job: None,
            last_position: Instant::now(),
            last_spectrum: Instant::now(),
            block_mix: vec![0.0; BLOCK_FRAMES * 2],
            block_a: vec![0.0; BLOCK_FRAMES * 2],
            block_b: vec![0.0; BLOCK_FRAMES * 2],
        }
    }

    /// Main loop: commands, then one tick of feeding. Exits on `Shutdown` or a dropped handle.
    fn run(&mut self) {
        tracing::debug!(
            "mm-audio player starting, library root {}",
            self.paths.root().display()
        );
        self.chain.set_dither_output(self.settings.dither_output);
        self.attach_output(self.settings.device.clone());
        self.emit_initial();
        loop {
            let mut shutdown = false;
            match self.cmds.recv_timeout(Duration::from_millis(4)) {
                Ok(command) => {
                    shutdown = self.handle(command);
                    while !shutdown {
                        match self.cmds.try_recv() {
                            Ok(command) => shutdown = self.handle(command),
                            Err(_) => break,
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if shutdown {
                break;
            }
            if let Err(err) = self.tick() {
                self.fail(&err);
            }
        }
        if !self.shutdown_requested {
            self.finish();
        }
    }

    /// Emit the state the UI needs before the first command arrives.
    fn emit_initial(&mut self) {
        self.emit(PlayerEvent::State(self.state));
        self.emit(PlayerEvent::Track(None));
        self.emit(PlayerEvent::Queue(Vec::new()));
        self.emit(PlayerEvent::Volume(self.settings.volume));
        self.emit(PlayerEvent::Muted(
            self.shared.muted.load(Ordering::Relaxed),
        ));
        self.emit(PlayerEvent::Speed(self.speed));
        self.emit(PlayerEvent::Mode {
            repeat: self.queue.repeat(),
            shuffle: self.queue.shuffle(),
        });
        let eq = self.eq.clone();
        self.emit(PlayerEvent::Eq(Box::new(eq)));
        self.emit(PlayerEvent::Device(self.device.clone()));
        self.emit(PlayerEvent::Position {
            position_ms: 0,
            duration_ms: 0,
        });
    }

    /// Send one event, ignoring a gone receiver.
    fn emit(&self, event: PlayerEvent) {
        let event = match (self.remote_attempt, &event) {
            (
                Some(attempt),
                PlayerEvent::Track(_)
                | PlayerEvent::Queue(_)
                | PlayerEvent::State(_)
                | PlayerEvent::Position { .. }
                | PlayerEvent::Eof
                | PlayerEvent::StreamStalled { .. }
                | PlayerEvent::StreamSeeking { .. },
            ) => PlayerEvent::Remote {
                attempt,
                event: Box::new(event),
            },
            _ => event,
        };
        let _ = self.events.send(event);
    }

    /// Report a fatal error and stop.
    ///
    /// Pause the stream and unload the source like `stop()`, otherwise the
    /// queued audio kept playing after a decode error while the UI said
    /// stopped, and Play re-entered the same erroring source.
    fn fail(&mut self, err: &MError) {
        self.state = PlaybackState::Stopped;
        let _ = self.shared.close_gate();
        self.request_flush();
        if let Some(out) = &self.out {
            out.pause();
        }
        self.src = None;
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.stream_stalled = false;
        self.base_ms = 0.0;
        self.base_played = self.shared.played();
        self.reference_job = None;
        self.shared.waiting_for_data.store(false, Ordering::Relaxed);
        self.chain.reset();
        self.refresh_gain();
        self.emit(PlayerEvent::Error(err.to_string()));
        self.emit(PlayerEvent::State(PlaybackState::Stopped));
    }

    /// Stop the stream and release the device.
    fn finish(&mut self) {
        self.state = PlaybackState::Stopped;
        let _ = self.shared.close_gate();
        if let Some(out) = self.out.take() {
            out.pause();
        }
        self.producer = None;
        self.src = None;
        self.next = None;
        self.shared.waiting_for_data.store(false, Ordering::Relaxed);
        self.emit(PlayerEvent::State(PlaybackState::Stopped));
    }

    /// One loop iteration: keep the ring full, publish position and spectrum.
    fn tick(&mut self) -> MResult<()> {
        // Drain chain notifications on EVERY player loop, including paused/stopped
        // loops and iterations where `produced == 0` (FIX-08 / FIX-09).
        self.drain_chain_notifications();
        if self.shared.stream_lost.swap(false, Ordering::Relaxed)
            || self
                .out
                .as_mut()
                .is_some_and(|out| out.backend_stalled(Instant::now()))
        {
            self.recover_stream()?;
        }
        self.shared.waiting_for_data.store(
            self.stream_stalled || self.stream_seek_active() || self.pending_eof,
            Ordering::Relaxed,
        );
        if self.stream_seek_active() {
            self.pump_stream_seek()?;
        } else if self.state == PlaybackState::Playing {
            self.maintain()?;
            self.pump()?;
            self.check_end()?;
        }
        // Positions are pushed by pause/seek/stop and by track changes, so an idle player does not
        // need to repeat the same value ten times a second.
        if self.state == PlaybackState::Playing && self.last_position.elapsed() >= POSITION_INTERVAL
        {
            self.last_position = Instant::now();
            self.emit_position();
        }
        if self.state == PlaybackState::Playing && self.last_spectrum.elapsed() >= SPECTRUM_INTERVAL
        {
            self.last_spectrum = Instant::now();
            self.emit_spectrum();
            self.poll_reference();
        }
        Ok(())
    }

    /// Open the next decoder early and start a crossfade when it is time.
    fn maintain(&mut self) -> MResult<()> {
        if self.src.is_none() {
            self.start_current()?;
            if self.src.is_none() {
                return Ok(());
            }
        }
        if self.next.is_none() {
            self.maybe_prepare_next()?;
        }
        if self.crossfade.is_none() {
            self.maybe_start_crossfade()?;
        }
        Ok(())
    }

    /// Fill the ring buffer up to the configured target.
    fn pump(&mut self) -> MResult<()> {
        if self.producer.is_none() {
            return Ok(());
        }
        if !self.flush_settled() {
            // Only a running callback can discard the previous track. Never
            // publish new samples on top of it, even if the device is late.
            if let Some(out) = &self.out
                && out.is_paused()
                && !out.resume()
            {
                return self.recover_stream();
            }
            let period = Duration::from_secs_f64(
                f64::from(self.device_buffer_frames()) / f64::from(self.device_rate.max(1)),
            );
            if self
                .flush_started
                .get_or_insert_with(Instant::now)
                .elapsed()
                >= FLUSH_TIMEOUT + period
                && !self.flush_settled()
            {
                tracing::warn!("audio callback did not acknowledge flush, replacing output");
                return self.recover_stream();
            }
            return Ok(());
        }
        self.flush_started = None;
        // Take one snapshot. Even if the callback consumes as fast as we decode,
        // return to the command loop after this refill.
        let target = self.target_frames(Instant::now());
        let mut remaining = target.saturating_sub(self.queued_frames());
        while remaining > 0 {
            let frames = BLOCK_FRAMES.min(remaining);
            let mut block = std::mem::take(&mut self.block_mix);
            if block.len() < frames * 2 {
                block.resize(frames * 2, 0.0);
            }
            block[..frames * 2].fill(0.0);
            let produced = self.fill_block(frames, &mut block[..frames * 2]);
            let produced = match produced {
                Ok(produced) => produced,
                Err(err) => {
                    self.block_mix = block;
                    return Err(err);
                }
            };
            if produced > 0 {
                // The DSP chain runs here, on the feeder thread, one block ahead of the callback
                // that pushes the samples to the device.
                self.chain
                    .process(&mut block[..produced * 2], self.device_rate);
            }
            if produced > 0
                && let Some(producer) = self.producer.as_mut()
            {
                // Publish the whole block at once. The consumer can never see
                // half of a stereo frame if the feeder is preempted.
                producer
                    .push_entire_slice(&block[..produced * 2])
                    .map_err(|_| MError::Audio("音频缓冲区空间不足".to_string()))?;
            }
            self.block_mix = block;
            if produced < frames {
                break;
            }
            remaining -= produced;
        }
        self.resume_when_prerolled();
        Ok(())
    }

    fn device_buffer_frames(&self) -> u32 {
        self.out.as_ref().map_or(0, OutputStream::buffer_frames)
    }

    /// Queue at least 60 ms and enough for the device's initial requests.
    fn preroll_frames(&self) -> usize {
        buffer_goal(self.device_rate, 60, self.device_buffer_frames()).max(256)
    }

    /// Start the stream once enough audio is queued.
    ///
    /// Keeping the stream paused while the feeder refills the ring after a flush, seek or device
    /// switch is what stops the callback from reporting underruns for audio that has simply not been
    /// produced yet. A source that is already exhausted counts as ready, so the last few frames of a
    /// short track still play.
    fn resume_when_prerolled(&mut self) {
        if self.state != PlaybackState::Playing || !self.flush_settled() {
            return;
        }
        let ready = self.queued_frames() >= self.preroll_frames()
            || self.pending_eof
            || self.src.as_ref().is_some_and(|source| source.exhausted());
        if let Some(out) = &self.out
            && out.is_paused()
            && ready
        {
            out.resume();
        }
    }

    /// Produce up to `want` device frames into `out`, handling gapless swaps and crossfades.
    fn fill_block(&mut self, want: usize, out: &mut [f32]) -> MResult<usize> {
        let mut produced = 0;
        while produced < want {
            if self.state != PlaybackState::Playing {
                break;
            }
            if self.src.is_none() {
                break;
            }
            if self.next.is_none() && self.crossfade.is_none() {
                self.maybe_prepare_next()?;
                self.maybe_start_crossfade()?;
            }
            let need = want - produced;
            if self.crossfade.is_some() {
                let n = self.mix_crossfade(need, &mut out[produced * 2..])?;
                if n == 0 {
                    break;
                }
                produced += n;
                continue;
            }
            let read = match self.src.as_mut() {
                Some(source) => (
                    source.stream.is_some(),
                    source.read(need, &mut out[produced * 2..]),
                ),
                None => (false, Ok(0)),
            };
            let n = match read {
                (true, Err(err)) if is_stream_starvation(&err) => {
                    // M5-07: buffer exhausted / download stalled. Keep the source
                    // and its exact position; wait for more bytes (or app-layer
                    // re-fetch) instead of failing the track or skipping frames.
                    self.note_stream_stall();
                    return Ok(produced);
                }
                (_, Ok(n)) => n,
                (_, Err(err)) => return Err(err),
            };
            if n > 0 {
                self.clear_stream_stall();
            }
            produced += n;
            if n < need {
                if self.advance_to_prepared() {
                    continue;
                }
                break;
            }
        }
        Ok(produced)
    }

    /// Mix the tail of the current source with the head of the next one (FIX-04).
    ///
    /// Both sides are prefetched non-blockingly first (`try_prefetch`), so a
    /// starved incoming stream never consumes outgoing frames, never fails the
    /// player on recoverable starvation, and never advances `crossfade.done`
    /// until both reads succeed. A side that is `Eof` (only when `exhausted`)
    /// contributes silence instead of being mistaken for starvation.
    fn mix_crossfade(&mut self, want: usize, out: &mut [f32]) -> MResult<usize> {
        let Some(state) = self.crossfade else {
            return Ok(0);
        };
        let (done, total) = (state.done, state.total);
        let natural = state.natural;
        let remaining = total.saturating_sub(done);
        let mut a = std::mem::take(&mut self.block_a);
        let mut b = std::mem::take(&mut self.block_b);
        let limit = want
            .min(remaining)
            .min(a.len() / 2)
            .min(b.len() / 2)
            .min(BLOCK_FRAMES);
        if limit == 0 {
            self.block_a = a;
            self.block_b = b;
            return Ok(0);
        }

        let a_streaming = self
            .src
            .as_ref()
            .is_some_and(|source| source.stream.is_some());
        let b_streaming = self
            .next
            .as_ref()
            .is_some_and(|source| source.stream.is_some());

        let prefetch_side = |slot: &mut Option<Source>,
                             streaming: bool|
         -> MResult<PrefetchOutcome> {
            match slot.as_mut() {
                Some(source) => match source.try_prefetch(limit) {
                    Ok(outcome) => Ok(outcome),
                    Err(err)
                        if streaming
                            && (is_stream_starvation(&err) || is_stream_seek_retryable(&err)) =>
                    {
                        Ok(PrefetchOutcome::Waiting)
                    }
                    Err(err) => Err(err),
                },
                None => Ok(PrefetchOutcome::Eof),
            }
        };

        let outcome_a = prefetch_side(&mut self.src, a_streaming)?;
        let outcome_b = prefetch_side(&mut self.next, b_streaming)?;

        let available = |outcome: PrefetchOutcome, slot: &Option<Source>| match outcome {
            PrefetchOutcome::Ready { frames } => {
                frames.min(slot.as_ref().map_or(0, Source::buffered_frames))
            }
            PrefetchOutcome::Eof | PrefetchOutcome::Waiting => 0,
        };
        let a_eof =
            outcome_a == PrefetchOutcome::Eof && self.src.as_ref().is_none_or(Source::exhausted);
        let b_eof =
            outcome_b == PrefetchOutcome::Eof && self.next.as_ref().is_none_or(Source::exhausted);
        let avail_a = available(outcome_a, &self.src);
        let avail_b = available(outcome_b, &self.next);

        // Both sides hit true EOF with nothing left to mix: finish the crossfade
        // into `next` (or end) and let normal end-of-track handling run.
        if a_eof && b_eof {
            self.block_a = a;
            self.block_b = b;
            if self.next.is_some() {
                self.finish_crossfade()?;
            } else {
                self.crossfade = None;
            }
            return Ok(0);
        }

        let waiting = (!a_eof && (outcome_a == PrefetchOutcome::Waiting || avail_a == 0))
            || (!b_eof && (outcome_b == PrefetchOutcome::Waiting || avail_b == 0));
        if waiting {
            self.block_a = a;
            self.block_b = b;
            if (a_streaming && !a_eof && avail_a == 0) || (b_streaming && !b_eof && avail_b == 0) {
                self.note_stream_stall();
            }
            // Do not consume anything and do not advance the fade clock.
            return Ok(0);
        }

        let n = match (a_eof, b_eof) {
            (true, false) => avail_b.min(limit),
            (false, true) => avail_a.min(limit),
            (false, false) => avail_a.min(avail_b).min(limit),
            (true, true) => 0,
        };
        if n == 0 {
            self.block_a = a;
            self.block_b = b;
            return Ok(0);
        }

        a[..n * 2].fill(0.0);
        b[..n * 2].fill(0.0);
        // Both sides already have `n` frames buffered (non-blocking slice copy only):
        // neither read can fail or consume more than `n`.
        let read_a = if a_eof {
            n
        } else {
            self.src
                .as_mut()
                .map(|source| source.read_buffered(n, &mut a[..n * 2]))
                .unwrap_or(0)
        };
        let read_b = if b_eof {
            n
        } else {
            self.next
                .as_mut()
                .map(|source| source.read_buffered(n, &mut b[..n * 2]))
                .unwrap_or(0)
        };
        if read_a != n || read_b != n {
            self.block_a = a;
            self.block_b = b;
            return Ok(0);
        }

        let mut env_a = state.env_a;
        let mut env_b = state.env_b;
        let mut env_started = state.env_started;
        for frame in 0..n {
            let al = a[frame * 2];
            let ar = a[frame * 2 + 1];
            let bl = b[frame * 2];
            let br = b[frame * 2 + 1];
            let t = (done + frame) as f32 / total.max(1) as f32;
            let (l, r) = if natural {
                mix_natural_frame(
                    t,
                    (al, ar),
                    (bl, br),
                    &mut env_a,
                    &mut env_b,
                    &mut env_started,
                )
            } else {
                let (o, i) = crossfade_gains(t);
                (al * o + bl * i, ar * o + br * i)
            };
            out[frame * 2] = l;
            out[frame * 2 + 1] = r;
        }
        self.block_a = a;
        self.block_b = b;
        if let Some(crossfade) = self.crossfade.as_mut() {
            crossfade.done += n;
            crossfade.env_a = env_a;
            crossfade.env_b = env_b;
            crossfade.env_started = env_started;
        }
        self.clear_stream_stall();
        let finished = self
            .crossfade
            .as_ref()
            .map(|crossfade| crossfade.done >= crossfade.total)
            .unwrap_or(false);
        if finished {
            self.finish_crossfade()?;
        }
        Ok(n)
    }

    /// Swap in the crossfaded source once the ramp is complete.
    fn finish_crossfade(&mut self) -> MResult<()> {
        let total = self.crossfade.take().map(|c| c.total).unwrap_or(0);
        let Some(source) = self.next.take() else {
            return Ok(());
        };
        let Some(index) = self.next_index.take() else {
            self.next = Some(source);
            return Ok(());
        };
        self.queue.jump(index);
        self.src = Some(source);
        self.next_blocked = None;
        self.base_ms = frames_to_ms(total as u64, self.device_rate, self.speed);
        self.base_played = self.shared.played() + self.queued_frames() as u64;
        self.pending_eof = false;
        self.cancel_reference();
        self.chain.reset();
        self.refresh_gain();
        if let Some(track) = self.queue.current().cloned() {
            self.emit(PlayerEvent::Track(Some(track)));
        }
        self.emit_position();
        Ok(())
    }

    /// Swap in a pre-opened source without mixing (gapless).
    fn advance_to_prepared(&mut self) -> bool {
        let Some(source) = self.next.take() else {
            return false;
        };
        let Some(index) = self.next_index.take() else {
            self.next = Some(source);
            return false;
        };
        self.queue.jump(index);
        self.src = Some(source);
        self.next_blocked = None;
        self.pending_eof = false;
        self.cancel_reference();
        self.base_ms = 0.0;
        self.base_played = self.shared.played() + self.queued_frames() as u64;
        // New track: drop the previous track's reverb tail, limiter envelope,
        // linear-phase delay line and dynamic-EQ state (contracts.md:66).
        self.chain.reset();
        self.refresh_gain();
        if let Some(track) = self.queue.current().cloned() {
            self.emit(PlayerEvent::Track(Some(track)));
        }
        self.emit_position();
        true
    }

    /// Emit one StreamStalled event when a streaming source runs dry; repeated
    /// recoverable reads while still starved do not spam the UI.
    fn note_stream_stall(&mut self) {
        if !self.stream_stalled {
            self.shared.waiting_for_data.store(true, Ordering::Relaxed);
            self.stream_stalled = true;
            let position_ms = self.position_ms() as u64;
            let duration_ms = self.duration_ms();
            tracing::warn!(
                position_ms,
                duration_ms,
                "stream buffering stalled; waiting for data/re-fetch"
            );
            self.emit(PlayerEvent::StreamStalled {
                position_ms,
                duration_ms,
            });
        }
    }

    /// Clear the stall state once decoding produces audio again.
    fn clear_stream_stall(&mut self) {
        if self.stream_stalled {
            self.stream_stalled = false;
            self.shared.waiting_for_data.store(false, Ordering::Relaxed);
            tracing::info!(
                position_ms = self.position_ms() as u64,
                "stream playback recovered after stall"
            );
        }
    }

    /// Open the next decoder when the current track is close to its end.
    fn maybe_prepare_next(&mut self) -> MResult<()> {
        if self.next.is_some() {
            return Ok(());
        }
        // Stop-after-current must not pre-open (or crossfade into) the next
        // entry: the current track has to end on its own.
        if self.stop_after_current {
            return Ok(());
        }
        let Some((duration, reached_end)) = self
            .src
            .as_ref()
            .map(|source| (source.duration_ms(), source.eof))
        else {
            return Ok(());
        };
        if duration == 0 {
            // A container that cannot report a duration gives us no countdown.
            // The decoder reaching EOF is the only remaining signal: pre-open
            // the next file then, while the ring still holds audio, instead
            // of waiting for it to drain first.
            if reached_end {
                self.prepare_next()?;
            }
            return Ok(());
        }
        let overlap = transition_overlap_ms(&self.settings);
        let lead = if overlap > 0 {
            u64::from(overlap)
        } else if self.settings.gapless {
            GAPLESS_LEAD_MS
        } else {
            return Ok(());
        };
        let position = self.decode_position_ms();
        if position + lead as f64 >= duration as f64 {
            self.prepare_next()?;
        }
        Ok(())
    }

    /// Open the next queue entry into `next` (used by gapless and crossfade).
    fn prepare_next(&mut self) -> MResult<()> {
        // The app owns the full online list. Looping the decoder's single
        // entry in repeat-all would suppress EOF and keep replaying one song.
        if self.remote_attempt.is_some() && self.queue.repeat() != mm_core::RepeatMode::One {
            return Ok(());
        }
        if self.next.is_some() || self.stop_after_current {
            return Ok(());
        }
        let Some(index) = self.queue.next_index() else {
            return Ok(());
        };
        if self.next_blocked == Some(index) {
            return Ok(());
        }
        let Some(track) = self.queue.tracks().get(index).cloned() else {
            return Ok(());
        };
        match self.open_source(&track) {
            Ok(source) => {
                self.next = Some(source);
                self.next_index = Some(index);
            }
            Err(err) => {
                self.next_blocked = Some(index);
                self.emit(PlayerEvent::Warning(format!(
                    "无法预加载“{}”：{err}",
                    track.display_name()
                )));
            }
        }
        Ok(())
    }

    /// Begin the crossfade / natural transition once the current track is
    /// `transition_overlap_ms` from its end.
    fn maybe_start_crossfade(&mut self) -> MResult<()> {
        let fade_ms = transition_overlap_ms(&self.settings);
        if fade_ms == 0
            || self.crossfade.is_some()
            || self.next.is_none()
            || self.stop_after_current
        {
            return Ok(());
        }
        let Some(source) = self.src.as_ref() else {
            return Ok(());
        };
        let duration = source.duration_ms();
        if duration == 0 {
            return Ok(());
        }
        let remaining_ms = duration as f64 - self.decode_position_ms();
        if remaining_ms > f64::from(fade_ms) {
            return Ok(());
        }
        // Fade exactly over the audio that is left, so the ramp reaches 1.0 on the last frame of
        // the outgoing track instead of overrunning into the incoming one. Track milliseconds map
        // to device frames through both the sample rate and the playback speed.
        let frames_per_ms =
            f64::from(self.device_rate) / (1_000.0 * f64::from(self.speed.max(MIN_SPEED)));
        let total = (remaining_ms.max(0.0) * frames_per_ms).round() as usize;
        // Fade over exactly the remaining audio. (The old upper clamp to
        // RING_FRAMES cut every fade longer than ~2 s at 48 kHz short and made
        // finish_crossfade drop the rest of the outgoing track, although the
        // settings screen allows up to 12 s.)
        self.crossfade = Some(Crossfade {
            done: 0,
            total: total.max(2),
            natural: self.settings.natural_transition,
            env_a: 0.0,
            env_b: 0.0,
            env_started: false,
        });
        Ok(())
    }

    /// Detect the end of the queue and publish `Eof` once the ring has drained.
    fn check_end(&mut self) -> MResult<()> {
        if self.pending_eof {
            if self.queued_frames() == 0 {
                self.finish_queue();
            }
            return Ok(());
        }
        let exhausted = self
            .src
            .as_ref()
            .map(|source| source.exhausted())
            .unwrap_or(false);
        if !exhausted || self.crossfade.is_some() {
            return Ok(());
        }
        if self.stop_after_current {
            // One-shot "stop after current track": no advance, no loop and no
            // skipping to a following entry. Let the ring drain, then end.
            if self.queued_frames() == 0 {
                self.finish_queue();
            } else {
                self.pending_eof = true;
            }
            return Ok(());
        }
        if self.advance_to_prepared() {
            return Ok(());
        }
        if self.next.is_none() {
            self.prepare_next()?;
            if self.advance_to_prepared() {
                return Ok(());
            }
            // The following entry exists but could not be opened: keep walking the queue so one
            // broken file does not end the session.
            if self.next.is_none() && self.try_start_following()? {
                return Ok(());
            }
        }
        if self.queued_frames() == 0 {
            self.finish_queue();
        } else {
            self.pending_eof = true;
        }
        Ok(())
    }

    /// Start the next entry that actually opens, skipping unreadable files.
    ///
    /// The loop is bounded by the queue length and bails out immediately when the next index is
    /// the current one (`RepeatMode::One`), so a queue full of broken files terminates instead of
    /// spinning.
    fn try_start_following(&mut self) -> MResult<bool> {
        let limit = self.queue.len().max(1);
        for _ in 0..limit {
            let Some(index) = self.queue.next_index() else {
                return Ok(false);
            };
            if self.queue.current_index() == Some(index) {
                return Ok(false);
            }
            self.start_index(index)?;
            if self.state == PlaybackState::Playing {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// No more audio in the queue: park at the end and tell the UI.
    fn finish_queue(&mut self) {
        self.pending_eof = false;
        self.stop_after_current = false;
        let duration = self.duration_ms();
        self.base_ms = duration as f64;
        self.base_played = self.shared.played() + self.queued_frames() as u64;
        self.state = PlaybackState::Stopped;
        let _ = self.shared.close_gate();
        if let Some(out) = &self.out {
            out.pause();
        }
        self.emit(PlayerEvent::State(PlaybackState::Stopped));
        self.emit(PlayerEvent::Position {
            position_ms: duration,
            duration_ms: duration,
        });
        self.emit(PlayerEvent::Eof);
    }

    /// Start whatever the queue marks as current.
    fn start_current(&mut self) -> MResult<()> {
        if self.queue.is_empty() {
            return Ok(());
        }
        let index = self.queue.current_index().unwrap_or(0);
        self.start_index(index)
    }

    /// Start the queue entry at `index`.
    fn start_index(&mut self, index: usize) -> MResult<()> {
        let Some(track) = self.queue.tracks().get(index).cloned() else {
            return Ok(());
        };
        self.queue.jump(index);
        self.start_track(&track)
    }

    /// Load `track` into the decoder, flush the ring and start playing.
    fn start_track(&mut self, track: &Track) -> MResult<()> {
        self.start_track_at(track, None)
    }

    fn start_track_at(&mut self, track: &Track, initial_seek_ms: Option<u64>) -> MResult<()> {
        let source = self.open_source(track);
        self.start_source_at(track, source, initial_seek_ms)
    }

    /// Install an already opened source (local file or growing stream) and start playing it.
    ///
    /// A source that failed to open is reported as [`PlayerEvent::Error`] and leaves the player
    /// stopped; it never panics and never leaves the thread waiting.
    fn start_source_at(
        &mut self,
        track: &Track,
        source: MResult<Source>,
        initial_seek_ms: Option<u64>,
    ) -> MResult<()> {
        let mut deferred_seek_ms = None;
        let mut initial_position_ms = 0u64;
        let source = match source {
            Ok(mut source) => {
                if let Some(ms) = initial_seek_ms.filter(|ms| *ms > 0) {
                    let target = if source.duration_ms() > 0 {
                        ms.min(source.duration_ms())
                    } else {
                        ms
                    };
                    if source.stream.as_ref().is_some_and(|p| !p.is_done()) {
                        source.start_stream_seek(target);
                        deferred_seek_ms = Some(target);
                    } else {
                        source.seek(target)?;
                        initial_position_ms = target;
                    }
                }
                source
            }
            Err(err) => {
                // Unload the old source too: leaving it installed would let a
                // later Play resume the previous song while the queue and UI
                // point at the one that just failed.
                self.state = PlaybackState::Stopped;
                let _ = self.shared.close_gate();
                self.request_flush();
                if let Some(out) = &self.out {
                    out.pause();
                }
                self.src = None;
                self.next = None;
                self.next_index = None;
                self.next_blocked = None;
                self.crossfade = None;
                self.pending_eof = false;
                self.base_ms = 0.0;
                self.base_played = self.shared.played();
                self.reference_job = None;
                self.shared.waiting_for_data.store(false, Ordering::Relaxed);
                self.chain.reset();
                self.refresh_gain();
                self.emit(PlayerEvent::Error(format!(
                    "无法播放“{}”：{err}",
                    track.display_name()
                )));
                self.emit(PlayerEvent::State(PlaybackState::Stopped));
                return Ok(());
            }
        };
        tracing::debug!(
            track = %track.display_name(),
            path = %source.path().display(),
            sample_rate = source.decoder.sample_rate(),
            duration_ms = source.duration_ms(),
            "starting source"
        );
        self.src = Some(source);
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.stream_stalled = false;
        self.cancel_reference();
        self.request_flush();
        self.chain.reset();
        self.refresh_gain();
        self.base_ms = initial_position_ms as f64;
        self.base_played = self.shared.played();
        self.state = PlaybackState::Playing;
        // A new track starts from silence and fades in (never a hard step from the previous one).
        self.shared.open_gate(true);
        self.emit(PlayerEvent::Track(Some(track.clone())));
        if let Some(target_ms) = deferred_seek_ms {
            self.emit(PlayerEvent::StreamSeeking { target_ms });
        } else {
            self.emit(PlayerEvent::Position {
                position_ms: initial_position_ms,
                duration_ms: self.duration_ms(),
            });
        }
        self.emit(PlayerEvent::State(PlaybackState::Playing));
        Ok(())
    }

    fn stream_seek_active(&self) -> bool {
        self.src.as_ref().is_some_and(Source::is_seeking)
    }

    /// Drive one incremental stream-seek slice from the player thread.
    fn pump_stream_seek(&mut self) -> MResult<bool> {
        if !self.stream_seek_active() {
            return Ok(true);
        }
        let target_ms = self
            .src
            .as_ref()
            .map(Source::seek_target_ms)
            .unwrap_or_default();
        let result = self
            .src
            .as_mut()
            .map(Source::pump_stream_seek)
            .unwrap_or(Ok(true));
        match result {
            Ok(true) => {
                self.stream_stalled = false;
                self.base_ms = target_ms as f64;
                self.base_played = self.shared.played();
                self.pending_eof = false;
                self.request_flush();
                self.chain.reset();
                if self.state == PlaybackState::Playing {
                    self.shared.open_gate(true);
                }
                self.shared.waiting_for_data.store(false, Ordering::Relaxed);
                self.emit_position();
                Ok(true)
            }
            Ok(false) => {
                self.note_stream_stall();
                Ok(false)
            }
            Err(err) if is_stream_seek_retryable(&err) || is_stream_starvation(&err) => {
                self.note_stream_stall();
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    /// Drain chain notifications and translate them into player events (FIX-08/09).
    fn drain_chain_notifications(&mut self) {
        let notifications = self.chain.drain_notifications();
        for note in notifications {
            match note {
                AudioChainNotification::ExternalDspLoaded {
                    path,
                    request_id,
                    name,
                    version,
                    replaces_main_chain,
                } => self.emit(PlayerEvent::ExternalDspLoaded {
                    path,
                    request_id,
                    name,
                    version,
                    replaces_main_chain,
                }),
                AudioChainNotification::ExternalDspFailed {
                    path,
                    request_id,
                    reason,
                } => self.emit(PlayerEvent::ExternalDspFailed {
                    path,
                    request_id,
                    reason,
                }),
                AudioChainNotification::SpatialFailed { reason } => {
                    self.emit(PlayerEvent::SpatialFailed { reason });
                }
            }
        }
    }

    /// Reopen the current queue entry at `position_ms` (device change, source switch).
    fn reopen_current(&mut self, position_ms: f64, resume: bool) -> MResult<()> {
        let Some(track) = self.queue.current().cloned() else {
            return Ok(());
        };
        let mut source = self.open_source(&track)?;
        let mut deferred_seek = false;
        if position_ms > 1.0 {
            if source.stream.as_ref().is_some_and(|p| !p.is_done()) {
                source.start_stream_seek(position_ms as u64);
                deferred_seek = true;
            } else {
                source.seek(position_ms as u64)?;
            }
        }
        self.src = Some(source);
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.stream_stalled = false;
        self.cancel_reference();
        self.request_flush();
        // Device change / source switch: the filter state belongs to the old
        // stream, not to the audio we are about to produce (contracts.md:66).
        self.chain.reset();
        self.refresh_gain();
        self.base_ms = if deferred_seek { 0.0 } else { position_ms };
        self.base_played = self.shared.played();
        self.state = if resume {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        };
        if resume {
            // A re-opened/resumed stream fades in from silence instead of clicking on.
            self.shared.open_gate(true);
        } else {
            let _ = self.shared.close_gate();
            if let Some(out) = &self.out {
                out.pause();
            }
        }
        self.emit(PlayerEvent::Track(Some(track)));
        self.emit(PlayerEvent::State(self.state));
        Ok(())
    }

    /// Re-apply `volume × 10^((normalization + track ReplayGain) / 20)`.
    ///
    /// The callback reads the gain atomically on every frame, so changing it
    /// here takes effect immediately without touching the stream.
    fn refresh_gain(&mut self) {
        let track_db = self
            .src
            .as_ref()
            .map(|source| source.replay_gain_db)
            .unwrap_or(0.0);
        self.shared
            .set_gain(gain_for_with(&self.settings, track_db));
    }

    /// Start a fade-out toward silence and wait (bounded) for the realtime callback to confirm.
    ///
    /// Only a running stream is waited for: a paused stream cannot run its callback, so the fade
    /// target is simply closed and the caller pauses/flushes as usual. The wait happens on the
    /// player thread (never on the UI thread) and is bounded by [`FADE_TIMEOUT`] so a dead device
    /// cannot stall playback.
    fn close_gate_and_wait(&mut self) {
        let running = self.out.as_ref().is_some_and(|out| !out.is_paused());
        let epoch = self.shared.close_gate();
        if !running {
            return;
        }
        let deadline = Instant::now() + FADE_TIMEOUT;
        while !self.shared.gate_closed(epoch) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Ask the callback to drop everything queued before the next frame.
    ///
    /// Keep a paused device asleep. The first pump after resuming wakes it
    /// and waits asynchronously for the callback to discard the old samples.
    fn request_flush(&mut self) {
        self.last_underruns = self.shared.underruns.load(Ordering::Relaxed);
        self.extra_buffer_until = None;
        self.flush_started = None;
        if self.producer.is_none() {
            return;
        }
        if self.flush_settled() && self.queued_frames() == 0 {
            return;
        }
        self.shared.flush_seq.fetch_add(1, Ordering::Release);
    }

    /// True when the callback has applied every flush we asked for.
    fn flush_settled(&self) -> bool {
        self.shared.flush_seq.load(Ordering::Relaxed)
            <= self.shared.flush_ack.load(Ordering::Acquire)
    }

    /// Frames waiting in the ring.
    ///
    /// `Producer::slots` counts free *samples* (the ring is created with `RING_FRAMES * 2` slots,
    /// two per stereo frame), so the queued frame count halves the free sample count.
    fn queued_frames(&self) -> usize {
        match self.producer.as_ref() {
            Some(producer) => RING_FRAMES.saturating_sub(producer.slots() / 2),
            None => 0,
        }
    }

    /// Raise the software target in place after a missed deadline. When the
    /// window expires the surplus drains naturally, with no flush or seek.
    fn target_frames(&mut self, now: Instant) -> usize {
        let underruns = self.shared.underruns.load(Ordering::Relaxed);
        let xrun = self.out.as_ref().is_some_and(OutputStream::take_xrun);
        if xrun || underruns != self.last_underruns {
            if self.extra_buffer_until.is_none_or(|until| now >= until) {
                tracing::debug!(
                    xrun,
                    underruns,
                    "audio underrun, buffering ahead on the current output"
                );
            }
            self.last_underruns = underruns;
            self.extra_buffer_until = Some(now + RECOVERY_WINDOW);
        }
        let target_ms = if self.extra_buffer_until.is_some_and(|until| now < until) {
            RECOVERY_TARGET_MS
        } else {
            TARGET_MS
        };
        buffer_goal(self.device_rate, target_ms, self.device_buffer_frames()).max(MIN_TARGET_FRAMES)
    }

    /// Audible position in milliseconds (0 when nothing is loaded).
    fn position_ms(&self) -> f64 {
        // While an incremental stream seek is running, hold the clock at `base_ms`
        // instead of letting `played` advance it past audio that has not been
        // produced yet; on completion `base_ms` jumps once to the target (FIX-02).
        if self.stream_seek_active() {
            return self.base_ms;
        }
        if self.src.is_none() {
            return self.base_ms;
        }
        let played = self.shared.played();
        let delta = played.saturating_sub(self.base_played);
        let elapsed = frames_to_ms(delta, self.device_rate, self.speed);
        let position = self.base_ms + elapsed;
        let duration = self.duration_ms() as f64;
        if duration > 0.0 {
            position.min(duration)
        } else {
            position
        }
    }

    /// How far the decoder has advanced, including everything queued for the device.
    fn decode_position_ms(&self) -> f64 {
        let buffered = self.queued_frames() as u64
            + self
                .src
                .as_ref()
                .map(|source| source.buffered_frames() as u64)
                .unwrap_or(0);
        self.position_ms() + frames_to_ms(buffered, self.device_rate, self.speed)
    }

    /// Duration of the current source.
    fn duration_ms(&self) -> u64 {
        self.src
            .as_ref()
            .map(|source| source.duration_ms())
            .or_else(|| self.queue.current().map(|track| track.duration_ms))
            .unwrap_or(0)
    }

    /// Publish the position.
    fn emit_position(&self) {
        let duration = self.duration_ms();
        let position = self.position_ms().min(duration as f64).max(0.0) as u64;
        self.emit(PlayerEvent::Position {
            position_ms: position,
            duration_ms: duration,
        });
    }

    /// Publish a spectrum frame from the chain meters.
    fn emit_spectrum(&mut self) {
        let meters = self.chain.meters();
        let mut input = meters.pre;
        let mut output = meters.post;
        input.resize(SPECTRUM_BINS, 0.0);
        output.resize(SPECTRUM_BINS, 0.0);
        self.emit(PlayerEvent::Spectrum(SpectrumFrame {
            input,
            output,
            sample_rate: self.device_rate,
        }));
    }

    /// Open (or reopen) the audio output. Returns whether a stream is running.
    fn attach_output(&mut self, name: Option<String>) -> bool {
        self.pending_device = name.clone();
        let config = OutputConfig {
            device: name,
            sample_rate: self.settings.sample_rate,
            buffer_ms: self.settings.buffer_ms,
            exclusive: self.settings.exclusive,
        };
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(RING_FRAMES * 2);
        let fill = build_callback(consumer, Arc::clone(&self.shared));
        let events = self.events.clone();
        let lost = Arc::clone(&self.shared);
        let on_error = move |message: String| {
            lost.stream_lost.store(true, Ordering::Relaxed);
            let _ = events.send(PlayerEvent::Error(message));
        };
        match device::open_output_stream(&config, fill, on_error) {
            Ok(outcome) => {
                let rate = outcome.stream.sample_rate();
                for warning in &outcome.warnings {
                    self.emit(PlayerEvent::Warning(warning.clone()));
                }
                if let Some(message) = &outcome.fallback_error {
                    self.emit(PlayerEvent::Error(message.clone()));
                }
                self.device = Some(outcome.stream.device_name().to_string());
                self.device_rate = rate.max(8_000);
                self.shared.set_sample_rate(self.device_rate);
                // Control-thread rate preparation (reload external DSP / spatial IR
                // for the negotiated rate before `process` runs at that rate).
                let _ = self.chain.prepare_sample_rate(self.device_rate);
                self.drain_chain_notifications();
                self.shared.reset_gate_ack();
                self.shared.flush_ack.store(
                    self.shared.flush_seq.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                let mode = if outcome.stream.is_exclusive() {
                    "独占"
                } else {
                    "共享"
                };
                let device_label =
                    format!("{} · {mode}", self.device.as_deref().unwrap_or("默认设备"));
                self.out = Some(outcome.stream);
                self.producer = Some(producer);
                // The status bar shows the negotiated mode ("设备 · 独占/共享");
                // a failed exclusive attempt has already arrived as a warning and
                // reports "共享" here, so a silent fallback cannot mislead.
                self.emit(PlayerEvent::Device(Some(device_label)));
                true
            }
            Err(err) => {
                self.out = None;
                self.producer = None;
                self.device = None;
                self.emit(PlayerEvent::Error(err.to_string()));
                self.emit(PlayerEvent::Device(None));
                false
            }
        }
    }

    /// Close the stream (and with it the ring buffer).
    fn close_output(&mut self) {
        self.producer = None;
        if let Some(out) = self.out.take() {
            out.pause();
        }
    }

    /// Re-open the system default device after the stream broke at runtime.
    ///
    /// CPAL reports a lost device (unplugged USB DAC, exclusive-mode grab, driver reset) through
    /// the error callback; the player thread then falls back to the default device once and
    /// resumes the current track where the user heard it.
    fn recover_stream(&mut self) -> MResult<()> {
        let position = self.position_ms();
        let resume = self.state == PlaybackState::Playing;
        let had_source = self.src.is_some();
        self.emit(PlayerEvent::Warning(
            "音频流中断，正在切换到默认输出设备".to_string(),
        ));
        self.close_output();
        self.settings.device = None;
        if !self.attach_output(None) {
            self.state = PlaybackState::Stopped;
            self.emit(PlayerEvent::State(PlaybackState::Stopped));
            return Ok(());
        }
        if had_source {
            self.reopen_current(position, resume)?;
        }
        Ok(())
    }

    /// Switch the output device, keeping the audible position and play state.
    fn set_device(&mut self, name: Option<String>) -> MResult<()> {
        let position = self.position_ms();
        let previous = self.device.clone();
        let was_stopped = self.state == PlaybackState::Stopped;
        self.close_output();
        self.settings.device = name.clone();
        let opened = self.attach_output(name);
        if !opened {
            // Even when the name did not change (device unplugged, exclusive
            // mode grabbed) try the previous device; otherwise the player
            // stayed "Playing" with no output producer at all.
            self.emit(PlayerEvent::Warning("正在恢复上一个输出设备".to_string()));
            self.settings.device = previous.clone();
            let _ = self.attach_output(previous);
        }
        if self.producer.is_none() {
            if !was_stopped {
                self.stop();
            }
            return Ok(());
        }
        if !was_stopped {
            let resume = self.state == PlaybackState::Playing;
            if let Err(err) = self.reopen_current(position, resume) {
                // Do not leave a source built for the old stream attached.
                self.fail(&err);
            }
        }
        Ok(())
    }

    /// Apply the audio output settings changed in the Settings screen.
    ///
    /// The stream-shaping fields (sample rate, buffer, exclusive mode, device)
    /// only take effect by reopening the CPAL stream, so that case mirrors
    /// [`Self::set_device`]: keep the audible position and play state. The
    /// queue-level fields (crossfade length, gapless) need no reopen: an
    /// in-flight fade sized for the old length is dropped and the gapless
    /// preload is re-evaluated on the next tick.
    ///
    /// Volume and normalization are deliberately not copied from `settings`:
    /// they travel as their own commands (SetVolume / SetNormalization), and a
    /// stale app snapshot must not undo a knob turn.
    fn set_audio_settings(&mut self, settings: AudioSettings) -> MResult<()> {
        let previous = self.settings.clone();
        let stream_changed = audio_stream_changed(&previous, &settings);
        self.settings.sample_rate = settings.sample_rate;
        self.settings.buffer_ms = settings.buffer_ms;
        self.settings.exclusive = settings.exclusive;
        self.settings.device = settings.device;
        self.settings.crossfade_ms = settings.crossfade_ms;
        self.settings.gapless = settings.gapless;
        self.settings.natural_transition = settings.natural_transition;
        self.settings.natural_transition_ms = settings.natural_transition_ms;
        self.settings.start_fade_ms = settings.start_fade_ms;
        self.settings.pause_fade_ms = settings.pause_fade_ms;
        self.settings.auto_next_on_stream_error = settings.auto_next_on_stream_error;
        self.shared.set_pause_fade_ms(self.settings.pause_fade_ms);
        self.shared.set_start_fade_ms(self.settings.start_fade_ms);
        self.settings.dither_output = settings.dither_output;
        self.chain.set_dither_output(self.settings.dither_output);
        if stream_changed {
            let position = self.position_ms();
            let previous_device = self.device.clone();
            let was_stopped = self.state == PlaybackState::Stopped;
            let name = self.settings.device.clone();
            self.close_output();
            let opened = self.attach_output(name);
            if !opened {
                self.emit(PlayerEvent::Warning("正在恢复上一个输出设备".to_string()));
                self.settings.device = previous_device.clone();
                let _ = self.attach_output(previous_device);
            }
            if self.producer.is_none() {
                // No output after both attempts: stop instead of reporting
                // Playing over silence.
                if !was_stopped {
                    self.stop();
                }
            } else if !was_stopped {
                let resume = self.state == PlaybackState::Playing;
                if let Err(err) = self.reopen_current(position, resume) {
                    self.fail(&err);
                }
            }
        }
        if previous.crossfade_ms != self.settings.crossfade_ms
            || previous.gapless != self.settings.gapless
            || previous.natural_transition != self.settings.natural_transition
            || previous.natural_transition_ms != self.settings.natural_transition_ms
        {
            self.drop_prepared();
        }
        Ok(())
    }

    /// Play a different file for the current queue entry, keeping the position.
    fn switch_source(&mut self, path: PathBuf) -> MResult<()> {
        let Some(mut track) = self.queue.current().cloned() else {
            self.emit(PlayerEvent::Warning("当前没有正在播放的曲目".to_string()));
            return Ok(());
        };
        let position = self.position_ms();
        track.path = Some(path.clone());
        let mut source = match Source::new(&track, self.device_rate, self.speed) {
            Ok(source) => source,
            Err(err) => {
                self.emit(PlayerEvent::Error(format!(
                    "无法打开“{}”：{err}",
                    path.display()
                )));
                return Ok(());
            }
        };
        if position > 1.0 {
            source.seek(position as u64)?;
        }
        self.src = Some(source);
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.request_flush();
        self.chain.reset();
        self.refresh_gain();
        self.base_ms = position;
        self.base_played = self.shared.played();
        if self.state == PlaybackState::Playing {
            // The replacement audio fades in so swapping files mid-playback does not click.
            self.shared.open_gate(true);
        }
        self.emit(PlayerEvent::Track(Some(track)));
        self.emit(PlayerEvent::Position {
            position_ms: position as u64,
            duration_ms: self.duration_ms(),
        });
        Ok(())
    }

    /// Handle one command. Returns `true` when the thread must shut down.
    fn handle(&mut self, control: Control) -> bool {
        let result = match control {
            Control::Command(command) => {
                if matches!(
                    command,
                    PlayerCommand::Load(_)
                        | PlayerCommand::LoadWithSeek { .. }
                        | PlayerCommand::PlayQueue { .. }
                        | PlayerCommand::PlayQueueWithSeek { .. }
                        | PlayerCommand::Stop
                        | PlayerCommand::ClearQueue
                ) {
                    self.remote_attempt = None;
                }
                self.dispatch(command)
            }
            Control::LoadRemote {
                attempt,
                track,
                progress,
                initial_seek_ms,
            } => {
                self.remote_attempt = Some(attempt);
                if let Some(progress) = progress {
                    self.load_stream(track, progress, initial_seek_ms)
                } else {
                    self.dispatch(PlayerCommand::LoadWithSeek {
                        track,
                        position_ms: initial_seek_ms.unwrap_or(0),
                    })
                }
            }
            Control::LoadStream {
                track,
                progress,
                initial_seek_ms,
            } => {
                self.remote_attempt = None;
                self.load_stream(track, progress, initial_seek_ms)
            }
            Control::UpdateTrackPath { from, to } => {
                self.update_track_path(from, to);
                Ok(())
            }
        };
        self.drain_chain_notifications();
        if let Err(err) = result {
            self.fail(&err);
        }
        self.shutdown_requested
    }

    /// Queue a single growing file and start decoding it (`[`Control::LoadStream`]`).
    ///
    /// Same prepare flow as [`PlayerCommand::Load`], only the decoder differs and
    /// `initial_seek_ms` seeks via the non-blocking seek state machine (FIX-02/05).
    fn load_stream(
        &mut self,
        track: Track,
        progress: Arc<StreamProgress>,
        initial_seek_ms: Option<u64>,
    ) -> MResult<()> {
        self.queue.replace(vec![track.clone()]);
        self.queue.jump(0);
        self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
        let source = Source::new_stream(&track, self.device_rate, self.speed, progress);
        self.start_source_at(&track, source, initial_seek_ms)
    }

    /// Promote a streaming queue entry from its `.part` path to the final cache
    /// name once the download has been renamed.
    ///
    /// Streaming tracks are queued under the growing `.part` path. When the
    /// download finishes, that file is renamed, so a loop (repeat one/all) or
    /// gapless/crossfade preload that reopens the same entry would otherwise
    /// fail with NotFound. Playback keeps using the already-open decoder; only
    /// the queued names and the source's diagnostics path change.
    fn update_track_path(&mut self, from: PathBuf, to: PathBuf) {
        if !self.queue.update_path(&from, &to) {
            return;
        }
        if let Some(source) = self.src.as_mut()
            && source.path == from
        {
            source.path = to.clone();
        }
        if let Some(source) = self.next.as_mut()
            && source.path == from
        {
            source.path = to.clone();
        }
        // A preload attempted between the rename and this update was blocked on
        // the dead `.part` name; let it retry against the final path.
        if let Some(blocked) = self.next_blocked {
            let blocked_path = self
                .queue
                .tracks()
                .get(blocked)
                .and_then(|track| track.path.as_deref());
            if blocked_path == Some(to.as_path()) {
                self.next_blocked = None;
            }
        }
        self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
    }

    /// Open `track`, reusing the active stream progress when it is the growing
    /// file that is already playing.
    ///
    /// A streaming queue entry can still carry its `.part` path (or a just
    /// promoted final path) when gapless/crossfade or a loop preloads it again.
    /// Opening through [`StreamProgress`] keeps `GrowableFile`'s fallback to
    /// the announced final path working, so a rename between the preload and
    /// the `Done` event cannot fail with NotFound.
    fn open_source(&self, track: &Track) -> MResult<Source> {
        let streaming = self.src.as_ref().and_then(|source| {
            let progress = source.stream.as_ref()?;
            let path = track.path.as_deref()?;
            let same_track =
                source.path() == path || progress.final_path().as_deref() == Some(path);
            same_track.then(|| Arc::clone(progress))
        });
        match streaming {
            Some(progress) => Source::new_stream(track, self.device_rate, self.speed, progress),
            None => Source::new(track, self.device_rate, self.speed),
        }
    }

    /// Dispatch one command.
    fn dispatch(&mut self, command: PlayerCommand) -> MResult<()> {
        match command {
            PlayerCommand::Load(track) => {
                self.queue.replace(vec![track.clone()]);
                self.queue.jump(0);
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
                self.start_track(&track)?;
            }
            PlayerCommand::LoadWithSeek { track, position_ms } => {
                self.queue.replace(vec![track.clone()]);
                self.queue.jump(0);
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
                self.start_track_at(&track, Some(position_ms))?;
            }
            PlayerCommand::PlayQueue { tracks, start } => {
                let empty = tracks.is_empty();
                self.queue.replace(tracks);
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
                if empty {
                    self.stop();
                    return Ok(());
                }
                let index = start.min(self.queue.len().saturating_sub(1));
                self.start_index(index)?;
            }
            PlayerCommand::PlayQueueWithSeek {
                tracks,
                start,
                position_ms,
            } => {
                let empty = tracks.is_empty();
                self.queue.replace(tracks);
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
                if empty {
                    self.stop();
                    return Ok(());
                }
                let index = start.min(self.queue.len().saturating_sub(1));
                self.queue.jump(index);
                if let Some(track) = self.queue.current().cloned() {
                    self.start_track_at(&track, Some(position_ms))?;
                }
            }
            PlayerCommand::Enqueue(tracks) => {
                self.queue.extend(tracks);
                self.drop_prepared();
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
            }
            PlayerCommand::InsertAt { index, tracks } => {
                self.queue.insert_at(index, tracks);
                self.drop_prepared();
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
            }
            PlayerCommand::InsertNext(tracks) => {
                self.queue.insert_next(tracks);
                self.drop_prepared();
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
            }
            PlayerCommand::RemoveAt(index) => self.remove_at(index)?,
            PlayerCommand::Move { from, to } => {
                if self.queue.move_entry(from, to) {
                    self.drop_prepared();
                    self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
                }
            }
            PlayerCommand::ClearQueue => {
                self.queue.clear();
                self.emit(PlayerEvent::Queue(Vec::new()));
                self.emit(PlayerEvent::Track(None));
                self.stop();
            }
            PlayerCommand::JumpTo(index) => {
                if index < self.queue.len() {
                    self.start_index(index)?;
                }
            }
            PlayerCommand::Play => self.play()?,
            PlayerCommand::Pause => self.pause(),
            PlayerCommand::Toggle => {
                if self.state == PlaybackState::Playing {
                    self.pause();
                } else {
                    self.play()?;
                }
            }
            PlayerCommand::Stop => self.stop(),
            PlayerCommand::Seek(target) => {
                let ms = target.as_millis().min(u128::from(u64::MAX)) as u64;
                self.seek_ms(ms)?;
            }
            PlayerCommand::SeekBy(delta) => {
                let current = self.position_ms() as i64;
                let target = (current + delta).max(0) as u64;
                self.seek_ms(target)?;
            }
            PlayerCommand::Next => self.next_track()?,
            PlayerCommand::Prev => self.prev_track()?,
            PlayerCommand::SetVolume(volume) => {
                self.settings.volume = if volume.is_finite() {
                    volume.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                self.refresh_gain();
                self.emit(PlayerEvent::Volume(self.settings.volume));
            }
            PlayerCommand::SetMuted(muted) => {
                self.shared.muted.store(muted, Ordering::Relaxed);
                self.emit(PlayerEvent::Muted(muted));
            }
            PlayerCommand::SetSpeed(speed) => self.set_speed(speed)?,
            PlayerCommand::SetRepeat(repeat) => {
                self.queue.set_repeat(repeat);
                self.drop_prepared();
                self.emit(PlayerEvent::Mode {
                    repeat: self.queue.repeat(),
                    shuffle: self.queue.shuffle(),
                });
            }
            PlayerCommand::SetShuffle(shuffle) => {
                self.queue.set_shuffle(shuffle);
                self.drop_prepared();
                self.emit(PlayerEvent::Mode {
                    repeat: self.queue.repeat(),
                    shuffle: self.queue.shuffle(),
                });
                self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
            }
            PlayerCommand::SetStopAfterCurrent(enabled) => {
                self.stop_after_current = enabled;
                if enabled {
                    // Cancel a preloaded next entry or an in-flight crossfade
                    // so the current track ends cleanly without blending into
                    // the next one.
                    self.drop_prepared();
                }
            }
            PlayerCommand::SetStopAfterQueue(enabled) => {
                self.queue.set_stop_after_queue(enabled);
                if enabled {
                    // Do not crossfade or pre-open into a wrap-around track that
                    // would play past the end of this queue pass.
                    self.drop_prepared();
                }
            }
            PlayerCommand::SetNormalization(gain_db) => {
                self.settings.normalization_gain = gain_db.filter(|db| db.is_finite());
                // Live: the callback picks the new gain up on its next frame.
                // No stream rebuild, no position jump.
                self.refresh_gain();
            }
            PlayerCommand::ApplyEq(eq) => {
                self.eq = *eq;
                self.chain.set_settings(&self.eq);
                let eq = self.eq.clone();
                self.emit(PlayerEvent::Eq(Box::new(eq)));
            }
            PlayerCommand::SetEqEnabled(enabled) => {
                self.eq.enabled = enabled;
                self.chain.set_settings(&self.eq);
                let eq = self.eq.clone();
                self.emit(PlayerEvent::Eq(Box::new(eq)));
            }
            PlayerCommand::CaptureReference => self.capture_reference(),
            PlayerCommand::MatchReference => self.match_reference(),
            PlayerCommand::ClearReference => self.clear_reference(),
            PlayerCommand::SetDevice(name) => self.set_device(name)?,
            PlayerCommand::SetAudioSettings(settings) => self.set_audio_settings(*settings)?,
            PlayerCommand::ApplySpatial { settings, ir_path } => {
                let result = self
                    .chain
                    .apply_spatial(settings.as_ref(), ir_path.as_deref());
                if let Err(err) = result {
                    tracing::warn!(%err, "spatial effect load failed; stage unchanged/disabled");
                    self.emit(PlayerEvent::Warning(format!("空间音效加载失败：{err}")));
                }
            }
            PlayerCommand::SetExternalDsp { path, request_id } => {
                let result = self.chain.apply_external_dsp(path.as_deref(), request_id);
                self.drain_chain_notifications();
                if let Err(err) = result {
                    tracing::warn!(%err, "external DSP provider load failed; staying on built-in chain");
                    self.emit(PlayerEvent::Warning(format!(
                        "外部 DSP 引擎加载失败：{err}"
                    )));
                }
            }
            PlayerCommand::SwitchSource(path) => self.switch_source(path)?,
            PlayerCommand::Shutdown => {
                self.shutdown_requested = true;
                self.finish();
            }
        }
        Ok(())
    }

    /// Start or resume playback.
    fn play(&mut self) -> MResult<()> {
        if self.queue.is_empty() {
            self.emit(PlayerEvent::Warning("播放队列为空".to_string()));
            return Ok(());
        }
        if self.src.is_none() {
            self.start_current()?;
            return Ok(());
        }
        if self.state == PlaybackState::Playing {
            return Ok(());
        }
        let resuming_from_pause = self.state == PlaybackState::Paused;
        // Read-ahead can exhaust the decoder while the last part of the
        // track is still queued. Resume that tail before allowing a replay.
        if self.src.as_ref().is_some_and(Source::exhausted) && self.queued_frames() == 0 {
            self.seek_ms(0)?;
        }
        self.state = PlaybackState::Playing;
        // Resuming from pause starts from the silent envelope the pause fade-out left behind; any
        // other start (replay after EOF/stop) restarts the ramp from zero.
        self.shared.open_gate(!resuming_from_pause);
        self.emit(PlayerEvent::State(PlaybackState::Playing));
        self.resume_when_prerolled();
        Ok(())
    }

    /// Pause playback: fade out to silence, then stop consuming the ring so the position holds.
    fn pause(&mut self) {
        if self.state != PlaybackState::Playing {
            return;
        }
        self.close_gate_and_wait();
        self.flush_started = None;
        self.state = PlaybackState::Paused;
        if let Some(out) = &self.out {
            out.pause();
        }
        self.emit(PlayerEvent::State(PlaybackState::Paused));
        self.emit_position();
    }

    /// Stop and unload the current source: fade out first, then flush and pause the stream.
    fn stop(&mut self) {
        let duration = self.duration_ms();
        self.state = PlaybackState::Stopped;
        self.close_gate_and_wait();
        if let Some(out) = &self.out {
            out.pause();
        }
        self.request_flush();
        self.src = None;
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.stream_stalled = false;
        self.base_ms = 0.0;
        self.base_played = self.shared.played();
        self.reference_job = None;
        self.shared.waiting_for_data.store(false, Ordering::Relaxed);
        self.chain.reset();
        self.refresh_gain();
        self.emit(PlayerEvent::State(PlaybackState::Stopped));
        self.emit(PlayerEvent::Position {
            position_ms: 0,
            duration_ms: duration,
        });
    }

    /// Seek the current source to `ms`.
    fn seek_ms(&mut self, ms: u64) -> MResult<()> {
        let duration = self.duration_ms();
        let target = if duration > 0 { ms.min(duration) } else { ms };
        let unfinished_stream = self
            .src
            .as_ref()
            .is_some_and(|source| source.stream.as_ref().is_some_and(|p| !p.is_done()));
        if unfinished_stream {
            // Non-blocking incremental decode-skip: cancel crossfade/next preload
            // and drop ring/pre-seek samples, keep clock frozen until completion.
            self.crossfade = None;
            self.next = None;
            self.next_index = None;
            self.next_blocked = None;
            self.pending_eof = false;
            self.cancel_reference();
            self.request_flush();
            self.chain.reset();
            if let Some(source) = self.src.as_mut() {
                source.start_stream_seek(target);
            }
            self.emit(PlayerEvent::StreamSeeking { target_ms: target });
            return Ok(());
        }
        if let Some(source) = self.src.as_mut() {
            source.seek(target)?;
        }
        self.crossfade = None;
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.pending_eof = false;
        self.cancel_reference();
        self.request_flush();
        // Seek: the filter/delay state describes the audio before the jump, not
        // after it (contracts.md:66).
        self.chain.reset();
        self.base_ms = target as f64;
        self.base_played = self.shared.played();
        self.emit(PlayerEvent::Position {
            position_ms: target,
            duration_ms: duration,
        });
        Ok(())
    }

    /// Advance to the next queue entry (a manual Next: Repeat-One advances
    /// like the list loop instead of restarting the same track).
    fn next_track(&mut self) -> MResult<()> {
        match self.queue.next_index_manual() {
            Some(index) => {
                if self.queue.jump(index).is_some() {
                    let track = self.queue.current().cloned();
                    if let Some(track) = track {
                        self.start_track(&track)?;
                    }
                }
                Ok(())
            }
            None => {
                // Repeat off and no following entry: the reference app keeps playing. `Eof` is
                // reserved for the natural end of the queue so the UI can tell the two apart.
                Ok(())
            }
        }
    }

    /// Go back to the previous queue entry, or restart the current one.
    fn prev_track(&mut self) -> MResult<()> {
        match self.queue.prev_index() {
            Some(index) => {
                let track = self.queue.current().cloned();
                if let Some(track) = track {
                    let _ = index;
                    self.start_track(&track)?;
                }
                Ok(())
            }
            None => {
                if self.src.is_some() {
                    self.seek_ms(0)?;
                }
                Ok(())
            }
        }
    }

    /// Remove a queue entry, keeping playback coherent.
    fn remove_at(&mut self, index: usize) -> MResult<()> {
        let was_current = self.queue.current_index() == Some(index);
        let removed = self.queue.remove_at(index);
        self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
        if removed.is_none() {
            return Ok(());
        }
        self.drop_prepared();
        if was_current {
            match self.queue.current_index() {
                Some(next) => {
                    let track = self.queue.tracks().get(next).cloned();
                    if let Some(track) = track {
                        self.start_track(&track)?;
                    }
                }
                None => {
                    self.src = None;
                    self.state = PlaybackState::Stopped;
                    let _ = self.shared.close_gate();
                    if let Some(out) = &self.out {
                        out.pause();
                    }
                    self.emit(PlayerEvent::Track(None));
                    self.emit(PlayerEvent::State(PlaybackState::Stopped));
                }
            }
        }
        Ok(())
    }

    /// Forget the pre-opened source (queue edits shift indices).
    fn drop_prepared(&mut self) {
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
    }

    /// Apply a new pitch-preserving playback speed (clamped to 0.1..=5.0, non-finite -> 1.0).
    fn set_speed(&mut self, speed: f32) -> MResult<()> {
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        if (speed - self.speed).abs() < f32::EPSILON {
            return Ok(());
        }
        let position = self.position_ms();
        // Frames already queued in the ring were produced at the old speed and
        // still play at that rate; without this compensation every speed change
        // left a permanent offset of queued * (new - old).
        self.base_ms = speed_anchor_ms(
            position,
            self.queued_frames() as u64,
            self.device_rate,
            self.speed,
            speed,
        );
        self.base_played = self.shared.played();
        self.speed = speed;
        if let Some(source) = self.src.as_mut() {
            source.set_speed(speed)?;
        }
        if let Some(source) = self.next.as_mut() {
            let _ = source.set_speed(speed);
        }
        self.emit(PlayerEvent::Speed(speed));
        self.emit_position();
        Ok(())
    }

    /// Cancel an in-progress reference capture/match when playback jumps:
    /// windows taken before and after the jump must not be averaged together.
    fn cancel_reference(&mut self) {
        if self.reference_job.take().is_some() {
            self.emit(PlayerEvent::Warning(
                "播放位置已变化，参考曲线任务已取消".to_string(),
            ));
        }
    }

    /// Start the 250-frame capture of the post-EQ analyser spectrum (spec §9).
    ///
    /// The plugin reads `analyserOutput.getFloatFrequencyData()` once per
    /// animation frame; here the player polls [`AudioChain::reference_spectrum`]
    /// on its spectrum tick instead, so the capture takes 250 fresh windows.
    fn capture_reference(&mut self) {
        if self.state != PlaybackState::Playing {
            self.emit(PlayerEvent::Warning(
                "还没有频谱数据，先播放一段音频再捕获参考".to_string(),
            ));
            return;
        }
        let Some(spectrum) = self.chain.reference_spectrum() else {
            self.emit(PlayerEvent::Warning(
                "当前 DSP 链没有提供 EQ 之后的频谱，无法捕获参考".to_string(),
            ));
            return;
        };
        self.reference_job = Some(ReferenceJob::Capture(SpectrumAverage::new(
            spectrum.sample_rate,
            spectrum.fft_size,
            reference::CAPTURE_FRAMES,
        )));
    }

    /// Start the 30-frame average used to match the stored reference (spec §9).
    ///
    /// A `sampleRate`/`fftSize` mismatch is rejected here, before any command
    /// reaches the EQ, exactly like the plugin's `sample_rate_mismatch` error.
    fn match_reference(&mut self) {
        let Some(reference) = self.eq.reference_profile.clone() else {
            self.emit(PlayerEvent::Warning(
                "还没有参考频谱，先捕获一次参考再匹配".to_string(),
            ));
            return;
        };
        if self.state != PlaybackState::Playing {
            self.emit(PlayerEvent::Warning(
                "频谱数据不足，先播放一段音频再匹配".to_string(),
            ));
            return;
        }
        let Some(spectrum) = self.chain.reference_spectrum() else {
            self.emit(PlayerEvent::Warning(
                "当前 DSP 链没有提供 EQ 之后的频谱，无法匹配参考".to_string(),
            ));
            return;
        };
        if reference.sample_rate != spectrum.sample_rate || reference.fft_size != spectrum.fft_size
        {
            self.emit(PlayerEvent::Warning(format!(
                "参考频谱与当前设备不匹配（参考 {} Hz / {} 点，当前 {} Hz / {} 点），未发送匹配",
                reference.sample_rate, reference.fft_size, spectrum.sample_rate, spectrum.fft_size
            )));
            return;
        }
        self.reference_job = Some(ReferenceJob::Match(SpectrumAverage::new(
            spectrum.sample_rate,
            spectrum.fft_size,
            reference::MATCH_FRAMES,
        )));
    }

    /// Forget the stored reference profile (the plugin's `清除参考`).
    fn clear_reference(&mut self) {
        self.reference_job = None;
        if self.eq.reference_profile.take().is_some() {
            self.publish_eq();
        }
    }

    /// Push the current EQ state to the chain and the UI.
    fn publish_eq(&mut self) {
        self.chain.set_settings(&self.eq);
        let eq = self.eq.clone();
        self.emit(PlayerEvent::Eq(Box::new(eq)));
    }

    /// Feed one analyser window into the pending capture/match task.
    ///
    /// Called from the spectrum tick (~30 Hz). The chain's `sequence` makes a
    /// repeated window a no-op, so the 250/30 frame counts are real analyses.
    fn poll_reference(&mut self) {
        let Some(mut job) = self.reference_job.take() else {
            return;
        };
        let Some(spectrum) = self.chain.reference_spectrum() else {
            self.emit(PlayerEvent::Warning(
                "DSP 链不再提供频谱，已取消参考任务".to_string(),
            ));
            return;
        };
        {
            let average = job.average();
            if average.sample_rate() != spectrum.sample_rate
                || average.fft_size() != spectrum.fft_size
            {
                self.emit(PlayerEvent::Warning(
                    "分析长度在采集过程中变化，已取消参考任务".to_string(),
                ));
                return;
            }
            average.push(&spectrum.bins_db, Some(spectrum.sequence));
            if !average.is_ready() {
                self.reference_job = Some(job);
                return;
            }
        }
        match job {
            ReferenceJob::Capture(average) => {
                self.eq.reference_profile = Some(average.finish(unix_seconds()));
                self.publish_eq();
                self.emit(PlayerEvent::ReferenceCaptured);
            }
            ReferenceJob::Match(average) => {
                let Some(reference) = self.eq.reference_profile.clone() else {
                    return;
                };
                match reference::matched_gains(&reference, &average) {
                    Ok(gains) => {
                        self.eq.gains = gains;
                        self.publish_eq();
                    }
                    Err(err) => self.emit(PlayerEvent::Warning(err.to_string())),
                }
            }
        }
    }
}

/// The realtime callback: pop stereo frames, apply gain and the fade envelope, count frames.
///
/// Everything it touches is pre-allocated (no locks, no allocation, no logging). The flush epoch
/// lets the player thread discard stale audio (seek, stop, track switch) without ever locking:
/// the callback drains the ring itself and acknowledges the epoch, and the feeder refuses to push
/// until the acknowledgement arrives.
///
/// The fade gate in [`SharedOutput`] makes pause/resume/stop/play click-free: the callback ramps
/// a per-frame [`FadeEnvelope`] toward the gate target. While the gate is closed (target 0 and
/// envelope 0, i.e. paused or stopped) the callback outputs silence and does *not* pop the ring or
/// advance [`SharedOutput::frames_played`], so the position clock holds still; when the gate
/// re-opens it fades in from zero and resumes exactly where it stopped. A mode switch tail and
/// any non-finite sample/gain are sanitised to silence so the device never receives NaN/Inf.
fn build_callback(
    mut consumer: rtrb::Consumer<f32>,
    shared: Arc<SharedOutput>,
) -> impl FnMut(&mut [f32]) + Send + 'static {
    let mut gain = shared.gain();
    if !gain.is_finite() {
        gain = 1.0;
    }
    let mut fade = FadeEnvelope::new(fade_frames_ms(shared.sample_rate(), shared.pause_fade_ms()));
    let mut applied_reset = shared.fade_reset_seq.load(Ordering::SeqCst);
    // While true the envelope is running the start-of-track fade-in
    // (`start_fade_ms`); once it reaches full gain (or a pause begins) the
    // envelope switches to the pause/resume duration (`pause_fade_ms`).
    let mut using_start_ramp = false;
    move |buffer: &mut [f32]| {
        let epoch = shared.flush_seq.load(Ordering::Acquire);
        let flushing = epoch != shared.flush_ack.load(Ordering::Relaxed);
        if flushing {
            if let Ok(chunk) = consumer.read_chunk(consumer.slots()) {
                chunk.commit_all();
            }
            shared.flush_ack.store(epoch, Ordering::Release);
        }
        let rate = shared.sample_rate();
        let pause_frames = fade_frames_ms(rate, shared.pause_fade_ms());
        let start_frames = fade_frames_ms(rate, shared.start_fade_ms());
        let reset_seq = shared.fade_reset_seq.load(Ordering::SeqCst);
        if reset_seq != applied_reset {
            applied_reset = reset_seq;
            fade.reset(0.0);
            fade.set_frames(start_frames);
            using_start_ramp = true;
        }
        let gate_target = shared.fade_target();
        if using_start_ramp {
            if gate_target <= 0.0 || fade.is_at_target() {
                using_start_ramp = false;
                fade.set_frames(pause_frames);
            }
        } else if fade.frames() != pause_frames {
            fade.set_frames(pause_frames);
        }
        fade.set_target(gate_target);
        let frames = buffer.len() / 2;
        // Fully closed gate: silence without touching the ring, so position and queue stay put.
        if gate_target <= 0.0 && fade.value() <= 0.0 {
            buffer.fill(0.0);
            shared.fade_zero_epoch.store(
                shared.fade_close_seq.load(Ordering::Acquire),
                Ordering::Release,
            );
            return;
        }
        let gain_target = if shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            shared.gain()
        };
        let gain_target = if gain_target.is_finite() {
            gain_target.clamp(0.0, 4.0)
        } else {
            1.0
        };
        let mut produced = 0usize;
        // Both the ring capacity and every published block contain whole
        // stereo frames. Each side of a wrapped chunk is therefore aligned.
        let available = frames.min(consumer.slots() / 2);
        if let Ok(chunk) = consumer.read_chunk(available * 2) {
            let (first, second) = chunk.as_slices();
            let (first, _) = first.as_chunks::<2>();
            let (second, _) = second.as_chunks::<2>();
            for &[left, right] in first.iter().chain(second) {
                let env = fade.next_value();
                if gate_target <= 0.0 && env <= 0.0 {
                    break;
                }
                gain += (gain_target - gain) * GAIN_SMOOTHING;
                if !gain.is_finite() {
                    gain = gain_target;
                }
                let l = left * gain * env;
                let r = right * gain * env;
                buffer[produced * 2] = if l.is_finite() { l } else { 0.0 };
                buffer[produced * 2 + 1] = if r.is_finite() { r } else { 0.0 };
                produced += 1;
            }
            // A fade-out can stop mid-block. Keep the rest for resume.
            chunk.commit(produced * 2);
        }
        if produced < frames {
            if gate_target <= 0.0 {
                fade.reset(0.0);
            } else if !flushing && !shared.waiting_for_data.load(Ordering::Relaxed) {
                shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            // Silence only the missing tail. Audio published since the
            // snapshot belongs to the next callback and must stay queued.
            buffer[produced * 2..].fill(0.0);
        }
        if produced > 0 {
            shared
                .frames_played
                .fetch_add(produced as u64, Ordering::Relaxed);
        }
        if gate_target <= 0.0 && fade.value() <= 0.0 {
            shared.fade_zero_epoch.store(
                shared.fade_close_seq.load(Ordering::Acquire),
                Ordering::Release,
            );
        }
    }
}

/// True when a decode error is a recoverable streaming starvation (buffer ran
/// dry / download stalled / non-blocking `WouldBlock` yield): the source can
/// wait and continue instead of failing the track.
pub fn is_stream_starvation(err: &MError) -> bool {
    is_stream_seek_retryable(err)
}

/// True when an error during streaming seek/read is recoverable by retrying later
/// (`TimedOut`, non-blocking `WouldBlock`, or `Interrupted`, including `SeekError`
/// mapped to `Io(WouldBlock)`).
pub fn is_stream_seek_retryable(err: &MError) -> bool {
    matches!(err, MError::Io(io_err) if matches!(
        io_err.kind(),
        std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
    ))
}

/// Whether moving from `a` to `b` changes a field that shapes the opened
/// output stream (and therefore needs the stream reopened).
fn audio_stream_changed(a: &AudioSettings, b: &AudioSettings) -> bool {
    a.sample_rate != b.sample_rate
        || a.buffer_ms != b.buffer_ms
        || a.exclusive != b.exclusive
        || a.device != b.device
}

/// Linear gain from volume and normalization.
fn gain_for(settings: &AudioSettings) -> f32 {
    gain_for_with(settings, 0.0)
}

/// [`gain_for`] plus a per-track gain in dB.
///
/// `track_db` is the ReplayGain value read from the file's tags; it is summed
/// with the user's `normalization_gain` before the dB → linear conversion, so a
/// track tagged `-6.00 dB` plays 6 dB quieter unless the user dials the global
/// gain back up.
fn gain_for_with(settings: &AudioSettings, track_db: f32) -> f32 {
    let user_db = settings
        .normalization_gain
        .filter(|db| db.is_finite())
        .unwrap_or(0.0);
    let track_db = if track_db.is_finite() { track_db } else { 0.0 };
    // Keep a corrupt tag from producing an inaudible or clipping stream.
    let normalization = 10.0_f32.powf((user_db + track_db).clamp(-60.0, 24.0) / 20.0);
    let volume = if settings.volume.is_finite() {
        settings.volume
    } else {
        1.0
    };
    (volume * normalization).clamp(0.0, 4.0)
}

/// Parse a ReplayGain tag value such as `-6.00 dB` into decibels.
fn parse_replay_gain(raw: &str) -> Option<f32> {
    let value = raw.trim();
    let number = value
        .strip_suffix("dB")
        .or_else(|| value.strip_suffix("db"))
        .or_else(|| value.strip_suffix("DB"))
        .unwrap_or(value)
        .trim();
    number
        .parse::<f32>()
        .ok()
        .filter(|db| db.is_finite() && (-60.0..=24.0).contains(db))
}

/// ReplayGain pre-gain for a file, preferring the track value over the album one.
///
/// Reads `REPLAYGAIN_TRACK_GAIN` / `REPLAYGAIN_ALBUM_GAIN` from every tag block
/// in the file (ID3v2, Vorbis comments, MP4 ilst, APE) through `lofty`.
fn track_replay_gain(path: &Path) -> Option<f32> {
    use lofty::file::TaggedFileExt;
    use lofty::tag::ItemKey;

    let tagged = lofty::read_from_path(path).ok()?;
    let mut album = None;
    for tag in tagged.tags() {
        let track = tag
            .get_string(ItemKey::ReplayGainTrackGain)
            .and_then(parse_replay_gain);
        if let Some(db) = track {
            return Some(db);
        }
        if let Some(db) = tag
            .get_string(ItemKey::ReplayGainAlbumGain)
            .and_then(parse_replay_gain)
        {
            album = Some(db);
        }
    }
    album
}

/// Bin index of `frequency` in the log-spaced spectrum grid.
///
/// Only the legacy display-grid test uses this now; reference capture and
/// matching work on the analyser's linear grid ([`crate::reference`]).
#[cfg(test)]
fn nearest_bin(frequency: f32, bins: usize, sample_rate: u32) -> usize {
    if bins <= 1 {
        return 0;
    }
    let mut best = 0;
    let mut best_distance = f32::MAX;
    for bin in 0..bins {
        let candidate = crate::dsp::bin_frequency(bin, bins, sample_rate);
        let distance = (candidate - frequency).abs();
        if distance < best_distance {
            best_distance = distance;
            best = bin;
        }
    }
    best
}

/// Seconds since the Unix epoch (0 when the clock is unavailable).
fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wav(path: &Path, seconds: f32, rate: u32, hz: f32) {
        let frames = (seconds * rate as f32) as u32;
        let channels = 2u16;
        let bits = 16u16;
        let block_align = channels * bits / 8;
        let byte_rate = rate * u32::from(block_align);
        let data_len = frames * u32::from(block_align);
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for n in 0..frames {
            let t = n as f32 / rate as f32;
            let value = (std::f32::consts::TAU * hz * t).sin() * 0.5;
            let sample = (value * i16::MAX as f32) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, out).expect("write wav");
    }

    /// Dominant frequency in the search range (Hz), using a zero-padded Hann FFT for a precise
    /// main-peak estimate.
    fn dominant_hz(signal: &[f32], rate: u32, search: std::ops::Range<f32>) -> f32 {
        use rustfft::FftPlanner;
        use rustfft::num_complex::Complex;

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

    #[test]
    fn crossfade_is_equal_power() {
        let (out, inc) = crossfade_gains(0.0);
        assert!((out - 1.0).abs() < 1e-6);
        assert!(inc.abs() < 1e-6);
        let (out, inc) = crossfade_gains(1.0);
        assert!(out.abs() < 1e-6);
        assert!((inc - 1.0).abs() < 1e-6);
        let (out, inc) = crossfade_gains(0.5);
        assert!((out - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((inc - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        for step in 0..=100 {
            let (out, inc) = crossfade_gains(step as f32 / 100.0);
            let power = out * out + inc * inc;
            assert!((power - 1.0).abs() < 1e-5, "power {power} at {step}");
        }
        // Out of range input is clamped instead of producing NaN.
        assert_eq!(crossfade_gains(-1.0), crossfade_gains(0.0));
        assert_eq!(crossfade_gains(2.0), crossfade_gains(1.0));
        assert_eq!(crossfade_gains(f32::NAN), crossfade_gains(1.0));
    }

    #[test]
    fn frames_to_ms_follows_the_device_clock_and_speed() {
        assert!((frames_to_ms(48_000, 48_000, 1.0) - 1_000.0).abs() < 1e-6);
        assert!((frames_to_ms(48_000, 48_000, 2.0) - 2_000.0).abs() < 1e-6);
        assert!((frames_to_ms(44_100, 44_100, 0.5) - 500.0).abs() < 1e-6);
        assert_eq!(frames_to_ms(1_000, 0, 1.0), 0.0);
    }

    #[test]
    fn speed_anchor_keeps_queued_frames_on_the_old_clock() {
        // 2400 frames at 48 kHz play in 50 ms at 1x and 100 ms at 2x; the
        // anchor starts 50 ms earlier so the audible position is unchanged
        // when the change happens and advances 50 ms once they have played.
        let anchor = speed_anchor_ms(1_000.0, 2_400, 48_000, 1.0, 2.0);
        assert!((anchor - 950.0).abs() < 1e-6, "anchor {anchor}");
        let after = anchor + frames_to_ms(2_400, 48_000, 2.0);
        assert!((after - 1_050.0).abs() < 1e-6, "after {after}");
        // Slowing down needs the mirror-image compensation.
        let anchor = speed_anchor_ms(1_000.0, 2_400, 48_000, 2.0, 1.0);
        assert!((anchor - 1_050.0).abs() < 1e-6, "anchor {anchor}");
        // A change before the track start clamps at zero.
        assert_eq!(speed_anchor_ms(10.0, 4_800, 48_000, 1.0, 2.0), 0.0);
    }

    #[test]
    fn stream_shaping_audio_fields_are_told_apart_from_queue_level_ones() {
        let base = AudioSettings::default();
        // Queue-level fields never need the CPAL stream reopened.
        let mut crossed = base.clone();
        crossed.crossfade_ms = 3_000;
        crossed.gapless = !base.gapless;
        assert!(!audio_stream_changed(&base, &crossed));
        // Stream-shaping fields do.
        let mut rate = base.clone();
        rate.sample_rate = Some(44_100);
        assert!(audio_stream_changed(&base, &rate));
        let mut buffer = base.clone();
        buffer.buffer_ms = 120;
        assert!(audio_stream_changed(&base, &buffer));
        let mut exclusive = base.clone();
        exclusive.exclusive = true;
        assert!(audio_stream_changed(&base, &exclusive));
        let mut device = base.clone();
        device.device = Some("Speakers".to_string());
        assert!(audio_stream_changed(&base, &device));
        // Volume / normalization / dither travel separately or live.
        let mut rest = base.clone();
        rest.volume = 0.2;
        rest.normalization_gain = Some(3.0);
        rest.dither_output = true;
        assert!(!audio_stream_changed(&base, &rest));
    }

    #[test]
    fn set_audio_settings_applies_queue_level_fields_without_a_stream() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut player, _events) = player_for_test(dir.path());
        let settings = AudioSettings {
            crossfade_ms: 2_500,
            gapless: false,
            ..player.settings.clone()
        };
        player.set_audio_settings(settings).expect("apply settings");
        assert_eq!(player.settings.crossfade_ms, 2_500);
        assert!(!player.settings.gapless);
        // The player has no output stream in this unit test (no CPAL device);
        // the call must still succeed and leave the state usable.
        assert_eq!(player.state, PlaybackState::Stopped);
    }

    #[test]
    fn set_audio_settings_applies_dither_output_without_a_stream() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut player, _events) = player_for_test(dir.path());
        let mut settings = player.settings.clone();
        settings.dither_output = true;
        player.set_audio_settings(settings).expect("apply settings");
        assert!(
            player.settings.dither_output,
            "the output switch must stick"
        );
        let mut settings = player.settings.clone();
        settings.dither_output = false;
        player.set_audio_settings(settings).expect("apply settings");
        assert!(!player.settings.dither_output);
    }

    #[test]
    fn set_audio_settings_never_overwrites_live_volume() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut player, _events) = player_for_test(dir.path());
        player.settings.volume = 0.35;
        // The app snapshot still holds the startup 0.8; applying unrelated
        // fields must not undo the knob the user turned.
        let settings = AudioSettings {
            crossfade_ms: 1_000,
            ..AudioSettings::default()
        };
        player.set_audio_settings(settings).expect("apply settings");
        assert!((player.settings.volume - 0.35).abs() < 1e-6);
    }

    #[test]
    fn gain_combines_volume_and_normalization() {
        let mut settings = AudioSettings {
            volume: 0.5,
            normalization_gain: None,
            ..AudioSettings::default()
        };
        assert!((gain_for(&settings) - 0.5).abs() < 1e-6);
        settings.normalization_gain = Some(6.0);
        assert!((gain_for(&settings) - 0.5 * 1.995_262).abs() < 1e-3);
        settings.volume = -2.0;
        assert_eq!(gain_for(&settings), 0.0);
        settings.volume = 9.0;
        assert!((gain_for(&settings) - 4.0).abs() < 1e-6);
    }

    #[test]
    fn nearest_bin_matches_the_log_spacing() {
        let bins = SPECTRUM_BINS;
        let rate = 48_000;
        // The lowest band maps to the first bin and the highest to the last one.
        assert_eq!(nearest_bin(20.0, bins, rate), 0);
        assert_eq!(nearest_bin(20_000.0, bins, rate), bins - 1);
        // 1 kHz sits in the upper half of the log grid.
        let bin = nearest_bin(1_000.0, bins, rate);
        assert!(bin > bins / 2, "1 kHz landed on bin {bin}");
        assert!((crate::dsp::bin_frequency(bin, bins, rate) - 1_000.0).abs() < 200.0);
    }

    #[test]
    fn source_decodes_a_wav_into_device_rate_stereo() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 0.5, 44_100, 440.0);
        let track = Track::local(path.clone());
        let mut source = Source::new(&track, 48_000, 1.0).expect("source");
        assert_eq!(source.path(), path.as_path());
        assert!(
            (450..=560).contains(&source.duration_ms()),
            "duration {}",
            source.duration_ms()
        );
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut frames = 0;
        for _ in 0..512 {
            let got = source.read(1024, &mut buffer).expect("read");
            if got == 0 {
                break;
            }
            assert!(buffer[..got * 2].iter().any(|sample| *sample != 0.0));
            frames += got;
        }
        // 0.5 s at 48 kHz is about 24 000 frames.
        assert!(frames > 20_000, "decoded {frames} frames");
        assert!(source.exhausted());
    }

    #[test]
    fn source_seek_rewinds_the_decoder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 2.0, 44_100, 220.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 44_100, 1.0).expect("source");
        let mut buffer = vec![0.0_f32; 1024 * 2];
        for _ in 0..20 {
            let _ = source.read(1024, &mut buffer).expect("read");
        }
        source.seek(1_000).expect("seek");
        assert!(source.buffered_frames() == 0);
        let got = source.read(1024, &mut buffer).expect("read after seek");
        assert!(got > 0);
    }

    #[test]
    fn speed_change_scales_the_source_frame_count() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 1.0, 44_100, 330.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 44_100, 1.0).expect("source");
        source.set_speed(2.0).expect("speed");
        assert_eq!(source.speed(), 2.0);
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut frames = 0;
        let mut all = Vec::new();
        for _ in 0..512 {
            let got = source.read(1024, &mut buffer).expect("read");
            if got == 0 {
                break;
            }
            frames += got;
            all.extend_from_slice(&buffer[..got * 2]);
        }
        assert!(all.iter().all(|s| s.is_finite()));
        // Twice as fast means roughly half the device frames for the same source.
        let expected = 44_100.0 / 2.0;
        let error = (frames as f64 - expected).abs() / expected;
        assert!(
            error < 0.05,
            "2x should halve the frame count: {frames} frames vs {expected}"
        );
    }

    #[test]
    fn source_speed_is_pitch_preserving() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 1.0, 44_100, 330.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 44_100, 2.0).expect("source");
        assert_eq!(source.speed(), 2.0);
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut all = Vec::new();
        for _ in 0..2_048 {
            let got = source.read(1024, &mut buffer).expect("read");
            if got == 0 {
                break;
            }
            all.extend_from_slice(&buffer[..got * 2]);
        }
        assert!(source.exhausted());
        let frames = all.len() / 2;
        let expected = 44_100.0 / 2.0;
        let error = (frames as f64 - expected).abs() / expected;
        assert!(
            error < 0.05,
            "2x source should last half as long: {frames} frames vs {expected}"
        );
        assert!(all.iter().all(|s| s.is_finite()));
        let mono: Vec<f32> = all
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| 0.5 * (p[0] + p[1]))
            .collect();
        let hz = dominant_hz(&mono, 44_100, 150.0..700.0);
        assert!(
            (hz - 330.0).abs() <= 10.0,
            "2x speed must keep the 330 Hz pitch, got {hz} Hz"
        );
    }

    #[test]
    fn source_seek_keeps_speed_while_the_tempo_state_resets() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 2.0, 44_100, 220.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 44_100, 1.5).expect("source");
        assert_eq!(source.speed(), 1.5);
        let mut buffer = vec![0.0_f32; 1024 * 2];
        for _ in 0..10 {
            let _ = source.read(1024, &mut buffer).expect("read");
        }
        source.seek(1_000).expect("seek");
        assert_eq!(source.speed(), 1.5, "seek must keep the playback speed");
        assert_eq!(source.buffered_frames(), 0);
        assert!(!source.eof);
        let mut frames = 0usize;
        let mut tail = Vec::new();
        for _ in 0..2_048 {
            let got = source.read(1024, &mut buffer).expect("read after seek");
            if got == 0 {
                break;
            }
            frames += got;
            tail.extend_from_slice(&buffer[..got * 2]);
        }
        assert!(!tail.is_empty());
        assert!(tail.iter().all(|s| s.is_finite()));
        // About 1 s of source remains after seeking to 1 s; at 1.5x that is ~29 400 frames.
        let expected = 44_100.0 / 1.5;
        let error = (frames as f64 - expected).abs() / expected;
        assert!(
            error < 0.05,
            "after seek audio must still play at 1.5x: {frames} frames vs {expected}"
        );
    }

    #[test]
    fn player_seek_pause_resume_reopen_and_load_keep_speed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 2.0, 44_100, 440.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![Track::local(path)]);
        player.queue.jump(0);
        player.set_speed(1.5).expect("set speed");
        player.start_current().expect("start");
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);
        assert_eq!(player.state, PlaybackState::Playing);

        // Pause / resume keep the speed and the source's tempo state.
        assert!(!player.handle(Control::Command(PlayerCommand::Pause)));
        assert_eq!(player.state, PlaybackState::Paused);
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);
        assert!(!player.handle(Control::Command(PlayerCommand::Play)));
        assert_eq!(player.state, PlaybackState::Playing);
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);

        // Seek resets the source's stretcher but not its speed.
        assert!(!player.handle(Control::Command(PlayerCommand::Seek(
            Duration::from_millis(800)
        ))));
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);
        assert!((player.base_ms - 800.0).abs() < 1e-9);
        let mut buffer = vec![0.0_f32; 512 * 2];
        let got = player
            .src
            .as_mut()
            .expect("src")
            .read(512, &mut buffer)
            .expect("read");
        assert!(got > 0);
        assert!(buffer[..got * 2].iter().all(|s| s.is_finite()));

        // Device reopen / source switch preserve the speed (playing and paused).
        player.reopen_current(500.0, true).expect("reopen playing");
        assert_eq!(player.state, PlaybackState::Playing);
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);
        player.reopen_current(500.0, false).expect("reopen paused");
        assert_eq!(player.state, PlaybackState::Paused);
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);

        // Loading another track builds its source with the current player speed.
        let second = dir.path().join("second.wav");
        write_wav(&second, 1.0, 44_100, 660.0);
        assert!(!player.handle(Control::Command(PlayerCommand::Load(Track::local(second)))));
        assert_eq!(player.state, PlaybackState::Playing);
        assert_eq!(player.speed, 1.5);
        assert_eq!(player.src.as_ref().expect("src").speed(), 1.5);
    }

    #[test]
    fn source_speed_seek_and_reopen_switches_stay_finite() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 1.2, 44_100, 440.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 48_000, 0.35).expect("source");
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut collected = Vec::new();
        for _ in 0..8 {
            let got = source.read(1024, &mut buffer).expect("read 0.35x");
            collected.extend_from_slice(&buffer[..got * 2]);
        }
        source.set_speed(4.5).expect("speed 4.5");
        for _ in 0..4 {
            let got = source.read(1024, &mut buffer).expect("read 4.5x");
            collected.extend_from_slice(&buffer[..got * 2]);
        }
        source.seek(250).expect("seek");
        source.set_speed(0.1).expect("speed 0.1");
        for _ in 0..8 {
            let got = source.read(1024, &mut buffer).expect("read 0.1x");
            collected.extend_from_slice(&buffer[..got * 2]);
        }
        source.set_speed(1.0).expect("speed 1.0");
        source.seek(600).expect("seek at 1x");
        for _ in 0..32 {
            let got = source.read(1024, &mut buffer).expect("read 1x");
            if got == 0 {
                break;
            }
            collected.extend_from_slice(&buffer[..got * 2]);
        }
        assert!(collected.len() > 2048);
        assert!(
            collected.iter().all(|s| s.is_finite()),
            "speed/seek/source switches must stay finite"
        );
        // Non-finite and out-of-range speeds are sanitised by the tempo stage.
        source.set_speed(f32::NAN).expect("nan");
        assert_eq!(source.speed(), 1.0);
        source.set_speed(0.0).expect("clamp low");
        assert_eq!(source.speed(), MIN_SPEED);
        source.set_speed(99.0).expect("clamp high");
        assert_eq!(source.speed(), MAX_SPEED);
    }

    #[test]
    fn source_flushes_the_resampler_tail_at_end_of_stream() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tail.wav");
        // 0.05 s at 44.1 kHz = 2205 source frames = ~2400 frames at 48 kHz.
        write_wav(&path, 0.05, 44_100, 300.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 48_000, 1.0).expect("source");
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut all = Vec::new();
        for _ in 0..2_048 {
            let got = source.read(512, &mut buffer).expect("read");
            if got == 0 {
                break;
            }
            all.extend_from_slice(&buffer[..got * 2]);
        }
        assert!(source.exhausted());
        let frames = all.len() / 2;
        let expected = 2_205.0 * 48_000.0 / 44_100.0;

        // Without `Resampler::flush` the last partial chunk stays inside rubato
        // and the track ends ~557 device frames early (the reported 10.7 ms).
        assert!(
            frames as f64 >= expected - 8.0,
            "the resampler tail must be flushed: produced {frames} frames, expected about {expected}"
        );
        // Flushing pads the last chunk, so it can overshoot by at most one
        // chunk of output (<= 557 frames at this ratio), never more.
        assert!(
            frames as f64 <= expected + 600.0,
            "flush must pad at most one chunk: produced {frames} frames"
        );
        // What the padding adds is silence, not the next track's audio or noise.
        let skip = expected as usize + 256;
        assert!(
            skip < frames,
            "not enough padding to check: {frames} frames"
        );
        let tail = &all[skip * 2..];
        assert!(
            tail.iter().all(|sample| sample.abs() < 0.02),
            "the padded tail must be silence, loudest {:.4}",
            tail.iter().fold(0.0_f32, |max, s| max.max(s.abs()))
        );
    }

    #[test]
    fn fade_envelope_ramps_monotonically_and_reaches_target_in_exact_frames() {
        let frames = fade_frames(48_000);
        assert_eq!(frames, 576, "12 ms at 48 kHz");
        assert_eq!(fade_frames(0), 1, "zero rate still has a one-frame ramp");
        assert_eq!(fade_frames(44_100), 529);
        assert_eq!(fade_frames(8_000), 96);

        let mut env = FadeEnvelope::new(frames);
        assert_eq!(env.value(), 0.0);
        assert_eq!(env.target(), 1.0);
        assert!(!env.is_at_target());
        let step = 1.0 / frames as f32;
        let mut previous = 0.0_f32;
        for i in 0..frames {
            let value = env.next_value();
            assert!(value.is_finite());
            assert!(value >= previous, "fade-in step {i} went backwards");
            assert!(
                value - previous <= step + 1e-5,
                "fade-in step {i} jumped: {previous} -> {value}"
            );
            previous = value;
        }
        assert!(
            env.is_at_target(),
            "must reach 1.0 in exactly {frames} frames"
        );
        assert_eq!(env.value(), 1.0);
        assert_eq!(env.next_value(), 1.0, "holds at target without overshoot");

        env.set_target(0.0);
        let mut previous = 1.0_f32;
        for i in 0..frames {
            let value = env.next_value();
            assert!(value <= previous, "fade-out step {i} went backwards");
            assert!(
                previous - value <= step + 1e-5,
                "fade-out step {i} jumped: {previous} -> {value}"
            );
            previous = value;
        }
        assert!(
            env.is_at_target(),
            "must reach 0.0 in exactly {frames} frames"
        );
        assert_eq!(env.value(), 0.0);
        assert_eq!(env.next_value(), 0.0, "holds at target without undershoot");
    }

    #[test]
    fn fade_envelope_pause_resume_reverses_without_a_jump() {
        let frames = 576u32;
        let step = 1.0 / frames as f32;
        let mut env = FadeEnvelope::new(frames);
        for _ in 0..frames {
            env.next_value();
        }
        // Pause half way, then resume before the fade-out finished.
        env.set_target(0.0);
        for _ in 0..200 {
            env.next_value();
        }
        let mid = env.value();
        assert!(mid > 0.3 && mid < 0.9, "expected a partial fade, got {mid}");
        env.set_target(1.0);
        let mut previous = mid;
        for _ in 0..100 {
            let value = env.next_value();
            assert!(value >= previous);
            assert!(
                value - previous <= step + 1e-5,
                "pause->resume reversed with a jump: {previous} -> {value}"
            );
            previous = value;
        }
        assert!(previous > mid, "resuming must ramp back up");

        // Full pause then resume: the first sample after resume starts from silence gently.
        env.set_target(0.0);
        for _ in 0..frames {
            env.next_value();
        }
        assert_eq!(env.value(), 0.0);
        env.set_target(1.0);
        let first = env.next_value();
        assert!(
            first > 0.0 && first <= step + 1e-6,
            "resume starts gently from zero, got {first}"
        );
    }

    #[test]
    fn fade_envelope_guards_zero_frames_and_non_finite_inputs() {
        let mut env = FadeEnvelope::new(0);
        assert_eq!(env.next_value(), 1.0, "0 frames means immediate");
        env.set_target(0.0);
        assert_eq!(env.next_value(), 0.0);

        env.set_target(f32::NAN);
        assert_eq!(env.target(), 0.0, "NaN target falls back to silence");
        env.set_target(f32::INFINITY);
        assert_eq!(env.target(), 0.0);
        env.set_target(f32::NEG_INFINITY);
        assert_eq!(env.target(), 0.0);
        env.set_target(-3.0);
        assert_eq!(env.target(), 0.0);
        env.set_target(9.0);
        assert_eq!(env.target(), 1.0);

        env.reset(f32::NAN);
        assert_eq!(env.value(), 0.0);
        env.reset(f32::INFINITY);
        assert_eq!(env.value(), 0.0);
        env.reset(2.0);
        assert_eq!(env.value(), 1.0);
        env.reset(-2.0);
        assert_eq!(env.value(), 0.0);

        env.set_frames(4);
        env.reset(0.0);
        env.set_target(1.0);
        let mut last = 0.0_f32;
        for _ in 0..4 {
            let value = env.next_value();
            assert!(value.is_finite());
            assert!(value >= last);
            last = value;
        }
        assert!(env.is_at_target(), "4-frame ramp lands on target");
        assert_eq!(last, 1.0);

        env.set_frames(0);
        env.reset(0.25);
        env.set_target(1.0);
        assert_eq!(env.next_value(), 1.0);

        // SharedOutput's atomic target has the same non-finite guard as the envelope.
        let shared = SharedOutput::new();
        shared.set_fade_target(f32::NAN);
        assert_eq!(shared.fade_target(), 0.0);
        shared.set_fade_target(7.0);
        assert_eq!(shared.fade_target(), 1.0);
        shared.set_fade_target(-1.0);
        assert_eq!(shared.fade_target(), 0.0);
    }

    #[test]
    fn buffer_goals_cover_large_device_requests_without_overfilling_the_ring() {
        assert_eq!(buffer_goal(48_000, TARGET_MS, 0), 9_600);
        assert_eq!(buffer_goal(48_000, TARGET_MS, 1_920), 9_600);
        assert_eq!(buffer_goal(48_000, 60, 1_920), 3_840);
        // A 500 ms period can be requested twice before the feeder next runs.
        assert_eq!(buffer_goal(48_000, TARGET_MS, 24_000), 48_000);
        assert_eq!(buffer_goal(192_000, TARGET_MS, 96_000), RING_FRAMES);
        assert_eq!(buffer_goal(192_000, 60, u32::MAX), RING_FRAMES);
    }

    #[test]
    fn feeder_absorbs_a_second_delay_without_skipping_or_restarting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("delayed.wav");
        write_wav(&path, 2.0, 48_000, 440.0);
        let (mut player, events) = player_for_test(dir.path());
        player.queue.replace(vec![Track::local(path)]);
        player.start_current().expect("start");
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        player.producer = Some(producer);
        let mut fill = build_callback(consumer, Arc::clone(&player.shared));
        player.pump().expect("initial fill");
        assert_eq!(player.queued_frames(), 9_600);
        // No feeder work for 250 ms. Only 200 ms of real audio was played.
        let mut block = [0.0; 480 * 2];
        for _ in 0..25 {
            fill(&mut block);
        }
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 5);
        assert_eq!(player.position_ms(), 200.0);
        player.pump().expect("recover");
        assert_eq!(player.queued_frames(), 19_200);
        assert_eq!(player.position_ms(), 200.0);
        // A longer scheduling delay now fits in the reserve.
        for _ in 0..30 {
            fill(&mut block);
        }
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 5);
        assert_eq!(player.position_ms(), 500.0);
        player.pump().expect("refill");
        assert_eq!(player.queued_frames(), 19_200);
        let later = Instant::now() + RECOVERY_WINDOW;
        assert_eq!(player.target_frames(later), 9_600);
        assert_eq!(player.queued_frames(), 19_200, "no samples discarded");
        assert!(!events.try_iter().any(|event| matches!(
            event,
            PlayerEvent::Warning(_) | PlayerEvent::Error(_) | PlayerEvent::Device(_)
        )));
    }

    #[test]
    fn paused_seek_waits_for_the_callback_before_refilling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("seek.wav");
        write_wav(&path, 2.0, 48_000, 440.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![Track::local(path)]);
        player.start_current().unwrap();
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        player.producer = Some(producer);
        let mut fill = build_callback(consumer, Arc::clone(&player.shared));
        player.pump().unwrap();
        player.pause();
        player.seek_ms(1_000).unwrap();
        assert!(!player.flush_settled());
        assert!(
            player.flush_started.is_none(),
            "a pause cannot time out the flush"
        );
        player.play().unwrap();
        player.pump().unwrap();
        assert_eq!(player.queued_frames(), 9_600);
        assert!(!player.flush_settled());
        assert!(player.flush_started.is_some());
        let mut block = [1.0; 960];
        fill(&mut block);
        assert_eq!(block, [0.0; 960]);
        assert_eq!(player.position_ms(), 1_000.0);
        assert!(player.flush_settled());
        assert_eq!(player.queued_frames(), 0);
        player.pump().unwrap();
        fill(&mut block);
        assert!(block.iter().any(|sample| sample.abs() > 0.01));
        assert_eq!(player.position_ms(), 1_010.0);
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn next_while_paused_discards_only_the_previous_track() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.wav");
        let second = dir.path().join("second.wav");
        write_wav(&first, 2.0, 48_000, 220.0);
        write_wav(&second, 2.0, 48_000, 880.0);
        let (mut player, _events) = player_for_test(dir.path());
        player
            .queue
            .replace(vec![Track::local(first), Track::local(second)]);
        player.start_current().unwrap();
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        player.producer = Some(producer);
        let mut fill = build_callback(consumer, Arc::clone(&player.shared));
        player.tick().unwrap();
        let mut block = vec![0.0; 4_800 * 2];
        fill(&mut block);
        player.pause();
        player.next_track().unwrap();
        player.tick().unwrap();
        assert_eq!(player.queue.current_index(), Some(1));
        assert!(!player.flush_settled());
        fill(&mut block);
        assert!(block.iter().all(|sample| *sample == 0.0));
        assert_eq!(player.position_ms(), 0.0);
        player.tick().unwrap();
        fill(&mut block);
        let left: Vec<_> = block.iter().step_by(2).copied().collect();
        let hz = dominant_hz(&left, 48_000, 150.0..1_000.0);
        assert!(
            (hz - 880.0).abs() < 5.0,
            "expected second track, got {hz} Hz"
        );
        assert_eq!(player.position_ms(), 100.0);
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn pause_during_buffered_tail_resumes_before_replay() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tail.wav");
        write_wav(&path, 0.3, 48_000, 440.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![Track::local(path)]);
        player.start_current().expect("start");
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        player.producer = Some(producer);
        let mut fill = build_callback(consumer, Arc::clone(&player.shared));
        player.shared.underruns.fetch_add(1, Ordering::Relaxed);
        player.tick().expect("buffer to end");
        assert!(player.pending_eof);
        fill(&mut [0.0; 4_800 * 2]);
        player.pause();
        player.play().expect("resume");
        assert!(player.flush_settled());
        assert_eq!(player.position_ms(), 100.0);
        assert_eq!(player.queued_frames(), 9_600);
        fill(&mut [0.0; 9_600 * 2]);
        player.tick().expect("finish");
        assert_eq!(player.state, PlaybackState::Stopped);
        player.play().expect("replay");
        assert_eq!(player.position_ms(), 0.0);
    }

    #[test]
    fn callback_keeps_stereo_pairs_across_wrap_and_flush() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(8);
        let shared = Arc::new(SharedOutput::new());
        shared.set_pause_fade_ms(0);
        let mut fill = build_callback(consumer, Arc::clone(&shared));
        let mut block = [0.0; 6];
        producer.push_entire_slice(&[0.1, -0.1, 0.2, -0.2]).unwrap();
        fill(&mut block);
        assert_eq!(block, [0.1, -0.1, 0.2, -0.2, 0.0, 0.0]);
        let wrapped = [0.3, -0.3, 0.4, -0.4, 0.5, -0.5];
        producer.push_entire_slice(&wrapped).unwrap();
        fill(&mut block);
        assert_eq!(block, wrapped);
        producer.push_entire_slice(&wrapped).unwrap();
        shared.flush_seq.store(1, Ordering::Relaxed);
        fill(&mut block);
        assert_eq!(block, [0.0; 6]);
        assert_eq!(shared.flush_ack.load(Ordering::Acquire), 1);
        assert_eq!(producer.slots(), 8);
        assert_eq!(shared.played(), 5);
        assert_eq!(shared.underruns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn callback_fades_pause_resume_and_holds_position_while_gated() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(4_096);
        for _ in 0..2_000 {
            producer.push(0.5).expect("push L");
            producer.push(0.5).expect("push R");
        }
        let shared = Arc::new(SharedOutput::new());
        shared.set_sample_rate(48_000);
        shared.set_gain(1.0);
        let mut fill = build_callback(consumer, Arc::clone(&shared));
        let mut block = vec![9.9_f32; 128 * 2];

        // Fade-in: the very first sample starts near zero and rises smoothly.
        fill(&mut block);
        let first = block[0];
        assert!(
            first > 0.0 && first < 0.05,
            "first sample after play must start near silence, got {first}"
        );
        assert!(block[2] > first, "fade-in must rise");
        assert!(block.iter().all(|s| s.is_finite()));
        // 12 ms at 48 kHz is 576 frames: five 128-frame callbacks (640 frames) reach full gain.
        for _ in 0..4 {
            fill(&mut block);
        }
        let last = block[(128 - 1) * 2];
        assert!(
            (last - 0.5).abs() < 0.01,
            "after the fade-in the sample plays at full gain, got {last}"
        );
        assert_eq!(shared.played(), 640);

        // Pause: the gate closes, the callback fades out over ~576 frames then holds silence.
        let epoch = shared.close_gate();
        let mut previous_level = 0.5_f32;
        let mut saw_silence = false;
        for _ in 0..10 {
            block.fill(9.9);
            fill(&mut block);
            assert!(block.iter().all(|s| s.is_finite()));
            let peak = block.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            assert!(
                peak <= previous_level + 0.01,
                "fade-out must not spike: {peak} after {previous_level}"
            );
            assert!(peak <= 0.5 + 1e-3);
            previous_level = peak;
            if block.iter().all(|s| *s == 0.0) {
                saw_silence = true;
                break;
            }
        }
        assert!(saw_silence, "pause fade-out must reach silence");
        assert!(
            shared.gate_closed(epoch),
            "callback must acknowledge the closed gate"
        );
        let held = shared.played();
        assert_eq!(
            held,
            640 + 575,
            "fade-out consumes the faded frames, then holds"
        );
        let underruns = shared.underruns.load(Ordering::Relaxed);
        for _ in 0..4 {
            block.fill(9.9);
            fill(&mut block);
            assert!(
                block.iter().all(|s| *s == 0.0),
                "a paused stream outputs silence"
            );
        }
        assert_eq!(
            shared.played(),
            held,
            "paused callback must not advance the position clock"
        );
        assert_eq!(
            shared.underruns.load(Ordering::Relaxed),
            underruns,
            "gated silence must not count as an underrun"
        );

        // Resume: fade back in from zero without a step, and position advances again.
        shared.open_gate(false);
        block.fill(9.9);
        fill(&mut block);
        let resumed = block[0];
        assert!(
            resumed > 0.0 && resumed < 0.05,
            "resume must start from near silence, got {resumed}"
        );
        assert!(block[2] > resumed, "resume fade-in must rise");
        assert!(shared.played() > held);

        // A new track restarts the ramp at zero even if the envelope was not at zero.
        shared.open_gate(true);
        block.fill(9.9);
        fill(&mut block);
        let restarted = block[0];
        assert!(
            restarted > 0.0 && restarted < 0.05,
            "a new track must restart the fade-in, got {restarted}"
        );
    }

    #[test]
    fn callback_sanitises_non_finite_samples_and_gain() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(64);
        producer.push(f32::NAN).expect("push NaN");
        producer.push(f32::INFINITY).expect("push Inf");
        producer.push(0.25).expect("push L");
        producer.push(-0.25).expect("push R");
        let shared = Arc::new(SharedOutput::new());
        shared.set_sample_rate(48_000);
        shared.set_gain(f32::NAN);
        assert_eq!(shared.gain(), 1.0, "non-finite gain falls back to unity");
        let mut fill = build_callback(consumer, Arc::clone(&shared));
        let mut block = vec![9.9_f32; 8];
        fill(&mut block);
        assert!(
            block.iter().all(|s| s.is_finite()),
            "device output must never see NaN/Inf: {block:?}"
        );
        assert_eq!(block[0], 0.0, "NaN input is silenced");
        assert_eq!(block[1], 0.0, "Inf input is silenced");
        assert_eq!(shared.played(), 2, "both sanitised frames still count");
    }

    #[test]
    fn callback_zeroes_the_unfilled_tail_and_counts_one_underrun() {
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(64);
        let shared = Arc::new(SharedOutput::new());
        shared.set_gain(1.0);
        let mut fill = build_callback(consumer, Arc::clone(&shared));
        // Only two stereo frames are queued; ask for eight.
        for sample in [0.25_f32, -0.25, 0.5, -0.5] {
            producer.push(sample).expect("push");
        }
        let mut buffer = vec![9.9_f32; 16];
        fill(&mut buffer);
        assert_eq!(
            shared.underruns.load(Ordering::Relaxed),
            1,
            "one short callback counts as one underrun"
        );
        assert!(buffer[..4].iter().all(|v| *v != 9.9), "queued frames play");
        assert!(
            buffer[4..].iter().all(|v| *v == 0.0),
            "the unfilled tail must be silence, not the previous callback's samples: {:?}",
            &buffer[4..]
        );
    }

    #[test]
    fn replaygain_tags_scale_the_pre_gain() {
        use lofty::config::WriteOptions;
        use lofty::tag::{ItemKey, Tag, TagExt, TagType};

        assert_eq!(parse_replay_gain("-6.00 dB"), Some(-6.0));
        assert_eq!(parse_replay_gain(" +3.5 dB "), Some(3.5));
        assert_eq!(parse_replay_gain("-6.00"), Some(-6.0));
        assert_eq!(parse_replay_gain("loud"), None);
        assert_eq!(parse_replay_gain("-120 dB"), None);

        let dir = tempfile::tempdir().expect("tempdir");
        let tagged = dir.path().join("tagged.wav");
        write_wav(&tagged, 0.1, 44_100, 440.0);
        let mut tag = Tag::new(TagType::Id3v2);
        assert!(tag.insert_text(ItemKey::ReplayGainTrackGain, "-6.00 dB".to_string()));
        tag.save_to_path(&tagged, WriteOptions::default())
            .expect("write replaygain tag");
        assert!(
            (track_replay_gain(&tagged).expect("tag") + 6.0).abs() < 1e-3,
            "the tag must be read back"
        );

        // User normalization and the tag add up before the dB -> linear step.
        let settings = AudioSettings {
            volume: 1.0,
            normalization_gain: Some(2.0),
            ..AudioSettings::default()
        };
        let gain = gain_for_with(&settings, -6.0);
        let expected = 10.0_f32.powf(-4.0 / 20.0);
        assert!((gain - expected).abs() < 1e-5, "gain {gain}");
        assert!(
            (gain_for_with(&settings, 0.0) - gain_for(&settings)).abs() < 1e-6,
            "untagged tracks keep the old behaviour"
        );

        let plain = dir.path().join("plain.wav");
        write_wav(&plain, 0.1, 44_100, 440.0);
        assert_eq!(track_replay_gain(&plain), None);
    }

    fn player_for_test(dir: &Path) -> (Player, Receiver<PlayerEvent>) {
        let paths = AppPaths::at(dir);
        let (_cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (event_tx, event_rx) = crossbeam_channel::unbounded();
        let player = Player::new(
            paths,
            AudioSettings::default(),
            EqSettings::default(),
            Box::new(PassthroughChain::new(SPECTRUM_BINS)),
            cmd_rx,
            event_tx,
            Arc::new(SharedOutput::new()),
        );
        (player, event_rx)
    }

    /// Complete audio bytes living at `song.wav.part`, with a finished
    /// `StreamProgress` that already announced `song.wav` as the final name.
    fn streaming_fixture(dir: &Path) -> (PathBuf, PathBuf, Arc<StreamProgress>) {
        let final_path = dir.join("song.wav");
        let part_path = dir.join("song.wav.part");
        write_wav(&part_path, 1.0, 44_100, 440.0);
        let len = std::fs::metadata(&part_path).expect("metadata").len();
        let progress = StreamProgress::new();
        progress.set_final_path(final_path.clone());
        progress.set_len(len);
        progress.finish();
        (final_path, part_path, progress)
    }

    #[test]
    fn loop_preload_survives_the_part_file_rename() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (final_path, part_path, progress) = streaming_fixture(dir.path());
        let (mut player, events) = player_for_test(dir.path());
        player.queue.set_repeat(RepeatMode::One);
        let track = Track::local(part_path.clone());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .expect("stream source");
        assert_eq!(
            player.queue.tracks()[0].path.as_deref(),
            Some(part_path.as_path()),
            "a streaming entry is queued under its growing .part path"
        );

        // The download finished and renamed the growing file to its cache name.
        std::fs::rename(&part_path, &final_path).expect("rename");
        assert!(!part_path.exists());

        // Even before `UpdateTrackPath` reaches the player, the loop preload
        // must open the stream through its announced final path.
        player.prepare_next().expect("prepare next");
        assert!(player.next.is_some(), "loop preload must not be blocked");
        let warnings: Vec<PlayerEvent> = events
            .try_iter()
            .filter(|event| matches!(event, PlayerEvent::Warning(_)))
            .collect();
        assert!(
            warnings.is_empty(),
            "unexpected preload warning: {warnings:?}"
        );
    }

    #[test]
    fn manual_next_in_repeat_one_advances_and_shutdown_exits_the_loop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("one.wav");
        let second = dir.path().join("two.wav");
        write_wav(&first, 0.5, 8_000, 440.0);
        write_wav(&second, 0.5, 8_000, 660.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![
            Track::local(first.clone()),
            Track::local(second.clone()),
        ]);
        player.queue.set_repeat(RepeatMode::One);
        player.queue.jump(0);
        player.start_current().expect("start");
        assert_eq!(player.queue.current_index(), Some(0));

        // A manual Next must advance even in 单曲循环.
        player.next_track().expect("next");
        assert_eq!(
            player.queue.current_index(),
            Some(1),
            "Next in repeat-one advances to the following entry"
        );
        assert_eq!(
            player.src.as_ref().map(|source| source.path()),
            Some(second.as_path())
        );

        // Shutdown makes handle() report true (so run() exits) and does not
        // leave the player waiting for the handle to be dropped.
        let stop = player.handle(Control::Command(PlayerCommand::Shutdown));
        assert!(stop, "Shutdown must break the player loop");
    }

    #[test]
    fn a_long_crossfade_is_not_clamped_to_the_ring_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("a.wav");
        let second = dir.path().join("b.wav");
        write_wav(&first, 3.0, 48_000, 440.0);
        write_wav(&second, 0.5, 48_000, 660.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.settings.crossfade_ms = 3_000;
        player.queue.replace(vec![
            Track::local(first.clone()),
            Track::local(second.clone()),
        ]);
        player.queue.jump(0);
        player.start_current().expect("start");
        player.prepare_next().expect("prepare next");
        assert!(player.next.is_some());
        player.maybe_start_crossfade().expect("start crossfade");
        let fade = player.crossfade.expect("crossfade in flight");
        assert!(
            fade.total > RING_FRAMES,
            "a 3 s fade at 48 kHz is 144 000 frames, got {}",
            fade.total
        );
    }

    #[test]
    fn stop_after_current_cancels_preload_and_stops_at_track_end() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.wav");
        let second = dir.path().join("second.wav");
        write_wav(&first, 0.2, 8_000, 440.0);
        write_wav(&second, 0.2, 8_000, 660.0);
        let (mut player, events) = player_for_test(dir.path());
        player
            .queue
            .replace(vec![Track::local(first), Track::local(second)]);
        player.queue.set_repeat(RepeatMode::All);
        player.queue.jump(0);
        player.start_current().expect("start");
        player.settings.crossfade_ms = 1_000;
        player.prepare_next().expect("prepare");
        assert!(player.next.is_some(), "baseline preloads the next entry");

        // Arming drops the preloaded next entry / any crossfade, and blocks a
        // later preload or fade.
        let _ = player.handle(Control::Command(PlayerCommand::SetStopAfterCurrent(true)));
        assert!(player.stop_after_current);
        assert!(player.next.is_none(), "preloaded next must be dropped");
        player.prepare_next().expect("prepare after arming");
        assert!(player.next.is_none(), "stop-after-current must not preload");
        player.maybe_start_crossfade().expect("fade after arming");
        assert!(
            player.crossfade.is_none(),
            "stop-after-current must not fade"
        );

        // Drain the current source: even in list-loop with a next entry, the
        // queue ends on the current track and emits Eof.
        let mut buffer = vec![0.0_f32; 512 * 2];
        loop {
            let got = player
                .src
                .as_mut()
                .expect("source")
                .read(512, &mut buffer)
                .expect("read");
            if got == 0 {
                break;
            }
        }
        player.check_end().expect("check end");
        let mut saw_eof = false;
        for event in events.try_iter() {
            if matches!(event, PlayerEvent::Eof) {
                saw_eof = true;
            }
        }
        assert!(saw_eof, "Eof must announce the stop");
        assert_eq!(player.state, PlaybackState::Stopped);
        assert_eq!(
            player.queue.current_index(),
            Some(0),
            "the queue must stay on the track that just ended"
        );
        assert!(!player.stop_after_current, "the flag is one-shot");
    }

    #[test]
    fn stop_after_current_can_be_toggled_off_again() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.wav");
        let second = dir.path().join("second.wav");
        write_wav(&first, 0.2, 8_000, 440.0);
        write_wav(&second, 0.2, 8_000, 660.0);
        let (mut player, _events) = player_for_test(dir.path());
        player
            .queue
            .replace(vec![Track::local(first), Track::local(second)]);
        player.queue.jump(0);
        player.start_current().expect("start");

        let _ = player.handle(Control::Command(PlayerCommand::SetStopAfterCurrent(true)));
        assert!(player.stop_after_current);
        player.prepare_next().expect("prepare while armed");
        assert!(player.next.is_none());
        let _ = player.handle(Control::Command(PlayerCommand::SetStopAfterCurrent(false)));
        assert!(!player.stop_after_current);
        player.prepare_next().expect("prepare after disarming");
        assert!(
            player.next.is_some(),
            "disarming restores normal preloading"
        );
    }

    #[test]
    fn a_failed_source_unloads_and_stops_the_player() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("ok.wav");
        write_wav(&first, 0.5, 8_000, 440.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![Track::local(first)]);
        player.queue.jump(0);
        player.start_current().expect("start");
        assert!(player.src.is_some());

        player.fail(&MError::Audio("decoder failed".to_string()));
        assert_eq!(player.state, PlaybackState::Stopped);
        assert!(player.src.is_none(), "the failing source must be unloaded");
        assert!(player.next.is_none());
        assert!(player.crossfade.is_none());
    }

    #[test]
    fn promoting_the_stream_path_updates_the_queue_for_the_next_loop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (final_path, part_path, progress) = streaming_fixture(dir.path());
        let (mut player, events) = player_for_test(dir.path());
        player.queue.set_repeat(RepeatMode::One);
        let track = Track::local(part_path.clone());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .expect("stream source");
        let _ = events.try_iter().count();

        std::fs::rename(&part_path, &final_path).expect("rename");
        player.update_track_path(part_path.clone(), final_path.clone());

        assert_eq!(
            player.queue.tracks()[0].path.as_deref(),
            Some(final_path.as_path()),
            "the queued entry must point at the renamed cache file"
        );
        assert_eq!(
            player.src.as_ref().map(|source| source.path()),
            Some(final_path.as_path()),
            "the playing source must report the final path too"
        );
        let queued = events
            .try_iter()
            .find_map(|event| match event {
                PlayerEvent::Queue(tracks) => Some(tracks),
                _ => None,
            })
            .expect("queue update event");
        assert_eq!(queued[0].path.as_deref(), Some(final_path.as_path()));

        player.prepare_next().expect("prepare next");
        assert!(player.next.is_some());
        assert!(
            events
                .try_iter()
                .all(|event| !matches!(event, PlayerEvent::Warning(_))),
            "the promoted loop preload must not warn"
        );
    }
}

#[cfg(test)]
mod v050_tests {
    use super::*;

    #[test]
    fn parameterised_fade_frame_counts_handle_zero_and_custom_ms() {
        assert_eq!(fade_frames_ms(48_000, 0), 0, "0 ms is an immediate step");
        assert_eq!(fade_frames_ms(0, 12), 1, "non-zero ms always has >=1 frame");
        assert_eq!(fade_frames_ms(48_000, 12), 576);
        assert_eq!(fade_frames_ms(48_000, 50), 2_400);
        assert_eq!(fade_frames_ms(44_100, 50), 2_205);

        let mut env = FadeEnvelope::new(2_400);
        for _ in 0..2_400 {
            env.next_value();
        }
        assert!(env.is_at_target());
        assert_eq!(env.value(), 1.0);
    }

    #[test]
    fn callback_uses_pause_and_start_fade_durations() {
        let frames = 48_000usize / 10; // 100 ms of constant frames
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(frames * 2 + 64);
        for _ in 0..frames {
            producer.push(1.0).expect("L");
            producer.push(-1.0).expect("R");
        }
        let shared = Arc::new(SharedOutput::new());
        shared.set_sample_rate(48_000);
        shared.set_gain(1.0);
        shared.set_start_fade_ms(0);
        shared.set_pause_fade_ms(50);
        let mut fill = build_callback(consumer, Arc::clone(&shared));

        // start_fade_ms = 0: a new track starts at full gain without a ramp.
        shared.open_gate(true);
        let mut block = vec![0.0_f32; 96];
        fill(&mut block);
        assert!(
            (block[0].abs() - 1.0).abs() < 1e-4,
            "immediate start fade should output full gain, got {}",
            block[0]
        );

        // pause_fade_ms = 50 ms at 48 kHz = 2400 frames: fade out is gradual and
        // reaches silence after that many frames, then the gate holds.
        let epoch = shared.close_gate();
        let mut big = vec![0.0_f32; 480]; // 240 frames per callback block
        let mut blocks = 0;
        let mut last = 1.0_f32;
        while !shared.gate_closed(epoch) && blocks < 30 {
            big.fill(0.0);
            fill(&mut big);
            for frame in 0..240 {
                let l = big[frame * 2];
                assert!(l.is_finite());
                assert!(l <= last + 1e-4, "fade-out must not rise");
                last = l;
            }
            let peak = big.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            if peak == 0.0 {
                break;
            }
            blocks += 1;
        }
        assert!(shared.gate_closed(epoch));
        assert!(
            (9..=12).contains(&blocks),
            "50 ms fade = 2400 frames ~= 10 blocks of 240 frames, got {blocks}"
        );

        // Resume uses pause_fade_ms again, not the immediate start fade.
        shared.open_gate(false);
        block.fill(0.0);
        fill(&mut block);
        let first = block[0].abs();
        assert!(
            first < 0.05,
            "resume must ramp from near silence, got {first}"
        );
        assert!(block[2].abs() > first, "resume must rise gradually");
    }

    #[test]
    fn transition_overlap_priorities_and_clamping() {
        let base = AudioSettings::default();
        assert_eq!(transition_overlap_ms(&base), 0, "crossfade default is off");
        let cross = AudioSettings {
            crossfade_ms: 1_500,
            ..base.clone()
        };
        assert_eq!(transition_overlap_ms(&cross), 1_500);
        let natural = AudioSettings {
            natural_transition: true,
            natural_transition_ms: 2_000,
            ..base.clone()
        };
        assert_eq!(transition_overlap_ms(&natural), 2_000);
        let natural_cross = AudioSettings {
            natural_transition: true,
            crossfade_ms: 800,
            natural_transition_ms: 2_000,
            ..base.clone()
        };
        assert_eq!(
            transition_overlap_ms(&natural_cross),
            800,
            "an explicit crossfade length takes precedence over naturalTransitionMs"
        );
        let clamped = AudioSettings {
            crossfade_ms: 99_000,
            ..base
        };
        assert_eq!(transition_overlap_ms(&clamped), MAX_TRANSITION_MS);
    }

    #[test]
    fn natural_mix_matches_equal_power_for_equal_energy_and_never_clips() {
        // Equal-energy constant tracks collapse to the plain equal-power curve.
        let mut ea = 0.0;
        let mut eb = 0.0;
        let mut started = false;
        let t = 0.5_f32;
        let (l, r) = mix_natural_frame(t, (0.5, 0.5), (0.5, 0.5), &mut ea, &mut eb, &mut started);
        let (o, i) = crossfade_gains(t);
        let want = 0.5 * o + 0.5 * i;
        assert!((l - want).abs() < 5e-3, "l {l} want {want}");
        assert!((r - want).abs() < 5e-3, "r {r} want {want}");

        // Correlated loud content that would sum above 1.0 is peak-guarded.
        for t in [0.1_f32, 0.25, 0.5, 0.75, 0.9] {
            let (l, r) =
                mix_natural_frame(t, (0.9, 0.9), (0.9, 0.9), &mut ea, &mut eb, &mut started);
            assert!(
                l.abs() <= 1.0 + 1e-6 && r.abs() <= 1.0 + 1e-6,
                "clipped at t={t}: {l},{r}"
            );
            assert!(l.is_finite() && r.is_finite());
        }
    }

    #[test]
    fn natural_mix_fades_quiet_tails_sooner_and_keeps_endpoints() {
        // Silent outgoing tail + loud incoming: effective progress advances so
        // the incoming track enters sooner than a plain equal-power ramp.
        let mut ea = 0.0;
        let mut eb = 0.0;
        let mut started = false;
        let t = 0.3_f32;
        let (l, _) = mix_natural_frame(t, (0.0, 0.0), (1.0, 0.0), &mut ea, &mut eb, &mut started);
        let (_, base_in) = crossfade_gains(t);
        assert!(
            l >= base_in - 1e-4,
            "expected >= equal-power incoming {base_in}, got {l}"
        );
        assert!(l <= 1.0 + 1e-6);
        // Start/end points stay anchored to outgoing/incoming.
        let mut ea2 = 1.0;
        let mut eb2 = 1.0;
        let mut started2 = true;
        let (start_l, _) = mix_natural_frame(
            0.0,
            (0.8, 0.0),
            (0.2, 0.0),
            &mut ea2,
            &mut eb2,
            &mut started2,
        );
        assert!(
            (start_l - 0.8).abs() < 1e-5,
            "start must be outgoing, got {start_l}"
        );
        let mut ea3 = 1.0;
        let mut eb3 = 1.0;
        let mut started3 = true;
        let (end_l, _) = mix_natural_frame(
            1.0,
            (0.8, 0.0),
            (0.2, 0.0),
            &mut ea3,
            &mut eb3,
            &mut started3,
        );
        assert!(
            (end_l - 0.2).abs() < 1e-5,
            "end must be incoming, got {end_l}"
        );
    }

    #[test]
    fn stream_starvation_covers_timeout_and_nonblocking_yield() {
        let timed = MError::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, "stall"));
        assert!(is_stream_starvation(&timed));
        assert!(is_stream_seek_retryable(&timed));
        let blocked = MError::Io(std::io::Error::new(std::io::ErrorKind::WouldBlock, "busy"));
        assert!(is_stream_starvation(&blocked));
        assert!(is_stream_seek_retryable(&blocked));
        let interrupted = MError::Io(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "interrupted",
        ));
        assert!(is_stream_seek_retryable(&interrupted));
        assert!(!is_stream_starvation(&MError::Decode("bad".to_string())));
        assert!(!is_stream_seek_retryable(&MError::Decode(
            "bad".to_string()
        )));
    }
}

#[cfg(test)]
mod v050_transition_integration_tests {
    use super::*;
    use mm_core::config::AudioSettings;

    fn player_for_test(dir: &Path) -> (Player, Receiver<PlayerEvent>) {
        let paths = AppPaths::at(dir);
        let (_cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (event_tx, event_rx) = crossbeam_channel::unbounded();
        let player = Player::new(
            paths,
            AudioSettings::default(),
            EqSettings::default(),
            Box::new(PassthroughChain::new(SPECTRUM_BINS)),
            cmd_rx,
            event_tx,
            Arc::new(SharedOutput::new()),
        );
        (player, event_rx)
    }

    fn tone_wav(path: &Path, seconds: f32, rate: u32, hz: f32) {
        let frames = (seconds * rate as f32) as u32;
        let channels = 2u16;
        let block_align = channels * 2;
        let data_len = frames * u32::from(block_align);
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * block_align as u32).to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for n in 0..frames {
            let t = n as f32 / rate as f32;
            let sample = ((std::f32::consts::TAU * hz * t).sin() * 0.5 * i16::MAX as f32) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, out).expect("write wav");
    }

    fn zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|w| (w[0] >= 0.0) != (w[1] >= 0.0))
            .count()
    }

    #[test]
    fn natural_transition_overlap_is_ordered_bounded_and_switches_tracks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("a.wav");
        let second = dir.path().join("b.wav");
        tone_wav(&first, 0.6, 48_000, 440.0);
        tone_wav(&second, 0.5, 48_000, 660.0);
        let (mut player, _events) = player_for_test(dir.path());
        player.settings.natural_transition = true;
        player.settings.natural_transition_ms = 200;
        player.settings.crossfade_ms = 0;
        player.settings.gapless = true;
        player.queue.replace(vec![
            Track::local(first.clone()),
            Track::local(second.clone()),
        ]);
        player.queue.jump(0);
        player.start_current().expect("start");
        player.prepare_next().expect("prepare next");
        assert!(
            player.next.is_some(),
            "natural transition must preload next"
        );
        // Move near the end (seek drops preloads) so the 200 ms natural overlap starts.
        player.seek_ms(430).expect("seek");
        player.prepare_next().expect("re-prepare next");
        assert!(player.next.is_some());
        player.maybe_start_crossfade().expect("start natural");
        let fade = player.crossfade.expect("natural crossfade in flight");
        assert!(fade.natural, "crossfade must carry the natural flag");
        let total = fade.total;
        assert!(
            total > 1_000 && total <= 200 * 48,
            "total overlap frames {total}"
        );

        let mut collected: Vec<f32> = Vec::with_capacity(total * 2);
        let mut buf = vec![0.0_f32; 512 * 2];
        for _ in 0..100 {
            if player.crossfade.is_none() {
                break;
            }
            let n = player.fill_block(512, &mut buf).expect("mix block");
            collected.extend_from_slice(&buf[..n * 2]);
        }
        assert!(player.crossfade.is_none(), "crossfade must finish");
        assert!(
            collected.len() / 2 >= total,
            "overlap produced {} frames, want at least {total}",
            collected.len() / 2
        );
        let collected = &collected[..total * 2];
        assert!(collected.iter().all(|s| s.is_finite()), "no NaN/Inf");
        let peak = collected.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(
            peak <= 1.0 + 1e-4,
            "natural overlap must not clip, peak {peak}"
        );
        // Track order: overlap begins with the outgoing 440 Hz tone and ends with
        // the incoming 660 Hz tone (zero-crossing rate rises).
        let frames = total;
        let window = (frames / 5).max(120);
        let left: Vec<f32> = collected[..window * 2].iter().step_by(2).copied().collect();
        let right: Vec<f32> = collected[(frames - window) * 2..]
            .iter()
            .step_by(2)
            .copied()
            .collect();
        let early_zc = zero_crossings(&left);
        let late_zc = zero_crossings(&right);
        assert!(
            late_zc > early_zc,
            "overlap must move from 440 Hz (early zc {early_zc}) to 660 Hz (late zc {late_zc})"
        );
        assert_eq!(
            player.queue.current_index(),
            Some(1),
            "must switch to next track"
        );
        assert_eq!(
            player.src.as_ref().map(|s| s.path()),
            Some(second.as_path())
        );
    }

    #[test]
    fn set_audio_settings_updates_transition_and_drops_stale_preload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("a.wav");
        let second = dir.path().join("b.wav");
        tone_wav(&first, 0.5, 48_000, 440.0);
        tone_wav(&second, 0.5, 48_000, 660.0);
        let (mut player, _events) = player_for_test(dir.path());
        player
            .queue
            .replace(vec![Track::local(first), Track::local(second)]);
        player.queue.jump(0);
        player.start_current().expect("start");
        player.prepare_next().expect("prepare");
        assert!(player.next.is_some());
        let next_settings = AudioSettings {
            natural_transition: true,
            natural_transition_ms: 1_500,
            start_fade_ms: 30,
            pause_fade_ms: 40,
            ..player.settings.clone()
        };
        player.set_audio_settings(next_settings).expect("settings");
        assert!(player.settings.natural_transition);
        assert_eq!(player.settings.natural_transition_ms, 1_500);
        assert_eq!(player.settings.start_fade_ms, 30);
        assert_eq!(player.settings.pause_fade_ms, 40);
        assert_eq!(player.shared.pause_fade_ms(), 40);
        assert_eq!(player.shared.start_fade_ms(), 30);
        assert!(
            player.next.is_none(),
            "changed transition settings drop stale preload"
        );
    }

    fn wav_bytes(seconds: f32, rate: u32, hz: f32) -> Vec<u8> {
        let frames = (seconds * rate as f32) as u32;
        let channels = 2u16;
        let block_align = channels * 2;
        let data_len = frames * u32::from(block_align);
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * block_align as u32).to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for n in 0..frames {
            let t = n as f32 / rate as f32;
            let sample = ((std::f32::consts::TAU * hz * t).sin() * 0.5 * i16::MAX as f32) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn append_from(path: &Path, all: &[u8], from: usize) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("append");
        file.write_all(&all[from..]).expect("append rest");
    }

    fn partial_stream(
        dir: &Path,
        name: &str,
        all: &[u8],
        published: usize,
    ) -> (Track, Arc<StreamProgress>, PathBuf) {
        let part = dir.join(name);
        std::fs::write(&part, &all[..published]).expect("write partial");
        let progress = StreamProgress::new();
        progress.set_len(published as u64);
        let track = Track::local(part.clone());
        (track, progress, part)
    }

    fn drain_to_waiting(source: &mut Source) {
        let mut scratch = Vec::new();
        for _ in 0..64 {
            match source.try_prefetch(64).expect("prefetch") {
                PrefetchOutcome::Ready { frames } => {
                    scratch.resize(frames * 2, 0.0);
                    assert_eq!(source.read_buffered(frames, &mut scratch), frames);
                }
                _ => break,
            }
        }
        assert_eq!(
            source.try_prefetch(64).expect("prefetch"),
            PrefetchOutcome::Waiting
        );
    }

    fn equal_power_mix(a: &[f32], b: &[f32], done: usize, total: usize) -> Vec<f32> {
        let frames = a.len() / 2;
        let mut out = vec![0.0_f32; frames * 2];
        for frame in 0..frames {
            let t = (done + frame) as f32 / total as f32;
            let (o, i) = crossfade_gains(t);
            out[frame * 2] = a[frame * 2] * o + b[frame * 2] * i;
            out[frame * 2 + 1] = a[frame * 2 + 1] * o + b[frame * 2 + 1] * i;
        }
        out
    }

    #[test]
    fn growing_stream_distinguishes_a_late_feeder_from_missing_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let all = wav_bytes(3.0, 48_000, 440.0);
        let published = 44 + 48_000 * 4 * 2;
        let (track, progress, part) = partial_stream(dir.path(), "busy.wav.part", &all, published);
        let (mut player, events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .unwrap();
        let (producer, consumer) = rtrb::RingBuffer::new(RING_FRAMES * 2);
        player.producer = Some(producer);
        let mut fill = build_callback(consumer, Arc::clone(&player.shared));
        player.tick().unwrap();
        assert_eq!(player.queued_frames(), 9_600);
        // A missed refill with two seconds already downloaded is a CPU underrun.
        let mut block = vec![0.0; 12_000 * 2];
        fill(&mut block);
        player.tick().unwrap();
        assert!(!player.stream_stalled);
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 1);
        assert_eq!(player.queued_frames(), 19_200);

        // Once the decoder catches the writer, more silence is expected.
        for _ in 0..12 {
            fill(&mut block);
            player.tick().unwrap();
        }
        assert!(player.stream_stalled);
        assert_eq!(player.queued_frames(), 0);
        assert_eq!(player.shared.underruns.load(Ordering::Relaxed), 1);
        assert_eq!(
            events
                .try_iter()
                .filter(|e| matches!(e, PlayerEvent::StreamStalled { .. }))
                .count(),
            1
        );
        append_from(&part, &all, published);
        progress.set_len(all.len() as u64);
        player.tick().unwrap();
        assert!(!player.stream_stalled);
        assert!(!player.shared.waiting_for_data.load(Ordering::Relaxed));
        assert_eq!(player.queued_frames(), 19_200);
    }

    #[test]
    fn streaming_seek_forward_yields_without_blocking_then_lands_exactly() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let all = wav_bytes(2.0, RATE, 440.0);
        let published = 20_044; // header + ~0.625 s
        let (track, progress, part) = partial_stream(dir.path(), "song.wav.part", &all, published);
        let (mut player, events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .expect("stream source");
        assert!(player.src.is_some());
        let _ = events.try_iter().collect::<Vec<_>>();

        player.seek_ms(1_500).expect("start seek");
        assert!(player.stream_seek_active());
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, PlayerEvent::StreamSeeking { target_ms: 1_500 })),
            "seeking must emit StreamSeeking and keep the clock frozen"
        );

        let started = std::time::Instant::now();
        let done = player.pump_stream_seek().expect("pump while starved");
        assert!(!done, "seek cannot finish before the bytes arrive");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "feeder seek slice must not block (took {:?})",
            started.elapsed()
        );
        assert!(
            player.stream_stalled,
            "starvation must be reported as a stall"
        );

        // Publish the rest of the download: the same incremental seek completes.
        append_from(&part, &all, published);
        progress.set_len(all.len() as u64);
        let mut finished = false;
        for _ in 0..2_000 {
            if player.pump_stream_seek().expect("pump with data") {
                finished = true;
                break;
            }
        }
        assert!(finished, "incremental seek must complete once bytes arrive");
        assert!(!player.stream_seek_active());
        assert!(!player.stream_stalled, "completion clears the stall flag");
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 1_500).abs() <= 5,
            "decoder landed at {position} ms, want 1500"
        );
        let mut block = vec![0.0_f32; 512 * 2];
        let produced = player
            .fill_block(256, &mut block)
            .expect("produce after seek");
        assert_eq!(produced, 256, "audio must continue from the seek target");
        assert!(block.iter().all(|s| s.is_finite()));

        // Once the download finished the stream is seekable synchronously.
        progress.finish();
        let _ = events.try_iter().collect::<Vec<_>>();
        player.seek_ms(1_200).expect("sync seek on finished stream");
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 1_200).abs() <= 5,
            "finished stream sync seek landed at {position} ms"
        );
        assert!(
            events.try_iter().any(|event| matches!(
                event,
                PlayerEvent::Position {
                    position_ms: 1_200,
                    ..
                }
            )),
            "finished stream seek reports the new position immediately"
        );
    }

    #[test]
    fn streaming_seek_backward_restarts_from_zero_and_plays() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let all = wav_bytes(2.0, RATE, 440.0);
        // Full bytes published but the download is still "running" so the source
        // keeps its non-blocking streaming semantics.
        let (track, progress, _part) = partial_stream(dir.path(), "song.wav.part", &all, all.len());
        let (mut player, events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .expect("stream source");
        let _ = events.try_iter().collect::<Vec<_>>();

        player.seek_ms(1_500).expect("forward seek");
        for _ in 0..2_000 {
            if player.pump_stream_seek().expect("forward pump") {
                break;
            }
        }
        assert!(!player.stream_seek_active());
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 1_500).abs() <= 5,
            "forward at {position}"
        );

        // Seeking backwards takes the Restart path (fresh non-blocking source from 0).
        player.seek_ms(300).expect("backward seek");
        assert!(player.stream_seek_active());
        let mut finished = false;
        for _ in 0..2_000 {
            if player.pump_stream_seek().expect("restart pump") {
                finished = true;
                break;
            }
        }
        assert!(finished, "restart seek must complete without error");
        assert!(!player.stream_seek_active());
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 300).abs() <= 5,
            "restart seek landed at {position} ms, want 300"
        );
        let mut block = vec![0.0_f32; 512 * 2];
        let produced = player
            .fill_block(256, &mut block)
            .expect("produce after restart");
        assert_eq!(produced, 256, "restart seek must keep playing");
        assert!(block.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn seeking_again_during_a_pending_stream_seek_cancels_the_old_target() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let all = wav_bytes(2.0, RATE, 440.0);
        let published = 20_044; // ~0.625 s published
        let (track, progress, _part) = partial_stream(dir.path(), "song.wav.part", &all, published);
        let (mut player, _events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), None)
            .expect("stream source");

        // First seek forward beyond the published bytes, then immediately seek back.
        player.seek_ms(1_500).expect("forward seek");
        assert!(player.pump_stream_seek().is_ok());
        assert!(player.stream_seek_active());
        player.seek_ms(300).expect("second seek cancels the first");
        let mut finished = false;
        for _ in 0..2_000 {
            if player.pump_stream_seek().expect("pump restart") {
                finished = true;
                break;
            }
        }
        assert!(finished, "the newer restart seek completes");
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 300).abs() <= 5,
            "the cancelled 1500 ms target must not win: landed at {position}"
        );
        let mut block = vec![0.0_f32; 512 * 2];
        assert_eq!(player.fill_block(128, &mut block).expect("fill"), 128);
    }

    #[test]
    fn initial_seek_on_load_stream_uses_deferred_path_or_sync_seek() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let all = wav_bytes(2.0, RATE, 440.0);

        // Unfinished stream: initial seek is deferred through StreamSeeking.
        let (track, progress, _part) =
            partial_stream(dir.path(), "unfinished.wav.part", &all, all.len());
        let (mut player, events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), Some(500))
            .expect("load stream with seek");
        assert!(
            events
                .try_iter()
                .any(|event| matches!(event, PlayerEvent::StreamSeeking { target_ms: 500 })),
            "initial seek on an unfinished stream is deferred"
        );
        assert!(player.stream_seek_active());
        for _ in 0..2_000 {
            if player.pump_stream_seek().expect("pump initial seek") {
                break;
            }
        }
        assert!(!player.stream_seek_active());
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 500).abs() <= 5,
            "initial seek at {position}"
        );

        // Finished stream: initial seek is applied synchronously before playback.
        let (track, progress, _part) =
            partial_stream(dir.path(), "finished.wav.part", &all, all.len());
        progress.finish();
        let (mut player, events) = player_for_test(dir.path());
        player
            .load_stream(track, Arc::clone(&progress), Some(500))
            .expect("load finished stream with seek");
        assert!(!player.stream_seek_active());
        let position = player.src.as_ref().expect("src").decoder.position_ms();
        assert!(
            (position as i64 - 500).abs() <= 5,
            "sync initial seek at {position}"
        );
        assert!(
            events.try_iter().any(|event| matches!(
                event,
                PlayerEvent::Position {
                    position_ms: 500,
                    ..
                }
            )),
            "finished stream initial seek reports Position 500"
        );
    }

    #[test]
    fn try_prefetch_reports_waiting_without_blocking_and_resumes() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let all = wav_bytes(1.0, RATE, 440.0);
        // One WAV packet is 1152 frames; publish exactly one packet.
        let published = 44 + 1_152 * 4;
        let (track, progress, part) =
            partial_stream(dir.path(), "prefetch.wav.part", &all, published);
        let mut source =
            Source::new_stream_nonblocking(&part, &track, RATE, 1.0, Arc::clone(&progress))
                .expect("non-blocking stream source");

        let started = std::time::Instant::now();
        let outcome = source.try_prefetch(1_024).expect("prefetch");
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "try_prefetch must not block"
        );
        assert_eq!(outcome, PrefetchOutcome::Ready { frames: 1_024 });
        let mut buf = vec![0.0_f32; 1_024 * 2];
        assert_eq!(source.read_buffered(1_024, &mut buf), 1_024);
        assert!(buf.iter().any(|s| s.abs() > 0.0));

        // The rest of the decoded packet is still readable, then the stream runs dry.
        assert_eq!(
            source.try_prefetch(1_024).expect("remaining packet"),
            PrefetchOutcome::Ready { frames: 128 }
        );
        let mut rest = vec![0.0_f32; 128 * 2];
        assert_eq!(source.read_buffered(128, &mut rest), 128);

        let started = std::time::Instant::now();
        assert_eq!(
            source.try_prefetch(1_024).expect("starved prefetch"),
            PrefetchOutcome::Waiting
        );
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "waiting prefetch yields immediately"
        );

        // More bytes arrive: the buffered frames continue without loss.
        append_from(&part, &all, published);
        progress.set_len(all.len() as u64);
        progress.finish();
        assert_eq!(
            source.try_prefetch(256).expect("prefetch after data"),
            PrefetchOutcome::Ready { frames: 256 }
        );
    }

    #[test]
    fn crossfade_incoming_waiting_does_not_consume_outgoing_or_advance_fade() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("out.wav");
        let all_in = wav_bytes(1.0, RATE, 660.0);
        std::fs::write(&out_path, wav_bytes(1.0, RATE, 440.0)).expect("write out");
        let published = 44 + 100 * 4;
        let (in_track, progress, in_part) =
            partial_stream(dir.path(), "in.wav.part", &all_in, published);
        let (mut player, events) = player_for_test(dir.path());
        player
            .queue
            .replace(vec![Track::local(out_path.clone()), in_track.clone()]);
        player.queue.jump(0);
        player.start_current().expect("start outgoing");

        let mut incoming = Source::new_stream_nonblocking(
            &in_part,
            &in_track,
            player.device_rate,
            player.speed,
            Arc::clone(&progress),
        )
        .expect("incoming stream");
        drain_to_waiting(&mut incoming);
        player.next = Some(incoming);
        player.next_index = Some(1);
        player.crossfade = Some(Crossfade {
            done: 0,
            total: 1_000,
            natural: false,
            env_a: 0.0,
            env_b: 0.0,
            env_started: false,
        });

        // Prefetch the outgoing side and remember how much is buffered.
        player
            .src
            .as_mut()
            .expect("src")
            .try_prefetch(512)
            .expect("prefetch outgoing");
        let buffered_before = player.src.as_ref().expect("src").buffered_frames();
        let offset_before = player.src.as_ref().expect("src").offset;
        assert!(buffered_before >= 512);

        let mut out = vec![0.0_f32; 512 * 2];
        let n = player.mix_crossfade(512, &mut out).expect("waiting mix");
        assert_eq!(n, 0, "starved incoming must not produce a partial mix");
        assert_eq!(
            player.crossfade.expect("crossfade stays armed").done,
            0,
            "fade clock must not advance while waiting"
        );
        let src = player.src.as_ref().expect("src");
        assert_eq!(
            src.buffered_frames(),
            buffered_before,
            "outgoing not consumed"
        );
        assert_eq!(src.offset, offset_before, "outgoing read cursor unchanged");
        assert!(
            player.stream_stalled,
            "waiting streaming side notes a stall"
        );

        // A second waiting round must not spam StreamStalled.
        let n = player
            .mix_crossfade(512, &mut out)
            .expect("waiting mix again");
        assert_eq!(n, 0);
        let stalls = events
            .try_iter()
            .filter(|event| matches!(event, PlayerEvent::StreamStalled { .. }))
            .count();
        assert_eq!(stalls, 1, "stall notification is deduplicated");

        // Publish the rest: the mix now proceeds and clears the stall.
        append_from(&in_part, &all_in, published);
        progress.set_len(all_in.len() as u64);
        progress.finish();
        let n = player.mix_crossfade(512, &mut out).expect("mix after data");
        assert_eq!(n, 512);
        assert_eq!(player.crossfade.expect("armed").done, 512);
        assert!(
            !player.stream_stalled,
            "producing frames clears the stall flag"
        );
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(out.iter().any(|s| s.abs() > 0.0));
    }

    #[test]
    fn crossfade_outgoing_eof_contributes_silence_and_mixes_incoming() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("tiny.wav");
        let in_path = dir.path().join("in.wav");
        std::fs::write(&out_path, wav_bytes(0.02, RATE, 440.0)).expect("write tiny");
        std::fs::write(&in_path, wav_bytes(1.0, RATE, 660.0)).expect("write in");

        for natural in [false, true] {
            let mut outgoing =
                Source::new(&Track::local(out_path.clone()), RATE, 1.0).expect("outgoing source");
            // Drain the tiny outgoing track completely so it is truly EOF.
            let mut scratch = Vec::new();
            for _ in 0..64 {
                match outgoing.try_prefetch(512).expect("drain outgoing") {
                    PrefetchOutcome::Ready { frames } => {
                        scratch.resize(frames * 2, 0.0);
                        outgoing.read_buffered(frames, &mut scratch);
                    }
                    PrefetchOutcome::Eof => break,
                    PrefetchOutcome::Waiting => panic!("local source cannot wait"),
                }
            }
            assert!(outgoing.exhausted(), "outgoing must be EOF with no frames");
            assert_eq!(outgoing.buffered_frames(), 0);

            let mut incoming =
                Source::new(&Track::local(in_path.clone()), RATE, 1.0).expect("incoming source");
            // Reference frames for the same incoming stream.
            let mut reference_source =
                Source::new(&Track::local(in_path.clone()), RATE, 1.0).expect("reference source");
            let mut b_ref = vec![0.0_f32; 256 * 2];
            match reference_source.try_prefetch(256).expect("ref prefetch") {
                PrefetchOutcome::Ready { frames } => {
                    assert!(frames >= 256);
                    reference_source.read_buffered(256, &mut b_ref);
                }
                other => panic!("unexpected ref outcome {other:?}"),
            }
            let _ = incoming.try_prefetch(256);

            let (mut player, _events) = player_for_test(dir.path());
            player.queue.replace(vec![
                Track::local(out_path.clone()),
                Track::local(in_path.clone()),
            ]);
            player.queue.jump(0);
            player.src = Some(outgoing);
            player.next = Some(incoming);
            player.next_index = Some(1);
            let done = 250;
            let total = 1_000;
            player.crossfade = Some(Crossfade {
                done,
                total,
                natural,
                env_a: 0.0,
                env_b: 0.0,
                env_started: false,
            });
            let mut out = vec![0.0_f32; 256 * 2];
            let n = player
                .mix_crossfade(256, &mut out)
                .expect("eof outgoing mix");
            assert_eq!(n, 256, "incoming frames must drive the mix");
            assert_eq!(player.crossfade.expect("armed").done, done + 256);

            if natural {
                let mut env_a = 0.0;
                let mut env_b = 0.0;
                let mut env_started = false;
                for frame in 0..n {
                    let t = (done + frame) as f32 / total as f32;
                    let (l, r) = mix_natural_frame(
                        t,
                        (0.0, 0.0),
                        (b_ref[frame * 2], b_ref[frame * 2 + 1]),
                        &mut env_a,
                        &mut env_b,
                        &mut env_started,
                    );
                    assert!(
                        (out[frame * 2] - l).abs() < 1e-5 && (out[frame * 2 + 1] - r).abs() < 1e-5,
                        "natural outgoing-EOF sample mismatch at frame {frame}"
                    );
                }
            } else {
                let expected = equal_power_mix(&vec![0.0; 256 * 2], &b_ref, done, total);
                for (got, want) in out.iter().zip(&expected) {
                    assert!(
                        (got - want).abs() < 1e-5,
                        "outgoing EOF must contribute silence: got {got}, want {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn crossfade_incoming_eof_contributes_silence_and_mixes_outgoing() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("out.wav");
        let in_path = dir.path().join("tiny.wav");
        std::fs::write(&out_path, wav_bytes(1.0, RATE, 440.0)).expect("write out");
        std::fs::write(&in_path, wav_bytes(0.02, RATE, 660.0)).expect("write tiny");

        let mut outgoing =
            Source::new(&Track::local(out_path.clone()), RATE, 1.0).expect("outgoing source");
        let mut a_ref = vec![0.0_f32; 256 * 2];
        match outgoing.try_prefetch(256).expect("prefetch outgoing") {
            PrefetchOutcome::Ready { frames } => {
                assert!(frames >= 256);
                outgoing.read_buffered(256, &mut a_ref);
            }
            other => panic!("unexpected outcome {other:?}"),
        }

        let mut incoming =
            Source::new(&Track::local(in_path.clone()), RATE, 1.0).expect("incoming source");
        let mut scratch = Vec::new();
        for _ in 0..64 {
            match incoming.try_prefetch(512).expect("drain incoming") {
                PrefetchOutcome::Ready { frames } => {
                    scratch.resize(frames * 2, 0.0);
                    incoming.read_buffered(frames, &mut scratch);
                }
                PrefetchOutcome::Eof => break,
                PrefetchOutcome::Waiting => panic!("local source cannot wait"),
            }
        }
        assert!(incoming.exhausted());

        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![
            Track::local(out_path.clone()),
            Track::local(in_path.clone()),
        ]);
        player.queue.jump(0);
        // The player's outgoing source is a fresh copy; seed its buffer so its
        // frames match `a_ref` (both decode the same file deterministically).
        let mut player_out = Source::new(&Track::local(out_path), RATE, 1.0).expect("player out");
        let _ = player_out.try_prefetch(256);
        player.src = Some(player_out);
        player.next = Some(incoming);
        player.next_index = Some(1);
        let total = 1_000;
        player.crossfade = Some(Crossfade {
            done: 0,
            total,
            natural: false,
            env_a: 0.0,
            env_b: 0.0,
            env_started: false,
        });
        let mut out = vec![0.0_f32; 256 * 2];
        let n = player
            .mix_crossfade(256, &mut out)
            .expect("eof incoming mix");
        assert_eq!(n, 256, "outgoing frames must drive the mix");
        assert_eq!(player.crossfade.expect("armed").done, 256);
        let expected = equal_power_mix(&a_ref, &vec![0.0; 256 * 2], 0, total);
        for (got, want) in out.iter().zip(&expected) {
            assert!(
                (got - want).abs() < 1e-5,
                "incoming EOF must contribute silence: got {got}, want {want}"
            );
        }
    }

    #[test]
    fn crossfade_partial_buffers_mix_min_available_and_continue() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("out.wav");
        let in_path = dir.path().join("short.wav");
        std::fs::write(&out_path, wav_bytes(1.0, RATE, 440.0)).expect("write out");
        // 1300 frames = 1152 (first packet) + 148 (second packet).
        std::fs::write(&in_path, wav_bytes(1_300.0 / RATE as f32, RATE, 660.0))
            .expect("write short");

        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![
            Track::local(out_path.clone()),
            Track::local(in_path.clone()),
        ]);
        player.queue.jump(0);
        let outgoing =
            Source::new(&Track::local(out_path.clone()), RATE, 1.0).expect("outgoing source");
        player.src = Some(outgoing);

        // Prepare the incoming source so exactly 276 frames remain buffered
        // (fewer than the 512-frame mix limit): 1152 + 148 - 1024 = 276.
        let mut incoming =
            Source::new(&Track::local(in_path.clone()), RATE, 1.0).expect("incoming source");
        let mut scratch = vec![0.0_f32; 1_024 * 2];
        match incoming.try_prefetch(1_024).expect("prime incoming") {
            PrefetchOutcome::Ready { frames } => assert_eq!(frames, 1_024),
            other => panic!("unexpected prime outcome {other:?}"),
        }
        assert_eq!(incoming.read_buffered(1_024, &mut scratch), 1_024);
        match incoming.try_prefetch(1_024).expect("tail incoming") {
            PrefetchOutcome::Ready { frames } => assert_eq!(frames, 276),
            other => panic!("unexpected tail outcome {other:?}"),
        }

        // Reference frames from fresh sources at the same device rate.
        let mut a_ref = vec![0.0_f32; 276 * 2];
        let mut a_source =
            Source::new(&Track::local(out_path.clone()), RATE, 1.0).expect("ref outgoing");
        match a_source.try_prefetch(276).expect("ref prefetch") {
            PrefetchOutcome::Ready { frames } => {
                assert!(frames >= 276);
                a_source.read_buffered(276, &mut a_ref);
            }
            other => panic!("unexpected ref outcome {other:?}"),
        }
        let mut b_ref = vec![0.0_f32; 276 * 2];
        let mut b_source =
            Source::new(&Track::local(in_path.clone()), RATE, 1.0).expect("ref incoming");
        let _ = b_source.try_prefetch(1_024).expect("ref prime");
        let mut scratch2 = vec![0.0_f32; 1_024 * 2];
        assert_eq!(b_source.read_buffered(1_024, &mut scratch2), 1_024);
        match b_source.try_prefetch(1_024).expect("ref tail") {
            PrefetchOutcome::Ready { frames } => assert_eq!(frames, 276),
            other => panic!("unexpected ref tail outcome {other:?}"),
        }
        assert_eq!(b_source.read_buffered(276, &mut b_ref), 276);

        player.next = Some(incoming);
        player.next_index = Some(1);
        let total = 5_000;
        player.crossfade = Some(Crossfade {
            done: 0,
            total,
            natural: false,
            env_a: 0.0,
            env_b: 0.0,
            env_started: false,
        });

        let mut out = vec![0.0_f32; 512 * 2];
        let n = player
            .mix_crossfade(512, &mut out)
            .expect("partial buffer mix");
        assert_eq!(n, 276, "must mix the available frames, not wait for limit");
        assert_eq!(player.crossfade.expect("armed").done, 276);
        let expected = equal_power_mix(&a_ref, &b_ref, 0, total);
        for (got, want) in out[..276 * 2].iter().zip(&expected) {
            assert!(
                (got - want).abs() < 1e-5,
                "partial-buffer overlap mismatch: got {got}, want {want}"
            );
        }

        // The incoming side is now exhausted; the outgoing side continues alone.
        let n = player
            .mix_crossfade(512, &mut out)
            .expect("continuation mix");
        assert_eq!(n, 512);
        assert_eq!(player.crossfade.expect("armed").done, 276 + 512);
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn crossfade_seek_cancels_fade_and_drops_preloaded_frames() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let a_path = dir.path().join("a.wav");
        let b_path = dir.path().join("b.wav");
        std::fs::write(&a_path, wav_bytes(1.0, RATE, 440.0)).expect("write a");
        std::fs::write(&b_path, wav_bytes(1.0, RATE, 660.0)).expect("write b");
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![
            Track::local(a_path.clone()),
            Track::local(b_path.clone()),
        ]);
        player.queue.jump(0);
        player.start_current().expect("start");
        player.prepare_next().expect("prepare next");
        assert!(player.next.is_some());
        let _ = player.next.as_mut().expect("next").try_prefetch(256);
        assert!(player.next.as_ref().expect("next").buffered_frames() > 0);
        player.crossfade = Some(Crossfade {
            done: 100,
            total: 1_000,
            natural: false,
            env_a: 0.0,
            env_b: 0.0,
            env_started: false,
        });
        let _ = player.src.as_mut().expect("src").try_prefetch(256);

        player.seek_ms(200).expect("seek cancels crossfade");
        assert!(player.crossfade.is_none(), "crossfade must be cancelled");
        assert!(
            player.next.is_none(),
            "preloaded incoming source is dropped"
        );
        assert!(player.next_index.is_none());
        let src = player.src.as_ref().expect("src");
        assert_eq!(
            src.buffered_frames(),
            0,
            "pre-seek buffered frames must be discarded"
        );
        assert_eq!(src.offset, 0);
        assert!(!src.is_seeking());
        let mut block = vec![0.0_f32; 256 * 2];
        let produced = player.fill_block(128, &mut block).expect("play after seek");
        assert_eq!(produced, 128);
        assert!(block.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn stop_after_queue_stops_at_pass_end_in_all_repeat_modes_and_emits_one_eof() {
        const RATE: u32 = 8_000;
        for repeat in [RepeatMode::Off, RepeatMode::All, RepeatMode::One] {
            let dir = tempfile::tempdir().expect("tempdir");
            let first = dir.path().join("one.wav");
            let second = dir.path().join("two.wav");
            std::fs::write(&first, wav_bytes(0.05, RATE, 440.0)).expect("write one");
            std::fs::write(&second, wav_bytes(0.05, RATE, 660.0)).expect("write two");
            let (mut player, events) = player_for_test(dir.path());
            player.queue.replace(vec![
                Track::local(first.clone()),
                Track::local(second.clone()),
            ]);
            player.queue.set_repeat(repeat);
            player.queue.jump(0);
            player.start_current().expect("start");
            player.queue.set_stop_after_queue(true);

            let mut block = vec![0.0_f32; 512 * 2];
            for _ in 0..2_000 {
                if player.state == PlaybackState::Stopped {
                    break;
                }
                let _ = player.fill_block(512, &mut block).expect("fill");
                player.check_end().expect("check end");
            }
            assert_eq!(
                player.state,
                PlaybackState::Stopped,
                "queue must stop at the end in {repeat:?}"
            );
            assert_eq!(
                player.queue.repeat(),
                repeat,
                "stop-after-queue must not rewrite the repeat mode"
            );
            let eofs = events
                .try_iter()
                .filter(|event| matches!(event, PlayerEvent::Eof))
                .count();
            assert_eq!(eofs, 1, "Eof must be emitted exactly once in {repeat:?}");
            if repeat == RepeatMode::One {
                assert_eq!(player.queue.current_index(), Some(0));
            } else {
                assert_eq!(player.queue.current_index(), Some(1));
            }
        }
    }

    #[test]
    fn stop_after_queue_disabled_restores_repeat_all_wrapping() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("one.wav");
        let second = dir.path().join("two.wav");
        std::fs::write(&first, wav_bytes(0.05, RATE, 440.0)).expect("write one");
        std::fs::write(&second, wav_bytes(0.05, RATE, 660.0)).expect("write two");
        let (mut player, _events) = player_for_test(dir.path());
        player.queue.replace(vec![
            Track::local(first.clone()),
            Track::local(second.clone()),
        ]);
        player.queue.set_repeat(RepeatMode::All);
        player.queue.jump(1);
        player.queue.set_stop_after_queue(true);
        player.prepare_next().expect("prepare with stop armed");
        assert!(
            player.next.is_none(),
            "stop-after-queue must not preload past the end of the pass"
        );
        player.queue.set_stop_after_queue(false);
        player.prepare_next().expect("prepare with stop cleared");
        assert_eq!(player.next_index, Some(0), "repeat-all wraps again");
    }
}
