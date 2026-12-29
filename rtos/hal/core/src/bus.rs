//! Standard Peripheral Bus Traits (`I2cBus`, `SpiBus`) & Universal Bit-Banged Masters (`SoftI2c`, `SoftSpi`).
//!
//! `SoftI2c` and `SoftSpi` allow external screens (e.g. SSD1306 OLED), sensors, and radio modules
//! to be plugged into **any** available GPIO pins across ESP8266, STM32, or future chips.

use crate::{HalError, InputPin, OutputPin};

/// Open-drain bidirectional pin required for standard I2C `SDA` and `SCL` lines.
pub trait OpenDrainPin {
    /// Pull line actively to `GND` (`0`).
    fn drive_low(&mut self);
    /// Release line (`Hi-Z` with pull-up -> `1`).
    fn release_high(&mut self);
    /// Read physical bus wire state.
    fn is_line_high(&self) -> bool;
}

/// 7-bit address Master I2C Bus abstraction (object-safe for hot-pluggable device probing!).
pub trait I2cBus {
    /// Write `bytes` to 7-bit target address `addr7`. Returns `Err(HalError::BusNack)` if absent.
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError>;

    /// Read `buffer.len()` bytes from 7-bit target address `addr7`.
    fn read(&mut self, addr7: u8, buffer: &mut [u8]) -> Result<(), HalError>;

    /// Combined write-then-repeated-start-read transaction.
    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError>;

    /// Hot-plug probe: sends address and STOP. NACK means absent, while
    /// a bus timeout or protocol failure is surfaced independently.
    fn probe_address_result(&mut self, addr7: u8) -> Result<bool, HalError> {
        match self.write(addr7, &[]) {
            Ok(()) => Ok(true),
            Err(HalError::BusNack) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Convenience probe for availability-only checks.
    fn probe_address(&mut self, addr7: u8) -> bool {
        self.probe_address_result(addr7).unwrap_or(false)
    }
}

/// Full-duplex Master SPI Bus abstraction (Mode 0 default).
pub trait SpiBus {
    /// Simultaneously clock out `bytes` on MOSI and overwrite `bytes` with MISO data.
    fn transfer_in_place(&mut self, bytes: &mut [u8]) -> Result<(), HalError>;

    /// Clock out `bytes` on MOSI, ignoring MISO.
    fn write(&mut self, bytes: &[u8]) -> Result<(), HalError>;
}

// ============================================================================
// Universal Bit-Banged Master I2C (`SoftI2c<SDA, SCL>`)
// ============================================================================

/// Portable ~100-400 kHz Master I2C controller over any two [`OpenDrainPin`] pins.
pub struct SoftI2c<SDA, SCL> {
    sda: SDA,
    scl: SCL,
    spin_cycles: u32,
}

impl<SDA: OpenDrainPin, SCL: OpenDrainPin> SoftI2c<SDA, SCL> {
    pub fn new(mut sda: SDA, mut scl: SCL, spin_cycles: u32) -> Self {
        sda.release_high();
        scl.release_high();
        Self {
            sda,
            scl,
            spin_cycles: spin_cycles.max(4),
        }
    }

    #[inline]
    fn half_period(&self) {
        for _ in 0..self.spin_cycles {
            core::hint::spin_loop();
        }
    }

    fn scl_high_wait_stretch(&mut self) -> Result<(), HalError> {
        self.scl.release_high();
        let mut guard = self.spin_cycles.saturating_mul(64).max(256);
        while !self.scl.is_line_high() {
            if guard == 0 {
                return Err(HalError::Timeout);
            }
            guard -= 1;
            core::hint::spin_loop();
        }
        self.half_period();
        Ok(())
    }

    fn start_cond(&mut self) -> Result<(), HalError> {
        self.sda.release_high();
        self.scl_high_wait_stretch()?;
        self.sda.drive_low();
        self.half_period();
        self.scl.drive_low();
        self.half_period();
        Ok(())
    }

    fn stop_cond(&mut self) -> Result<(), HalError> {
        self.sda.drive_low();
        self.half_period();
        let result = self.scl_high_wait_stretch();
        self.sda.release_high();
        self.half_period();
        result
    }

    fn transaction(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), HalError>,
    ) -> Result<(), HalError> {
        let result = self.start_cond().and_then(|_| f(self));
        // Always attempt to release both lines, including on clock stretch
        // timeout. Preserve any earlier failure from the transaction.
        let stop = self.stop_cond();
        result.and(stop)
    }

    fn write_raw_byte(&mut self, byte: u8) -> Result<bool, HalError> {
        for bit in (0..8).rev() {
            if ((byte >> bit) & 1) != 0 {
                self.sda.release_high();
            } else {
                self.sda.drive_low();
            }
            self.half_period();
            self.scl_high_wait_stretch()?;
            self.scl.drive_low();
        }
        // Release SDA for 9th clock ACK bit (ACK = low!)
        self.sda.release_high();
        self.half_period();
        self.scl_high_wait_stretch()?;
        let ack = !self.sda.is_line_high();
        self.scl.drive_low();
        self.half_period();
        Ok(ack)
    }

    fn read_raw_byte(&mut self, send_ack: bool) -> Result<u8, HalError> {
        self.sda.release_high();
        let mut val = 0u8;
        for _ in 0..8 {
            self.half_period();
            self.scl_high_wait_stretch()?;
            val <<= 1;
            if self.sda.is_line_high() {
                val |= 1;
            }
            self.scl.drive_low();
        }
        if send_ack {
            self.sda.drive_low();
        } else {
            self.sda.release_high();
        }
        self.half_period();
        self.scl_high_wait_stretch()?;
        self.scl.drive_low();
        self.sda.release_high();
        self.half_period();
        Ok(val)
    }
}

impl<SDA: OpenDrainPin, SCL: OpenDrainPin> I2cBus for SoftI2c<SDA, SCL> {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        if addr7 > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        self.transaction(|bus| {
            if !bus.write_raw_byte(addr7 << 1)? {
                return Err(HalError::BusNack);
            }
            for &b in bytes {
                if !bus.write_raw_byte(b)? {
                    return Err(HalError::BusNack);
                }
            }
            Ok(())
        })
    }

