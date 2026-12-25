//! Zero-Allocation JSON Field Extractors, Escapers & Fixed-Capacity String Buffers (`no_std`).

use core::fmt::{self, Write};

/// Fixed-capacity stack/static UTF-8 string writer (`no_std` replacement for dynamic `String`).
#[derive(Clone, Copy)]
pub struct FixedStr<const N: usize> {
    pub buf: [u8; N],
    pub len: usize,
}

impl<const N: usize> FixedStr<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn set_str(&mut self, s: &str) {
        let b = s.as_bytes();
        let n = b.len().min(N);
        self.buf[..n].copy_from_slice(&b[..n]);
        self.len = n;
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Write for FixedStr<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

/// Write `s` with JSON string escaping (`"` -> `\"`, `\` -> `\\`, control bytes stripped).
pub fn write_json_escaped(out: &mut dyn Write, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => {
                let _ = out.write_str("\\\"");
            }
            '\\' => {
                let _ = out.write_str("\\\\");
            }
            c if (c as u32) >= 0x20 => {
                let _ = out.write_char(c);
            }
            _ => {}
        }
    }
}

fn find_json_value_after_key<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let kb = key.as_bytes();
    let mut i = 0usize;
    while i + kb.len() + 2 <= bytes.len() {
        if bytes[i] == b'"'
            && &bytes[i + 1..i + 1 + kb.len()] == kb
            && bytes[i + 1 + kb.len()] == b'"'
        {
            let after_key = &json[i + 2 + kb.len()..];
            let colon = after_key.find(':')?;
            return Some(after_key[colon + 1..].trim_start());
        }
        i += 1;
    }
    None
}

/// Extract a string value `"key": "value"` into `out`, unescaping `\"` and `\\`.
pub fn extract_json_str<'a>(json: &str, key: &str, out: &'a mut [u8]) -> Option<&'a str> {
    let val = find_json_value_after_key(json, key)?;
    let rest = val.strip_prefix('"')?;
    let rb = rest.as_bytes();
    let mut pos = 0usize;
    let mut w = 0usize;
    while pos < rb.len() {
        if rb[pos] == b'"' {
            return core::str::from_utf8(&out[..w]).ok();
        }
        if rb[pos] == b'\\' && pos + 1 < rb.len() {
            pos += 1;
        }
        if w < out.len() {
            out[w] = rb[pos];
            w += 1;
        }
        pos += 1;
    }
    None
}

/// Extract an integer value `"key": 1234` (with fallback).
pub fn extract_json_i64(json: &str, key: &str, fallback: i64) -> i64 {
    let Some(val) = find_json_value_after_key(json, key) else {
        return fallback;
    };
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || c == '-'))
        .unwrap_or(val.len());
    if end == 0 {
        return fallback;
    }
    val[..end].parse::<i64>().unwrap_or(fallback)
}

/// Extract a boolean value `"key": true | false` (with fallback).
pub fn extract_json_bool(json: &str, key: &str, fallback: bool) -> bool {
    let Some(val) = find_json_value_after_key(json, key) else {
        return fallback;
    };
    if val.starts_with("true") {
        true
    } else if val.starts_with("false") {
        false
    } else {
        fallback
    }
}
