//! Cortex-M3 entry shared by BluePill and the QEMU LM3S target.
//! The board owns clocks and pin reservations. The optional second stage
//! validates the application before handing off to this reset vector.

#![no_std]
#![no_main]

#[cfg(feature = "bootloader")]
#[path = "../../../boot_check.rs"]
mod boot;
mod bsp;

use bsp::BluePillBoard;
use cortex_m_rt::entry;
use gienah_os::prelude::*;
use panic_halt as _;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

#[entry]
fn main() -> ! {
    let board = BluePillBoard::init();
    let cpu_hz = board.clock.cpu_hz();

    gienah_os::init(
        "STM32F103C8 BluePill",
        "ARM Cortex-M3",
        cpu_hz,
        board.console,
    );
    kinfo!("USART1 ready on PA9(TX)/PA10(RX) @ 115200 8N1");

    gienah_os::runtime::probe();
    #[cfg(feature = "shell")]
    gienah_os::runtime::start_shell().expect("start shell");
    #[cfg(not(feature = "demo"))]
    let _led = board.led;
    #[cfg(feature = "demo")]
    gienah_os::demo::spawn_portable_suite(board.led).expect("spawn demo");
    #[cfg(feature = "bootloader")]
    boot::init();
    #[cfg(feature = "watchdog")]
    bsp::enable_watchdog();

    start_scheduler(cpu_hz)
}
