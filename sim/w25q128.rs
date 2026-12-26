//! A mode-0 peer for the W25Q128/GD25Q128 driver. Only the configured final sectors are
//! backed by RAM. The model has no write latency and resets with the emulator.

use core::sync::atomic::{AtomicU8, Ordering};
use gienah_hal::{HalError, OutputPin, SpiBus};

const IDLE: u8 = 0;
const COMMAND: u8 = 1;
const DATA: u8 = 2;
static CS: AtomicU8 = AtomicU8::new(IDLE);

pub struct ChipSelect;

impl OutputPin for ChipSelect {
    fn set_high(&mut self) {
        CS.store(IDLE, Ordering::Relaxed);
    }

    fn set_low(&mut self) {
        CS.store(COMMAND, Ordering::Relaxed);
    }
}

pub struct NorSpi {
    memory: &'static mut [u8],
    jedec: [u8; 3],
    write_enabled: bool,
    opcode: u8,
    offset: usize,
}

impl NorSpi {
    pub fn new(memory: &'static mut [u8]) -> Self {
        Self::with_jedec(memory, [0xef, 0x40, 0x18])
    }

    pub fn with_jedec(memory: &'static mut [u8], jedec: [u8; 3]) -> Self {
        memory.fill(0xff);
        Self {
            memory,
            jedec,
            write_enabled: false,
            opcode: 0,
            offset: 0,
        }
    }
}

impl SpiBus for NorSpi {
    fn write(&mut self, bytes: &[u8]) -> Result<(), HalError> {
        match CS.load(Ordering::Relaxed) {
            COMMAND => {
                CS.store(DATA, Ordering::Relaxed);
                self.opcode = *bytes.first().ok_or(HalError::ProtocolError)?;
                match bytes {
                    [0x06] => self.write_enabled = true,
                    [0x04] => self.write_enabled = false,
                    [0x05 | 0x9f] => {}
                    [0x03 | 0x02 | 0x20, 0xff, hi, lo] => {
                        let end_distance = 65536 - usize::from(u16::from_be_bytes([*hi, *lo]));
                        self.offset = self
                            .memory
                            .len()
                            .checked_sub(end_distance)
                            .ok_or(HalError::InvalidChannel)?;
                        if self.opcode == 0x20 {
                            if !self.write_enabled || self.offset % 4096 != 0 {
                                return Err(HalError::ProtocolError);
                            }
                            self.memory
                                .get_mut(self.offset..self.offset + 4096)
                                .ok_or(HalError::InvalidChannel)?
                                .fill(0xff);
                            self.write_enabled = false;
                        }
                    }
                    _ => return Err(HalError::InvalidChannel),
                }
            }
            DATA if self.opcode == 0x02 && self.write_enabled => {
                if self.offset % 256 + bytes.len() > 256 {
                    return Err(HalError::ProtocolError);
                }
                for (to, &byte) in self
                    .memory
                    .get_mut(self.offset..self.offset + bytes.len())
                    .ok_or(HalError::InvalidChannel)?
                    .iter_mut()
                    .zip(bytes)
                {
                    *to &= byte;
                }
                self.write_enabled = false;
            }
            _ => return Err(HalError::ProtocolError),
        }
        Ok(())
    }

    fn transfer_in_place(&mut self, data: &mut [u8]) -> Result<(), HalError> {
        if CS.load(Ordering::Relaxed) != DATA {
            return Err(HalError::ProtocolError);
        }
        match self.opcode {
            0x9f if data.len() == 3 => data.copy_from_slice(&self.jedec),
            0x05 if data.len() == 1 => data[0] = u8::from(self.write_enabled) << 1,
            0x03 => data.copy_from_slice(
                self.memory
                    .get(self.offset..self.offset + data.len())
                    .ok_or(HalError::InvalidChannel)?,
            ),
            _ => return Err(HalError::ProtocolError),
        }
        Ok(())
    }
}
