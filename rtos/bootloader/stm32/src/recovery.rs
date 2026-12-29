//! Page-ordered serial recovery for the physical single-slot ZE layout.
//! Accept an integrity-checked header and bounded, CRC-protected page frames.
//! The image trailer is invalidated before writing any application data and
//! published only after the complete programmed image has been verified.

use crate::{JOURNAL_PAGE_BYTES, RAM_END, SLOT_A, SLOT_TRAILER_BYTES};
use gienah_bootloader::{image::Crc32, ImageHeader};

const PAGE_BYTES: usize = JOURNAL_PAGE_BYTES;
const TRAILER: usize = SLOT_A.1 - SLOT_TRAILER_BYTES;
const TRAILER_PAGE: usize = TRAILER / PAGE_BYTES * PAGE_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Transport,
    Header,
    Frame,
    Image,
    Storage,
}

pub(crate) trait Transport {
    fn read(&mut self, bytes: &mut [u8]) -> Result<(), Error>;
    fn ack(&mut self);
}

/// Offsets are relative to slot A. Storage never accepts an absolute address
/// from the wire. The journal is updated via a separate typed operation.
pub(crate) trait Flash {
    fn erase(&mut self, page_offset: usize) -> Result<(), Error>;
    fn program(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Error>;
    fn read(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), Error>;
    fn publish(&mut self, image_crc: u32) -> Result<(), Error>;
}

fn vectors_valid(length: usize, bytes: &[u8]) -> bool {
    let stack = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let reset = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    stack > 0x2000_0000
        && stack <= RAM_END
        && stack & 7 == 0
        && reset & 1 == 1
        && (SLOT_A.0 + 8..SLOT_A.0 + length as u32).contains(&(reset & !1))
}

/// After the initial header, each frame contains its little-endian page
/// index, the exact next payload bytes (at most one page), and CRC32 over
/// the index and payload bytes. ACKs pace the sender during Flash operations.
pub(crate) fn install(io: &mut impl Transport, flash: &mut impl Flash) -> Result<(), Error> {
    let mut raw = [0; SLOT_TRAILER_BYTES];
    io.read(&mut raw)?;
    let header = ImageHeader::decode(&raw).map_err(|_| Error::Header)?;
    let length = header
        .validate_layout(SLOT_A.0, TRAILER)
        .map_err(|_| Error::Header)?;
    io.ack();

    let mut page = [0u8; PAGE_BYTES];
    for (index, offset) in (0..length).step_by(PAGE_BYTES).enumerate() {
        let count = (length - offset).min(PAGE_BYTES);
        let mut wire_index = [0; 4];
        let mut wire_crc = [0; 4];
        io.read(&mut wire_index)?;
        io.read(&mut page[..count])?;
        io.read(&mut wire_crc)?;
        let mut crc = Crc32::new();
        crc.update(&wire_index);
        crc.update(&page[..count]);
        if u32::from_le_bytes(wire_index) != index as u32
            || u32::from_le_bytes(wire_crc) != crc.finish()
        {
            return Err(Error::Frame);
        }
        if index == 0 {
            if !vectors_valid(length, &page[..count]) {
                return Err(Error::Image);
            }
            flash.erase(TRAILER_PAGE)?;
        }
        if offset != TRAILER_PAGE {
            flash.erase(offset)?;
        }
        // The STM32F1 programs halfwords. A trailing odd byte is padded with
        // the erased value, outside the declared (and checked) image length.
        let programmed = (count + 1) & !1;
        if programmed != count {
            page[count] = 0xFF;
        }
        flash.program(offset, &page[..programmed])?;
        io.ack();
    }

    // Read from storage, validating bytes actually persisted by the controller.
    let mut checksum = Crc32::new();
    for offset in (0..length).step_by(PAGE_BYTES) {
        let count = (length - offset).min(PAGE_BYTES);
        flash.read(offset, &mut page[..count])?;
        checksum.update(&page[..count]);
    }
    if checksum.finish() != header.image_crc {
        return Err(Error::Image);
    }
    // Write the commit magic last. Torn writes fail the trailer checksum and
    // cannot advertise the unfinished image as bootable.
    flash.program(TRAILER + 4, &raw[4..])?;
    flash.program(TRAILER, &raw[..4])?;
    flash.read(TRAILER, &mut page[..SLOT_TRAILER_BYTES])?;
    if page[..SLOT_TRAILER_BYTES] != raw {
        return Err(Error::Storage);
    }
    flash.publish(header.image_crc)?;
    io.ack();
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use gienah_bootloader::{crc32, BootState};
    use std::{vec, vec::Vec};

    struct Input {
        wire: Vec<u8>,
        pos: usize,
        acks: usize,
    }

    impl Transport for Input {
        fn read(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
            let end = self.pos + bytes.len();
            let source = self.wire.get(self.pos..end).ok_or(Error::Transport)?;
            bytes.copy_from_slice(source);
            self.pos = end;
            Ok(())
        }

        fn ack(&mut self) {
            self.acks += 1;
        }
    }

    #[derive(Clone)]
    struct Storage {
        bytes: Vec<u8>,
        active: u32,
        writes: usize,
        fail_at: Option<usize>,
    }

    impl Storage {
        fn mutation(&mut self) -> Result<(), Error> {
            if self.fail_at == Some(self.writes) {
                return Err(Error::Storage);
            }
            self.writes += 1;
            Ok(())
        }

        fn bootable(&self) -> Option<u32> {
            let header = ImageHeader::decode(self.bytes[TRAILER..].try_into().ok()?).ok()?;
            let size = header.validate_layout(SLOT_A.0, TRAILER).ok()?;
            header.verify(&self.bytes[..size]).ok()?;
            BootState::factory(crate::Slot::A, self.active)
                .prepare_boot([Some(header.image_crc), None])
                .ok()?;
            Some(header.image_crc)
        }
    }

    impl Flash for Storage {
        fn erase(&mut self, offset: usize) -> Result<(), Error> {
            assert_eq!(offset % PAGE_BYTES, 0);
            self.mutation()?;
            self.bytes[offset..offset + PAGE_BYTES].fill(0xFF);
            Ok(())
        }

        fn program(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Error> {
            assert_eq!(offset % 2, 0);
            assert_eq!(bytes.len() % 2, 0);
            self.mutation()?;
            for (old, new) in self.bytes[offset..offset + bytes.len()]
                .iter_mut()
                .zip(bytes)
            {
                assert_eq!(*old, 0xFF);
                *old = *new;
            }
            Ok(())
        }

        fn read(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), Error> {
            bytes.copy_from_slice(&self.bytes[offset..offset + bytes.len()]);
            Ok(())
        }

        fn publish(&mut self, image_crc: u32) -> Result<(), Error> {
            self.mutation()?;
            self.active = image_crc;
            Ok(())
        }
    }

    fn image(size: usize, fill: u8) -> Vec<u8> {
        let mut result = vec![fill; size];
        result[..4].copy_from_slice(&RAM_END.to_le_bytes());
        result[4..8].copy_from_slice(&(SLOT_A.0 + 9).to_le_bytes());
        result
    }

    fn wire(payload: &[u8]) -> Input {
        let mut bytes = ImageHeader::new(SLOT_A.0, payload, 1)
            .unwrap()
            .encode()
            .to_vec();
        for (index, block) in payload.chunks(PAGE_BYTES).enumerate() {
            let start = bytes.len();
            bytes.extend_from_slice(&(index as u32).to_le_bytes());
            bytes.extend_from_slice(block);
            bytes.extend_from_slice(&crc32(&bytes[start..]).to_le_bytes());
        }
        Input {
            wire: bytes,
            pos: 0,
            acks: 0,
        }
    }

    fn old_storage() -> Storage {
        let old = image(100, 0xAA);
        let mut storage = Storage {
            bytes: vec![0xff; SLOT_A.1],
            active: crc32(&old),
            writes: 0,
            fail_at: None,
        };
        storage.bytes[..old.len()].copy_from_slice(&old);
        storage.bytes[TRAILER..]
            .copy_from_slice(&ImageHeader::new(SLOT_A.0, &old, 1).unwrap().encode());
        storage
    }

    #[test]
    fn serial_install_odd_length_and_exact_capacity() {
        for length in [PAGE_BYTES + 11, TRAILER] {
            let payload = image(length, 0x12);
            let mut input = wire(&payload);
            let mut storage = old_storage();
            install(&mut input, &mut storage).unwrap();
            assert_eq!(&storage.bytes[..length], payload);
            assert_eq!(storage.bootable(), Some(crc32(&payload)));
            assert_eq!(input.acks, length.div_ceil(PAGE_BYTES) + 2);
        }
    }

    #[test]
    fn invalid_header_or_first_frame_does_not_touch_flash() {
        let payload = image(PAGE_BYTES + 11, 0x12);
        for offset in [10, SLOT_TRAILER_BYTES + 10] {
            let mut input = wire(&payload);
            input.wire[offset] ^= 1;
            let mut storage = old_storage();
            let previous = storage.active;
            assert!(install(&mut input, &mut storage).is_err());
            assert_eq!(storage.writes, 0);
            assert_eq!(storage.bootable(), Some(previous));
        }
    }

    #[test]
    fn interrupted_update_never_boots_a_partial_image_and_can_retry() {
        let new = image(PAGE_BYTES + 11, 0x12);
        let mut successful = old_storage();
        install(&mut wire(&new), &mut successful).unwrap();
        for fail_at in 0..successful.writes {
            let mut storage = old_storage();
            let previous = storage.active;
            storage.fail_at = Some(fail_at);
            assert_eq!(install(&mut wire(&new), &mut storage), Err(Error::Storage));
            assert_eq!(
                storage.bootable(),
                if fail_at == 0 { Some(previous) } else { None }
            );
            storage.fail_at = None;
            install(&mut wire(&new), &mut storage).unwrap();
            assert_eq!(storage.bootable(), Some(crc32(&new)));
        }
    }

    #[test]
    fn wrong_vectors_and_later_truncated_frame_are_rejected() {
        let mut wrong = image(PAGE_BYTES + 11, 0x12);
        wrong[..4].fill(0);
        let mut storage = old_storage();
        assert_eq!(install(&mut wire(&wrong), &mut storage), Err(Error::Image));
        assert_eq!(storage.writes, 0);

        let new = image(PAGE_BYTES + 11, 0x12);
        let mut input = wire(&new);
        input.wire.pop();
        assert_eq!(install(&mut input, &mut storage), Err(Error::Transport));
        assert_eq!(storage.bootable(), None);
        install(&mut wire(&new), &mut storage).unwrap();
        assert_eq!(storage.bootable(), Some(crc32(&new)));
    }

    #[test]
    fn valid_frame_crc_cannot_bypass_whole_image_crc() {
        let new = image(PAGE_BYTES + 11, 0x12);
        let mut input = wire(&new);
        let last_frame = SLOT_TRAILER_BYTES + 4 + PAGE_BYTES + 4;
        input.wire[last_frame + 5] ^= 1;
        let crc_offset = input.wire.len() - 4;
        let checksum = crc32(&input.wire[last_frame..crc_offset]);
        input.wire[crc_offset..].copy_from_slice(&checksum.to_le_bytes());
        let mut storage = old_storage();
        assert_eq!(install(&mut input, &mut storage), Err(Error::Image));
        assert_eq!(storage.bootable(), None);
    }
}
