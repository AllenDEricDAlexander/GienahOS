use super::*;
use cortex_m::singleton;
use gienah_stm32f1_hal::stm32f1xx_hal::pac::{self, interrupt};
use gienah_stm32f1_hal::{
    BufferedUart1, Stm32Adc1, Stm32GpioBank, Stm32OpenDrainPin, Stm32Spi2, Stm32Tim2Pwm,
};

pub type Pin = gienah_stm32f1_hal::Stm32GpioPin;
#[cfg(feature = "watchdog")]
pub type Watchdog = pac::IWDG;

// The external SRAM shares the parallel bus. The LCD refreshes from its
// own GRAM after a draw and needs no periodic work or heap allocation.
pub(super) struct Lcd {
    pub(super) fsmc: pac::FSMC,
    backlight: Pin,
    hclk: u32,
    mode: u8,
    online: bool,
}

// JP5 mounted as on the tested 3.5" Puzhong module. Swap axes and reverse
// both scan directions. The default puts the symbol above the wordmark.
const LANDSCAPE: u8 = 0xe0; // MADCTL: MY | MX | MV

impl Lcd {
    pub(super) fn show(&mut self) -> Result<(), HalError> {
        self.backlight.set_low();
        self.online = false;
        let hclk = self.hclk;
        // SAFETY: CONTROLS exclusively owns both FSMC clients and the
        // board pin filter excludes NE3, NE4, RS, WR, RD and all data pins.
        unsafe {
            gienah_stm32f1_hal::tft::show_ne4(&mut self.fsmc, hclk, self.mode, |emit| {
                crate::banner::paint(env!("CARGO_PKG_VERSION"), hclk, emit)
            })?;
        }
        self.online = true;
        self.backlight.set_high();
        Ok(())
    }
}

#[cfg(feature = "shell")]
pub(super) fn lcd_command(action: &str, out: &mut dyn core::fmt::Write) {
    let result = CONTROLS.try_with(|io| {
        let lcd = &mut io.as_mut().ok_or(HalError::NotAttached)?.lcd;
        if !lcd.online && action != "reset" {
            return Err(HalError::NotAttached);
        }
        match action {
            "" => {}
            "on" => lcd.backlight.set_high(),
            "off" => lcd.backlight.set_low(),
            "mirror" | "flip" | "reset" => {
                lcd.mode = match action {
                    "mirror" => lcd.mode ^ 0x80, // MV swaps row and column
                    "flip" => lcd.mode ^ 0xc0,
                    _ => LANDSCAPE,
                };
                lcd.show()?;
            }
            _ => return Err(HalError::InvalidChannel),
        }
        Ok((lcd.backlight.is_set_high(), lcd.mode))
    });
    match result.unwrap_or(Err(HalError::Busy)) {
        Ok((lit, mode)) => {
            let state = if lit { "on" } else { "off" };
            let _ = writeln!(
                out,
                "TFT 480x320 RGB565 backlight={} MADCTL={:#04x}",
                state, mode
            );
        }
        Err(HalError::InvalidChannel) => {
            let _ = writeln!(out, "Usage: board lcd [on|off|mirror|flip|reset]");
        }
        Err(e) => {
            let _ = writeln!(out, "TFT offline: {:?}", e);
        }
    }
}

#[interrupt]
fn USART1() {
    BufferedUart1::on_interrupt();
}

fn reset_reason(rcc: &pac::RCC) -> &'static str {
    let cause = rcc.csr().read();
    rcc.csr().modify(|_, w| w.rmvf().set_bit());
    if cause.iwdgrstf().bit_is_set() {
        "IWDG"
    } else if cause.wwdgrstf().bit_is_set() {
        "WWDG"
    } else if cause.sftrstf().bit_is_set() {
        "software"
    } else if cause.porrstf().bit_is_set() {
        "power-on"
    } else if cause.pinrstf().bit_is_set() {
        "NRST"
    } else {
        "unknown"
    }
}

pub(super) fn init() -> (Board, Controls) {
    let dp = pac::Peripherals::take().unwrap();
    let reset = reset_reason(&dp.RCC);
    // Keep U3 deselected while the clocks and SPI pins change.
    let cs = Pin::into_push_pull_output(B, 12, true);
    let clock = Stm32Clock::from_8mhz_crystal(dp.RCC, dp.FLASH);
    let source = if clock.sysclk_hz == 72_000_000 {
        "HSE/PLL"
    } else {
        "HSI fallback"
    };
    let console =
        singleton!(: BufferedUart1 = BufferedUart1::init(dp.USART1, clock.pclk2_hz, BAUD)).unwrap();
    let led0 = ActiveLowLed(Pin::into_push_pull_output(B, 5, true));
    let controls = Controls {
        led1: ActiveLowLed(Pin::into_push_pull_output(E, 5, true)),
        key0: Pin::into_pull_down_input(E, 4),
        key_up: Pin::into_pull_down_input(A, 0),
        lcd: Lcd {
            fsmc: dp.FSMC,
            backlight: Pin::into_push_pull_output(B, 0, false),
            hclk: clock.sysclk_hz,
            mode: LANDSCAPE,
            online: false,
        },
    };

    let gpio = singleton!(: Stm32GpioBank = Stm32GpioBank::with_filter(header_pin)).unwrap();
    let pwm = singleton!(: Stm32Tim2Pwm = Stm32Tim2Pwm::new(clock.tim2_hz())).unwrap();
    let adc = singleton!(: Stm32Adc1 = Stm32Adc1::new()).unwrap();
    device::register_gpio_named("gpio0", "stm32-gpio(PA..PG)", gpio).expect("GPIO");
    device::register_pwm_named("pwm0", "stm32-tim2-pwm(PA1..3)", pwm).expect("PWM");
    device::register_adc_named("adc0", "stm32-adc1-12bit(3.3V nominal)", adc).expect("ADC");

    type I2c = SoftI2c<Stm32OpenDrainPin, Stm32OpenDrainPin>;
    let i2c = singleton!(: I2c = SoftI2c::new(
        Stm32OpenDrainPin::new(B, 7), Stm32OpenDrainPin::new(B, 6),
        clock.sysclk_hz / 500_000,
    ))
    .unwrap();
    device::register_i2c_named("i2c0", "soft-i2c(SDA=PB7,SCL=PB6)", i2c).expect("I2C");
    let nor =
        singleton!(: SpiNor128<Stm32Spi2, Pin> = SpiNor128::new(Stm32Spi2::init(dp.SPI2), cs))
            .unwrap();
    let board = Board {
        clock,
        source,
        reset,
        console,
        led0,
        flash: register_flash(nor),
        #[cfg(feature = "watchdog")]
        watchdog: dp.IWDG,
    };
    (board, controls)
}

#[cfg(feature = "watchdog")]
pub fn enable_watchdog(watchdog: Watchdog) {
    use gienah_hal::Watchdog as _;
    use gienah_stm32f1_hal::Stm32Iwdg;
    match Stm32Iwdg::start_8s(watchdog) {
        Ok(()) => kinfo!("IWDG nominal=8000ms PR=5 RLR=2499 verified"),
        Err(e) => kwarn!("IWDG configuration unverified: {:?}", e),
    }
    // IWDG cannot be stopped by software once started.
    gienah_os::watchdog::enable(|| Stm32Iwdg.feed());
}
