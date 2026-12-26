//! File decoding: every supported format is turned into interleaved stereo f32.
//!
//! Supported containers/codecs: MP3, FLAC, M4A (AAC and ALAC), AAC (ADTS), Ogg Vorbis,
//! WAV/PCM and AIFF/PCM. The extension whitelist is defined once in `mm_core::formats`
//! (see `docs/formats.md`); formats symphonia cannot decode (APE, DSF, WavPack, Opus)
//! are rejected by the scanner and fail here with an unsupported/decode error.
//! The format is detected twice: first from the file extension (a cheap
//! hint that lets the probe skip formats), then, if that fails, purely from the content, so a file
//! with a wrong or missing extension still plays.
//!
//! The decoder is deliberately small: it owns the [`symphonia::core::formats::FormatReader`] and the
//! codec decoder for one file, converts everything to **stereo interleaved f32** (mono is
//! duplicated, multichannel keeps the first two channels) and reports the position it has produced
//! so the player can drive the UI clock.
//!
//! Tag metadata is *not* read here: `mm-library` owns tagging through `lofty`. What this module does
//! honour from [`mm_core::Track`] is the file path plus the fallbacks for duration, sample rate and
//! channel count when the container does not carry them (a truncated MP3, for instance).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use mm_core::{MError, Result as MResult, Track};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error as SymphoniaError, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use crate::stream_source::{GrowableFile, StreamProgress};

/// Sample rate assumed when neither the container nor the first decoded packet declares one.
const FALLBACK_SAMPLE_RATE: u32 = 44_100;

fn is_retryable_io(err: &MError) -> bool {
    matches!(err, MError::Io(io_err) if matches!(io_err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted))
}

/// Bytes a growing stream should have before a probe is attempted.
///
/// Probes read a header plus a little look-ahead; starting on a nearly empty file makes some
/// demuxers give up too early. The wait is bounded by [`STREAM_PROBE_TIMEOUT`] so a slow start
/// delays playback by at most that long.
pub(crate) const STREAM_PROBE_BYTES: u64 = 16 * 1024;

/// Upper bound on how long [`Decoder::open_stream`] waits for [`STREAM_PROBE_BYTES`].
const STREAM_PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Seek trimming: never decode more than this many milliseconds just to land exactly on a target.
const MAX_SEEK_TRIM_MS: u64 = 5_000;

/// Convert `samples` with `channels` interleaved channels into stereo interleaved f32.
///
/// Mono is duplicated to both channels, two channels are copied through, and anything wider keeps
/// the front-left/front-right pair. Returns the number of stereo frames appended to `out`.
pub fn to_stereo(samples: &[f32], channels: usize, out: &mut Vec<f32>) -> usize {
    match channels {
        0 => 0,
        1 => {
            let frames = samples.len();
            out.reserve(frames * 2);
            for sample in samples {
                out.push(*sample);
                out.push(*sample);
            }
            frames
        }
        2 => {
            out.extend_from_slice(samples);
            samples.len() / 2
        }
        width => {
            let frames = samples.len() / width;
            out.reserve(frames * 2);
            for frame in samples.chunks_exact(width) {
                out.push(frame[0]);
                out.push(frame[1]);
            }
            frames
        }
    }
}

/// A seekable decoder for one audio file.
pub struct Decoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    channels: usize,
    duration_ms: u64,
    /// Absolute position in the container/milliseconds (not subtracting a CUE segment start).
    position_ms: f64,
    /// Start of this decoder's playback window inside the file (0 for whole files).
    range_start_ms: u64,
    /// Exclusive end of the playback window (None = until the end of the file).
    range_end_ms: Option<u64>,
    /// Leading pregap silence in milliseconds before INDEX 01 (PART-03). The
    /// decoder's clock is virtual-track-relative: `[0, range_pregap_ms)` emits
    /// silence, and `position_ms >= range_pregap_ms` maps to file position
    /// `range_start_ms + (position_ms - range_pregap_ms)`.
    range_pregap_ms: u64,
    eof: bool,
    /// Stereo frames decoded ahead of the clock (spec discovery and seek trimming).
    pending: Vec<f32>,
    /// Reusable interleaved scratch at the source channel count.
    scratch: Vec<f32>,
    path: PathBuf,
    format: String,
    /// Shared with the underlying [`GrowableFile`] when this is a stream decoder
    /// (FIX-02); false for local file decoders.
    nonblocking: Arc<AtomicBool>,
    /// True when opened through [`Decoder::open_stream`] / [`Decoder::open_stream_nonblocking`].
    streaming: bool,
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder")
            .field("path", &self.path)
            .field("format", &self.format)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field("duration_ms", &self.duration_ms)
            .field("position_ms", &self.position_ms)
            .field("eof", &self.eof)
            .finish()
    }
}

impl Decoder {
    /// Open `path`, probing by extension first and by content as a fallback.
    pub fn open(path: &Path) -> MResult<Self> {
        let extension = Self::extension_hint(path);

        let mut first_error = None;
        if let Some(ext) = extension.as_deref() {
            match Self::probe(path, Some(ext)) {
                Ok(decoder) => return Ok(decoder),
                Err(err) => first_error = Some(err),
            }
        }
        match Self::probe(path, None) {
            Ok(decoder) => Ok(decoder),
            Err(err) => Err(first_error.unwrap_or(err)),
        }
    }

    /// Open the local file behind `track` and fill in whatever the container does not provide
    /// (duration, sample rate, channel count) from the library row.
    pub fn open_track(track: &Track) -> MResult<Self> {
        let path = track.playback_path().ok_or_else(|| {
            MError::Unsupported(format!("track {} has no local file", track.title))
        })?;
        let mut decoder = Self::open(path)?;
        decoder.apply_track_hints(track);
        decoder.apply_segment_with_pregap(
            track.segment_start_ms,
            track.segment_end_ms,
            track.duration_ms,
            track.segment_pregap_ms,
        )?;
        Ok(decoder)
    }

    /// Restrict playback to a CUE virtual track's segment of the opened file.
    ///
    /// `start_ms` is the INDEX 01 offset, `end_ms` the next track's INDEX 01
    /// (`None` = until the end of the image) and `segment_duration_ms` the
    /// library's duration for the last track when the container length is
    /// unknown. Seeking afterwards is relative to the segment start.
    pub fn apply_segment(
        &mut self,
        start_ms: u64,
        end_ms: Option<u64>,
        segment_duration_ms: u64,
    ) -> MResult<()> {
        self.apply_segment_with_pregap(start_ms, end_ms, segment_duration_ms, 0)
    }

