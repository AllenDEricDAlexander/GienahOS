//! Bounded STM32F103 I2C1 master, remapped to PB8 (SCL) / PB9 (SDA).
//!
//! Owns the PAC I2C1 token and assumes exclusive board pin reservations.
//! No interrupts are masked while waiting for the bus. The short receive
//! tail sequences follow RM0008 (ADDR/ACK/STOP order). The DWT cycle counter
//! must have been enabled and checked by the board before initialization.

use super::{
    config_crl_crh, reg_read, reg_write, stm32f1xx_hal::pac, GpioPort, Stm32Clock, RCC_APB1ENR,
    RCC_APB2ENR,
};
use cortex_m::{interrupt, peripheral::DWT};
use gienah_hal::{HalError, I2cBus};

const BASE: usize = 0x4000_5400;
const CR1: usize = BASE;
const CR2: usize = BASE + 4;
const DR: usize = BASE + 0x10;
const SR1: usize = BASE + 0x14;
const SR2: usize = BASE + 0x18;
const CCR: usize = BASE + 0x1c;
const TRISE: usize = BASE + 0x20;
const APB1RSTR: usize = 0x4002_1010;
const MAPR: usize = 0x4001_0004;
const PE: u32 = 1;
const SWRST: u32 = 1 << 15;
const START: u32 = 1 << 8;
const STOP: u32 = 1 << 9;
const ACK: u32 = 1 << 10;
const POS: u32 = 1 << 11;
const SB: u32 = 1;
const ADDR: u32 = 1 << 1;
const BTF: u32 = 1 << 2;
const RXNE: u32 = 1 << 6;
const TXE: u32 = 1 << 7;
const AF: u32 = 1 << 10;
const ERRORS: u32 = (1 << 8) | (1 << 9) | AF | (1 << 11) | (1 << 14);
const BUSY: u32 = 1 << 1;
const MSL: u32 = 1;
const GPIOB: usize = 0x4001_0c00;
const SCL: u32 = 1 << 8;
const SDA: u32 = 1 << 9;
const MAX_TRANSFER_US: u32 = 1_500;

pub struct RemappedI2c1 {
    _i2c: pac::I2C1,
    clock: Stm32Clock,
    preemption_us: u32,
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

    fn check(&mut self) -> Result<(), HalError> {
        // DWT bounds the whole transfer. The finite poll count is a backup
        // if the counter unexpectedly stops, such as during a debug session.
        if self.remaining_polls == 0 || DWT::cycle_count().wrapping_sub(self.started) >= self.cycles
        {
            return Err(HalError::Timeout);
        }
        self.remaining_polls -= 1;
        Ok(())
    }

    fn flags(&mut self, mask: u32) -> Result<(), HalError> {
        loop {
            self.check()?;
            let sr = unsafe { reg_read(SR1) };
            if sr & ERRORS != 0 {
                return Err(if sr & AF != 0 {
                    HalError::BusNack
                } else if sr & (1 << 14) != 0 {
                    HalError::Timeout
                } else {
                    HalError::ProtocolError
                });
            }
            if sr & mask == mask {
                return Ok(());
            }
        }
    }

    fn idle(&mut self) -> Result<(), HalError> {
        loop {
            self.check()?;
            // No ADDR is pending while establishing a new transaction.
            let idle = unsafe { reg_read(SR2) & BUSY == 0 && reg_read(CR1) & STOP == 0 };
            if idle {
                return Ok(());
            }
        }
    }
}

