//! CUE sheet parser (M3-06, parsing layer only).
//!
//! This module turns a .cue sheet into a [CueSheet] of [CueTrack] entries. It
//! performs no filesystem scanning and does not touch the database or the
//! player: the scanner decides which .cue files to pick up and how the image
//! files they reference map to library rows.
//!
//! # Parsing rules
//!
//! * Text is normalised before parsing: CRLF and lone CR become LF and a
//!   leading UTF-8 BOM is stripped. [parse_cue_file] and [parse_cue_bytes]
//!   accept arbitrary bytes: strict UTF-8 (with or without BOM) is tried
//!   first; when that fails, legacy GB18030 (covers GBK/GB2312) and Shift-JIS
//!   are attempted and the better-scoring error-free decode is used, recorded
//!   in [CueSheet::legacy_encoding]. When no legacy encoding decodes cleanly,
//!   invalid UTF-8 is decoded lossily (U+FFFD replacement) and sets
//!   [CueSheet::lossy_utf8]. [CueSheet::decoding_warning] exposes a message
//!   for scan status/logs. UTF-16 files with a BOM are rejected with a clear
//!   error instead of producing mojibake.
//! * Commands are case-insensitive and may be indented. Arguments are split
//!   into quoted tokens (escaped quote, backslash, newline, tab and CR
//!   escapes; other backslash sequences are kept verbatim so Windows paths
//!   survive) and unquoted whitespace-delimited tokens. Unknown commands are
//!   ignored.
//! * FILE "name" TYPE starts a new image file; every following TRACK belongs
//!   to the nearest preceding FILE. The type token is uppercased and otherwise
//!   kept as written (WAVE, FLAC, MP3, BINARY, ...).
//! * TITLE / PERFORMER before any TRACK are sheet-level metadata (title = album,
//!   performer = default performer). When written inside a FILE block before
//!   its first TRACK they also act as that file's album / default performer.
//!   Inside a TRACK block they belong to the track.
//! * REM KEY VALUE is kept as (KEY, value) with the key uppercased.
//!   Sheet-level REM GENRE and REM DATE additionally fill [CueSheet::genre] and
//!   [CueSheet::date]; track-level REM entries go to [CueTrack::rem]. CATALOG,
//!   SONGWRITER and track-level ISRC are parsed; FLAGS and INDEX 02..INDEX 99
//!   are ignored.
//! * Track numbers must be positive and strictly increasing across the sheet;
//!   each TRACK must declare exactly one INDEX 01. INDEX 01 times must strictly
//!   increase within the same FILE (a new FILE restarts the timeline).
//!   INDEX 00, when present, must not be later than INDEX 01.
//! * [CueTrack::start_ms] is the absolute time of INDEX 01 (relative to the
//!   start of its image file), [CueTrack::index00_ms] records INDEX 00 and
//!   [CueTrack::pregap_ms] records PREGAP; the two pregap forms are kept
//!   separately and may both be present.
//! * Timestamps (mm:ss:ff) use 75 frames per second: ss is 0..=59, ff is
//!   0..=75, and milliseconds are mm * 60_000 + ss * 1_000 + ff * 1_000 / 75
//!   with integer (floor) division. ff = 75 therefore lands exactly on the
//!   next second (:75 = 1000 ms) and carries naturally (01:02:75 = 63_000 ms).
//! * Pre-gap semantics (PART-03, schema v8): for a track after the first AUDIO
//!   track of a FILE, `effective_pregap_ms` is
//!   `max(PREGAP_ms, INDEX01_ms - INDEX00_ms)` (0 when neither exists). A
//!   track's `end_ms` is the start of the next track's pregap in the same FILE
//!   (`next.start_ms - next.effective_pregap_ms()`, falling back to `next.start_ms`
//!   for a non-audio next track); when the next track has INDEX 00 this equals
//!   `next.index00_ms` (or `next.start_ms - PREGAP` when PREGAP is larger than
//!   the INDEX 00..01 gap). The pregap span itself belongs to the NEXT virtual
//!   track as leading silence (see `Track::segment_pregap_ms`), so consecutive
//!   tracks stay contiguous and gapless with no overlap. The first track of a
//!   FILE has no pregap (audio before the first INDEX 01 is file header / HTOA
//!   and is not prepended to track 1). The last track of every FILE has
//!   end_ms = None.
//! * A track without TITLE keeps title = None; [CueTrack::effective_title]
//!   offers the "Track NN" fallback. A track without PERFORMER keeps
//!   performer = None unless its FILE block declared a file-level PERFORMER,
//!   which becomes the track's default; [CueTrack::performer_or] falls back to
//!   [CueSheet::performer] otherwise. [CueTrack::album] is the file-level title
//!   when present, else [CueSheet::title].
//!
//! # Errors
//!
//! Every structural problem is returned as a [CueError] carrying a 1-based line
//! number (0 when the error is not tied to a line, e.g. an empty sheet or an
//! I/O failure) and a Chinese message. [std::fmt::Display] reads
//! 第 N 行：<message>.

use std::fmt;
use std::path::Path;

/// Frames per second in a CUE mm:ss:ff timestamp.
const FRAMES_PER_SECOND: u64 = 75;

/// A parsed CUE sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueSheet {
    /// Sheet-level TITLE (album / release title), when present.
    pub title: Option<String>,
    /// Sheet-level PERFORMER (album artist), when present.
    pub performer: Option<String>,
    /// Sheet-level REM GENRE, when present.
    pub genre: Option<String>,
    /// Sheet-level REM DATE as written (for example "2004"), when present.
    pub date: Option<String>,
    /// Sheet-level CATALOG (often a UPC/EAN), when present.
    pub catalog: Option<String>,
    /// Sheet-level SONGWRITER, when present.
    pub songwriter: Option<String>,
    /// Every sheet-level REM pair in source order, keys uppercased.
    pub rem: Vec<(String, String)>,
    /// Tracks in source order across all FILE blocks.
    pub tracks: Vec<CueTrack>,
    /// True when the source bytes were not valid UTF-8 and were decoded lossily.
    pub lossy_utf8: bool,
    /// Legacy encoding that decoded the source bytes cleanly ("GB18030" or
    /// "Shift_JIS"), when the sheet was not valid UTF-8. None for UTF-8 input
    /// and for lossy fallbacks.
    pub legacy_encoding: Option<&'static str>,
}

impl CueSheet {
    /// Human-readable decoding warning for scan status and logs, when the
    /// source bytes were not UTF-8 (either decoded through a legacy encoding
    /// or lossily). None when the sheet was valid UTF-8.
    pub fn decoding_warning(&self) -> Option<String> {
        if self.lossy_utf8 {
            Some("CUE 编码无法识别，已按 UTF-8 lossy 解码".to_string())
        } else {
            self.legacy_encoding
                .map(|encoding| format!("CUE 文件非 UTF-8，已按 {encoding} 解码"))
        }
    }

    /// Iterate over tracks whose type was AUDIO (data tracks are skipped).
    pub fn audio_tracks(&self) -> impl Iterator<Item = &CueTrack> + '_ {
        self.tracks.iter().filter(|track| track.is_audio)
    }

    /// Iterate over the tracks belonging to file (exact match on [CueTrack::file]).
    ///
    /// Tracks of one file are contiguous in [CueSheet::tracks].
    pub fn tracks_in_file<'a>(&'a self, file: &'a str) -> impl Iterator<Item = &'a CueTrack> + 'a {
        self.tracks
            .iter()
            .filter(move |track| track.file.as_str() == file)
    }
}

