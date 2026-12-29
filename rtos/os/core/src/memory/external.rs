//! Managed volatile application buffers on an optionally attached external RAM
//! bank. Allocation metadata stays in internal RAM and the driver lends the
//! memory only while its shared bus is reserved.

use crate::cell::SyncCell;
use core::cell::UnsafeCell;
use gienah_hal::HalError;
use gienah_kernel::port;

const MAX_ALLOCATIONS: usize = 16;

/// A board adapter for addressable, initialized 16-bit external memory.
/// The callback must be invoked exactly once with the requested slice on
/// success, and the memory must remain accessible until it returns.
pub trait ExternalRam: Send {
    fn words(&self) -> usize;
    fn with_words(
        &mut self,
        offset: usize,
        count: usize,
        access: &mut dyn FnMut(&mut [u16]),
    ) -> Result<(), HalError>;
}

#[derive(Clone, Copy)]
struct Extent {
    offset: usize,
    words: usize,
}

impl Extent {
    const EMPTY: Self = Self {
        offset: 0,
        words: 0,
    };
    fn end(self) -> usize {
        self.offset + self.words
    }
}

struct Allocations {
    words: usize,
    slots: [Extent; MAX_ALLOCATIONS],
    failed: usize,
    peak_words: usize,
}

impl Allocations {
    const fn new() -> Self {
        Self {
            words: 0,
            slots: [Extent::EMPTY; MAX_ALLOCATIONS],
            failed: 0,
            peak_words: 0,
        }
    }

    fn next_at_or_after(&self, offset: usize) -> Option<Extent> {
        self.slots
            .iter()
            .copied()
            .filter(|s| s.words != 0 && s.offset >= offset)
            .min_by_key(|s| s.offset)
    }

    fn reserve(&mut self, words: usize) -> Option<(usize, Extent)> {
        let slot = self.slots.iter().position(|s| s.words == 0)?;
        let mut offset = 0;
        loop {
            match self.next_at_or_after(offset) {
                Some(next) if words > next.offset - offset => offset = next.end(),
                _ => break,
            }
        }
        if words > self.words - offset {
            return None;
        }
        let extent = Extent { offset, words };
        self.slots[slot] = extent;
        self.peak_words = self.peak_words.max(self.used());
        Some((slot, extent))
    }

    fn used(&self) -> usize {
        self.slots.iter().map(|s| s.words).sum()
    }

    fn stats(&self) -> Stats {
        let mut offset = 0;
        let mut largest = 0;
        while let Some(next) = self.next_at_or_after(offset) {
            largest = largest.max(next.offset - offset);
            offset = next.end();
        }
        let used = self.used();
        Stats {
            total_bytes: self.words * 2,
            used_bytes: used * 2,
            largest_free_bytes: largest.max(self.words - offset) * 2,
            active_allocations: self.slots.iter().filter(|s| s.words > 0).count(),
            failed_allocations: self.failed,
            peak_used_bytes: self.peak_words * 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    pub total_bytes: usize,
    pub used_bytes: usize,
    pub largest_free_bytes: usize,
    pub active_allocations: usize,
    pub failed_allocations: usize,
    pub peak_used_bytes: usize,
}

/// An external allocation pool with a fixed-size extent table. The driver is
/// attached once at boot and cannot be detached while applications use it.
pub struct Pool {
    allocations: UnsafeCell<Allocations>,
    driver: SyncCell<Option<&'static mut dyn ExternalRam>>,
}

// Safety: metadata access is restricted to short kernel critical sections,
// and the separate driver cell reserves its mutable borrow for I/O.
unsafe impl Sync for Pool {}

impl Pool {
    pub fn new() -> Self {
        Self {
            allocations: UnsafeCell::new(Allocations::new()),
            driver: SyncCell::new(None),
        }
    }

    fn metadata<R>(&self, f: impl FnOnce(&mut Allocations) -> R) -> R {
        port::with_critical_section(|| {
            // The kernel port serializes all access to this metadata.
            f(unsafe { &mut *self.allocations.get() })
        })
    }

    pub fn attach(&self, ram: &'static mut dyn ExternalRam) -> Result<(), HalError> {
        let words = ram.words();
        if words == 0 || words > isize::MAX as usize / 2 {
            return Err(HalError::InvalidChannel);
        }
        self.driver
            .try_with(|driver| {
                if driver.is_some() {
                    return Err(HalError::Busy);
                }
                *driver = Some(ram);
                self.metadata(|state| state.words = words);
                Ok(())
            })
            .unwrap_or(Err(HalError::Busy))
    }

    pub fn stats(&self) -> Option<Stats> {
        self.metadata(|state| (state.words != 0).then(|| state.stats()))
    }

    /// Allocate a byte-oriented buffer. The backing storage is rounded up to
    /// a complete word and can also be borrowed through the word API.
    pub fn allocate_bytes(&self, bytes: usize) -> Result<Buffer<'_>, HalError> {
        let words = bytes / 2 + bytes % 2;
        self.allocate(words)
    }

    /// Allocate zeroed words without consuming internal heap or task stack
    /// space. The returned handle releases its extent when dropped.
    pub fn allocate(&self, words: usize) -> Result<Buffer<'_>, HalError> {
        if words == 0 {
            return Err(HalError::InvalidChannel);
        }
        let (slot, extent) = self.metadata(|state| {
            if state.words == 0 {
                return Err(HalError::NotAttached);
            }
            state.reserve(words).ok_or_else(|| {
                state.failed = state.failed.saturating_add(1);
                HalError::NoCapacity
            })
        })?;
        let mut buffer = Buffer {
            pool: self,
            slot,
            extent,
        };
        if let Err(error) = buffer.with_words(|data| data.fill(0)) {
            self.metadata(|state| state.failed = state.failed.saturating_add(1));
            // Drop reclaims the extent even when another task owns the bus.
            return Err(error);
        }
        Ok(buffer)
    }
}

