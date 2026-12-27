//! V1.3 core board and Puzhong F103-Z400 panel pin maps. Keep resource
//! decisions common to the actual board and the Cortex-M3 simulation.

#[cfg(all(feature = "panel", not(feature = "qemu")))]
mod extmem;
#[cfg(all(feature = "panel", not(feature = "qemu")))]
mod inputs;
#[cfg(feature = "panel")]
pub mod panel;
#[cfg(all(feature = "panel", not(feature = "qemu")))]
mod tf;

#[cfg_attr(feature = "qemu", path = "bsp/qemu.rs")]
#[cfg_attr(not(feature = "qemu"), path = "bsp/hardware.rs")]
mod platform;

use gienah_hal::FlashStorage;
use gienah_os::drivers::SpiNor128;
use gienah_os::prelude::*;
use gienah_os::resource::{self, Owner, Resource};
use gienah_os::{cell::SyncCell, device};
#[cfg(feature = "tft-display")]
use gienah_service::tft;
#[cfg(feature = "panel-link")]
use gienah_stm32f1_hal::GpioPort;
use gienah_stm32f1_hal::{GpioPort::*, Stm32Clock};
use platform::Pin;
#[cfg(feature = "tft-display")]
pub use platform::TFT_BUS;
// In the panel app, let rendering preempt polling UART replies (priority 2).
// The two controls still preempt rendering. Other profiles keep a background TFT.
#[cfg(feature = "tft-display")]
const TFT_PRIORITY: u8 = if cfg!(feature = "panel") { 3 } else { 1 };
#[cfg(feature = "tft-display")]
static DISPLAY: tft::Display<platform::Lcd, TFT_PRIORITY> = tft::Display::new();

#[cfg(feature = "panel")]
pub const NAME: &str = "STM32F103ZET6 Puzhong F103-Z400";
#[cfg(not(feature = "panel"))]
pub const NAME: &str = "STM32F103ZET6 ALIENTEK Core Board V1.3";
pub const EEPROM: u8 = 0x50; // U4 A0/A1/A2 tied low
const BAUD: u32 = 115_200;

pub struct Board {
    pub clock: Stm32Clock,
    pub source: &'static str,
    pub reset: &'static str,
    pub console: &'static mut (dyn SerialPort + Send),
    #[cfg(not(feature = "panel"))]
    pub led0: ActiveLowLed<Pin>,
    #[cfg(feature = "panel")]
    pub pins: panel::Pins,
    #[cfg(feature = "tft-display")]
    pub lcd: platform::Lcd,
    pub flash: FlashStatus,
    #[cfg(feature = "watchdog")]
    pub watchdog: platform::Watchdog,
}

