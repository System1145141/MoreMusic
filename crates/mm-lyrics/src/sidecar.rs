//! Locating lyrics for a track: embedded USLT tags and .lrc / .krc sidecar files.
//!
//! Selection follows [LyricsSettings]:
//!
//! | prefer_embedded | scan_sidecar | order |
//! |-----------------|--------------|-------|
//! | false | true  | sidecar .krc, sidecar .lrc, embedded |
//! | true  | true  | embedded, sidecar .krc, sidecar .lrc |
//! | false | false | embedded (sidecar scan off) |
//! | true  | false | embedded |
//!
//! Sidecars are looked up next to the audio file as STem.krc, STem.lrc (then the
//! upper-case variants for case-sensitive filesystems). A .krc that fails to decrypt
//! is skipped instead of aborting the search.

use std::path::{Path, PathBuf};

use lofty::file::TaggedFileExt;
use lofty::tag::{ItemKey, Tag};
use mm_core::{Lyrics, LyricsSettings, Track};

use crate::krc::{decrypt_krc, encrypt_krc, parse_krc};
use crate::lrc::parse_lrc;

/// Where a lyric document came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricSource {
    /// USLT (or equivalent) tag inside the audio file.
    Embedded(String),
    /// A sidecar file next to the audio file.
    Sidecar {
        /// Path of the sidecar file.
        path: PathBuf,
        /// Which parser the text belongs to.
        kind: LyricKind,
        /// Decrypted file contents.
        text: String,
    },
}

/// Sidecar flavours we understand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricKind {
    /// Plain LRC text.
    Lrc,
    /// Kugou word-level lyrics (decrypted to text).
    Krc,
}

impl LyricKind {
    /// Lower-case label stored in [Lyrics::format].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lrc => "lrc",
            Self::Krc => "krc",
        }
    }
}

impl LyricSource {
    /// Source label ("embedded", "lrc" or "krc").
    pub fn label(&self) -> &'static str {
        match self {
            Self::Embedded(_) => "embedded",
            Self::Sidecar { kind, .. } => kind.as_str(),
        }
    }

    /// The raw lyric text.
    pub fn text(&self) -> &str {
        match self {
            Self::Embedded(text) => text,
            Self::Sidecar { text, .. } => text,
        }
    }

    /// Path of the sidecar file, when there is one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Embedded(_) => None,
            Self::Sidecar { path, .. } => Some(path.as_path()),
        }
    }

    /// Parse this source into a [Lyrics] document.
    pub fn parse(&self) -> Lyrics {
        match self {
            Self::Embedded(text) => {
                let mut lyrics = parse_lrc(text);
                lyrics.format = "embedded".to_string();
                lyrics
            }
            Self::Sidecar {
                kind: LyricKind::Krc,
                text,
                ..
            } => parse_krc(text),
            Self::Sidecar { text, .. } => parse_lrc(text),
        }
    }

    /// Parse and then apply the lyric settings (script variant + offset).
    ///
    /// Both sources go through the same path, so an embedded USLT tag and a
    /// `.lrc` file are converted identically.
    pub fn parse_with(&self, settings: &LyricsSettings) -> Lyrics {
        let mut lyrics = self.parse();
        crate::apply_settings(&mut lyrics, settings);
        lyrics
    }
}

/// Pick the lyric source for a track, following the settings matrix.
pub fn find_lyrics(track: &Track, settings: &LyricsSettings) -> Option<LyricSource> {
    let sidecar = if settings.scan_sidecar {
        track
            .path
            .as_deref()
            .and_then(sidecar_lyrics)
            .map(|(path, kind, text)| LyricSource::Sidecar { path, kind, text })
    } else {
        None
    };
    let embedded = track
        .path
        .as_deref()
        .and_then(embedded_lyrics)
        .map(LyricSource::Embedded);
    choose_source(embedded, sidecar, settings)
}

