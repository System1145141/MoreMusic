//! Decoding of Kugou lyric payloads (KRC is XOR-obfuscated zlib, LRC is base64 text).

use std::io::Read;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::ZlibDecoder;
use mm_core::provider::ProviderError;

/// XOR key Kugou applies to KRC payloads after a 4 byte header.
pub const KRC_XOR_KEY: [u8; 16] = [
    64, 71, 97, 119, 94, 50, 116, 71, 81, 54, 49, 45, 206, 210, 110, 105,
];

/// Header length skipped before the XOR pass.
pub const KRC_HEADER_LEN: usize = 4;

/// Apply the KRC XOR mask in place order (returns a new buffer).
pub fn krc_xor(data: &[u8]) -> Vec<u8> {
    data.iter()
        .enumerate()
        .map(|(index, byte)| byte ^ KRC_XOR_KEY[index % KRC_XOR_KEY.len()])
        .collect()
}

fn decode_base64(text: &str) -> Result<Vec<u8>, ProviderError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ProviderError::Decode("歌词负载为空".to_string()));
    }
    STANDARD
        .decode(trimmed)
        .map_err(|err| ProviderError::Decode(format!("歌词 base64 解码失败: {err}")))
}

/// Decode a base64 KRC payload into its plain text form.
///
/// Layout: 4 header bytes, then XOR-masked zlib data.
pub fn decode_krc_b64(text: &str) -> Result<String, ProviderError> {
    let raw = decode_base64(text)?;
    if raw.len() <= KRC_HEADER_LEN {
        return Err(ProviderError::Decode("歌词负载过短".to_string()));
    }
    let body = krc_xor(&raw[KRC_HEADER_LEN..]);
    let mut plain = String::new();
    ZlibDecoder::new(body.as_slice())
        .read_to_string(&mut plain)
        .map_err(|err| ProviderError::Decode(format!("歌词解压失败: {err}")))?;
    Ok(plain)
}

/// Decode a base64 LRC payload, stripping the UTF-8 BOM the service prepends.
pub fn decode_lrc_b64(text: &str) -> Result<String, ProviderError> {
    let raw = decode_base64(text)?;
    let plain = String::from_utf8(raw)
        .map_err(|err| ProviderError::Decode(format!("歌词编码无效: {err}")))?;
    Ok(plain.trim_start_matches('\u{feff}').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        let text = include_str!("../../../fixtures/kugou/krc-sample.b64.json");
        serde_json::from_str(text).expect("fixture json")
    }

    #[test]
    fn krc_fixture_decrypts_to_plain_lyric() {
        let value = fixture();
        let content = value["content"].as_str().expect("content");
        let plain = decode_krc_b64(content).expect("decode");
        assert!(plain.contains("[id:"), "krc keeps its id line: {plain:.80}");
        assert!(plain.contains("发如雪"), "krc carries the song text");
        assert!(plain.contains('[') && plain.contains(']'));
    }

    #[test]
    fn krc_xor_is_involutive() {
        let data = b"hello kugou lyrics";
        let masked = krc_xor(data);
        assert_ne!(masked.as_slice(), data.as_slice());
        assert_eq!(krc_xor(&masked).as_slice(), data.as_slice());
    }

    #[test]
    fn lrc_fixture_decodes_and_keeps_timestamps() {
        let text = include_str!("../../../fixtures/kugou/lyric-download-lrc.json");
        let value: serde_json::Value = serde_json::from_str(text).expect("json");
        let content = value["content"].as_str().expect("content");
        let plain = decode_lrc_b64(content).expect("decode");
        assert!(!plain.starts_with('\u{feff}'));
        assert!(plain.starts_with("[id:"));
    }

    #[test]
    fn empty_and_broken_payloads_are_reported() {
        assert!(matches!(
            decode_krc_b64("   "),
            Err(ProviderError::Decode(_))
        ));
        assert!(matches!(
            decode_lrc_b64("!!!!"),
            Err(ProviderError::Decode(_))
        ));
        let short = STANDARD.encode([1u8, 2, 3]);
        assert!(matches!(
            decode_krc_b64(&short),
            Err(ProviderError::Decode(_))
        ));
    }
}
