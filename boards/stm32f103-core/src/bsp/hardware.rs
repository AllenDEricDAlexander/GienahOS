use super::*;
use cortex_m::singleton;
use gienah_stm32f1_hal::stm32f1xx_hal::pac::{self, interrupt};
use gienah_stm32f1_hal::{
    BufferedUart1, Stm32Adc1, Stm32GpioBank, Stm32OpenDrainPin, Stm32Spi2, Stm32Tim2Pwm,
};

#[cfg(feature = "panel")]
#[path = "hardware_io.rs"]
mod hardware_io;
#[cfg(feature = "panel")]
pub use super::inputs::Inputs;
#[cfg(feature = "panel")]
pub use hardware_io::{Lights, Rtc, Touch};

pub type Pin = gienah_stm32f1_hal::Stm32GpioPin;
#[cfg(feature = "watchdog")]
pub type Watchdog = pac::IWDG;

#[cfg(feature = "tft-display")]
pub const TFT_BUS: &str = "FSMC NE4";

#[cfg(feature = "tft-display")]
pub struct Lcd {
    #[cfg(not(feature = "panel"))]
    fsmc: pac::FSMC,
    backlight: Pin,
    hclk: u32,
}

#[cfg(feature = "tft-display")]
impl tft::Panel for Lcd {
    fn show(
        &mut self,
        mode: u8,
        draw: impl FnOnce(&mut dyn FnMut(u16, u16)),
    ) -> Result<(), HalError> {
        // SAFETY: the FSMC lease excludes other bus clients. All bus pins
        // are excluded by header_pin.
        #[cfg(feature = "panel")]
        return super::extmem::with_fsmc(|fsmc| unsafe {
            gienah_stm32f1_hal::tft::show_ne4(fsmc, self.hclk, mode, draw)
        });
        #[cfg(not(feature = "panel"))]
        unsafe {
            gienah_stm32f1_hal::tft::show_ne4(&mut self.fsmc, self.hclk, mode, draw)
        }
    }