/// Sidecar source of a track when `lyrics.scanSidecar` is handled by the caller.
///
/// The app combines this with a cached embedded-lyrics text via
/// [`choose_source`] so the database cache replaces the tag read while the
/// preference matrix stays in one place.
pub fn sidecar_source(track: &Track, settings: &LyricsSettings) -> Option<LyricSource> {
    if !settings.scan_sidecar {
        return None;
    }
    let path = track.path.as_deref()?;
    sidecar_lyrics(path).map(|(path, kind, text)| LyricSource::Sidecar { path, kind, text })
}

/// Pure preference rule, split out so the matrix is testable without real files.
///
/// `embedded` is what the caller found (a cached USLT text or an on-demand tag
/// read); `sidecar` is from [`sidecar_source`]. Exposed for the app's
/// embedded-lyrics cache path.
pub fn choose_source(
    embedded: Option<LyricSource>,
    sidecar: Option<LyricSource>,
    settings: &LyricsSettings,
) -> Option<LyricSource> {
    let sidecar = if settings.scan_sidecar { sidecar } else { None };
    let (first, second) = if settings.prefer_embedded {
        (embedded, sidecar)
    } else {
        (sidecar, embedded)
    };
    first.or(second)
}

/// Convenience wrapper: locate, parse and apply the settings to a track's lyrics.
///
/// Sidecar and embedded sources both come out converted to `settings.script`
/// with `settings.offset_ms` installed, so the UI only has to render
/// `line.text` and let `Lyrics::active_index` handle the timing.
pub fn load_lyrics(track: &Track, settings: &LyricsSettings) -> Option<Lyrics> {
    find_lyrics(track, settings).map(|source| source.parse_with(settings))
}

/// Read the USLT / UNSYNCEDLYRICS tag of an audio file.
///
/// Every tag in the file is checked, not just the primary one, so MP4 ilst, Vorbis
/// comments and ID3v2 all work. Lofty maps ID3v2 `USLT` and Vorbis
/// `UNSYNCEDLYRICS` to [`ItemKey::UnsyncLyrics`] (not [`ItemKey::Lyrics`]), so
/// both keys must be probed or common MP3/FLAC embedded lyrics are missed.
pub fn embedded_lyrics(path: &Path) -> Option<String> {
    let tagged = lofty::read_from_path(path).ok()?;
    lyrics_from_tags(tagged.tags())
}

/// First usable lyric text among every tag on a file.
///
/// Split out from [embedded_lyrics] so the key handling can be tested without
/// crafting a full audio container: MP4 `©lyr` and ID3v2 `SYLT` map to
/// [`ItemKey::Lyrics`], while ID3v2 `USLT` / Vorbis `UNSYNCEDLYRICS` map to
/// [`ItemKey::UnsyncLyrics`].
fn lyrics_from_tags(tags: &[Tag]) -> Option<String> {
    for tag in tags {
        for key in [ItemKey::Lyrics, ItemKey::UnsyncLyrics] {
            let Some(raw) = tag.get_string(key) else {
                continue;
            };
            // Some writers separate multiple languages with a lone NUL byte.
            let text = raw
                .split('\u{0}')
                .find(|part| !part.trim().is_empty())
                .map(str::trim)
                .filter(|part| !part.is_empty());
            if let Some(text) = text {
                return Some(text.to_string());
            }
        }
    }
    None
}

/// Look for STem.krc / STem.lrc next to the audio file.
pub fn sidecar_lyrics(audio_path: &Path) -> Option<(PathBuf, LyricKind, String)> {
    let parent = audio_path.parent()?;
    // Keep the stem as an OsStr: lossy conversion turned non-UTF-8 bytes into
    // U+FFFD and could never locate a sidecar next to such an audio file (even
    // though `save_alongside` writes it under the real stem).
    let stem = audio_path.file_stem()?;
    for extension in ["krc", "lrc", "KRC", "LRC"] {
        let candidate = sibling(parent, stem, extension);
        if !candidate.is_file() {
            continue;
        }
        if extension.eq_ignore_ascii_case("krc") {
            let bytes = match std::fs::read(&candidate) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            };
            let plain = match decrypt_krc(&bytes) {
                Ok(plain) => plain,
                Err(_) => continue,
            };
            let text = match String::from_utf8(plain) {
                Ok(text) => text,
                Err(_) => continue,
            };
            if text.trim().is_empty() {
                continue;
            }
            return Some((candidate, LyricKind::Krc, text));
        }
        match std::fs::read_to_string(&candidate) {
            Ok(text) if !text.trim().is_empty() => {
                return Some((candidate, LyricKind::Lrc, text));
            }
            _ => continue,
        }
    }
    None
}