/// One virtual track parsed from a CUE sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueTrack {
    /// TRACK number as written (01 -> 1).
    pub number: u32,
    /// Track TITLE; None when absent (see [CueTrack::effective_title]).
    pub title: Option<String>,
    /// Track performer: the track's own PERFORMER, or its FILE block's default
    /// PERFORMER; None when neither was declared (see [CueTrack::performer_or]
    /// for the fallback to [CueSheet::performer]).
    pub performer: Option<String>,
    /// Album: this track's file-level TITLE when present, else sheet TITLE.
    pub album: Option<String>,
    /// Absolute start of INDEX 01 in milliseconds, relative to its image file.
    pub start_ms: u64,
    /// End boundary: the next track's pregap start in the same FILE (its INDEX
    /// 00 when present, or `next INDEX 01 - pregap`); None for the last track
    /// of every FILE.
    pub end_ms: Option<u64>,
    /// Track PREGAP in milliseconds, when present.
    pub pregap_ms: Option<u64>,
    /// Track INDEX 00 in milliseconds, when present.
    pub index00_ms: Option<u64>,
    /// Image file name as written in FILE (not resolved against the sheet path).
    pub file: String,
    /// FILE type token uppercased (WAVE, FLAC, MP3, BINARY, ...), when present.
    pub file_type: Option<String>,
    /// True for TRACK nn AUDIO; false for data tracks such as MODE1/2352.
    pub is_audio: bool,
    /// Track ISRC, when present.
    pub isrc: Option<String>,
    /// Track-level SONGWRITER, when present.
    pub songwriter: Option<String>,
    /// Track-level REM pairs in source order, keys uppercased.
    pub rem: Vec<(String, String)>,
}

impl CueTrack {
    /// Track performer when present, otherwise the sheet-level performer.
    pub fn performer_or<'a>(&'a self, sheet: &'a CueSheet) -> Option<&'a str> {
        self.performer.as_deref().or(sheet.performer.as_deref())
    }

    /// Album: the track's album (file-level title) or the sheet-level title.
    pub fn album_or<'a>(&'a self, sheet: &'a CueSheet) -> Option<&'a str> {
        self.album.as_deref().or(sheet.title.as_deref())
    }

    /// Title, or Track NN when the CUE sheet did not carry a TITLE for this track.
    pub fn effective_title(&self) -> String {
        match self.title.as_deref() {
            Some(title) if !title.trim().is_empty() => title.to_string(),
            _ => format!("Track {:02}", self.number),
        }
    }

    /// Duration in milliseconds of the pregap silence preceding INDEX 01 (see
    /// module docs for the exact formula).
    pub fn effective_pregap_ms(&self) -> u64 {
        let from_index00 = self
            .index00_ms
            .map(|i00| self.start_ms.saturating_sub(i00))
            .unwrap_or(0);
        self.pregap_ms.unwrap_or(0).max(from_index00)
    }

    /// Pre-gap length in milliseconds for this track, or 0 for the first AUDIO
    /// track of its FILE (HTOA / file header is not prepended to track 1).
    pub fn playback_pregap_ms(&self, sheet: &CueSheet) -> u64 {
        let is_first_audio = sheet
            .audio_tracks()
            .find(|t| t.file == self.file)
            .is_some_and(|t| t.number == self.number);
        if is_first_audio {
            0
        } else {
            self.effective_pregap_ms()
        }
    }

    /// Duration in milliseconds when [CueTrack::end_ms] is known (None for the
    /// last track of a FILE). `start_ms` is INDEX 01; add `playback_pregap_ms`
    /// for the total virtual-track duration including leading silence.
    pub fn duration_ms(&self) -> Option<u64> {
        self.end_ms.map(|end| end.saturating_sub(self.start_ms))
    }
}

/// A CUE parsing failure with its source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueError {
    /// 1-based source line, or 0 when the error is not tied to a line.
    pub line: usize,
    /// Chinese explanation of the problem.
    pub message: String,
}

impl CueError {
    fn at(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for CueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            f.write_str(&self.message)
        } else {
            write!(f, "第 {} 行：{}", self.line, self.message)
        }
    }
}

impl std::error::Error for CueError {}

/// Convert a CUE mm:ss:ff timestamp to milliseconds.
///
/// Seconds must be 0..=59 and frames 0..=75; each frame is 1/75 s and the
/// millisecond value is mm * 60_000 + ss * 1_000 + ff * 1_000 / 75 using
/// integer (floor) division. ff = 75 carries to the next second
/// (00:00:75 == Some(1_000)). Returns None for malformed or out-of-range input
/// (and on overflow).
pub fn timestamp_ms(timestamp: &str) -> Option<u64> {
    let mut parts = timestamp.split(':');
    let minutes = parts.next()?;
    let seconds = parts.next()?;
    let frames = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let minutes = parse_digits(minutes)?;
    let seconds = parse_digits(seconds)?;
    let frames = parse_digits(frames)?;
    if seconds > 59 || frames > FRAMES_PER_SECOND {
        return None;
    }
    let base = minutes.checked_mul(60_000)?;
    let base = base.checked_add(seconds.checked_mul(1_000)?)?;
    base.checked_add(frames * 1_000 / FRAMES_PER_SECOND)
}

/// Parse .cue text into a [CueSheet].
///
/// A leading UTF-8 BOM, CRLF / lone-CR line endings, case-insensitive commands
/// and indented commands are accepted. See the module documentation for the
/// complete rule set. [CueSheet::lossy_utf8] is always false here; use
/// [parse_cue_bytes] or [parse_cue_file] for untrusted byte input.
pub fn parse_cue(text: &str) -> Result<CueSheet, CueError> {
    parse_cue_inner(text, false, None)
}

/// Decode raw .cue bytes and parse them into a [CueSheet].
///
/// Strict UTF-8 (with or without BOM) is tried first. Non-UTF-8 input is then
/// attempted with GB18030 (which covers GBK/GB2312) and Shift-JIS; the
/// error-free decode with the better text-plausibility score wins and is
/// recorded in [CueSheet::legacy_encoding]. When neither legacy encoding
/// decodes the bytes cleanly, invalid UTF-8 is decoded lossily with U+FFFD
/// replacements and sets [CueSheet::lossy_utf8]. UTF-16 bytes with a little-
/// or big-endian BOM are rejected with a clear error.
pub fn parse_cue_bytes(bytes: &[u8]) -> Result<CueSheet, CueError> {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(CueError::at(
            0,
            "不支持的 UTF-16 编码 CUE 文件，请转换为 UTF-8",
        ));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return parse_cue_inner(text, false, None);
    }
    if let Some((encoding, text)) = decode_legacy(bytes) {
        return parse_cue_inner(&text, false, Some(encoding));
    }
    parse_cue_inner(&String::from_utf8_lossy(bytes), true, None)
}

/// Read a .cue file from disk and parse it into a [CueSheet].
///
/// Read failures return a Chinese [CueError] with line 0. Decoding follows
/// [parse_cue_bytes].
pub fn parse_cue_file(path: &Path) -> Result<CueSheet, CueError> {
    let bytes = std::fs::read(path).map_err(|err| {
        CueError::at(0, format!("无法读取 CUE 文件「{}」：{err}", path.display()))
    })?;
    parse_cue_bytes(&bytes)
}

// ------------------------------------------------------------------- internals