impl Default for Pool {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Buffer<'a> {
    pool: &'a Pool,
    slot: usize,
    extent: Extent,
}

impl Buffer<'_> {
    pub fn words(&self) -> usize {
        self.extent.words
    }

    pub fn bytes(&self) -> usize {
        self.words() * 2
    }

    /// Byte view of the same allocation, including any padding of its final
    /// word. Both views have the same bus lease and exclusive mutable borrow.
    pub fn with_bytes(&mut self, access: impl FnOnce(&mut [u8])) -> Result<(), HalError> {
        self.with_words(|words| {
            // SAFETY: all bytes of initialized u16 words are valid u8
            // values. The exclusive borrow is shortened to this callback.
            let bytes = unsafe {
                core::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), words.len() * 2)
            };
            access(bytes);
        })
    }

    /// Lend the words for a synchronous operation. Callbacks must be short
    /// and must not wait for another external-memory or shared-bus operation.
    pub fn with_words(&mut self, access: impl FnOnce(&mut [u16])) -> Result<(), HalError> {
        self.with_range(0, self.extent.words, access)
    }

    /// Access a checked subrange. Mutable references cannot escape the
    /// driver's lease, so the bus may be handed to another device afterward.
    pub fn with_range(
        &mut self,
        offset: usize,
        count: usize,
        access: impl FnOnce(&mut [u16]),
    ) -> Result<(), HalError> {
        if count == 0 || offset > self.extent.words || count > self.extent.words - offset {
            return Err(HalError::InvalidChannel);
        }
        self.pool
            .driver
            .try_with(|driver| {
                let driver = driver.as_deref_mut().ok_or(HalError::NotAttached)?;
                let mut access = Some(access);
                driver.with_words(self.extent.offset + offset, count, &mut |words| {
                    if words.len() == count {
                        if let Some(access) = access.take() {
                            access(words);
                        }
                    }
                })?;
                if access.is_some() {
                    return Err(HalError::ProtocolError);
                }
                Ok(())
            })
            .unwrap_or(Err(HalError::Busy))
    }

    pub fn read(&mut self, offset: usize, dest: &mut [u16]) -> Result<(), HalError> {
        self.with_range(offset, dest.len(), |words| dest.copy_from_slice(words))
    }

    pub fn write(&mut self, offset: usize, source: &[u16]) -> Result<(), HalError> {
        self.with_range(offset, source.len(), |words| words.copy_from_slice(source))
    }
}

