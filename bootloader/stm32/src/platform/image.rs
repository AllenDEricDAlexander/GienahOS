use crate::{SLOT_A, SLOT_B, SLOT_TRAILER_BYTES};
use core::ptr;
use gienah_bootloader::{BootError, ImageHeader, Slot};

const RAM_START: u32 = 0x2000_0000;

#[cfg(feature = "qemu")]
const RAM_END: u32 = 0x2000_F800;
#[cfg(not(feature = "qemu"))]
const RAM_END: u32 = 0x2000_5000;

pub(super) fn slot_layout(slot: Slot) -> Option<(u32, usize)> {
    match slot {
        Slot::A => Some(SLOT_A),
        Slot::B => SLOT_B,
    }
}

pub(super) fn image_header(slot: Slot) -> Result<ImageHeader, BootError> {
    let (base, size) = slot_layout(slot).ok_or(BootError::InvalidImage)?;
    let mut trailer = [0u8; SLOT_TRAILER_BYTES];
    let address = base as usize + size - SLOT_TRAILER_BYTES;
    for (index, byte) in trailer.iter_mut().enumerate() {
        *byte = unsafe { ptr::read_volatile((address + index) as *const u8) };
    }
    let header = ImageHeader::decode(&trailer).map_err(|_| BootError::InvalidImage)?;
    let length = header
        .validate_layout(base, size - SLOT_TRAILER_BYTES)
        .map_err(|_| BootError::InvalidImage)?;
    let image = unsafe { core::slice::from_raw_parts(base as *const u8, length) };
    header.verify(image).map_err(|_| BootError::InvalidImage)?;

    let stack = u32::from_le_bytes([image[0], image[1], image[2], image[3]]);
    let reset = u32::from_le_bytes([image[4], image[5], image[6], image[7]]);
    if stack <= RAM_START
        || stack > RAM_END
        || stack & 7 != 0
        || reset & 1 == 0
        || !(base + 8..base + length as u32).contains(&(reset & !1))
    {
        return Err(BootError::InvalidImage);
    }
    Ok(header)
}