    /// Same as [`Self::apply_segment`] plus `pregap_ms` leading silence that
    /// belongs to this CUE virtual track before INDEX 01 (PART-03). `seek` and
    /// `position_ms` stay relative to the virtual track start (pregap start).
    pub fn apply_segment_with_pregap(
        &mut self,
        start_ms: u64,
        end_ms: Option<u64>,
        segment_duration_ms: u64,
        pregap_ms: u64,
    ) -> MResult<()> {
        if start_ms == 0 && end_ms.is_none() && pregap_ms == 0 {
            return Ok(());
        }
        let file_duration = self.duration_ms;
        self.range_start_ms = start_ms;
        self.range_end_ms = end_ms;
        self.range_pregap_ms = pregap_ms;
        self.duration_ms = pregap_ms
            + match end_ms {
                Some(end) => end.saturating_sub(start_ms),
                None if file_duration > 0 => file_duration.saturating_sub(start_ms),
                None => segment_duration_ms,
            };
        self.position_ms = 0.0;
        if pregap_ms > 0 {
            if start_ms > 0 {
                self.seek_file_absolute(start_ms)?;
            }
            self.position_ms = 0.0;
        } else if start_ms > 0 {
            self.seek_file_absolute(start_ms)?;
        }
        Ok(())
    }

    fn file_pos_ms(&self) -> f64 {
        self.range_start_ms as f64 + (self.position_ms - self.range_pregap_ms as f64).max(0.0)
    }

    fn set_file_pos_ms(&mut self, file_pos: f64) {
        self.position_ms =
            (file_pos - self.range_start_ms as f64).max(0.0) + self.range_pregap_ms as f64;
    }

    /// Open a file that a download thread is still writing, using exactly the same probe/format/
    /// track selection as [`Decoder::open`].
    ///
    /// The source blocks while it waits for bytes (see [`GrowableFile`]), so probing simply takes
    /// as long as the header needs to arrive. To keep a demuxer from giving up on a nearly empty
    /// file, `open_stream` first waits briefly for [`STREAM_PROBE_BYTES`].
    pub fn open_stream(path: &Path, progress: Arc<StreamProgress>) -> MResult<Self> {
        // A finished (or failed) stream never waits longer than necessary.
        if !progress.is_done() && !progress.is_failed() {
            progress.wait_for(STREAM_PROBE_BYTES, STREAM_PROBE_TIMEOUT);
        }

        let extension = Self::extension_hint(path);

        let mut first_error = None;
        if let Some(ext) = extension.as_deref() {
            match Self::probe_stream(path, Some(ext), &progress, Arc::new(AtomicBool::new(false))) {
                Ok(decoder) => return Ok(decoder),
                Err(err) => first_error = Some(err),
            }
        }
        match Self::probe_stream(path, None, &progress, Arc::new(AtomicBool::new(false))) {
            Ok(decoder) => Ok(decoder),
            Err(err) => Err(first_error.unwrap_or(err)),
        }
    }

    /// Open a growing stream in **non-blocking** mode (FIX-02).
    ///
    /// Does not pre-wait for [`STREAM_PROBE_BYTES`] and never blocks waiting for
    /// bytes: once the published bytes run out, reads and seeks report
    /// `WouldBlock` (`MError::Io` with [`std::io::ErrorKind::WouldBlock`]). Used by
    /// incremental streaming seeks and prefetch so the player/feeder thread can
    /// yield immediately while bytes are still downloading.
    pub fn open_stream_nonblocking(path: &Path, progress: Arc<StreamProgress>) -> MResult<Self> {
        let nonblocking = Arc::new(AtomicBool::new(true));
        let extension = Self::extension_hint(path);

        let mut first_error = None;
        if let Some(ext) = extension.as_deref() {
            match Self::probe_stream(path, Some(ext), &progress, Arc::clone(&nonblocking)) {
                Ok(decoder) => return Ok(decoder),
                Err(err) => first_error = Some(err),
            }
        }
        match Self::probe_stream(path, None, &progress, nonblocking) {
            Ok(decoder) => Ok(decoder),
            Err(err) => {
                if is_retryable_io(&err) {
                    Err(err)
                } else {
                    match first_error {
                        Some(first) if is_retryable_io(&first) => Err(first),
                        _ => Err(err),
                    }
                }
            }
        }
    }

    /// Switch the shared `GrowableFile` non-blocking flag (`true` = yield with
    /// `WouldBlock` when out of published bytes, `false` = block up to the stall timeout).
    pub fn set_nonblocking(&self, enabled: bool) {
        self.nonblocking.store(enabled, Ordering::Release);
    }

    /// True when non-blocking mode is active on this decoder's stream file.
    pub fn is_nonblocking(&self) -> bool {
        self.nonblocking.load(Ordering::Acquire)
    }

    /// True when this decoder reads from a growing/fetching stream source.
    pub fn is_streaming(&self) -> bool {
        self.streaming
    }

    /// Bytes an in-progress stream ideally has before probing (informational for
    /// incremental seek's "header not arrived yet" retry decision).
    pub fn stream_probe_bytes() -> u64 {
        STREAM_PROBE_BYTES
    }

    /// File extension as a lower-case probe hint, if there is one.
    fn extension_hint(path: &Path) -> Option<String> {
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
    }

    /// Fill in duration, sample rate and channel count from the library row when the container
    /// did not declare them (a truncated file, a header still being downloaded).
    pub fn apply_track_hints(&mut self, track: &Track) {
        if self.duration_ms == 0 {
            self.duration_ms = track.duration_ms;
        }
        if self.sample_rate == FALLBACK_SAMPLE_RATE
            && let Some(rate) = track.sample_rate.filter(|rate| *rate >= 8_000)
        {
            self.sample_rate = rate;
        }
        if let Some(channels) = track.channels.filter(|channels| *channels > 0)
            && self.channels == 0
        {
            self.channels = usize::from(channels);
        }
    }

    /// The actual probing work. `extension` is only a hint; `None` forces content detection.
    fn probe(path: &Path, extension: Option<&str>) -> MResult<Self> {
        let file = File::open(path)
            .map_err(|err| MError::Decode(format!("cannot open {}: {err}", path.display())))?;
        Self::probe_source(
            path,
            extension,
            Box::new(file),
            Arc::new(AtomicBool::new(false)),
            false,
        )
    }

    /// [`Decoder::probe`] for a source that a download thread is still writing.
    fn probe_stream(
        path: &Path,
        extension: Option<&str>,
        progress: &Arc<StreamProgress>,
        nonblocking: Arc<AtomicBool>,
    ) -> MResult<Self> {
        let mut file = GrowableFile::open(path, Arc::clone(progress)).map_err(|err| {
            MError::Io(io::Error::new(
                err.kind(),
                format!("cannot open {}: {err}", path.display()),
            ))
        })?;
        file.set_nonblocking_flag(Arc::clone(&nonblocking));
        Self::probe_source(path, extension, Box::new(file), nonblocking, true)
    }

