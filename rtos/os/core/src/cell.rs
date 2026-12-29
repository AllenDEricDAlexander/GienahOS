use core::cell::UnsafeCell;

/// A short critical section reserves the cell, and a guard releases it even on unwind.
/// The closure can perform I/O without keeping interrupts masked.
pub struct SyncCell<T> {
    value: UnsafeCell<T>,
    borrowed: UnsafeCell<bool>,
}

// Single-core GienahOS ports serialize the reservation with their critical section.
unsafe impl<T: Send> Sync for SyncCell<T> {}

impl<T> SyncCell<T> {
    pub const fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            borrowed: UnsafeCell::new(false),
        }
    }

    pub fn try_with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        let acquired = gienah_kernel::port::with_critical_section(|| unsafe {
            if *self.borrowed.get() {
                false
            } else {
                *self.borrowed.get() = true;
                true
            }
        });
        if !acquired {
            return None;
        }
        struct Release<'a>(&'a UnsafeCell<bool>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                gienah_kernel::port::with_critical_section(|| unsafe {
                    *self.0.get() = false;
                });
            }
        }
        let _release = Release(&self.borrowed);
        // The reservation is exclusive until the closure and its reference have ended.
        Some(f(unsafe { &mut *self.value.get() }))
    }
}
