//! Single regular conversion on PF8 / ADC3_IN6 on STM32F103 high-density
//! devices. The Puzhong F103-Z400 uses this pin for its LS1 photoresistor.

use super::Stm32Clock;
use gienah_hal::HalError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Register {
    Sr = 0x00,
    Cr1 = 0x04,
    Cr2 = 0x08,
    Smpr2 = 0x10,
    Sqr1 = 0x2c,
    Sqr2 = 0x30,
    Sqr3 = 0x34,
    Dr = 0x4c,
}

const CHANNEL: u32 = 6;
const EOC: u32 = 1 << 1;
const ADON: u32 = 1;
const CAL: u32 = 1 << 2;
const RSTCAL: u32 = 1 << 3;
const EXTSEL_SWSTART: u32 = 7 << 17;
const EXTTRIG: u32 = 1 << 20;
const SWSTART: u32 = 1 << 22;
const CR2_ON: u32 = ADON | EXTSEL_SWSTART | EXTTRIG;

#[derive(Clone, Copy)]
struct Timing {
    settle_cycles: u32,
    polls: u32,
}

impl Timing {
    fn new(clock: Stm32Clock, adcpre: u8) -> Result<Self, HalError> {
        if adcpre > 3 || clock.sysclk_hz > 72_000_000 || clock.pclk2_hz > clock.sysclk_hz {
            return Err(HalError::Unsupported);
        }

        // The RCC ADCPRE bits apply to all ADCs. Preserve the already
        // selected divisor instead of changing ADC1's sampling clock.
        let divisor = 2 * (u32::from(adcpre) + 1);
        if !(600_000 * divisor..=14_000_000 * divisor).contains(&clock.pclk2_hz) {
            return Err(HalError::Unsupported);
        }
        let adc_hz = clock.pclk2_hz / divisor;

        // Datasheet table 59: ADC stabilization up to 1 us, calibration
        // takes 83 ADC cycles and the longest conversion takes 252 cycles.
        // Allow at least 10 us and two ADC clocks before calibration, and
        // budget at least 1024 ADC cycles for every polled operation.
        Ok(Self {
            settle_cycles: clock.sysclk_hz.div_ceil(100_000),
            polls: clock.sysclk_hz.div_ceil(adc_hz) * 1024,
        })
    }
}

// The driver uses the same register sequence on silicon and in the unit
// tests. Only the hardware implementation performs volatile MMIO.
trait Registers {
    fn reset(&mut self) -> Result<(), HalError>;
    fn read(&mut self, reg: Register) -> u32;
    fn write(&mut self, reg: Register, value: u32);
    fn settle(&mut self, cycles: u32);
}

struct Converter<R> {
    regs: R,
    timing: Timing,
    initialized: bool,
}

impl<R: Registers> Converter<R> {
    fn new(regs: R, timing: Timing) -> Self {
        Self {
            regs,
            timing,
            initialized: false,
        }
    }

    fn wait(&mut self, reg: Register, mask: u32, expected: u32) -> Result<(), HalError> {
        for _ in 0..self.timing.polls {
            if self.regs.read(reg) & mask == expected {
                return Ok(());
            }
        }
        Err(HalError::Timeout)
    }

    fn stop(&mut self) {
        self.regs.write(Register::Cr2, 0);
        self.regs.write(Register::Sr, 0);
        self.initialized = false;
    }

    fn initialize(&mut self) -> Result<(), HalError> {
        self.regs.reset()?;
        self.regs.write(Register::Cr1, 0); // independent, scan/interrupts off
        self.regs.write(Register::Smpr2, 7 << (3 * CHANNEL)); // SMP6: 239.5 cycles
        self.regs.write(Register::Sqr1, 0); // one regular conversion
        self.regs.write(Register::Sqr2, 0);
        self.regs.write(Register::Sqr3, CHANNEL);
        self.regs.write(Register::Sr, 0);
        self.regs.write(Register::Cr2, CR2_ON); // right-aligned, single, SW trigger
                                                // An emulated/missing ADC may ignore all writes. Fail immediately if
                                                // the control bits cannot be latched instead of reporting a raw zero.
        if self.regs.read(Register::Cr2) & CR2_ON != CR2_ON {
            self.stop();
            return Err(HalError::Unsupported);
        }
        self.regs.settle(self.timing.settle_cycles);
        for bit in [RSTCAL, CAL] {
            self.regs.write(Register::Cr2, CR2_ON | bit);
            if let Err(error) = self.wait(Register::Cr2, bit, 0) {
                self.stop();
                return Err(error);
            }
        }
        self.initialized = true;
        Ok(())
    }

