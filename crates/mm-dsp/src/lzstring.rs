//! LZString port used by MEQ share codes.
//!
//! This is a direct port of the plugin's shared/lzstring.js (pieroxy/lz-string,
//! MIT) on UTF-16 code units, with the same URI-safe alphabet, bit packing and
//! padding. compress_to_base64 output is byte-identical to the JavaScript
//! implementation for the captured vectors below.

use std::collections::{HashMap, HashSet};

/// URI-safe LZString alphabet (65 characters; index 64 is never emitted
/// because a code unit is packed into six bits).
const ALPHABET: &[u8; 65] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+-$";

fn alphabet_value(c: char) -> u32 {
    match c {
        'A'..='Z' => c as u32 - 'A' as u32,
        'a'..='z' => 26 + c as u32 - 'a' as u32,
        '0'..='9' => 52 + c as u32 - '0' as u32,
        '+' => 62,
        '-' => 63,
        '$' => 64,
        _ => 0,
    }
}

struct BitWriter {
    out: Vec<u8>,
    val: u32,
    pos: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            val: 0,
            pos: 0,
        }
    }

    fn write_bit(&mut self, bit: u32) {
        self.val = (self.val << 1) | (bit & 1);
        if self.pos == 5 {
            self.out.push(ALPHABET[(self.val & 63) as usize]);
            self.pos = 0;
            self.val = 0;
        } else {
            self.pos += 1;
        }
    }

    fn write_bits(&mut self, mut value: u32, count: u32) {
        for _ in 0..count {
            self.write_bit(value & 1);
            value >>= 1;
        }
    }

    fn flush(mut self) -> String {
        loop {
            self.val <<= 1;
            if self.pos == 5 {
                self.out.push(ALPHABET[(self.val & 63) as usize]);
                break;
            }
            self.pos += 1;
        }
        String::from_utf8(self.out).unwrap_or_default()
    }
}

fn emit_literal(out: &mut BitWriter, w: &[u16], num_bits: u32) {
    let first = w.first().copied().unwrap_or(0);
    if first < 256 {
        out.write_bits(0, num_bits);
        out.write_bits(first as u32, 8);
    } else {
        // The marker is a single 1 bit followed by num_bits - 1 zeros (the
        // JavaScript sets value = 1 then clears it after the first write).
        out.write_bit(1);
        for _ in 1..num_bits {
            out.write_bit(0);
        }
        out.write_bits(first as u32, 16);
    }
}

fn compress_units(input: &[u16]) -> String {
    let mut dict: HashMap<Vec<u16>, u32> = HashMap::new();
    let mut create: HashSet<Vec<u16>> = HashSet::new();
    let mut w: Vec<u16> = Vec::new();
    let mut enlarge: i32 = 2;
    let mut dict_size: u32 = 3;
    let mut num_bits: u32 = 2;
    let mut out = BitWriter::new();

    for &c in input {
        let cvec = vec![c];
        if !dict.contains_key(&cvec) {
            dict.insert(cvec.clone(), dict_size);
            dict_size += 1;
            create.insert(cvec.clone());
        }
        let mut wc = w.clone();
        wc.push(c);
        if dict.contains_key(&wc) {
            w = wc;
            continue;
        }
        if create.contains(&w) {
            emit_literal(&mut out, &w, num_bits);
            enlarge -= 1;
            if enlarge == 0 {
                enlarge = 1i32 << num_bits;
                num_bits += 1;
            }
            create.remove(&w);
        } else {
            let value = dict.get(&w).copied().unwrap_or(0);
            out.write_bits(value, num_bits);
        }
        enlarge -= 1;
        if enlarge == 0 {
            enlarge = 1i32 << num_bits;
            num_bits += 1;
        }
        dict.insert(wc, dict_size);
        dict_size += 1;
        w = cvec;
    }

    if !w.is_empty() {
        if create.contains(&w) {
            emit_literal(&mut out, &w, num_bits);
            enlarge -= 1;
            if enlarge == 0 {
                enlarge = 1i32 << num_bits;
                num_bits += 1;
            }
            create.remove(&w);
        } else {
            let value = dict.get(&w).copied().unwrap_or(0);
            out.write_bits(value, num_bits);
        }
        enlarge -= 1;
        if enlarge == 0 {
            num_bits += 1;
        }
    }

    out.write_bits(2, num_bits);
    out.flush()
}

/// Compress a UTF-8 string into the URI-safe LZString base64 form.
pub fn compress_to_base64(input: &str) -> String {
    let units: Vec<u16> = input.encode_utf16().collect();
    let res = compress_units(&units);
    match res.len() % 4 {
        1 => res + "===",
        2 => res + "==",
        3 => res + "=",
        _ => res,
    }
}

struct BitReader<'a> {
    vals: &'a [u32],
    index: usize,
    val: u32,
    position: u32,
}

impl<'a> BitReader<'a> {
    fn new(vals: &'a [u32]) -> Self {
        let val = vals.first().copied().unwrap_or(0);
        Self {
            vals,
            index: 1,
            val,
            position: 32,
        }
    }

    fn read_bits(&mut self, count: u32) -> u32 {
        let mut bits = 0u32;
        let mut power = 1u32;
        for _ in 0..count {
            let resb = self.val & self.position;
            self.position >>= 1;
            if self.position == 0 {
                self.position = 32;
                self.val = self.vals.get(self.index).copied().unwrap_or(0);
                self.index += 1;
            }
            if resb > 0 {
                bits |= power;
            }
            power <<= 1;
        }
        bits
    }
}

