//! Standard LRC parsing (timestamps, offsets, enhanced word timings).
//!
//! Supported syntax:
//!
//! * [mm:ss.xx], [mm:ss.xxx], [mm:ss], [mm:ss:xx] and [mm:ss,xxx] stamps, several of
//!   them on one line: [00:12.34][00:15.00]text.
//! * [offset:+/-ms] -- the value is baked into the produced timestamps (positive =
//!   everything later), which is the common player interpretation, and the returned
//!   [Lyrics::offset_ms] stays 0 so a global display offset can be layered on top
//!   without double counting.
//! * CRLF input, unsorted input (sorted on output), duplicate stamps (merged), blank
//!   text (dropped).
//! * Enhanced LRC inline word tags of the form &lt;mm:ss.xx&gt;; they become
//!   [LyricWord]s for karaoke highlighting.
//!
//! Line ends are inferred: a line lasts until the next one starts, and the final line
//! keeps the LRC convention of five seconds.

use mm_core::{LyricLine, LyricWord, Lyrics, ScriptVariant};

/// Duration given to the last line when its real end is unknown.
pub const TRAILING_LINE_MS: u64 = 5_000;

/// One parsed line before end times are inferred.
#[derive(Debug, Clone)]
pub(crate) struct RawLine {
    pub(crate) start_ms: u64,
    /// Explicit end, when the source carried one (KRC line duration). LRC stamps
    /// have none and let [`merge_and_finish`] infer it from the next line.
    pub(crate) end_ms: Option<u64>,
    pub(crate) text: String,
    pub(crate) words: Vec<LyricWord>,
    pub(crate) translation: Option<String>,
    pub(crate) romanization: Option<String>,
}

/// Parse an LRC document. Never fails: unknown tags and malformed stamps are skipped.
pub fn parse_lrc(text: &str) -> Lyrics {
    let mut raw: Vec<RawLine> = Vec::new();

    for (idx, line) in text.lines().enumerate() {
        let mut line = line.trim_end_matches('\r');
        if idx == 0 {
            line = line.trim_start_matches('\u{feff}');
        }
        let line = line.trim();
        if line.is_empty() || !line.starts_with('[') {
            continue;
        }
        let (stamps, rest) = split_stamps(line);
        if stamps.is_empty() {
            continue;
        }
        let (body, words) = split_words(rest);
        let body = body.trim();
        if body.is_empty() {
            continue;
        }
        // FIX-07: MoreMusic extension markers. `[ro]` -> romanization, `[tr]` ->
        // translation, `[tx]` -> main text (strips the escape marker and keeps
        // any literal `[ro]`/`[tr]`/`[tx]` after it). Anything else keeps the
        // legacy rule: first plain line is the main text, later same-stamp plain
        // lines become translations.
        let (text, translation, romanization) = classify_body(body);
        if text.is_empty() && translation.is_none() && romanization.is_none() {
            continue;
        }
        for stamp in stamps {
            raw.push(RawLine {
                start_ms: stamp,
                end_ms: None,
                text: text.clone(),
                words: if text.is_empty() {
                    Vec::new()
                } else {
                    words.clone()
                },
                translation: translation.clone(),
                romanization: romanization.clone(),
            });
        }
    }

    let offset = read_offset_tag(text);
    let mut lines = merge_and_finish(raw);
    if offset != 0 {
        shift_lines(&mut lines, offset);
    }
    Lyrics {
        lines,
        format: "lrc".to_string(),
        offset_ms: 0,
        script: ScriptVariant::Original,
    }
}

/// Split a timed line body into `(text, translation, romanization)` using the
/// MoreMusic `[ro]`/`[tr]`/`[tx]` markers (FIX-07).
fn classify_body(body: &str) -> (String, Option<String>, Option<String>) {
    if let Some(rest) = body.strip_prefix("[ro]") {
        let rest = rest.trim();
        return (
            String::new(),
            None,
            (!rest.is_empty()).then(|| rest.to_string()),
        );
    }
    if let Some(rest) = body.strip_prefix("[tr]") {
        let rest = rest.trim();
        return (
            String::new(),
            (!rest.is_empty()).then(|| rest.to_string()),
            None,
        );
    }
    if let Some(rest) = body.strip_prefix("[tx]") {
        return (rest.trim().to_string(), None, None);
    }
    (body.to_string(), None, None)
}

