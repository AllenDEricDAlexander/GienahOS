#![no_std]
#![no_main]

use core::panic::PanicInfo;
use cortex_m_rt::entry;
use gienah_bootloader_stm32::{choose_boot, jump, uart, BootDecision, BootError, Slot};

#[entry]
fn main() -> ! {
    uart::initialize();
    uart::line("Gienah bootloader");
    #[cfg(all(feature = "stm32f103ze", not(feature = "qemu")))]
    gienah_bootloader_stm32::serial_recovery(false);
    let slot = match choose_boot() {
        Ok(BootDecision::Confirmed(Slot::A)) => {
            uart::line("BOOT CONFIRMED A");
            Slot::A
        }
        Ok(BootDecision::Confirmed(Slot::B)) => {
            uart::line("BOOT CONFIRMED B");
            Slot::B
        }
        Ok(BootDecision::Trial(Slot::A)) => {
            uart::line("BOOT TRIAL A");
            Slot::A
        }
        Ok(BootDecision::Trial(Slot::B)) => {
            uart::line("BOOT TRIAL B");
            Slot::B
        }
        Ok(BootDecision::Rollback(Slot::A)) => {
            uart::line("BOOT ROLLBACK A");
            Slot::A
        }
        Ok(BootDecision::Rollback(Slot::B)) => {
            uart::line("BOOT ROLLBACK B");
            Slot::B
        }
        Err(error) => {
            match error {
                BootError::NoBootableImage => uart::line("BOOT RECOVERY NO_VALID_IMAGE"),
                BootError::CorruptJournal => uart::line("BOOT RECOVERY JOURNAL"),
                BootError::Storage => uart::line("BOOT RECOVERY STORAGE"),
                _ => uart::line("BOOT RECOVERY"),
            }
            #[cfg(all(feature = "stm32f103ze", not(feature = "qemu")))]
            gienah_bootloader_stm32::serial_recovery(true);
            loop {
                cortex_m::asm::wfi();
            }
        }
    };
    uart::flush();
    unsafe { jump(slot) }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uart::line("BOOT PANIC");
    loop {
        cortex_m::asm::wfi();
    }
}
