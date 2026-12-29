use super::image::slot_layout;
use crate::{SLOT_A, SLOT_B};
use core::ptr;
use gienah_bootloader::{BootError, Slot};

const SCB_VTOR: *mut u32 = 0xE000_ED08 as *mut u32;
const SCB_ICSR: *mut u32 = 0xE000_ED04 as *mut u32;
const SYST_CSR: *mut u32 = 0xE000_E010 as *mut u32;
const NVIC_ICER_BASE: *mut u32 = 0xE000_E180 as *mut u32;
const NVIC_ICPR_BASE: *mut u32 = 0xE000_E280 as *mut u32;

pub(super) fn current_slot() -> Result<Slot, BootError> {
    let vtor = unsafe { ptr::read_volatile(SCB_VTOR) };
    if vtor == SLOT_A.0 {
        Ok(Slot::A)
    } else if SLOT_B.map(|(base, _)| base) == Some(vtor) {
        Ok(Slot::B)
    } else {
        Err(BootError::WrongSlot)
    }
}

pub fn reset() -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}

/// Transfer ownership to the selected application's real Cortex-M reset vector.
///
/// # Safety
/// Call only after a successful `choose_boot`, with exclusive platform control.
pub unsafe fn jump(slot: Slot) -> ! {
    let (base, _) = slot_layout(slot).expect("selected slot must exist");
    let stack = ptr::read_volatile(base as *const u32);
    let entry = ptr::read_volatile((base + 4) as *const u32);
    cortex_m::interrupt::disable();

    ptr::write_volatile(SYST_CSR, 0);
    ptr::write_volatile(SCB_ICSR, (1 << 25) | (1 << 27));
    // Clear any inherited external interrupt enable and pending bits.
    for index in 0..2 {
        ptr::write_volatile(NVIC_ICER_BASE.add(index), u32::MAX);
        ptr::write_volatile(NVIC_ICPR_BASE.add(index), u32::MAX);
    }
    ptr::write_volatile(SCB_VTOR, base);
    cortex_m::asm::dsb();
    cortex_m::asm::isb();

    core::arch::asm!(
        "msr CONTROL, {zero}",
        "msr BASEPRI, {zero}",
        "msr FAULTMASK, {zero}",
        "isb",
        "msr MSP, {stack}",
        "cpsie i",
        "bx {entry}",
        zero = in(reg) 0u32,
        stack = in(reg) stack,
        entry = in(reg) entry,
        options(noreturn),
    );
}