/// Sort, merge duplicate stamps and infer line/word ends.
pub(crate) fn merge_and_finish(mut raw: Vec<RawLine>) -> Vec<LyricLine> {
    raw.sort_by_key(|l| l.start_ms);
    let mut merged: Vec<RawLine> = Vec::with_capacity(raw.len());
    for line in raw {
        match merged.last_mut() {
            Some(prev) if prev.start_ms == line.start_ms => {
                // Main text: first non-empty wins; a later distinct main text is
                // merged into the translation to preserve the legacy behaviour.
                if !line.text.is_empty() {
                    if prev.text.is_empty() {
                        prev.text = line.text.clone();
                        prev.words = line.words.clone();
                    } else if prev.text != line.text {
                        push_joined(&mut prev.translation, &line.text);
                    } else if line.translation.is_none() && line.romanization.is_none() {
                        // Exact duplicate of the same plain line.
                        continue;
                    }
                }
                if let Some(translation) = line.translation {
                    push_joined(&mut prev.translation, &translation);
                }
                if let Some(romanization) = line.romanization {
                    push_joined(&mut prev.romanization, &romanization);
                }
            }
            _ => merged.push(line),
        }
    }

    let mut out: Vec<LyricLine> = Vec::with_capacity(merged.len());
    for raw in merged {
        out.push(LyricLine {
            start_ms: raw.start_ms,
            end_ms: raw.end_ms.unwrap_or(raw.start_ms).max(raw.start_ms),
            text: raw.text,
            words: raw.words,
            romanization: raw.romanization,
            translation: raw.translation,
        });
    }
    finish_ends(&mut out);
    out
}

/// Append `text` to an optional field, joining multiple same-stamp values with
/// `" / "` (FIX-07).
fn push_joined(slot: &mut Option<String>, text: &str) {
    match slot {
        Some(existing) if !existing.is_empty() => {
            existing.push_str(" / ");
            existing.push_str(text);
        }
        _ => *slot = Some(text.to_string()),
    }
}

/// Propagate end times: line i ends where line i+1 starts, words end at the next word.
fn finish_ends(lines: &mut [LyricLine]) {
    let count = lines.len();
    for i in 0..count {
        let end = if i + 1 < count {
            lines[i + 1].start_ms
        } else {
            lines[i].start_ms.saturating_add(TRAILING_LINE_MS)
        };
        let line = &mut lines[i];
        // A source-carried duration (KRC) is kept; LRC lines start with
        // end == start and get the inferred end here.
        if line.end_ms <= line.start_ms {
            line.end_ms = end.max(line.start_ms);
        }
        let words = line.words.len();
        let line_end = line.end_ms;
        for j in 0..words {
            let next = if j + 1 < words {
                line.words[j + 1].start_ms
            } else {
                line_end
            };
            let word = &mut line.words[j];
            // Word-level formats (KRC) already carry a duration; only fill the blanks.
            if word.end_ms <= word.start_ms {
                word.end_ms = next.max(word.start_ms);
            }
        }
    }
}

/// Shift every timestamp by delta milliseconds (positive = later, negative = earlier).
pub(crate) fn shift_lines(lines: &mut [LyricLine], delta: i64) {
    if delta == 0 {
        return;
    }
    for line in lines.iter_mut() {
        line.start_ms = shift_value(line.start_ms, delta);
        line.end_ms = shift_value(line.end_ms, delta).max(line.start_ms);
        for word in line.words.iter_mut() {
            word.start_ms = shift_value(word.start_ms, delta);
            word.end_ms = shift_value(word.end_ms, delta).max(word.start_ms);
        }
    }
}

