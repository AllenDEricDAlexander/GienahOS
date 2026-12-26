use super::*;
use cortex_m::singleton;
use gienah_os::qemu_sim::{
    w25q128::{ChipSelect, NorSpi},
    VirtualI2cBus,
};
use gienah_stm32f1_hal::{Stm32Adc1, Stm32GpioBank, Stm32Tim2Pwm, Stm32Uart1};

pub struct Pin(bool);

impl OutputPin for Pin {
    fn set_low(&mut self) {
        self.0 = false;
    }
    fn set_high(&mut self) {
        self.0 = true;
    }
}
impl StatefulOutputPin for Pin {
    fn is_set_high(&self) -> bool {
        self.0
    }
}
impl InputPin for Pin {
    fn is_high(&self) -> bool {
        self.0
    }
}

#[cfg(feature = "tft-display")]
pub const TFT_BUS: &str = "simulated GRAM";

#[cfg(feature = "tft-display")]
pub struct Lcd;

#[cfg(feature = "tft-display")]
impl tft::Panel for Lcd {
    fn show(&mut self, _: u8, draw: impl FnOnce(&mut dyn FnMut(u16, u16))) -> Result<(), HalError> {
        let mut pixels = 0usize;
        draw(&mut |_, n| pixels += usize::from(n));
        if pixels != 480 * 320 {
            return Err(HalError::InvalidChannel);
        }
        Ok(())
    }

    fn update(&mut self, draw: impl FnOnce(&mut tft::Blit<'_>)) -> Result<(), HalError> {
        let mut pixels = 0usize;
        draw(&mut |x, y, w, data| {
            assert!(w != 0 && x < 480 && w <= 480 - x && y < 320);
            assert!(data.len() % w as usize == 0 && data.len() / w as usize <= (320 - y) as usize);
            core::hint::black_box(data);
            pixels += data.len();
        });
        assert!((1..=2304).contains(&pixels));
        Ok(())
    }

    fn backlight(&mut self, _: bool) {}
}

#[cfg(feature = "panel")]
static KEYS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

#[cfg(feature = "panel")]
pub struct Keys;

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Keys for Keys {
    fn pressed(&self) -> u8 {
        KEYS.load(core::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(feature = "panel")]
pub struct Signals;

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Signals for Signals {
    fn write(&mut self, led: bool, buzzer: bool) {
        assert!(!buzzer || led);
    }
}

// Inject an input level only. The same debounce logic and output tasks as
// on the device handle the edge on subsequent RTOS ticks.
#[cfg(feature = "panel")]
pub(super) fn inject_key(args: &str, out: &mut dyn core::fmt::Write) -> bool {
    use core::sync::atomic::Ordering;
    let Some((name, level)) = args.split_once(' ') else {
        return false;
    };
    let mask = match name {
        "key0" => 1,
        "key1" => 2,
        "key2" => 4,
        "wk_up" => 8,
        _ => return false,
    };
    match level {
        "down" => {
            KEYS.fetch_or(mask, Ordering::Relaxed);
        }
        "up" => {
            KEYS.fetch_and(!mask, Ordering::Relaxed);
        }
        _ => return false,
    }
    let _ = writeln!(out, "Simulated {} {}", name, level);
    true
}

pub(super) fn init() -> (Board, Controls) {
    let clock = Stm32Clock::LM3S;
    let console = singleton!(: Stm32Uart1 = Stm32Uart1::init(clock.pclk2_hz, BAUD)).unwrap();
    let gpio = singleton!(: Stm32GpioBank = Stm32GpioBank::with_filter(header_pin)).unwrap();
    let pwm = singleton!(: Stm32Tim2Pwm = Stm32Tim2Pwm::new(Stm32Clock::PLL72.tim2_hz())).unwrap();
    let adc = singleton!(: Stm32Adc1 = Stm32Adc1::new()).unwrap();
    let i2c = singleton!(: VirtualI2cBus = VirtualI2cBus::with_24c02()).unwrap();
    device::register_gpio_named("gpio0", "qemu-gpio(PA..PG)", gpio).expect("GPIO");
    device::register_pwm_named("pwm0", "qemu-tim2-pwm(PA1..3)", pwm).expect("PWM");
    device::register_adc_named("adc0", "qemu-adc1-12bit", adc).expect("ADC");
    device::register_i2c_named("i2c0", "qemu-i2c(24C02,OLED)", i2c).expect("I2C");
    let mem = singleton!(: [u8; 8192] = [0; 8192]).unwrap();
    // Exercise the fitted GD25Q128 in diagnostics/files and the schematic's
    // W25Q128 in core. Only the simulated SPI peer chooses the part.
    let spi = if cfg!(any(
        feature = "demo",
        feature = "flash-fs",
        feature = "panel"
    )) {
        NorSpi::with_jedec(mem, [0xc8, 0x40, 0x18])
    } else {
        NorSpi::new(mem)
    };
    let nor =
        singleton!(: SpiNor128<NorSpi, ChipSelect> = SpiNor128::new(spi, ChipSelect)).unwrap();
    #[cfg(all(feature = "shell", feature = "ext-oled"))]
    gienah_os::qemu_sim::register_qemu_plug_command();
    let board = Board {
        clock,
        source: "LM3S",
        reset: "QEMU",
        console,
        #[cfg(not(feature = "panel"))]
        led0: ActiveLowLed(Pin(true)),
        #[cfg(feature = "panel")]
        pins: panel::Pins {
            keys: Keys,
            signals: Signals,
        },
        #[cfg(feature = "tft-display")]
        lcd: Lcd,
        flash: register_flash(nor),
        #[cfg(feature = "watchdog")]
        watchdog: Watchdog,
    };
    let controls = Controls {
        led1: ActiveLowLed(Pin(true)),
        #[cfg(not(feature = "panel"))]
        key0: Pin(false),
        #[cfg(not(feature = "panel"))]
        key_up: Pin(false),
    };
    (board, controls)
}

#[cfg(feature = "watchdog")]
pub struct Watchdog;

#[cfg(feature = "watchdog")]
pub fn enable_watchdog(_: Watchdog) {
    gienah_os::watchdog::enable(|| {
        #[cfg(feature = "bootloader")]
        gienah_bootloader_stm32::service_watchdog();
    });
}
