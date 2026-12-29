//! The RTOS heap includes dynamically allocated task stacks. It must not be
//! added to static RAM usage twice. An SDK may provide its own independent
//! allocator through SystemControl.
pub mod external;
pub mod flash;

use crate::device;
use gienah_hal::PlatformHeap;

pub fn platform_heap() -> Option<PlatformHeap> {
    device::with_sys_control(|s| Ok(s.platform_heap()))
        .ok()
        .flatten()
}

/// Low-memory warning policy for a preallocated RTOS: keep an eighth of the
/// configured heap free, with space for a contiguous 1 KiB work buffer (128 B
/// for the small SDK-side Rust heap). Fragmentation is also reported separately.
pub fn headroom_ok(total: usize, free: usize, largest: usize) -> bool {
    if total == 0 || free > total || largest > free {
        return false;
    }
    let reserve = (total / 8).max(128);
    free >= reserve && largest >= reserve.min(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_accounts_for_heap_size_and_contiguity() {
        assert!(headroom_ok(1024, 256, 128));
        assert!(headroom_ok(20480, 4096, 2048));
        assert!(!headroom_ok(20480, 2400, 2100));
        assert!(!headroom_ok(20480, 5000, 768));
        assert!(!headroom_ok(1024, 256, 512));
        assert!(!headroom_ok(0, 0, 0));
    }
}
