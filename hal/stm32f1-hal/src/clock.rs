//! RM0008, RCC and Flash access. Both boot paths enter with reset clocks.
//! The vendor HAL waits indefinitely for HSE. Keep the console usable even
//! when the external oscillator is absent or the PLL fails to lock.

#[cfg(target_arch = "arm")]
use super::stm32f1xx_hal::pac;
use super::Stm32Clock;

impl Stm32Clock {
    /// The LM3S reset divider is 16 on a 200 MHz input.
    #[cfg(feature = "qemu")]
    pub const LM3S: Self = Self {
        sysclk_hz: 12_500_000,
        pclk1_hz: 12_500_000,
        pclk2_hz: 12_500_000,
    };

    pub const PLL72: Self = Self {
        sysclk_hz: 72_000_000,
        pclk1_hz: 36_000_000,
        pclk2_hz: 72_000_000,
    };

    pub const HSI: Self = Self {
        sysclk_hz: 8_000_000,
        pclk1_hz: 8_000_000,
        pclk2_hz: 8_000_000,
    };

    /// Configure a board with an 8 MHz HSE crystal, no AHB divider.
    #[cfg(target_arch = "arm")]
    pub fn from_8mhz_crystal(rcc: pac::RCC, flash: pac::FLASH) -> Self {
        fn ready(mut check: impl FnMut() -> bool) -> bool {
            (0..100_000).any(|_| check())
        }
        rcc.cr().modify(|_, w| w.hseon().set_bit());
        if ready(|| rcc.cr().read().hserdy().bit_is_set()) {
            // Program latency and prescalers *before* raising SYSCLK.
            flash.acr().write(|w| w.prftbe().set_bit().latency().ws2());
            rcc.cfgr().write(|w| {
                w.ppre1()
                    .div2()
                    .adcpre()
                    .div6()
                    .pllsrc()
                    .hse_div_prediv()
                    .pllxtpre()
                    .div1()
                    .pllmul()
                    .mul9()
            });
            rcc.cr().modify(|_, w| w.pllon().set_bit());
            if ready(|| rcc.cr().read().pllrdy().bit_is_set()) {
                rcc.cfgr().modify(|_, w| w.sw().pll());
                if ready(|| rcc.cfgr().read().sws().is_pll()) {
                    return Self::PLL72;
                }
            }
        }
        // Cancel a pending clock switch before changing the PLL or latency.
        rcc.cfgr().modify(|_, w| w.sw().hsi());
        assert!(ready(|| rcc.cfgr().read().sws().is_hsi()));
        rcc.cr().modify(|_, w| w.pllon().clear_bit());
        rcc.cfgr().reset();
        rcc.cr().modify(|_, w| w.hseon().clear_bit());
        flash.acr().write(|w| w.latency().ws0());
        Self::HSI
    }

    /// TIM2 runs at twice PCLK1 whenever APB1 has a non-unity prescaler.
    /// These board clock plans use HCLK = SYSCLK.
    pub const fn tim2_hz(self) -> u32 {
        if self.pclk1_hz == self.sysclk_hz {
            self.pclk1_hz
        } else {
            2 * self.pclk1_hz
        }
    }
}
