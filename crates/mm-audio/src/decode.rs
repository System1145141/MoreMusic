//! File decoding: every supported format is turned into interleaved stereo f32.
//!
//! Supported containers/codecs (the ones the reference app plays): MP3, FLAC, M4A (AAC and ALAC),
//! Ogg Vorbis and WAV/PCM. The format is detected twice: first from the file extension (a cheap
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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mm_core::{MError, Result as MResult, Track};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use crate::stream_source::{GrowableFile, StreamProgress};

/// Sample rate assumed when neither the container nor the first decoded packet declares one.
const FALLBACK_SAMPLE_RATE: u32 = 44_100;

/// Bytes a growing stream should have before a probe is attempted.
///
/// Probes read a header plus a little look-ahead; starting on a nearly empty file makes some
/// demuxers give up too early. The wait is bounded by [`STREAM_PROBE_TIMEOUT`] so a slow start
/// delays playback by at most that long.
const STREAM_PROBE_BYTES: u64 = 16 * 1024;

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
    position_ms: f64,
    eof: bool,
    /// Stereo frames decoded ahead of the clock (spec discovery and seek trimming).
    pending: Vec<f32>,
    /// Reusable interleaved scratch at the source channel count.
    scratch: Vec<f32>,
    path: PathBuf,
    format: String,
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
        let path = track.path.as_deref().ok_or_else(|| {
            MError::Unsupported(format!("track {} has no local file", track.title))
        })?;
        let mut decoder = Self::open(path)?;
        decoder.apply_track_hints(track);
        Ok(decoder)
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
            match Self::probe_stream(path, Some(ext), &progress) {
                Ok(decoder) => return Ok(decoder),
                Err(err) => first_error = Some(err),
            }
        }
        match Self::probe_stream(path, None, &progress) {
            Ok(decoder) => Ok(decoder),
            Err(err) => Err(first_error.unwrap_or(err)),
        }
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
        Self::probe_source(path, extension, Box::new(file))
    }

    /// [`Decoder::probe`] for a source that a download thread is still writing.
    fn probe_stream(
        path: &Path,
        extension: Option<&str>,
        progress: &Arc<StreamProgress>,
    ) -> MResult<Self> {
        let file = GrowableFile::open(path, Arc::clone(progress))
            .map_err(|err| MError::Decode(format!("cannot open {}: {err}", path.display())))?;
        Self::probe_source(path, extension, Box::new(file))
    }

    /// Probe any media source; shared by the local-file and the growing-stream paths.
    fn probe_source(
        path: &Path,
        extension: Option<&str>,
        source: Box<dyn MediaSource>,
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
            eof: false,
            pending: Vec::new(),
            scratch: Vec::new(),
            path: path.to_path_buf(),
            format,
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

    /// Milliseconds of audio handed out so far.
    pub fn position_ms(&self) -> u64 {
        self.position_ms.max(0.0) as u64
    }

    /// True once the last packet was consumed.
    pub fn is_finished(&self) -> bool {
        self.eof && self.pending.is_empty()
    }

    /// Seek to `ms` using [`SeekMode::Accurate`] plus a short trim so the next sample really is the
    /// requested one (accurate seeks land on a packet boundary at or before the target).
    pub fn seek(&mut self, ms: u64) -> MResult<()> {
        let target = if self.duration_ms > 0 {
            ms.min(self.duration_ms)
        } else {
            ms
        };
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
        self.position_ms = landed as f64;

        if target > landed {
            let delta = target - landed;
            if delta <= MAX_SEEK_TRIM_MS {
                self.trim_to(target)?;
            } else {
                // Far from the boundary: trust the demuxer and let the clock start at the target
                // rather than decoding seconds of audio just to throw it away.
                self.position_ms = target as f64;
            }
        }
        Ok(())
    }

    /// Decode and drop samples until the clock reaches `target_ms`, keeping the overshoot for the
    /// next [`Decoder::read`].
    fn trim_to(&mut self, target_ms: u64) -> MResult<()> {
        let target = target_ms as f64;
        let mut discard = Vec::new();
        for _ in 0..MAX_SEEK_TRIM_MS {
            if self.position_ms + 0.5 >= target || self.eof {
                break;
            }
            discard.clear();
            let frames = self.decode_block(&mut discard)?;
            if frames == 0 {
                break;
            }
        }
        let overshoot_ms = self.position_ms - target;
        if overshoot_ms > 0.0 && self.sample_rate > 0 {
            let stereo = discard.len();
            let frames = stereo / 2;
            let keep = ((overshoot_ms * f64::from(self.sample_rate) / 1_000.0).round() as usize)
                .min(frames);
            if keep > 0 {
                self.pending = discard[(frames - keep) * 2..].to_vec();
            }
        }
        self.position_ms = target;
        Ok(())
    }

    /// Read the next decoded block as stereo interleaved f32.
    ///
    /// Returns the number of **frames** appended to `out`; `0` means end of file.
    pub fn read(&mut self, out: &mut Vec<f32>) -> MResult<usize> {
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
            let appended = to_stereo(&self.scratch, channels, out);
            if self.sample_rate > 0 {
                self.position_ms += appended as f64 * 1_000.0 / f64::from(self.sample_rate.max(1));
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