    fn read_raw(&mut self) -> Result<u16, HalError> {
        if !self.initialized {
            self.initialize()?;
        }
        // Do not return a stale completion if a previous conversion timed
        // out. Reading DR also clears EOC when a fresh sample is consumed.
        self.regs.write(Register::Sr, 0);
        self.regs.write(Register::Cr2, CR2_ON | SWSTART);
        if let Err(error) = self.wait(Register::Sr, EOC, EOC) {
            self.stop();
            return Err(error);
        }
        Ok((self.regs.read(Register::Dr) & 0x0fff) as u16)
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hardware {
    use super::*;
    use crate::{config_crl_crh, reg_read, reg_write, stm32f1xx_hal::pac, GpioPort};

    struct Hardware {
        _adc: pac::ADC3,
    }

    impl Registers for Hardware {
        fn reset(&mut self) -> Result<(), HalError> {
            // The ADC3 token belongs to this driver. Clock/reset registers
            // and GPIOF configuration are shared with other peripherals.
            let rcc = unsafe { &*pac::RCC::ptr() };
            cortex_m::interrupt::free(|_| {
                if rcc.apb2enr().read().adc3en().bit_is_clear() {
                    return Err(HalError::Unsupported);
                }
                rcc.apb2rstr().modify(|_, w| w.adc3rst().set_bit());
                let _ = rcc.apb2rstr().read();
                rcc.apb2rstr().modify(|_, w| w.adc3rst().clear_bit());
                let _ = rcc.apb2rstr().read();
                Ok(())
            })
        }

        fn read(&mut self, reg: Register) -> u32 {
            // SAFETY: all Register offsets belong to the owned ADC3.
            unsafe { reg_read(pac::ADC3::ptr() as usize + reg as usize) }
        }

        fn write(&mut self, reg: Register, value: u32) {
            // SAFETY: the private converter writes only writable ADC3
            // registers, and owns this peripheral for its lifetime.
            unsafe { reg_write(pac::ADC3::ptr() as usize + reg as usize, value) }
        }

        fn settle(&mut self, cycles: u32) {
            cortex_m::asm::delay(cycles);
        }
    }

    /// ADC3 light sensor on PF8. The board must reserve PF8 exclusively for
    /// analog input and keep the supplied clock plan constant.
    pub struct Stm32Adc3Light {
        converter: Converter<Hardware>,
    }

    impl Stm32Adc3Light {
        /// Initialize and calibrate ADC3 using the existing RCC prescaler.
        /// A missing ADC3 or invalid clock plan is unsupported. Calibration
        /// has a finite timeout, including on the pre-scheduler boot path.
        pub fn new(adc: pac::ADC3, clock: Stm32Clock) -> Result<Self, HalError> {
            let rcc = unsafe { &*pac::RCC::ptr() };
            let timing = cortex_m::interrupt::free(|_| {
                let timing = Timing::new(clock, rcc.cfgr().read().adcpre().bits())?;
                rcc.apb2enr()
                    .modify(|_, w| w.iopfen().set_bit().adc3en().set_bit());
                let enabled = rcc.apb2enr().read();
                if enabled.iopfen().bit_is_clear() || enabled.adc3en().bit_is_clear() {
                    return Err(HalError::Unsupported);
                }
                // PF8 is between the FSMC address groups on GPIOF. Modify
                // only its CRH nibble and leave the memory bus pins intact.
                unsafe { config_crl_crh(GpioPort::F, 8, 0) };
                if unsafe { reg_read(GpioPort::F.base() + 0x04) } & 0xf != 0 {
                    return Err(HalError::Unsupported);
                }
                Ok(timing)
            })?;

            let mut converter = Converter::new(Hardware { _adc: adc }, timing);
            converter.initialize()?;
            Ok(Self { converter })
        }

        /// One fresh 12-bit sample, with no scaling or artificial averaging.
        /// A failed conversion powers ADC3 down. The next call attempts an
        /// ADC3-only reset and recalibration before taking a new conversion.
        pub fn read_raw(&mut self) -> Result<u16, HalError> {
            self.converter.read_raw()
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::Stm32Adc3Light;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        Missing,
        ResetCalibration,
        Calibration,
        Conversion,
    }

    struct Model {
        regs: [u32; 20],
        fault: Fault,
        resets: usize,
        settled: bool,
        started: usize,
        polls: u32,
        sample: u32,
    }

    impl Model {
        fn new(fault: Fault) -> Self {
            Self {
                regs: [0; 20],
                fault,
                resets: 0,
                settled: false,
                started: 0,
                polls: 0,
                sample: 0xabc,
            }
        }

        fn slot(&self, reg: Register) -> u32 {
            self.regs[reg as usize / 4]
        }

        fn set(&mut self, reg: Register, value: u32) {
            self.regs[reg as usize / 4] = value;
        }
    }

    impl Registers for Model {
        fn reset(&mut self) -> Result<(), HalError> {
            self.regs.fill(0);
            self.resets += 1;
            self.settled = false;
            Ok(())
        }

        fn read(&mut self, reg: Register) -> u32 {
            match reg {
                Register::Cr2 => {
                    let value = self.slot(reg);
                    self.polls += 1;
                    if value & RSTCAL != 0 && self.fault != Fault::ResetCalibration {
                        self.set(reg, value & !RSTCAL);
                    }
                    if value & CAL != 0 && self.fault != Fault::Calibration {
                        self.set(reg, value & !CAL);
                    }
                }
                Register::Sr if self.slot(Register::Cr2) & SWSTART != 0 => {
                    self.polls += 1;
                    if self.fault != Fault::Conversion {
                        self.set(Register::Dr, self.sample);
                        self.set(Register::Cr2, CR2_ON);
                        self.set(Register::Sr, EOC);
                    }
                }
                Register::Dr => {
                    assert_ne!(self.slot(Register::Sr) & EOC, 0);
                    self.set(Register::Sr, 0); // DR read clears EOC
                }
                _ => {}
            }
            self.slot(reg)
        }

        fn write(&mut self, reg: Register, value: u32) {
            assert_ne!(reg, Register::Dr);
            if self.fault == Fault::Missing {
                return;
            }
            if reg == Register::Cr2 && value & (RSTCAL | CAL) != 0 {
                assert!(self.settled);
            }
            if reg == Register::Cr2 && value & SWSTART != 0 {
                assert_eq!(value, CR2_ON | SWSTART);
                assert_eq!(self.slot(Register::Cr2), CR2_ON);
                assert_eq!(self.slot(Register::Cr1), 0);
                assert_eq!(self.slot(Register::Smpr2), 7 << 18);
                assert_eq!(self.slot(Register::Sqr1), 0);
                assert_eq!(self.slot(Register::Sqr2), 0);
                assert_eq!(self.slot(Register::Sqr3), 6);
                assert_eq!(self.slot(Register::Sr), 0);
                self.started += 1;
            }
            self.set(reg, value);
        }

        fn settle(&mut self, cycles: u32) {
            assert!(cycles >= 10);
            self.settled = true;
        }
    }

    fn fixture(fault: Fault) -> Converter<Model> {
        Converter::new(
            Model::new(fault),
            Timing::new(Stm32Clock::PLL72, 2).unwrap(),
        )
    }

    #[test]
    fn shared_clock_divisors_match_board_plans_and_reject_bad_frequency() {
        let pll = Timing::new(Stm32Clock::PLL72, 2).unwrap();
        let hsi = Timing::new(Stm32Clock::HSI, 0).unwrap();
        assert_eq!((pll.settle_cycles, pll.polls), (720, 6144));
        assert_eq!((hsi.settle_cycles, hsi.polls), (80, 2048));
        assert!(Timing::new(Stm32Clock::PLL72, 0).is_err());
        assert!(Timing::new(Stm32Clock::PLL72, 1).is_err());
        assert!(Timing::new(Stm32Clock::PLL72, 3).is_ok());
        assert!(Timing::new(Stm32Clock::HSI, 4).is_err());
        let mut bad = Stm32Clock::HSI;
        bad.pclk2_hz = 0;
        assert!(Timing::new(bad, 0).is_err());
    }

    #[test]
    fn initializes_channel_six_and_returns_fresh_12_bit_data() {
        let mut adc = fixture(Fault::None);
        adc.initialize().unwrap();
        assert_eq!(adc.regs.resets, 1);
        assert_eq!(adc.read_raw(), Ok(0xabc));
        adc.regs.sample = 0x1fff;
        assert_eq!(adc.read_raw(), Ok(4095));
        adc.regs.sample = 0;
        assert_eq!(adc.read_raw(), Ok(0));
        assert_eq!(adc.regs.started, 3);
        assert_eq!(adc.regs.resets, 1);
        assert_eq!(adc.regs.slot(Register::Sr), 0);
    }

    #[test]
    fn detects_missing_adc_and_times_out_both_calibration_phases() {
        let mut missing = fixture(Fault::Missing);
        assert_eq!(missing.initialize(), Err(HalError::Unsupported));
        assert!(!missing.initialized);
        assert_eq!(missing.regs.polls, 1);
        for fault in [Fault::ResetCalibration, Fault::Calibration] {
            let mut adc = fixture(fault);
            assert_eq!(adc.initialize(), Err(HalError::Timeout));
            assert!(!adc.initialized);
            assert!(adc.regs.polls <= adc.timing.polls + 2);
            assert_eq!(adc.regs.slot(Register::Cr2), 0);
            assert_eq!(adc.regs.started, 0);
        }
    }

    #[test]
    fn ignores_stale_completion_and_recalibrates_after_conversion_timeout() {
        let mut adc = fixture(Fault::None);
        adc.initialize().unwrap();
        adc.regs.set(Register::Sr, EOC);
        adc.regs.fault = Fault::Conversion;
        let before = adc.regs.polls;
        assert_eq!(adc.read_raw(), Err(HalError::Timeout));
        assert_eq!(adc.regs.polls - before, adc.timing.polls);
        assert!(!adc.initialized);
        assert_eq!(adc.regs.slot(Register::Cr2), 0);
        assert_eq!(adc.regs.slot(Register::Sr), 0);
        adc.regs.fault = Fault::None;
        adc.regs.sample = 123;
        assert_eq!(adc.read_raw(), Ok(123));
        assert_eq!(adc.regs.resets, 2);
    }
}
