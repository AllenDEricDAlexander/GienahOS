//! Identify which slot's payload was actually copied to the common execution
//! addresses. This survives reset but is invalidated at each loader entry.
use core::ptr;
use gienah_bootloader::crc32;

use crate::storage::JOURNAL_BASE;
use crate::{Slot, JOURNAL_PAGE_BYTES};

const BASE: usize = JOURNAL_BASE as usize + JOURNAL_PAGE_BYTES * 2;
const BYTES: usize = 32;
const MAGIC: [u8; 4] = *b"GXHB";

#[derive(Debug, Clone, Copy)]
pub(crate) struct Handoff {
    pub slot: Slot,
    pub sequence: u32,
    pub image_crc: u32,
    pub image_length: u32,
    pub entry: u32,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

pub(crate) fn invalidate() {
    unsafe {
        ptr::write_volatile(BASE as *mut u32, 0);
        core::arch::asm!("memw", options(nostack));
    }
}

impl Handoff {
    pub(crate) fn publish(self) {
        let mut bytes = [0u8; BYTES];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4..8].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[8] = self.slot as u8;
        bytes[9] = 1;
        bytes[12..16].copy_from_slice(&self.image_crc.to_le_bytes());
        bytes[16..20].copy_from_slice(&self.image_length.to_le_bytes());
        bytes[20..24].copy_from_slice(&self.entry.to_le_bytes());
        let checksum = crc32(&bytes[..28]);
        bytes[28..32].copy_from_slice(&checksum.to_le_bytes());
        invalidate();
        unsafe {
            for index in 4..BYTES {
                ptr::write_volatile((BASE + index) as *mut u8, bytes[index]);
            }
            core::arch::asm!("memw", options(nostack));
            ptr::write_volatile(BASE as *mut u32, u32::from_le_bytes(MAGIC));
            core::arch::asm!("memw", options(nostack));
        }
    }

    pub(crate) fn read() -> Option<Self> {
        let mut bytes = [0u8; BYTES];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { ptr::read_volatile((BASE + index) as *const u8) };
        }
        if bytes[..4] != MAGIC
            || bytes[9] != 1
            || bytes[10..12] != [0, 0]
            || word(&bytes, 24) != 0
            || word(&bytes, 28) != crc32(&bytes[..28])
        {
            return None;
        }
        let slot = match bytes[8] {
            0 => Slot::A,
            1 => Slot::B,
            _ => return None,
        };
        Some(Self {
            slot,
            sequence: word(&bytes, 4),
            image_crc: word(&bytes, 12),
            image_length: word(&bytes, 16),
            entry: word(&bytes, 20),
        })
    }
}
