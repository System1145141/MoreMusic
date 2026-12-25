//! Simplified <-> Traditional Chinese conversion backed by OpenCC dictionaries.
//!
//! Powered by `opencc-fmmseg` (phrase-aware forward maximum matching) with a
//! single process-wide, lazily initialized [`OpenCC`] instance that runs with
//! Rayon parallelism disabled (`set_parallel(false)`). Short lyric lines do not
//! benefit from a thread pool, and disabling parallel conversion avoids spawning
//! or blocking on background worker threads on the UI path.
//!
//! Profiles match EchoMusic's six lyric conversion modes:
//!
//! * [`ScriptVariant::Original`] — untouched (`Cow::Borrowed`).
//! * [`ScriptVariant::Simplified`] — `t2s`.
//! * [`ScriptVariant::Traditional`] — `s2t`.
//! * [`ScriptVariant::TraditionalVariants`] — `tw2t(s2t(text))` (EchoMusic's
//!   `s2t-variants` chain, which normalizes Taiwan-specific characters to
//!   standard OpenCC traditional variants).
//! * [`ScriptVariant::TraditionalTw`] — `s2tw` (Taiwan standard + vocabulary).
//! * [`ScriptVariant::TraditionalHk`] — `s2hk` (Hong Kong standard + vocabulary).
//!
//! Phrase conversion (e.g. `软件` -> `軟體`) can occasionally change character
//! count (for example `内存` -> `記憶體`). When line words no longer cover the
//! converted line text, [`crate::set_script`] clears per-word timings so karaoke
//! highlighting falls back to line progress over the converted text.
//!
//! # Licenses and binary size
//!
//! * `opencc-fmmseg` source code is licensed under **MIT**.
//! * The bundled OpenCC dictionaries/configurations are licensed under the
//!   **Apache License, Version 2.0** (Copyright © OpenCC contributors), as
//!   documented in `opencc-fmmseg`'s `THIRD_PARTY_NOTICES.md` and `dicts/LICENSE`.
//! * Binary size impact: `opencc-fmmseg` embeds
//!   `src/dictionary_lib/dicts/dictionary_maxlength.zstd` (**~598 KB** compressed,
//!   597,634 bytes) plus ~40 KB of Unicode/IDS tables. After Zstd decompression at
//!   first use, the in-memory phrase dictionaries and starter indexes occupy
//!   roughly **5–15 MB** of RAM. Measured/expected release binary overhead for
//!   `mm-lyrics` is therefore roughly **1.5–2.5 MB** uncompressed (embedded
//!   compressed dictionary + CBOR/Zstd decoder + converter code); exact size
//!   depends on target architecture and link-time optimization settings.
//! * `opencc-fmmseg` 0.12 declares `rayon` as an unconditional dependency (there
//!   are no Cargo features to disable), so the crate is linked, but no rayon
//!   thread pool is spawned because `set_parallel(false)` forces the serial path.

use std::borrow::Cow;
use std::sync::LazyLock;

use mm_core::ScriptVariant;
use opencc_fmmseg::{CustomDictMode, CustomDictSpec, DictSlot, DictionaryMaxlength, OpenCC};

use crate::hanzi_table::{SIMPLIFIED_TO_TRADITIONAL, TRADITIONAL_TO_SIMPLIFIED};

/// Process-wide serial OpenCC converter; `None` when the embedded dictionary
/// failed to load, in which case callers fall back to the character tables.
/// Reverse-variant dictionaries from upstream OpenCC (see `data/README.md`).
/// Embedded so the `traditional-variants` profile (异体繁体: 裏/羣/峯/爲 ...)
/// matches EchoMusic's `s2t-variants` chain.
const TW_VARIANTS_REV: &str = include_str!("../data/TWVariantsRev.txt");
const TW_VARIANTS_REV_PHRASES: &str = include_str!("../data/TWVariantsRevPhrases.txt");

/// Parse an OpenCC dictionary file (tab-separated `source<TAB>target...`) into
/// `(source, first_target)` pairs; comments and blank lines are ignored.
fn dictionary_pairs(data: &str) -> Result<Vec<(String, String)>, String> {
    data.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (source, targets) = line
                .split_once('\t')
                .ok_or_else(|| format!("invalid OpenCC dictionary entry: {line:?}"))?;
            let target = targets
                .split_whitespace()
                .next()
                .ok_or_else(|| format!("empty OpenCC dictionary target: {line:?}"))?;
            if source.chars().count() != target.chars().count() {
                return Err(format!(
                    "OpenCC dictionary entry changes char count: {line:?}"
                ));
            }
            Ok((source.to_owned(), target.to_owned()))
        })
        .collect()
}

