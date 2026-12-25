use crate::JOURNAL_PAGE_BYTES;
use core::ptr;
use gienah_bootloader::{JournalStorage, JOURNAL_RECORD_BYTES};

#[cfg(feature = "qemu")]
const JOURNAL_BASE: u32 = 0x2000_F800;
#[cfg(feature = "qemu")]
const QEMU_FACTORY_SEED: u32 = 0x0003_F800;
#[cfg(not(feature = "qemu"))]
const JOURNAL_BASE: u32 = 0x0800_F800;

#[derive(Debug, Clone, Copy)]
pub(super) struct JournalPageError;

pub(super) struct PageStorage;

impl PageStorage {
    fn address(page: usize, offset: usize, size: usize) -> Result<u32, JournalPageError> {
        if page >= 2
            || offset
                .checked_add(size)
                .filter(|&end| end <= JOURNAL_PAGE_BYTES)
                .is_none()
        {
            return Err(JournalPageError);
        }
        Ok(JOURNAL_BASE + (page * JOURNAL_PAGE_BYTES + offset) as u32)
    }

    #[cfg(feature = "qemu")]
    pub(super) fn initialize_retained_pages() {
        // QEMU's Stellaris ROM is populated by the host -kernel loader and its
        // flash controller is unimplemented. Reserve an SRAM window excluded
        // from both linkers and seed it only on a fresh emulation instance.
        let journal_bytes = 2 * JOURNAL_PAGE_BYTES;
        let is_fresh = (0..journal_bytes)
            .all(|i| unsafe { ptr::read_volatile((JOURNAL_BASE as usize + i) as *const u8) == 0 });
        if is_fresh {
            for i in 0..journal_bytes {
                let value =
                    unsafe { ptr::read_volatile((QEMU_FACTORY_SEED as usize + i) as *const u8) };
                unsafe {
                    ptr::write_volatile((JOURNAL_BASE as usize + i) as *mut u8, value);
                }
            }
        }
    }
}

impl JournalStorage for PageStorage {
    type Error = JournalPageError;

    fn read(
        &mut self,
        page: usize,
        record: &mut [u8; JOURNAL_RECORD_BYTES],
    ) -> Result<(), Self::Error> {
        let address = Self::address(page, 0, record.len())?;
        for (index, byte) in record.iter_mut().enumerate() {
            *byte = unsafe { ptr::read_volatile((address as usize + index) as *const u8) };
        }
        Ok(())
    }

    fn erase(&mut self, page: usize) -> Result<(), Self::Error> {
        let address = Self::address(page, 0, JOURNAL_PAGE_BYTES)?;
        #[cfg(feature = "qemu")]
        for index in 0..JOURNAL_PAGE_BYTES {
            unsafe { ptr::write_volatile((address as usize + index) as *mut u8, 0xFF) };
        }
        #[cfg(not(feature = "qemu"))]
        stm32_flash::erase_page(address)?;
        Ok(())
    }

    fn program(&mut self, page: usize, offset: usize, bytes: &[u8]) -> Result<(), Self::Error> {
        let address = Self::address(page, offset, bytes.len())?;
        if address & 1 != 0 || bytes.len() & 1 != 0 {
            return Err(JournalPageError);
        }

        #[cfg(feature = "qemu")]
        for (index, &byte) in bytes.iter().enumerate() {
            let location = (address as usize + index) as *mut u8;
            let previous = unsafe { ptr::read_volatile(location) };
            if previous & byte != byte {
                return Err(JournalPageError);
            }
            unsafe { ptr::write_volatile(location, byte) };
        }
        #[cfg(not(feature = "qemu"))]
        stm32_flash::program(address, bytes)?;
        Ok(())
    }
}

#[cfg(not(feature = "qemu"))]
mod stm32_flash {
    use super::JournalPageError;
    use core::ptr;

    const KEYR: *mut u32 = 0x4002_2004 as *mut u32;
    const SR: *mut u32 = 0x4002_200C as *mut u32;
    const CR: *mut u32 = 0x4002_2010 as *mut u32;
    const AR: *mut u32 = 0x4002_2014 as *mut u32;
    const BUSY: u32 = 1 << 0;
    const ERRORS: u32 = (1 << 2) | (1 << 4);
    const EOP: u32 = 1 << 5;
    const PROGRAM: u32 = 1;
    const PAGE_ERASE: u32 = 1 << 1;
    const START: u32 = 1 << 6;
    const LOCK: u32 = 1 << 7;

    unsafe fn wait_ready() -> Result<(), JournalPageError> {
        for _ in 0..1_000_000 {
            if ptr::read_volatile(SR) & BUSY == 0 {
                if ptr::read_volatile(SR) & ERRORS != 0 {
                    return Err(JournalPageError);
                }
                return Ok(());
            }
        }
        Err(JournalPageError)
    }

    unsafe fn with_unlocked(
        operation: impl FnOnce() -> Result<(), JournalPageError>,
    ) -> Result<(), JournalPageError> {
        cortex_m::interrupt::free(|_| {
            ptr::write_volatile(SR, ERRORS | EOP);
            wait_ready()?;
            if ptr::read_volatile(CR) & LOCK != 0 {
                ptr::write_volatile(KEYR, 0x4567_0123);
                ptr::write_volatile(KEYR, 0xCDEF_89AB);
            }
            if ptr::read_volatile(CR) & LOCK != 0 {
                return Err(JournalPageError);
            }
            let result = operation();
            ptr::write_volatile(CR, LOCK);
            result
        })
    }

    pub fn erase_page(address: u32) -> Result<(), JournalPageError> {
        unsafe {
            with_unlocked(|| {
                ptr::write_volatile(CR, PAGE_ERASE);
                ptr::write_volatile(AR, address);
                ptr::write_volatile(CR, PAGE_ERASE | START);
                wait_ready()
            })
        }
    }

    pub fn program(address: u32, bytes: &[u8]) -> Result<(), JournalPageError> {
        unsafe {
            with_unlocked(|| {
                ptr::write_volatile(CR, PROGRAM);
                for (index, chunk) in bytes.chunks_exact(2).enumerate() {
                    let location = (address as usize + 2 * index) as *mut u16;
                    let value = u16::from_le_bytes([chunk[0], chunk[1]]);
                    if ptr::read_volatile(location) != 0xFFFF {
                        return Err(JournalPageError);
                    }
                    // STM32F1 programs erased halfwords only. Leave erased data intact.
                    if value != 0xFFFF {
                        ptr::write_volatile(location, value);
                        wait_ready()?;
                        if ptr::read_volatile(location) != value {
                            return Err(JournalPageError);
                        }
                    }
                }
                Ok(())
            })
        }
    }
}