/// Parse a provider payload into a document, preferring KRC over LRC.
///
/// A blank or unparsable KRC payload falls through to the LRC text, so a provider
/// that returns an empty "krc" field with usable LRC still yields lyrics.
pub(crate) fn parse_provider(krc: Option<&str>, lrc: Option<&str>) -> Option<Lyrics> {
    if let Some(text) = non_blank(krc) {
        let lyrics = parse_krc(text);
        if !lyrics.lines.is_empty() {
            return Some(lyrics);
        }
    }
    if let Some(text) = non_blank(lrc) {
        let lyrics = parse_lrc(text);
        if !lyrics.lines.is_empty() {
            return Some(lyrics);
        }
    }
    None
}

/// Write `<stem>.krc` (encrypted) and `<stem>.lrc` (UTF-8) next to `audio`.
///
/// Existing files are never replaced and a failing write is simply skipped, so a
/// read-only music folder does not turn into an error. Directories are not created:
/// the payload belongs next to an audio file that already exists.
pub(crate) fn write_alongside(audio: &Path, krc: Option<&str>, lrc: Option<&str>) -> Vec<PathBuf> {
    let Some(parent) = audio.parent() else {
        return Vec::new();
    };
    let Some(stem) = audio.file_stem() else {
        return Vec::new();
    };

    let mut written: Vec<PathBuf> = Vec::new();
    if let Some(text) = non_blank(krc) {
        let target = sibling(parent, stem, "krc");
        if !exists_ignoring_case(parent, stem, "krc") {
            let payload = encrypt_krc(text);
            if !payload.is_empty() && std::fs::write(&target, payload).is_ok() {
                written.push(target);
            }
        }
    }
    if let Some(text) = non_blank(lrc) {
        let target = sibling(parent, stem, "lrc");
        if !exists_ignoring_case(parent, stem, "lrc")
            && std::fs::write(&target, text.as_bytes()).is_ok()
        {
            written.push(target);
        }
    }
    written
}

/// `<parent>/<stem>.<extension>`, built without touching the stem's own dots.
fn sibling(parent: &Path, stem: &std::ffi::OsStr, extension: &str) -> PathBuf {
    let mut name = stem.to_os_string();
    name.push(".");
    name.push(extension);
    parent.join(name)
}

/// Whether `<stem>.<extension>` is already present in either casing this crate writes.
///
/// [sidecar_lyrics] accepts both `<stem>.krc` and `<stem>.KRC`, so an existing
/// upper-case file must block writing a lower-case duplicate on a case-sensitive
/// filesystem. Only the lower-case name and its upper-case twin are probed — that is
/// the pair the reader (and therefore this app) can have produced; the directory is
/// not scanned for other spellings.
fn exists_ignoring_case(parent: &Path, stem: &std::ffi::OsStr, extension: &str) -> bool {
    sibling(parent, stem, extension).exists()
        || sibling(parent, stem, &extension.to_ascii_uppercase()).exists()
}

