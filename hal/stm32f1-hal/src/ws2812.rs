//! WS2812 GRB output on PA8 (TIM1_CH1, TIM1_UP → DMA1 channel 5).
//! DMA feeds the compare preload at every update, so other OS tasks can
//! continue running during a frame. The data line is low between frames.

use crate::Stm32Clock;
use gienah_hal::HalError;

const PIXELS: usize = 25;
const DATA_SLOTS: usize = PIXELS * 24;
// Allow >300 us of reset low even accounting for the compare preload.
const RESET_SLOTS: usize = 260;
pub const BUFFER_LEN: usize = RESET_SLOTS + DATA_SLOTS + RESET_SLOTS;

fn transfer_expired(started: u32, now: u32, timeout_cycles: u32) -> bool {
    now.wrapping_sub(started) >= timeout_cycles
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Timing {
    period: u16,
    zero: u16,
    one: u16,
}

impl Timing {
    fn from_clock(clock: Stm32Clock) -> Result<Self, HalError> {
        let hz = if clock.pclk2_hz == clock.sysclk_hz {
            clock.pclk2_hz
        } else {
            clock.pclk2_hz.saturating_mul(2)
        };
        if !(8_000_000..=72_000_000).contains(&hz) {
            return Err(HalError::Unsupported);
        }
        let ticks = |ns: u64| ((u64::from(hz) * ns + 500_000_000) / 1_000_000_000) as u16;
        Ok(Self {
            period: ticks(1250),
            zero: ticks(350),
            one: ticks(840),
        })
    }

    fn encode(self, pixels: &[[u8; 3]; PIXELS], buf: &mut [u16; BUFFER_LEN]) {
        buf[..RESET_SLOTS].fill(0);
        let mut index = RESET_SLOTS;
        for &[r, g, b] in pixels {
            for byte in [g, r, b] {
                for bit in (0..8).rev() {
                    buf[index] = if byte & (1 << bit) != 0 {
                        self.one
                    } else {
                        self.zero
                    };
                    index += 1;
                }
            }
        }
        buf[index..].fill(0);
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::*;
    use crate::stm32f1xx_hal::pac;
    use crate::{config_crl_crh, reg_read, reg_write, GpioPort, GPIOA_BASE, RCC_APB2ENR};
    use core::sync::atomic::{compiler_fence, Ordering};

    // RM0008, DMA1 request mapping and TIM1 register maps.
    const RCC_AHBENR: usize = 0x4002_1014;
    const RCC_APB2RSTR: usize = 0x4002_100c;
    const AFIO_MAPR: usize = 0x4001_0004;
    const DEMCR: usize = 0xe000_edfc;
    const DWT_CTRL: usize = 0xe000_1000;
    const TIM1: usize = 0x4001_2c00;
    const CR1: usize = TIM1;
    const DIER: usize = TIM1 + 0x0c;
    const SR: usize = TIM1 + 0x10;
    const EGR: usize = TIM1 + 0x14;
    const CCMR1: usize = TIM1 + 0x18;
    const CCER: usize = TIM1 + 0x20;
    const PSC: usize = TIM1 + 0x28;
    const ARR: usize = TIM1 + 0x2c;
    const RCR: usize = TIM1 + 0x30;
    const CCR1: usize = TIM1 + 0x34;
    const BDTR: usize = TIM1 + 0x44;

    const DMA1: usize = 0x4002_0000;
    const DMA_ISR: usize = DMA1;
    const DMA_IFCR: usize = DMA1 + 0x04;
    const DMA_CCR5: usize = DMA1 + 0x58;
    const DMA_CNDTR5: usize = DMA1 + 0x5c;
    const DMA_CPAR5: usize = DMA1 + 0x60;
    const DMA_CMAR5: usize = DMA1 + 0x64;
    const DMA_FLAGS5: u32 = 0xf << 16;
    const DMA_TCIF5: u32 = 1 << 17;
    const DMA_TEIF5: u32 = 1 << 19;
    // Very high priority, halfword memory/peripheral, memory increment,
    // memory-to-peripheral direction. Normal mode, no interrupt.
    const DMA_CONFIG: u32 = (3 << 12) | (1 << 10) | (1 << 8) | (1 << 7) | (1 << 4);
    const TIMER_CONFIG: u32 = (1 << 7) | (1 << 2); // ARPE | URS
    const TIM1_ENABLE: u32 = 1 << 11;

    pub struct Stm32Ws2812 {
        _timer: pac::TIM1,
        _dma: pac::DMA1,
        buf: &'static mut [u16; BUFFER_LEN],
        timing: Timing,
        active: bool,
        started: u32,
        timeout_cycles: u32,
    }

    impl Stm32Ws2812 {
        pub fn new(
            timer: pac::TIM1,
            dma: pac::DMA1,
            clock: Stm32Clock,
            buf: &'static mut [u16; BUFFER_LEN],
        ) -> Result<Self, HalError> {
            let timing = Timing::from_clock(clock)?;
            unsafe {
                // The Cortex-M3 cycle counter supplies a bounded timeout
                // independently of TIM1. Keep any existing count intact.
                reg_write(DEMCR, reg_read(DEMCR) | (1 << 24)); // TRCENA
                let dwt = reg_read(DWT_CTRL);
                if dwt & (1 << 25) != 0 {
                    return Err(HalError::Unsupported); // NOCYCCNT
                }
                reg_write(DWT_CTRL, dwt | 1); // CYCCNTENA
                if reg_read(DWT_CTRL) & 1 == 0 {
                    return Err(HalError::Unsupported);
                }

                reg_write(RCC_AHBENR, reg_read(RCC_AHBENR) | 1); // DMA1
                let _ = reg_read(RCC_AHBENR);
                reg_write(
                    RCC_APB2ENR,
                    reg_read(RCC_APB2ENR) | TIM1_ENABLE | 1 | (1 << 2),
                );
                let _ = reg_read(RCC_APB2ENR);
                // PA8 is the channel 1 pin with default/partial remapping.
                // A full remap selects PE9. Preserve the existing SWJ config.
                if (reg_read(AFIO_MAPR) >> 6) & 3 > 1 {
                    return Err(HalError::Unsupported);
                }
                reg_write(GPIOA_BASE + 0x10, 1 << (8 + 16)); // PA8 low
                config_crl_crh(GpioPort::A, 8, 0b0011); // GPIO push-pull

                reg_write(RCC_APB2RSTR, reg_read(RCC_APB2RSTR) | TIM1_ENABLE);
                reg_write(RCC_APB2RSTR, reg_read(RCC_APB2RSTR) & !TIM1_ENABLE);
                reg_write(DMA_CCR5, 0);
                reg_write(DMA_IFCR, DMA_FLAGS5);
                reg_write(CR1, TIMER_CONFIG);
                reg_write(PSC, 0);
                reg_write(ARR, u32::from(timing.period - 1));
                reg_write(RCR, 0);
                reg_write(CCMR1, (6 << 4) | (1 << 3)); // PWM mode 1, OC1PE
                reg_write(CCR1, 0);
                reg_write(EGR, 1); // UG: load PSC, ARR and CCR1
                reg_write(SR, 0);
                reg_write(CCER, 1); // CC1E, active-high
                reg_write(BDTR, 1 << 15); // MOE
                config_crl_crh(GpioPort::A, 8, 0b1011); // AF push-pull
            }
            Ok(Self {
                _timer: timer,
                _dma: dma,
                buf,
                timing,
                active: false,
                started: 0,
                // The 1120-slot frame takes 1.4 ms at 800 kHz.
                timeout_cycles: clock.sysclk_hz / 100,
            })
        }

        /// Start one asynchronous GRB frame from 25 logical RGB colors.
        /// A caller may retry later if the preceding frame is still busy.
        pub fn show(&mut self, pixels: &[[u8; 3]; PIXELS]) -> Result<(), HalError> {
            if self.active {
                let flags = unsafe { reg_read(DMA_ISR) };
                if flags & DMA_TEIF5 != 0 {
                    self.stop();
                    return Err(HalError::ProtocolError);
                }
                if flags & DMA_TCIF5 == 0 {
                    if transfer_expired(
                        self.started,
                        cortex_m::peripheral::DWT::cycle_count(),
                        self.timeout_cycles,
                    ) {
                        self.stop();
                        return Err(HalError::Timeout);
                    }
                    return Err(HalError::Busy);
                }
                self.stop();
            }

            self.timing.encode(pixels, self.buf);
            // Publish the SRAM buffer before making it visible to DMA.
            compiler_fence(Ordering::Release);
            cortex_m::asm::dmb();
            self.started = cortex_m::peripheral::DWT::cycle_count();
            unsafe {
                reg_write(DMA_CPAR5, CCR1 as u32);
                reg_write(DMA_CMAR5, self.buf.as_ptr() as u32);
                reg_write(DMA_CNDTR5, BUFFER_LEN as u32);
                reg_write(DMA_IFCR, DMA_FLAGS5);
                reg_write(DMA_CCR5, DMA_CONFIG | 1);
                reg_write(DIER, 1 << 8); // UDE
                reg_write(CR1, TIMER_CONFIG | 1); // CEN
            }
            self.active = true;
            Ok(())
        }

        fn stop(&mut self) {
            unsafe {
                reg_write(DIER, 0);
                reg_write(CR1, TIMER_CONFIG);
                reg_write(DMA_CCR5, 0);
                reg_write(DMA_IFCR, DMA_FLAGS5);
                // With CEN clear, force the active compare to zero and leave
                // PA8 driven low using the existing AF configuration.
                reg_write(CCR1, 0);
                reg_write(EGR, 1);
                reg_write(SR, 0);
            }
            cortex_m::asm::dmb();
            compiler_fence(Ordering::Acquire);
            self.active = false;
        }
    }

    impl Drop for Stm32Ws2812 {
        fn drop(&mut self) {
            self.stop();
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::Stm32Ws2812;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_counts_for_supported_board_clocks() {
        for (clock, period, zero, one) in
            [(Stm32Clock::PLL72, 90, 25, 60), (Stm32Clock::HSI, 10, 3, 7)]
        {
            let timing = Timing::from_clock(clock).unwrap();
            assert_eq!(timing, Timing { period, zero, one });
            assert!(timing.zero < timing.one && timing.one < timing.period);
            let low_ns = (RESET_SLOTS as u64 - 2) * u64::from(period) * 1_000_000_000
                / u64::from(clock.pclk2_hz);
            assert!(low_ns >= 300_000);
        }
    }

    #[test]
    fn waveform_encodes_grb_msb_first_with_reset_guards() {
        let timing = Timing::from_clock(Stm32Clock::PLL72).unwrap();
        let mut pixels = [[0; 3]; PIXELS];
        pixels[0] = [0x01, 0x80, 0xa5];
        pixels[24] = [0xff; 3];
        let mut buf = [u16::MAX; BUFFER_LEN];
        timing.encode(&pixels, &mut buf);
        assert!(buf[..RESET_SLOTS].iter().all(|&slot| slot == 0));
        let data = &buf[RESET_SLOTS..RESET_SLOTS + DATA_SLOTS];
        let z = timing.zero;
        let o = timing.one;
        assert_eq!(
            &data[..24],
            &[o, z, z, z, z, z, z, z, z, z, z, z, z, z, z, o, o, z, o, z, z, o, z, o]
        );
        assert!(data[24..24 * 24].iter().all(|&slot| slot == z));
        assert!(data[24 * 24..].iter().all(|&slot| slot == o));
        assert!(buf[RESET_SLOTS + DATA_SLOTS..]
            .iter()
            .all(|&slot| slot == 0));
    }

    #[test]
    fn timeout_survives_cycle_counter_wrap() {
        let start = u32::MAX - 100;
        assert!(!transfer_expired(start, 98, 200));
        assert!(transfer_expired(start, 99, 200));
        assert!(transfer_expired(start, 100, 200));
    }
}
