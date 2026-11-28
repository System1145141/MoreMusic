//! Kugou request signing primitives.
//!
//! Ported line by line from EchoMusic's `util/helper.js` and `util/crypto.js`,
//! which mirror the official Android client. Every function here is pure: no
//! I/O and no global state beyond a lazily parsed public key.

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use md5::{Digest, Md5};
use rsa::pkcs8::DecodePublicKey;
use rsa::rand_core::{TryCryptoRng, TryRng};
use rsa::{Pkcs1v15Encrypt, PublicKey};

/// Playback app id used by the standard (non-lite) client.
pub const APPID: u32 = 1005;
/// Client version used by the standard client.
pub const CLIENTVER: u32 = 20489;
/// Signature salt for the standard Android client.
pub const ANDROID_SALT: &str = "OIlwieks28dk2k092lksi2UIkp";
/// Signature salt for the lite ("概念版") Android client.
pub const ANDROID_SALT_LITE: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
/// Signature salt for the web client.
pub const WEB_SALT: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
/// Salt of the generic `sign` parameter (`signParams`), appended last.
pub const SIGN_PARAMS_SALT: &str = "R6snCXJgbCaj9WFRJKefTMIFp0ey6Gza";
/// Salt of the per-request `key` parameter (`signKey`).
pub const SIGN_KEY_SALT: &str = "57ae12eb6890223e355ccfcb74edf70d";
/// Lite variant of [`SIGN_KEY_SALT`].
pub const SIGN_KEY_SALT_LITE: &str = "185672dd44712f60bb1736df5a377e82";
/// Salt of the cloud-list key (`signCloudKey`).
pub const CLOUD_KEY_SALT: &str = "ebd1ac3134c880bda6a2194537843caa0162e2e7";
/// Fixed salt of the device registration signature.
pub const REGISTER_SALT: &str = "1014";
/// Character set used to build the random playlist AES key.
pub const PLAYLIST_KEY_CHARSET: &str = "1234567890abcdefghijklmnopqrstuvwxyz";

/// The RSA public key embedded in the shipped client (`util/crypto.js`).
pub const RSA_PUBLIC_KEY_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDIAG7QOELSYoIJvTFJhMpe1s/g\n",
    "bjDJX51HBNnEl5HXqTW6lQ7LC8jr9fWZTwusknp+sVGzwd40MwP6U5yDE27M/X1+\n",
    "UR4tvOGOqp94TJtQ1EPnWGWXngpeIW5GxoQGao1rmYWAu6oi1z9XkChrsUdC6DJE\n",
    "5E221wf/4WLFxwAtRQIDAQAB\n",
    "-----END PUBLIC KEY-----\n",
);

/// A borrowed request parameter.
pub type Param<'a> = (&'a str, &'a str);

/// Failure of a signing or encryption primitive.
#[derive(Debug, thiserror::Error)]
pub enum SignError {
    /// The underlying primitive refused the input (bad key, oversized payload).
    #[error("crypto error: {0}")]
    Crypto(String),
}

/// Lowercase hex encoding.
fn hex(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(TABLE[(byte >> 4) as usize] as char);
        out.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    out
}

/// `md5(data)` as 32 lowercase hex characters.
pub fn md5_hex(data: impl AsRef<[u8]>) -> String {
    let mut hasher = Md5::new();
    hasher.update(data.as_ref());
    hex(&hasher.finalize())
}

fn finish(hasher: Md5) -> String {
    hex(&hasher.finalize())
}

fn sorted_by_key<'a>(params: &[Param<'a>]) -> Vec<Param<'a>> {
    let mut pairs = params.to_vec();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    pairs
}

