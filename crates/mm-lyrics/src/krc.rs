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
//! [00:12,345]&lt;0,300,0&gt;word&lt;300,200,0&gt;word
//! ```
//!
//! The line stamp is minutes:seconds,milliseconds and every word segment carries an
//! offset from the line start plus its duration, both in milliseconds. The optional
//! [language:...] header holds base64-encoded JSON whose lyricContent array supplies
//! translations (and, in some exports, transliterations) indexed by timed line.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use mm_core::{LyricWord, Lyrics, MError, Result, ScriptVariant};

use crate::base64;
use crate::lrc::{RawLine, merge_and_finish, parse_stamp};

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

/// Parse a decrypted KRC document.
pub fn parse_krc(text: &str) -> Lyrics {
    let mut raw: Vec<RawLine> = Vec::new();
    let mut translation_groups: Vec<Vec<String>> = Vec::new();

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
                collect_language(value, &mut translation_groups);
            }
            continue;
        }
        let Some(close) = line.find(']') else {
            continue;
        };
        let head = line.get(1..close).unwrap_or("");
        let Some(start_ms) = parse_stamp(head) else {
            continue;
        };
        let rest = line.get(close + 1..).unwrap_or("");
        let (body, words) = split_segments(rest, start_ms);
        let body = body.trim().to_string();
        if body.is_empty() {
            continue;
        }
        raw.push(RawLine {
            start_ms,
            text: body,
            words,
            translation: None,
        });
    }

    raw.sort_by_key(|line| line.start_ms);
    for (index, line) in raw.iter_mut().enumerate() {
        let mut parts: Vec<&str> = Vec::new();
        for group in &translation_groups {
            if let Some(value) = group.get(index)
                && !value.trim().is_empty() {
                    parts.push(value.trim());
                }
        }
        if !parts.is_empty() {
            line.translation = Some(parts.join(" / "));
        }
    }

    let lines = merge_and_finish(raw);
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
fn split_segments(rest: &str, line_start: u64) -> (String, Vec<LyricWord>) {
    let mut text = String::new();
    let mut words: Vec<LyricWord> = Vec::new();
    let bytes = rest.as_bytes();
    let mut pos = 0usize;
    while pos < rest.len() {
        if bytes[pos] == b'<'
            && let Some(close) = rest[pos..].find('>') {
                let inner = &rest[pos + 1..pos + close];
                if let Some((offset, duration)) = parse_segment(inner) {
                    let body_start = pos + close + 1;
                    let body_end = rest[body_start..]
                        .find('<')
                        .map(|i| body_start + i)
                        .unwrap_or(rest.len());
                    let word_text = rest.get(body_start..body_end).unwrap_or("").to_string();
                    text.push_str(&word_text);
                    words.push(LyricWord {
                        start_ms: line_start.saturating_add(offset),
                        end_ms: line_start.saturating_add(offset).saturating_add(duration),
                        text: word_text,
                    });
                    pos = body_end;
                    continue;
                }
            }
        let ch_len = rest[pos..].chars().next().map(char::len_utf8).unwrap_or(1);
        if let Some(chunk) = rest.get(pos..pos + ch_len) {
            text.push_str(chunk);
        }
        pos += ch_len;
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

/// Decode a [language:...] section into per-line translation strings.
fn collect_language(value: &str, groups: &mut Vec<Vec<String>>) {
    let Some(bytes) = base64::decode(value.trim()) else {
        return;
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let content = match json.get("lyricContent") {
        Some(value) => value.clone(),
        None => json,
    };
    match content {
        serde_json::Value::Array(rows) => {
            for row in rows {
                match row {
                    serde_json::Value::Array(items) => {
                        let line: Vec<String> = items
                            .iter()
                            .map(|item| item.as_str().unwrap_or("").to_string())
                            .collect();
                        groups.push(line);
                    }
                    serde_json::Value::String(single) => groups.push(vec![single]),
                    _ => {}
                }
            }
        }
        serde_json::Value::String(single) => groups.push(vec![single]),
        _ => {}
    }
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
