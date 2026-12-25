//! Boot selection, checked copying, application confirmation, and reset.
use core::{ptr, slice};
use gienah_bootloader::{
    BootDecision, BootError, BootState, ImageHeader, Journal, JournalError, Record, Slot,
    IMAGE_HEADER_BYTES,
};

use crate::{
    handoff::{self, Handoff},
    image,
    storage::{PageStorage, StorageError},
    SLOT_A, SLOT_B, SLOT_CAPACITY,
};

struct SlotImage {
    header: ImageHeader,
    payload: image::Image<'static>,
}

fn base(slot: Slot) -> u32 {
    match slot {
        Slot::A => SLOT_A,
        Slot::B => SLOT_B,
    }
}

fn validate_slot(slot: Slot) -> Result<SlotImage, BootError> {
    let slot_address = base(slot);
    let mut bytes = [0u8; IMAGE_HEADER_BYTES];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = unsafe { ptr::read_volatile((slot_address as usize + index) as *const u8) };
    }
    let header = ImageHeader::decode(&bytes).map_err(|_| BootError::InvalidImage)?;
    let length = header
        .validate_layout(slot_address, SLOT_CAPACITY - IMAGE_HEADER_BYTES)
        .map_err(|_| BootError::InvalidImage)?;
    let payload = unsafe {
        slice::from_raw_parts(
            (slot_address as usize + IMAGE_HEADER_BYTES) as *const u8,
            length,
        )
    };
    header
        .verify(payload)
        .map_err(|_| BootError::InvalidImage)?;
    Ok(SlotImage {
        header,
        payload: image::parse(payload)?,
    })
}

fn load(image: &SlotImage) -> Result<(), BootError> {
    for segment in &image.payload.segments {
        let destination = segment.address as *mut u8;
        // The QEMU model exposes these regions as memory-backed RAM.
        // They are disjoint from the loader and the two immutable slot buffers.
        unsafe {
            ptr::copy_nonoverlapping(segment.bytes.as_ptr(), destination, segment.bytes.len());
            core::arch::asm!("memw", "isync", options(nostack));
        }
        let copied =
            unsafe { slice::from_raw_parts(destination.cast_const(), segment.bytes.len()) };
        if copied != segment.bytes {
            return Err(BootError::Storage);
        }
    }
    Ok(())
}

fn map_journal_error(error: JournalError<StorageError>) -> BootError {
    match error {
        JournalError::Storage(_) | JournalError::Verification => BootError::Storage,
        JournalError::Conflict | JournalError::Corrupt => BootError::CorruptJournal,
    }
}

fn journal() -> Journal<PageStorage> {
    Journal::new(PageStorage)
}

fn record(journal: &mut Journal<PageStorage>) -> Result<Record, BootError> {
    journal
        .load()
        .map_err(map_journal_error)?
        .ok_or(BootError::CorruptJournal)
}

fn with_critical<R>(operation: impl FnOnce() -> R) -> R {
    let previous: u32;
    unsafe {
        core::arch::asm!("rsil {0}, 15", out(reg) previous, options(nostack));
    }
    let result = operation();
    unsafe {
        core::arch::asm!("wsr {0}, ps", "rsync", in(reg) previous, options(nostack));
    }
    result
}

pub struct LoadedBoot {
    pub decision: BootDecision,
    entry: u32,
}