pub enum FlashStatus {
    Online(&'static str, [u8; 3]),
    Offline(HalError, Option<[u8; 3]>),
}

// Even without a shell, the board sets and owns the LED and button pins.
#[cfg_attr(not(feature = "shell"), allow(dead_code))]
struct Controls {
    led1: ActiveLowLed<Pin>,
    #[cfg(not(feature = "panel"))]
    key0: Pin,
    #[cfg(not(feature = "panel"))]
    key_up: Pin,
}

static CONTROLS: SyncCell<Option<Controls>> = SyncCell::new(None);

#[cfg(feature = "shell")]
fn with_controls<T>(f: impl FnOnce(&mut Controls) -> Result<T, HalError>) -> Result<T, HalError> {
    CONTROLS
        .try_with(|io| f(io.as_mut().ok_or(HalError::NotAttached)?))
        .unwrap_or(Err(HalError::Busy))
}

// Only one physical route per image. Order is port, TX then RX.
#[cfg(feature = "panel-link")]
const LINK_PINS: (GpioPort, u8, u8) = if cfg!(feature = "panel-gpio-pg") {
    (G, 14, 15)
} else if cfg!(feature = "panel-gpio") {
    (F, 6, 7)
} else {
    (B, 10, 11)
};

// Exclude USB, SWJ, BOOT1, SDIO, LSE, LCD/touch and the shared FSMC bus.
// Dedicated controllers below use OS leases, including the ADC/PWM aliases.
fn header_pin(pin: u8) -> bool {
    #[cfg(feature = "panel-link")]
    if pin == LINK_PINS.0.pin(LINK_PINS.1) || pin == LINK_PINS.0.pin(LINK_PINS.2) {
        return false;
    }
    let n = pin % 16;
    match pin / 16 {
        0 => n <= 10, // PA11..15 USB, SWD, JTAG
        1 => n >= 5,
        2 => n < 8 || n == 13,                  // PC8..12 SDIO, PC14/15 LSE
        3 => matches!(n, 3 | 6 | 7),            // PD2 SDIO CMD
        4 => (2..=6).contains(&n),              // PE0/1 byte enables, PE7..15 data
        5 => (6..=8).contains(&n),              // PF9..11 touch
        6 => matches!(n, 6..=9 | 11 | 13..=15), // PG10 SRAM NE3, PG12 LCD NE4
        _ => false,
    }
}

fn register_flash<S: SpiBus + Send, C: OutputPin + Send>(
    flash: &'static mut SpiNor128<S, C>,
) -> FlashStatus {
    let id = match flash.probe() {
        Ok(id) => id,
        Err(e) => return FlashStatus::Offline(e, flash.jedec_id()),
    };
    let name = flash.driver_name();
    #[cfg(feature = "flash-fs")]
    flash.enable_files();
    #[cfg(all(feature = "panel", feature = "flash-fs"))]
    flash
        .enable_log(if cfg!(feature = "qemu") { 2 } else { 16 })
        .expect("log partition");
    match device::register_flash_named("flash0", flash) {
        Ok(_) => FlashStatus::Online(name, id),
        Err(e) => FlashStatus::Offline(e, Some(id)),
    }
}

pub fn init() -> Board {
    for (pin, owner) in [
        (A.pin(9), Owner::CONSOLE),
        (A.pin(10), Owner::CONSOLE),
        (B.pin(5), Owner::LED),
        (E.pin(5), Owner::LED),
        (A.pin(0), Owner::BUTTON),
        (E.pin(4), Owner::BUTTON),
        #[cfg(feature = "panel")]
        (E.pin(3), Owner::BUTTON),
        #[cfg(feature = "panel")]
        (E.pin(2), Owner::BUTTON),
        #[cfg(feature = "panel")]
        (B.pin(8), Owner::BOARD),
        #[cfg(feature = "panel-link")]
        (LINK_PINS.0.pin(LINK_PINS.1), Owner::BOARD),
        #[cfg(feature = "panel-link")]
        (LINK_PINS.0.pin(LINK_PINS.2), Owner::BOARD),
        #[cfg(feature = "panel")]
        (F.pin(8), Owner::ADC),
        (B.pin(6), Owner::I2C),
        (B.pin(7), Owner::I2C),
        (B.pin(12), Owner::SPI),
        (B.pin(13), Owner::SPI),
        (B.pin(14), Owner::SPI),
        (B.pin(15), Owner::SPI),
        (B.pin(0), Owner::DISPLAY),
        (B.pin(1), Owner::DISPLAY),
    ] {
        resource::reserve_pin(pin, owner).expect("pin conflict");
    }
    #[cfg(feature = "panel")]
    {
        for pin in [F.pin(9), F.pin(10), F.pin(11), B.pin(2)] {
            resource::reserve_pin(pin, Owner::DISPLAY).expect("touch pin");
        }
        for n in 0..8 {
            resource::reserve_pin(C.pin(n), Owner::LED).expect("J10 pin");
        }
        resource::reserve_pin(A.pin(8), Owner::LED).expect("CN5 DAT");
        resource::reserve(Resource::Timer(1), Owner::LED).expect("TIM1");
    }
    resource::reserve(Resource::Irq(37), Owner::CONSOLE).expect("USART1 IRQ");
    #[cfg(feature = "panel-gpio")]
    for timer in [6, 8] {
        resource::reserve(Resource::Timer(timer), Owner::BOARD).expect("panel serial timer");
    }
    #[cfg(all(feature = "panel-link", not(feature = "panel-gpio")))]
    resource::reserve(Resource::Irq(39), Owner::BOARD).expect("USART3 IRQ");
    resource::reserve(Resource::Timer(2), Owner::PWM).expect("TIM2");
    let (board, controls) = platform::init();
    CONTROLS.try_with(|io| *io = Some(controls)).expect("panel");
    let bus = device::find("i2c0").expect("I2C bus");
    resource::reserve(Resource::I2cAddress { bus, addr7: EEPROM }, Owner::BOARD)
        .expect("24C02 address");
    #[cfg(feature = "panel")]
    resource::reserve(Resource::I2cAddress { bus, addr7: 0x68 }, Owner::BOARD)
        .expect("MPU6050 address");
    #[cfg(feature = "ext-oled")]
    {
        use gienah_os::drivers::Ssd1306SharedI2c;
        let oled = cortex_m::singleton!(: Ssd1306SharedI2c = Ssd1306SharedI2c::new()).unwrap();
        device::register_display_named("disp0", oled).expect("display");
    }
    #[cfg(feature = "shell")]
    gienah_os::shell::register_command(
        "board",
        if cfg!(all(feature = "panel", feature = "flash-fs")) {
            "Keys | led1 on/off | eeprom <0..255> | lcd | sram [check] | log [snapshot | add TEXT | tail N]"
        } else if cfg!(feature = "panel") {
            "Keys | led1 on/off | eeprom <0..255> | lcd | sram [check]"
        } else if cfg!(feature = "demo") {
            "Keys | led1 on/off | eeprom <0..255> | lcd | sram (sample and restore)"
        } else {
            "Keys | led1 on/off | eeprom <0..255> | lcd"
        },
        command,
    )
    .expect("board command");
    gienah_kernel::set_stack_overflow_hook(Some(|id, name| {
        gienah_os::console::write_emergency_fmt(format_args!(
            "\n[STM32 PANIC] Stack overflow in task '{}' (slot={})\n",
            name,
            id.slot_index()
        ));
        loop {
            core::hint::spin_loop();
        }
    }));
    board
}

#[cfg(feature = "watchdog")]
pub use platform::enable_watchdog;

#[cfg(feature = "tft-display")]
pub fn show_banner(
    panel: platform::Lcd,
    hz: u32,
    #[cfg(feature = "panel")] info: tft::monitor::BoardInfo,
) -> Result<(), HalError> {
    let clock = match hz {
        72_000_000 => "72 MHz",
        8_000_000 => "8 MHz",
        #[cfg(feature = "qemu")]
        12_500_000 => "12.5 MHz",
        _ => "-- MHz",
    };
    let config = tft::Config {
        chip: "STM32F103ZET6",
        clock,
        version: env!("CARGO_PKG_VERSION"),
        landscape: 0xe0,
    };
    const STACK: usize = if cfg!(feature = "panel") { 4096 } else { 2048 };
    let stack = if hz == 72_000_000 || cfg!(feature = "qemu") {
        cortex_m::singleton!(: [u8; STACK] = [0; STACK]).map(|storage| &mut storage[..])
    } else {
        None
    };
    #[cfg(feature = "panel")]
    if let Some(stack) = stack {
        use tft::monitor::Monitor;
        let view = cortex_m::singleton!(: Monitor = Monitor::new(info, panel::live)).unwrap();
        #[cfg(not(feature = "qemu"))]
        match extmem::status()
            .and_then(|()| view.enable_external_tile(&gienah_os::memory::external::EXTERNAL_RAM))
        {
            Ok(()) => kinfo!("FSMC NE3 SRAM 1MiB | application pool | TFT external tile"),
            Err(error) => kwarn!(
                "External TFT tile unavailable: {:?}; using internal RAM",
                error
            ),
        }
        return DISPLAY.attach_monitor(panel, config, stack, view);
    }
    DISPLAY.attach(panel, config, stack)
}

#[cfg(feature = "shell")]
fn command(args: &str, out: &mut dyn core::fmt::Write) {
    #[cfg(all(feature = "panel", feature = "flash-fs"))]
    if args == "log" || args.starts_with("log ") {
        use gienah_os::fs::journal;
        let result = if args == "log snapshot" || args.starts_with("log add ") {
            let record = if let Some(text) = args.strip_prefix("log add ") {
                journal::append(text)
            } else {
                let state = panel::live();
                journal::append_fmt(format_args!(
                    "tick={} mode={} light={:?} imu_centi_c={:?} heap={} tasks={}",
                    tick_count(),
                    state.mode,
                    state.light,
                    state.motion.map(|m| m.temp_centi_c),
                    state.heap_used,
                    state.tasks
                ))
            };
            record.map(|seq| {
                let _ = writeln!(out, "Logged #{seq}");
            })
        } else if args == "log" || args.starts_with("log tail ") {
            let count = if args == "log" {
                Some(8)
            } else {
                args[9..].trim().parse::<u32>().ok()
            };
            let Some(n @ 1..=512) = count else {
                let _ = writeln!(out, "Usage: board log tail 1..512");
                return;
            };
            journal::tail(n, |seq, text| {
                let _ = writeln!(out, "#{seq} {text}");
            })
            .map(|n| {
                let _ = writeln!(out, "Log entries={n}");
            })
        } else {
            let _ = writeln!(out, "Usage: board log [snapshot | add TEXT | tail COUNT]");
            return;
        };
        if let Err(e) = result {
            let _ = writeln!(out, "Log error: {e:?}");
        }
        return;
    }
    #[cfg(all(feature = "qemu", feature = "panel-link"))]
    if args == "lcd capture" {
        match DISPLAY.refresh_monitor(platform::Lcd::capture) {
            Ok(id) => {
                let _ = writeln!(out, "TFT capture={id}");
            }
            Err(error) => {
                let _ = writeln!(out, "TFT capture error: {error:?}");
            }
        }
        return;
    }
    if args == "lcd" || args.starts_with("lcd ") {
        #[cfg(feature = "tft-display")]
        DISPLAY.command(args[3..].trim(), out);
        #[cfg(all(not(feature = "tft-display"), feature = "qemu"))]
        let _ = writeln!(out, "TFT unavailable in QEMU");
        #[cfg(all(not(feature = "tft-display"), not(feature = "qemu")))]
        let _ = writeln!(out, "TFT service disabled");
        return;
    }
    #[cfg(all(feature = "panel", not(feature = "qemu")))]
    if args == "sram" || args.starts_with("sram ") {
        extmem::command(args[4..].trim(), out);
        return;
    }
    #[cfg(any(
        all(feature = "demo", not(feature = "panel")),
        all(feature = "panel", feature = "qemu")
    ))]
    if args == "sram" || (cfg!(all(feature = "panel", feature = "qemu")) && args == "sram check") {
        #[cfg(not(feature = "qemu"))]
        let result = platform::sample_sram();
        #[cfg(feature = "qemu")]
        let result = Err::<(), _>(HalError::Unsupported);
        match result {
            Ok(()) => {
                let _ = writeln!(out, "FSMC NE3 SRAM sample PASS (21 words restored)");
            }
            Err(e) => {
                let _ = writeln!(out, "FSMC NE3 SRAM sample: {:?}", e);
            }
        }
        return;
    }
    if let Some(addr) = args.strip_prefix("eeprom ") {
        let Ok(offset) = addr.parse::<u8>() else {
            let _ = writeln!(out, "Usage: board eeprom <0..255>");
            return;
        };
        let mut byte = [0];
        let read = device::find("i2c0")
            .ok_or(HalError::NotAttached)
            .and_then(|bus| {
                let opts = gienah_os::io::IoOptions::new(Owner::BOARD, Timeout::from_ms(100));
                device::with_i2c_request(bus, opts, |i2c| {
                    i2c.write_read(EEPROM, &[offset], &mut byte)
                })
            });
        match read {
            Ok(()) => {
                let _ = writeln!(out, "24C02[{}]=0x{:02X}", offset, byte[0]);
            }
            Err(e) => {
                let _ = writeln!(out, "24C02 read failed: {:?}", e);
            }
        }
        return;
    }
    #[cfg(all(feature = "panel", feature = "qemu"))]
    if platform::inject_key(args, out) {
        return;
    }
    let state = with_controls(|io| {
        match args {
            "" | "keys" => {}
            "led1 on" => io.led1.turn_on(),
            "led1 off" => io.led1.turn_off(),
            #[cfg(all(feature = "qemu", not(feature = "panel")))]
            "key0 down" | "key0 up" => io.key0.set_level(args.ends_with("down")),
            #[cfg(all(feature = "qemu", not(feature = "panel")))]
            "wk_up down" | "wk_up up" => io.key_up.set_level(args.ends_with("down")),
            _ => return Err(HalError::InvalidChannel),
        }
        #[cfg(not(feature = "panel"))]
        let keys = u8::from(io.key0.is_high()) | (u8::from(io.key_up.is_high()) << 3);
        #[cfg(feature = "panel")]
        let keys = panel::APP.pressed();
        Ok((io.led1.is_on(), keys))
    });
    match state {
        Ok((on, keys)) => {
            let key = |mask| if keys & mask != 0 { "down" } else { "up" };
            let owner = if cfg!(feature = "panel") {
                "panel"
            } else if cfg!(feature = "demo") {
                "blink"
            } else {
                "on"
            };
            let _ = write!(
                out,
                "LED0(PB5)={} LED1(PE5)={} KEY0(PE4)={} WK_UP(PA0)={}",
                owner,
                if on { "on" } else { "off" },
                key(1),
                key(8)
            );
            #[cfg(feature = "panel")]
            let _ = write!(out, " KEY1(PE3)={} KEY2(PE2)={}", key(2), key(4));
            let _ = writeln!(out);
        }
        Err(HalError::Busy) => {
            let _ = writeln!(out, "Board controls busy");
        }
        Err(_) => {
            let _ = writeln!(
                out,
                "Usage: board [keys | led1 on/off | eeprom <0..255> | lcd]"
            );
        }
    }
}