/// `signatureAndroidParams`: `md5(salt + "k=v" + data + salt)`.
///
/// Keys are sorted, pairs are concatenated without separators, and `data`
/// (usually the exact JSON request body) is spliced in before the final salt.
pub fn signature_android(params: &[Param<'_>], data: &[u8]) -> String {
    signature_android_with_salt(params, data, ANDROID_SALT)
}

/// [`signature_android`] with an explicit salt (lite client, unit tests).
pub fn signature_android_with_salt(params: &[Param<'_>], data: &[u8], salt: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(salt.as_bytes());
    for (key, value) in sorted_by_key(params) {
        hasher.update(key.as_bytes());
        hasher.update(b"=");
        hasher.update(value.as_bytes());
    }
    hasher.update(data);
    hasher.update(salt.as_bytes());
    finish(hasher)
}

/// `signatureWebParams`: sorts the `"k=v"` strings themselves, then joins.
pub fn signature_web(params: &[Param<'_>], data: &[u8]) -> String {
    let mut parts: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    parts.sort();
    let mut hasher = Md5::new();
    hasher.update(WEB_SALT.as_bytes());
    for part in &parts {
        hasher.update(part.as_bytes());
    }
    hasher.update(data);
    hasher.update(WEB_SALT.as_bytes());
    finish(hasher)
}

/// `signatureRegisterParams`: values only, sorted, wrapped in `"1014"`.
pub fn signature_register(params: &[Param<'_>]) -> String {
    let mut values: Vec<&str> = params.iter().map(|(_, v)| *v).collect();
    values.sort_unstable();
    let mut joined = String::new();
    for value in values {
        joined.push_str(value);
    }
    md5_hex(format!("{REGISTER_SALT}{joined}{REGISTER_SALT}"))
}

/// `signParams`: `md5("k""v" + data + salt)`.
pub fn sign_params(params: &[Param<'_>], data: &[u8]) -> String {
    let mut buf = String::new();
    for (key, value) in sorted_by_key(params) {
        buf.push_str(key);
        buf.push_str(value);
    }
    let mut hasher = Md5::new();
    hasher.update(buf.as_bytes());
    hasher.update(data);
    hasher.update(SIGN_PARAMS_SALT.as_bytes());
    finish(hasher)
}

/// `signKey`: `md5(hash + salt + appid + mid + userid)`.
pub fn sign_key(hash: &str, mid: &str, userid: u64, appid: u32) -> String {
    md5_hex(format!("{hash}{SIGN_KEY_SALT}{appid}{mid}{userid}"))
}

/// `signCloudKey`: `md5("musicclound" + hash + pid + salt)`.
pub fn sign_cloud_key(hash: &str, pid: &str) -> String {
    md5_hex(format!("musicclound{hash}{pid}{CLOUD_KEY_SALT}"))
}

/// `signParamsKey`: `md5(appid + salt + clientver + data)`.
pub fn sign_params_key(data: &str, appid: u32, clientver: u32) -> String {
    md5_hex(format!("{appid}{ANDROID_SALT}{clientver}{data}"))
}
/// Source of cryptographic randomness for RSA padding and playlist keys.
struct SysRng;

impl TryRng for SysRng {
    type Error = getrandom::Error;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut buf = [0u8; 4];
        self.try_fill_bytes(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut buf = [0u8; 8];
        self.try_fill_bytes(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(dst)
    }
}

impl TryCryptoRng for SysRng {}

fn public_key() -> Result<&'static PublicKey, SignError> {
    static KEY: std::sync::OnceLock<Result<PublicKey, String>> = std::sync::OnceLock::new();
    match KEY.get_or_init(|| {
        PublicKey::from_public_key_pem(RSA_PUBLIC_KEY_PEM).map_err(|e| e.to_string())
    }) {
        Ok(key) => Ok(key),
        Err(err) => Err(SignError::Crypto(err.clone())),
    }
}

/// `rsaEncrypt2`: PKCS#1 v1.5 encryption of `msg`, returned as **hex**.
///
/// The shipped client returns hex (`forge.util.bytesToHex`), not base64; with
/// the 1024-bit key that is always 128 bytes / 256 hex characters.
pub fn rsa_encrypt2(msg: &str) -> Result<String, SignError> {
    let key = public_key()?;
    let mut rng = SysRng;
    let cipher = key
        .encrypt(&mut rng, Pkcs1v15Encrypt, msg.as_bytes())
        .map_err(|e| SignError::Crypto(e.to_string()))?;
    Ok(hex(&cipher))
}

/// Same ciphertext as [`rsa_encrypt2`], base64 encoded (some endpoints use it).
pub fn rsa_encrypt2_base64(msg: &str) -> Result<String, SignError> {
    let key = public_key()?;
    let mut rng = SysRng;
    let cipher = key
        .encrypt(&mut rng, Pkcs1v15Encrypt, msg.as_bytes())
        .map_err(|e| SignError::Crypto(e.to_string()))?;
    Ok(B64.encode(cipher))
}

/// Same ciphertext as [`rsa_encrypt2`], upper-case hex (cloud list requests).
pub fn rsa_encrypt2_upper(msg: &str) -> Result<String, SignError> {
    Ok(rsa_encrypt2(msg)?.to_uppercase())
}

/// A playlist payload encrypted the way `playlistAesEncrypt` does it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlaylistCipher {
    /// The 6-character key the server needs to decrypt `str`.
    pub key: String,
    /// base64 of the AES-CBC/PKCS7 ciphertext.
    #[serde(rename = "str")]
    pub cipher_text: String,
}

fn arr16(bytes: &[u8]) -> Result<[u8; 16], SignError> {
    <[u8; 16]>::try_from(bytes).map_err(|_| SignError::Crypto("expected 16 bytes".to_string()))
}

/// `randomString(6).toLowerCase()` from `util/util.js`.
pub fn random_playlist_key() -> String {
    use rand::Rng as _;
    let mut rng = rand::rng();
    let mut key = String::with_capacity(6);
    for _ in 0..6 {
        let idx = rng.random_range(0..PLAYLIST_KEY_CHARSET.len());
        key.push(PLAYLIST_KEY_CHARSET.as_bytes()[idx] as char);
    }
    key
}

/// AES-128-CBC/PKCS7 encryption with the key and IV derived from `key`.
///
/// `key` and `iv` are `md5(key)` split in half and used as 16 ASCII bytes each,
/// exactly like the JavaScript implementation.
pub fn playlist_aes_encrypt_with_key(key: &str, plain: &str) -> Result<PlaylistCipher, SignError> {
    let digest = md5_hex(key);
    let (key_hex, iv_hex) = digest.as_bytes().split_at(16);
    let cipher = Aes128::new(&Array::from(arr16(key_hex)?));
    let mut prev = arr16(iv_hex)?;

    let mut buf = plain.as_bytes().to_vec();
    let pad = 16 - buf.len() % 16;
    buf.extend(std::iter::repeat_n(pad as u8, pad));

    for chunk in buf.chunks_mut(16) {
        for (byte, prev_byte) in chunk.iter_mut().zip(prev.iter()) {
            *byte ^= *prev_byte;
        }
        let mut block = Array::from(arr16(chunk)?);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(chunk);
    }

    Ok(PlaylistCipher {
        key: key.to_string(),
        cipher_text: B64.encode(&buf),
    })
}

/// `playlistAesEncrypt`: random key plus ciphertext, ready for the JSON body.
pub fn playlist_aes_encrypt(plain: &str) -> Result<PlaylistCipher, SignError> {
    let key = random_playlist_key();
    playlist_aes_encrypt_with_key(&key, plain)
}

/// Inverse of [`playlist_aes_encrypt_with_key`].
pub fn playlist_aes_decrypt(key: &str, cipher_text_b64: &str) -> Result<String, SignError> {
    let digest = md5_hex(key);
    let (key_hex, iv_hex) = digest.as_bytes().split_at(16);
    let cipher = Aes128::new(&Array::from(arr16(key_hex)?));
    let mut prev = arr16(iv_hex)?;
    let mut buf = B64
        .decode(cipher_text_b64.trim())
        .map_err(|e| SignError::Crypto(e.to_string()))?;
    if buf.is_empty() || buf.len() % 16 != 0 {
        return Err(SignError::Crypto(
            "ciphertext is not block aligned".to_string(),
        ));
    }
    for chunk in buf.chunks_mut(16) {
        let mut chain = [0u8; 16];
        chain.copy_from_slice(chunk);
        let mut block = Array::from(chain);
        cipher.decrypt_block(&mut block);
        for (byte, prev_byte) in block.iter_mut().zip(prev.iter()) {
            *byte ^= *prev_byte;
        }
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(&chain);
    }
    let pad = *buf
        .last()
        .ok_or_else(|| SignError::Crypto("empty plaintext".to_string()))? as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err(SignError::Crypto("invalid PKCS7 padding".to_string()));
    }
    buf.truncate(buf.len() - pad);
    String::from_utf8(buf).map_err(|e| SignError::Crypto(e.to_string()))
}
#[cfg(test)]
mod tests {
    use super::*;

    const MID: &str = "308741372901437977228425563242293240765";

    #[test]
    fn android_signature_of_no_params() {
        assert_eq!(
            signature_android(&[], b""),
            "e50072d8e653ce3e0b2ebecd70f5f7d1"
        );
    }

    #[test]
    fn android_signature_single_param() {
        assert_eq!(
            signature_android(&[("a", "1")], b""),
            "1e327cbf961f35919716aeabf27f8701"
        );
    }

    #[test]
    fn android_signature_ignores_input_order() {
        let forward = signature_android(&[("a", "1"), ("b", "2")], b"");
        let reverse = signature_android(&[("b", "2"), ("a", "1")], b"");
        assert_eq!(forward, "b97698f1a4fbf02b349ca851b5dce224");
        assert_eq!(forward, reverse);
    }

    #[test]
    fn android_signature_cjk_values() {
        assert_eq!(
            signature_android(&[("keyword", "周杰伦"), ("page", "1")], b""),
            "1358a6d98ab656948478dd2c5b5a4245"
        );
    }

    #[test]
    fn android_signature_keeps_url_special_chars_raw() {
        assert_eq!(
            signature_android(&[("keyword", "a b&c=d"), ("x", "~/!*")], b""),
            "3167a01793e5683a57b463c7663d9687"
        );
    }

    #[test]
    fn android_signature_includes_body() {
        assert_eq!(
            signature_android(&[("a", "1")], br#"{"k":"v"}"#),
            "9ba6b3e0f2eb0326c05d80c854ad72a5"
        );
    }

    #[test]
    fn android_signature_lite_salt_differs() {
        let standard = signature_android(&[("a", "1")], b"");
        let lite = signature_android_with_salt(&[("a", "1")], b"", ANDROID_SALT_LITE);
        assert_ne!(standard, lite);
        assert_eq!(lite.len(), 32);
    }

    #[test]
    fn web_signature_sorts_joined_pairs() {
        assert_eq!(
            signature_web(&[("b", "2"), ("a", "1")], b""),
            "70ccbef64fdcc9271fe883d1d7f07395"
        );
    }

    #[test]
    fn sign_params_uses_key_value_without_separator() {
        assert_eq!(
            sign_params(&[("a", "1"), ("b", "2")], b""),
            "99184ced4ed9191a5d5b8e695c3e5f4c"
        );
    }

    #[test]
    fn sign_params_key_matches_client() {
        assert_eq!(
            sign_params_key("1700000000", APPID, CLIENTVER),
            "a1f65b6a8fe7e191521406ce8661ae02"
        );
    }

    #[test]
    fn sign_key_matches_client() {
        assert_eq!(
            sign_key("B529AC4852B0262F39E2A3332E3BE436", MID, 0, APPID),
            "1ecf4ae38f605aec4031a0a489f3b126"
        );
    }

    #[test]
    fn sign_cloud_key_matches_client() {
        assert_eq!(
            sign_cloud_key("ABC123", "411"),
            "c2348b6ea8ec7edcf98544c5ab999a77"
        );
    }

    #[test]
    fn register_signature_sorts_values_only() {
        let a = signature_register(&[("mid", "b"), ("dfid", "a")]);
        assert_eq!(a, md5_hex(String::from("1014") + "ab" + "1014"));
        assert_eq!(a, "0dfa039a86952b0cc33a1b2f312f5c9c");
        assert_eq!(a, signature_register(&[("x", "a"), ("y", "b")]));
    }

    #[test]
    fn rsa_output_is_128_bytes_of_hex() {
        let hex = rsa_encrypt2("1700000000").expect("rsa");
        assert_eq!(hex.len(), 256, "1024-bit key => 128 bytes => 256 hex chars");
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn rsa_padding_is_randomized() {
        let first = rsa_encrypt2("same").expect("rsa");
        let second = rsa_encrypt2("same").expect("rsa");
        assert_ne!(first, second);
    }

    #[test]
    fn rsa_base64_is_172_chars() {
        let b64 = rsa_encrypt2_base64("x").expect("rsa");
        assert_eq!(b64.len(), 172);
        assert_eq!(B64.decode(b64).expect("b64").len(), 128);
    }

    #[test]
    fn aes_round_trip() {
        let plain = r#"{"song":"晴天","id":12345}"#;
        let enc = playlist_aes_encrypt_with_key("abc123", plain).expect("encrypt");
        let back = playlist_aes_decrypt("abc123", &enc.cipher_text).expect("decrypt");
        assert_eq!(back, plain);
    }

    #[test]
    fn aes_matches_reference_ciphertext() {
        // Produced by node:crypto with the same derivation helper.js uses.
        let raw = include_str!("../../../fixtures/kugou/aes.json");
        let fixture: serde_json::Value = serde_json::from_str(raw).expect("aes fixture");
        let key = fixture["key"].as_str().expect("key");
        let plain = fixture["plain"].as_str().expect("plain");
        let cipher = fixture["cipher"].as_str().expect("cipher");
        assert_eq!(playlist_aes_decrypt(key, cipher).expect("decrypt"), plain);
        assert_eq!(
            playlist_aes_encrypt_with_key(key, plain)
                .expect("encrypt")
                .cipher_text,
            cipher
        );
    }

    #[test]
    fn aes_rejects_bad_padding() {
        assert!(playlist_aes_decrypt("abc123", &B64.encode([0u8; 32])).is_err());
    }

    #[test]
    fn playlist_key_uses_lowercase_charset() {
        for _ in 0..64 {
            let key = random_playlist_key();
            assert_eq!(key.len(), 6);
            assert!(key.chars().all(|c| PLAYLIST_KEY_CHARSET.contains(c)));
        }
    }
}
