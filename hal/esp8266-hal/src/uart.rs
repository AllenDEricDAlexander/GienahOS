//! ESP8266EX `UART0` (`0x6000_0000` on real hardware; `0x9D05_0020` NS16550A under `feature = "qemu"`).

use core::fmt;
use gienah_hal::{SerialRead, SerialWrite};

use crate::{reg_read, reg_write};

#[cfg(not(feature = "qemu"))]
use crate::{
    gpio::{iomux_func_bits, IOMUX_PIN_ADDR},
    rom, PERIPH_BASE,
};

#[cfg(not(feature = "qemu"))]
const UART0_FIFO: usize = PERIPH_BASE + 0x000;
#[cfg(not(feature = "qemu"))]
const UART0_STATUS: usize = PERIPH_BASE + 0x01C;
#[cfg(not(feature = "qemu"))]
const UART0_CONF0: usize = PERIPH_BASE + 0x020;
#[cfg(not(feature = "qemu"))]
const UART_CONF0_8N1: u32 = (3 << 2) | (1 << 4);
#[cfg(not(feature = "qemu"))]
const UART_CONF0_FIFO_RST: u32 = (1 << 17) | (1 << 18);

// QEMU `lx60-nommu` 32-bit word-spaced NS16550A UART connected to `-nographic` stdio
#[cfg(feature = "qemu")]
const QEMU_16550_BASE: usize = 0x9D05_0020;
#[cfg(feature = "qemu")]
const QEMU_16550_DAT: usize = QEMU_16550_BASE + 0x00;
#[cfg(feature = "qemu")]
const QEMU_16550_FCR: usize = QEMU_16550_BASE + 0x08;
#[cfg(feature = "qemu")]
const QEMU_16550_LCR: usize = QEMU_16550_BASE + 0x0C;
#[cfg(feature = "qemu")]
const QEMU_16550_MCR: usize = QEMU_16550_BASE + 0x10;
#[cfg(feature = "qemu")]
const QEMU_16550_LSR: usize = QEMU_16550_BASE + 0x14;

#[derive(Debug, Clone, Copy, Default)]
pub struct Uart0;

impl Uart0 {
    pub const fn new() -> Self {
        Self
    }

    pub fn init(apb_hz: u32, baud: u32) -> Self {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            Self::flush_static();

            let gpf1 = reg_read(IOMUX_PIN_ADDR[1]) & !((1 << 8) | (3 << 4));
            reg_write(IOMUX_PIN_ADDR[1], gpf1 | iomux_func_bits(0));
            let gpf3 = reg_read(IOMUX_PIN_ADDR[3]) & !((1 << 8) | (3 << 4));
            reg_write(IOMUX_PIN_ADDR[3], gpf3 | iomux_func_bits(0) | (1 << 7));

            reg_write(UART0_CONF0, UART_CONF0_8N1 | UART_CONF0_FIFO_RST);
            reg_write(UART0_CONF0, UART_CONF0_8N1);

            let div = apb_hz / baud.max(300);
            rom::rom_uart_div_modify(0, div);
            rom::rom_ets_delay_us(150);
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let _ = (apb_hz, baud);
            reg_write(QEMU_16550_LCR, 0x03); // 8N1
            reg_write(QEMU_16550_FCR, 0x07); // Enable & clear RX/TX FIFOs
            reg_write(QEMU_16550_MCR, 0x03); // DTR | RTS
        }

        Self
    }

    /// The QEMU serial backend observes the FIFO trigger as an RX credit.
    /// The paired binary receiver drains it by polling, so allow bursts of
    /// up to 14 bytes instead of throttling each read to one character.
    #[cfg(feature = "qemu")]
    pub fn enable_batch_rx() {
        unsafe { reg_write(QEMU_16550_FCR, 0xc1) }
    }

    #[inline]
    pub fn write_byte_static(byte: u8) {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            while ((reg_read(UART0_STATUS) >> 16) & 0xFF) >= 126 {
                core::hint::spin_loop();
            }
            reg_write(UART0_FIFO, byte as u32);
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let mut guard = 20_000u32;
            while (reg_read(QEMU_16550_LSR) & 0x20) == 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }
            reg_write(QEMU_16550_DAT, byte as u32);
        }
    }

    #[inline]
    pub fn flush_static() {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            while ((reg_read(UART0_STATUS) >> 16) & 0xFF) != 0 {
                core::hint::spin_loop();
            }
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let mut guard = 20_000u32;
            while (reg_read(QEMU_16550_LSR) & 0x40) == 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }
        }
    }
}

impl SerialWrite for Uart0 {
    #[inline]
    fn write_byte(&mut self, byte: u8) {
        Self::write_byte_static(byte);
    }

    #[inline]
    fn flush(&mut self) {
        Self::flush_static();
    }
}

impl SerialRead for Uart0 {
    #[inline]
    fn try_read_byte(&mut self) -> Option<u8> {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            if (reg_read(UART0_STATUS) & 0xFF) == 0 {
                None
            } else {
                Some((reg_read(UART0_FIFO) & 0xFF) as u8)
            }
        }

        #[cfg(feature = "qemu")]
        unsafe {
            if (reg_read(QEMU_16550_LSR) & 0x01) == 0 {
                None
            } else {
                Some((reg_read(QEMU_16550_DAT) & 0xFF) as u8)
            }
        }
    }
}

impl fmt::Write for Uart0 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_str_crlf(s);
        Ok(())
    }
}