/// Build the embedded dictionary with the reverse-variant slots overridden so
/// `tw2t` converts Taiwan standard forms back to the standard variants
/// (裡面 -> 裏面, 群眾 -> 羣衆, 峰 -> 峯, 為 -> 爲, ...).
fn load_dictionary() -> Result<DictionaryMaxlength, String> {
    let tw_variants = dictionary_pairs(TW_VARIANTS_REV)?;
    let tw_variants_phrases = dictionary_pairs(TW_VARIANTS_REV_PHRASES)?;
    DictionaryMaxlength::from_zstd()
        .and_then(|dictionary| {
            dictionary.with_custom_dicts(&[
                CustomDictSpec {
                    slot: DictSlot::TWVariantsRev,
                    pairs: tw_variants,
                    mode: CustomDictMode::Override,
                },
                CustomDictSpec {
                    slot: DictSlot::TWVariantsRevPhrases,
                    pairs: tw_variants_phrases,
                    mode: CustomDictMode::Override,
                },
            ])
        })
        .map_err(|error| format!("invalid bundled OpenCC dictionaries: {error:?}"))
}

static OPENCC: LazyLock<Option<OpenCC>> = LazyLock::new(|| {
    OpenCC::clear_last_error();
    let dictionary = match load_dictionary() {
        Ok(dictionary) => dictionary,
        Err(error) => {
            tracing::warn!(
                %error,
                "opencc-fmmseg dictionary failed to load; falling back to static hanzi tables"
            );
            return None;
        }
    };
    let mut converter = OpenCC::from_dictionary(dictionary);
    converter.set_parallel(false);
    if converter.get_parallel() {
        return None;
    }
    Some(converter)
});

/// Convert text to the requested script (Original returns it untouched).
pub fn convert(text: &str, variant: ScriptVariant) -> Cow<'_, str> {
    if variant == ScriptVariant::Original || text.is_empty() {
        return Cow::Borrowed(text);
    }
    let Some(converter) = OPENCC.as_ref() else {
        return match variant {
            ScriptVariant::Original => Cow::Borrowed(text),
            ScriptVariant::Simplified => map(text, TRADITIONAL_TO_SIMPLIFIED),
            ScriptVariant::Traditional
            | ScriptVariant::TraditionalVariants
            | ScriptVariant::TraditionalTw
            | ScriptVariant::TraditionalHk => map(text, SIMPLIFIED_TO_TRADITIONAL),
        };
    };
    let converted = match variant {
        ScriptVariant::Original => return Cow::Borrowed(text),
        ScriptVariant::Simplified => converter.t2s(text, false),
        ScriptVariant::Traditional => converter.s2t(text, false),
        ScriptVariant::TraditionalVariants => converter.tw2t(&converter.s2t(text, false), false),
        ScriptVariant::TraditionalTw => converter.s2tw(text, false),
        ScriptVariant::TraditionalHk => converter.s2hk(text, false),
    };
    if converted == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(converted)
    }
}

/// Convert text to 简体中文 (`t2s`).
pub fn to_simplified(text: &str) -> Cow<'_, str> {
    convert(text, ScriptVariant::Simplified)
}