    fn update(&mut self, draw: impl FnOnce(&mut tft::Blit<'_>)) -> Result<(), HalError> {
        // SAFETY: the service updates only an initialized panel and the
        // shared FSMC lease prevents concurrent SRAM transactions.
        #[cfg(feature = "panel")]
        return super::extmem::with_fsmc(|fsmc| unsafe {
            gienah_stm32f1_hal::tft::update_ne4(fsmc, draw)
        });
        #[cfg(not(feature = "panel"))]
        unsafe {
            gienah_stm32f1_hal::tft::update_ne4(&mut self.fsmc, draw)
        }
    }

    fn backlight(&mut self, on: bool) {
        self.backlight.set_level(on);
    }
}

#[cfg(all(feature = "demo", not(feature = "tft-display")))]
static SRAM: SyncCell<Option<pac::FSMC>> = SyncCell::new(None);

#[cfg(all(feature = "demo", not(feature = "panel")))]
pub(super) fn sample_sram() -> Result<(), HalError> {
    fn check(fsmc: &mut pac::FSMC) -> Result<(), HalError> {
        F.require_clock()?;
        G.require_clock()?;
        let _lcd_cs = Pin::into_push_pull_output(G, 12, true);
        // SAFETY: the caller owns the FSMC, NE4 is inactive and SRAM is
        // outside the allocator and application linker regions.
        unsafe { gienah_stm32f1_hal::sram::check_sram_ne3(fsmc) }
    }
    #[cfg(feature = "tft-display")]
    return DISPLAY.with_panel(|panel| check(&mut panel.fsmc));
    #[cfg(not(feature = "tft-display"))]
    SRAM.try_with(|slot| check(slot.as_mut().ok_or(HalError::NotAttached)?))
        .unwrap_or(Err(HalError::Busy))
}

#[interrupt]
fn USART1() {
    BufferedUart1::on_interrupt();
}

#[cfg(all(feature = "panel-link", not(feature = "panel-gpio")))]
#[interrupt]
fn USART3() {
    gienah_stm32f1_hal::PanelUart::on_interrupt();
}

// Reserve DR1 and DR2 for the panel boot counter. The RTC driver owns the
// backup peripherals after platform initialization and does not use DRx.
// RM0008 6.4.1: these data registers survive system reset in the backup domain.
#[cfg(feature = "panel-link")]
fn link_boot_id(bkp: &pac::BKP, pwr: &pac::PWR) -> (u32, bool) {
    // SAFETY: initialization is single-threaded, RCC is already configured,
    // and only its APB1 backup peripheral gate bits are modified here.
    let rcc = unsafe { &*pac::RCC::ptr() };
    rcc.apb1enr()
        .modify(|_, w| w.bkpen().set_bit().pwren().set_bit());
    // Reduced targets can lack both backup registers and identification
    // memory. If their gates do not latch, avoid probing unmapped addresses.
    // The existing missing-backup warning and HELLO session floor still apply.
    let gates = rcc.apb1enr().read();
    if gates.bkpen().bit_is_clear() || gates.pwren().bit_is_clear() {
        return (1, false);
    }
    let previous = (bkp.dr2().read().bits() & 0xffff) << 16 | (bkp.dr1().read().bits() & 0xffff);
    let was_unlocked = pwr.cr().read().dbp().bit_is_set();
    if !was_unlocked {
        pwr.cr().modify(|_, w| w.dbp().set_bit());
        let _ = pwr.cr().read();
    }

    // SAFETY: RM0008's read-only 96-bit device identifier on STM32F103ZE.
    let uid = unsafe {
        core::ptr::read_volatile(0x1fff_f7e8 as *const u32)
            ^ core::ptr::read_volatile(0x1fff_f7ec as *const u32).rotate_left(13)
            ^ core::ptr::read_volatile(0x1fff_f7f0 as *const u32).rotate_left(23)
    };
    // Skip zero so all boot IDs remain valid. Writing the high word first
    // avoids a torn carry rolling back the counter if reset intervenes.
    let mut next = previous.wrapping_add(1);
    if uid ^ next == 0 {
        next = next.wrapping_add(1);
    }
    bkp.dr2().write(|w| unsafe { w.bits(next >> 16) });
    bkp.dr1().write(|w| unsafe { w.bits(next & 0xffff) });
    let verified = (bkp.dr2().read().bits() & 0xffff) << 16 | (bkp.dr1().read().bits() & 0xffff);
    // RTCSEL=11 means HSE/128; the existing RTC driver leaves DBP unlocked
    // in that mode per RM0008. Preserve the same policy.
    if !was_unlocked && rcc.bdcr().read().bits() & (3 << 8) != 3 << 8 {
        pwr.cr().modify(|_, w| w.dbp().clear_bit());
    }
    // Still allow discovery when the backup write fails; the negotiated
    // session floor provides the additional stale-frame guard in that case.
    (uid ^ next, verified == next)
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

// The Z400 uses three active-low buttons and one active-high wake button.
// The original V1.3 map has an active-high KEY0 shared with BOOT0.
#[cfg(feature = "panel")]
pub struct Keys([Pin; 4]);

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Keys for Keys {
    fn pressed(&self) -> u8 {
        u8::from(self.0[0].is_low())
            | (u8::from(self.0[1].is_low()) << 1)
            | (u8::from(self.0[2].is_low()) << 2)
            | (u8::from(self.0[3].is_high()) << 3)
    }
}

#[cfg(feature = "panel")]
pub struct Light(Result<gienah_stm32f1_hal::Stm32Adc3Light, HalError>);

#[cfg(feature = "panel")]
impl gienah_panel::sensing::Light for Light {
    fn read_raw(&mut self) -> Result<u16, HalError> {
        match &mut self.0 {
            Ok(adc) => adc.read_raw(),
            Err(error) => Err(*error),
        }
    }
}

#[cfg(feature = "panel")]
pub struct Signals {
    led: Pin,
    buzzer: Pin,
}

#[cfg(feature = "panel")]
impl gienah_panel::tasks::Signals for Signals {
    fn write(&mut self, led: bool, buzzer: bool) {
        // PB5 sinks DS0. PB8 drives the active buzzer through Q2. One BSRR
        // write applies both levels without disturbing I2C or the backlight.
        self.led
            .set_pair(!led, &mut self.buzzer, buzzer)
            .expect("panel outputs on GPIOB");
    }
}

pub(super) fn init() -> (Board, Controls) {
    let dp = pac::Peripherals::take().unwrap();
    let reset = reset_reason(&dp.RCC);
    // Keep U3 deselected while the clocks and SPI pins change.
    let cs = Pin::into_push_pull_output(B, 12, true);
    let clock = Stm32Clock::from_8mhz_crystal(dp.RCC, dp.FLASH);
    #[cfg(feature = "panel")]
    let (sd_dma, _link_dma) = gienah_stm32f1_hal::dma2::split(dp.DMA2);
    let source = if clock.sysclk_hz == 72_000_000 {
        "HSE/PLL"
    } else {
        "HSI fallback"
    };
    let console =
        singleton!(: BufferedUart1 = BufferedUart1::init(dp.USART1, clock.pclk2_hz, BAUD)).unwrap();
    #[cfg(not(feature = "panel"))]
    let led0 = ActiveLowLed(Pin::into_push_pull_output(B, 5, true));
    let controls = Controls {
        led1: ActiveLowLed(Pin::into_push_pull_output(E, 5, true)),
        #[cfg(not(feature = "panel"))]
        key0: Pin::into_pull_down_input(E, 4),
        #[cfg(not(feature = "panel"))]
        key_up: Pin::into_pull_down_input(A, 0),
    };
    #[cfg(all(feature = "demo", not(feature = "tft-display")))]
    SRAM.try_with(|slot| *slot = Some(dp.FSMC)).expect("SRAM");
    #[cfg(feature = "panel")]
    super::extmem::init(dp.FSMC);

    let gpio = singleton!(: Stm32GpioBank = Stm32GpioBank::with_filter(header_pin)).unwrap();
    let pwm = singleton!(: Stm32Tim2Pwm = Stm32Tim2Pwm::new(clock.tim2_hz())).unwrap();
    let adc = singleton!(: Stm32Adc1 = Stm32Adc1::new()).unwrap();
    device::register_gpio_named("gpio0", "stm32-gpio(PA..PG)", gpio).expect("GPIO");
    device::register_pwm_named("pwm0", "stm32-tim2-pwm(PA1..3)", pwm).expect("PWM");
    device::register_adc_named("adc0", "stm32-adc1-12bit(3.3V nominal)", adc).expect("ADC");

    #[cfg(feature = "panel-link")]
    let (link_boot, link_boot_saved) = link_boot_id(&dp.BKP, &dp.PWR);
    #[cfg(feature = "panel")]
    let pins = panel::Pins {
        #[cfg(feature = "panel-link")]
        link_boot,
        #[cfg(feature = "panel-link")]
        link_boot_saved,
        #[cfg(all(feature = "panel-link", not(feature = "panel-gpio")))]
        link_uart: gienah_stm32f1_hal::PanelUart::init(dp.USART3, clock.pclk1_hz),
        #[cfg(feature = "panel-gpio")]
        link_uart: gienah_stm32f1_hal::PanelUart::init(
            dp.TIM8,
            dp.TIM6,
            _link_dma,
            clock,
            super::LINK_PINS,
        ),
        peripherals: gienah_panel::peripherals::Ports {
            clock: Rtc(gienah_stm32f1_hal::rtc::Stm32Rtc::new(
                dp.RTC, dp.BKP, dp.PWR,
            )),
            inputs: Inputs::new(clock, device::find("adc0").expect("ADC1")),
            touch: Touch::new(clock),
            lights: Lights::new(dp.TIM1, dp.DMA1, clock),
        },
        light: Light(gienah_stm32f1_hal::Stm32Adc3Light::new(dp.ADC3, clock)),
        signals: Signals {
            buzzer: Pin::into_push_pull_output(B, 8, false),
            led: Pin::into_push_pull_output(B, 5, true),
        },
        keys: Keys([
            Pin::into_input(E, 4, true),
            Pin::into_input(E, 3, true),
            Pin::into_input(E, 2, true),
            Pin::into_pull_down_input(A, 0),
        ]),
    };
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
    #[cfg(feature = "panel")]
    super::tf::attach(dp.SDIO, sd_dma, clock).expect("TF shell");
    let board = Board {
        clock,
        source,
        reset,
        console,
        #[cfg(not(feature = "panel"))]
        led0,
        #[cfg(feature = "panel")]
        pins,
        #[cfg(feature = "tft-display")]
        lcd: Lcd {
            #[cfg(not(feature = "panel"))]
            fsmc: dp.FSMC,
            backlight: Pin::into_push_pull_output(B, 0, false),
            hclk: clock.sysclk_hz,
        },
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
