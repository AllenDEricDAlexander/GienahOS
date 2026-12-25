//! Validation of the GienahOS bare-metal ESP8266 update container.
//!
//! The SDK eboot loader copies a complete image from the staging address to
//! flash address zero. This format preserves the bootloader sector and protects
//! the payload from accidental corruption with a CRC-32 trailer. It does not
//! supply cryptographic authentication or rollback after eboot begins copying.

use crate::image::Crc32;

pub const STAGING_OFFSET: u32 = 0x0010_0000;
pub const STAGING_CAPACITY: u32 = 960 * 1024;
const BOOT_SECTOR_SIZE: u32 = 0x1000;
const FOOTER_BYTES: u32 = 16;
const FOOTER_MAGIC: [u8; 4] = *b"GNBE";
const SDK_FOOTER_MAGIC: [u8; 4] = *b"GNSE";
const FOOTER_VERSION: u32 = 1;
const IROM_MAPPING_BASE: u32 = 0x4020_0000;
const IROM_LINK_ADDRESS: u32 = 0x4021_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EspImageError<E> {
    Read(E),
    Size,
    Footer,
    Bootloader,
    BootloaderMismatch,
    AppHeader,
    Segment,
    Checksum,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// IEEE CRC-32 of a checked address range using bounded stack allocation.
pub fn crc32_read<E>(
    mut read: impl FnMut(u32, &mut [u8]) -> Result<(), E>,
    address: u32,
    length: u32,
) -> Result<u32, EspImageError<E>> {
    let end = address.checked_add(length).ok_or(EspImageError::Size)?;
    let mut address = address;
    let mut buffer = [0u8; 128];
    let mut crc = Crc32::new();
    while address < end {
        let count = (end - address).min(buffer.len() as u32) as usize;
        read(address, &mut buffer[..count]).map_err(EspImageError::Read)?;
        crc.update(&buffer[..count]);
        address += count as u32;
    }
    Ok(crc.finish())
}

fn eboot_header_valid(header: &[u8; 8]) -> bool {
    header[0] == 0xE9
        && (1..=16).contains(&header[1])
        && (0x4010_F000..0x4011_0000).contains(&word(header, 4))
}

/// Check the staging image without changing flash or the RTC command.
/// The callback reads absolute physical flash addresses.
pub fn validate_baremetal_eboot_update<E>(
    mut read: impl FnMut(u32, &mut [u8]) -> Result<(), E>,
    staging_offset: u32,
    image_size: u32,
) -> Result<(), EspImageError<E>> {
    validate_update(&mut read, staging_offset, image_size, false)
}

/// Validate the Arduino SDK/lwIP image format with its distinct platform footer.
/// An optional extension after the image body leaves the Arduino CRC-covered body intact.
pub fn validate_sdk_eboot_update<E>(
    mut read: impl FnMut(u32, &mut [u8]) -> Result<(), E>,
    staging_offset: u32,
    image_size: u32,
) -> Result<(), EspImageError<E>> {
    validate_update(&mut read, staging_offset, image_size, true)
}

fn validate_update<E>(
    read: &mut impl FnMut(u32, &mut [u8]) -> Result<(), E>,
    staging_offset: u32,
    image_size: u32,
    sdk: bool,
) -> Result<(), EspImageError<E>> {
    if staging_offset != STAGING_OFFSET
        || !(BOOT_SECTOR_SIZE + 16 + FOOTER_BYTES..=STAGING_CAPACITY).contains(&image_size)
        || image_size & 15 != 0
    {
        return Err(EspImageError::Size);
    }

    let body_size = image_size - FOOTER_BYTES;
    let mut footer = [0u8; FOOTER_BYTES as usize];
    read(staging_offset + body_size, &mut footer).map_err(EspImageError::Read)?;
    let magic = if sdk { SDK_FOOTER_MAGIC } else { FOOTER_MAGIC };
    if footer[..4] != magic || word(&footer, 4) != FOOTER_VERSION || word(&footer, 8) != body_size {
        return Err(EspImageError::Footer);
    }

    let mut header = [0u8; 8];
    read(0, &mut header).map_err(EspImageError::Read)?;
    if !eboot_header_valid(&header) {
        return Err(EspImageError::Bootloader);
    }
    read(staging_offset, &mut header).map_err(EspImageError::Read)?;
    if !eboot_header_valid(&header) {
        return Err(EspImageError::Bootloader);
    }

    // Arduino eboot skips rewriting address zero when the complete bootloader
    // sector is unchanged. Require this before scheduling a copy.
    let mut installed = [0u8; 128];
    let mut staged = [0u8; 128];
    for offset in (0..BOOT_SECTOR_SIZE).step_by(installed.len()) {
        read(offset, &mut installed).map_err(EspImageError::Read)?;
        read(staging_offset + offset, &mut staged).map_err(EspImageError::Read)?;
        if installed != staged {
            return Err(EspImageError::BootloaderMismatch);
        }
    }

    read(staging_offset + BOOT_SECTOR_SIZE, &mut header).map_err(EspImageError::Read)?;
    let entry = word(&header, 4);
    let valid_count = if sdk {
        header[1] == 5
    } else {
        (2..=3).contains(&header[1])
    };
    if header[0] != 0xE9 || !valid_count || !(0x4010_0000..0x4010_8000).contains(&entry) {
        return Err(EspImageError::AppHeader);
    }

    let mut pos = BOOT_SECTOR_SIZE + 8;
    let mut has_text = false;
    let mut has_data = false;
    let mut has_irom = false;
    let mut iram_end = 0x4010_0000;
    let mut dram_end = 0x3FFE_8000;
    for index in 0..header[1] {
        if pos.checked_add(8).filter(|&end| end <= body_size).is_none() {
            return Err(EspImageError::Segment);
        }
        let mut segment = [0u8; 8];
        read(staging_offset + pos, &mut segment).map_err(EspImageError::Read)?;
        let address = word(&segment, 0);
        let size = word(&segment, 4);
        pos += 8;
        let memory_end = address.checked_add(size).ok_or(EspImageError::Segment)?;
        let segment_end = pos.checked_add(size).ok_or(EspImageError::Segment)?;
        if address & 3 != 0 || segment_end > body_size {
            return Err(EspImageError::Segment);
        }

        if sdk {
            // The Arduino packer emits .irom0.text, .text, .text1, .data,
            // and .rodata in that order. RAM section lengths may be unaligned.
            match index {
                0 if address == IROM_MAPPING_BASE + pos
                    && size >= 8
                    && memory_end <= 0x4030_0000 =>
                {
                    has_irom = true;
                }
                1 | 2 if address >= iram_end && memory_end <= 0x4010_8000 => {
                    has_text |= (address..memory_end).contains(&entry);
                    iram_end = memory_end;
                }
                3 | 4 if address >= dram_end && memory_end <= 0x3FFF_C000 => {
                    dram_end = memory_end;
                }
                _ => return Err(EspImageError::Segment),
            }
            pos = segment_end;
            continue;
        }

        if size == 0 || size & 3 != 0 {
            return Err(EspImageError::Segment);
        }

        // The bare-metal packer emits IRAM, optional DRAM, then the XIP segment.
        // Refuse records which would let eboot copy into an unintended address.
        if !has_text
            && !has_data
            && !has_irom
            && address == 0x4010_0000
            && memory_end <= 0x4010_8000
            && (address..memory_end).contains(&entry)
        {
            has_text = true;
        } else if has_text
            && !has_data
            && !has_irom
            && address == 0x3FFE_8000
            && memory_end <= 0x3FFF_C000
        {
            has_data = true;
        } else if has_text
            && !has_irom
            && address == IROM_MAPPING_BASE + pos
            && address <= IROM_LINK_ADDRESS
            && memory_end > IROM_LINK_ADDRESS
            && memory_end <= 0x4030_0000
        {
            has_irom = true;
        } else {
            return Err(EspImageError::Segment);
        }
        pos = segment_end;
    }

    // The image ends with the E9 padding and checksum followed by our footer.
    if !has_text || !has_irom || (pos + 16) & !15 != body_size {
        return Err(EspImageError::Segment);
    }
    if crc32_read(read, staging_offset, body_size)? != word(&footer, 12) {
        return Err(EspImageError::Checksum);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::crc32;
    use std::vec;
    use std::vec::Vec;

    fn fixture() -> Vec<u8> {
        let mut body = vec![0xFF; BOOT_SECTOR_SIZE as usize];
        body[0] = 0xE9;
        body[1] = 2;
        body[4..8].copy_from_slice(&0x4010_F480u32.to_le_bytes());
        let app = [0xE9u8, 2, 2, 0x40, 0x20, 0, 0x10, 0x40];
        body.extend_from_slice(&app);
        body.extend_from_slice(&0x4010_0000u32.to_le_bytes());
        body.extend_from_slice(&64u32.to_le_bytes());
        body.extend_from_slice(&[0xAA; 64]);
        let xip_pos = body.len() as u32 + 8;
        body.extend_from_slice(&(IROM_MAPPING_BASE + xip_pos).to_le_bytes());
        let xip_size = 0x10000 - xip_pos + 16;
        body.extend_from_slice(&xip_size.to_le_bytes());
        body.resize(body.len() + xip_size as usize, 0xFF);
        body.resize((body.len() + 16) & !15, 0);
        let n = body.len() as u32;
        let crc = crc32(&body);
        body.extend_from_slice(&FOOTER_MAGIC);
        body.extend_from_slice(&FOOTER_VERSION.to_le_bytes());
        body.extend_from_slice(&n.to_le_bytes());
        body.extend_from_slice(&crc.to_le_bytes());
        body
    }

    fn validate(installed: &[u8], candidate: &[u8], sdk: bool) -> Result<(), EspImageError<()>> {
        validate_update(
            &mut |offset, buf| {
                let source = if offset >= STAGING_OFFSET {
                    candidate.get((offset - STAGING_OFFSET) as usize..)
                } else {
                    installed.get(offset as usize..)
                }
                .ok_or(())?;
                buf.copy_from_slice(source.get(..buf.len()).ok_or(())?);
                Ok(())
            },
            STAGING_OFFSET,
            candidate.len() as u32,
            sdk,
        )
    }

    #[test]
    fn container_validation_rejects_wrong_bootloader_and_corruption() {
        let good = fixture();
        assert_eq!(validate(&good, &good, false), Ok(()));
        let mut staged = good.clone();
        staged[400] ^= 1;
        assert_eq!(
            validate(&good, &staged, false),
            Err(EspImageError::BootloaderMismatch)
        );

        staged = good.clone();
        staged[0x10004] ^= 1;
        assert_eq!(
            validate(&good, &staged, false),
            Err(EspImageError::Checksum)
        );

        staged = good.clone();
        staged[0x1008..0x100C].copy_from_slice(&0x6000_0000u32.to_le_bytes());
        assert_eq!(validate(&good, &staged, false), Err(EspImageError::Segment));

        staged = good.clone();
        let footer_offset = staged.len() - FOOTER_BYTES as usize;
        staged[footer_offset] ^= 1;
        assert_eq!(validate(&good, &staged, false), Err(EspImageError::Footer));

        let mut direct = good.clone();
        direct[4..8].copy_from_slice(&0x4010_0200u32.to_le_bytes());
        assert_eq!(
            validate(&direct, &good, false),
            Err(EspImageError::Bootloader)
        );
        assert_eq!(
            validate(&good, &good[..256], false),
            Err(EspImageError::Size)
        );
    }

    #[test]
    fn sdk_and_baremetal_containers_are_incompatible() {
        let mut sdk = vec![0xAA; BOOT_SECTOR_SIZE as usize];
        sdk[..8].copy_from_slice(&[0xE9, 2, 2, 0x40, 0x80, 0xF4, 0x10, 0x40]);
        // Same five segments as the Arduino SDK packer. Its text records are
        // not guaranteed to have lengths aligned to a word.
        sdk.extend_from_slice(&[0xE9, 5, 2, 0x40, 0x04, 0, 0x10, 0x40]);
        for (address, size) in [
            (0x4020_1010u32, 128u32),
            (0x4010_0000, 9),
            (0x4010_000C, 11),
            (0x3FFE_8000, 8),
            (0x3FFE_8010, 16),
        ] {
            sdk.extend_from_slice(&address.to_le_bytes());
            sdk.extend_from_slice(&size.to_le_bytes());
            sdk.resize(sdk.len() + size as usize, 0x55);
        }
        sdk.resize((sdk.len() + 16) & !15, 0);
        let size = sdk.len() as u32;
        let crc = crc32(&sdk);
        sdk.extend_from_slice(&SDK_FOOTER_MAGIC);
        sdk.extend_from_slice(&FOOTER_VERSION.to_le_bytes());
        sdk.extend_from_slice(&size.to_le_bytes());
        sdk.extend_from_slice(&crc.to_le_bytes());
        assert_eq!(validate(&sdk, &sdk, true), Ok(()));
        assert_eq!(validate(&sdk, &sdk, false), Err(EspImageError::Footer));
        let baremetal = fixture();
        assert_eq!(
            validate(&baremetal, &baremetal, true),
            Err(EspImageError::Footer)
        );
        assert_eq!(
            validate(&baremetal, &sdk, true),
            Err(EspImageError::BootloaderMismatch)
        );
    }

    #[test]
    fn crc_reader_propagates_errors_and_checks_range() {
        let data = b"123456789";
        assert_eq!(
            crc32_read(
                |offset, buf| {
                    buf.copy_from_slice(&data[offset as usize..offset as usize + buf.len()]);
                    Ok::<(), ()>(())
                },
                0,
                9
            ),
            Ok(0xCBF4_3926),
        );
        assert_eq!(
            crc32_read(|_, _| Err(()), 0, 9),
            Err(EspImageError::Read(())),
        );
        assert_eq!(
            crc32_read(|_, _| Ok::<(), ()>(()), u32::MAX, 2),
            Err(EspImageError::Size),
        );
    }
}
