//! QEMU retained SRAM with independent erase/program journal pages.
use core::ptr;
use gienah_bootloader::{JournalStorage, JOURNAL_RECORD_BYTES};

use crate::{FACTORY_SEED, JOURNAL_PAGE_BYTES};

pub(crate) const JOURNAL_BASE: u32 = 0x6200_0000;

#[derive(Debug, Clone, Copy)]
pub(crate) struct StorageError;

pub(crate) struct PageStorage;

impl PageStorage {
    fn address(page: usize, offset: usize, size: usize) -> Result<usize, StorageError> {
        if page >= 2
            || offset
                .checked_add(size)
                .filter(|&end| end <= JOURNAL_PAGE_BYTES)
                .is_none()
        {
            return Err(StorageError);
        }
        Ok(JOURNAL_BASE as usize + page * JOURNAL_PAGE_BYTES + offset)
    }

    pub(crate) fn seed_on_cold_start() {
        let total = JOURNAL_PAGE_BYTES * 2;
        let fresh = (0..total)
            .all(|i| unsafe { ptr::read_volatile((JOURNAL_BASE as usize + i) as *const u8) == 0 });
        if fresh {
            for i in 0..total {
                let value = unsafe { ptr::read_volatile((FACTORY_SEED as usize + i) as *const u8) };
                unsafe {
                    ptr::write_volatile((JOURNAL_BASE as usize + i) as *mut u8, value);
                }
            }
        }
    }
}

impl JournalStorage for PageStorage {
    type Error = StorageError;

    fn read(
        &mut self,
        page: usize,
        record: &mut [u8; JOURNAL_RECORD_BYTES],
    ) -> Result<(), StorageError> {
        let address = Self::address(page, 0, record.len())?;
        for (index, byte) in record.iter_mut().enumerate() {
            *byte = unsafe { ptr::read_volatile((address + index) as *const u8) };
        }
        Ok(())
    }

    fn erase(&mut self, page: usize) -> Result<(), StorageError> {
        let address = Self::address(page, 0, JOURNAL_PAGE_BYTES)?;
        for i in 0..JOURNAL_PAGE_BYTES {
            unsafe {
                ptr::write_volatile((address + i) as *mut u8, 0xFF);
            }
        }
        Ok(())
    }

    fn program(&mut self, page: usize, offset: usize, data: &[u8]) -> Result<(), StorageError> {
        let address = Self::address(page, offset, data.len())?;
        for (index, &byte) in data.iter().enumerate() {
            let location = (address + index) as *mut u8;
            let before = unsafe { ptr::read_volatile(location) };
            if before & byte != byte {
                return Err(StorageError);
            }
            unsafe {
                ptr::write_volatile(location, byte);
            }
        }
        // Commit ordering is maintained across guest resets.
        unsafe {
            core::arch::asm!("memw", options(nostack));
        }
        Ok(())
    }
}