/// Try legacy CJK encodings (GB18030 covers GBK/GB2312) and return the
/// error-free decode with the highest plausibility score. Returns None when
/// every candidate has replacement characters, leaving the caller to fall back
/// to lossy UTF-8.
fn decode_legacy(bytes: &[u8]) -> Option<(&'static str, String)> {
    let mut best: Option<(&'static str, String, i64)> = None;
    for (name, encoding) in [
        ("GB18030", encoding_rs::GB18030),
        ("Shift_JIS", encoding_rs::SHIFT_JIS),
    ] {
        let Some(decoded) = encoding.decode_without_bom_handling_and_without_replacement(bytes)
        else {
            continue;
        };
        let score = legacy_text_score(&decoded);
        if best
            .as_ref()
            .is_none_or(|(_, _, best_score)| score > *best_score)
        {
            best = Some((name, decoded.into_owned(), score));
        }
    }
    best.map(|(name, text, _)| (name, text))
}

/// Rough plausibility score used to pick between candidate legacy decodings.
///
/// Correct Chinese/Japanese text yields CJK ideographs and (for Japanese)
/// kana; a wrong decoding typically produces half-width katakana, private-use
/// characters, control characters or stray symbols. Kana are weighted higher
/// than ideographs because GBK bytes decoded as Shift-JIS mostly surface as
/// half-width katakana, while Shift-JIS kana decoded as GB18030 look like
/// ordinary ideographs; the asymmetry lets Japanese kana win while keeping
/// GBK Chinese the default for kanji-only text.
fn legacy_text_score(text: &str) -> i64 {
    let mut score = 0i64;
    for ch in text.chars() {
        score += match ch as u32 {
            0x3040..=0x30FF => 4, // Hiragana / Katakana
            0x4E00..=0x9FFF => 2, // CJK unified ideographs
            0x3400..=0x4DBF => 1, // CJK extension A
            0x3000..=0x303F => 1, // CJK punctuation
            0xFF01..=0xFF5E => 1, // Fullwidth forms
            0x20..=0x7E => 1,     // Printable ASCII
            0x09 | 0x0A | 0x0D => 0,
            0xFF61..=0xFF9F => -1, // Half-width katakana: typical GBK-as-SJIS noise
            0xE000..=0xF8FF => -10, // Private use
            0x00..=0x1F | 0x7F => -10,
            _ => -3,
        };
    }
    score
}

/// Per-FILE block scope: options declared after FILE and before its first TRACK.
struct CurrentFile {
    name: String,
    file_type: Option<String>,
    title: Option<String>,
    performer: Option<String>,
}

/// Track being accumulated until the next TRACK / FILE / EOF closes it.
struct CurrentTrack {
    number: u32,
    line: usize,
    file: String,
    file_type: Option<String>,
    file_title: Option<String>,
    file_performer: Option<String>,
    is_audio: bool,
    title: Option<String>,
    performer: Option<String>,
    start_ms: Option<u64>,
    start_line: usize,
    index00_ms: Option<u64>,
    pregap_ms: Option<u64>,
    isrc: Option<String>,
    songwriter: Option<String>,
    rem: Vec<(String, String)>,
}

fn normalise_text(text: &str) -> String {
    let newlines = text.replace("\r\n", "\n").replace('\r', "\n");
    match newlines.strip_prefix('\u{feff}') {
        Some(stripped) => stripped.to_string(),
        None => newlines,
    }
}

fn parse_digits(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Split a command line into the command word and the remainder.
fn split_command(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(pos) => (&line[..pos], &line[pos..]),
        None => (line, ""),
    }
}

/// Split command arguments into quoted and unquoted tokens.
fn tokenize(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = rest.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut token = String::new();
            while let Some(next) = chars.next() {
                match next {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('"') => token.push('"'),
                        Some('\\') => token.push('\\'),
                        Some('n') => token.push('\n'),
                        Some('t') => token.push('\t'),
                        Some('r') => token.push('\r'),
                        Some(other) => {
                            token.push('\\');
                            token.push(other);
                        }
                        None => token.push('\\'),
                    },
                    other => token.push(other),
                }
            }
            tokens.push(token);
        } else {
            let mut token = String::new();
            for next in chars.by_ref() {
                if next.is_whitespace() {
                    break;
                }
                token.push(next);
            }
            tokens.push(token);
        }
    }
    tokens
}

fn join_tokens(tokens: &[String]) -> String {
    let joined = tokens.join(" ");
    joined.trim().to_string()
}

fn parse_track_number(raw: Option<&str>, line: usize) -> Result<u32, CueError> {
    let Some(raw) = raw else {
        return Err(CueError::at(line, "TRACK 缺少曲目号"));
    };
    let Some(number) = parse_digits(raw) else {
        return Err(CueError::at(line, format!("TRACK 曲目号非法：「{raw}」")));
    };
    let Ok(number) = u32::try_from(number) else {
        return Err(CueError::at(
            line,
            format!("TRACK 曲目号超出范围：「{raw}」"),
        ));
    };
    if number == 0 {
        return Err(CueError::at(line, "TRACK 曲目号必须大于 0"));
    }
    Ok(number)
}

fn parse_timestamp_arg(
    raw: Option<&String>,
    line: usize,
    number: u32,
    label: &str,
) -> Result<u64, CueError> {
    let Some(raw) = raw else {
        return Err(CueError::at(
            line,
            format!("曲目 {number:02} 的 {label} 缺少时间（应为 mm:ss:ff）"),
        ));
    };
    timestamp_ms(raw).ok_or_else(|| {
        CueError::at(
            line,
            format!(
                "曲目 {number:02} 的 {label} 时间「{raw}」非法（应为 mm:ss:ff，ss 0–59，ff 0–75）"
            ),
        )
    })
}

fn close_track(
    tracks: &mut Vec<CueTrack>,
    current: &mut Option<CurrentTrack>,
    last_start_in_file: &mut Option<u64>,
) -> Result<(), CueError> {
    let Some(track) = current.take() else {
        return Ok(());
    };
    let number = track.number;
    let Some(start_ms) = track.start_ms else {
        return Err(CueError::at(
            track.line,
            format!("曲目 {number:02} 缺少 INDEX 01"),
        ));
    };
    if let Some(index00_ms) = track.index00_ms
        && index00_ms > start_ms
    {
        return Err(CueError::at(
            track.start_line,
            format!(
                "曲目 {number:02} 的 INDEX 01 早于 INDEX 00（{start_ms} ms < {index00_ms} ms）"
            ),
        ));
    }
    if let Some(previous) = *last_start_in_file {
        if start_ms == previous {
            return Err(CueError::at(
                track.start_line,
                format!("曲目 {number:02} 的 INDEX 01（{start_ms} ms）与同文件上一曲目相同"),
            ));
        }
        if start_ms < previous {
            return Err(CueError::at(
                track.start_line,
                format!(
                    "曲目 {number:02} 的 INDEX 01（{start_ms} ms）早于同文件上一曲目（{previous} ms），时间倒序"
                ),
            ));
        }
    }
    *last_start_in_file = Some(start_ms);
    tracks.push(CueTrack {
        number,
        title: track.title,
        performer: track.performer.or(track.file_performer),
        album: track.file_title,
        start_ms,
        end_ms: None,
        pregap_ms: track.pregap_ms,
        index00_ms: track.index00_ms,
        file: track.file,
        file_type: track.file_type,
        is_audio: track.is_audio,
        isrc: track.isrc,
        songwriter: track.songwriter,
        rem: track.rem,
    });
    Ok(())
}

