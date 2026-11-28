//! Text helpers: display-width aware truncation, padding and joining.
//!
//! Every widget goes through these so CJK and emoji never break a column
//! layout: width is measured with [`unicode_width`], not `str::len`.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Ellipsis appended to truncated text (one column wide).
pub const ELLIPSIS: &str = "…";

/// Display width of `s` in terminal cells.
pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Truncate `s` to at most `max` cells, appending [`ELLIPSIS`] when it was cut.
///
/// Never splits a multi-cell character, so the result is always `<= max` cells.
pub fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if width(s) <= max {
        return s.to_string();
    }
    let budget = max.saturating_sub(width(ELLIPSIS));
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push_str(ELLIPSIS);
    out
}

/// Truncate without an ellipsis (hard cut at a character boundary).
pub fn truncate_hard(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > max {
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

/// Pad `s` on the right with spaces so it occupies exactly `width` cells.
///
/// Strings wider than `width` are truncated first.
pub fn pad_right(s: &str, width_: usize) -> String {
    let mut out = truncate(s, width_);
    let pad = width_.saturating_sub(self::width(&out));
    out.push_str(&" ".repeat(pad));
    out
}

/// Pad `s` on the left with spaces.
pub fn pad_left(s: &str, width_: usize) -> String {
    let visible = truncate(s, width_);
    let pad = width_.saturating_sub(self::width(&visible));
    let mut out = " ".repeat(pad);
    out.push_str(&visible);
    out
}

/// Centre `s` inside `width_` cells.
pub fn center(s: &str, width_: usize) -> String {
    let visible = truncate(s, width_);
    let total = width_.saturating_sub(self::width(&visible));
    let left = total / 2;
    let right = total - left;
    format!("{}{}{}", " ".repeat(left), visible, " ".repeat(right))
}

/// Join non-empty parts with a separator.
pub fn join(parts: &[&str], sep: &str) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(sep)
}

/// Format milliseconds as `m:ss` or `h:mm:ss`, matching the track list styling.
pub fn duration(ms: u64) -> String {
    let total = ms / 1000;
    let secs = total % 60;
    let mins = (total / 60) % 60;
    let hours = total / 3600;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

/// A compact human byte count (`12.3 MB`).
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_truncation() {
        assert_eq!(truncate("hello world", 8), "hello w…");
        assert_eq!(truncate("hello", 9), "hello");
        assert_eq!(truncate("hello", 0), "");
        assert_eq!(width(&truncate("hello world", 8)), 8);
    }

    #[test]
    fn cjk_truncation_keeps_width() {
        let s = "夜に駆ける - YOASOBI 完整版";
        for max in 1..30usize {
            let cut = truncate(s, max);
            assert!(width(&cut) <= max, "max={max} cut={cut:?}");
        }
        // 9 cells: 4 CJK chars (8 cells) + ellipsis
        assert_eq!(truncate("夜に駆ける", 9), "夜に駆け…");
        assert_eq!(width(&truncate("夜に駆ける", 9)), 9);
    }

    #[test]
    fn emoji_truncation_never_splits() {
        let s = "🎵🎶🎧🎤🎸";
        for max in 1..12usize {
            let cut = truncate(s, max);
            assert!(width(&cut) <= max, "max={max} cut={cut:?}");
            assert!(!cut.is_empty());
        }
        assert_eq!(truncate("🎵🎶🎧", 4), "🎵…");
        assert_eq!(width(&truncate("🎵🎶🎧", 4)), 3);
    }

    #[test]
    fn pad_and_center() {
        assert_eq!(pad_right("ab", 5), "ab   ");
        assert_eq!(pad_left("ab", 5), "   ab");
        assert_eq!(center("ab", 6), "  ab  ");
        assert_eq!(width(&pad_right("夜に", 7)), 7);
    }

    #[test]
    fn durations_and_bytes() {
        assert_eq!(duration(65_000), "1:05");
        assert_eq!(duration(3_725_000), "1:02:05");
        assert_eq!(bytes(2048), "2.0 KB");
    }
}
