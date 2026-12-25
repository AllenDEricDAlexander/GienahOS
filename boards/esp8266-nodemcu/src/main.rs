//! # GienahOS Firmware Entry for ESP8266 NodeMCU / Wemos D1 Mini
//!
//! Assembles the 5-layer stack:
//! `esp8266-hal` -> `gienah-kernel` (`xtensa-lx106`) -> `gienah-os` -> `NodeMcuBoard` -> `demo::spawn_portable_suite`.

#![no_std]
#![no_main]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

mod bsp;

use bsp::NodeMcuBoard;
use gienah_os::prelude::*;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

esp8266_hal::entry!(main);

fn main() -> ! {
    let board = NodeMcuBoard::init();
    let cpu_hz = board.clock.cpu_hz();

    gienah_os::init(
        "ESP8266 NodeMCU (ESP-12F)",
        "Tensilica Xtensa LX106",
        cpu_hz,
        board.console,
    );
    kinfo!(
        "ESP8266 ChipID=0x{:06X} MAC={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        board.chip.chip_id,
        board.chip.mac[0],
        board.chip.mac[1],
        board.chip.mac[2],
        board.chip.mac[3],
        board.chip.mac[4],
        board.chip.mac[5]
    );

    // Launch portable OS task suite, interactive UART Shell, AND migrated Web/MQTT/OTA IoT Console!
    gienah_os::demo::spawn_portable_suite(board.led).expect("spawn portable OS suite");
    gienah_os::iot::spawn_iot_suite().expect("spawn migrated IoT Console suite");

    start_scheduler(cpu_hz)
}