    /// Probe any media source; shared by the local-file and the growing-stream paths.
    fn probe_source(
        path: &Path,
        extension: Option<&str>,
        source: Box<dyn MediaSource>,
        nonblocking: Arc<AtomicBool>,
        streaming: bool,
    ) -> MResult<Self> {
        let stream = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if let Some(ext) = extension {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .probe(
                &hint,
                stream,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|err| Self::decode_error(path, &err))?;
        let reader = probed;

        let (track_id, params, time_base, duration, num_frames) = {
            let track = reader
                .default_track(TrackType::Audio)
                .or_else(|| reader.first_track(TrackType::Audio))
                .ok_or_else(|| {
                    MError::Unsupported(format!("{} has no audio track", path.display()))
                })?;
            let params: AudioCodecParameters = match track.codec_params.clone() {
                Some(CodecParameters::Audio(params)) => params,
                _ => {
                    return Err(MError::Unsupported(format!(
                        "{} has no audio codec parameters",
                        path.display()
                    )));
                }
            };
            (
                track.id,
                params,
                track.time_base,
                track.duration,
                track.num_frames,
            )
        };

        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|err| Self::decode_error(path, &err))?;

        let declared_rate = params.sample_rate.unwrap_or(0);
        let channels = params
            .channels
            .map(|channels| channels.count())
            .unwrap_or(0);
        let format = reader.format_info().short_name.to_string();

        let mut decoder = Self {
            reader,
            decoder,
            track_id,
            time_base,
            sample_rate: declared_rate,
            channels,
            duration_ms: 0,
            position_ms: 0.0,
            range_start_ms: 0,
            range_end_ms: None,
            range_pregap_ms: 0,
            eof: false,
            pending: Vec::new(),
            scratch: Vec::new(),
            path: path.to_path_buf(),
            format,
            nonblocking,
            streaming,
        };

        if declared_rate == 0 || channels == 0 {
            // Some streams only describe themselves in the first packet; decode it once and keep
            // the samples so nothing is lost.
            let mut pending = Vec::new();
            decoder.decode_block(&mut pending)?;
            decoder.pending = pending;
        }
        if decoder.sample_rate == 0 {
            decoder.sample_rate = FALLBACK_SAMPLE_RATE;
        }
        if decoder.channels == 0 {
            decoder.channels = 2;
        }

        decoder.duration_ms =
            Self::resolve_duration(decoder.time_base, duration, num_frames, decoder.sample_rate);
        Ok(decoder)
    }

