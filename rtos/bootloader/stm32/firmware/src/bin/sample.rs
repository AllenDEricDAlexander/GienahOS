#![no_std]
#![no_main]

use core::panic::PanicInfo;
use cortex_m_rt::entry;
use gienah_bootloader_stm32::uart;
#[cfg(not(feature = "sample-fail"))]
use gienah_bootloader_stm32::{boot_state, confirm_boot, reset};

#[entry]
fn main() -> ! {
    uart::initialize();

    #[cfg(feature = "sample-a")]
    uart::line("APP A READY");
    #[cfg(feature = "sample-b")]
    uart::line("APP B READY");

    #[cfg(feature = "sample-fail")]
    {
        uart::line("APP B HANGING WITHOUT CONFIRM");
        loop {
            // Even an application stuck calling the feed API cannot keep an
            // unconfirmed trial alive.
            gienah_bootloader_stm32::service_watchdog();
            core::hint::spin_loop();
        }
    }

    #[cfg(not(feature = "sample-fail"))]
    {
        let was_trial = boot_state().expect("valid journal").trial.is_some();
        confirm_boot().expect("confirmation");
        #[cfg(feature = "sample-a")]
        uart::line("APP A CONFIRMED");
        #[cfg(feature = "sample-b")]
        uart::line("APP B CONFIRMED");
        if was_trial {
            uart::line("APP RESET AFTER CONFIRM");
            reset();
        }
        loop {
            cortex_m::asm::wfi();
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uart::line("APP PANIC");
    loop {
        cortex_m::asm::wfi();
    }
}
