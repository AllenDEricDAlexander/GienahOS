//! FreeRTOS-style 32-bit Event Flag Group (`event_groups.c`: `xEventGroupSetBits`, `xEventGroupWaitBits`).
//!
//! Built atop `gienah-kernel`'s priority-ordered [`WaitQueue`] extension API without any hardware coupling.

use core::cell::UnsafeCell;

use gienah_kernel::config::MAX_TASKS;
use gienah_kernel::port;
use gienah_kernel::scheduler;
use gienah_kernel::sync::{remaining_wait_ticks, WaitQueue};
use gienah_kernel::{KernelError, TaskId, Timeout};

/// Matching condition for [`EventGroup::wait_bits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventWaitMode {
    /// Unblock as soon as **any** bit in `mask` becomes set (`xWaitForAllBits = pdFALSE`).
    Any,
    /// Unblock only when **all** bits in `mask` are simultaneously set (`xWaitForAllBits = pdTRUE`).
    All,
}

struct EventInner {
    bits: u32,
    waiters: WaitQueue,
}

/// Multi-task & ISR-safe 32-bit Event Flag Group.
pub struct EventGroup {
    inner: UnsafeCell<EventInner>,
}

unsafe impl Send for EventGroup {}
unsafe impl Sync for EventGroup {}

enum WaitPoll {
    Matched(u32),
    Failed(KernelError),
    Blocked(TaskId),
}

impl EventGroup {
    pub const fn new(initial_bits: u32) -> Self {
        Self {
            inner: UnsafeCell::new(EventInner {
                bits: initial_bits,
                waiters: WaitQueue::new(),
            }),
        }
    }

    #[inline]
    fn matches(current: u32, mask: u32, mode: EventWaitMode) -> bool {
        match mode {
            EventWaitMode::Any => (current & mask) != 0,
            EventWaitMode::All => (current & mask) == mask,
        }
    }

    /// Read current event bits (`xEventGroupGetBits`).
    pub fn get_bits(&self) -> u32 {
        port::with_critical_section(|| unsafe { (*self.inner.get()).bits })
    }

    /// Clear `mask` bits atomically, returning the previous bit pattern (`xEventGroupClearBits`).
    pub fn clear_bits(&self, mask: u32) -> u32 {
        port::with_critical_section(|| unsafe {
            let eg = &mut *self.inner.get();
            let prev = eg.bits;
            eg.bits &= !mask;
            prev
        })
    }

    /// Set `mask` bits from task context and wake waiting tasks (`xEventGroupSetBits`).
    pub fn set_bits(&self, mask: u32) -> u32 {
        let (bits, preempt) = self.set_bits_from_isr(mask);
        if preempt {
            port::yield_cpu();
        }
        bits
    }

    /// Set `mask` bits from an ISR (`xEventGroupSetBitsFromISR`), returning `(new_bits, higher_prio_woken)`.
    pub fn set_bits_from_isr(&self, mask: u32) -> (u32, bool) {
        port::with_critical_section(|| unsafe {
            let eg = &mut *self.inner.get();
            eg.bits |= mask;
            let cur_bits = eg.bits;

            // Wake all waiters in priority order so every task whose Any/All mask is now met can re-evaluate.
            let mut woken_higher = false;
            let mut woken_ids: [Option<TaskId>; MAX_TASKS] = [None; MAX_TASKS];
            let mut n = 0usize;
            while let Some(id) = eg.waiters.pop_highest_priority_locked() {
                woken_ids[n] = Some(id);
                n += 1;
            }
            for id in woken_ids[..n].iter().flatten() {
                if scheduler::unblock_task_locked(*id) {
                    woken_higher = true;
                }
            }
            (cur_bits, woken_higher)
        })
    }

    /// Wait until `mask` satisfies `mode` (`Any` or `All`), optionally clearing `mask` on match.
    /// Returns the matched bit pattern (prior to clearing if `clear_on_exit` is `true`).
    pub fn wait_bits(
        &self,
        mask: u32,
        mode: EventWaitMode,
        clear_on_exit: bool,
        timeout: Timeout,
    ) -> Result<u32, KernelError> {
        if mask == 0 {
            return Ok(self.get_bits());
        }
        let start_tick = scheduler::tick_count();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let eg = &mut *self.inner.get();
                if Self::matches(eg.bits, mask, mode) {
                    let matched = eg.bits;
                    if clear_on_exit {
                        eg.bits &= !mask;
                    }
                    return WaitPoll::Matched(matched);
                }

                let now = scheduler::tick_count();
                match remaining_wait_ticks(timeout, start_tick, now) {
                    Err(()) => {
                        if timeout == Timeout::Immediate {
                            WaitPoll::Failed(KernelError::WouldBlock)
                        } else {
                            WaitPoll::Failed(KernelError::Timeout)
                        }
                    }
                    Ok(rem) => match scheduler::current_task_id() {
                        Some(cur) => {
                            eg.waiters.insert(cur);
                            scheduler::block_current_task_locked(rem);
                            WaitPoll::Blocked(cur)
                        }
                        None => WaitPoll::Failed(KernelError::NotInTaskContext),
                    },
                }
            });

            match poll {
                WaitPoll::Matched(bits) => return Ok(bits),
                WaitPoll::Failed(e) => return Err(e),
                WaitPoll::Blocked(cur) => {
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe {
                        (*self.inner.get()).waiters.remove(cur);
                    });
                }
            }
        }
    }
}
