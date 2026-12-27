//! Access read-only data on targets where mapped Flash only permits
//! aligned 32-bit loads, such as the LX106 instruction memory window.
use core::ptr;

/// An immutable word-aligned byte stream, suitable for Flash-XIP data.
/// The final word may contain padding after byte_len.
pub struct FlashAsset {
    pub words: &'static [u32],
    pub byte_len: usize,
}

impl FlashAsset {
    pub fn is_valid(&self) -> bool {
        self.byte_len <= self.words.len().saturating_mul(4)
    }

    /// Copy up to out.len() bytes from the requested offset. Only aligned
    /// 32-bit reads touch the underlying Flash storage.
    pub fn read_chunk(&self, offset: usize, out: &mut [u8]) -> usize {
        if !self.is_valid() || offset >= self.byte_len || out.is_empty() {
            return 0;
        }
        let to_copy = (self.byte_len - offset).min(out.len());
        let mut pos = 0;
        while pos < to_copy {
            let abs = offset + pos;
            let lane = abs % 4;
            // The slice and index enforce the alignment and bounds.
            let word = unsafe { ptr::read_volatile(&self.words[abs / 4]) };
            let bytes = word.to_le_bytes();
            let take = (4 - lane).min(to_copy - pos);
            out[pos..pos + take].copy_from_slice(&bytes[lane..lane + take]);
            pos += take;
        }
        to_copy
    }
}

/// Pack an immutable byte sequence into little-endian Flash words at
/// compile time. Store the resulting array in the board's XIP section.
pub const fn pack_words<const N: usize>(bytes: &[u8]) -> [u32; N] {
    assert!(N == bytes.len().div_ceil(4));
    let mut words = [0; N];
    let mut i = 0;
    while i < bytes.len() {
        words[i / 4] |= (bytes[i] as u32) << ((i % 4) * 8);
        i += 1;
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_from_every_byte_lane_without_exposing_padding() {
        const SOURCE: &[u8] = b"abcde\0fgh";
        static WORDS: [u32; 3] = pack_words(SOURCE);
        assert_eq!(WORDS, [0x64636261, 0x67660065, 0x68]);
        let asset = FlashAsset {
            words: &WORDS,
            byte_len: SOURCE.len(),
        };
        for offset in 0..=SOURCE.len() + 1 {
            for size in 0..=12 {
                let mut out = [0xff; 12];
                let got = asset.read_chunk(offset, &mut out[..size]);
                let expected = SOURCE.get(offset..).unwrap_or_default();
                assert_eq!(got, size.min(expected.len()));
                assert_eq!(&out[..got], &expected[..got]);
                assert!(out[got..].iter().all(|&b| b == 0xff));
            }
        }
        let invalid = FlashAsset {
            words: &WORDS,
            byte_len: 13,
        };
        assert!(!invalid.is_valid());
        assert_eq!(invalid.read_chunk(0, &mut [0]), 0);
    }
}