    fn decode_error(path: &Path, err: &SymphoniaError) -> MError {
        match err {
            SymphoniaError::Unsupported(feature) => {
                MError::Unsupported(format!("{}: unsupported {}", path.display(), feature))
            }
            // Preserve the io::ErrorKind (`TimedOut`, `WouldBlock`, ...) instead of
            // flattening it into a stringly `Decode` error, so the player can tell
            // recoverable streaming starvation/seek-pending apart from real decode failures.
            SymphoniaError::IoError(err) => MError::Io(io::Error::new(
                err.kind(),
                format!("{}: {err}", path.display()),
            )),
            // A growing stream reports `is_seekable() == false` (or ForwardOnly): a seek
            // cannot run yet, which is a recoverable "try later / decode-skip" condition.
            SymphoniaError::SeekError(kind)
                if matches!(kind, SeekErrorKind::ForwardOnly | SeekErrorKind::Unseekable) =>
            {
                MError::Io(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("{}: stream seek pending ({kind:?})", path.display()),
                ))
            }
            other => MError::Decode(format!("{}: {other}", path.display())),
        }
    }

    /// Duration in milliseconds from frame count first (exact) and container timebase second.
    fn resolve_duration(
        time_base: Option<TimeBase>,
        duration: Option<symphonia::core::units::Duration>,
        num_frames: Option<u64>,
        sample_rate: u32,
    ) -> u64 {
        if let (Some(frames), true) = (num_frames, sample_rate > 0) {
            let ms = (frames as u128 * 1_000) / u128::from(sample_rate);
            if ms > 0 {
                return u64::try_from(ms).unwrap_or(u64::MAX);
            }
        }
        if let (Some(time_base), Some(duration)) = (time_base, duration) {
            let ts = Timestamp::new(i64::try_from(duration.get()).unwrap_or(i64::MAX));
            if let Some(time) = time_base.calc_time(ts) {
                let ms = time.as_millis();
                if ms > 0 {
                    return u64::try_from(ms).unwrap_or(u64::MAX);
                }
            }
        }
        0
    }

    /// Path of the decoded file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Short container name reported by symphonia (e.g. `mp3`, `flac`, `isomp4`).
    pub fn format_name(&self) -> &str {
        &self.format
    }

    /// Sample rate of the decoded stream in Hz.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Number of channels in the file (before down-mixing to stereo).
    pub fn source_channels(&self) -> usize {
        self.channels
    }

    /// Total duration in milliseconds (0 when the container does not say).
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// Milliseconds of audio handed out so far, relative to the playback segment.
    pub fn position_ms(&self) -> u64 {
        self.position_ms.max(0.0) as u64
    }

    /// True once the last packet was consumed.
    pub fn is_finished(&self) -> bool {
        self.eof && self.pending.is_empty()
    }

    /// Seek to `ms` relative to the playback segment (or the whole file).
    pub fn seek(&mut self, ms: u64) -> MResult<()> {
        let relative = if self.duration_ms > 0 {
            ms.min(self.duration_ms)
        } else {
            ms
        };
        if relative < self.range_pregap_ms {
            self.pending.clear();
            self.eof = false;
            self.position_ms = relative as f64;
            return Ok(());
        }
        let target = self
            .range_start_ms
            .saturating_add(relative - self.range_pregap_ms);
        self.seek_file_absolute(target)?;
        self.position_ms = relative as f64;
        Ok(())
    }

    /// Seek to an absolute position in the file using [`SeekMode::Accurate`] plus a short trim so
    /// the next sample really is the requested one. `position_ms` stays in
    /// virtual-track coordinates (`range_pregap_ms + (target - range_start_ms)`).
    fn seek_file_absolute(&mut self, target: u64) -> MResult<()> {
        let target = self.range_end_ms.map_or(target, |end| target.min(end));
        let time = Time::try_from_secs_f64(target as f64 / 1_000.0)
            .ok_or_else(|| MError::Decode(format!("seek target {target} ms is out of range")))?;
        let seeked = self
            .reader
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|err| Self::decode_error(&self.path, &err))?;
        self.decoder.reset();
        self.pending.clear();
        self.eof = false;

        let landed = self
            .time_base
            .and_then(|time_base| time_base.calc_time(seeked.actual_ts))
            .map(|time| time.as_millis().max(0) as u64)
            .unwrap_or(target);
        self.set_file_pos_ms(landed as f64);

        if target > landed {
            let delta = target - landed;
            if delta <= MAX_SEEK_TRIM_MS {
                self.trim_to_file(target)?;
            } else {
                // Far from the boundary: trust the demuxer and let the clock start at the target
                // rather than decoding seconds of audio just to throw it away.
                self.set_file_pos_ms(target as f64);
            }
        }
        Ok(())
    }

    fn trim_to_file(&mut self, target_ms: u64) -> MResult<()> {
        let target = target_ms as f64;
        let mut discard = Vec::new();
        for _ in 0..MAX_SEEK_TRIM_MS {
            if self.file_pos_ms() + 0.5 >= target || self.eof {
                break;
            }
            discard.clear();
            let frames = self.decode_block_file(&mut discard)?;
            if frames == 0 {
                break;
            }
        }
        let overshoot_ms = self.file_pos_ms() - target;
        if overshoot_ms > 0.0 && self.sample_rate > 0 {
            let stereo = discard.len();
            let frames = stereo / 2;
            let keep = ((overshoot_ms * f64::from(self.sample_rate) / 1_000.0).round() as usize)
                .min(frames);
            if keep > 0 {
                self.pending = discard[(frames - keep) * 2..].to_vec();
            }
        }
        self.set_file_pos_ms(target);
        Ok(())
    }

    /// Decode and discard audio forward to `target_ms` (absolute in the file),
    /// decoding at most `max_blocks` packets per call (FIX-02 incremental seek).
    ///
    /// Returns `Ok(true)` when the playhead reached `target_ms` (or hit EOF);
    /// overshoot samples from the last decoded packet are kept in `self.pending`
    /// so the next [`Decoder::read`] starts at the target sample. Propagates
    /// `MError::Io(WouldBlock)` / `TimedOut` unchanged when a non-blocking stream
    /// has not published the bytes yet.
    pub fn discard_to(&mut self, target_ms: u64, max_blocks: usize) -> MResult<bool> {
        let mut buf = Vec::with_capacity(8_192);
        for _ in 0..max_blocks.max(1) {
            if self.position_ms + 0.5 >= target_ms as f64 || self.eof {
                return Ok(true);
            }
            let before_ms = self.position_ms;
            buf.clear();
            let frames = self.read(&mut buf)?;
            if frames == 0 {
                return Ok(true);
            }
            let after_ms = self.position_ms;
            if after_ms + 0.5 >= target_ms as f64 && after_ms > before_ms {
                // Freshly decoded block crossed the target: keep only the tail
                // samples at/after target_ms for the next read.
                let rate = f64::from(self.sample_rate.max(1));
                let block_start_ms = after_ms - frames as f64 * 1_000.0 / rate;
                let skip_ms = (target_ms as f64 - block_start_ms).max(0.0);
                let skip_frames = ((skip_ms * rate / 1_000.0).ceil() as usize).min(frames);
                if skip_frames < frames {
                    self.pending
                        .splice(0..0, buf[skip_frames * 2..].iter().copied());
                }
                self.position_ms = target_ms as f64;
                return Ok(true);
            }
        }
        Ok(self.position_ms + 0.5 >= target_ms as f64 || self.eof)
    }

    /// Read the next decoded block as stereo interleaved f32.
    ///
    /// Returns the number of **frames** appended to `out`; `0` means end of file.
    pub fn read(&mut self, out: &mut Vec<f32>) -> MResult<usize> {
        if self.position_ms + 1e-6 < self.range_pregap_ms as f64 {
            let remaining_ms = self.range_pregap_ms as f64 - self.position_ms;
            let rate = self.sample_rate.max(44_100);
            let frames = ((remaining_ms * f64::from(rate) / 1_000.0).round() as usize).max(1);
            let chunk = frames.min((rate / 4) as usize).max(1);
            out.extend(std::iter::repeat_n(0.0f32, chunk * 2));
            self.position_ms += chunk as f64 * 1_000.0 / f64::from(rate);
            if self.position_ms > self.range_pregap_ms as f64 {
                self.position_ms = self.range_pregap_ms as f64;
            }
            return Ok(chunk);
        }
        if !self.pending.is_empty() {
            let frames = self.pending.len() / 2;
            out.extend_from_slice(&self.pending);
            self.pending.clear();
            return Ok(frames);
        }
        if self.eof {
            return Ok(0);
        }
        self.decode_block(out)
    }

    /// Decode exactly one packet (skipping non-audio and undecodable ones).
    fn decode_block(&mut self, out: &mut Vec<f32>) -> MResult<usize> {
        let before_pos = self.position_ms;
        let got = self.decode_block_file(out)?;
        let expected = self.position_ms.max(before_pos);
        let _ = expected;
        Ok(got)
    }

    fn decode_block_file(&mut self, out: &mut Vec<f32>) -> MResult<usize> {
        if let Some(end) = self.range_end_ms
            && self.file_pos_ms() + 0.5 >= end as f64
        {
            self.eof = true;
            return Ok(0);
        }
        loop {
            let packet = match self.reader.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.eof = true;
                    return Ok(0);
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof = true;
                    return Ok(0);
                }
                // M5-07 / FIX-02: a streaming source that ran dry reports TimedOut, and in
                // non-blocking mode WouldBlock. Keep the error kind (MError::Io) so the
                // player can pause/wait or retry instead of treating it as fatal.
                Err(SymphoniaError::IoError(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Err(MError::Io(err));
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(Self::decode_error(&self.path, &err)),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(SymphoniaError::DecodeError(message)) => {
                    tracing::debug!(path = %self.path.display(), %message, "skipping corrupt packet");
                    continue;
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    self.eof = true;
                    return Ok(0);
                }
                Err(SymphoniaError::IoError(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    return Err(MError::Io(err));
                }
                Err(err) => return Err(Self::decode_error(&self.path, &err)),
            };

            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let spec = decoded.spec();
            if self.sample_rate == 0 {
                self.sample_rate = spec.rate();
            }
            if self.channels == 0 {
                self.channels = spec.channels().count();
            }
            let channels = self.channels.max(1);

            self.scratch.clear();
            decoded.copy_to_vec_interleaved::<f32>(&mut self.scratch);
            let before = out.len();
            let appended = to_stereo(&self.scratch, channels, out);
            let rate = self.sample_rate.max(1);
            if let Some(end) = self.range_end_ms {
                let start_pos = self.file_pos_ms();
                let end_pos = end as f64;
                if end_pos <= start_pos {
                    out.truncate(before);
                    self.set_file_pos_ms(end_pos);
                    self.eof = true;
                    return Ok(0);
                }
                let projected = start_pos + appended as f64 * 1_000.0 / f64::from(rate);
                if projected >= end_pos {
                    // Trim the decoded block to the virtual track's exclusive end
                    // and stop decoding: the next read reports end of stream.
                    let allowed = (((end_pos - start_pos) * f64::from(rate) / 1_000.0).round()
                        as usize)
                        .min(appended);
                    out.truncate(before + allowed * 2);
                    self.set_file_pos_ms(end_pos);
                    self.eof = true;
                    return Ok(allowed);
                }
            }
            if self.sample_rate > 0 {
                let next = self.file_pos_ms() + appended as f64 * 1_000.0 / f64::from(rate);
                self.set_file_pos_ms(next);
            }
            return Ok(appended);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::thread;

    /// Stereo 16-bit PCM for a sine tone.
    fn sine_pcm(seconds: f32, rate: u32, hz: f32) -> Vec<u8> {
        let frames = (rate as f32 * seconds) as usize;
        let mut data = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let phase = 2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32;
            let sample = (phase.sin() * 0.5 * f32::from(i16::MAX)) as i16;
            data.extend_from_slice(&sample.to_le_bytes());
            data.extend_from_slice(&sample.to_le_bytes());
        }
        data
    }

    /// A 44-byte canonical WAV header for PCM `data_len` bytes.
    fn wav_header(rate: u32, channels: u16, data_len: u32) -> Vec<u8> {
        let block_align = channels * 2;
        let mut file = Vec::with_capacity(44);
        file.extend_from_slice(b"RIFF");
        file.extend_from_slice(&(36u32 + data_len).to_le_bytes());
        file.extend_from_slice(b"WAVEfmt ");
        file.extend_from_slice(&16u32.to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&channels.to_le_bytes());
        file.extend_from_slice(&rate.to_le_bytes());
        file.extend_from_slice(&(rate * u32::from(block_align)).to_le_bytes());
        file.extend_from_slice(&block_align.to_le_bytes());
        file.extend_from_slice(&16u16.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&data_len.to_le_bytes());
        file
    }

    /// Write a 16-bit stereo PCM WAV containing a sine tone.
    fn write_sine_wav(path: &Path, seconds: f32, rate: u32, hz: f32) {
        let data = sine_pcm(seconds, rate, hz);
        let mut file = wav_header(rate, 2, data.len() as u32);
        file.extend_from_slice(&data);
        let mut handle = File::create(path).expect("create wav");
        handle.write_all(&file).expect("write wav");
    }

    #[test]
    fn decodes_a_generated_wav() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.wav");
        write_sine_wav(&path, 1.0, 44_100, 440.0);

        let mut decoder = Decoder::open(&path).expect("open wav");
        assert_eq!(decoder.sample_rate(), 44_100);
        assert_eq!(decoder.source_channels(), 2);
        let duration = decoder.duration_ms();
        assert!(
            (950..=1050).contains(&duration),
            "1 s wav should report about 1000 ms, got {duration}"
        );

        let mut out = Vec::new();
        let mut frames = 0;
        loop {
            let mut block = Vec::new();
            let decoded = decoder.read(&mut block).expect("read");
            if decoded == 0 {
                break;
            }
            frames += decoded;
            out.extend_from_slice(&block);
            assert!(
                frames < 44_100 * 4,
                "decoder did not stop at the end of file"
            );
        }
        assert!(frames > 40_000, "expected about 44100 frames, got {frames}");
        assert_eq!(out.len(), frames * 2, "output must be stereo interleaved");
        assert!(
            out.iter().any(|sample| sample.abs() > 0.1),
            "decoded sine must contain signal"
        );
        assert!(decoder.is_finished());
        assert!(decoder.position_ms() >= 900);
    }

    /// 80-bit IEEE extended sample rate used by AIFF COMM chunks.
    fn aiff_extended_rate(rate: u32) -> [u8; 10] {
        // 44100 is the only rate used by these helpers; 0x400E_AC44_0000_0000 is 44100.0.
        assert_eq!(rate, 44_100, "helper only implements 44100 Hz");
        [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]
    }

    /// Big-endian 16-bit stereo PCM inside a canonical AIFF FORM.
    fn write_sine_aiff(path: &Path, seconds: f32, rate: u32, hz: f32) {
        let frames = (rate as f32 * seconds) as usize;
        let mut data = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let phase = 2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32;
            let sample = (phase.sin() * 0.5 * f32::from(i16::MAX)) as i16;
            data.extend_from_slice(&sample.to_be_bytes());
            data.extend_from_slice(&sample.to_be_bytes());
        }
        let comm_size = 18u32;
        let ssnd_size = (8 + data.len()) as u32;
        let form_size = 4 + (8 + comm_size) + (8 + ssnd_size);
        let mut file = Vec::new();
        file.extend_from_slice(b"FORM");
        file.extend_from_slice(&form_size.to_be_bytes());
        file.extend_from_slice(b"AIFF");
        file.extend_from_slice(b"COMM");
        file.extend_from_slice(&comm_size.to_be_bytes());
        file.extend_from_slice(&2u16.to_be_bytes());
        file.extend_from_slice(&(frames as u32).to_be_bytes());
        file.extend_from_slice(&16u16.to_be_bytes());
        file.extend_from_slice(&aiff_extended_rate(rate));
        file.extend_from_slice(b"SSND");
        file.extend_from_slice(&ssnd_size.to_be_bytes());
        file.extend_from_slice(&0u32.to_be_bytes());
        file.extend_from_slice(&0u32.to_be_bytes());
        file.extend_from_slice(&data);
        std::fs::write(path, file).expect("write aiff");
    }

    #[test]
    fn aiff_streams_incrementally_from_growing_file_before_complete() {
        // PART-07 spike (v0.7.0): AIFF COMM/SSND headers sit at the start of the
        // file; verify Symphonia probes and decodes audio while bytes are still
        // arriving (only ~6% of a ~88 KiB/s file present at open).
        let dir = tempfile::tempdir().expect("tempdir");
        let full_path = dir.path().join("full.aiff");
        write_sine_aiff(&full_path, 2.0, 44_100, 440.0);
        let all = std::fs::read(&full_path).expect("read full aiff");
        let part_path = dir.path().join("growing.aiff");
        let head = 12_000usize; // header + ~0.13 s audio, < STREAM_PROBE_BYTES
        std::fs::write(&part_path, &all[..head]).expect("write head");

        let progress = StreamProgress::new();
        progress.set_len(head as u64);
        progress.set_stall_timeout(Duration::from_millis(150));
        let mut decoder =
            Decoder::open_stream(&part_path, Arc::clone(&progress)).expect("probe partial aiff");
        let mut frames = 0usize;
        for _ in 0..4 {
            let mut block = Vec::new();
            match decoder.read(&mut block) {
                Ok(n) => frames += n,
                Err(_) => break,
            }
        }
        assert!(frames > 0, "AIFF must decode frames from initial bytes");

        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(&part_path)
                .expect("append");
            f.write_all(&all[head..]).expect("append rest");
        }
        progress.set_len(all.len() as u64);
        progress.finish();
        let mut rest = Vec::new();
        for _ in 0..1_000 {
            let before = rest.len();
            decoder.read(&mut rest).expect("read remainder");
            if rest.len() == before && decoder.is_finished() {
                break;
            }
            if rest.len() / 2 > 90_000 {
                break;
            }
        }
        let total = frames + rest.len() / 2;
        assert!(
            total >= 87_000,
            "2 s AIFF at 44.1 kHz should yield ~88200 frames, got {total}"
        );
    }

    #[test]
    fn decodes_a_generated_aiff() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tone.aiff");
        write_sine_aiff(&path, 0.5, 44_100, 440.0);

        let mut decoder = Decoder::open(&path).expect("open aiff");
        assert_eq!(decoder.sample_rate(), 44_100);
        assert_eq!(decoder.source_channels(), 2);
        assert_eq!(decoder.format_name(), "aiff");
        let mut frames = 0usize;
        let mut samples = Vec::new();
        loop {
            let mut block = Vec::new();
            let decoded = decoder.read(&mut block).expect("read aiff");
            if decoded == 0 {
                break;
            }
            frames += decoded;
            samples.extend_from_slice(&block);
            assert!(frames < 44_100 * 4, "decoder did not stop");
        }
        assert!(
            (20_000..=23_000).contains(&frames),
            "expected about 22050 frames, got {frames}"
        );
        assert!(samples.iter().any(|sample| sample.abs() > 0.1));
        assert!(decoder.is_finished());
    }

    #[test]
    fn unplayable_formats_are_rejected() {
        // A .ape with garbage bytes is not decodable; the error must be an error, not a panic.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lossless.ape");
        std::fs::write(&path, b"MAC \x96\x0f not really an ape file").expect("write");
        let err = Decoder::open(&path).expect_err("ape must not decode");
        let message = err.to_string();
        assert!(!message.is_empty());
        assert!(
            matches!(err, MError::Unsupported(_) | MError::Decode(_)),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn cue_pregap_emits_silence_then_segment_audio_and_seeks_into_pregap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("image.wav");
        write_sine_wav(&path, 3.0, 44_100, 220.0);

        let mut track = Track::local(&path);
        track.audio_path = Some(path.clone());
        track.path = Some(PathBuf::from(format!("{}#cue=02", path.display())));
        track.segment_start_ms = 1_000;
        track.segment_end_ms = Some(2_000);
        track.segment_pregap_ms = 500;
        track.duration_ms = 1_500;

        let mut decoder = Decoder::open_track(&track).expect("open pregap segment");
        assert!(
            (1_450..=1_550).contains(&decoder.duration_ms()),
            "{}",
            decoder.duration_ms()
        );
        assert_eq!(decoder.position_ms(), 0);

        // First 400 ms (inside the 500 ms pregap): all zeros.
        let mut pregap_frames = 0usize;
        while pregap_frames < (rate_frames(400, 44_100)) {
            let mut block = Vec::new();
            let got = decoder.read(&mut block).expect("read pregap");
            assert!(got > 0);
            assert!(block.iter().all(|s| *s == 0.0), "pregap must be silence");
            pregap_frames += got;
        }

        // Seek back to 100 ms (inside pregap) -> silence again, then audio after 500 ms.
        decoder.seek(100).expect("seek into pregap");
        assert!((90..=110).contains(&decoder.position_ms()));
        let mut zeros = Vec::new();
        while decoder.position_ms() < 500 {
            let mut block = Vec::new();
            decoder.read(&mut block).expect("read into pregap");
            zeros.extend_from_slice(&block);
        }
        assert!(zeros.iter().all(|s| *s == 0.0));
        let mut audio_frames = 0usize;
        let mut non_silent = 0usize;
        loop {
            let mut block = Vec::new();
            let got = decoder.read(&mut block).expect("read audio part");
            if got == 0 {
                break;
            }
            audio_frames += got;
            non_silent += block.iter().filter(|s| s.abs() > 0.1).count();
        }
        assert!(
            non_silent > 10_000,
            "segment audio after pregap must be audible"
        );
        assert!(
            (43_000..=45_500).contains(&audio_frames),
            "expected ~1 s audio after pregap, got {audio_frames} frames (pos {})",
            decoder.position_ms()
        );
        assert!(
            (1_490..=1_510).contains(&decoder.position_ms()),
            "{}",
            decoder.position_ms()
        );
    }

    #[test]
    fn mp4_without_moov_before_mdat_cannot_stream_while_growing() {
        // PART-07 m4a spike (v0.7.0): when moov sits after mdat, Symphonia's
        // non-seekable IsoMp4Reader stops at the first mdat header and rejects
        // the stream with `missing moov atom` before mdat bytes have downloaded.
        // That is why m4a/mp4 must stay on the whole-file route unless a
        // download-level fallback verifies moov placement first.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("moov_at_end.m4a");
        let mut head = Vec::new();
        // ftyp atom (32 bytes): size 32, type 'ftyp', payload 24 bytes
        head.extend_from_slice(&32u32.to_be_bytes());
        head.extend_from_slice(b"ftyp");
        head.extend_from_slice(b"M4A     M4A isom");
        // mdat atom header declaring 10 MiB of audio not yet downloaded
        head.extend_from_slice(&(10 * 1024 * 1024u32).to_be_bytes());
        head.extend_from_slice(b"mdat");
        head.extend_from_slice(&[0u8; 4_096]);
        std::fs::write(&path, &head).expect("write partial mp4");

        let progress = StreamProgress::new();
        progress.set_len(head.len() as u64);
        progress.set_stall_timeout(Duration::from_millis(60));
        let result = Decoder::open_stream(&path, Arc::clone(&progress));
        match result {
            Ok(_) => panic!("moov-at-end MP4 must not probe from partial mdat"),
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains("moov"),
                    "expected missing-moov error, got: {msg}"
                );
            }
        }
    }

    fn rate_frames(ms: u64, rate: u32) -> usize {
        (ms * u64::from(rate) / 1_000) as usize
    }

    #[test]
    fn cue_segment_reads_only_its_window_and_seeks_relative() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("image.wav");
        write_sine_wav(&path, 3.0, 44_100, 220.0);

        // Middle segment [1 s, 2 s) of a 3 s image.
        let mut track = Track::local(&path);
        track.audio_path = Some(path.clone());
        track.path = Some(PathBuf::from(format!("{}#cue=02", path.display())));
        track.segment_start_ms = 1_000;
        track.segment_end_ms = Some(2_000);
        track.duration_ms = 1_000;
        let mut decoder = Decoder::open_track(&track).expect("open segment");
        assert_eq!(decoder.path(), path.as_path(), "decodes the real image");
        assert!(
            (950..=1_050).contains(&decoder.duration_ms()),
            "segment duration: {}",
            decoder.duration_ms()
        );
        assert!(
            decoder.position_ms() < 20,
            "segment starts at 0: {}",
            decoder.position_ms()
        );

        let mut frames = 0usize;
        let mut samples = Vec::new();
        loop {
            let mut block = Vec::new();
            let got = decoder.read(&mut block).expect("read segment");
            if got == 0 {
                break;
            }
            frames += got;
            samples.extend_from_slice(&block);
        }
        assert!(
            (43_000..=45_500).contains(&frames),
            "1 s at 44.1 kHz should decode about 44100 frames, got {frames}"
        );
        assert!(
            samples.iter().any(|s| s.abs() > 0.1),
            "audio must be audible"
        );
        assert!(decoder.is_finished());
        assert!(
            (990..=1_010).contains(&decoder.position_ms()),
            "end of segment: {}",
            decoder.position_ms()
        );

        // Seek is relative to the segment start.
        let mut decoder = Decoder::open_track(&track).expect("reopen segment");
        decoder.seek(500).expect("seek within segment");
        assert!(
            (470..=530).contains(&decoder.position_ms()),
            "relative seek position: {}",
            decoder.position_ms()
        );
        let mut block = Vec::new();
        let got = decoder.read(&mut block).expect("read after seek");
        assert!(got > 0);
        // Seeking past the segment clamps to its end instead of running into the next track.
        decoder.seek(5_000).expect("clamped seek");
        assert!((990..=1_010).contains(&decoder.position_ms()));
        let mut end = Vec::new();
        assert_eq!(decoder.read(&mut end).expect("read at end"), 0);

        // Last track (end = None) plays from its INDEX 01 to the end of the image.
        let mut last = Track::local(&path);
        last.audio_path = Some(path.clone());
        last.path = Some(PathBuf::from(format!("{}#cue=03", path.display())));
        last.segment_start_ms = 2_000;
        last.segment_end_ms = None;
        let mut decoder = Decoder::open_track(&last).expect("open last segment");
        assert!(
            (950..=1_050).contains(&decoder.duration_ms()),
            "last track duration: {}",
            decoder.duration_ms()
        );
        let mut total = 0usize;
        loop {
            let mut block = Vec::new();
            let got = decoder.read(&mut block).expect("read last segment");
            if got == 0 {
                break;
            }
            total += got;
        }
        assert!(
            (43_000..=45_500).contains(&total),
            "last track should still end at the image end, got {total} frames"
        );
    }

    #[test]
    fn seeks_to_a_position() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("seek.wav");
        write_sine_wav(&path, 2.0, 44_100, 220.0);

        let mut decoder = Decoder::open(&path).expect("open wav");
        decoder.seek(1_000).expect("seek");
        assert!(
            (950..=1_050).contains(&decoder.position_ms()),
            "position after seek: {}",
            decoder.position_ms()
        );
        let mut block = Vec::new();
        let frames = decoder.read(&mut block).expect("read");
        assert!(frames > 0);
    }

    #[test]
    fn stereo_conversion_handles_mono_and_surround() {
        let mut out = Vec::new();
        assert_eq!(to_stereo(&[0.25, -0.5], 1, &mut out), 2);
        assert_eq!(out, vec![0.25, 0.25, -0.5, -0.5]);

        out.clear();
        assert_eq!(to_stereo(&[0.1, 0.2, 0.3, 0.4], 2, &mut out), 2);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);

        out.clear();
        // 5.1: front-left, front-right, centre, lfe, back-left, back-right
        let surround = [
            1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0,
        ];
        assert_eq!(to_stereo(&surround, 6, &mut out), 2);
        assert_eq!(out, vec![1.0, 2.0, 7.0, 8.0]);

        out.clear();
        assert_eq!(to_stereo(&[1.0], 0, &mut out), 0);
        assert!(out.is_empty());
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        let err = Decoder::open(Path::new("/does/not/exist/nope.flac"));
        assert!(err.is_err());
    }

    /// A WAV that is still being written must decode from the bytes that have arrived, blocking
    /// for the rest instead of stopping at the first chunk boundary.
    #[test]
    fn decode_reads_a_growing_wav() {
        const RATE: u32 = 44_100;
        const SECONDS: u32 = 2;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("growing.wav");
        let pcm = sine_pcm(SECONDS as f32, RATE, 440.0);
        assert!(pcm.len() > 4, "sanity: the tone has audio");

        // The header already declares the final size; only a quarter of the samples exist yet.
        let first = pcm.len() / 4;
        {
            let mut handle = File::create(&path).expect("create wav");
            handle
                .write_all(&wav_header(RATE, 2, pcm.len() as u32))
                .expect("header");
            handle.write_all(&pcm[..first]).expect("first samples");
            handle.flush().expect("flush");
        }

        let progress = StreamProgress::new();
        progress.set_len((44 + first) as u64);
        let mut decoder = Decoder::open_stream(&path, Arc::clone(&progress)).expect("open stream");
        assert_eq!(decoder.sample_rate(), RATE);
        assert_eq!(decoder.source_channels(), 2);

        // Append the rest in chunks while the decoder reads, so it really has to wait for data.
        let writer = {
            let path = path.clone();
            let progress = Arc::clone(&progress);
            let rest = pcm[first..].to_vec();
            let chunk_len = rest.len() / 4;
            thread::spawn(move || {
                let mut handle = OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .expect("append samples");
                let mut written = (44 + first) as u64;
                for chunk in rest.chunks(chunk_len.max(1)) {
                    thread::sleep(Duration::from_millis(20));
                    handle.write_all(chunk).expect("append");
                    handle.flush().expect("flush");
                    written += chunk.len() as u64;
                    progress.set_len(written);
                }
                progress.finish();
            })
        };

        let mut frames = 0usize;
        let mut samples = Vec::new();
        while frames < RATE as usize {
            let mut block = Vec::new();
            let decoded = decoder.read(&mut block).expect("read growing wav");
            if decoded == 0 {
                break;
            }
            frames += decoded;
            samples.extend_from_slice(&block);
        }
        writer.join().expect("writer");

        assert!(
            frames >= RATE as usize,
            "expected at least one second of frames, got {frames}"
        );
        assert_eq!(
            samples.len(),
            frames * 2,
            "output must be stereo interleaved"
        );
        assert!(
            samples.iter().any(|sample| sample.abs() > 0.1),
            "decoded sine must contain signal"
        );
    }
}

