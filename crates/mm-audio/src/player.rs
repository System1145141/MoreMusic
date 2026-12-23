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
//! the realtime path stays safe. The DSP chain runs on the player thread (`200 ms` ahead of the
//! audible position), which keeps the callback free of 31 cascaded biquads and FFT work while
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
//! has already produced, so the reported position always matches what the user hears (the ring
//! buffer is `200` ms deep). `base_ms` + frames since `base_played` scaled by speed gives the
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

use crate::decode::Decoder;
use crate::device::{self, OutputConfig, OutputStream};
use crate::dsp::{AudioChain, PassthroughChain, SPECTRUM_BINS};
use crate::queue::Queue;
use crate::reference::{self, SpectrumAverage};
use crate::resample::{MAX_SPEED, MIN_SPEED, Resampler};
use crate::stream_source::StreamProgress;

/// Stereo frames the ring buffer holds (about 1 s at 96 kHz, 0.5 s at 192 kHz).
const RING_FRAMES: usize = 96_000;
/// Frames produced per pump iteration.
const BLOCK_FRAMES: usize = 512;
/// How much audio the feeder keeps queued, in milliseconds.
const TARGET_MS: u64 = 200;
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
/// How long to wait for the callback to acknowledge a flush before assuming it is dead.
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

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

/// Convert device frames into elapsed track milliseconds at playback `speed`.
///
/// At `speed = 2.0` a track advances twice as fast as the device clock, because the resampler
/// consumes source frames twice as quickly.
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
    /// Set while the current source is a download that has not finished yet.
    ///
    /// A callback that runs dry because the file simply has not arrived yet is expected, not a
    /// fault, so those short reads are not counted as underruns.
    waiting_for_data: AtomicBool,
    /// Flush epoch requested by the player thread.
    flush_seq: AtomicU64,
    /// Highest flush epoch the callback has applied.
    flush_ack: AtomicU64,
    /// Set by the CPAL error callback when the stream breaks (device unplugged, exclusive grab).
    stream_lost: AtomicBool,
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
    /// Replace the queue with one track backed by a growing file and start playing it.
    LoadStream {
        /// The queue entry to play.
        track: Track,
        /// Download progress of the file behind `track`.
        progress: Arc<StreamProgress>,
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
    pub fn load_stream(&self, track: Track, progress: Arc<StreamProgress>) -> bool {
        self.tx
            .send(Control::LoadStream { track, progress })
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

    /// Set the playback rate (0.1..=5.0, changes pitch like the reference app).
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

/// One playable file: a decoder feeding a resampler into device-rate stereo frames.
struct Source {
    decoder: Decoder,
    resampler: Resampler,
    /// Device-rate interleaved stereo frames produced but not yet queued.
    pending: Vec<f32>,
    /// Read cursor into `pending` (in samples).
    offset: usize,
    /// Scratch for decoded source frames.
    raw: Vec<f32>,
    /// True once the decoder reported end of stream.
    eof: bool,
    /// True once [`Resampler::flush`] has handed over the filter tail.
    tail_flushed: bool,
    /// Track duration in milliseconds (container value, else the queue entry's).
    duration_ms: u64,
    /// ReplayGain pre-gain from the file's tags, in dB (0 when untagged).
    replay_gain_db: f32,
    /// Download progress when this source plays a file that is still being written.
    stream: Option<Arc<StreamProgress>>,
    /// The file this source plays.
    path: PathBuf,
}

impl Source {
    /// Open `track` and prepare a resampler into `device_rate`.
    fn new(track: &Track, device_rate: u32, speed: f32) -> MResult<Self> {
        let decoder = Decoder::open_track(track)?;
        Self::from_decoder(track, device_rate, speed, decoder, None)
    }

    /// Open `track` from a file the download thread is still writing.
    fn new_stream(
        track: &Track,
        device_rate: u32,
        speed: f32,
        progress: Arc<StreamProgress>,
    ) -> MResult<Self> {
        let path = track.path.as_deref().ok_or_else(|| {
            MError::Unsupported(format!("track {} has no local file", track.title))
        })?;
        let mut decoder = Decoder::open_stream(path, Arc::clone(&progress))?;
        decoder.apply_track_hints(track);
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
        let in_rate = decoder.sample_rate().max(8_000);
        let mut resampler = Resampler::new(in_rate, device_rate, 2)?;
        if (speed - 1.0).abs() > f32::EPSILON {
            resampler.set_speed(speed)?;
        }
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
            resampler,
            pending: Vec::new(),
            offset: 0,
            raw: Vec::new(),
            eof: false,
            tail_flushed: false,
            duration_ms,
            replay_gain_db,
            stream,
            path: track.path.clone().unwrap_or_default(),
        })
    }

    /// True while this source is waiting for bytes the download has not delivered yet.
    fn is_waiting_for_data(&self) -> bool {
        self.stream
            .as_ref()
            .is_some_and(|progress| !progress.is_done())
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
        self.eof && self.buffered_frames() == 0
    }

    /// Decode and resample until `frames` frames are buffered or the file ends.
    fn ensure(&mut self, frames: usize) -> MResult<()> {
        let target = frames.max(DECODE_FRAMES);
        let mut guard = 0;
        while self.buffered_frames() < target && !self.eof {
            guard += 1;
            if guard > 4_096 {
                break;
            }
            self.raw.clear();
            let got = self.decoder.read(&mut self.raw)?;
            if got == 0 {
                self.eof = true;
                self.flush_tail();
                break;
            }
            let produced = self.resampler.process(&self.raw);
            self.pending.extend_from_slice(&produced);
        }
        Ok(())
    }

    /// Hand over the resampler's buffered tail once the decoder hit end of stream.
    ///
    /// `rubato` keeps the last partial chunk (up to one `CHUNK_FRAMES` of source
    /// audio, about 10.7 ms at 44.1 → 48 kHz); without this the end of every
    /// resampled track is cut short and gapless playback loses that slice.
    fn flush_tail(&mut self) {
        if self.tail_flushed {
            return;
        }
        self.tail_flushed = true;
        let tail = self.resampler.flush();
        if !tail.is_empty() {
            self.pending.extend_from_slice(&tail);
        }
    }

    /// Read up to `want` frames into `out` (interleaved stereo). Returns the frames written.
    fn read(&mut self, want: usize, out: &mut [f32]) -> MResult<usize> {
        let want = want.min(out.len() / 2);
        if want == 0 {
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

    /// Seek to `ms` of the source.
    fn seek(&mut self, ms: u64) -> MResult<()> {
        self.decoder.seek(ms)?;
        self.resampler.reset();
        self.pending.clear();
        self.offset = 0;
        self.eof = false;
        self.tail_flushed = false;
        Ok(())
    }

    /// Apply a new playback speed.
    fn set_speed(&mut self, speed: f32) -> MResult<()> {
        self.resampler.set_speed(speed)
    }
}

/// An in-progress equal-power crossfade.
#[derive(Debug, Clone, Copy)]
struct Crossfade {
    /// Frames mixed so far.
    done: usize,
    /// Total frames in the fade.
    total: usize,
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
    /// One-shot "stop after the current track" armed from the sleep-timer UI.
    stop_after_current: bool,
    state: PlaybackState,
    speed: f32,
    base_ms: f64,
    base_played: u64,
    pending_device: Option<String>,
    flush_started: Option<Instant>,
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
        shared.muted.store(false, Ordering::Relaxed);
        Self {
            paths,
            settings,
            eq,
            queue: Queue::new(),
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
            stop_after_current: false,
            state: PlaybackState::Stopped,
            speed: 1.0,
            base_ms: 0.0,
            base_played: 0,
            pending_device: None,
            flush_started: None,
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
        let _ = self.events.send(event);
    }

    /// Report a fatal error and stop.
    ///
    /// Pause the stream and unload the source like `stop()`, otherwise the
    /// queued audio kept playing after a decode error while the UI said
    /// stopped, and Play re-entered the same erroring source.
    fn fail(&mut self, err: &MError) {
        self.state = PlaybackState::Stopped;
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
        self.emit(PlayerEvent::Error(err.to_string()));
        self.emit(PlayerEvent::State(PlaybackState::Stopped));
    }

    /// Stop the stream and release the device.
    fn finish(&mut self) {
        self.state = PlaybackState::Stopped;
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
        // A stream that has not finished can legitimately leave the ring empty: the callback must
        // not count those short reads as underruns (see `SharedOutput::waiting_for_data`).
        self.shared.waiting_for_data.store(
            self.src.as_ref().is_some_and(Source::is_waiting_for_data),
            Ordering::Relaxed,
        );
        if self.shared.stream_lost.swap(false, Ordering::Relaxed) {
            self.recover_stream()?;
        }
        if self.state == PlaybackState::Playing {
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
            // Give the callback a moment to drain; if it never acknowledges (device error, stream
            // invalidated) treat the ring as empty instead of stalling playback forever.
            let waited = self
                .flush_started
                .map(|started| started.elapsed())
                .unwrap_or_default();
            if waited < FLUSH_TIMEOUT {
                return Ok(());
            }
            tracing::warn!("audio callback did not acknowledge a flush in time; dropping the ring");
            self.shared.flush_ack.store(
                self.shared.flush_seq.load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
        let target = self.target_frames();
        loop {
            let queued = self.queued_frames();
            if queued >= target {
                break;
            }
            let frames = BLOCK_FRAMES.min(target - queued);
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
                for sample in &block[..produced * 2] {
                    if producer.push(*sample).is_err() {
                        break;
                    }
                }
            }
            self.block_mix = block;
            if produced < frames {
                break;
            }
        }
        self.resume_when_prerolled();
        Ok(())
    }

    /// Frames that should be queued before the device stream is started (about 60 ms of preroll).
    fn preroll_frames(&self) -> usize {
        (self.device_rate as usize / 1_000 * 60).max(256)
    }

    /// Start the stream once enough audio is queued.
    ///
    /// Keeping the stream paused while the feeder refills the ring after a flush, seek or device
    /// switch is what stops the callback from reporting underruns for audio that has simply not been
    /// produced yet. A source that is already exhausted counts as ready, so the last few frames of a
    /// short track still play.
    fn resume_when_prerolled(&mut self) {
        if self.state != PlaybackState::Playing {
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
            let n = match self.src.as_mut() {
                Some(source) => source.read(need, &mut out[produced * 2..])?,
                None => 0,
            };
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

    /// Mix the tail of the current source with the head of the next one.
    fn mix_crossfade(&mut self, want: usize, out: &mut [f32]) -> MResult<usize> {
        let (done, total) = match self.crossfade.as_ref() {
            Some(crossfade) => (crossfade.done, crossfade.total),
            None => return Ok(0),
        };
        let remaining = total.saturating_sub(done);
        let mut a = std::mem::take(&mut self.block_a);
        let mut b = std::mem::take(&mut self.block_b);
        let limit = want.min(remaining).min(a.len() / 2).min(b.len() / 2);
        let mut result = Ok(0);
        if limit == 0 {
            self.block_a = a;
            self.block_b = b;
            return result;
        }
        a[..limit * 2].fill(0.0);
        b[..limit * 2].fill(0.0);
        match read_into(&mut self.src, limit, &mut a[..limit * 2]) {
            Ok(_) => match read_into(&mut self.next, limit, &mut b[..limit * 2]) {
                Ok(_) => {
                    for frame in 0..limit {
                        let t = (done + frame) as f32 / total.max(1) as f32;
                        let (outgoing, incoming) = crossfade_gains(t);
                        out[frame * 2] = a[frame * 2] * outgoing + b[frame * 2] * incoming;
                        out[frame * 2 + 1] =
                            a[frame * 2 + 1] * outgoing + b[frame * 2 + 1] * incoming;
                    }
                    if let Some(crossfade) = self.crossfade.as_mut() {
                        crossfade.done += limit;
                    }
                    result = Ok(limit);
                }
                Err(err) => result = Err(err),
            },
            Err(err) => result = Err(err),
        }
        self.block_a = a;
        self.block_b = b;
        if result.is_ok() {
            let finished = self
                .crossfade
                .as_ref()
                .map(|crossfade| crossfade.done >= crossfade.total)
                .unwrap_or(false);
            if finished {
                self.finish_crossfade()?;
            }
        }
        result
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
            // the next file then, while the ring still holds up to `TARGET_MS`
            // of audio, instead of waiting for it to drain first.
            if reached_end {
                self.prepare_next()?;
            }
            return Ok(());
        }
        let lead = if self.settings.crossfade_ms > 0 {
            u64::from(self.settings.crossfade_ms)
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

    /// Begin the crossfade once the current track is `crossfade_ms` from its end.
    fn maybe_start_crossfade(&mut self) -> MResult<()> {
        let fade_ms = self.settings.crossfade_ms;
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
        let source = self.open_source(track);
        self.start_source(track, source)
    }

    /// Install an already opened source (local file or growing stream) and start playing it.
    ///
    /// A source that failed to open is reported as [`PlayerEvent::Error`] and leaves the player
    /// stopped; it never panics and never leaves the thread waiting.
    fn start_source(&mut self, track: &Track, source: MResult<Source>) -> MResult<()> {
        let source = match source {
            Ok(source) => source,
            Err(err) => {
                // Unload the old source too: leaving it installed would let a
                // later Play resume the previous song while the queue and UI
                // point at the one that just failed.
                self.state = PlaybackState::Stopped;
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
        self.cancel_reference();
        self.request_flush();
        self.chain.reset();
        self.refresh_gain();
        self.base_ms = 0.0;
        self.base_played = self.shared.played();
        self.state = PlaybackState::Playing;
        self.emit(PlayerEvent::Track(Some(track.clone())));
        self.emit(PlayerEvent::Position {
            position_ms: 0,
            duration_ms: self.duration_ms(),
        });
        self.emit(PlayerEvent::State(PlaybackState::Playing));
        Ok(())
    }

    /// Reopen the current queue entry at `position_ms` (device change, source switch).
    fn reopen_current(&mut self, position_ms: f64, resume: bool) -> MResult<()> {
        let Some(track) = self.queue.current().cloned() else {
            return Ok(());
        };
        let mut source = self.open_source(&track)?;
        if position_ms > 1.0 {
            source.seek(position_ms as u64)?;
        }
        self.src = Some(source);
        self.next = None;
        self.next_index = None;
        self.next_blocked = None;
        self.crossfade = None;
        self.pending_eof = false;
        self.cancel_reference();
        self.request_flush();
        // Device change / source switch: the filter state belongs to the old
        // stream, not to the audio we are about to produce (contracts.md:66).
        self.chain.reset();
        self.refresh_gain();
        self.base_ms = position_ms;
        self.base_played = self.shared.played();
        self.state = if resume {
            PlaybackState::Playing
        } else {
            PlaybackState::Paused
        };
        if !resume && let Some(out) = &self.out {
            out.pause();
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

    /// Ask the callback to drop everything queued before the next frame.
    ///
    /// The callback only acknowledges a new epoch while it is running. When
    /// the output stream is paused (after Stop, a failed load, or a seek while
    /// paused) it cannot run, so waiting for the acknowledgement stalled the
    /// next track for `FLUSH_TIMEOUT` and then pushed the new track on top of
    /// the un-drained ring; the callback's next run then discarded both. A
    /// paused stream is woken just long enough here to drain the ring and
    /// acknowledge the epoch, then paused again.
    fn request_flush(&mut self) {
        if self.producer.is_none() {
            return;
        }
        if self.flush_settled() && self.queued_frames() == 0 {
            self.flush_started = None;
            return;
        }
        let paused = self.out.as_ref().is_some_and(|out| out.is_paused());
        let epoch = self.shared.flush_seq.fetch_add(1, Ordering::Relaxed) + 1;
        self.flush_started = Some(Instant::now());
        if !paused {
            return;
        }
        // Wake the callback only to drain (the drain produces zeros, which
        // must not be counted as an underrun).
        let was_waiting = self.shared.waiting_for_data.swap(true, Ordering::Relaxed);
        if let Some(out) = &self.out {
            out.resume();
        }
        let deadline = Instant::now() + Duration::from_millis(50);
        while self.shared.flush_ack.load(Ordering::Relaxed) < epoch && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(200));
        }
        if let Some(out) = &self.out {
            out.pause();
        }
        self.shared
            .waiting_for_data
            .store(was_waiting, Ordering::Relaxed);
        if self.shared.flush_ack.load(Ordering::Relaxed) >= epoch {
            self.flush_started = None;
        }
    }

    /// True when the callback has applied every flush we asked for.
    fn flush_settled(&self) -> bool {
        self.shared.flush_seq.load(Ordering::Relaxed)
            <= self.shared.flush_ack.load(Ordering::Relaxed)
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

    /// How many frames the feeder keeps queued.
    fn target_frames(&self) -> usize {
        let frames = u64::from(self.device_rate) * TARGET_MS / 1_000;
        (frames as usize).clamp(MIN_TARGET_FRAMES, RING_FRAMES / 2)
    }

    /// Audible position in milliseconds (0 when nothing is loaded).
    fn position_ms(&self) -> f64 {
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
                self.shared.flush_ack.store(
                    self.shared.flush_seq.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                // Streams are created stopped. The feeder resumes after preroll so the callback
                // never runs on an empty ring right after a (re)open.
                outcome.stream.pause();
                self.out = Some(outcome.stream);
                self.producer = Some(producer);
                self.emit(PlayerEvent::Device(self.device.clone()));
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
            Control::Command(command) => self.dispatch(command),
            Control::LoadStream { track, progress } => self.load_stream(track, progress),
            Control::UpdateTrackPath { from, to } => {
                self.update_track_path(from, to);
                Ok(())
            }
        };
        if let Err(err) = result {
            self.fail(&err);
        }
        self.shutdown_requested
    }

    /// Queue a single growing file and start decoding it (`[`Control::LoadStream`]`).
    ///
    /// Same prepare flow as [`PlayerCommand::Load`], only the decoder differs.
    fn load_stream(&mut self, track: Track, progress: Arc<StreamProgress>) -> MResult<()> {
        self.queue.replace(vec![track.clone()]);
        self.queue.jump(0);
        self.emit(PlayerEvent::Queue(self.queue.tracks().to_vec()));
        let source = Source::new_stream(&track, self.device_rate, self.speed, progress);
        self.start_source(&track, source)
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
        if self
            .src
            .as_ref()
            .map(|source| source.exhausted())
            .unwrap_or(false)
        {
            self.seek_ms(0)?;
        }
        self.state = PlaybackState::Playing;
        self.emit(PlayerEvent::State(PlaybackState::Playing));
        self.resume_when_prerolled();
        Ok(())
    }

    /// Pause playback.
    fn pause(&mut self) {
        if self.state != PlaybackState::Playing {
            return;
        }
        self.state = PlaybackState::Paused;
        if let Some(out) = &self.out {
            out.pause();
        }
        self.emit(PlayerEvent::State(PlaybackState::Paused));
        self.emit_position();
    }

    /// Stop and unload the current source.
    fn stop(&mut self) {
        let duration = self.duration_ms();
        self.state = PlaybackState::Stopped;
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

    /// Apply a new playback rate.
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

/// Read from an optional source, zero-padding short reads.
fn read_into(source: &mut Option<Source>, want: usize, out: &mut [f32]) -> MResult<usize> {
    match source.as_mut() {
        Some(source) => source.read(want, out),
        None => Ok(0),
    }
}

/// The realtime callback: pop stereo frames, apply gain, count frames.
///
/// Everything it touches is pre-allocated. The flush epoch lets the player thread discard stale
/// audio (seek, stop, track switch) without ever locking: the callback drains the ring itself and
/// acknowledges the epoch, and the feeder refuses to push until the acknowledgement arrives.
fn build_callback(
    mut consumer: rtrb::Consumer<f32>,
    shared: Arc<SharedOutput>,
) -> impl FnMut(&mut [f32]) + Send + 'static {
    let mut gain = shared.gain();
    move |buffer: &mut [f32]| {
        let epoch = shared.flush_seq.load(Ordering::Relaxed);
        if epoch != shared.flush_ack.load(Ordering::Relaxed) {
            while consumer.pop().is_ok() {}
            shared.flush_ack.store(epoch, Ordering::Relaxed);
        }
        let frames = buffer.len() / 2;
        let target = if shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            shared.gain()
        };
        let mut produced = 0;
        for frame in 0..frames {
            gain += (target - gain) * GAIN_SMOOTHING;
            let left = match consumer.pop() {
                Ok(sample) => sample,
                Err(_) => break,
            };
            let right = match consumer.pop() {
                Ok(sample) => sample,
                Err(_) => break,
            };
            buffer[frame * 2] = left * gain;
            buffer[frame * 2 + 1] = right * gain;
            produced += 1;
        }
        if produced < frames {
            if !shared.waiting_for_data.load(Ordering::Relaxed) {
                shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
            // CPAL hands the same buffer back on the next callback, so the
            // frames we did not fill must be cleared or the device replays the
            // tail of the previous block. Dropping whatever is left in the ring
            // also removes a stray half frame: consuming only the left sample of
            // a frame right before a short read would swap L/R from then on.
            buffer[produced * 2..].fill(0.0);
            while consumer.pop().is_ok() {}
        }
        if produced > 0 {
            shared
                .frames_played
                .fetch_add(produced as u64, Ordering::Relaxed);
        }
    }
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
    fn speed_change_scales_the_source_resampler() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_wav(&path, 1.0, 44_100, 330.0);
        let track = Track::local(path);
        let mut source = Source::new(&track, 44_100, 1.0).expect("source");
        source.set_speed(2.0).expect("speed");
        let mut buffer = vec![0.0_f32; 1024 * 2];
        let mut frames = 0;
        for _ in 0..512 {
            let got = source.read(1024, &mut buffer).expect("read");
            if got == 0 {
                break;
            }
            frames += got;
        }
        // Twice as fast means roughly half the device frames for the same source.
        assert!(frames > 8_000, "decoded {frames} frames at 2x");
        assert!(frames < 30_000, "decoded {frames} frames at 2x");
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
            .load_stream(track, Arc::clone(&progress))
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
            .load_stream(track, Arc::clone(&progress))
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