/// Convert text to 繁體中文 (`s2t`, general Traditional standard).
pub fn to_traditional(text: &str) -> Cow<'_, str> {
    convert(text, ScriptVariant::Traditional)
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
    use std::time::{Duration, Instant};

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
        for variant in ScriptVariant::ALL {
            for text in ["国后说这个", "我们都在等待", "简体字测试 ABC 123"] {
                let once = convert(text, variant).into_owned();
                let twice = convert(&once, variant).into_owned();
                assert_eq!(once, twice, "{variant:?} second pass differed for {text}");
            }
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
    fn fallback_tables_are_sorted() {
        for window in SIMPLIFIED_TO_TRADITIONAL.windows(2) {
            assert!(window[0].0 < window[1].0);
        }
        for window in TRADITIONAL_TO_SIMPLIFIED.windows(2) {
            assert!(window[0].0 < window[1].0);
        }
    }

    #[test]
    fn opencc_singleton_uses_bundled_dictionary_serially() {
        let converter = OPENCC
            .as_ref()
            .expect("embedded OpenCC dictionary must initialize");
        assert!(!converter.get_parallel(), "parallel conversion must be off");
    }

    #[test]
    fn six_profiles_feature_word_matrix() {
        // Reference pairs: (input, simplified, traditional, variants, tw, hk).
        let cases = [
            ("软件", "软件", "軟件", "軟件", "軟件", "軟件"),
            ("服务器", "服务器", "服務器", "服務器", "服務器", "服務器"),
            ("网络", "网络", "網絡", "網絡", "網絡", "網絡"),
            ("记忆", "记忆", "記憶", "記憶", "記憶", "記憶"),
            ("才华", "才华", "才華", "才華", "才華", "才華"),
            ("头发", "头发", "頭髮", "頭髮", "頭髮", "頭髮"),
            ("台灯", "台灯", "檯燈", "檯燈", "檯燈", "枱燈"),
        ];
        for (input, s, t, variants, tw, hk) in cases {
            assert_eq!(convert(input, ScriptVariant::Original), input);
            assert_eq!(convert(input, ScriptVariant::Simplified), s, "simplified");
            assert_eq!(
                convert(input, ScriptVariant::Traditional),
                t,
                "s2t for {input}"
            );
            assert_eq!(
                convert(input, ScriptVariant::TraditionalVariants),
                variants,
                "s2t-variants for {input}"
            );
            assert_eq!(
                convert(input, ScriptVariant::TraditionalTw),
                tw,
                "s2tw for {input}"
            );
            assert_eq!(
                convert(input, ScriptVariant::TraditionalHk),
                hk,
                "s2hk for {input}"
            );
        }

        // Character-level differences between Taiwan/HK and variant profiles.
        assert_eq!(convert("里面", ScriptVariant::Traditional), "裡面");
        assert_eq!(convert("里面", ScriptVariant::TraditionalVariants), "裏面");
        assert_eq!(convert("里面", ScriptVariant::TraditionalTw), "裡面");
        assert_eq!(convert("里面", ScriptVariant::TraditionalHk), "裡面");
        // Reverse-variant chain matches EchoMusic's `s2t-variants` example and
        // preserves phrase exceptions (才華/著作/梁先生) and char count.
        let input = "因为你这里的群众，峰回路转。";
        assert_eq!(
            convert(input, ScriptVariant::Traditional),
            "因為你這裡的群眾，峰迴路轉。"
        );
        assert_eq!(
            convert(input, ScriptVariant::TraditionalVariants),
            "因爲你這裏的羣衆，峯迴路轉。"
        );
        assert_eq!(
            input.chars().count(),
            convert(input, ScriptVariant::TraditionalVariants)
                .chars()
                .count()
        );
        assert_eq!(
            convert(
                "才华 著作 梁先生 桥梁 人参 参加 口吃 吃饭",
                ScriptVariant::TraditionalVariants
            ),
            "才華 著作 梁先生 橋樑 人蔘 參加 口吃 喫飯"
        );
        assert_eq!(convert("台灯", ScriptVariant::TraditionalHk), "枱燈");
    }

    #[test]
    fn common_lyric_lines_preserve_char_count_and_highlighting() {
        let samples = [
            "我们在软件的海洋里等待网络的信号",
            "记忆中的才华与头发随风飘散",
            "服务器连接着每一个孤独的灵魂",
            "后来终于在眼泪中明白有些人一旦错过就不再",
        ];
        for text in samples {
            let len = text.chars().count();
            for variant in ScriptVariant::ALL {
                let out = convert(text, variant);
                assert_eq!(
                    out.chars().count(),
                    len,
                    "{variant:?} changed character count of {text:?} -> {out:?}"
                );
            }
        }
    }

    #[test]
    fn switching_back_restores_exact_original() {
        let src = "我们头发乱了, 软件的内存与网络的信号都在服务器里";
        // Original returns the source untouched; converting back to Simplified
        // from every Traditional profile restores the original simplified text.
        for variant in ScriptVariant::ALL {
            let converted = convert(src, variant).into_owned();
            assert_eq!(convert(&converted, ScriptVariant::Original), converted);
            let back = convert(&converted, ScriptVariant::Simplified).into_owned();
            assert_eq!(
                back, src,
                "round trip through {variant:?} must restore {src}"
            );
        }
    }

    #[test]
    fn converts_100_lyric_lines_quickly() {
        let lines: Vec<String> = (0..100)
            .map(|i| format!("第{i}句：软件与服务器连接网络，记忆里的头发和才华都在发光。"))
            .collect();
        // Warm up the lazy dictionary on a small string first.
        let start_init = Instant::now();
        let _ = convert("初始化", ScriptVariant::TraditionalTw);
        let init_time = start_init.elapsed();

        let start = Instant::now();
        for variant in ScriptVariant::ALL {
            for line in &lines {
                let out = convert(line, variant);
                std::hint::black_box(out);
            }
        }
        let elapsed: Duration = start.elapsed();
        eprintln!(
            "OpenCC lazy init: {init_time:?}; 100 lines x 6 profiles (600 conversions): {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "conversion took too long: {elapsed:?}"
        );
    }
}