fn shift_value(value: u64, delta: i64) -> u64 {
    if delta >= 0 {
        value.saturating_add(delta as u64)
    } else {
        value.saturating_sub(delta.unsigned_abs())
    }
}

/// Read the [offset:...] tag, in milliseconds, defaulting to 0.
pub(crate) fn read_offset_tag(text: &str) -> i64 {
    for line in text.lines() {
        // A UTF-8 BOM on the first line is invisible to `trim` and would hide
        // a leading `[offset:...]` tag (the line loop strips it separately).
        let line = line.trim().trim_start_matches('\u{feff}').trim();
        let Some(rest) = line.strip_prefix("[offset:") else {
            continue;
        };
        let Some(value) = rest.split(']').next() else {
            continue;
        };
        if let Ok(ms) = value.trim().parse::<i64>() {
            // FIX-07: global (±60 s) + per-track (±60 s) offsets can stack to
            // ±120 s; clamp there so a combined offset survives an export.
            return ms.clamp(-120_000, 120_000);
        }
    }
    0
}

/// Consume the leading [..] groups: stamps are collected, leading metadata tags
/// are dropped, and bracketed text *after* a valid timestamp stays in the body.
///
/// `[ti:x]` before any stamp is metadata, but `[00:01.00][Chorus] Hello` and
/// `[00:01.00][笑]` carry `[Chorus]` / `[笑]` as lyric text; consuming every
/// leading bracket used to drop those words (and the whole line when only the
/// bracket remained).
fn split_stamps(mut rest: &str) -> (Vec<u64>, &str) {
    let mut stamps: Vec<u64> = Vec::new();
    loop {
        let trimmed = rest.trim_start();
        let Some(head) = trimmed.strip_prefix('[') else {
            rest = trimmed;
            break;
        };
        let Some(close) = head.find(']') else {
            rest = trimmed;
            break;
        };
        let inner = &head[..close];
        if let Some(ms) = parse_stamp(inner) {
            stamps.push(ms);
            rest = &head[close + 1..];
        } else if !stamps.is_empty() {
            // A bracket after a timestamp is lyric content, not metadata.
            rest = trimmed;
            break;
        } else {
            rest = &head[close + 1..];
        }
    }
    (stamps, rest)
}

/// Parse mm:ss[.xx|,xxx|:xx] into milliseconds.
///
/// The three-part form is read as minutes:seconds:fraction, which is what old LRC
/// writers meant by it; hour-long timestamps do not appear in synced lyrics.
pub(crate) fn parse_stamp(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let values: Vec<&str> = text.split(':').collect();
    if values.len() < 2 || values.len() > 3 {
        return None;
    }
    let (minutes, seconds_raw, forced_frac) = match values.len() {
        2 => (parse_int(values[0])?, values[1], None),
        _ => (parse_int(values[0])?, values[1], Some(values[2])),
    };
    let (sec_part, frac_part) = match forced_frac {
        Some(frac) => (seconds_raw, frac),
        None => match seconds_raw.find(['.', ',']) {
            Some(i) => (&seconds_raw[..i], &seconds_raw[i + 1..]),
            None => (seconds_raw, ""),
        },
    };
    let seconds = parse_int(sec_part)?;
    let mut frac: u32 = 0;
    if !frac_part.is_empty() {
        let digits: String = frac_part
            .chars()
            .take(3)
            .filter(|c| c.is_ascii_digit())
            .collect();
        if digits.len() != frac_part.chars().take(3).count() || digits.is_empty() {
            return None;
        }
        let value: u32 = digits.parse().ok()?;
        frac = match digits.len() {
            1 => value * 100,
            2 => value * 10,
            _ => value,
        };
    }
    // Malformed huge stamps must be skipped, not panic in debug builds or wrap
    // silently in release (the parser contract is "never fails").
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(u64::from(frac))
}