/// Called only by the independent loader before transferring control to the app.
pub fn select_and_load() -> Result<LoadedBoot, BootError> {
    handoff::invalidate();
    PageStorage::seed_on_cold_start();
    let a = validate_slot(Slot::A).ok();
    let b = validate_slot(Slot::B).ok();
    let validated = [
        a.as_ref().map(|image| image.header.image_crc),
        b.as_ref().map(|image| image.header.image_crc),
    ];

    let mut journal = journal();
    let previous = record(&mut journal)?;
    let plan = previous.state.prepare_boot(validated)?;
    let selection = if let Some(next) = plan.persist {
        journal.commit(next).map_err(map_journal_error)?
    } else {
        previous
    };
    let slot = match plan.decision {
        BootDecision::Confirmed(slot)
        | BootDecision::Trial(slot)
        | BootDecision::Rollback(slot) => slot,
    };
    let image = (match slot {
        Slot::A => a,
        Slot::B => b,
    })
    .ok_or(BootError::InvalidImage)?;
    load(&image)?;
    Handoff {
        slot,
        sequence: selection.sequence,
        image_crc: image.header.image_crc,
        image_length: image.header.image_length,
        entry: image.payload.entry,
    }
    .publish();

    Ok(LoadedBoot {
        decision: plan.decision,
        entry: image.payload.entry,
    })
}

pub fn boot_state() -> Result<BootState, BootError> {
    with_critical(|| Ok(record(&mut journal())?.state))
}

pub fn current_slot() -> Result<Slot, BootError> {
    Handoff::read()
        .map(|handoff| handoff.slot)
        .ok_or(BootError::WrongSlot)
}

fn verified_handoff() -> Result<Handoff, BootError> {
    let handoff = Handoff::read().ok_or(BootError::WrongSlot)?;
    let image = validate_slot(handoff.slot)?;
    if image.header.image_crc != handoff.image_crc
        || image.header.image_length != handoff.image_length
        || image.payload.entry != handoff.entry
    {
        return Err(BootError::WrongSlot);
    }

    // Live program data may already have changed. Check the loaded code ranges
    // against the selected slot; the initialized DRAM segment is checked during
    // loader copy and covered by the container CRC.
    for segment in [image.payload.segments[0], image.payload.segments[2]] {
        let live =
            unsafe { slice::from_raw_parts(segment.address as *const u8, segment.bytes.len()) };
        if live != segment.bytes {
            return Err(BootError::WrongSlot);
        }
    }
    Ok(handoff)
}

pub fn confirm_boot() -> Result<(), BootError> {
    let handoff = verified_handoff()?;
    with_critical(|| {
        let mut journal = journal();
        let previous = record(&mut journal)?;
        let next = previous
            .state
            .confirm_boot(handoff.slot, handoff.image_crc)?;
        if next != previous.state {
            if previous.sequence != handoff.sequence {
                return Err(BootError::WrongSlot);
            }
            journal.commit(next).map_err(map_journal_error)?;
        }
        Ok(())
    })
}

pub fn request_trial(candidate: Slot) -> Result<(), BootError> {
    let handoff = verified_handoff()?;
    let next_image = validate_slot(candidate)?;
    with_critical(|| {
        let mut journal = journal();
        let state = record(&mut journal)?.state;
        if handoff.slot != state.active || handoff.image_crc != state.active_crc {
            return Err(BootError::WrongSlot);
        }
        let pending = state.schedule_trial(candidate, next_image.header.image_crc)?;
        journal.commit(pending).map_err(map_journal_error)?;
        Ok(())
    })
}

/// QEMU Xtensa FPGA reset register. Write the device-model reset magic
/// to request a real system reset, preserving ordinary SRAM across the reset.
pub fn reset() -> ! {
    unsafe {
        core::arch::asm!("rsil a2, 15", out("a2") _, options(nostack));
        ptr::write_volatile(0x9D02_0010 as *mut u32, 0xDEAD);
        core::arch::asm!("memw", options(nostack));
    }
    loop {
        core::hint::spin_loop();
    }
}

/// Jump directly to the verified image's native ESP8266 `_start`. The app
/// owns its vectors, bss initialization, stack, HAL startup and scheduler.
///
/// # Safety
/// The loader must own the entire CPU and must not have started its scheduler.
pub unsafe fn jump(loaded: LoadedBoot) -> ! {
    core::arch::asm!(
        "memw", "isync", "rsync",
        "movi.n a0, 0",
        "jx a5",
        in("a5") loaded.entry,
        options(noreturn),
    );
}
