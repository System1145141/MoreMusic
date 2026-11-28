//! Simplified <-> Traditional Chinese conversion.
//!
//! Character-level and context-insensitive: the tables come from zhconv (see
//! hanzi_table.rs for provenance) and every code point is mapped on its own. That is
//! exactly what a lyric screen needs -- text length is preserved, so karaoke
//! highlight offsets stay valid -- but it cannot resolve characters that only differ
//! inside a phrase (干 -> 乾/幹, 发 -> 發/髮) or regional vocabulary (软件/軟體).

use std::borrow::Cow;

use mm_core::ScriptVariant;

use crate::hanzi_table::{SIMPLIFIED_TO_TRADITIONAL, TRADITIONAL_TO_SIMPLIFIED};

/// Convert text to the requested script (Original returns it untouched).
pub fn convert(text: &str, variant: ScriptVariant) -> Cow<'_, str> {
    match variant {
        ScriptVariant::Original => Cow::Borrowed(text),
        ScriptVariant::Simplified => to_simplified(text),
        ScriptVariant::Traditional => to_traditional(text),
    }
}

/// Convert text to 简体中文.
pub fn to_simplified(text: &str) -> Cow<'_, str> {
    map(text, TRADITIONAL_TO_SIMPLIFIED)
}

/// Convert text to 繁體中文 (Taiwan-standard characters, as zhconv picks them).
pub fn to_traditional(text: &str) -> Cow<'_, str> {
    map(text, SIMPLIFIED_TO_TRADITIONAL)
}

fn map<'a>(text: &'a str, table: &[(char, char)]) -> Cow<'a, str> {
    if !text.chars().any(|c| lookup(table, c).is_some()) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match lookup(table, c) {
            Some(mapped) => out.push(mapped),
            None => out.push(c),
        }
    }
    Cow::Owned(out)
}

fn lookup(table: &[(char, char)], c: char) -> Option<char> {
    table
        .binary_search_by(|probe| probe.0.cmp(&c))
        .ok()
        .map(|i| table[i].1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_pairs() {
        assert_eq!(to_traditional("国"), "國");
        assert_eq!(to_traditional("后"), "後");
        assert_eq!(to_traditional("说"), "說");
        assert_eq!(to_simplified("國"), "国");
        assert_eq!(to_simplified("後"), "后");
        assert_eq!(to_simplified("說"), "说");
    }

    #[test]
    fn mixed_sentence() {
        let simplified = "我们都在等待, 后来才知道";
        let traditional = to_traditional(simplified);
        assert_eq!(traditional, "我們都在等待, 後來才知道");
        assert_eq!(to_simplified(&traditional), "我们都在等待, 后来才知道");
    }

    #[test]
    fn conversion_is_idempotent() {
        for text in ["国后说这个", "我们都在等待", "简体字测试 ABC 123"] {
            let once = to_traditional(text).into_owned();
            let twice = to_traditional(&once).into_owned();
            assert_eq!(once, twice, "second pass differed for {text}");
            let back = to_simplified(&once).into_owned();
            let back_again = to_simplified(&back).into_owned();
            assert_eq!(back, back_again);
        }
    }

    #[test]
    fn ascii_and_original_borrow() {
        assert!(matches!(to_traditional("pure ascii"), Cow::Borrowed(_)));
        assert!(matches!(
            convert("国", ScriptVariant::Original),
            Cow::Borrowed("国")
        ));
    }

    #[test]
    fn tables_are_sorted() {
        for window in SIMPLIFIED_TO_TRADITIONAL.windows(2) {
            assert!(window[0].0 < window[1].0);
        }
        for window in TRADITIONAL_TO_SIMPLIFIED.windows(2) {
            assert!(window[0].0 < window[1].0);
        }
    }
}
