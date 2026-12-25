//! KRC (Kugou word-level lyrics) decryption and parsing.
//!
//! A KRC payload is the four ASCII bytes "krc1" followed by a zlib stream whose bytes
//! are XOR-ed with a fixed 16-byte key table. The decrypted document looks like:
//!
//! ```text
//! [id:$00000000]
//! [ar:Artist]
//! [ti:Title]
//! [language:&lt;base64 JSON&gt;]
//! [0,4410]&lt;0,630,0&gt;word&lt;630,630,0&gt;word
//! ```
//!
//! The real Kugou line stamp is `[start_ms,duration_ms]` (two plain integers); early
//! fixtures and hand-written exports also use `[mm:ss,mmm]`, which is still accepted.
//! Every word segment carries an offset from the line start plus its duration, both
//! in milliseconds. The optional `[language:...]` header holds base64-encoded JSON of
//! the shape `{"content":[{"type":1,"lyricContent":[[...],...]},{"type":0,...}]}`
//! where `type` 1 is the translation ([`LyricLine::translation`]) and 0 the
//! romanization ([`LyricLine::romanization`]), each row indexed by the timed line
//! in source order regardless of section order. Other `type` values are ignored.
//! A legacy shape (`{"lyricContent":[[...]]}`) is also accepted and treated as
//! translation(s). When `type: 0` is absent, `romanization` stays `None`.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use mm_core::{LyricWord, Lyrics, MError, Result, ScriptVariant};

use crate::base64;
use crate::lrc::{RawLine, merge_and_finish, parse_stamp, read_offset_tag, shift_lines};

/// The obfuscation key every KRC file is XOR-ed with.
pub const KRC_KEY: [u8; 16] = [
    0x40, 0x47, 0x61, 0x77, 0x5E, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2D, 0xCE, 0xD2, 0x6E, 0x69,
];

/// Magic prefix of an encrypted payload.
const MAGIC: &[u8] = b"krc1";

/// Decrypt and inflate a KRC payload into the plain text document.
///
/// Accepts the encrypted form ("krc1" + XOR + zlib), a plain zlib stream, and a
/// payload that is already plain text.
pub fn decrypt_krc(data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Err(MError::Lyrics("empty krc payload".to_string()));
    }
    let body = data.strip_prefix(MAGIC).unwrap_or(data);
    let mut plain = Vec::with_capacity(body.len());
    for (i, byte) in body.iter().enumerate() {
        plain.push(byte ^ KRC_KEY[i % KRC_KEY.len()]);
    }
    if let Some(out) = inflate(&plain) {
        return Ok(out);
    }
    if let Some(out) = inflate(body) {
        return Ok(out);
    }
    // Already-plain payloads are accepted only when they look like a lyric document,
    // so a scrambled or unrelated file is rejected instead of parsed into nothing.
    let mut start = 0;
    while start < body.len() && body[start].is_ascii_whitespace() {
        start += 1;
    }
    let rest = &body[start..];
    let text = rest
        .strip_prefix(b"\xEF\xBB\xBF".as_slice())
        .unwrap_or(rest);
    if text.starts_with(b"[") {
        return Ok(body.to_vec());
    }
    Err(MError::Lyrics(
        "krc payload is neither zlib-compressed nor plain text".to_string(),
    ))
}

/// Build an encrypted KRC payload (used by fixtures and round-trip tests).
pub fn encrypt_krc(text: &str) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    let compressed = match encoder
        .write_all(text.as_bytes())
        .and_then(|()| encoder.finish())
    {
        Ok(bytes) => bytes,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::with_capacity(compressed.len() + MAGIC.len());
    out.extend_from_slice(MAGIC);
    for (i, byte) in compressed.iter().enumerate() {
        out.push(byte ^ KRC_KEY[i % KRC_KEY.len()]);
    }
    out
}

fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut decoder = ZlibDecoder::new(data);
    match decoder.read_to_end(&mut out) {
        Ok(_) if !out.is_empty() => Some(out),
        _ => None,
    }
}