fn decompress_units(length: usize, vals: &[u32]) -> Option<Vec<u16>> {
    let mut dict: Vec<Vec<u16>> = vec![Vec::new(), Vec::new(), Vec::new()];
    let mut enlarge: i64 = 4;
    let mut dict_size: u32 = 4;
    let mut num_bits: u32 = 3;
    let mut reader = BitReader::new(vals);

    let first = reader.read_bits(2);
    let c0: u16 = match first {
        0 => reader.read_bits(8) as u16,
        1 => reader.read_bits(16) as u16,
        2 => return Some(Vec::new()),
        _ => return None,
    };
    dict.push(vec![c0]);
    let mut w: Vec<u16> = vec![c0];
    let mut result: Vec<u16> = vec![c0];

    loop {
        if reader.index > length {
            return None;
        }
        let mut c = reader.read_bits(num_bits);
        match c {
            0 => {
                let ch = reader.read_bits(8) as u16;
                dict.push(vec![ch]);
                dict_size += 1;
                c = dict_size - 1;
                enlarge -= 1;
            }
            1 => {
                let ch = reader.read_bits(16) as u16;
                dict.push(vec![ch]);
                dict_size += 1;
                c = dict_size - 1;
                enlarge -= 1;
            }
            2 => return Some(result),
            _ => {}
        }
        if enlarge == 0 {
            enlarge = 1i64 << num_bits;
            num_bits += 1;
        }
        let entry: Vec<u16> = if let Some(e) = dict.get(c as usize).filter(|e| !e.is_empty()) {
            e.clone()
        } else if c == dict_size {
            let mut e = w.clone();
            e.push(w[0]);
            e
        } else {
            return None;
        };
        result.extend_from_slice(&entry);
        let mut next = w.clone();
        next.push(entry[0]);
        dict.push(next);
        dict_size += 1;
        enlarge -= 1;
        w = entry;
        if enlarge == 0 {
            enlarge = 1i64 << num_bits;
            num_bits += 1;
        }
    }
}

/// Decompress a URI-safe LZString string. Returns None for empty or corrupt
/// input (the JavaScript implementation returns null or the empty string).
pub fn decompress_from_base64(input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    let vals: Vec<u32> = input.chars().map(alphabet_value).collect();
    let units = decompress_units(vals.len(), &vals)?;
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Captured from the plugin's own shared/lzstring.js with node 26.12.1.
    const VEC_1_IN: &str = r#"{"v":"2.0","gains":[-6,-5.5,-5,-4.5,-4,-3.5,-3,-2.5,-2,-1.5,-1,-0.5,0,0.5,1,1.5,2,2.5,3,3.5,4,4.5,5,5.5,6,6,5,4,3,2,1]}"#;
    const VEC_1_OUT: &str = "N4IgbiBcIEwHQAYQBoQHMCGBLAdgZygG0BaANmWIFY5KLbiAWGihigZmeLYvnpgoCMnARQTMEyMbRFDa-Xsm4darJrXXNy5FYuT8BAXQC+QA";
    const VEC_2_IN: &str = r#"{"v":"2.0","preset":"低音增强","gains":[1,2,3,4,5,6,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]}"#;
    const VEC_2_OUT: &str = "N4IgbiBcIEwHQAYQBoQAcBOBTAzlgLlCIHLygz+mB5GoFz6KIA5gIYCWAdjlANoCMyMyAzMgAsyAKzIAbMgRSZ0ubIXylilcoQBdAL5A";

    #[test]
    fn compress_matches_captured_javascript_vectors() {
        assert_eq!(compress_to_base64(VEC_1_IN), VEC_1_OUT);
        assert_eq!(compress_to_base64(VEC_2_IN), VEC_2_OUT);
    }

    #[test]
    fn decompress_matches_captured_javascript_vectors() {
        assert_eq!(decompress_from_base64(VEC_1_OUT).as_deref(), Some(VEC_1_IN));
        assert_eq!(decompress_from_base64(VEC_2_OUT).as_deref(), Some(VEC_2_IN));
    }

    #[test]
    fn empty_input_compresses_to_the_plugin_padding() {
        assert_eq!(compress_to_base64(""), "Q===");
        assert_eq!(decompress_from_base64("Q===").as_deref(), Some(""));
        assert!(decompress_from_base64("").is_none());
    }

    #[test]
    fn round_trips_varied_payloads() {
        let cases = [
            "{}",
            "{\"v\":\"2.0\"}",
            "汉语测试：低音增强、环绕、混响",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "{\"a\":[1,2,3,4,5,6,7,8,9,10],\"b\":{\"c\":true}}",
        ];
        for case in cases {
            let code = compress_to_base64(case);
            assert_eq!(
                decompress_from_base64(&code).as_deref(),
                Some(case),
                "case {case}"
            );
        }
    }

    #[test]
    fn alphabet_indices_match_the_javascript_table() {
        assert_eq!(alphabet_value('A'), 0);
        assert_eq!(alphabet_value('Z'), 25);
        assert_eq!(alphabet_value('a'), 26);
        assert_eq!(alphabet_value('0'), 52);
        assert_eq!(alphabet_value('9'), 61);
        assert_eq!(alphabet_value('+'), 62);
        assert_eq!(alphabet_value('-'), 63);
        assert_eq!(ALPHABET.len(), 65);
    }
}
