#![no_std]
#![no_main]
#![feature(asm_experimental_arch)]

use core::panic::PanicInfo;
use gienah_bootloader_esp8266::{jump, select_and_load, uart, BootDecision, BootError, Slot};

core::arch::global_asm!(
    r#"
    .section .ResetVector.text, "ax"
    .global _start
    .align 4
_start:
    j .Lentry
    .align 4
.Lstack:
    .word __stack_top
.Lbss_start:
    .word __bss_start
.Lbss_end:
    .word __bss_end
.Lmain:
    .word boot_main
.Lentry:
    movi.n a2, 0
    wsr a2, intenable
    movi.n a2, 0x2f
    wsr a2, ps
    rsync
    l32r a1, .Lstack
    l32r a2, .Lbss_start
    l32r a3, .Lbss_end
    movi.n a4, 0
.Lclear:
    bgeu a2, a3, .Ldone
    s32i a4, a2, 0
    addi a2, a2, 4
    j .Lclear
.Ldone:
    l32r a5, .Lmain
    movi.n a0, 0
    jx a5
    "#
);

#[no_mangle]
extern "C" fn boot_main() -> ! {
    uart::initialize();
    uart::line("Gienah LX106 bootloader");
    match select_and_load() {
        Ok(loaded) => {
            uart::line(match loaded.decision {
                BootDecision::Confirmed(Slot::A) => "BOOT CONFIRMED A",
                BootDecision::Confirmed(Slot::B) => "BOOT CONFIRMED B",
                BootDecision::Trial(Slot::A) => "BOOT TRIAL A",
                BootDecision::Trial(Slot::B) => "BOOT TRIAL B",
                BootDecision::Rollback(Slot::A) => "BOOT ROLLBACK A",
                BootDecision::Rollback(Slot::B) => "BOOT ROLLBACK B",
            });
            unsafe { jump(loaded) }
        }
        Err(error) => {
            uart::line(match error {
                BootError::NoBootableImage => "BOOT RECOVERY NO_VALID_IMAGE",
                BootError::CorruptJournal => "BOOT RECOVERY JOURNAL",
                BootError::Storage => "BOOT RECOVERY STORAGE",
                _ => "BOOT RECOVERY",
            });
        }
    }
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uart::line("BOOT PANIC");
    loop {
        core::hint::spin_loop();
    }
}