fn parse_cue_inner(
    text: &str,
    lossy_utf8: bool,
    legacy_encoding: Option<&'static str>,
) -> Result<CueSheet, CueError> {
    let normalised = normalise_text(text);
    let mut sheet = CueSheet {
        title: None,
        performer: None,
        genre: None,
        date: None,
        catalog: None,
        songwriter: None,
        rem: Vec::new(),
        tracks: Vec::new(),
        lossy_utf8,
        legacy_encoding,
    };
    let mut tracks: Vec<CueTrack> = Vec::new();
    let mut current_file: Option<CurrentFile> = None;
    let mut current_track: Option<CurrentTrack> = None;
    let mut last_track_number: Option<(u32, usize)> = None;
    let mut last_start_in_file: Option<u64> = None;

    for (index, raw_line) in normalised.lines().enumerate() {
        let line_no = index + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (command_raw, rest) = split_command(trimmed);
        let command = command_raw.to_ascii_uppercase();
        let args = tokenize(rest);

        match command.as_str() {
            "FILE" => {
                close_track(&mut tracks, &mut current_track, &mut last_start_in_file)?;
                last_start_in_file = None;
                let name = args.first().cloned().unwrap_or_default();
                if name.is_empty() {
                    return Err(CueError::at(line_no, "FILE 缺少文件名"));
                }
                let file_type = args.get(1).and_then(|raw| {
                    let upper = raw.trim().to_ascii_uppercase();
                    (!upper.is_empty()).then_some(upper)
                });
                current_file = Some(CurrentFile {
                    name,
                    file_type,
                    title: None,
                    performer: None,
                });
            }
            "TRACK" => {
                close_track(&mut tracks, &mut current_track, &mut last_start_in_file)?;
                let number = parse_track_number(args.first().map(String::as_str), line_no)?;
                if let Some((previous, previous_line)) = last_track_number {
                    if number == previous {
                        return Err(CueError::at(
                            line_no,
                            format!("曲目号重复：TRACK {number:02} 已在第 {previous_line} 行出现"),
                        ));
                    }
                    if number < previous {
                        return Err(CueError::at(
                            line_no,
                            format!(
                                "曲目号非递增：TRACK {number:02} 出现在 TRACK {previous:02} 之后"
                            ),
                        ));
                    }
                }
                let Some(track_type) = args.get(1) else {
                    return Err(CueError::at(
                        line_no,
                        format!("曲目 {number:02} 缺少类型（如 AUDIO）"),
                    ));
                };
                let Some(file) = current_file.as_ref() else {
                    return Err(CueError::at(line_no, "TRACK 出现在 FILE 之前"));
                };
                last_track_number = Some((number, line_no));
                current_track = Some(CurrentTrack {
                    number,
                    line: line_no,
                    file: file.name.clone(),
                    file_type: file.file_type.clone(),
                    file_title: file.title.clone(),
                    file_performer: file.performer.clone(),
                    is_audio: track_type.eq_ignore_ascii_case("AUDIO"),
                    title: None,
                    performer: None,
                    start_ms: None,
                    start_line: line_no,
                    index00_ms: None,
                    pregap_ms: None,
                    isrc: None,
                    songwriter: None,
                    rem: Vec::new(),
                });
            }
            "TITLE" | "PERFORMER" | "SONGWRITER" => {
                let value = join_tokens(&args);
                if value.is_empty() {
                    continue;
                }
                match command.as_str() {
                    "TITLE" => {
                        if let Some(track) = current_track.as_mut() {
                            track.title = Some(value);
                        } else if let Some(file) = current_file.as_mut() {
                            file.title = Some(value.clone());
                            if sheet.title.is_none() {
                                sheet.title = Some(value);
                            }
                        } else {
                            sheet.title = Some(value);
                        }
                    }
                    "PERFORMER" => {
                        if let Some(track) = current_track.as_mut() {
                            track.performer = Some(value);
                        } else if let Some(file) = current_file.as_mut() {
                            file.performer = Some(value.clone());
                            if sheet.performer.is_none() {
                                sheet.performer = Some(value);
                            }
                        } else {
                            sheet.performer = Some(value);
                        }
                    }
                    _ => {
                        if let Some(track) = current_track.as_mut() {
                            track.songwriter = Some(value);
                        } else if sheet.songwriter.is_none() {
                            sheet.songwriter = Some(value);
                        }
                    }
                }
            }
            "REM" => {
                let Some(key_raw) = args.first() else {
                    continue;
                };
                let key = key_raw.trim().to_ascii_uppercase();
                if key.is_empty() {
                    continue;
                }
                let value = join_tokens(&args[1..]);
                if value.is_empty() {
                    continue;
                }
                if let Some(track) = current_track.as_mut() {
                    track.rem.push((key, value));
                } else {
                    match key.as_str() {
                        "GENRE" => sheet.genre = Some(value.clone()),
                        "DATE" => sheet.date = Some(value.clone()),
                        _ => {}
                    }
                    sheet.rem.push((key, value));
                }
            }
            "CATALOG" => {
                let value = join_tokens(&args);
                if !value.is_empty() {
                    sheet.catalog = Some(value);
                }
            }
            "ISRC" => {
                let value = join_tokens(&args);
                if !value.is_empty()
                    && let Some(track) = current_track.as_mut()
                {
                    track.isrc = Some(value);
                }
            }
            "PREGAP" => {
                let Some(track) = current_track.as_ref() else {
                    return Err(CueError::at(line_no, "PREGAP 必须位于 TRACK 之内"));
                };
                let ms = parse_timestamp_arg(args.first(), line_no, track.number, "PREGAP")?;
                if let Some(track) = current_track.as_mut() {
                    track.pregap_ms = Some(ms);
                }
            }
            "INDEX" => {
                let Some(track) = current_track.as_ref() else {
                    return Err(CueError::at(line_no, "INDEX 必须位于 TRACK 之内"));
                };
                let number = track.number;
                let Some(kind_raw) = args.first() else {
                    return Err(CueError::at(
                        line_no,
                        format!("曲目 {number:02} 的 INDEX 缺少编号（应为 00 或 01）"),
                    ));
                };
                let Some(kind) = parse_digits(kind_raw) else {
                    return Err(CueError::at(
                        line_no,
                        format!("曲目 {number:02} 的 INDEX 编号「{kind_raw}」非法"),
                    ));
                };
                if kind > 1 {
                    // INDEX 02..99 (sub-indexes) are parsed but not exposed.
                    continue;
                }
                let label = format!("INDEX {kind:02}");
                let ms = parse_timestamp_arg(args.get(1), line_no, number, &label)?;
                if let Some(track) = current_track.as_mut() {
                    if kind == 0 {
                        if track.index00_ms.is_some() {
                            return Err(CueError::at(
                                line_no,
                                format!("曲目 {number:02} 重复的 INDEX 00"),
                            ));
                        }
                        track.index00_ms = Some(ms);
                    } else {
                        if track.start_ms.is_some() {
                            return Err(CueError::at(
                                line_no,
                                format!("曲目 {number:02} 重复的 INDEX 01"),
                            ));
                        }
                        track.start_ms = Some(ms);
                        track.start_line = line_no;
                    }
                }
            }
            // FLAGS and any command not listed above are ignored.
            _ => {}
        }
    }

    close_track(&mut tracks, &mut current_track, &mut last_start_in_file)?;
    if tracks.is_empty() {
        return Err(if normalised.trim().is_empty() {
            CueError::at(0, "CUE 内容为空")
        } else {
            CueError::at(0, "CUE 文件中没有任何 TRACK")
        });
    }
    let pregaps: Vec<u64> = tracks.iter().map(CueTrack::effective_pregap_ms).collect();
    for index in 0..tracks.len() {
        let end = match tracks.get(index + 1) {
            Some(next) if next.file == tracks[index].file && next.is_audio => Some(
                next.start_ms
                    .saturating_sub(pregaps[index + 1])
                    .max(tracks[index].start_ms),
            ),
            Some(next) if next.file == tracks[index].file => Some(next.start_ms),
            _ => None,
        };
        tracks[index].end_ms = end;
        if tracks[index].album.is_none() {
            tracks[index].album = sheet.title.clone();
        }
    }
    sheet.tracks = tracks;
    Ok(sheet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/cue")
    }

    #[test]
    fn parses_single_flac_fixture_fields_offsets_and_end_times() {
        let sheet =
            parse_cue_file(&fixtures_dir().join("single_flac.cue")).expect("single_flac.cue");
        assert!(!sheet.lossy_utf8);
        assert_eq!(sheet.title.as_deref(), Some("The Dark Side of the Moon"));
        assert_eq!(sheet.performer.as_deref(), Some("Pink Floyd"));
        assert_eq!(sheet.genre.as_deref(), Some("Progressive Rock"));
        assert_eq!(sheet.date.as_deref(), Some("1973"));
        assert_eq!(sheet.catalog.as_deref(), Some("1234567890123"));
        assert_eq!(sheet.songwriter.as_deref(), Some("Roger Waters"));
        assert_eq!(
            sheet.rem,
            vec![
                ("GENRE".to_string(), "Progressive Rock".to_string()),
                ("DATE".to_string(), "1973".to_string()),
                (
                    "COMMENT".to_string(),
                    "Ripped with EAC (secure mode)".to_string()
                ),
                ("DISCID".to_string(), "0A0B0C0D".to_string()),
            ]
        );
        assert_eq!(sheet.tracks.len(), 4);
        for track in &sheet.tracks {
            assert_eq!(track.file, "Dark Side of the Moon.flac");
            assert_eq!(track.file_type.as_deref(), Some("WAVE"));
            assert_eq!(track.album.as_deref(), Some("The Dark Side of the Moon"));
            assert!(track.is_audio);
        }

        let speak = &sheet.tracks[0];
        assert_eq!(speak.number, 1);
        assert_eq!(speak.title.as_deref(), Some("Speak to Me"));
        assert_eq!(speak.performer.as_deref(), Some("Pink Floyd"));
        assert_eq!(speak.start_ms, 0);
        assert_eq!(speak.end_ms, Some(110_000));
        assert_eq!(speak.index00_ms, None);
        assert_eq!(speak.pregap_ms, None);
        assert_eq!(speak.isrc.as_deref(), Some("GBAYE7300001"));
        assert!(speak.rem.is_empty());
        assert_eq!(speak.duration_ms(), Some(110_000));
        assert_eq!(speak.playback_pregap_ms(&sheet), 0);

        let breathe = &sheet.tracks[1];
        assert_eq!(breathe.number, 2);
        assert_eq!(breathe.title.as_deref(), Some("Breathe (In the Air)"));
        assert_eq!(breathe.performer.as_deref(), Some("Pink Floyd"));
        assert_eq!(breathe.start_ms, 112_000);
        assert_eq!(breathe.end_ms, Some(331_000));
        assert_eq!(breathe.index00_ms, Some(110_000));
        assert_eq!(breathe.pregap_ms, None);
        assert_eq!(breathe.duration_ms(), Some(219_000));
        assert_eq!(breathe.playback_pregap_ms(&sheet), 2_000);

        let run = &sheet.tracks[2];
        assert_eq!(run.number, 3);
        assert_eq!(run.title.as_deref(), Some("On the Run"));
        assert_eq!(run.performer, None);
        assert_eq!(run.performer_or(&sheet), Some("Pink Floyd"));
        assert_eq!(run.start_ms, 333_000, "05:32:75 carries to 333_000 ms");
        assert_eq!(run.end_ms, Some(597_600));
        assert_eq!(run.pregap_ms, Some(2_000));
        assert_eq!(run.index00_ms, None);
        assert_eq!(run.isrc, None);
        assert_eq!(run.duration_ms(), Some(264_600));
        assert_eq!(run.playback_pregap_ms(&sheet), 2_000);

        let time = &sheet.tracks[3];
        assert_eq!(time.number, 4);
        assert_eq!(time.title.as_deref(), Some("Time"));
        assert_eq!(time.start_ms, 597_600);
        assert_eq!(time.end_ms, None);
        assert_eq!(time.duration_ms(), None);
        assert_eq!(
            time.rem,
            vec![
                ("DATE".to_string(), "1973".to_string()),
                ("COMMENT".to_string(), "contains clocks".to_string()),
            ]
        );
    }

    #[test]
    fn parses_wav_fixture_with_bom_crlf_case_quotes_and_data_track() {
        let sheet =
            parse_cue_file(&fixtures_dir().join("wav_bom_crlf.cue")).expect("wav_bom_crlf.cue");
        assert!(!sheet.lossy_utf8);
        assert_eq!(sheet.title.as_deref(), Some("Best of \"La Môme\""));
        assert_eq!(sheet.performer.as_deref(), Some("Édith Piaf"));
        assert_eq!(sheet.genre.as_deref(), Some("Chanson"));
        assert_eq!(sheet.date.as_deref(), Some("1999"));
        assert_eq!(sheet.tracks.len(), 3);
        for track in &sheet.tracks {
            assert_eq!(track.file, "best of.wav");
            assert_eq!(track.file_type.as_deref(), Some("WAVE"));
        }

        let first = &sheet.tracks[0];
        assert_eq!(first.number, 1);
        assert_eq!(first.title.as_deref(), Some("La Vie en rose"));
        assert_eq!(first.performer, None);
        assert_eq!(first.performer_or(&sheet), Some("Édith Piaf"));
        assert!(first.is_audio);
        assert_eq!(first.start_ms, 0);
        assert_eq!(first.end_ms, Some(201_200));

        let data = &sheet.tracks[1];
        assert_eq!(data.number, 2);
        assert_eq!(data.title.as_deref(), Some("Data Track"));
        assert!(!data.is_audio);
        assert_eq!(data.start_ms, 201_200);
        assert_eq!(data.end_ms, Some(210_000));

        let third = &sheet.tracks[2];
        assert_eq!(third.number, 3);
        assert_eq!(third.title, None);
        assert_eq!(third.effective_title(), "Track 03");
        assert_eq!(third.performer.as_deref(), Some("Edith Piaf"));
        assert!(third.is_audio);
        assert_eq!(third.index00_ms, Some(210_000));
        assert_eq!(third.start_ms, 213_000, "03:32:75 carries to 213_000 ms");
        assert_eq!(third.end_ms, None);
        assert_eq!(third.isrc.as_deref(), Some("FRZ039900001"));

        let audio: Vec<u32> = sheet.audio_tracks().map(|track| track.number).collect();
        assert_eq!(audio, vec![1, 3]);
        let in_file: Vec<u32> = sheet
            .tracks_in_file("best of.wav")
            .map(|track| track.number)
            .collect();
        assert_eq!(in_file, vec![1, 2, 3]);
        assert_eq!(sheet.tracks_in_file("other.wav").count(), 0);
    }

    #[test]
    fn parses_multi_file_fixture_ownership_albums_and_per_file_ends() {
        let sheet = parse_cue_file(&fixtures_dir().join("multi_file.cue")).expect("multi_file.cue");
        assert_eq!(sheet.title.as_deref(), Some("七里香"));
        assert_eq!(sheet.performer.as_deref(), Some("周杰伦"));
        assert_eq!(sheet.genre.as_deref(), Some("Pop"));
        assert_eq!(sheet.date.as_deref(), Some("2004"));
        assert_eq!(sheet.tracks.len(), 5);

        let files: Vec<&str> = sheet
            .tracks
            .iter()
            .map(|track| track.file.as_str())
            .collect();
        assert_eq!(
            files,
            vec![
                "CD1/七里香-disc1.flac",
                "CD1/七里香-disc1.flac",
                "CD2/七里香-disc2.flac",
                "CD2/七里香-disc2.flac",
                "Bonus/bonus.wav",
            ]
        );
        assert_eq!(sheet.tracks[0].file_type.as_deref(), Some("FLAC"));
        assert_eq!(sheet.tracks[2].file_type.as_deref(), Some("FLAC"));
        assert_eq!(sheet.tracks[4].file_type.as_deref(), Some("WAVE"));

        // File 1 uses the sheet album / performer; its last track ends at None.
        assert_eq!(sheet.tracks[0].album.as_deref(), Some("七里香"));
        assert_eq!(sheet.tracks[0].performer.as_deref(), Some("周杰伦"));
        assert_eq!(sheet.tracks[0].start_ms, 0);
        assert_eq!(sheet.tracks[0].end_ms, Some(238_400));
        assert_eq!(sheet.tracks[1].album.as_deref(), Some("七里香"));
        assert_eq!(sheet.tracks[1].performer, None);
        assert_eq!(sheet.tracks[1].performer_or(&sheet), Some("周杰伦"));
        assert_eq!(sheet.tracks[1].start_ms, 238_400);
        assert_eq!(sheet.tracks[1].end_ms, None);

        // File 2: file-level TITLE becomes the album; the timeline restarts at 0.
        assert_eq!(sheet.tracks[2].album.as_deref(), Some("七里香 (Disc 2)"));
        assert_eq!(sheet.tracks[3].album.as_deref(), Some("七里香 (Disc 2)"));
        assert_eq!(sheet.tracks[2].start_ms, 2_266);
        assert_eq!(sheet.tracks[2].index00_ms, Some(2_000));
        assert_eq!(sheet.tracks[2].end_ms, Some(250_000));
        assert_eq!(sheet.tracks[2].performer, None);
        assert_eq!(sheet.tracks[2].performer_or(&sheet), Some("周杰伦"));
        assert_eq!(sheet.tracks[3].start_ms, 250_000);
        assert_eq!(sheet.tracks[3].end_ms, None);
        assert_eq!(sheet.tracks[3].title, None);
        assert_eq!(sheet.tracks[3].effective_title(), "Track 04");
        assert_eq!(sheet.tracks[3].album_or(&sheet), Some("七里香 (Disc 2)"));

        // File 3: file-level PERFORMER becomes the tracks' default performer.
        assert_eq!(sheet.tracks[4].album.as_deref(), Some("Bonus Disc"));
        assert_eq!(
            sheet.tracks[4].performer.as_deref(),
            Some("Various Artists")
        );
        assert_eq!(
            sheet.tracks[4].performer_or(&sheet),
            Some("Various Artists")
        );
        assert_eq!(
            sheet.tracks[4].start_ms, 0,
            "a new FILE restarts the timeline"
        );
        assert_eq!(sheet.tracks[4].end_ms, None);
        assert_eq!(
            sheet
                .tracks_in_file("CD2/七里香-disc2.flac")
                .map(|track| track.number)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
    }

    #[test]
    fn timestamp_ms_floors_frames_and_carries_75() {
        assert_eq!(timestamp_ms("00:00:00"), Some(0));
        assert_eq!(
            timestamp_ms("00:00:01"),
            Some(13),
            "1 frame = 13.33 ms floored"
        );
        assert_eq!(timestamp_ms("00:00:02"), Some(26));
        assert_eq!(timestamp_ms("00:00:14"), Some(186));
        assert_eq!(timestamp_ms("00:00:15"), Some(200));
        assert_eq!(timestamp_ms("00:00:37"), Some(493));
        assert_eq!(timestamp_ms("00:00:74"), Some(986));
        assert_eq!(timestamp_ms("00:00:75"), Some(1_000), "75 frames = 1 s");
        assert_eq!(timestamp_ms("00:59:75"), Some(60_000));
        assert_eq!(timestamp_ms("01:02:75"), Some(63_000));
        assert_eq!(timestamp_ms("59:59:75"), Some(3_600_000));
        assert_eq!(timestamp_ms("1:2:3"), Some(62_040));
        assert_eq!(timestamp_ms("10:20:30"), Some(620_400));

        for bad in [
            "",
            "00",
            "00:00",
            "00:00:00:00",
            "00:60:00",
            "00:00:76",
            "00:00:-1",
            "-1:00:00",
            "00:00:xx",
            "+0:00:00",
            " 00:00:00",
            "00:00:00 ",
            "99999999999999999999:00:00",
        ] {
            assert_eq!(timestamp_ms(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn end_ms_is_next_pregap_start_in_same_file_and_none_for_last_in_each_file() {
        let text = "\
FILE \"a.flac\" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    INDEX 00 00:10:00
    INDEX 01 00:12:00
  TRACK 03 AUDIO
    INDEX 00 00:20:00
    INDEX 01 00:22:00
FILE \"b.flac\" WAVE
  TRACK 04 AUDIO
    INDEX 01 00:00:00
  TRACK 05 AUDIO
    INDEX 01 00:30:00
";
        let sheet = parse_cue(text).expect("parse");
        let starts: Vec<u64> = sheet.tracks.iter().map(|track| track.start_ms).collect();
        assert_eq!(starts, vec![0, 12_000, 22_000, 0, 30_000]);
        let ends: Vec<Option<u64>> = sheet.tracks.iter().map(|track| track.end_ms).collect();
        assert_eq!(
            ends,
            vec![Some(10_000), Some(20_000), None, Some(30_000), None]
        );
        assert_eq!(sheet.tracks[1].index00_ms, Some(10_000));
        assert_eq!(sheet.tracks[2].index00_ms, Some(20_000));
        assert_eq!(sheet.tracks[0].duration_ms(), Some(10_000));
        assert_eq!(sheet.tracks[1].playback_pregap_ms(&sheet), 2_000);
        assert_eq!(sheet.tracks[2].playback_pregap_ms(&sheet), 2_000);
        assert_eq!(sheet.tracks[2].duration_ms(), None);
    }

    #[test]
    fn rejects_missing_index01_with_line_and_track_number() {
        let err =
            parse_cue_file(&fixtures_dir().join("missing_index.cue")).expect_err("missing index");
        assert_eq!(err.line, 8);
        assert!(err.message.contains("曲目 02"), "{}", err.message);
        assert!(err.message.contains("INDEX 01"), "{}", err.message);
        assert!(err.to_string().contains("第 8 行"), "{}", err);
        assert!(err.to_string().contains("曲目 02"), "{}", err);

        let inline = "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"No Start\"\n";
        let err = parse_cue(inline).expect_err("trailing track");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("曲目 01 缺少 INDEX 01"), "{}", err);
    }

    #[test]
    fn rejects_malformed_index_and_pregap_timestamps() {
        let err =
            parse_cue_file(&fixtures_dir().join("malformed_index.cue")).expect_err("bad frame");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("第 4 行"), "{}", err);
        assert!(err.to_string().contains("INDEX 01"), "{}", err);
        assert!(err.to_string().contains("00:00:76"), "{}", err);
        assert!(err.to_string().contains("mm:ss:ff"), "{}", err);

        let err = parse_cue(
            "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 00 00:00:99\n    INDEX 01 00:00:00\n",
        )
        .expect_err("bad index00");
        assert_eq!(err.line, 3);
        assert!(err.to_string().contains("INDEX 00"), "{}", err);

        let err = parse_cue(
            "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    PREGAP 00:00\n    INDEX 01 00:00:00\n",
        )
        .expect_err("bad pregap");
        assert_eq!(err.line, 3);
        assert!(err.to_string().contains("PREGAP"), "{}", err);

        let err = parse_cue("FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01\n")
            .expect_err("missing time");
        assert_eq!(err.line, 3);
        assert!(err.to_string().contains("缺少时间"), "{}", err);

        let err = parse_cue(
            "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n    INDEX 01 00:01:00\n",
        )
        .expect_err("duplicate index01");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("重复的 INDEX 01"), "{}", err);

        let err = parse_cue(
            "FILE \"x.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 00 00:01:00\n    INDEX 01 00:02:00\n    INDEX 00 00:03:00\n",
        )
        .expect_err("duplicate index00");
        assert_eq!(err.line, 5);
        assert!(err.to_string().contains("重复的 INDEX 00"), "{}", err);

        let err = parse_cue(
            "FILE \"x.wav\" WAVE\n  TRACK 01 AUDIO\n    INDEX xx 00:00:00\n    INDEX 01 00:00:00\n",
        )
        .expect_err("bad index kind");
        assert_eq!(err.line, 3);
        assert!(err.to_string().contains("INDEX 编号"), "{}", err);

        let err = parse_cue(
            "FILE \"x.wav\" WAVE\n  TRACK 01 AUDIO\n    INDEX 00 00:00:00\n    INDEX 01\n",
        )
        .expect_err("missing index01 time");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("INDEX 01 缺少时间"), "{}", err);
    }

    #[test]
    fn rejects_duplicate_non_increasing_and_invalid_track_numbers() {
        let duplicate = "FILE \"a.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 01 AUDIO\n    INDEX 01 00:10:00\n";
        let err = parse_cue(duplicate).expect_err("duplicate track");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("曲目号重复"), "{}", err);
        assert!(err.to_string().contains("TRACK 01"), "{}", err);

        let descending = "FILE \"a.flac\" WAVE\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\n  TRACK 01 AUDIO\n    INDEX 01 00:10:00\n";
        let err = parse_cue(descending).expect_err("descending track");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("曲目号非递增"), "{}", err);

        let zero = "FILE \"a.flac\" WAVE\n  TRACK 00 AUDIO\n    INDEX 01 00:00:00\n";
        let err = parse_cue(zero).expect_err("zero track");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("大于 0"), "{}", err);

        let bad = "FILE \"a.flac\" WAVE\n  TRACK 0x AUDIO\n    INDEX 01 00:00:00\n";
        let err = parse_cue(bad).expect_err("bad track");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("曲目号非法"), "{}", err);

        let huge =
            "FILE \"a.flac\" WAVE\n  TRACK 99999999999999999999 AUDIO\n    INDEX 01 00:00:00\n";
        let err = parse_cue(huge).expect_err("huge track");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("曲目号非法"), "{}", err);

        let missing = "FILE \"a.flac\" WAVE\n  TRACK\n";
        let err = parse_cue(missing).expect_err("missing number");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("缺少曲目号"), "{}", err);

        let no_type = "FILE \"a.flac\" WAVE\n  TRACK 01\n    INDEX 01 00:00:00\n";
        let err = parse_cue(no_type).expect_err("missing type");
        assert_eq!(err.line, 2);
        assert!(err.to_string().contains("缺少类型"), "{}", err);
    }

    #[test]
    fn rejects_descending_index01_and_index00_after_index01() {
        let descending = "\
FILE \"a.flac\" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:10:00
  TRACK 02 AUDIO
    INDEX 01 00:05:00
";
        let err = parse_cue(descending).expect_err("descending index");
        assert_eq!(err.line, 5);
        assert!(err.to_string().contains("曲目 02"), "{}", err);
        assert!(err.to_string().contains("时间倒序"), "{}", err);

        let equal = "\
FILE \"a.flac\" WAVE
  TRACK 01 AUDIO
    INDEX 01 00:10:00
  TRACK 02 AUDIO
    INDEX 01 00:10:00
";
        let err = parse_cue(equal).expect_err("equal index");
        assert_eq!(err.line, 5);
        assert!(err.to_string().contains("与同文件上一曲目相同"), "{}", err);

        let bad_order = "\
FILE \"a.flac\" WAVE
  TRACK 01 AUDIO
    INDEX 00 00:05:00
    INDEX 01 00:02:00
";
        let err = parse_cue(bad_order).expect_err("index00 after index01");
        assert_eq!(err.line, 4);
        assert!(err.to_string().contains("INDEX 00"), "{}", err);
        assert!(err.to_string().contains("INDEX 01"), "{}", err);
    }

    #[test]
    fn rejects_misplaced_commands_and_missing_file() {
        let track_before_file = "TRACK 01 AUDIO\n  INDEX 01 00:00:00\n";
        let err = parse_cue(track_before_file).expect_err("track before file");
        assert_eq!(err.line, 1);
        assert!(
            err.to_string().contains("TRACK 出现在 FILE 之前"),
            "{}",
            err
        );

        let index_outside = "FILE \"a.flac\" WAVE\n  INDEX 01 00:00:00\n";
        let err = parse_cue(index_outside).expect_err("index outside track");
        assert_eq!(err.line, 2);
        assert!(
            err.to_string().contains("INDEX 必须位于 TRACK 之内"),
            "{}",
            err
        );

        let pregap_outside = "PREGAP 00:02:00\n";
        let err = parse_cue(pregap_outside).expect_err("pregap outside track");
        assert_eq!(err.line, 1);
        assert!(
            err.to_string().contains("PREGAP 必须位于 TRACK 之内"),
            "{}",
            err
        );

        let file_no_name = "FILE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n";
        let err = parse_cue(file_no_name).expect_err("file missing name");
        assert_eq!(err.line, 1);
        assert!(err.to_string().contains("FILE 缺少文件名"), "{}", err);

        let file_empty_name = "FILE \"\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n";
        let err = parse_cue(file_empty_name).expect_err("file empty name");
        assert_eq!(err.line, 1);
        assert!(err.to_string().contains("FILE 缺少文件名"), "{}", err);
    }

    #[test]
    fn rejects_empty_and_trackless_sheets() {
        for text in ["", "   \r\n\t\r\n", "\u{feff}\r\n"] {
            let err = parse_cue(text).expect_err("empty");
            assert_eq!(err.line, 0);
            assert!(err.to_string().contains("CUE 内容为空"), "{}", err);
        }

        let only_meta = "REM GENRE \"Pop\"\nTITLE \"Only Metadata\"\nPERFORMER \"Nobody\"\nFILE \"empty.flac\" WAVE\n";
        let err = parse_cue(only_meta).expect_err("no track");
        assert_eq!(err.line, 0);
        assert!(err.to_string().contains("没有任何 TRACK"), "{}", err);

        let err = parse_cue_file(&fixtures_dir().join("no_tracks.cue")).expect_err("fixture");
        assert_eq!(err.line, 0);
        assert!(err.to_string().contains("没有任何 TRACK"), "{}", err);
    }

    #[test]
    fn handles_case_leading_whitespace_quotes_escapes_and_unknown_commands() {
        let text = "\
    pErFoRmEr \"A \\\"quoted\\\" band\"
    tItLe Unquoted   Multi Word
    rem comment \"  inner  spaces  \"
    REM DISCID 1234ABCD
    catalog CAT-001
    SONGWRITER \"Alice & Bob\"
    CDTEXTFILE \"album.cdt\"
    FOOBAR ignored words
    FILE \"C:\\\\Music\\\\Album.flac\" FLAC
      TRACK 01 AUDIO
        TITLE \"Song \\\"One\\\" \\\\ End\"
        PERFORMER Unquoted   Performer
        SONGWRITER \"Track Writer\"
        FLAGS DCP PREGAP
        INDEX 01 00:00:00
    ";
        let sheet = parse_cue(text).expect("parse");
        assert_eq!(sheet.performer.as_deref(), Some("A \"quoted\" band"));
        assert_eq!(sheet.title.as_deref(), Some("Unquoted Multi Word"));
        assert_eq!(sheet.songwriter.as_deref(), Some("Alice & Bob"));
        assert_eq!(sheet.catalog.as_deref(), Some("CAT-001"));
        assert_eq!(
            sheet.rem,
            vec![
                ("COMMENT".to_string(), "inner  spaces".to_string()),
                ("DISCID".to_string(), "1234ABCD".to_string()),
            ]
        );
        let track = &sheet.tracks[0];
        assert_eq!(track.file, "C:\\Music\\Album.flac");
        assert_eq!(track.title.as_deref(), Some("Song \"One\" \\ End"));
        assert_eq!(track.performer.as_deref(), Some("Unquoted Performer"));
        assert_eq!(track.songwriter.as_deref(), Some("Track Writer"));
        assert_eq!(track.album.as_deref(), Some("Unquoted Multi Word"));
        assert_eq!(track.isrc, None);

        // Single backslashes in a Windows path survive verbatim.
        let path_text =
            "FILE \"C:\\Music\\Album.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n";
        let sheet = parse_cue(path_text).expect("windows path");
        assert_eq!(sheet.tracks[0].file, "C:\\Music\\Album.flac");
    }

    #[test]
    fn records_pregap_and_index00_and_ignores_higher_indexes_and_flags() {
        let text = "\
REM GENRE \"Rock\"
REM DATE 2020
REM GENRE \"Alternative\"
PERFORMER \"Band\"
TITLE \"Album\"
FILE \"album.wav\" WAVE
  TRACK 01 AUDIO
    TITLE \"First\"
    PREGAP 00:03:15
    INDEX 00 00:05:00
    INDEX 01 00:07:37
    INDEX 02 00:09:00
    FLAGS DCP 4CH
    REM DATE 2019
    REM COMMENT \"Track note\"
";
        let sheet = parse_cue(text).expect("parse");
        assert_eq!(sheet.genre.as_deref(), Some("Alternative"));
        assert_eq!(sheet.date.as_deref(), Some("2020"));
        assert_eq!(
            sheet.rem,
            vec![
                ("GENRE".to_string(), "Rock".to_string()),
                ("DATE".to_string(), "2020".to_string()),
                ("GENRE".to_string(), "Alternative".to_string()),
            ]
        );
        let track = &sheet.tracks[0];
        assert_eq!(track.pregap_ms, Some(3_200));
        assert_eq!(track.index00_ms, Some(5_000));
        assert_eq!(track.start_ms, 7_493);
        assert_eq!(track.end_ms, None);
        assert_eq!(track.performer, None);
        assert_eq!(track.performer_or(&sheet), Some("Band"));
        assert_eq!(track.album.as_deref(), Some("Album"));
        assert_eq!(
            track.rem,
            vec![
                ("DATE".to_string(), "2019".to_string()),
                ("COMMENT".to_string(), "Track note".to_string()),
            ]
        );
    }

    #[test]
    fn parse_cue_bytes_handles_bom_lossy_utf8_and_rejects_utf16_bom() {
        let bom_text = b"\xEF\xBB\xBFTITLE \"Bom\"\r\nPERFORMER \"P\"\r\nFILE \"a.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n";
        let sheet = parse_cue_bytes(bom_text).expect("bom bytes");
        assert!(!sheet.lossy_utf8);
        assert_eq!(sheet.legacy_encoding, None);
        assert_eq!(sheet.decoding_warning(), None);
        assert_eq!(sheet.title.as_deref(), Some("Bom"));
        assert_eq!(sheet.tracks.len(), 1);

        let lossy = b"TITLE \"Bad \xFF Band\"\nPERFORMER \"X\"\nFILE \"a.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n";
        let sheet = parse_cue_bytes(lossy).expect("lossy bytes");
        assert!(sheet.lossy_utf8);
        assert_eq!(sheet.legacy_encoding, None);
        assert_eq!(
            sheet.decoding_warning().as_deref(),
            Some("CUE 编码无法识别，已按 UTF-8 lossy 解码")
        );
        assert_eq!(sheet.title.as_deref(), Some("Bad \u{fffd} Band"));
        assert_eq!(sheet.tracks.len(), 1);

        let err = parse_cue_bytes(&[0xFF, 0xFE, b'T', 0, b'I', 0]).expect_err("utf16");
        assert_eq!(err.line, 0);
        assert!(err.to_string().contains("UTF-16"), "{}", err);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("lossy.cue");
        std::fs::write(&path, lossy).expect("write");
        let sheet = parse_cue_file(&path).expect("parse lossy file");
        assert!(sheet.lossy_utf8);
        assert_eq!(sheet.legacy_encoding, None);
        assert_eq!(sheet.title.as_deref(), Some("Bad \u{fffd} Band"));
    }

    #[test]
    fn parse_cue_bytes_decodes_gbk_and_shift_jis_with_warnings() {
        // TITLE "晴天" / PERFORMER "周杰伦" encoded as GBK.
        let mut gbk = b"TITLE \"".to_vec();
        gbk.extend_from_slice(&[0xC7, 0xE7, 0xCC, 0xEC]);
        gbk.extend_from_slice(b"\"\nPERFORMER \"");
        gbk.extend_from_slice(&[0xD6, 0xDC, 0xBD, 0xDC, 0xC2, 0xD7]);
        gbk.extend_from_slice(
            b"\"\nFILE \"a.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
        );
        let sheet = parse_cue_bytes(&gbk).expect("gbk");
        assert!(!sheet.lossy_utf8);
        assert_eq!(sheet.legacy_encoding, Some("GB18030"));
        assert_eq!(sheet.title.as_deref(), Some("晴天"));
        assert_eq!(sheet.performer.as_deref(), Some("周杰伦"));
        assert_eq!(
            sheet.decoding_warning().as_deref(),
            Some("CUE 文件非 UTF-8，已按 GB18030 解码")
        );

        // TITLE "晴天の約束" / PERFORMER "坂本真綾" encoded as Shift-JIS.
        let mut sjis = b"TITLE \"".to_vec();
        sjis.extend_from_slice(&[0x90, 0xB0, 0x93, 0x56, 0x82, 0xCC, 0x96, 0xF1, 0x91, 0xA9]);
        sjis.extend_from_slice(b"\"\nPERFORMER \"");
        sjis.extend_from_slice(&[0x8D, 0xE2, 0x96, 0x7B, 0x90, 0x5E, 0x88, 0xBB]);
        sjis.extend_from_slice(
            b"\"\nFILE \"a.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
        );
        let sheet = parse_cue_bytes(&sjis).expect("sjis");
        assert!(!sheet.lossy_utf8);
        assert_eq!(sheet.legacy_encoding, Some("Shift_JIS"));
        assert_eq!(sheet.title.as_deref(), Some("晴天の約束"));
        assert_eq!(sheet.performer.as_deref(), Some("坂本真綾"));
        assert_eq!(
            sheet.decoding_warning().as_deref(),
            Some("CUE 文件非 UTF-8，已按 Shift_JIS 解码")
        );
    }

    #[test]
    fn cue_error_display_implements_std_error_and_io_failure_is_chinese() {
        fn assert_error<T: std::error::Error + Send + Sync + 'static>() {}
        assert_error::<CueError>();

        let err = CueError::at(0, "没有行号");
        assert_eq!(err.to_string(), "没有行号");
        let err = CueError::at(7, "缺少 INDEX 01");
        assert_eq!(err.to_string(), "第 7 行：缺少 INDEX 01");

        let missing = fixtures_dir().join("does-not-exist.cue");
        let err = parse_cue_file(&missing).expect_err("missing file");
        assert_eq!(err.line, 0);
        assert!(err.to_string().contains("无法读取 CUE 文件"), "{}", err);
        assert!(err.to_string().contains("does-not-exist.cue"), "{}", err);
    }

    #[test]
    fn file_level_title_and_performer_backfill_sheet_and_scope_to_file() {
        let text = "\
FILE \"one.flac\" FLAC
  TITLE \"First Album\"
  PERFORMER \"First Artist\"
  TRACK 01 AUDIO
    INDEX 01 00:00:00
FILE \"two.flac\" WAVE
  TITLE \"Second Album\"
  PERFORMER \"Second Artist\"
  TRACK 02 AUDIO
    INDEX 01 00:00:00
";
        let sheet = parse_cue(text).expect("parse");
        assert_eq!(sheet.title.as_deref(), Some("First Album"));
        assert_eq!(sheet.performer.as_deref(), Some("First Artist"));
        assert_eq!(sheet.tracks[0].album.as_deref(), Some("First Album"));
        assert_eq!(sheet.tracks[0].performer.as_deref(), Some("First Artist"));
        assert_eq!(sheet.tracks[1].album.as_deref(), Some("Second Album"));
        assert_eq!(sheet.tracks[1].performer.as_deref(), Some("Second Artist"));
        assert_eq!(sheet.tracks[1].performer_or(&sheet), Some("Second Artist"));
    }
}
