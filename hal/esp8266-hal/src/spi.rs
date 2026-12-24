//! ESP8266EX Hardware Master HSPI (`SPI1` @ `0x6000_0100`: `GPIO14` SCK, `GPIO13` MOSI, `GPIO12` MISO).

use gienah_hal::{HalError, SpiBus};

use crate::gpio::{iomux_func_bits, IOMUX_PIN_ADDR};
use crate::{reg_read, reg_write, DPORT_BASE, PERIPH_BASE};

const DPORT_IOSWAP: usize = DPORT_BASE + 0x028;

const SPI1_CMD: usize = PERIPH_BASE + 0x100;
const SPI1_CTRL: usize = PERIPH_BASE + 0x108;
const SPI1_CLOCK: usize = PERIPH_BASE + 0x118;
const SPI1_USER: usize = PERIPH_BASE + 0x11C;
const SPI1_USER1: usize = PERIPH_BASE + 0x120;
const SPI1_W0: usize = PERIPH_BASE + 0x140;

const SPI_CMD_USR: u32 = 1 << 18;
const SPI_USR_DOUT: u32 = 1 << 27;
const SPI_USR_DIN: u32 = 1 << 28;
const SPI_DOUTDIN: u32 = 1 << 0;

pub struct Esp8266Hspi;

impl Esp8266Hspi {
    /// Initialize `HSPI` (`SPI1`) in Mode 0 (MSB first) at `clock_hz` (default e.g. `4_000_000` Hz)
    /// on `GPIO12 (MISO)`, `GPIO13 (MOSI)`, `GPIO14 (SCK)`.
    pub fn init(apb_hz: u32, clock_hz: u32) -> Self {
        unsafe {
            // Route GPIO12/13/14 to Function 2 (HSPI)
            for &pin in &[12usize, 13, 14] {
                let v = reg_read(IOMUX_PIN_ADDR[pin]) & !((1 << 8) | (3 << 4));
                reg_write(IOMUX_PIN_ADDR[pin], v | iomux_func_bits(2));
            }
            reg_write(DPORT_IOSWAP, reg_read(DPORT_IOSWAP) & !(1 << 9));

            // MSB-first byte/bit order
            reg_write(SPI1_CTRL, 0);

            // Configure clock divider: APB 80 MHz / (pre + 1) / (cnt_n + 1)
            let total_div = (apb_hz / clock_hz.clamp(100_000, 40_000_000)).max(2);
            let cnt_n = (total_div.min(64)) - 1;
            let pre = (total_div / (cnt_n + 1)).saturating_sub(1);
            let cnt_h = cnt_n / 2;
            let clk_reg = ((pre & 0x1FFF) << 18)
                | ((cnt_n & 0x3F) << 12)
                | ((cnt_h & 0x3F) << 6)
                | (cnt_n & 0x3F);
            reg_write(SPI1_CLOCK, clk_reg);

            // Full-duplex user data phase only (no command/address/dummy phases)
            reg_write(SPI1_USER, SPI_USR_DOUT | SPI_USR_DIN | SPI_DOUTDIN);
        }
        Self
    }

    unsafe fn xfer_byte(tx: u8) -> Result<u8, HalError> {
        // 8 bits = 7 in 0-indexed bitlen fields (`USR_OUT_BITLEN` bits 8..0, `USR_IN_BITLEN` bits 17..9)
        reg_write(SPI1_USER1, (7 << 9) | 7);
        reg_write(SPI1_W0, tx as u32);
        reg_write(SPI1_CMD, SPI_CMD_USR);

        let mut guard = 100_000u32;
        while (reg_read(SPI1_CMD) & SPI_CMD_USR) != 0 {
            if guard == 0 {
                return Err(HalError::Timeout);
            }
            guard -= 1;
        }
        Ok((reg_read(SPI1_W0) & 0xFF) as u8)
    }
}

impl SpiBus for Esp8266Hspi {
    fn transfer_in_place(&mut self, bytes: &mut [u8]) -> Result<(), HalError> {
        for b in bytes.iter_mut() {
            *b = unsafe { Self::xfer_byte(*b)? };
        }
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), HalError> {
        for &b in bytes {
            let _ = unsafe { Self::xfer_byte(b)? };
        }
        Ok(())
    }
}