/// `Some(text)` unless the payload is missing or whitespace-only.
fn non_blank(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_core::Track;
    use std::fs;
    use tempfile::tempdir;

    /// Write a tiny but valid 16-bit mono PCM WAV file.
    fn write_wav(path: &Path) {
        let sample_rate: u32 = 8_000;
        let channels: u16 = 1;
        let bits: u16 = 16;
        let frames: u32 = 800;
        let data_len = frames * u32::from(channels) * u32::from(bits / 8);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        fs::write(path, bytes).expect("write wav");
    }

    fn sidecar(path: &str, text: &str) -> LyricSource {
        LyricSource::Sidecar {
            path: std::path::PathBuf::from(path),
            kind: LyricKind::Lrc,
            text: text.to_string(),
        }
    }

    #[test]
    fn lrc_sidecar_is_found_and_parsed() {
        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join("song.wav");
        write_wav(&audio);
        fs::write(dir.path().join("song.lrc"), "[00:01.00]hello\n").expect("lrc");

        let track = Track::local(&audio);
        let source = find_lyrics(&track, &LyricsSettings::default()).expect("sidecar lyrics");
        assert_eq!(source.label(), "lrc");
        assert_eq!(source.path(), Some(dir.path().join("song.lrc").as_path()));
        let lyrics = source.parse();
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "hello");
        assert_eq!(lyrics.format, "lrc");
    }

    #[test]
    fn krc_sidecar_wins_over_lrc() {
        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join("song.wav");
        write_wav(&audio);
        fs::write(dir.path().join("song.lrc"), "[00:01.00]plain\n").expect("lrc");
        let krc_doc = "[00:02,000]<0,300,0>word\n";
        fs::write(
            dir.path().join("song.krc"),
            crate::krc::encrypt_krc(krc_doc),
        )
        .expect("krc");

        let track = Track::local(&audio);
        let source = find_lyrics(&track, &LyricsSettings::default()).expect("sidecar");
        assert_eq!(source.label(), "krc");
        let lyrics = source.parse();
        assert_eq!(lyrics.lines[0].text, "word");
        assert_eq!(lyrics.format, "krc");
        assert_eq!(lyrics.lines[0].words.len(), 1);
    }

    #[test]
    fn broken_krc_falls_back_to_lrc() {
        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join("song.wav");
        write_wav(&audio);
        fs::write(dir.path().join("song.krc"), b"not a krc payload").expect("krc");
        fs::write(dir.path().join("song.lrc"), "[00:01.00]plain\n").expect("lrc");

        let track = Track::local(&audio);
        let source = find_lyrics(&track, &LyricsSettings::default()).expect("sidecar");
        assert_eq!(source.label(), "lrc");
    }

    #[test]
    fn preference_matrix() {
        let embedded = LyricSource::Embedded("[00:01.00]tag".to_string());
        let file = sidecar("song.lrc", "[00:01.00]file");
        let mut settings = LyricsSettings::default();

        // Default: the sidecar file wins.
        let picked = choose_source(Some(embedded.clone()), Some(file.clone()), &settings);
        assert_eq!(picked.map(|s| s.label()), Some("lrc"));

        // prefer_embedded flips the order.
        settings.prefer_embedded = true;
        let picked = choose_source(Some(embedded.clone()), Some(file.clone()), &settings);
        assert_eq!(picked.map(|s| s.label()), Some("embedded"));

        // scan_sidecar = false ignores the file entirely but embedded lyrics
        // are still available even when not preferred over a sidecar.
        settings.scan_sidecar = false;
        let picked = choose_source(Some(embedded.clone()), Some(file.clone()), &settings);
        assert_eq!(picked.map(|s| s.label()), Some("embedded"));
        settings.prefer_embedded = false;
        let picked = choose_source(Some(embedded.clone()), Some(file.clone()), &settings);
        assert_eq!(
            picked.map(|s| s.label()),
            Some("embedded"),
            "turning sidecar scanning off must not hide embedded tags"
        );
        assert!(choose_source(None, Some(file.clone()), &settings).is_none());

        // Only one candidate: it is used regardless of preference.
        settings.scan_sidecar = true;
        settings.prefer_embedded = false;
        let picked = choose_source(Some(embedded.clone()), None, &settings);
        assert_eq!(picked.map(|s| s.label()), Some("embedded"));
        let picked = choose_source(None, Some(file), &settings);
        assert_eq!(picked.map(|s| s.label()), Some("lrc"));

        // Nothing at all.
        assert!(choose_source(None, None, &settings).is_none());
    }

    #[test]
    fn embedded_source_parses_with_its_own_label() {
        let source = LyricSource::Embedded("[00:02.00]from the tag".to_string());
        let lyrics = source.parse();
        assert_eq!(lyrics.format, "embedded");
        assert_eq!(lyrics.lines[0].text, "from the tag");
    }

    #[test]
    fn plain_wav_has_no_embedded_lyrics() {
        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join("plain.wav");
        write_wav(&audio);
        assert!(embedded_lyrics(&audio).is_none());
        assert!(embedded_lyrics(&dir.path().join("missing.wav")).is_none());
    }

    #[test]
    fn unsynced_lyrics_key_is_read_from_every_tag() {
        use lofty::tag::TagType;

        // ID3v2 USLT and Vorbis UNSYNCEDLYRICS both land in UnsyncLyrics.
        let mut id3 = Tag::new(TagType::Id3v2);
        assert!(id3.insert_text(ItemKey::UnsyncLyrics, "[00:01.00]from uslt".into()));
        assert_eq!(
            lyrics_from_tags(std::slice::from_ref(&id3)).as_deref(),
            Some("[00:01.00]from uslt")
        );
        let mut vorbis = Tag::new(TagType::VorbisComments);
        assert!(vorbis.insert_text(
            ItemKey::UnsyncLyrics,
            "[00:01.00]from vorbis\u{0}[00:01.00]other language".into()
        ));
        assert_eq!(
            lyrics_from_tags(std::slice::from_ref(&vorbis)).as_deref(),
            Some("[00:01.00]from vorbis"),
            "NUL-separated language variants keep the first non-empty one"
        );
        let mut mp4 = Tag::new(TagType::Mp4Ilst);
        assert!(mp4.insert_text(ItemKey::Lyrics, "[00:01.00]from mp4".into()));
        assert_eq!(
            lyrics_from_tags(&[id3, vorbis, mp4]).as_deref(),
            Some("[00:01.00]from uslt")
        );
        assert!(lyrics_from_tags(&[]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn sidecar_is_found_for_a_non_utf8_stem() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join(OsString::from_vec(b"caf\xe9.wav".to_vec()));
        write_wav(&audio);
        let lrc = dir.path().join(OsString::from_vec(b"caf\xe9.lrc".to_vec()));
        fs::write(&lrc, "[00:01.00]caf\u{e9}\n").expect("lrc");
        let track = Track::local(&audio);
        let source = find_lyrics(&track, &LyricsSettings::default()).expect("sidecar");
        assert_eq!(source.path(), Some(lrc.as_path()));
        assert_eq!(source.parse().lines[0].text, "caf\u{e9}");
    }

    #[test]
    fn missing_files_yield_nothing() {
        let track = Track::local("C:/definitely/not/here/song.flac");
        assert!(find_lyrics(&track, &LyricsSettings::default()).is_none());
    }

    #[test]
    fn load_lyrics_applies_script_and_offset() {
        use mm_core::ScriptVariant;

        let dir = tempdir().expect("tempdir");
        let audio = dir.path().join("song.wav");
        write_wav(&audio);
        fs::write(dir.path().join("song.lrc"), "[00:01.00]我们都说国语\n").expect("lrc");
        let track = Track::local(&audio);

        let settings = LyricsSettings {
            script: ScriptVariant::Traditional,
            offset_ms: 200,
            ..LyricsSettings::default()
        };
        let lyrics = load_lyrics(&track, &settings).expect("lyrics");
        assert_eq!(lyrics.lines[0].text, "我們都說國語");
        assert_eq!(lyrics.script, ScriptVariant::Traditional);
        assert_eq!(lyrics.offset_ms, 200);
        // The offset is a field, so the timestamps stay untouched.
        assert_eq!(lyrics.lines[0].start_ms, 1_000);

        // Default settings keep the file exactly as written.
        let raw = load_lyrics(&track, &LyricsSettings::default()).expect("lyrics");
        assert_eq!(raw.lines[0].text, "我们都说国语");
        assert_eq!(raw.offset_ms, 0);
    }

    #[test]
    fn embedded_source_is_converted_too() {
        use mm_core::ScriptVariant;

        let source = LyricSource::Embedded("[00:01.00]我们都说国语".to_string());
        let settings = LyricsSettings {
            script: ScriptVariant::Traditional,
            ..LyricsSettings::default()
        };
        let lyrics = source.parse_with(&settings);
        assert_eq!(lyrics.format, "embedded");
        assert_eq!(lyrics.lines[0].text, "我們都說國語");
        assert_eq!(source.parse().lines[0].text, "我们都说国语");
    }
}