/// One KRC line stamp: the real `[start_ms,duration_ms]` form, or the older
/// `[mm:ss,mmm]` form that hand-written fixtures use.
///
/// Returns `(start_ms, Some(duration_ms))` for the real form and
/// `(start_ms, None)` for the legacy stamp (which carries no duration).
fn parse_krc_stamp(head: &str) -> Option<(u64, Option<u64>)> {
    if let Some((start, duration)) = head.split_once(',') {
        let start = start.trim();
        let duration = duration.trim();
        // Real Kugou form: [start_ms,duration_ms], both plain integers.
        if !start.is_empty() && start.bytes().all(|b| b.is_ascii_digit()) {
            let start_ms: u64 = start.parse().ok()?;
            let duration_ms: u64 = duration.parse().ok()?;
            return Some((start_ms, Some(duration_ms)));
        }
    }
    // Legacy form: [mm:ss,mmm] or [mm:ss.xx] (parse_stamp handles both).
    parse_stamp(head).map(|ms| (ms, None))
}

/// One parsed `[language:]` track group (one target field per line).
struct KrcLanguageGroup {
    kind: LanguageKind,
    rows: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LanguageKind {
    Translation,
    Romanization,
}

/// Parse KRC `[language:]` base64 JSON into ordered translation/romanization groups.
///
/// Real payload: `{"content":[{"type":1,"lyricContent":[...]},{"type":0,"lyricContent":[...]}]}`.
/// `type` is dispatched per entry (never by position): 1 -> translation, 0 -> romanization,
/// other types (e.g. 2) are safely ignored. Multiple entries of the same type are kept in
/// their array order and merged per line with `" / "`. The legacy shape
/// `{"lyricContent":[[...],...]}` is still treated as translation groups.
fn krc_language_groups(value: &str) -> Vec<KrcLanguageGroup> {
    let Some(bytes) = base64::decode(value.trim()) else {
        return Vec::new();
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    if let Some(sections) = json.get("content").and_then(|v| v.as_array()) {
        let mut groups: Vec<KrcLanguageGroup> = Vec::new();
        for section in sections {
            let kind = match section.get("type").and_then(|v| v.as_i64()).unwrap_or(1) {
                1 => LanguageKind::Translation,
                0 => LanguageKind::Romanization,
                _ => continue,
            };
            let Some(lines) = section.get("lyricContent").and_then(|v| v.as_array()) else {
                continue;
            };
            let group = parse_language_rows(lines);
            if group.iter().any(|line| !line.is_empty()) {
                groups.push(KrcLanguageGroup { kind, rows: group });
            }
        }
        return groups;
    }
    // Legacy format: top-level lyricContent is a list of translation language groups.
    let Some(content) = json.get("lyricContent") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match content {
        serde_json::Value::Array(groups) => {
            for group in groups {
                match group {
                    serde_json::Value::Array(items) => out.push(KrcLanguageGroup {
                        kind: LanguageKind::Translation,
                        rows: items
                            .iter()
                            .map(|item| {
                                if let Some(items) = item.as_array() {
                                    join_tokens(items)
                                } else {
                                    item.as_str().unwrap_or("").to_string()
                                }
                            })
                            .collect(),
                    }),
                    serde_json::Value::String(single) => out.push(KrcLanguageGroup {
                        kind: LanguageKind::Translation,
                        rows: vec![single.clone()],
                    }),
                    _ => {}
                }
            }
        }
        serde_json::Value::String(single) => out.push(KrcLanguageGroup {
            kind: LanguageKind::Translation,
            rows: vec![single.clone()],
        }),
        _ => {}
    }
    out
}

fn parse_language_rows(lines: &[serde_json::Value]) -> Vec<String> {
    lines
        .iter()
        .map(|row| {
            row.as_array()
                .map(|items| join_tokens(items))
                .or_else(|| row.as_str().map(str::trim).map(str::to_string))
                .unwrap_or_default()
        })
        .collect()
}

/// Join a KRC lyricContent row. Romanization syllables may be separate array items
/// (e.g. ["ni", "hao"]); CJK syllables join directly while multi-letter words are
/// separated by spaces when adjacent items are ASCII alphabetic words.
fn join_tokens(items: &[serde_json::Value]) -> String {
    let tokens: Vec<&str> = items
        .iter()
        .filter_map(|item| item.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut joined = String::new();
    for token in tokens {
        let prev_ascii_word = joined
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphabetic());
        let next_ascii_word = token
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if prev_ascii_word && next_ascii_word {
            joined.push(' ');
        }
        joined.push_str(token);
    }
    joined
}

/// Parse a decrypted KRC document.
pub fn parse_krc(text: &str) -> Lyrics {
    let mut raw: Vec<RawLine> = Vec::new();
    let mut groups: Vec<KrcLanguageGroup> = Vec::new();
    // Every timed line consumes one `[language:]` row, including blank-body
    // lines that produce no visible lyric. Record (start_ms, row index) for
    // the lines that survive so a dropped instrumental/pause line cannot shift
    // every later translation onto the wrong lyric.
    let mut source_starts: Vec<(u64, usize)> = Vec::new();
    let mut row_index = 0usize;

    for (idx, line) in text.lines().enumerate() {
        let mut line = line.trim_end_matches('\r');
        if idx == 0 {
            line = line.trim_start_matches('\u{feff}');
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("[language:") {
            if let Some(value) = rest.strip_suffix(']') {
                groups = krc_language_groups(value);
            }
            continue;
        }
        let Some(close) = line.find(']') else {
            continue;
        };
        let head = line.get(1..close).unwrap_or("");
        let Some((start_ms, duration)) = parse_krc_stamp(head) else {
            continue;
        };
        let row = row_index;
        row_index += 1;
        let rest = line.get(close + 1..).unwrap_or("");
        let (body, words) = split_segments(rest, start_ms);
        let body = body.trim().to_string();
        if body.is_empty() {
            continue;
        }
        raw.push(RawLine {
            start_ms,
            end_ms: duration.map(|ms| start_ms.saturating_add(ms)),
            text: body,
            words,
            translation: None,
            romanization: None,
        });
        source_starts.push((start_ms, row));
    }

    // `[language:]` rows are indexed by the timed line in *document* order;
    // `merge_and_finish` sorts and merges lines, so attach each group to
    // the resulting line by its start time (same index as the source line).
    let mut lines = merge_and_finish(raw);
    for line in &mut lines {
        let matches: Vec<usize> = source_starts
            .iter()
            .filter(|(start, _)| *start == line.start_ms)
            .map(|(_, index)| *index)
            .collect();
        let mut translations: Vec<&str> = Vec::new();
        let mut romanizations: Vec<&str> = Vec::new();
        for source_index in matches {
            for group in &groups {
                if let Some(value) = group.rows.get(source_index)
                    && !value.trim().is_empty()
                {
                    let target = match group.kind {
                        LanguageKind::Translation => &mut translations,
                        LanguageKind::Romanization => &mut romanizations,
                    };
                    if !target.contains(&value.trim()) {
                        target.push(value.trim());
                    }
                }
            }
        }
        if line.translation.is_none() && !translations.is_empty() {
            line.translation = Some(translations.join(" / "));
        }
        if line.romanization.is_none() && !romanizations.is_empty() {
            line.romanization = Some(romanizations.join(" / "));
        }
    }
    // KRC documents can carry the same `[offset:...]` tag as LRC; apply it
    // after translations were matched against the unshifted source starts.
    let offset = read_offset_tag(text);
    if offset != 0 {
        shift_lines(&mut lines, offset);
    }
    Lyrics {
        lines,
        format: "krc".to_string(),
        offset_ms: 0,
        script: ScriptVariant::Original,
    }
}

/// Parse a still-encrypted KRC payload.
pub fn parse_krc_bytes(data: &[u8]) -> Result<Lyrics> {
    let plain = decrypt_krc(data)?;
    let text = String::from_utf8(plain)
        .map_err(|err| MError::Lyrics(format!("krc is not valid utf-8: {err}")))?;
    Ok(parse_krc(&text))
}

/// Split a KRC line body into plain text plus timed words.
///
/// Only a complete `<offset,duration,flag>` triplet opens a new word; a literal
/// `<` inside lyric text (for example `I <3 you`) stays inside the current
/// word instead of truncating its span and misaligning karaoke highlighting.
fn split_segments(rest: &str, line_start: u64) -> (String, Vec<LyricWord>) {
    let mut text = String::new();
    let mut words: Vec<LyricWord> = Vec::new();
    let bytes = rest.as_bytes();
    let mut pos = 0usize;
    // (offset, duration, start of the word's text in `rest`)
    let mut current: Option<(u64, u64, usize)> = None;
    while pos < rest.len() {
        if bytes[pos] == b'<'
            && let Some(close) = rest[pos..].find('>')
        {
            let inner = &rest[pos + 1..pos + close];
            if let Some((offset, duration)) = parse_segment(inner) {
                if let Some((off, dur, start)) = current.take() {
                    let word_text = rest.get(start..pos).unwrap_or("").to_string();
                    text.push_str(&word_text);
                    words.push(LyricWord {
                        start_ms: line_start.saturating_add(off),
                        end_ms: line_start.saturating_add(off).saturating_add(dur),
                        text: word_text,
                    });
                }
                current = Some((offset, duration, pos + close + 1));
                pos += close + 1;
                continue;
            }
        }
        let ch_len = rest[pos..].chars().next().map(char::len_utf8).unwrap_or(1);
        if current.is_none()
            && let Some(chunk) = rest.get(pos..pos + ch_len)
        {
            text.push_str(chunk);
        }
        pos += ch_len;
    }
    if let Some((off, dur, start)) = current {
        let word_text = rest.get(start..).unwrap_or("").to_string();
        text.push_str(&word_text);
        words.push(LyricWord {
            start_ms: line_start.saturating_add(off),
            end_ms: line_start.saturating_add(off).saturating_add(dur),
            text: word_text,
        });
    }
    (text, words)
}

/// Parse the &lt;offset,duration,0&gt; triplet.
fn parse_segment(inner: &str) -> Option<(u64, u64)> {
    let mut parts = inner.split(',');
    let offset: u64 = parts.next()?.trim().parse().ok()?;
    let duration: u64 = parts.next()?.trim().parse().ok()?;
    // The third field is a per-word flag (always 0 in observed files); ignore it.
    Some((offset, duration))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base64;

    #[test]
    fn encrypt_decrypt_round_trip() {
        let doc = "[id:$00000000]\n[ti:test]\n[00:01,000]<0,300,0>Hello\n[00:03,500]<0,250,0>World<250,250,0>!\n";
        let encrypted = encrypt_krc(doc);
        assert_eq!(&encrypted[..4], b"krc1");
        let decrypted = decrypt_krc(&encrypted).expect("decrypt");
        assert_eq!(decrypted, doc.as_bytes());
    }

    #[test]
    fn parses_word_timings() {
        let doc = "[00:12,345]<0,300,0>A<300,200,0>B\n[00:15,000]<0,400,0>C\n";
        let lyrics = parse_krc(doc);
        assert_eq!(lyrics.lines.len(), 2);
        let line = &lyrics.lines[0];
        assert_eq!(line.start_ms, 12_345);
        assert_eq!(line.text, "AB");
        assert_eq!(line.words.len(), 2);
        assert_eq!(line.words[0].start_ms, 12_345);
        assert_eq!(line.words[0].end_ms, 12_645);
        assert_eq!(line.words[1].start_ms, 12_645);
        assert_eq!(line.words[1].end_ms, 12_845);
        assert_eq!(line.end_ms, 15_000);
        assert_eq!(lyrics.format, "krc");
    }

    #[test]
    fn translations_from_language_section() {
        let payload = serde_json::json!({
            "contenttype": 1,
            "lyricContent": [["translated one", "translated two"]]
        });
        let encoded = base64::encode(payload.to_string().as_bytes());
        let doc =
            format!("[language:{encoded}]\n[00:01,000]<0,300,0>one\n[00:02,000]<0,300,0>two\n");
        let lyrics = parse_krc(&doc);
        assert_eq!(
            lyrics.lines[0].translation.as_deref(),
            Some("translated one")
        );
        assert_eq!(
            lyrics.lines[1].translation.as_deref(),
            Some("translated two")
        );
    }

    #[test]
    fn bundled_real_krc_fixture_parses_into_timed_lines() {
        // The captured Kugou payload (base64 of "krc1" + XOR + zlib) is the one
        // the provider hands to parse_online after decode_krc_b64. Before the
        // [start_ms,duration_ms] stamp support it parsed to zero lines.
        let fixture = include_str!("../../../fixtures/kugou/krc-sample.b64.json");
        let value: serde_json::Value = serde_json::from_str(fixture).expect("fixture json");
        let encoded = value["content"].as_str().expect("content");
        let raw = crate::base64::decode(encoded).expect("base64");
        let lyrics = parse_krc_bytes(&raw).expect("parse fixture");
        assert!(
            lyrics.lines.len() > 10,
            "the real KRC fixture must produce timed lines, got {}",
            lyrics.lines.len()
        );
        assert_eq!(lyrics.format, "krc");
        let first = &lyrics.lines[0];
        assert_eq!(first.start_ms, 0);
        assert_eq!(first.text, "周杰伦 - 发如雪");
        assert_eq!(first.end_ms, 4_410);
        assert!(first.words.iter().any(|word| word.text == "周"));
        // Later lines carry their own start and duration from the payload.
        let wolf = lyrics
            .lines
            .iter()
            .find(|line| line.text.starts_with("狼牙月"))
            .expect("狼牙月 line");
        assert_eq!(wolf.start_ms, 22_057);
        assert_eq!(wolf.end_ms, 22_057 + 3_870);
    }

    #[test]
    fn parses_real_krc_line_stamps_start_and_duration() {
        // Shape taken from the real payload (fixtures/kugou/krc-sample.b64.json):
        // line stamps are [start_ms,duration_ms], not [mm:ss,mmm].
        let doc = "[id:$00000000]\n[ar:周杰伦]\n[ti:发如雪]\n\
                   [0,4410]<0,630,0>周<630,630,0>杰<1260,630,0>伦\n\
                   [4410,3870]<0,350,0>狼<350,350,0>牙\n";
        let lyrics = parse_krc(doc);
        assert_eq!(lyrics.lines.len(), 2, "real KRC lines must not be dropped");
        assert_eq!(lyrics.lines[0].start_ms, 0);
        assert_eq!(lyrics.lines[0].text, "周杰伦");
        assert_eq!(lyrics.lines[0].end_ms, 4_410, "line duration is kept");
        assert_eq!(lyrics.lines[0].words.len(), 3);
        assert_eq!(lyrics.lines[0].words[1].start_ms, 630);
        assert_eq!(lyrics.lines[0].words[2].end_ms, 1_890);
        assert_eq!(lyrics.lines[1].start_ms, 4_410);
        assert_eq!(lyrics.lines[1].end_ms, 8_280);
        assert_eq!(lyrics.lines[1].words.len(), 2);
    }

    #[test]
    fn real_language_sections_map_type_one_and_zero() {
        let payload = serde_json::json!({
            "content": [
                { "type": 1, "lyricContent": [["Hello"], ["Goodbye"]] },
                { "type": 0, "lyricContent": [["ni", "hao"], ["bye"]] }
            ]
        });
        let encoded = base64::encode(payload.to_string().as_bytes());
        let doc =
            format!("[language:{encoded}]\n[0,1000]<0,500,0>你好\n[1000,1000]<0,500,0>再见\n");
        let lyrics = parse_krc(&doc);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("Hello"));
        assert_eq!(lyrics.lines[1].translation.as_deref(), Some("Goodbye"));
        assert_eq!(lyrics.lines[0].romanization.as_deref(), Some("ni hao"));
        assert_eq!(lyrics.lines[1].romanization.as_deref(), Some("bye"));
    }

    #[test]
    fn language_rows_follow_document_order_when_lines_are_unsorted() {
        let payload = serde_json::json!({
            "content": [{ "type": 1, "lyricContent": [["first"], ["second"]] }]
        });
        let encoded = base64::encode(payload.to_string().as_bytes());
        // Document order is b (5000 ms) then a (1000 ms); the language rows follow
        // the document, not the sorted time order.
        let doc = format!("[language:{encoded}]\n[5000,1000]<0,500,0>b\n[1000,1000]<0,500,0>a\n");
        let lyrics = parse_krc(&doc);
        assert_eq!(lyrics.lines[0].text, "a");
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("second"));
        assert_eq!(lyrics.lines[1].text, "b");
        assert_eq!(lyrics.lines[1].translation.as_deref(), Some("first"));
    }

    #[test]
    fn offset_tag_is_baked_into_krc_timestamps() {
        let doc = "[offset:1000]\n[2000,1000]<0,500,0>x\n";
        let lyrics = parse_krc(doc);
        assert_eq!(lyrics.lines[0].start_ms, 3_000);
        assert_eq!(lyrics.lines[0].end_ms, 4_000);
        assert_eq!(lyrics.lines[0].words[0].start_ms, 3_000);
        assert_eq!(lyrics.lines[0].words[0].end_ms, 3_500);
    }

    #[test]
    fn empty_timed_lines_do_not_shift_translation_rows() {
        let payload = serde_json::json!({
            "content": [{
                "type": 1,
                "lyricContent": [["one"], [""], ["three"], ["four"]]
            }]
        });
        let encoded = base64::encode(payload.to_string().as_bytes());
        let doc = format!(
            "[language:{encoded}]\n[0,1000]<0,500,0>a\n[1000,500]\n[2000,1000]<0,500,0>c\n[3000,1000]<0,500,0>d\n"
        );
        let lyrics = parse_krc(&doc);
        let texts: Vec<&str> = lyrics.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["a", "c", "d"]);
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("one"));
        assert_eq!(lyrics.lines[1].translation.as_deref(), Some("three"));
        assert_eq!(lyrics.lines[2].translation.as_deref(), Some("four"));
    }

    #[test]
    fn literal_less_than_inside_a_word_keeps_the_span_aligned() {
        let doc = "[1000,1000]<0,500,0>I <3 <500,500,0>you\n";
        let lyrics = parse_krc(doc);
        let line = &lyrics.lines[0];
        assert_eq!(line.text, "I <3 you");
        assert_eq!(line.words.len(), 2);
        assert_eq!(line.words[0].text, "I <3 ");
        assert_eq!(line.words[1].text, "you");
        assert_eq!(line.words[1].start_ms, 1_500);
        let covered: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(covered, line.text.chars().count());
        assert_eq!(line.highlight_chars(1_600), line.text.chars().count());
    }

    #[test]
    fn decrypts_encrypted_payload_end_to_end() {
        let encrypted = encrypt_krc("[00:01,000]<0,500,0>Hi\n");
        let lyrics = parse_krc_bytes(&encrypted).expect("parse");
        assert_eq!(lyrics.lines[0].text, "Hi");
        assert_eq!(lyrics.lines[0].words[0].end_ms, 1_500);
    }

    #[test]
    fn accepts_plain_text_and_plain_zlib() {
        let plain = parse_krc_bytes(b"[00:01,000]<0,10,0>x\n").expect("plain");
        assert_eq!(plain.lines.len(), 1);

        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(b"[00:02,000]<0,10,0>y\n")
            .expect("compress");
        let compressed = encoder.finish().expect("finish");
        let inflated = parse_krc_bytes(&compressed).expect("zlib only");
        assert_eq!(inflated.lines.len(), 1);
        assert_eq!(inflated.lines[0].text, "y");
    }

    #[test]
    fn rejects_garbage() {
        assert!(decrypt_krc(&[0u8; 8]).is_err());
        assert!(decrypt_krc(&[]).is_err());
    }
}
