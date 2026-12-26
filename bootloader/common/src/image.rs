//! Fixed-position image trailer. The vector table and application retain their native layout.

pub const IMAGE_HEADER_BYTES: usize = 32;
const MAGIC: [u8; 4] = *b"GNBI";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageHeader {
    pub linked_address: u32,
    pub image_length: u32,
    pub image_crc: u32,
    pub version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    Header,
    Address,
    Size,
    Checksum,
}

/// Incremental IEEE CRC-32. This detects corruption without authenticating images.
pub struct Crc32(u32);

impl Crc32 {
    pub const fn new() -> Self {
        Self(!0u32)
    }

    // On the ZE, boot verification reads a full application at the 8 MHz
    // reset clock. Spend 1 KiB of Flash there to avoid eight rounds per byte.
    #[cfg(feature = "crc32-table")]
    pub fn update(&mut self, bytes: &[u8]) {
        const TABLE: [u32; 256] = {
            let mut table = [0; 256];
            let mut i = 0;
            while i < 256 {
                let mut value = i as u32;
                let mut bit = 0;
                while bit < 8 {
                    value = (value >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(value & 1));
                    bit += 1;
                }
                table[i] = value;
                i += 1;
            }
            table
        };
        for &byte in bytes {
            self.0 = TABLE[usize::from(self.0 as u8 ^ byte)] ^ (self.0 >> 8);
        }
    }

    #[cfg(not(feature = "crc32-table"))]
    pub fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u32::from(byte);
            for _ in 0..8 {
                let low_bit_mask = 0u32.wrapping_sub(self.0 & 1);
                self.0 = (self.0 >> 1) ^ (0xEDB8_8320 & low_bit_mask);
            }
        }
    }

    pub const fn finish(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

impl ImageHeader {
    pub fn new(linked_address: u32, image: &[u8], version: u32) -> Result<Self, ImageError> {
        let image_length = u32::try_from(image.len()).map_err(|_| ImageError::Size)?;
        if image_length < 8 {
            return Err(ImageError::Size);
        }

        Ok(Self {
            linked_address,
            image_length,
            image_crc: crc32(image),
            version,
        })
    }

    pub fn encode(self) -> [u8; IMAGE_HEADER_BYTES] {
        let mut bytes = [0u8; IMAGE_HEADER_BYTES];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.linked_address.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.image_length.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.image_crc.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.version.to_le_bytes());
        let checksum = crc32(&bytes[..28]);
        bytes[28..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8; IMAGE_HEADER_BYTES]) -> Result<Self, ImageError> {
        if bytes[..4] != MAGIC
            || word(bytes, 4) != FORMAT_VERSION
            || word(bytes, 24) != 0
            || word(bytes, 28) != crc32(&bytes[..28])
        {
            return Err(ImageError::Header);
        }

        Ok(Self {
            linked_address: word(bytes, 8),
            image_length: word(bytes, 12),
            image_crc: word(bytes, 16),
            version: word(bytes, 20),
        })
    }

    /// Check length before using it to address flash.
    pub fn validate_layout(
        self,
        linked_address: u32,
        slot_capacity: usize,
    ) -> Result<usize, ImageError> {
        if self.linked_address != linked_address {
            return Err(ImageError::Address);
        }
        let image_length = self.image_length as usize;
        if image_length < 8 || image_length > slot_capacity {
            return Err(ImageError::Size);
        }
        Ok(image_length)
    }

    pub fn verify(self, image: &[u8]) -> Result<(), ImageError> {
        if image.len() != self.image_length as usize {
            return Err(ImageError::Size);
        }
        if crc32(image) != self.image_crc {
            return Err(ImageError::Checksum);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip_and_integrity() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let image = b"test firmware sample";
        let header = ImageHeader::new(0x4000, image, 8).unwrap();
        assert_eq!(ImageHeader::decode(&header.encode()), Ok(header));
        assert_eq!(header.validate_layout(0x4000, 64), Ok(image.len()));
        assert_eq!(header.verify(image), Ok(()));
        assert_eq!(
            header.verify(&image[..image.len() - 1]),
            Err(ImageError::Size)
        );
        assert_eq!(
            header.validate_layout(0x20000, 64),
            Err(ImageError::Address)
        );
        assert_eq!(header.validate_layout(0x4000, 12), Err(ImageError::Size));
        let mut broken = header.encode();
        broken[18] ^= 1;
        assert_eq!(ImageHeader::decode(&broken), Err(ImageError::Header));
        assert_eq!(
            header.verify(b"mist firmware sample"),
            Err(ImageError::Checksum)
        );
    }
}
