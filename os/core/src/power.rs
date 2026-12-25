//! Idle sleep policy. A short-lived guard lets a peripheral forbid WFI/waiti
//! without disabling preemption. This is light sleep, not tick suppression.
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use gienah_kernel::{port, scheduler};

static LOCKS: AtomicU32 = AtomicU32::new(0);
static SLEEPS: AtomicU32 = AtomicU32::new(0);

#[derive(Debug)]
#[must_use = "keep the guard alive until the operation completes"]
pub struct WakeLock(());

impl Drop for WakeLock {
    fn drop(&mut self) {
        port::with_critical_section(|| LOCKS.store(LOCKS.load(Relaxed) - 1, Relaxed));
    }
}

pub fn stay_awake() -> WakeLock {
    port::with_critical_section(|| {
        LOCKS.store(
            LOCKS
                .load(Relaxed)
                .checked_add(1)
                .expect("wake lock overflow"),
            Relaxed,
        );
    });
    WakeLock(())
}

pub fn wake_locks() -> u32 {
    LOCKS.load(Relaxed)
}
pub fn idle_waits() -> u32 {
    SLEEPS.load(Relaxed)
}

fn allow_wait() -> bool {
    if wake_locks() != 0 {
        return false;
    }
    SLEEPS.store(idle_waits().wrapping_add(1), Relaxed);
    true
}

pub(crate) fn init() {
    scheduler::set_idle_wait_hook(Some(allow_wait));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_locks_release_only_on_last_drop() {
        let a = stay_awake();
        let b = stay_awake();
        assert_eq!(wake_locks(), 2);
        drop(a);
        assert!(!allow_wait());
        drop(b);
        assert!(allow_wait());
    }
}