    fn read(&mut self, addr7: u8, buffer: &mut [u8]) -> Result<(), HalError> {
        if addr7 > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        self.transaction(|bus| {
            if !bus.write_raw_byte((addr7 << 1) | 1)? {
                return Err(HalError::BusNack);
            }
            let last = buffer.len().saturating_sub(1);
            for (i, slot) in buffer.iter_mut().enumerate() {
                *slot = bus.read_raw_byte(i < last)?;
            }
            Ok(())
        })
    }

    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        if addr7 > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        self.transaction(|bus| {
            if !bus.write_raw_byte(addr7 << 1)? {
                return Err(HalError::BusNack);
            }
            for &b in wr {
                if !bus.write_raw_byte(b)? {
                    return Err(HalError::BusNack);
                }
            }
            if !rd.is_empty() {
                bus.start_cond()?;
                if !bus.write_raw_byte((addr7 << 1) | 1)? {
                    return Err(HalError::BusNack);
                }
                let last = rd.len() - 1;
                for (i, slot) in rd.iter_mut().enumerate() {
                    *slot = bus.read_raw_byte(i < last)?;
                }
            }
            Ok(())
        })
    }
}

// ============================================================================
// Universal Mode-0 SPI Master (`SoftSpi<SCK, MOSI, MISO>`)
// ============================================================================

pub struct SoftSpi<SCK, MOSI, MISO> {
    sck: SCK,
    mosi: MOSI,
    miso: MISO,
    spin_cycles: u32,
}

impl<SCK: OutputPin, MOSI: OutputPin, MISO: InputPin> SoftSpi<SCK, MOSI, MISO> {
    pub fn new(mut sck: SCK, mut mosi: MOSI, miso: MISO, spin_cycles: u32) -> Self {
        sck.set_low();
        mosi.set_low();
        Self {
            sck,
            mosi,
            miso,
            spin_cycles: spin_cycles.max(2),
        }
    }

    #[inline]
    fn delay(&self) {
        for _ in 0..self.spin_cycles {
            core::hint::spin_loop();
        }
    }
}

impl<SCK: OutputPin, MOSI: OutputPin, MISO: InputPin> SpiBus for SoftSpi<SCK, MOSI, MISO> {
    fn transfer_in_place(&mut self, bytes: &mut [u8]) -> Result<(), HalError> {
        for slot in bytes.iter_mut() {
            let out_b = *slot;
            let mut in_b = 0u8;
            for bit in (0..8).rev() {
                self.mosi.set_level(((out_b >> bit) & 1) != 0);
                self.delay();
                self.sck.set_high();
                if self.miso.is_high() {
                    in_b |= 1 << bit;
                }
                self.delay();
                self.sck.set_low();
            }
            *slot = in_b;
        }
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), HalError> {
        for &out_b in bytes {
            for bit in (0..8).rev() {
                self.mosi.set_level(((out_b >> bit) & 1) != 0);
                self.delay();
                self.sck.set_high();
                self.delay();
                self.sck.set_low();
            }
        }
        Ok(())
    }
}
