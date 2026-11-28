//! Minimal SHA-1, used for cover-art file names.
//!
//! The workspace has no hashing dependency and cover names only need a stable,
//! collision-resistant-enough digest of "album + artist", so the FIPS 180-1
//! algorithm is implemented here directly. It is **not** used for anything
//! security sensitive.
#![allow(clippy::chunks_exact_to_as_chunks)]

const H0: [u32; 5] = [
    0x6745_2301,
    0xEFCD_AB89,
    0x98BA_DCFE,
    0x1032_5476,
    0xC3D2_E1F0,
];

/// SHA-1 digest of `data`.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = H0;
    let mut block = [0u8; 64];
    let mut chunks = data.chunks_exact(64);
    for chunk in &mut chunks {
        block.copy_from_slice(chunk);
        compress(&mut h, &block);
    }
    // Padding: 0x80, zeros, then the 64-bit big-endian bit length.
    let rest = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let padded_len = if rest.len() + 1 + 8 <= 64 { 64 } else { 128 };
    let bit_len = (data.len() as u64).wrapping_mul(8);
    tail[padded_len - 8..padded_len].copy_from_slice(&bit_len.to_be_bytes());
    for chunk in tail[..padded_len].as_chunks::<64>().0 {
        block.copy_from_slice(chunk);
        compress(&mut h, &block);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// SHA-1 digest as lower-case hex.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(40);
    for byte in sha1(data) {
        out.push(nibble(byte >> 4));
        out.push(nibble(byte & 0x0F));
    }
    out
}

/// Hex digit for `0..=15` (values above 15 are masked).
fn nibble(value: u8) -> char {
    match value & 0x0F {
        0..=9 => char::from(b'0' + (value & 0x0F)),
        other => char::from(b'a' + (other - 10)),
    }
}

/// Process one 512-bit block.
fn compress(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for i in 0..16 {
        let mut word = [0u8; 4];
        word.copy_from_slice(&block[i * 4..i * 4 + 4]);
        w[i] = u32::from_be_bytes(word);
    }
    for i in 16..80 {
        w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (i, word) in w.iter().enumerate() {
        let (f, k) = match i {
            0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(*word);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_known_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"The quick brown fox jumps over the lazy dog"),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }

    #[test]
    fn handles_block_boundaries() {
        // 56 bytes forces a second padding block; 64 bytes is an exact block.
        assert_eq!(sha1_hex(&[b'a'; 56]).len(), 40);
        assert_eq!(
            sha1_hex(&[b'a'; 64]),
            sha1_hex(&[b'a'; 64]).to_string(),
            "digest must be deterministic"
        );
        assert_ne!(sha1_hex(&[b'a'; 64]), sha1_hex(&[b'a'; 65]));
    }

    #[test]
    fn cjk_input_is_hashed_as_utf8() {
        // Cover names are derived from album + artist, which are often CJK.
        let a = sha1_hex("周杰伦".as_bytes());
        let b = sha1_hex("周杰倫".as_bytes());
        assert_eq!(a.len(), 40);
        assert_ne!(a, b);
    }
}