impl Drop for Buffer<'_> {
    fn drop(&mut self) {
        self.pool
            .metadata(|state| state.slots[self.slot] = Extent::EMPTY);
    }
}

/// Board-provided optional external arena for applications and services.
// The pinned Xtensa compiler supports this static initializer but cannot
// construct an Option<&mut dyn ExternalRam> inside a const fn.
pub static EXTERNAL_RAM: Pool = Pool {
    allocations: UnsafeCell::new(Allocations::new()),
    driver: SyncCell::new(None),
};

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram([u16; 128]);
    impl ExternalRam for Ram {
        fn words(&self) -> usize {
            self.0.len()
        }
        fn with_words(
            &mut self,
            offset: usize,
            count: usize,
            access: &mut dyn FnMut(&mut [u16]),
        ) -> Result<(), HalError> {
            access(&mut self.0[offset..offset + count]);
            Ok(())
        }
    }

    #[test]
    fn extents_reuse_and_zero_memory_without_aliasing() {
        let pool = Pool::new();
        assert!(matches!(pool.allocate(1), Err(HalError::NotAttached)));
        pool.attach(Box::leak(Box::new(Ram([0xffff; 128]))))
            .unwrap();
        let mut a = pool.allocate(16).unwrap();
        let mut b = pool.allocate(32).unwrap();
        a.write(0, &[1, 2, 3]).unwrap();
        b.write(0, &[4, 5, 6]).unwrap();
        assert!(matches!(pool.allocate(81), Err(HalError::NoCapacity)));
        drop(a);
        let mut c = pool.allocate(8).unwrap();
        let mut got = [99; 8];
        c.read(0, &mut got).unwrap();
        assert_eq!(got, [0; 8]);
        b.read(0, &mut got[..3]).unwrap();
        assert_eq!(&got[..3], &[4, 5, 6]);
        assert_eq!(b.read(31, &mut got), Err(HalError::InvalidChannel));
        assert_eq!(b.write(usize::MAX, &[0]), Err(HalError::InvalidChannel));
        assert_eq!(pool.stats().unwrap().largest_free_bytes, 160);
        drop(c);
        drop(b);
        let s = pool.stats().unwrap();
        assert_eq!(s.total_bytes, 256);
        assert_eq!(s.used_bytes, 0);
        assert_eq!(s.largest_free_bytes, 256);
        assert_eq!(s.peak_used_bytes, 96);
        assert_eq!(s.failed_allocations, 1);
    }

    #[test]
    fn byte_view_and_exhausted_slot_table_are_checked() {
        let pool = Pool::new();
        pool.attach(Box::leak(Box::new(Ram([0; 128])))).unwrap();
        assert!(matches!(
            pool.allocate_bytes(0),
            Err(HalError::InvalidChannel)
        ));
        let mut odd = pool.allocate_bytes(5).unwrap();
        assert_eq!(odd.bytes(), 6);
        odd.with_bytes(|bytes| {
            bytes[..5].copy_from_slice(&[1, 2, 3, 4, 5]);
        })
        .unwrap();
        odd.with_bytes(|bytes| assert_eq!(bytes, &[1, 2, 3, 4, 5, 0]))
            .unwrap();
        let mut remaining = Vec::new();
        for _ in 1..MAX_ALLOCATIONS {
            remaining.push(pool.allocate(1).unwrap());
        }
        assert!(matches!(pool.allocate(1), Err(HalError::NoCapacity)));
        drop(odd);
        assert!(pool.allocate(2).is_ok());
        assert_eq!(remaining.len(), MAX_ALLOCATIONS - 1);
    }

    #[test]
    fn busy_driver_reclaims_failed_allocation_and_drop_needs_no_bus() {
        let pool = Pool::new();
        pool.attach(Box::leak(Box::new(Ram([0; 128])))).unwrap();
        let mut a = pool.allocate(16).unwrap();
        let b = pool.allocate(16).unwrap();
        a.with_words(|_| {
            assert!(matches!(pool.allocate(16), Err(HalError::Busy)));
            drop(b);
            assert_eq!(pool.stats().unwrap().active_allocations, 1);
        })
        .unwrap();
        assert!(pool.allocate(112).is_ok());
    }
}
