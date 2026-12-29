//! SPI2 master on PB13/PB14/PB15. The caller owns the software CS pin.

use super::{config_crl_crh, reg_read, reg_write, GpioPort, HalError, RCC_APB1ENR};
use gienah_hal::SpiBus;

const SPI2: usize = 0x4000_3800;
const SR: usize = SPI2 + 0x08;
const DR: usize = SPI2 + 0x0C;
const RXNE: u32 = 1;
const TXE: u32 = 1 << 1;
const BSY: u32 = 1 << 7;
const ERRORS: u32 = (1 << 5) | (1 << 6); // MODF, OVR

pub struct Stm32Spi2 {
    _spi: super::stm32f1xx_hal::pac::SPI2,
}

impl Stm32Spi2 {
    /// Mode 0, 8 bits, MSB first. PCLK1 / 4 = 9 MHz with the 72 MHz clock plan.
    pub fn init(spi: super::stm32f1xx_hal::pac::SPI2) -> Self {
        unsafe {
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 14));
            let _ = reg_read(RCC_APB1ENR);
            config_crl_crh(GpioPort::B, 13, 0b1011); // SCK, alternate push-pull
            config_crl_crh(GpioPort::B, 14, 0b0100); // MISO, floating input
            config_crl_crh(GpioPort::B, 15, 0b1011); // MOSI, alternate push-pull
                                                     // SSM | SSI | SPE | BR=001 | MSTR
            reg_write(SPI2, (1 << 9) | (1 << 8) | (1 << 6) | (1 << 3) | (1 << 2));
        }
        Self { _spi: spi }
    }

    fn wait(mask: u32, value: u32) -> Result<(), HalError> {
        for _ in 0..10_000 {
            let status = unsafe { reg_read(SR) };
            if status & ERRORS != 0 {
                return Err(HalError::ProtocolError);
            }
            if status & mask == value {
                return Ok(());
            }
        }
        Err(HalError::Timeout)
    }

    fn exchange(&mut self, byte: u8) -> Result<u8, HalError> {
        Self::wait(TXE, TXE)?;
        unsafe { core::ptr::write_volatile(DR as *mut u16, u16::from(byte)) };
        Self::wait(RXNE, RXNE)?;
        Ok(unsafe { core::ptr::read_volatile(DR as *const u16) } as u8)
    }
}

impl SpiBus for Stm32Spi2 {
    fn transfer_in_place(&mut self, bytes: &mut [u8]) -> Result<(), HalError> {
        for byte in bytes {
            *byte = self.exchange(*byte)?;
        }
        Self::wait(TXE | BSY, TXE)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), HalError> {
        for &byte in bytes {
            self.exchange(byte)?; // drain RX also on write-only commands
        }
        Self::wait(TXE | BSY, TXE)
    }
}
