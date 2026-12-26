//! Single source of truth for audio formats this build can decode and index.
//!
//! The scanner whitelist, the Settings validation and the decoder all refer to
//! this table, so a format listed in `library.extensions` is always one the
//! pure-Rust symphonia stack can actually decode. Formatted support matrix:
//! `docs/formats.md`.

/// Extensions (lowercase, no dot) the bundled symphonia build decodes reliably.
///
/// Order is the default scan whitelist order.
pub const DECODABLE_EXTENSIONS: &[&str] = &["mp3", "flac", "m4a", "aac", "ogg", "wav", "aiff"];

/// Formats a user may reasonably try that this build cannot decode, with the
/// reason shown when such an extension is rejected.
pub const UNSUPPORTED_FORMATS: &[(&str, &str)] = &[
    ("opus", "symphonia 0.6 不支持 Opus 解码"),
    ("ape", "symphonia 不支持 Monkey's Audio（APE）解码"),
    ("dsf", "symphonia 不支持 DSD（DSF/DFF）解码"),
    ("wv", "symphonia 不支持 WavPack 解码"),
    ("wma", "不支持 WMA 解码"),
    ("mpc", "不支持 Musepack 解码"),
    ("aif", "请改用 aiff 扩展名"),
];

/// Normalise one extension token: trim, drop leading dots, ASCII lowercase.
pub fn normalise_extension(raw: &str) -> Option<String> {
    let ext = raw
        .trim()
        .trim_start_matches('.')
        .trim()
        .to_ascii_lowercase();
    (!ext.is_empty()).then_some(ext)
}

/// True when `ext` (with or without a leading dot, any case) names a decodable format.
pub fn is_decodable_extension(ext: &str) -> bool {
    normalise_extension(ext).is_some_and(|ext| DECODABLE_EXTENSIONS.contains(&ext.as_str()))
}

/// True when a local library row points at a container this build cannot
/// decode (for example legacy APE/DSF/WV/Opus rows indexed by older versions).
///
/// Remote tracks are never reported as unsupported here; their playback goes
/// through the provider and the online streaming policy instead.
pub fn track_is_unsupported_format(track: &crate::types::Track) -> bool {
    if track.source != crate::types::SourceKind::Local {
        return false;
    }
    let ext = track
        .format
        .as_deref()
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_lowercase)
        .or_else(|| {
            track
                .path
                .as_deref()
                .and_then(|path| path.extension())
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase)
        });
    ext.is_some_and(|ext| !is_decodable_extension(&ext))
}

/// The default scan whitelist as owned lowercase strings.
pub fn decodable_extensions() -> Vec<String> {
    DECODABLE_EXTENSIONS
        .iter()
        .map(|ext| (*ext).to_string())
        .collect()
}

/// Why `ext` is not decodable, when it is a known unsupported format.
pub fn unsupported_reason(ext: &str) -> Option<&'static str> {
    let ext = normalise_extension(ext)?;
    UNSUPPORTED_FORMATS
        .iter()
        .find(|(name, _)| *name == ext)
        .map(|(_, reason)| *reason)
}

/// Split an editable extension list into accepted decodable extensions and
/// rejected tokens (deduplicated in input order, lowercase, no dots).
///
/// Splits on whitespace, commas and semicolons. An empty input yields two empty
/// lists; callers substitute [`decodable_extensions`] when the accepted list is
/// empty.
pub fn split_extensions(input: &str) -> (Vec<String>, Vec<String>) {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for part in input.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let Some(ext) = normalise_extension(part) else {
            continue;
        };
        if is_decodable_extension(&ext) {
            if !accepted.contains(&ext) {
                accepted.push(ext);
            }
        } else if !rejected.contains(&ext) {
            rejected.push(ext);
        }
    }
    (accepted, rejected)
}

/// Human-readable rejection note for a list of rejected extensions.
pub fn rejection_message(rejected: &[String]) -> Option<String> {
    if rejected.is_empty() {
        return None;
    }
    let details: Vec<String> = rejected
        .iter()
        .map(|ext| match unsupported_reason(ext) {
            Some(reason) => format!("{ext}（{reason}）"),
            None => format!("{ext}（不支持解码）"),
        })
        .collect();
    Some(format!("已忽略不支持的扩展名：{}", details.join("、")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_default_extension_is_decodable_and_unique() {
        let mut seen = Vec::new();
        for ext in DECODABLE_EXTENSIONS {
            assert!(is_decodable_extension(ext), "{ext}");
            assert!(!seen.contains(ext), "duplicate {ext}");
            seen.push(*ext);
        }
        assert_eq!(decodable_extensions(), seen);
    }

    #[test]
    fn known_unplayable_formats_are_not_in_the_defaults() {
        for unsupported in ["opus", "ape", "dsf", "wv", "wma"] {
            assert!(!is_decodable_extension(unsupported), "{unsupported}");
            assert!(
                !DECODABLE_EXTENSIONS.contains(&unsupported),
                "{unsupported} must not be scanned by default"
            );
            assert!(unsupported_reason(unsupported).is_some());
        }
    }

    #[test]
    fn legacy_rows_are_flagged_by_format_or_path_extension() {
        use crate::types::{SourceKind, Track};
        let mut ape = Track::local("/music/old.ape");
        ape.format = Some("ape".to_string());
        assert!(track_is_unsupported_format(&ape));

        let mut opus = Track::local("/music/old.opus");
        opus.format = None;
        assert!(track_is_unsupported_format(&opus));

        let mut flac = Track::local("/music/good.flac");
        flac.format = Some("flac".to_string());
        assert!(!track_is_unsupported_format(&flac));

        let mut remote = Track::local("/music/remote");
        remote.source = SourceKind::Remote;
        remote.format = Some("ape".to_string());
        assert!(!track_is_unsupported_format(&remote));
    }

    #[test]
    fn split_extensions_accepts_case_and_dots_and_reports_rejections() {
        let (ok, bad) = split_extensions("FLAC, .mp3; ape  flac .opus ogg mp3");
        assert_eq!(ok, vec!["flac", "mp3", "ogg"]);
        assert_eq!(bad, vec!["ape", "opus"]);
        let message = rejection_message(&bad).expect("message");
        assert!(message.contains("ape"));
        assert!(message.contains("opus"));
        assert!(rejection_message(&[]).is_none());
        let (none, none_bad) = split_extensions("  , ; ");
        assert!(none.is_empty() && none_bad.is_empty());
        assert!(is_decodable_extension(".AIFF"));
    }
}
