//! Aligned gzip Web Console assets generated from the editable HTML sources.
//!
//! On Xtensa the generated word arrays are placed in Flash XIP. Chunked
//! volatile reads keep HTML off the heap and support CPUs requiring word
//! alignment when reading flash.

pub use gienah_service::http_server::FlashAsset;

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_assets_are_aligned_and_chunk_reads_respect_exact_length() {
        for asset in [
            &UI_HEAD_GZ,
            &UI_LOGIN_BODY_GZ,
            &UI_PASSWORD_BODY_GZ,
            &UI_DASHBOARD_BODY_GZ,
        ] {
            assert_eq!(asset.words.as_ptr() as usize % 4, 0);
            assert_eq!(asset.words.len(), asset.byte_len.div_ceil(4));
            let mut header = [0; 3];
            assert_eq!(asset.read_chunk(0, &mut header), 3);
            assert_eq!(header, [0x1f, 0x8b, 8]);

            // Compare deliberately unaligned requests against the underlying
            // aligned words, including the last partial word and EOF.
            let mut offset = 0;
            let mut chunk = [0; 7];
            while offset < asset.byte_len {
                let n = asset.read_chunk(offset, &mut chunk);
                assert_ne!(n, 0);
                for (i, &actual) in chunk[..n].iter().enumerate() {
                    let pos = offset + i;
                    let expected = asset.words[pos / 4].to_le_bytes()[pos % 4];
                    assert_eq!(actual, expected);
                }
                offset += n;
            }
            assert_eq!(offset, asset.byte_len);
            assert_eq!(asset.read_chunk(offset, &mut chunk), 0);
        }
    }
}
