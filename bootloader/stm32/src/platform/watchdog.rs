#[cfg(feature = "qemu")]
use core::ptr;

#[cfg(feature = "qemu")]
const WATCHDOG_BASE: usize = 0x4000_0000;
#[cfg(feature = "qemu")]
const WATCHDOG_RELOAD: u32 = 25_000_000;
#[cfg(feature = "qemu")]
static CONFIRMED_WATCHDOG: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "qemu")]
pub(super) fn arm_trial_watchdog() {
    // LM3S Luminary watchdog, clocked at 12.5 MHz in QEMU. Two expirations
    // result in a hardware reset if the trial application does not confirm.
    unsafe {
        ptr::write_volatile((WATCHDOG_BASE + 0xC00) as *mut u32, 0x1ACC_E551);
        ptr::write_volatile(WATCHDOG_BASE as *mut u32, WATCHDOG_RELOAD);
        ptr::write_volatile((WATCHDOG_BASE + 0x0C) as *mut u32, 1);
        ptr::write_volatile((WATCHDOG_BASE + 0x08) as *mut u32, 3);
        ptr::write_volatile((WATCHDOG_BASE + 0xC00) as *mut u32, 0);
    }
}

#[cfg(feature = "qemu")]
pub(super) fn allow_confirmed_watchdog_service() {
    // LM3S watchdog enable is sticky until hardware reset. Preserve it and
    // allow the application's health/idle hook to feed it after the confirmed
    // metadata record has been published successfully.
    use core::sync::atomic::Ordering;
    let armed = unsafe { ptr::read_volatile((WATCHDOG_BASE + 0x08) as *const u32) & 3 == 3 };
    if armed {
        CONFIRMED_WATCHDOG.store(true, Ordering::Release);
        feed_watchdog();
    }
}

#[cfg(feature = "qemu")]
fn feed_watchdog() {
    unsafe {
        ptr::write_volatile((WATCHDOG_BASE + 0xC00) as *mut u32, 0x1ACC_E551);
        ptr::write_volatile((WATCHDOG_BASE + 0x0C) as *mut u32, 1);
        ptr::write_volatile((WATCHDOG_BASE + 0xC00) as *mut u32, 0);
    }
}

/// Feed the immutable trial watchdog only after durable confirmation.
/// An idle or OS watchdog hook can call this continuously; repeated calls
/// before confirmation never touch the hardware watchdog.
#[cfg(feature = "qemu")]
pub fn service_watchdog() {
    use core::sync::atomic::Ordering;
    if CONFIRMED_WATCHDOG.load(Ordering::Acquire)
        && unsafe { ptr::read_volatile((WATCHDOG_BASE + 0x04) as *const u32) } < WATCHDOG_RELOAD / 2
    {
        feed_watchdog();
    }
}

#[cfg(not(feature = "qemu"))]
pub(super) fn arm_trial_watchdog() {}
#[cfg(not(feature = "qemu"))]
pub(super) fn allow_confirmed_watchdog_service() {}
#[cfg(not(feature = "qemu"))]
pub fn service_watchdog() {}
