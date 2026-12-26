use super::*;
use crate::banner::effects;
use cortex_m::singleton;
use gienah_stm32f1_hal::stm32f1xx_hal::pac::{self, interrupt};
use gienah_stm32f1_hal::{
    BufferedUart1, Stm32Adc1, Stm32GpioBank, Stm32OpenDrainPin, Stm32Spi2, Stm32Tim2Pwm,
};

pub type Pin = gienah_stm32f1_hal::Stm32GpioPin;
#[cfg(feature = "watchdog")]
pub type Watchdog = pac::IWDG;

// The LCD refreshes from its own GRAM between short, exclusive bus leases.
pub(super) struct Lcd {
    pub(super) fsmc: pac::FSMC,
    backlight: Pin,
    hclk: u32,
    mode: u8,
    online: bool,
    stack: Option<&'static mut [u8; 2048]>,
    worker: bool,
    animation: effects::Animation,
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
        self.animation.reset();
        self.backlight.set_high();
        // Leave the banner static at the fallback clock. A missing panel
        // consumes no task slot and a later successful reset can start it.
        if hclk == 72_000_000 {
            if let Some(stack) = self.stack.take() {
                self.worker = gienah_kernel::spawn_static(
                    "tft_anim",
                    1,
                    stack,
                    animate,
                    core::ptr::null_mut(),
                )
                .is_ok();
                self.animation.enabled = self.worker;
            }
        }
        Ok(())
    }

    fn draw_batch(&mut self) -> Result<bool, HalError> {
        if !self.online || !self.backlight.is_set_high() {
            return Ok(false);
        }
        let Some((part, time, lit)) = self.animation.next() else {
            return Ok(false);
        };
        // SAFETY: show_ne4 configured the panel. with_controls excludes
        // the other FSMC user (SRAM) and all mode changes for this batch.
        unsafe {
            gienah_stm32f1_hal::tft::update_ne4(&mut self.fsmc, |blit| {
                effects::batch(part, time, lit, blit);
            })?;
        }
        Ok(self.animation.complete())
    }
}

fn animate(_: *mut ()) {
    use gienah_kernel::{delay_ticks, tick_count};
    const PERIOD: u32 = gienah_kernel::config::TICK_RATE_HZ / 25;
    loop {
        let start = tick_count();
        for _ in 0..effects::BATCHES {
            if !matches!(with_controls(|io| io.lcd.draw_batch()), Ok(true)) {
                break;
            }
        }
        // Never catch up with a busy loop. Idle needs time to service IWDG.
        let elapsed = tick_count().wrapping_sub(start);
        delay_ticks(PERIOD.saturating_sub(elapsed).max(2));
    }
}

#[cfg(feature = "shell")]
pub(super) fn lcd_command(action: &str, out: &mut dyn core::fmt::Write) {
    let result = with_controls(|io| {
        let lcd = &mut io.lcd;
        if !lcd.online && action != "reset" {
            return Err(HalError::NotAttached);
        }
        match action {
            "" => {}
            "on" => lcd.backlight.set_high(),
            "off" => lcd.backlight.set_low(),
            "fx on" if !lcd.worker => return Err(HalError::Unsupported),
            "fx on" => lcd.animation.enabled = true,
            "fx off" => lcd.animation.enabled = false,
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
        Ok((
            lcd.backlight.is_set_high(),
            lcd.mode,
            lcd.animation.enabled,
            lcd.animation.frames,
        ))
    });
    match result {
        Ok((lit, mode, enabled, frames)) => {
            let state = if lit { "on" } else { "off" };
            let fx = if !enabled {
                "off"
            } else if lit {
                "on"
            } else {
                "paused"
            };
            let _ = writeln!(
                out,
                "TFT 480x320 RGB565 backlight={} MADCTL={:#04x} fx={} frames={}",
                state, mode, fx, frames
            );
        }
        Err(HalError::InvalidChannel) => {
            let _ = writeln!(
                out,
                "Usage: board lcd [on|off|fx on|fx off|mirror|flip|reset]"
            );
        }
        Err(HalError::Busy) => {
            let _ = writeln!(out, "TFT busy");
        }
        Err(HalError::Unsupported) if action == "fx on" => {
            let _ = writeln!(
                out,
                "TFT effects unavailable (requires 72 MHz and a task slot)"
            );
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
            // The default Cortex-M heap is 6 KiB, already shared by the
            // shell and demo tasks. Keep this stack out of the allocator.
            stack: singleton!(: [u8; 2048] = [0; 2048]),
            worker: false,
            animation: effects::Animation::default(),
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
