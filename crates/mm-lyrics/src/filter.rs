//! Regex-based lyric line filtering (M5-04).
//!
//! Uses the Rust `regex` crate, whose finite-automata engine guarantees linear
//! matching time on the input length and is immune to catastrophic backtracking.
//! Patterns are still length-capped and compiled with a bounded program size to
//! keep settings validation and memory usage predictable.

use mm_core::{LyricLine, Lyrics};
use regex::Regex;
use regex::RegexBuilder;

/// Maximum pattern length in Unicode scalar values.
pub const MAX_FILTER_PATTERN_CHARS: usize = 256;

/// Maximum compiled regex program size (bytes), bounding pathological nesting.
const FILTER_REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Compile a lyric filter regex.
///
/// * Empty or whitespace-only `pattern` returns `Ok(None)` (filtering disabled).
/// * Patterns longer than [`MAX_FILTER_PATTERN_CHARS`] characters or invalid
///   regex syntax return `Err` with a human-readable Chinese message.
/// * Regex matching itself is linear-time (no backtracking blow-up).
pub fn compile_filter_regex(pattern: &str) -> Result<Option<Regex>, String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if pattern.chars().count() > MAX_FILTER_PATTERN_CHARS {
        return Err(format!(
            "过滤正则过长：最多允许 {MAX_FILTER_PATTERN_CHARS} 个字符，当前为 {} 个",
            pattern.chars().count()
        ));
    }
    RegexBuilder::new(trimmed)
        .size_limit(FILTER_REGEX_SIZE_LIMIT)
        .dfa_size_limit(FILTER_REGEX_SIZE_LIMIT * 2)
        .build()
        .map(Some)
        .map_err(|err| format!("无效的歌词过滤正则：{err}"))
}

/// Filter a pre-compiled regex out of `lines`, keeping original timestamps.
///
/// Lines matching `re` against `line.text` (and blank/whitespace-only lyric
/// lines) are removed. Surviving lines keep their original order and timestamps.
pub fn filter_lines(lines: Vec<LyricLine>, re: &Regex) -> Vec<LyricLine> {
    lines
        .into_iter()
        .filter(|line| !line.text.trim().is_empty() && !re.is_match(&line.text))
        .collect()
}

/// Return a copy of `lyrics` with lines matching `pattern` hidden.
///
/// Empty patterns and invalid/overlong patterns leave the document unchanged
/// (never panics). Timestamps, document offset and script metadata are preserved,
/// so `Lyrics::active_index` monotonicity is unaffected.
pub fn filter_lyrics(lyrics: &Lyrics, pattern: &str) -> Lyrics {
    let Ok(Some(re)) = compile_filter_regex(pattern) else {
        return lyrics.clone();
    };
    let mut out = lyrics.clone();
    out.lines = filter_lines(out.lines, &re);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Lyrics {
        crate::parse_lrc(
            "[00:01.00]作词：张三\n\
             [00:03.00]作曲：李四\n\
             [00:05.00]出品人：王五 版权所有\n\
             [00:07.00]第一句歌词\n\
             [00:09.00]第二句歌词\n\
             [00:11.00]版权：某某唱片\n",
        )
    }

    #[test]
    fn hides_credits_and_copyright_lines() {
        let re = compile_filter_regex("作词|作曲|出品|版权")
            .expect("valid regex")
            .expect("non-empty");
        let filtered = filter_lines(sample().lines, &re);
        let texts: Vec<&str> = filtered.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["第一句歌词", "第二句歌词"]);
        let stamps: Vec<u64> = filtered.iter().map(|l| l.start_ms).collect();
        assert_eq!(stamps, [7_000, 9_000], "timestamps must stay unchanged");

        let lyrics = sample();
        let out = filter_lyrics(&lyrics, "^(作词|作曲|出品)|版权所有");
        assert_eq!(out.lines.len(), 3);
        // Original document untouched.
        assert_eq!(lyrics.lines.len(), 6);
        assert_eq!(out.offset_ms, lyrics.offset_ms);
        assert_eq!(out.format, lyrics.format);
    }

    #[test]
    fn invalid_regex_returns_chinese_error() {
        for pattern in ["[", "(", "a{2,1}", "(?P<", "\\"] {
            let err = compile_filter_regex(pattern).expect_err("must fail");
            assert!(err.contains("正则"), "error should be in Chinese: {err}");
        }
    }

    #[test]
    fn overlong_pattern_is_rejected() {
        let too_long = "a".repeat(MAX_FILTER_PATTERN_CHARS + 1);
        assert!(compile_filter_regex(&too_long).is_err());
        // Multi-byte characters counted by scalar count, not byte length.
        let cjk_max = "词".repeat(MAX_FILTER_PATTERN_CHARS);
        assert!(compile_filter_regex(&cjk_max).is_ok());
        let exact = "a".repeat(MAX_FILTER_PATTERN_CHARS);
        assert!(compile_filter_regex(&exact).is_ok());
    }

    #[test]
    fn empty_or_whitespace_pattern_keeps_everything() {
        for pattern in ["", "   ", "\n\t"] {
            assert!(compile_filter_regex(pattern).expect("ok").is_none());
            let out = filter_lyrics(&sample(), pattern);
            assert_eq!(out, sample());
        }
    }

    #[test]
    fn invalid_pattern_fallback_is_identity_and_preserves_order() {
        let lyrics = sample();
        let out = filter_lyrics(&lyrics, "[unclosed");
        assert_eq!(out, lyrics);
    }

    #[test]
    fn active_index_stays_monotonic_after_filtering() {
        let filtered = filter_lyrics(&sample(), "作词|作曲|出品|版权");
        for pos in 0..20_000u64 {
            let idx = filtered.active_index(pos);
            if let Some(i) = idx {
                assert!(filtered.lines[i].start_ms <= pos);
            }
            if pos > 0 && idx.is_some() {
                assert!(idx >= filtered.active_index(pos - 1));
            }
        }
        assert_eq!(filtered.active_index(7_500), Some(0));
        assert_eq!(filtered.active_index(9_500), Some(1));
    }

    #[test]
    fn linear_time_even_on_repetitive_non_matching_input() {
        // Would blow up exponentially on a backtracking engine.
        let re = compile_filter_regex("^(a+)+$").unwrap().unwrap();
        let evil = "a".repeat(100_000) + "!";
        let line = LyricLine {
            text: evil,
            ..LyricLine::default()
        };
        let out = filter_lines(vec![line], &re);
        assert_eq!(out.len(), 1);
    }
}
