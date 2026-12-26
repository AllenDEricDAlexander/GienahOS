use super::{
    journal, reset,
    storage::{stm32_flash, PageStorage},
    uart,
};
use crate::{recovery, JOURNAL_PAGE_BYTES, SLOT_A};
use core::ptr;
use gienah_bootloader::{BootState, JournalError, JournalStorage, Slot};
use recovery::{Error, Flash, Transport};

const SYNC: &[u8] = b"GNUP";
const ACK: u8 = 0x06;
const NAK: u8 = 0x15;
const SYS_CSR: *mut u32 = 0xE000_E010 as *mut u32;
const SYS_RVR: *mut u32 = 0xE000_E014 as *mut u32;
const SYS_CVR: *mut u32 = 0xE000_E018 as *mut u32;

fn feed_watchdog() {
    // Refresh if IWDG is enabled by hardware option bytes. This key
    // neither enables nor reconfigures a disabled watchdog.
    unsafe { ptr::write_volatile(0x4000_3000 as *mut u32, 0xAAAA) }
}

struct Timer {
    ticks: u32,
    polls: u32,
}

impl Timer {
    fn start() -> Self {
        // Reset starts on HSI (8 MHz). Poll SysTick without generating IRQs.
        unsafe {
            ptr::write_volatile(SYS_RVR, 7999);
            ptr::write_volatile(SYS_CVR, 0);
            ptr::write_volatile(SYS_CSR, 5);
        }
        Self { ticks: 0, polls: 0 }
    }

    fn elapsed(&mut self, ms: u32) -> bool {
        if unsafe { ptr::read_volatile(SYS_CSR) } & (1 << 16) != 0 {
            self.ticks += 1;
            feed_watchdog();
        }
        self.polls += 1;
        // A bounded fallback covers a stopped or unimplemented SysTick.
        // At the physical 8 MHz reset clock this is longer than the intended
        // deadline, since an individual polling iteration takes many cycles.
        if self.polls & 0x1fff == 0 {
            feed_watchdog();
        }
        self.ticks >= ms || self.polls >= ms * 8000
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        unsafe { ptr::write_volatile(SYS_CSR, 0) }
    }
}

fn handshake() -> bool {
    let mut timer = Timer::start();
    let mut matched = 0;
    while !timer.elapsed(1500) {
        match uart::byte_in() {
            Ok(Some(byte)) if byte == SYNC[matched] => {
                matched += 1;
                if matched == SYNC.len() {
                    return true;
                }
            }
            Ok(Some(b'G')) => matched = 1,
            Ok(Some(_)) | Err(_) => matched = 0,
            Ok(None) => {}
        }
    }
    false
}

struct Serial;

impl Transport for Serial {
    fn read(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
        let mut timer = Timer::start();
        for byte in bytes {
            loop {
                if timer.elapsed(4000) {
                    return Err(Error::Transport);
                }
                if let Some(received) = uart::byte_in()? {
                    *byte = received;
                    break;
                }
            }
        }
        Ok(())
    }

    fn ack(&mut self) {
        uart::byte_out(ACK);
    }
}

struct ApplicationFlash;

impl ApplicationFlash {
    fn address(offset: usize, count: usize) -> Result<u32, Error> {
        offset
            .checked_add(count)
            .filter(|&end| end <= SLOT_A.1)
            .map(|_| SLOT_A.0 + offset as u32)
            .ok_or(Error::Storage)
    }
}

impl Flash for ApplicationFlash {
    fn erase(&mut self, offset: usize) -> Result<(), Error> {
        if offset % JOURNAL_PAGE_BYTES != 0 {
            return Err(Error::Storage);
        }
        let address = Self::address(offset, JOURNAL_PAGE_BYTES)?;
        feed_watchdog();
        stm32_flash::erase_page(address).map_err(|_| Error::Storage)
    }

    fn program(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Error> {
        if offset & 1 != 0 || bytes.len() & 1 != 0 {
            return Err(Error::Storage);
        }
        let address = Self::address(offset, bytes.len())?;
        feed_watchdog();
        stm32_flash::program(address, bytes).map_err(|_| Error::Storage)
    }

    fn read(&mut self, offset: usize, bytes: &mut [u8]) -> Result<(), Error> {
        let address = Self::address(offset, bytes.len())?;
        feed_watchdog();
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = unsafe { ptr::read_volatile((address as usize + i) as *const u8) };
        }
        Ok(())
    }

    fn publish(&mut self, image_crc: u32) -> Result<(), Error> {
        let mut journal = journal();
        match journal.load() {
            Ok(_) => {}
            // An independently received, verified image can recover both
            // corrupt metadata pages. Never erase them before verifying it.
            Err(JournalError::Conflict | JournalError::Corrupt) => {
                let mut pages = PageStorage;
                pages.erase(0).map_err(|_| Error::Storage)?;
                pages.erase(1).map_err(|_| Error::Storage)?;
            }
            Err(_) => return Err(Error::Storage),
        }
        journal
            .commit(BootState::factory(Slot::A, image_crc))
            .map(|_| ())
            .map_err(|_| Error::Storage)
    }
}

/// Offer a bounded startup window. If boot selection fails, remain in recovery.
/// Only the app slot and its journal are written. External Flash and EEPROM
/// are outside this controller and are untouched.
pub fn serial_recovery(mut required: bool) {
    loop {
        uart::line("BOOT UPDATE WAIT");
        if handshake() {
            required = true;
            uart::line("BOOT UPDATE READY GNS1");
            match recovery::install(&mut Serial, &mut ApplicationFlash) {
                Ok(()) => {
                    uart::line("BOOT UPDATE OK");
                    uart::flush();
                    reset();
                }
                Err(error) => {
                    uart::byte_out(NAK);
                    match error {
                        Error::Transport => uart::line("BOOT UPDATE TRANSPORT"),
                        Error::Header => uart::line("BOOT UPDATE HEADER"),
                        Error::Frame => uart::line("BOOT UPDATE FRAME"),
                        Error::Image => uart::line("BOOT UPDATE IMAGE"),
                        Error::Storage => uart::line("BOOT UPDATE STORAGE"),
                    }
                }
            }
        }
        if !required {
            return;
        }
    }
}
