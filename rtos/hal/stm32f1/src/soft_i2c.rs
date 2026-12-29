//! Preemption-safe 2 MHz open-drain software bit-banged I2C master on PB8 (SCL) / PB9 (SDA).
//!
//! Matches the official YB-BST01 `User/I2C.c` physical layer (`GPIO_Mode_Out_OD`,
//! `GPIO_Speed_2MHz`) while adding bounded DWT deadlines, slave clock-stretching
//! checks, and stuck-bus recovery. Because the master drives every SCL edge in
//! thread mode with interrupts enabled, higher-priority RTOS preemption simply
//! pauses SCL mid-bit—never clocking an extra byte out of the MPU6050 DMP FIFO
//! and avoiding STM32F103 hardware `I2C1` `SR2.BUSY` / `ARLO` motor-EMI lockups.

use super::{config_crl_crh, reg_read, reg_write, GpioPort, Stm32Clock, RCC_APB1ENR, RCC_APB2ENR};
use cortex_m::peripheral::DWT;
use gienah_hal::{HalError, I2cBus};

const AFIO_MAPR: usize = 0x4001_0004;
const GPIOB: usize = 0x4001_0c00;
const GPIOB_IDR: usize = GPIOB + 0x08;
const GPIOB_BSRR: usize = GPIOB + 0x10;
const SCL: u32 = 1 << 8;
const SDA: u32 = 1 << 9;
const LOW_CYCLES_72MHZ: u32 = 72; // >= 1.3 µs SCL low width (with GPIO write overhead)
const HIGH_CYCLES_72MHZ: u32 = 44; // >= 0.6 µs SCL high width (with IDR sample overhead)
const MAX_TRANSFER_US: u32 = 4_000;

#[inline(never)]
fn i2c_half_bit_delay(cycles: u32) {
    let start = DWT::cycle_count();
    while DWT::cycle_count().wrapping_sub(start) < cycles {}
}

struct Deadline {
    started: u32,
    cycles: u32,
    remaining_polls: u32,
}

impl Deadline {
    fn new(clock: Stm32Clock, preemption_us: u32) -> Self {
        let cycles = clock.sysclk_hz / 1_000_000 * (MAX_TRANSFER_US + preemption_us);
        Self {
            started: DWT::cycle_count(),
            cycles,
            remaining_polls: cycles,
        }
    }

    #[inline]
    fn check(&mut self) -> Result<(), HalError> {
        if self.remaining_polls == 0 || DWT::cycle_count().wrapping_sub(self.started) >= self.cycles
        {
            return Err(HalError::Timeout);
        }
        self.remaining_polls -= 1;
        Ok(())
    }
}

pub struct SoftI2cPb8Pb9 {
    clock: Stm32Clock,
    preemption_us: u32,
}

