//! # GienahOS Firmware Entry for STM32F103C8 BluePill
//!
//! Runs the **exact same** `gienah_os` Console, Interactive Shell (`ps`, `free`, `uptime`, `stats`),
//! `EventGroup`, `Queue`, `SoftwareTimer`, and LED Blinky suite as ESP8266!

#![no_std]
#![no_main]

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

    // Identical portable OS task suite & interactive Shell as ESP8266!
    gienah_os::demo::spawn_portable_suite(board.led).expect("spawn portable OS suite");

    start_scheduler(cpu_hz)
}
