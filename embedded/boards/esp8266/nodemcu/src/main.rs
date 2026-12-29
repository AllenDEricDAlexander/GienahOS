//! Native Xtensa entry for the physical NodeMCU or the QEMU LX106 machine.
//! The selected profile determines which drivers and services start before
//! the scheduler takes over.

#![no_std]
#![no_main]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

#[cfg(all(
    feature = "qemu-link",
    not(all(feature = "qemu", feature = "iot-base"))
))]
compile_error!("qemu-link needs the simulated node");

#[cfg(all(
    feature = "panel-link",
    any(
        not(feature = "qemu"),
        feature = "shell",
        feature = "qemu-link",
        feature = "ext-at-net"
    )
))]
compile_error!("Native panel-link is for QEMU only and requires an exclusive UART; hardware uses the onboard Wi-Fi board");
#[cfg(feature = "panel-link")]
mod gateway;
#[cfg(feature = "panel-link")]
mod openeth;

#[cfg(all(feature = "demo", feature = "iot-base"))]
compile_error!("Select either Gienah Node or the telemetry demo");
#[cfg(all(feature = "ext-at-net", feature = "onboard-hspi"))]
compile_error!("HSPI and the AT UART both require GPIO12 and GPIO14");
#[cfg(all(
    feature = "iot-base",
    not(any(feature = "ext-at-net", feature = "qemu"))
))]
compile_error!("IoT services require a network driver (ext-at-net)");
#[cfg(all(feature = "bootloader", not(feature = "qemu")))]
compile_error!("The LX106 dual-slot loader is available only on the QEMU board");
#[cfg(feature = "bootloader")]
#[path = "../../../boot_check.rs"]
mod boot;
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

    gienah_os::runtime::probe();
    #[cfg(all(feature = "shell", not(feature = "qemu-link")))]
    gienah_os::runtime::start_shell().expect("start shell");
    #[cfg(feature = "qemu-link")]
    gienah_os::qemu_sim::panel_link::start_gateway().expect("start gateway link");
    #[cfg(not(feature = "demo"))]
    let _led = board.led;
    #[cfg(feature = "demo")]
    gienah_os::demo::spawn_portable_suite(board.led).expect("spawn demo");
    #[cfg(feature = "panel-link")]
    gateway::start().expect("start QEMU gateway");
    #[cfg(all(feature = "iot-base", not(feature = "panel-link")))]
    gienah_os::iot::spawn_iot_suite().expect("start IoT services");

    #[cfg(feature = "bootloader")]
    boot::init();
    #[cfg(feature = "watchdog")]
    {
        esp8266_hal::Esp8266Wdt::enable();
        gienah_os::watchdog::enable(esp8266_hal::Esp8266Wdt::feed_static);
    }
    start_scheduler(cpu_hz)
}