impl SoftI2cPb8Pb9 {
    /// Configure PB8 (SCL) and PB9 (SDA) as 2 MHz general-purpose open-drain
    /// outputs with hardware `I2C1` unmapped from PB8/PB9.
    pub fn init(clock: Stm32Clock) -> Result<Self, HalError> {
        if clock.sysclk_hz != 72_000_000 {
            return Err(HalError::Unsupported);
        }
        unsafe {
            // Enable AFIO and GPIOB clocks; ensure hardware I2C1 is disabled and
            // unmapped from PB8/PB9 while preserving SWJ_CFG debug configuration.
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | 1 | (1 << 3));
            let _ = reg_read(RCC_APB2ENR);
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) & !(1 << 21));
            reg_write(AFIO_MAPR, reg_read(AFIO_MAPR) & !((7 << 24) | (1 << 1)));
            // Release both open-drain lines high before switching pin modes.
            reg_write(GPIOB_BSRR, SCL | SDA);
            // CNF=01 (General-purpose Open-Drain), MODE=10 (Output max 2 MHz).
            config_crl_crh(GpioPort::B, 8, 0b0110);
            config_crl_crh(GpioPort::B, 9, 0b0110);
        }
        Ok(Self {
            clock,
            preemption_us: 0,
        })
    }

    /// Account for one bounded higher-priority RTOS preemption inside a bus transfer.
    pub fn set_preemption_budget_us(&mut self, us: u32) {
        self.preemption_us = us.min(4_000);
    }

    #[inline]
    fn drive(pin: u32, high: bool) {
        unsafe { reg_write(GPIOB_BSRR, if high { pin } else { pin << 16 }) };
    }

    #[inline]
    fn line_high(pin: u32) -> bool {
        unsafe { reg_read(GPIOB_IDR) & pin != 0 }
    }

    fn wait_line(&self, d: &mut Deadline, pin: u32, high: bool) -> Result<(), HalError> {
        loop {
            if Self::line_high(pin) == high {
                return Ok(());
            }
            d.check()?;
        }
    }

    #[inline]
    fn delay_low(&self) {
        i2c_half_bit_delay(LOW_CYCLES_72MHZ);
    }

    #[inline]
    fn delay_high(&self) {
        i2c_half_bit_delay(HIGH_CYCLES_72MHZ);
    }

    /// Release a slave stranded mid-byte by clocking SCL up to 9 times until
    /// SDA floats high, followed by a clean START + STOP framing reset.
    pub fn recover_bus(&mut self) -> Result<(), HalError> {
        let mut d = Deadline::new(self.clock, self.preemption_us);
        unsafe {
            reg_write(GPIOB_BSRR, SCL | SDA);
            config_crl_crh(GpioPort::B, 8, 0b0110);
            config_crl_crh(GpioPort::B, 9, 0b0110);
        }
        self.delay_low();
        let result = (|| {
            self.wait_line(&mut d, SCL, true)?;
            for _ in 0..9 {
                if Self::line_high(SDA) {
                    break;
                }
                Self::drive(SCL, false);
                self.delay_low();
                self.delay_low();
                Self::drive(SCL, true);
                self.wait_line(&mut d, SCL, true)?;
                self.delay_high();
                self.delay_high();
            }
            self.wait_line(&mut d, SDA, true)?;
            // Synthesize START then STOP to reset slave state machines.
            Self::drive(SDA, false);
            self.delay_high();
            Self::drive(SCL, false);
            self.delay_low();
            Self::drive(SCL, true);
            self.wait_line(&mut d, SCL, true)?;
            self.delay_high();
            Self::drive(SDA, true);
            self.wait_line(&mut d, SDA, true)?;
            self.delay_high();
            Ok(())
        })();
        Self::drive(SCL | SDA, true);
        result
    }

    fn start(&self, d: &mut Deadline) -> Result<(), HalError> {
        Self::drive(SDA, true);
        self.delay_low();
        Self::drive(SCL, true);
        self.wait_line(d, SCL, true)?;
        self.delay_high();
        if !Self::line_high(SDA) {
            return Err(HalError::Busy);
        }
        Self::drive(SDA, false);
        self.wait_line(d, SDA, false)?;
        self.delay_high();
        Self::drive(SCL, false);
        self.delay_low();
        Ok(())
    }

    fn stop(&self, d: &mut Deadline) -> Result<(), HalError> {
        Self::drive(SCL, false);
        Self::drive(SDA, false);
        self.delay_low();
        Self::drive(SCL, true);
        let _ = self.wait_line(d, SCL, true);
        self.delay_high();
        Self::drive(SDA, true);
        self.wait_line(d, SDA, true)?;
        self.delay_high();
        Ok(())
    }

    fn force_release() {
        Self::drive(SCL, false);
        i2c_half_bit_delay(LOW_CYCLES_72MHZ);
        Self::drive(SDA, false);
        i2c_half_bit_delay(LOW_CYCLES_72MHZ);
        Self::drive(SCL, true);
        i2c_half_bit_delay(HIGH_CYCLES_72MHZ);
        Self::drive(SDA, true);
        i2c_half_bit_delay(HIGH_CYCLES_72MHZ);
    }

    fn write_byte(&self, d: &mut Deadline, byte: u8) -> Result<(), HalError> {
        d.check()?;
        for shift in (0..8).rev() {
            Self::drive(SDA, (byte >> shift) & 1 != 0);
            self.delay_low();
            Self::drive(SCL, true);
            self.wait_line(d, SCL, true)?;
            self.delay_high();
            Self::drive(SCL, false);
        }
        // 9th clock: release SDA and sample slave ACK (active low).
        Self::drive(SDA, true);
        self.delay_low();
        Self::drive(SCL, true);
        self.wait_line(d, SCL, true)?;
        let ack = !Self::line_high(SDA);
        self.delay_high();
        Self::drive(SCL, false);
        if ack {
            Ok(())
        } else {
            Err(HalError::BusNack)
        }
    }

    fn read_byte(&self, d: &mut Deadline, send_ack: bool) -> Result<u8, HalError> {
        d.check()?;
        Self::drive(SDA, true);
        let mut value = 0u8;
        for _ in 0..8 {
            self.delay_low();
            Self::drive(SCL, true);
            self.wait_line(d, SCL, true)?;
            value = (value << 1) | u8::from(Self::line_high(SDA));
            self.delay_high();
            Self::drive(SCL, false);
        }
        // 9th clock: drive master ACK (low) or NACK (high on final byte).
        Self::drive(SDA, !send_ack);
        self.delay_low();
        Self::drive(SCL, true);
        self.wait_line(d, SCL, true)?;
        self.delay_high();
        Self::drive(SCL, false);
        Self::drive(SDA, true);
        Ok(value)
    }

    fn transfer(&mut self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        if addr > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        let mut d = Deadline::new(self.clock, self.preemption_us);
        let result = (|| {
            if !wr.is_empty() || rd.is_empty() {
                self.start(&mut d)?;
                self.write_byte(&mut d, addr << 1)?;
                for &byte in wr {
                    self.write_byte(&mut d, byte)?;
                }
            }
            if !rd.is_empty() {
                self.start(&mut d)?; // START or repeated START while SCL is low
                self.write_byte(&mut d, (addr << 1) | 1)?;
                let last = rd.len() - 1;
                for (i, slot) in rd.iter_mut().enumerate() {
                    *slot = self.read_byte(&mut d, i < last)?;
                }
            }
            self.stop(&mut d)
        })();
        if result.is_err() {
            Self::force_release();
            if !Self::line_high(SDA) || !Self::line_high(SCL) {
                let _ = self.recover_bus();
            }
        }
        result
    }
}

impl I2cBus for SoftI2cPb8Pb9 {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        self.transfer(addr7, bytes, &mut [])
    }

    fn read(&mut self, addr7: u8, bytes: &mut [u8]) -> Result<(), HalError> {
        if bytes.is_empty() {
            return Err(HalError::InvalidChannel);
        }
        self.transfer(addr7, &[], bytes)
    }

    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        self.transfer(addr7, wr, rd)
    }
}