#[cfg(test)]
mod v050_stream_starvation_tests {
    use super::*;
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::sync::Arc;
    use std::time::Duration;

    fn wav_bytes(seconds: f32, rate: u32) -> Vec<u8> {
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
            let sample = ((std::f32::consts::TAU * 440.0 * t).sin() * 0.4 * i16::MAX as f32) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn stream_starvation_reports_timed_out_io_then_resumes_from_same_position() {
        const RATE: u32 = 48_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("growing.wav");
        let all = wav_bytes(1.0, RATE);
        let first_len = 60_000usize; // header declares full length; > probe window
        {
            let mut f = File::create(&path).expect("create");
            f.write_all(&all[..first_len]).expect("first chunk");
        }
        let progress = StreamProgress::new();
        progress.set_len(first_len as u64);
        progress.set_stall_timeout(Duration::from_millis(80));
        let mut decoder = Decoder::open_stream(&path, Arc::clone(&progress)).expect("open stream");
        let mut frames = 0usize;
        let mut block = Vec::new();
        let mut stalled = false;
        for _ in 0..200 {
            block.clear();
            match decoder.read(&mut block) {
                Ok(0) => break,
                Ok(n) => frames += n,
                Err(err) => {
                    assert!(
                        matches!(&err, MError::Io(io_err) if io_err.kind() == std::io::ErrorKind::TimedOut),
                        "starvation must be TimedOut Io, got {err:?}"
                    );
                    stalled = true;
                    break;
                }
            }
        }
        assert!(
            stalled,
            "decoder should have caught up and reported a stall"
        );
        assert!(frames > 0, "audio decoded before the stall must be kept");

        // Writer resumes with the rest of the file and finishes the stream.
        {
            let mut f = OpenOptions::new().append(true).open(&path).expect("append");
            f.write_all(&all[first_len..]).expect("remaining bytes");
        }
        progress.set_len(all.len() as u64);
        progress.finish();

        let mut resumed_frames = 0usize;
        for _ in 0..500 {
            block.clear();
            let n = decoder.read(&mut block).expect("read after recovery");
            if n == 0 {
                break;
            }
            assert!(block.iter().all(|s| s.is_finite()), "no NaN after recovery");
            resumed_frames += n;
        }
        let total = frames + resumed_frames;
        assert!(
            total >= RATE as usize - 200,
            "resume must continue from the exact position without losing audio: total {total}"
        );
        assert!(
            total <= RATE as usize + 2_000,
            "resume must not duplicate audio: total {total}"
        );
    }
}

#[cfg(test)]
mod v050_stream_decode_tests {
    use super::*;
    use std::io::Write;
    use std::time::{Duration, Instant};

