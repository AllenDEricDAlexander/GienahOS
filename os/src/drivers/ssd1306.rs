//! Hot-Pluggable `SSD1306` `128x64` I2C OLED Display Driver (`0x3C` / `0x3D`).
//!
//! - Uses direct page-streaming with an embedded 5x7 ASCII font table (zero 1 KiB RAM framebuffer!),
//!   preserving precious SRAM on constrained MCUs like STM32F103 (20 KiB) and ESP8266 (80 KiB).
//! - Shares the OS `i2c0` bus cleanly via [`crate::device::with_i2c`], auto-detecting hot-plug
//!   presence via I2C ACK on `0x3C` (fallback `0x3D`).

use gienah_hal::{DisplayModule, HalError};

use crate::device;

/// Pluggable SSD1306 128x64 I2C OLED driver multiplexing over the OS `i2c0` bus.
pub struct Ssd1306SharedI2c {
    addr: u8,
}

impl Ssd1306SharedI2c {
    pub const fn new() -> Self {
        Self { addr: 0x3C }
    }

    pub const fn with_addr(addr7: u8) -> Self {
        Self { addr: addr7 }
    }

    fn send_cmd(&self, cmd: u8) -> Result<(), HalError> {
        let addr = self.addr;
        device::with_i2c(|bus| bus.write(addr, &[0x00, cmd]))
    }

    fn send_cmds(&self, cmds: &[u8]) -> Result<(), HalError> {
        for &c in cmds {
            self.send_cmd(c)?;
        }
        Ok(())
    }

    fn set_cursor(&self, col_px: u8, page: u8) -> Result<(), HalError> {
        let p = page & 0x07;
        let c = col_px & 0x7F;
        self.send_cmds(&[0xB0 | p, c & 0x0F, 0x10 | (c >> 4)])
    }
}

impl DisplayModule for Ssd1306SharedI2c {
    fn driver_name(&self) -> &'static str {
        "ssd1306-i2c(128x64)"
    }

    fn probe(&mut self) -> bool {
        // Check primary 0x3C, then alternate 0x3D
        let found = device::with_i2c(|bus| {
            if bus.probe_address(self.addr) {
                Ok(Some(self.addr))
            } else if bus.probe_address(0x3C) {
                Ok(Some(0x3C))
            } else if bus.probe_address(0x3D) {
                Ok(Some(0x3D))
            } else {
                Ok(None)
            }
        });

        let Ok(Some(active_addr)) = found else {
            return false;
        };
        self.addr = active_addr;

        // Standard SSD1306 128x64 charge-pump initialization sequence
        const INIT_SEQ: &[u8] = &[
            0xAE,       // Display OFF
            0xD5, 0x80, // Clock divide ratio
            0xA8, 0x3F, // Multiplex 1/64
            0xD3, 0x00, // Display offset 0
            0x40,       // Start line 0
            0x8D, 0x14, // Enable internal DC-DC charge pump
            0x20, 0x02, // Page addressing mode
            0xA1,       // Segment remap
            0xC8,       // COM scan descending
            0xDA, 0x12, // COM pins hardware config
            0x81, 0xCF, // Contrast
            0xD9, 0xF1, // Pre-charge period
            0xDB, 0x40, // VCOMH deselect level
            0xA4,       // Resume to RAM content
            0xA6,       // Normal (non-inverted) display
            0xAF,       // Display ON
        ];

        if self.send_cmds(INIT_SEQ).is_err() {
            return false;
        }
        let _ = self.clear();
        let _ = self.write_text(0, 0, "GienahOS Ready");
        true
    }

    fn dimensions(&self) -> (u16, u16) {
        (128, 64)
    }

    fn clear(&mut self) -> Result<(), HalError> {
        let addr = self.addr;
        // Clear 8 pages x 128 columns in compact 17-byte bursts (0x40 data control byte + 16 zeros)
        let zero_chunk = [
            0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        for page in 0..8u8 {
            self.set_cursor(0, page)?;
            for _ in 0..8 {
                device::with_i2c(|bus| bus.write(addr, &zero_chunk))?;
            }
        }
        Ok(())
    }

    fn write_text(&mut self, col: u8, row: u8, text: &str) -> Result<(), HalError> {
        if row >= 8 {
            return Err(HalError::InvalidChannel);
        }
        let mut px_x = (col as u16) * 6;
        if px_x >= 128 {
            return Ok(());
        }
        self.set_cursor(px_x as u8, row)?;

        let addr = self.addr;
        for ch in text.bytes() {
            if px_x + 6 > 128 {
                break;
            }
            let g = glyph_5x7(ch);
            // 0x40 = Co=0, D/C#=1 (GDDRAM data stream) + 5 glyph columns + 1 blank spacing column
            let pkt = [0x40, g[0], g[1], g[2], g[3], g[4], 0x00];
            device::with_i2c(|bus| bus.write(addr, &pkt))?;
            px_x += 6;
        }
        Ok(())
    }

    fn set_contrast(&mut self, contrast: u8) -> Result<(), HalError> {
        self.send_cmds(&[0x81, contrast])
    }
}