fn parse_int(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Split enhanced word tags out of a line body.
fn split_words(rest: &str) -> (String, Vec<LyricWord>) {
    if !rest.contains('<') {
        return (rest.to_string(), Vec::new());
    }
    let mut text = String::new();
    let mut timed: Vec<(u64, String)> = Vec::new();
    let bytes = rest.as_bytes();
    let mut pos = 0usize;
    while pos < rest.len() {
        if bytes[pos] == b'<'
            && let Some(close) = rest[pos..].find('>')
        {
            let inner = &rest[pos + 1..pos + close];
            if let Some(ms) = parse_stamp(inner) {
                timed.push((ms, String::new()));
                pos += close + 1;
                continue;
            }
        }
        let ch_len = rest[pos..].chars().next().map(char::len_utf8).unwrap_or(1);
        let ch = &rest[pos..pos + ch_len];
        if let Some((_, buffer)) = timed.last_mut() {
            buffer.push_str(ch);
        }
        text.push_str(ch);
        pos += ch_len;
    }

    let mut words: Vec<LyricWord> = Vec::with_capacity(timed.len());
    for (i, (start, body)) in timed.iter().enumerate() {
        let end = timed.get(i + 1).map(|w| w.0).unwrap_or(*start);
        // Keep trailing spaces: `line.text` contains them, and karaoke
        // highlighting maps started word lengths onto a prefix of `line.text`.
        // Trimming them shifted every following word's highlight one cell left
        // and left the final characters permanently unhighlighted.
        words.push(LyricWord {
            start_ms: *start,
            end_ms: end,
            text: body.clone(),
        });
    }
    (text, words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_timestamp_lines_expand() {
        let doc = "[ti:Demo]\n[offset:0]\n[00:12.34][00:15.00]same\n[00:20.00]next\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines.len(), 3);
        assert_eq!(lyrics.lines[0].start_ms, 12_340);
        assert_eq!(lyrics.lines[1].start_ms, 15_000);
        assert_eq!(lyrics.lines[2].start_ms, 20_000);
        assert_eq!(lyrics.lines[0].text, "same");
        assert_eq!(lyrics.lines[1].text, "same");
        assert_eq!(lyrics.format, "lrc");
        assert_eq!(lyrics.offset_ms, 0);
    }

    #[test]
    fn offset_tag_is_baked_into_timestamps() {
        let doc = "[offset:+500]\n[00:10.00]later\n[00:20.00]later still\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines[0].start_ms, 10_500);
        assert_eq!(lyrics.lines[1].start_ms, 20_500);
        assert_eq!(lyrics.offset_ms, 0, "the tag must not be applied twice");

        let doc = "[offset:-1500]\n[00:10.00]earlier\n[00:00.50]first\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines[0].start_ms, 0);
        assert_eq!(lyrics.lines[1].start_ms, 8_500);
    }

    #[test]
    fn crlf_and_unsorted_input() {
        let doc = "\u{feff}[00:05.00]c\r\n[00:01.00]a\r\n[00:03.00]b\r\n";
        let lyrics = parse_lrc(doc);
        let texts: Vec<&str> = lyrics.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["a", "b", "c"]);
    }

    #[test]
    fn duplicate_stamps_merge() {
        let doc = "[00:01.00]Hello\n[00:01.00]Hello\n[00:02.00]Bonjour\n[00:02.00]nihao\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].translation, None);
        assert_eq!(lyrics.lines[1].translation.as_deref(), Some("nihao"));
    }

    #[test]
    fn blank_and_untimed_lines_dropped() {
        let doc = "[ti:x]\n[00:01.00]\n[00:02.00]   \nno stamp here\n[00:03.00]kept\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "kept");
    }

    #[test]
    fn end_times_are_inferred() {
        let doc = "[00:01.00]a\n[00:03.50]b\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines[0].end_ms, 3_500);
        assert_eq!(lyrics.lines[1].end_ms, 3_500 + TRAILING_LINE_MS);
    }

    #[test]
    fn malformed_huge_stamps_are_skipped_without_panicking() {
        // u64::MAX / 60000 + 1 minutes: multiplication would overflow.
        assert_eq!(parse_stamp("307445734561826:00.00"), None);
        assert_eq!(parse_stamp("18446744073709551615:59.99"), None);
        let lyrics = parse_lrc("[307445734561826:00.00]boom\n[00:01.00]fine\n");
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].text, "fine");
    }

    #[test]
    fn stamp_variants() {
        assert_eq!(parse_stamp("00:12.34"), Some(12_340));
        assert_eq!(parse_stamp("00:12.3"), Some(12_300));
        assert_eq!(parse_stamp("00:12.345"), Some(12_345));
        assert_eq!(parse_stamp("00:12"), Some(12_000));
        assert_eq!(parse_stamp("00:12:34"), Some(12_340));
        assert_eq!(parse_stamp("1:02,500"), Some(62_500));
        assert_eq!(parse_stamp("ti:title"), None);
        assert_eq!(parse_stamp(""), None);
    }

    #[test]
    fn enhanced_word_timings() {
        let doc = "[00:01.00]<00:01.00>Hello <00:01.50>world<00:02.00>!\n[00:04.00]next\n";
        let lyrics = parse_lrc(doc);
        let line = &lyrics.lines[0];
        assert_eq!(line.text, "Hello world!");
        assert_eq!(line.words.len(), 3);
        assert_eq!(line.words[0].start_ms, 1_000);
        assert_eq!(line.words[1].start_ms, 1_500);
        assert_eq!(line.words[1].end_ms, 2_000);
        assert_eq!(line.words[2].end_ms, line.end_ms);
        // Highlighting is word-granular here: both started words count whole.
        let started = line.words[0].text.chars().count() + line.words[1].text.chars().count();
        assert_eq!(line.highlight_chars(1_600), started);
        assert_eq!(line.highlight_chars(50), 0);
        // Word lengths must cover the whole line text (including spaces) so
        // the highlighted prefix matches the text that has actually started.
        let covered: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(covered, line.text.chars().count());
        assert_eq!(line.highlight_chars(1_600), "Hello world".chars().count());
        assert_eq!(line.highlight_chars(2_100), line.text.chars().count());
    }

    #[test]
    fn enhanced_lrc_word_timings_coexist_with_translations() {
        let doc = "[00:01.000]<00:01.000>我<00:01.250>们<00:01.500>好\n\
                   [00:01.000]Hello there\n\
                   [00:01.000]ni men hao\n\
                   [00:04.000]<00:04.000>下<00:04.500>句\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines.len(), 2);
        let line = &lyrics.lines[0];
        assert_eq!(line.text, "我们好");
        assert_eq!(
            line.translation.as_deref(),
            Some("Hello there / ni men hao")
        );
        assert_eq!(line.romanization, None);
        assert_eq!(line.words.len(), 3);
        assert_eq!(line.words[1].start_ms, 1_250);
        assert_eq!(line.words[1].end_ms, 1_500);
        assert_eq!(line.highlight_chars(1_300), 2);
        let second = &lyrics.lines[1];
        assert_eq!(second.text, "下句");
        assert_eq!(second.words.len(), 2);
        assert_eq!(second.words[1].start_ms, 4_500);
    }

    #[test]
    fn offset_tag_is_read_after_a_utf8_bom() {
        let doc = "\u{feff}[offset:+500]\n[00:01.00]hello\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines[0].start_ms, 1_500);
        assert_eq!(lyrics.lines[0].text, "hello");
    }

    #[test]
    fn bracketed_lyric_text_after_a_stamp_is_kept() {
        let doc = "[00:01.00][Chorus] Hello\n[00:02.00][笑]\n";
        let lyrics = parse_lrc(doc);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "[Chorus] Hello");
        assert_eq!(lyrics.lines[1].text, "[笑]");
    }
}