    fn wav_bytes(seconds: f32, rate: u32) -> Vec<u8> {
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
            let sample = ((std::f32::consts::TAU * 440.0 * t).sin() * 0.4 * i16::MAX as f32) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn decode_error_preserves_io_kind_and_maps_unseekable_to_would_block() {
        let path = Path::new("stream.wav");
        for kind in [
            io::ErrorKind::TimedOut,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Interrupted,
        ] {
            let err = SymphoniaError::IoError(io::Error::new(kind, "io"));
            match Decoder::decode_error(path, &err) {
                MError::Io(io_err) => assert_eq!(io_err.kind(), kind),
                other => panic!("expected Io({kind:?}), got {other:?}"),
            }
        }
        for kind in [SeekErrorKind::ForwardOnly, SeekErrorKind::Unseekable] {
            let label = format!("{kind:?}");
            let err = SymphoniaError::SeekError(kind);
            match Decoder::decode_error(path, &err) {
                MError::Io(io_err) => assert_eq!(io_err.kind(), io::ErrorKind::WouldBlock),
                other => panic!("expected WouldBlock for {label}, got {other:?}"),
            }
        }
        let decode = SymphoniaError::DecodeError("corrupt");
        assert!(matches!(
            Decoder::decode_error(path, &decode),
            MError::Decode(_)
        ));
    }

    #[test]
    fn nonblocking_open_does_not_wait_for_missing_header_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("stream.wav");
        {
            let mut file = File::create(&path).expect("create");
            file.write_all(b"RIFF").expect("partial header");
        }
        let progress = StreamProgress::new();
        progress.set_len(4);
        progress.set_stall_timeout(Duration::from_secs(10));
        let started = Instant::now();
        let result = Decoder::open_stream_nonblocking(&path, Arc::clone(&progress));
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "non-blocking open must not wait for the stall timeout"
        );
        match result {
            Ok(_) => panic!("incomplete header must not probe successfully"),
            Err(MError::Io(err)) => assert!(
                matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::UnexpectedEof
                ),
                "unexpected io kind: {err:?}"
            ),
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn incremental_discard_to_yields_on_starvation_and_finishes_when_bytes_arrive() {
        const RATE: u32 = 8_000;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("growing.wav");
        let all = wav_bytes(2.0, RATE);
        let first_len = 44 + 4_200 * 4; // >16 KiB probe window (~0.53 s of stereo 16-bit PCM)
        {
            let mut file = File::create(&path).expect("create");
            file.write_all(&all[..first_len]).expect("first chunk");
        }
        let progress = StreamProgress::new();
        progress.set_len(first_len as u64);
        progress.set_stall_timeout(Duration::from_secs(10));
        let mut decoder = Decoder::open_stream(&path, Arc::clone(&progress)).expect("open stream");
        decoder.set_nonblocking(true);

        // Target is 1.5 s: beyond the published 0.5 s.
        let started = Instant::now();
        let mut hit_would_block = false;
        for _ in 0..64 {
            match decoder.discard_to(1_500, 2) {
                Ok(true) => break,
                Ok(false) => {}
                Err(MError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {
                    hit_would_block = true;
                    break;
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert!(
            hit_would_block,
            "incremental discard must yield when the stream runs dry"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "discard_to must not block on missing bytes"
        );

        // Publish the rest and finish; the same seek continues from the current position.
        {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("append");
            file.write_all(&all[first_len..]).expect("remaining");
        }
        progress.set_len(all.len() as u64);
        progress.finish();
        let mut done = false;
        for _ in 0..512 {
            if decoder.discard_to(1_500, 2).expect("resume discard") {
                done = true;
                break;
            }
        }
        assert!(done, "discard_to must reach the target after bytes arrive");
        assert!(
            (decoder.position_ms() as i64 - 1_500).abs() <= 5,
            "position {} should be at the target",
            decoder.position_ms()
        );
        let mut block = Vec::new();
        let frames = decoder.read(&mut block).expect("read after seek");
        assert!(frames > 0, "audio must continue from the target");
        assert!(block.iter().all(|s| s.is_finite()));
    }
}