impl RemappedI2c1 {
    /// 400 kHz fast mode, duty cycle 2. Use only with a verified 72 MHz
    /// HCLK and 36 MHz PCLK1 clock plan, with board I2C pull-ups attached.
    pub fn init(i2c: pac::I2C1, clock: Stm32Clock) -> Result<Self, HalError> {
        if clock.sysclk_hz != 72_000_000 || clock.pclk1_hz != 36_000_000 {
            return Err(HalError::Unsupported);
        }
        let mut bus = Self {
            _i2c: i2c,
            clock,
            preemption_us: 0,
        };
        unsafe {
            // Board initialization precedes the scheduler. The remap is
            // applied only here; SWJ_CFG readback is undefined, so keep SWD/JTAG.
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | 1 | (1 << 3));
            let _ = reg_read(RCC_APB2ENR);
            reg_write(MAPR, (reg_read(MAPR) & !(7 << 24)) | (1 << 1));
            // 2 MHz AF open-drain limits high-frequency inductive coupling on GPIOB.
            config_crl_crh(GpioPort::B, 8, 0b1110);
            config_crl_crh(GpioPort::B, 9, 0b1110);
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 21));
            let _ = reg_read(RCC_APB1ENR);
        }
        bus.reset();
        Ok(bus)
    }

    /// Allow for one bounded, higher-priority RTOS activation inside a
    /// transaction. The time limit still includes preemption and bus stalls.
    /// Initialization and bus recovery retain the tighter boot-time limit.
    pub fn set_preemption_budget_us(&mut self, us: u32) {
        self.preemption_us = us.min(4000);
    }

    fn reset(&mut self) {
        // SAFETY: the master is owned exclusively. No ISR accesses I2C1.
        // GPIO mode and remap survive this APB peripheral reset.
        unsafe {
            reg_write(APB1RSTR, reg_read(APB1RSTR) | (1 << 21));
            reg_write(APB1RSTR, reg_read(APB1RSTR) & !(1 << 21));
            reg_write(CR1, SWRST);
            reg_write(CR1, 0);
            reg_write(CR2, 36); // PCLK1 frequency in MHz
            reg_write(CCR, (1 << 15) | 30); // Fs=1 duty=0, 36 MHz/(3*30)
            reg_write(TRISE, 11); // ceil is unnecessary: floor(36*0.3)+1
            reg_write(CR1, PE | ACK);
        }
    }

    /// Recover an interrupted transaction and the STM32F1 analog filter BUSY
    /// issue. Only the owner may call this, while its actuator is inactive.
    /// Clock a possibly stranded slave at most nine times, then synthesize
    /// START/STOP manually with open-drain GPIO before re-enabling I2C1.
    /// The same deadline bounds a slave which physically holds a wire low.
    pub fn recover_bus(&mut self) -> Result<(), HalError> {
        let mut d = Deadline::new(self.clock, 0);
        unsafe {
            reg_write(CR1, 0);
            reg_write(GPIOB + 0x10, SCL | SDA);
            config_crl_crh(GpioPort::B, 8, 0b0110);
            config_crl_crh(GpioPort::B, 9, 0b0110);
        }
        let result = (|| {
            Self::wait_lines(&mut d, SCL, true)?;
            for _ in 0..9 {
                if unsafe { reg_read(GPIOB + 0x08) & SDA != 0 } {
                    break;
                }
                Self::drive(SCL, false);
                Self::recovery_delay(&mut d)?;
                Self::drive(SCL, true);
                Self::wait_lines(&mut d, SCL, true)?;
                Self::recovery_delay(&mut d)?;
            }
            Self::wait_lines(&mut d, SDA, true)?;
            Self::drive(SDA, false); // START while SCL is high
            Self::wait_lines(&mut d, SDA, false)?;
            Self::recovery_delay(&mut d)?;
            Self::drive(SCL, false);
            Self::wait_lines(&mut d, SCL, false)?;
            Self::recovery_delay(&mut d)?;
            Self::drive(SCL, true);
            Self::wait_lines(&mut d, SCL, true)?;
            Self::recovery_delay(&mut d)?;
            Self::drive(SDA, true); // STOP
            Self::wait_lines(&mut d, SDA, true)?;
            Ok(())
        })();
        // Always release both lines and restore remapped AF open-drain.
        // No failure path strands a low GPIO output.
        unsafe {
            reg_write(GPIOB + 0x10, SCL | SDA);
            config_crl_crh(GpioPort::B, 8, 0b1110);
            config_crl_crh(GpioPort::B, 9, 0b1110);
        }
        self.reset();
        result
    }

    fn drive(pin: u32, high: bool) {
        unsafe { reg_write(GPIOB + 0x10, if high { pin } else { pin << 16 }) };
    }

    fn wait_lines(d: &mut Deadline, mask: u32, high: bool) -> Result<(), HalError> {
        loop {
            d.check()?;
            let value = unsafe { reg_read(GPIOB + 0x08) & mask };
            if value == if high { mask } else { 0 } {
                return Ok(());
            }
        }
    }

    fn recovery_delay(d: &mut Deadline) -> Result<(), HalError> {
        let started = DWT::cycle_count();
        while DWT::cycle_count().wrapping_sub(started) < 360 {
            d.check()?;
        }
        Ok(())
    }

    fn abort(&mut self) {
        // A NACK or timeout may leave a master transaction open. Request
        // STOP before resetting the peripheral. A physically stuck bus is
        // handled later by recover_bus while the actuator remains inactive.
        unsafe {
            if reg_read(SR2) & MSL != 0 {
                reg_write(CR1, PE | STOP);
                let deadline = DWT::cycle_count();
                for _ in 0..128 {
                    if reg_read(CR1) & STOP == 0
                        || DWT::cycle_count().wrapping_sub(deadline) >= 3_600
                    {
                        break;
                    }
                }
            }
        }
        self.reset();
        let stuck = unsafe { reg_read(GPIOB + 0x08) & SDA == 0 || reg_read(SR2) & BUSY != 0 };
        if stuck {
            let _ = self.recover_bus();
        }
    }

    fn address(&mut self, d: &mut Deadline, address: u8, read: bool) -> Result<(), HalError> {
        unsafe { reg_write(CR1, reg_read(CR1) | START) };
        d.flags(SB)?;
        unsafe { reg_write(DR, u32::from(address << 1) | u32::from(read)) };
        d.flags(ADDR)
    }

    fn write_data(&mut self, d: &mut Deadline, bytes: &[u8]) -> Result<(), HalError> {
        unsafe {
            let _ = reg_read(SR1);
            let _ = reg_read(SR2); // clear ADDR
        }
        for &byte in bytes {
            d.flags(TXE)?;
            unsafe { reg_write(DR, u32::from(byte)) };
        }
        if !bytes.is_empty() {
            d.flags(BTF)?;
        }
        Ok(())
    }

    fn read_data(&mut self, d: &mut Deadline, buf: &mut [u8]) -> Result<(), HalError> {
        match buf.len() {
            1 => {
                // ACK must be clear before ADDR is cleared. Issue STOP
                // immediately after ADDR, before another byte is acknowledged.
                interrupt::free(|_| unsafe {
                    reg_write(CR1, PE);
                    let _ = reg_read(SR1);
                    let _ = reg_read(SR2);
                    reg_write(CR1, PE | STOP);
                });
                d.flags(RXNE)?;
                buf[0] = unsafe { reg_read(DR) as u8 };
            }
            2 => {
                interrupt::free(|_| unsafe {
                    reg_write(CR1, PE | POS | ACK);
                    let _ = reg_read(SR1);
                    let _ = reg_read(SR2);
                    reg_write(CR1, PE | POS);
                });
                d.flags(BTF)?;
                interrupt::free(|_| unsafe {
                    reg_write(CR1, PE | POS | STOP);
                    buf[0] = reg_read(DR) as u8;
                    buf[1] = reg_read(DR) as u8;
                });
            }
            len if len >= 3 => {
                unsafe {
                    let _ = reg_read(SR1);
                    let _ = reg_read(SR2);
                }
                for byte in &mut buf[..len - 3] {
                    d.flags(RXNE)?;
                    *byte = unsafe { reg_read(DR) as u8 };
                }
                d.flags(BTF)?;
                interrupt::free(|_| unsafe {
                    reg_write(CR1, PE); // NACK the final byte
                    buf[len - 3] = reg_read(DR) as u8;
                });
                d.flags(BTF)?;
                interrupt::free(|_| unsafe {
                    reg_write(CR1, PE | STOP);
                    buf[len - 2] = reg_read(DR) as u8;
                    buf[len - 1] = reg_read(DR) as u8;
                });
            }
            _ => return Err(HalError::InvalidChannel),
        }
        Ok(())
    }

    fn transfer(&mut self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        if addr > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        let mut d = Deadline::new(self.clock, self.preemption_us);
        let result = (|| {
            d.idle()?;
            unsafe { reg_write(CR1, PE | ACK) };
            if !wr.is_empty() || rd.is_empty() {
                self.address(&mut d, addr, false)?;
                self.write_data(&mut d, wr)?;
            }
            if !rd.is_empty() {
                self.address(&mut d, addr, true)?; // repeated START if a write preceded it
                self.read_data(&mut d, rd)?;
            } else {
                unsafe { reg_write(CR1, PE | STOP) };
            }
            d.idle()?;
            unsafe { reg_write(CR1, PE | ACK) };
            Ok(())
        })();
        if result.is_err() {
            // Do not spin waiting for a stuck slave to release the wires.
            // Abort/reset the controller, then let the next requested
            // transaction probe the bus with a new deadline.
            self.abort();
        }
        result
    }
}

impl I2cBus for RemappedI2c1 {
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
