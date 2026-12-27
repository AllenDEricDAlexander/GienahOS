//! STM32F103ZET6 on the V1.3 core board or the four-key F103-Z400 panel.
#![no_std]
#![no_main]

#[cfg(all(feature = "qemu-link", not(all(feature = "qemu", feature = "panel"))))]
compile_error!("qemu-link needs the simulated panel");

#[cfg(all(feature = "qemu-link", feature = "panel-link"))]
compile_error!("select one panel transport");

#[cfg(all(feature = "demo", feature = "panel"))]
compile_error!("panel and demo require exclusive ownership of LED0");

#[cfg(feature = "bootloader")]
#[path = "../../boot_check.rs"]
mod boot;
mod bsp;

use cortex_m_rt::entry;
use gienah_os::prelude::*;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

#[entry]
fn main() -> ! {
    let board = bsp::init();
    let hz = board.clock.cpu_hz();
    gienah_os::init(bsp::NAME, "ARM Cortex-M3", hz, board.console);
    kinfo!(
        "Clock={} HCLK={} PCLK1={} PCLK2={} reset={}",
        board.source,
        hz,
        board.clock.pclk1_hz,
        board.clock.pclk2_hz,
        board.reset
    );
    #[cfg(not(feature = "qemu"))]
    kinfo!("USART1 PA9(TX)/PA10(RX) 115200 8N1 | USB_TTL");
    #[cfg(feature = "qemu")]
    kinfo!("QEMU lm3s6965evb | PL011 UART0 | simulated board peripherals");
    match board.flash {
        bsp::FlashStatus::Online(name, [a, b, c]) => kinfo!(
            "{} JEDEC={:02X}{:02X}{:02X} files={}",
            name,
            a,
            b,
            c,
            cfg!(feature = "flash-fs")
        ),
        bsp::FlashStatus::Offline(e, Some([a, b, c])) => {
            kwarn!("SPI NOR offline: {:?} JEDEC={:02X}{:02X}{:02X}", e, a, b, c)
        }
        bsp::FlashStatus::Offline(e, None) => kwarn!("SPI NOR offline: {:?}", e),
    }
    let eeprom = gienah_os::device::with_i2c(|bus| {
        // Reset may interrupt the shared MPU read or an EEPROM write.
        // Retry complete address+STOP transactions, never program on probe.
        #[cfg(feature = "panel")]
        for _ in 0..4 {
            if bus.probe_address_result(bsp::EEPROM)? {
                return Ok(true);
            }
            cortex_m::asm::delay(hz / 100);
        }
        bus.probe_address_result(bsp::EEPROM)
    });
    #[cfg(feature = "panel")]
    let info = bsp::panel::board_info(&board.flash, matches!(eeprom, Ok(true)), board.reset);
    match eeprom {
        Ok(true) => kinfo!("24C02 ACK at 0x50"),
        Ok(false) => kwarn!("24C02 no ACK at 0x50"),
        Err(e) => kwarn!("24C02 offline: {:?}", e),
    }
    gienah_os::runtime::probe();
    #[cfg(all(feature = "shell", not(feature = "panel")))]
    gienah_os::runtime::start_shell().expect("start shell");
    #[cfg(feature = "panel")]
    {
        bsp::panel::start(board.pins).expect("start panel");
        kinfo!("Gienah Panel | KEY0 next, KEY1 prev, KEY2 SOS, KEY_UP off/resume");
        #[cfg(feature = "panel-link")]
        kinfo!("Panel link | separate data UART | 115200 8N1 | link status/events");
        #[cfg(all(feature = "panel-gpio", not(feature = "qemu")))]
        if cfg!(feature = "panel-gpio-pg") {
            kinfo!("Timer UART | PG14 TX / PG15 RX | TIM8 + TIM6");
        } else {
            kinfo!("Timer UART | PF6 TX / PF7 RX | TIM8 + TIM6");
        }
    }
    #[cfg(all(feature = "demo", not(feature = "panel")))]
    gienah_os::demo::spawn_portable_suite(board.led0).expect("start demo");
    #[cfg(not(any(feature = "demo", feature = "panel")))]
    {
        let mut status = board.led0;
        status.turn_on();
    }
    #[cfg(feature = "bootloader")]
    boot::init();
    // Reserve the mandatory task slots before the optional animation worker.
    #[cfg(feature = "tft-display")]
    match bsp::show_banner(
        board.lcd,
        hz,
        #[cfg(feature = "panel")]
        info,
    ) {
        #[cfg(feature = "panel")]
        Ok(()) if hz != 8_000_000 => kinfo!(
            "TFT 480x320 RGB565 | {} | GienahOS boot console / monitor",
            bsp::TFT_BUS
        ),
        Ok(()) => kinfo!("TFT 480x320 RGB565 | {} | GienahOS banner", bsp::TFT_BUS),
        Err(e) => kinfo!("TFT offline: {:?}", e),
    }
    #[cfg(feature = "watchdog")]
    bsp::enable_watchdog(board.watchdog);

    start_scheduler(hz)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    gienah_os::console::write_emergency_fmt(format_args!("\n[STM32 PANIC] {}\n", info));
    loop {
        cortex_m::asm::wfi();
    }
}
