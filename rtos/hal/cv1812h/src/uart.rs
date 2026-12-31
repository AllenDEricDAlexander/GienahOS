//! DesignWare `DW_apb_uart` (32-bit stride) & QEMU NS16550A (8-bit stride) driver.

use core::fmt;
use core::ptr;

use gienah_hal::{SerialRead, SerialWrite};

const REG_RBR_THR_DLL: usize = 0;
const REG_IER_DLH: usize = 1;
const REG_IIR_FCR: usize = 2;
const REG_LCR: usize = 3;
const REG_MCR: usize = 4;
const REG_LSR: usize = 5;
const REG_USR: usize = 31;

const FCR_FIFO_8N1_RESET: u8 = 0x07;
const LCR_8N1: u8 = 0x03;
const LCR_DLAB: u8 = 0x80;
const MCR_DTR_RTS: u8 = 0x03;

const LSR_DR: u8 = 0x01;
const LSR_THRE: u8 = 0x20;
const LSR_TEMT: u8 = 0x40;

const USR_BUSY: u8 = 0x01;
const USR_WAIT_LIMIT: u32 = 16_384;

/// Dual-stride 16550 / DesignWare `DW_apb_uart` polling driver.
///
/// - [`DwApbUart::new_cv1812h`]: `reg_shift = 2` (32-bit MMIO registers at `base + (reg << 2)`).
/// - [`DwApbUart::new_qemu_16550`]: `reg_shift = 0` (8-bit MMIO registers at `base + reg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DwApbUart {
    base: usize,
    reg_shift: u8,
}

impl DwApbUart {
    /// Construct a CV1812H DesignWare `DW_apb_uart` handle (`reg_shift = 2`, 32-bit accesses).
    #[inline]
    pub const fn new_cv1812h(base: usize) -> Self {
        Self { base, reg_shift: 2 }
    }

    /// Construct a QEMU `virt` NS16550A UART handle (`reg_shift = 0`, 8-bit accesses).
    #[inline]
    pub const fn new_qemu_16550(base: usize) -> Self {
        Self { base, reg_shift: 0 }
    }

    /// Physical MMIO base address of this UART instance.
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Register address shift (`2` for 32-bit DW APB stride, `0` for byte-packed 16550).
    #[inline]
    pub const fn reg_shift(&self) -> u8 {
        self.reg_shift
    }

    #[inline]
    fn reg_addr(&self, reg: usize) -> usize {
        self.base + (reg << (self.reg_shift as usize))
    }

    #[inline]
    fn read_reg(&self, reg: usize) -> u8 {
        let addr = self.reg_addr(reg);
        if self.reg_shift == 0 {
            // SAFETY: Caller configured `self.base` to a valid byte-stride 16550 MMIO block
            // (or an aligned test buffer); volatile read performs a single 8-bit device access.
            unsafe { ptr::read_volatile(addr as *const u8) }
        } else {
            // SAFETY: Caller configured `self.base` to a 4-byte aligned DW_apb_uart MMIO block
            // (or an aligned u32 test buffer); `reg << 2` preserves 32-bit alignment.
            unsafe { (ptr::read_volatile(addr as *const u32) & 0xFF) as u8 }
        }
    }

    #[inline]
    fn write_reg(&mut self, reg: usize, val: u8) {
        let addr = self.reg_addr(reg);
        if self.reg_shift == 0 {
            // SAFETY: Caller configured `self.base` to a valid byte-stride 16550 MMIO block
            // (or an aligned test buffer); volatile write performs a single 8-bit device access.
            unsafe {
                ptr::write_volatile(addr as *mut u8, val);
            }
        } else {
            // SAFETY: Caller configured `self.base` to a 4-byte aligned DW_apb_uart MMIO block
            // (or an aligned u32 test buffer); `reg << 2` preserves 32-bit alignment.
            unsafe {
                ptr::write_volatile(addr as *mut u32, u32::from(val));
            }
        }
    }

    #[inline]
    fn wait_usr_not_busy(&self) {
        if self.reg_shift == 2 {
            let mut guard = USR_WAIT_LIMIT;
            while (self.read_reg(REG_USR) & USR_BUSY) != 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }
        }
    }

    /// Compute rounded 16x oversampling baud divisor `(apb_hz + 8 * baud) / (16 * baud)`.
    #[inline]
    pub const fn baud_divisor(apb_hz: u32, baud: u32) -> u16 {
        if apb_hz == 0 || baud == 0 {
            return 0;
        }
        let num = (apb_hz as u64) + 8u64 * (baud as u64);
        let den = 16u64 * (baud as u64);
        let div = num / den;
        if div == 0 {
            1
        } else if div > 0xFFFF {
            0xFFFF
        } else {
            div as u16
        }
    }

    /// Configure 8N1 framing, enable TX/RX FIFOs (`FCR = 0x07`), and optionally program baud rate.
    ///
    /// Passing `apb_hz == 0` or `baud == 0` preserves a bootloader-programmed divisor while still
    /// ensuring 8N1 framing and enabled FIFOs.
    pub fn init(&mut self, apb_hz: u32, baud: u32) {
        self.wait_usr_not_busy();

        if apb_hz > 0 && baud > 0 {
            let divisor = Self::baud_divisor(apb_hz, baud);
            self.write_reg(REG_LCR, LCR_DLAB | LCR_8N1);
            self.write_reg(REG_RBR_THR_DLL, (divisor & 0xFF) as u8);
            self.write_reg(REG_IER_DLH, ((divisor >> 8) & 0xFF) as u8);
            self.wait_usr_not_busy();
        }

        self.write_reg(REG_LCR, LCR_8N1);
        self.write_reg(REG_IER_DLH, 0x00);
        self.write_reg(REG_IIR_FCR, FCR_FIFO_8N1_RESET);
        self.write_reg(REG_MCR, MCR_DTR_RTS);
    }
}

impl SerialWrite for DwApbUart {
    #[inline]
    fn write_byte(&mut self, byte: u8) {
        while (self.read_reg(REG_LSR) & LSR_THRE) == 0 {
            core::hint::spin_loop();
        }
        self.write_reg(REG_RBR_THR_DLL, byte);
    }

    #[inline]
    fn flush(&mut self) {
        while (self.read_reg(REG_LSR) & LSR_TEMT) == 0 {
            core::hint::spin_loop();
        }
    }
}

impl SerialRead for DwApbUart {
    #[inline]
    fn try_read_byte(&mut self) -> Option<u8> {
        if (self.read_reg(REG_LSR) & LSR_DR) != 0 {
            Some(self.read_reg(REG_RBR_THR_DLL))
        } else {
            None
        }
    }
}

impl fmt::Write for DwApbUart {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_str_crlf(s);
        Ok(())
    }
}
