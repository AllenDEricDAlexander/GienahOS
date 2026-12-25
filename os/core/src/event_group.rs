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
    // A blocked task needs its mask; a released one needs the snapshot
    // from the exact moment the condition was satisfied. Reuse the slot.
    values: [u32; MAX_TASKS],
    all: u32,
    clear: u32,
    delivered: u32,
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

const _: () = assert!(MAX_TASKS <= u32::BITS as usize);

impl EventGroup {
    pub const fn new(initial_bits: u32) -> Self {
        Self {
            inner: UnsafeCell::new(EventInner {
                bits: initial_bits,
                waiters: WaitQueue::new(),
                values: [0; MAX_TASKS],
                all: 0,
                clear: 0,
                delivered: 0,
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
            port::request_yield();
        }
        bits
    }

    /// Set `mask` bits from an ISR (`xEventGroupSetBitsFromISR`), returning `(new_bits, higher_prio_woken)`.
    pub fn set_bits_from_isr(&self, mask: u32) -> (u32, bool) {
        port::with_critical_section(|| unsafe {
            let eg = &mut *self.inner.get();
            eg.bits |= mask;
            let cur_bits = eg.bits;

            // Deliver one shared snapshot before clearing the union of masks.
            // A waiter with a different mask must stay asleep.
            let mut woken_higher = false;
            let mut clear_mask = 0;
            while let Some(id) = eg.waiters.pop_matching_locked(|id| {
                let i = id.slot_index();
                let mode = if eg.all & (1 << i) != 0 {
                    EventWaitMode::All
                } else {
                    EventWaitMode::Any
                };
                Self::matches(cur_bits, eg.values[i], mode)
            }) {
                let i = id.slot_index();
                if eg.clear & (1 << i) != 0 {
                    clear_mask |= eg.values[i];
                }
                eg.values[i] = cur_bits;
                eg.delivered |= 1 << i;
                woken_higher |= scheduler::unblock_task_locked(id);
            }
            eg.bits &= !clear_mask;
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
        let can_block = scheduler::can_block();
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
                    Err(error) => WaitPoll::Failed(error),
                    Ok(_) if !can_block => WaitPoll::Failed(KernelError::NotInTaskContext),
                    Ok(rem) => match eg.waiters.block_current_locked(rem) {
                        Ok(cur) => {
                            let i = cur.slot_index();
                            let flag = 1u32 << i;
                            eg.values[i] = mask;
                            eg.all = (eg.all & !flag)
                                | if mode == EventWaitMode::All { flag } else { 0 };
                            eg.clear = (eg.clear & !flag) | if clear_on_exit { flag } else { 0 };
                            eg.delivered &= !flag;
                            WaitPoll::Blocked(cur)
                        }
                        Err(e) => WaitPoll::Failed(e),
                    },
                }
            });

            match poll {
                WaitPoll::Matched(bits) => return Ok(bits),
                WaitPoll::Failed(e) => return Err(e),
                WaitPoll::Blocked(cur) => {
                    port::yield_cpu();
                    let delivered = port::with_critical_section(|| unsafe {
                        let eg = &mut *self.inner.get();
                        eg.waiters.remove(cur);
                        let i = cur.slot_index();
                        let flag = 1u32 << i;
                        if eg.delivered & flag != 0 {
                            eg.delivered &= !flag;
                            Some(eg.values[i])
                        } else {
                            None
                        }
                    });
                    if let Some(bits) = delivered {
                        return Ok(bits);
                    }
                    if remaining_wait_ticks(timeout, start_tick, scheduler::tick_count()).is_err() {
                        return Err(KernelError::Timeout);
                    }
                }
            }
        }
    }
}