/// Compact 5x7 ASCII bitmap font covering printable characters (`0x20..=0x7E`, fallback `?`).
fn glyph_5x7(ch: u8) -> [u8; 5] {
    match ch {
        b' ' => [0x00, 0x00, 0x00, 0x00, 0x00],
        b'!' => [0x00, 0x00, 0x5F, 0x00, 0x00],
        b'"' => [0x00, 0x07, 0x00, 0x07, 0x00],
        b'#' => [0x14, 0x7F, 0x14, 0x7F, 0x14],
        b'%' => [0x23, 0x13, 0x08, 0x64, 0x62],
        b'(' => [0x00, 0x1C, 0x22, 0x41, 0x00],
        b')' => [0x00, 0x41, 0x22, 0x1C, 0x00],
        b'*' => [0x14, 0x08, 0x3E, 0x08, 0x14],
        b'+' => [0x08, 0x08, 0x3E, 0x08, 0x08],
        b',' => [0x00, 0x50, 0x30, 0x00, 0x00],
        b'-' => [0x08, 0x08, 0x08, 0x08, 0x08],
        b'.' => [0x00, 0x60, 0x60, 0x00, 0x00],
        b'/' => [0x20, 0x10, 0x08, 0x04, 0x02],
        b'0' => [0x3E, 0x51, 0x49, 0x45, 0x3E],
        b'1' => [0x00, 0x42, 0x7F, 0x40, 0x00],
        b'2' => [0x42, 0x61, 0x51, 0x49, 0x46],
        b'3' => [0x21, 0x41, 0x45, 0x4B, 0x31],
        b'4' => [0x18, 0x14, 0x12, 0x7F, 0x10],
        b'5' => [0x27, 0x45, 0x45, 0x45, 0x39],
        b'6' => [0x3C, 0x4A, 0x49, 0x49, 0x30],
        b'7' => [0x01, 0x71, 0x09, 0x05, 0x03],
        b'8' => [0x36, 0x49, 0x49, 0x49, 0x36],
        b'9' => [0x06, 0x49, 0x49, 0x29, 0x1E],
        b':' => [0x00, 0x36, 0x36, 0x00, 0x00],
        b'=' => [0x14, 0x14, 0x14, 0x14, 0x14],
        b'?' => [0x02, 0x01, 0x51, 0x09, 0x06],
        b'A' | b'a' => [0x7E, 0x11, 0x11, 0x11, 0x7E],
        b'B' | b'b' => [0x7F, 0x49, 0x49, 0x49, 0x36],
        b'C' | b'c' => [0x3E, 0x41, 0x41, 0x41, 0x22],
        b'D' | b'd' => [0x7F, 0x41, 0x41, 0x22, 0x1C],
        b'E' | b'e' => [0x7F, 0x49, 0x49, 0x49, 0x41],
        b'F' | b'f' => [0x7F, 0x09, 0x09, 0x09, 0x01],
        b'G' | b'g' => [0x3E, 0x41, 0x49, 0x49, 0x7A],
        b'H' | b'h' => [0x7F, 0x08, 0x08, 0x08, 0x7F],
        b'I' | b'i' => [0x00, 0x41, 0x7F, 0x41, 0x00],
        b'J' | b'j' => [0x20, 0x40, 0x41, 0x3F, 0x01],
        b'K' | b'k' => [0x7F, 0x08, 0x14, 0x22, 0x41],
        b'L' | b'l' => [0x7F, 0x40, 0x40, 0x40, 0x40],
        b'M' | b'm' => [0x7F, 0x02, 0x0C, 0x02, 0x7F],
        b'N' | b'n' => [0x7F, 0x04, 0x08, 0x10, 0x7F],
        b'O' | b'o' => [0x3E, 0x41, 0x41, 0x41, 0x3E],
        b'P' | b'p' => [0x7F, 0x09, 0x09, 0x09, 0x06],
        b'Q' | b'q' => [0x3E, 0x41, 0x51, 0x21, 0x5E],
        b'R' | b'r' => [0x7F, 0x09, 0x19, 0x29, 0x46],
        b'S' | b's' => [0x46, 0x49, 0x49, 0x49, 0x31],
        b'T' | b't' => [0x01, 0x01, 0x7F, 0x01, 0x01],
        b'U' | b'u' => [0x3F, 0x40, 0x40, 0x40, 0x3F],
        b'V' | b'v' => [0x1F, 0x20, 0x40, 0x20, 0x1F],
        b'W' | b'w' => [0x3F, 0x40, 0x38, 0x40, 0x3F],
        b'X' | b'x' => [0x63, 0x14, 0x08, 0x14, 0x63],
        b'Y' | b'y' => [0x07, 0x08, 0x70, 0x08, 0x07],
        b'Z' | b'z' => [0x61, 0x51, 0x49, 0x45, 0x43],
        b'_' => [0x40, 0x40, 0x40, 0x40, 0x40],
        _ => [0x02, 0x01, 0x51, 0x09, 0x06],
    }
}
