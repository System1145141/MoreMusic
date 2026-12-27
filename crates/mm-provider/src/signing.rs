//! Kugou request signing primitives.
//!
//! Ported line by line from EchoMusic's `util/helper.js` and `util/crypto.js`,
//! which mirror the official Android client. Every function here is pure: no
//! I/O and no global state beyond a lazily parsed public key.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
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

/// `sha1(input)` as 40 lowercase hex characters (pure Rust, FIPS 180-4).
pub fn sha1_hex(input: &str) -> String {
    let mut message = input.as_bytes().to_vec();
    let bit_len = (message.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    for chunk in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut digest = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    hex(&digest)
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
    sign_key_with_salt(hash, mid, userid, appid, SIGN_KEY_SALT)
}

/// `signKey` with an explicit platform salt (the concept version uses
/// [`SIGN_KEY_SALT_LITE`]).
pub fn sign_key_with_salt(hash: &str, mid: &str, userid: u64, appid: u32, salt: &str) -> String {
    md5_hex(format!("{hash}{salt}{appid}{mid}{userid}"))
}

/// `signCloudKey`: `md5("musicclound" + hash + pid + salt)`.
pub fn sign_cloud_key(hash: &str, pid: &str) -> String {
    md5_hex(format!("musicclound{hash}{pid}{CLOUD_KEY_SALT}"))
}

/// `signParamsKey`: `md5(appid + salt + clientver + data)`.
pub fn sign_params_key(data: &str, appid: u32, clientver: u32) -> String {
    sign_params_key_with_salt(data, appid, clientver, ANDROID_SALT)
}

/// [`sign_params_key`] with an explicit platform salt (the lite client uses
/// [`ANDROID_SALT_LITE`]).
pub fn sign_params_key_with_salt(data: &str, appid: u32, clientver: u32, salt: &str) -> String {
    md5_hex(format!("{appid}{salt}{clientver}{data}"))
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

fn rsa_encrypt2_hex(key: &PublicKey, msg: &str) -> Result<String, SignError> {
    let mut rng = SysRng;
    let cipher = key
        .encrypt(&mut rng, Pkcs1v15Encrypt, msg.as_bytes())
        .map_err(|e| SignError::Crypto(e.to_string()))?;
    Ok(hex(&cipher))
}

/// `rsaEncrypt2`: PKCS#1 v1.5 encryption of `msg`, returned as **hex**.
///
/// The shipped client returns hex (`forge.util.bytesToHex`), not base64; with
/// the 1024-bit key that is always 128 bytes / 256 hex characters.
pub fn rsa_encrypt2(msg: &str) -> Result<String, SignError> {
    rsa_encrypt2_hex(public_key()?, msg)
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

/// `rsaEncrypt2` with the lite (概念版) public key, upper-case hex.
///
/// Upstream's `rsaEncrypt2` selects `publicLiteRasKey` when the platform is
/// lite; cloud list / upload the `p` parameter must use the same key as the
/// lite identity that signs the rest of the request.
pub fn rsa_encrypt2_lite_upper(msg: &str) -> Result<String, SignError> {
    Ok(rsa_encrypt2_hex(lite_public_key()?, msg)?.to_uppercase())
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
// ---------------------------------------------------------------------------
// Lite ("概念版") login crypto
// ---------------------------------------------------------------------------

/// Login app id of the lite client, used by the QR and SMS endpoints.
pub const LITE_APPID: u32 = 3116;
/// Client version of the lite client.
pub const LITE_CLIENTVER: u32 = 11440;
/// `User-Agent` the lite client sends with the login requests.
pub const LITE_LOGIN_UA: &str = "Android16-1070-11440-130-0-LOGIN-wifi";
/// `gitversion` field the lite client sends with the login bodies.
pub const LITE_GITVERSION: &str = "5f0b7c4";
/// AES key of the lite `t1` device-info block.
pub const LITE_T1_KEY: &str = "5e4ef500e9597fe004bd09a46d8add98";
/// AES IV of the lite `t1` device-info block.
pub const LITE_T1_IV: &str = "04bd09a46d8add98";
/// AES key of the lite `t2` device-info block.
pub const LITE_T2_KEY: &str = "fd14b35e3f81af3817a20ae7adae7020";
/// AES IV of the lite `t2` device-info block.
pub const LITE_T2_IV: &str = "17a20ae7adae7020";
/// AES key of the `p3` token block (refresh requests).
pub const LITE_P3_KEY: &str = "c24f74ca2820225badc01946dba4fdf7";
/// AES IV of the `p3` token block (refresh requests).
pub const LITE_P3_IV: &str = "adc01946dba4fdf7";
/// Fixed `t3` value: base64 of `0,0,0,0,0,0,0,0`.
pub const LITE_T3: &str = "MCwwLDAsMCwwLDAsMCwwLDA=";
/// `mid` block of the lite `t2` payload (`guid|mid-block|mac|dev|ms`).
pub const LITE_T2_MID_BLOCK: &str = "0f607264fc6318a92b9e13c65db7cd3c";

/// RSA public key of the lite client (`publicLiteRasKey` in `util/crypto.js`).
pub const LITE_RSA_PUBLIC_KEY_PEM: &str = concat!(
    "-----BEGIN PUBLIC KEY-----\n",
    "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDECi0Np2UR87scwrvTr72L6oO0\n",
    "1rBbbBPriSDFPxr3Z5syug0O24QyQO8bg27+0+4kBzTBTBOZ/WWU0WryL1JSXRTX\n",
    "LgFVxtzIY41Pe7lPOgsfTCn5kZcvKhYKJesKnnJDNr5/abvTGf+rHG3YRwsCHcQ0\n",
    "8/q6ifSioBszvb3QiwIDAQAB\n",
    "-----END PUBLIC KEY-----\n",
);

fn bad_key_len(len: usize) -> SignError {
    SignError::Crypto(format!("AES key must be 16, 24 or 32 bytes, got {len}"))
}

fn unhex(text: &str) -> Result<Vec<u8>, SignError> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return Err(SignError::Crypto(
            "hex input has an odd number of digits".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks(2) {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| SignError::Crypto("hex input is not valid hex".to_string()))?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| SignError::Crypto("hex input is not valid hex".to_string()))?;
        out.push((high * 16 + low) as u8);
    }
    Ok(out)
}

/// AES block cipher selected by the key length, like CryptoJS does it.
enum AesKey {
    /// 128-bit key.
    Bits128(Aes128),
    /// 192-bit key.
    Bits192(Aes192),
    /// 256-bit key (every lite login salt is 32 ASCII characters).
    Bits256(Aes256),
}

impl AesKey {
    fn new(key: &[u8]) -> Result<Self, SignError> {
        let cipher = match key.len() {
            16 => Self::Bits128(Aes128::new_from_slice(key).map_err(|_| bad_key_len(16))?),
            24 => Self::Bits192(Aes192::new_from_slice(key).map_err(|_| bad_key_len(24))?),
            32 => Self::Bits256(Aes256::new_from_slice(key).map_err(|_| bad_key_len(32))?),
            other => return Err(bad_key_len(other)),
        };
        Ok(cipher)
    }

    fn encrypt_block(&self, block: &mut [u8; 16]) {
        let mut arr = Array::from(*block);
        match self {
            Self::Bits128(cipher) => cipher.encrypt_block(&mut arr),
            Self::Bits192(cipher) => cipher.encrypt_block(&mut arr),
            Self::Bits256(cipher) => cipher.encrypt_block(&mut arr),
        }
        block.copy_from_slice(&arr);
    }

    fn decrypt_block(&self, block: &mut [u8; 16]) {
        let mut arr = Array::from(*block);
        match self {
            Self::Bits128(cipher) => cipher.decrypt_block(&mut arr),
            Self::Bits192(cipher) => cipher.decrypt_block(&mut arr),
            Self::Bits256(cipher) => cipher.decrypt_block(&mut arr),
        }
        block.copy_from_slice(&arr);
    }
}

fn aes_cbc_encrypt_bytes(plain: &[u8], key: &str, iv: &str) -> Result<Vec<u8>, SignError> {
    let cipher = AesKey::new(key.as_bytes())?;
    let mut prev = arr16(iv.as_bytes())?;
    let mut buf = plain.to_vec();
    let pad = 16 - buf.len() % 16;
    buf.extend(std::iter::repeat_n(pad as u8, pad));
    for chunk in buf.chunks_mut(16) {
        for (byte, prev_byte) in chunk.iter_mut().zip(prev.iter()) {
            *byte ^= *prev_byte;
        }
        let mut block = arr16(chunk)?;
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
    Ok(buf)
}

fn aes_cbc_decrypt_bytes(cipher_text: &[u8], key: &str, iv: &str) -> Result<Vec<u8>, SignError> {
    let cipher = AesKey::new(key.as_bytes())?;
    if cipher_text.is_empty() || !cipher_text.len().is_multiple_of(16) {
        return Err(SignError::Crypto(
            "ciphertext is not block aligned".to_string(),
        ));
    }
    let mut prev = arr16(iv.as_bytes())?;
    let mut buf = cipher_text.to_vec();
    for chunk in buf.chunks_mut(16) {
        let mut chain = [0u8; 16];
        chain.copy_from_slice(chunk);
        let mut block = chain;
        cipher.decrypt_block(&mut block);
        for (byte, prev_byte) in block.iter_mut().zip(prev.iter()) {
            *byte ^= *prev_byte;
        }
        chunk.copy_from_slice(&block);
        prev = chain;
    }
    let pad = *buf
        .last()
        .ok_or_else(|| SignError::Crypto("empty plaintext".to_string()))? as usize;
    if pad == 0 || pad > 16 || pad > buf.len() {
        return Err(SignError::Crypto("invalid PKCS7 padding".to_string()));
    }
    buf.truncate(buf.len() - pad);
    Ok(buf)
}

/// AES-CBC/PKCS7 encryption with an explicit UTF-8 key and IV, as lowercase hex.
///
/// This is cryptoAesEncrypt(data, { key, iv }): the key and IV strings are used
/// verbatim as bytes, so a 16/24/32 character key selects AES-128/192/256.
pub fn aes_cbc_encrypt_hex(plain: &str, key: &str, iv: &str) -> Result<String, SignError> {
    Ok(hex(&aes_cbc_encrypt_bytes(plain.as_bytes(), key, iv)?))
}

/// Inverse of aes_cbc_encrypt_hex.
pub fn aes_cbc_decrypt_hex(cipher_hex: &str, key: &str, iv: &str) -> Result<String, SignError> {
    let bytes = aes_cbc_decrypt_bytes(&unhex(cipher_hex)?, key, iv)?;
    String::from_utf8(bytes).map_err(|e| SignError::Crypto(e.to_string()))
}

/// cryptoAesEncrypt without an explicit key: random 16-character ASCII key,
/// then key = md5(key) (32 hex characters) and iv = key[16..].
///
/// Returns (cipher_hex, aes_key); the server needs aes_key to answer.
pub fn aes_hex_with_random_key(plain: &str) -> Result<(String, String), SignError> {
    use rand::Rng as _;
    const CHARSET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::rng();
    let aes_key: String = (0..16)
        .map(|_| CHARSET[rng.random_range(0..CHARSET.len())] as char)
        .collect();
    let cipher = aes_hex_encrypt_with_key(plain, &aes_key)?;
    Ok((cipher, aes_key))
}

/// aes_hex_with_random_key with a known 16-character key.
pub fn aes_hex_encrypt_with_key(plain: &str, aes_key: &str) -> Result<String, SignError> {
    let digest = md5_hex(aes_key);
    let (key, iv) = split_md5_key(&digest);
    aes_cbc_encrypt_hex(plain, key, iv)
}

/// cryptoAesDecrypt(data, key) with a 16-character aes_key.
pub fn aes_hex_decrypt(cipher_hex: &str, aes_key: &str) -> Result<String, SignError> {
    let digest = md5_hex(aes_key);
    let (key, iv) = split_md5_key(&digest);
    aes_cbc_decrypt_hex(cipher_hex, key, iv)
}

/// md5(key) used as a 32-character AES-256 key with its last 16 characters as IV.
fn split_md5_key(digest: &str) -> (&str, &str) {
    (&digest[..32], &digest[16..32])
}

fn lite_public_key() -> Result<&'static PublicKey, SignError> {
    static KEY: std::sync::OnceLock<Result<PublicKey, String>> = std::sync::OnceLock::new();
    match KEY.get_or_init(|| {
        PublicKey::from_public_key_pem(LITE_RSA_PUBLIC_KEY_PEM).map_err(|e| e.to_string())
    }) {
        Ok(key) => Ok(key),
        Err(err) => Err(SignError::Crypto(err.clone())),
    }
}

/// cryptoRSAEncrypt: textbook RSA over a zero-padded block, as lowercase hex.
///
/// The shipped client does not use PKCS#1 v1.5 here: the UTF-8 bytes are
/// left-padded with zeros to the modulus length and raised to the public
/// exponent, which makes the ciphertext deterministic.
fn raw_rsa_hex(key: &PublicKey, data: &str) -> Result<String, SignError> {
    use rsa::BoxedUint;
    use rsa::traits::PublicKeyParts;

    let size = key.size();
    let bytes = data.as_bytes();
    if bytes.len() > size {
        return Err(SignError::Crypto(format!(
            "payload of {} bytes exceeds the {size}-byte RSA modulus",
            bytes.len()
        )));
    }
    // The reference client copies the payload into a modulus-sized buffer, so
    // the zero bytes trail it (Java's `Arrays.copyOf` idiom), not lead it.
    let mut padded = vec![0u8; size];
    padded[..bytes.len()].copy_from_slice(bytes);

    let precision = key.n_bits_precision();
    let base = BoxedUint::from_be_slice(&padded, precision)
        .map_err(|e| SignError::Crypto(format!("bad RSA block: {e}")))?;
    let modulus = key.n();

    let mut acc: Option<BoxedUint> = None;
    for byte in key.e_bytes().iter() {
        for shift in (0..8).rev() {
            let bit = (byte >> shift) & 1 == 1;
            acc = match acc {
                None => bit.then(|| base.clone()),
                Some(prev) => {
                    let squared = prev.square_mod(modulus);
                    Some(if bit {
                        squared.mul_mod(&base, modulus)
                    } else {
                        squared
                    })
                }
            };
        }
    }
    let value = acc.ok_or_else(|| SignError::Crypto("RSA exponent is zero".to_string()))?;
    let out = value.to_be_bytes_trimmed_vartime();
    let mut text = String::with_capacity(size * 2);
    for _ in out.len()..size {
        text.push_str("00");
    }
    text.push_str(&hex(&out));
    Ok(text)
}

/// raw_rsa_hex with an explicit key, lowercase (fixtures and unit tests).
pub fn rsa_raw_encrypt_with_key_lower(key_pem: &str, data: &str) -> Result<String, SignError> {
    let key =
        PublicKey::from_public_key_pem(key_pem).map_err(|e| SignError::Crypto(e.to_string()))?;
    raw_rsa_hex(&key, data)
}

/// raw_rsa_hex with an explicit key, upper-case hex.
pub fn rsa_raw_encrypt_with_key_upper(key_pem: &str, data: &str) -> Result<String, SignError> {
    Ok(rsa_raw_encrypt_with_key_lower(key_pem, data)?.to_uppercase())
}

/// Raw RSA with the lite public key, upper-case hex (every lite pk field).
pub fn rsa_raw_encrypt_upper(data: &str) -> Result<String, SignError> {
    Ok(raw_rsa_hex(lite_public_key()?, data)?.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MID: &str = "308741372901437977228425563242293240765";

    #[test]
    fn sha1_matches_standard_vectors() {
        assert_eq!(sha1_hex(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            sha1_hex(&"a".repeat(1_000_000)),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );
    }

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

#[cfg(test)]
mod lite_tests {
    use super::*;

    const AES_FIXTURES: &str = include_str!("../../../fixtures/kugou/aes_lite.json");
    const RSA_FIXTURES: &str = include_str!("../../../fixtures/kugou/rsa_lite.json");

    fn fixture(name: &str) -> (String, String, String, String) {
        let doc: serde_json::Value = serde_json::from_str(AES_FIXTURES).expect("aes fixture json");
        let item = &doc[name];
        (
            item["key"].as_str().expect("key").to_string(),
            item["iv"].as_str().expect("iv").to_string(),
            item["plain"].as_str().expect("plain").to_string(),
            item["cipher"].as_str().expect("cipher").to_string(),
        )
    }

    #[test]
    fn lite_aes_matches_reference_ciphertexts() {
        for name in ["t1", "t2", "p3"] {
            let (key, iv, plain, cipher) = fixture(name);
            assert_eq!(key.len(), 32, "{name} key is AES-256 material");
            assert_eq!(
                aes_cbc_encrypt_hex(&plain, &key, &iv).expect("encrypt"),
                cipher,
                "{name} ciphertext"
            );
            assert_eq!(
                aes_cbc_decrypt_hex(&cipher, &key, &iv).expect("decrypt"),
                plain,
                "{name} plaintext"
            );
        }
    }

    #[test]
    fn lite_session_key_is_derived_from_md5() {
        let doc: serde_json::Value = serde_json::from_str(AES_FIXTURES).expect("aes fixture json");
        let item = &doc["session"];
        let aes_key = item["aes_key"].as_str().expect("aes_key");
        let plain = item["plain"].as_str().expect("plain");
        let cipher = item["cipher"].as_str().expect("cipher");

        assert_eq!(aes_hex_encrypt_with_key(plain, aes_key).unwrap(), cipher);
        assert_eq!(aes_hex_decrypt(cipher, aes_key).unwrap(), plain);

        let digest = md5_hex(aes_key);
        assert_eq!(
            aes_cbc_encrypt_hex(plain, &digest[..32], &digest[16..32]).unwrap(),
            cipher
        );
    }

    #[test]
    fn random_session_key_round_trips() {
        let (cipher, key) = aes_hex_with_random_key(r#"{"mobile":"13800138000"}"#).unwrap();
        assert_eq!(key.len(), 16);
        assert!(
            key.chars()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
        );
        assert!(cipher.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(cipher.len() % 32, 0);
        assert_eq!(
            aes_hex_decrypt(&cipher, &key).unwrap(),
            r#"{"mobile":"13800138000"}"#
        );
    }

    #[test]
    fn lite_aes_rejects_misaligned_ciphertext() {
        let (key, iv, _, _) = fixture("t1");
        let err = aes_cbc_decrypt_hex("0011223344", &key, &iv).unwrap_err();
        assert!(err.to_string().contains("not block aligned"));
        let err = aes_cbc_decrypt_hex("abc", &key, &iv).unwrap_err();
        assert!(err.to_string().contains("odd number of digits"));
    }

    #[test]
    fn lite_aes_rejects_unknown_key_length() {
        let err = aes_cbc_encrypt_hex("x", "0123456789abcdefghij", LITE_T1_IV).unwrap_err();
        assert!(err.to_string().contains("16, 24 or 32"));
    }

    #[test]
    fn raw_rsa_matches_reference_vectors() {
        let doc: serde_json::Value = serde_json::from_str(RSA_FIXTURES).expect("rsa fixture json");
        assert_eq!(doc["key_bits"].as_u64(), Some(1024));
        let vectors = doc["vectors"].as_array().expect("vectors");
        assert_eq!(vectors.len(), 3);
        for vector in vectors {
            let plain = vector["plain"].as_str().expect("plain");
            let lower = vector["cipher_lower"].as_str().expect("cipher_lower");
            let upper = vector["cipher_upper"].as_str().expect("cipher_upper");
            assert_eq!(lower.len(), 256);
            assert_eq!(
                rsa_raw_encrypt_with_key_lower(LITE_RSA_PUBLIC_KEY_PEM, plain).unwrap(),
                lower,
                "raw RSA of {plain}"
            );
            assert_eq!(
                rsa_raw_encrypt_with_key_upper(LITE_RSA_PUBLIC_KEY_PEM, plain).unwrap(),
                upper
            );
        }
    }

    #[test]
    fn raw_rsa_upper_is_deterministic_256_hex() {
        let plain = r#"{"clienttime_ms":1700000000000,"key":"MOREMUSICtestkey"}"#;
        let first = rsa_raw_encrypt_upper(plain).expect("raw rsa");
        let second = rsa_raw_encrypt_upper(plain).expect("raw rsa");
        assert_eq!(first, second);
        assert_eq!(first.len(), 256);
        assert!(
            first
                .chars()
                .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c)),
            "expected upper-case hex, got {first}"
        );
    }

    #[test]
    fn raw_rsa_differs_from_pkcs1_v15() {
        let plain = r#"{"clienttime_ms":1700000000000,"key":"MOREMUSICtestkey"}"#;
        let raw = rsa_raw_encrypt_upper(plain).expect("raw rsa");
        let pkcs1 = rsa_encrypt2_upper(plain).expect("pkcs1 rsa");
        assert_ne!(raw, pkcs1);
        assert_eq!(raw.len(), pkcs1.len());
    }

    #[test]
    fn raw_rsa_rejects_oversized_payload() {
        let huge = "a".repeat(129);
        let err = rsa_raw_encrypt_upper(&huge).unwrap_err();
        assert!(err.to_string().contains("exceeds the 128-byte RSA modulus"));
    }
}
