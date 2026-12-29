//! Fixed-address Xtensa application segment container. The outer ImageHeader
//! protects this segment table and its bytes with one CRC-32.

use crate::BootError;

const SEGMENT_HEADER_BYTES: usize = 64;
const FORMAT_MAGIC: [u8; 4] = *b"GXLX";
const FORMAT_VERSION: u32 = 1;
const SEGMENTS: [(u32, u32); 3] = [
    (0x4010_0000, 32 * 1024),  // IRAM
    (0x3FFE_8000, 80 * 1024),  // initialized DRAM
    (0x4021_0000, 960 * 1024), // IROM
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct Segment<'a> {
    pub address: u32,
    pub bytes: &'a [u8],
}

#[derive(Debug)]
pub(crate) struct Image<'a> {
    pub entry: u32,
    pub segments: [Segment<'a>; 3],
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Image<'_>, BootError> {
    if bytes.len() < SEGMENT_HEADER_BYTES
        || bytes[..4] != FORMAT_MAGIC
        || word(bytes, 4) != FORMAT_VERSION
        || word(bytes, 12) != SEGMENTS.len() as u32
        || bytes[52..64].iter().any(|&b| b != 0)
    {
        return Err(BootError::InvalidImage);
    }
    let entry = word(bytes, 8);
    let mut segments = [Segment {
        address: 0,
        bytes: &[],
    }; 3];
    let mut cursor = SEGMENT_HEADER_BYTES;
    for (index, (address, maximum)) in SEGMENTS.into_iter().enumerate() {
        let offset = 16 + index * 12;
        let linked_address = word(bytes, offset);
        let data_start = word(bytes, offset + 4) as usize;
        let length = word(bytes, offset + 8) as usize;
        let end = data_start
            .checked_add(length)
            .ok_or(BootError::InvalidImage)?;
        if linked_address != address
            || data_start != cursor
            || length == 0
            || length > maximum as usize
            || length & 3 != 0
            || end > bytes.len()
        {
            return Err(BootError::InvalidImage);
        }
        segments[index] = Segment {
            address,
            bytes: &bytes[data_start..end],
        };
        cursor = end;
    }
    let text_end = segments[0].address + segments[0].bytes.len() as u32;
    if cursor != bytes.len() || !(segments[0].address..text_end).contains(&entry) {
        return Err(BootError::InvalidImage);
    }
    Ok(Image { entry, segments })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> [u8; 88] {
        let mut data = [0u8; 88];
        data[..4].copy_from_slice(&FORMAT_MAGIC);
        data[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        data[8..12].copy_from_slice(&0x4010_0004u32.to_le_bytes());
        data[12..16].copy_from_slice(&3u32.to_le_bytes());
        for (i, (address, _)) in SEGMENTS.into_iter().enumerate() {
            let at = 16 + 12 * i;
            data[at..at + 4].copy_from_slice(&address.to_le_bytes());
            data[at + 4..at + 8].copy_from_slice(&(64 + i as u32 * 8).to_le_bytes());
            data[at + 8..at + 12].copy_from_slice(&8u32.to_le_bytes());
        }
        data
    }

    #[test]
    fn rejects_invalid_destination_overlap_and_truncation() {
        let bytes = fixture();
        let image = parse(&bytes).unwrap();
        assert_eq!(image.entry, 0x4010_0004);
        assert_eq!(image.segments[2].address, 0x4021_0000);
        assert_eq!(image.segments[2].bytes.len(), 8);

        let mut wrong_address = bytes;
        wrong_address[16..20].copy_from_slice(&0x5000_0000u32.to_le_bytes());
        assert!(matches!(
            parse(&wrong_address),
            Err(BootError::InvalidImage)
        ));

        let mut overlap = bytes;
        overlap[32..36].copy_from_slice(&64u32.to_le_bytes());
        assert!(matches!(parse(&overlap), Err(BootError::InvalidImage)));

        assert!(matches!(parse(&bytes[..87]), Err(BootError::InvalidImage)));
        let mut wrong_entry = bytes;
        wrong_entry[8..12].copy_from_slice(&0x5000_0000u32.to_le_bytes());
        assert!(matches!(parse(&wrong_entry), Err(BootError::InvalidImage)));
    }
}
