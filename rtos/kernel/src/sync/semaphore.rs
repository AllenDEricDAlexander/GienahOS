//! Binary and Counting Semaphores (`xSemaphoreCreateBinary`, `xSemaphoreCreateCounting`).

use core::cell::UnsafeCell;

use crate::port;
use crate::scheduler;
use crate::sync::{remaining_wait_ticks, WaitQueue};
use crate::task::{KernelError, TaskId, Timeout};

struct SemaphoreInner {
    count: u32,
    max_count: u32,
    waiters: WaitQueue,
}

/// Counting Semaphore (`xSemaphoreCreateCounting`).
pub struct CountingSemaphore {
    inner: UnsafeCell<SemaphoreInner>,
}

unsafe impl Send for CountingSemaphore {}
unsafe impl Sync for CountingSemaphore {}

enum TakePoll {
    Acquired,
    Failed(KernelError),
    Blocked(TaskId),
}

impl CountingSemaphore {
    pub const fn new(initial_count: u32, max_count: u32) -> Self {
        let init = if initial_count > max_count {
            max_count
        } else {
            initial_count
        };
        Self {
            inner: UnsafeCell::new(SemaphoreInner {
                count: init,
                max_count,
                waiters: WaitQueue::new(),
            }),
        }
    }

    /// Current semaphore token count (`uxSemaphoreGetCount`).
    pub fn count(&self) -> u32 {
        port::with_critical_section(|| unsafe { (*self.inner.get()).count })
    }

    /// Non-blocking acquire (`xSemaphoreTake(..., 0)`).
    pub fn try_take(&self) -> bool {
        port::with_critical_section(|| unsafe {
            let s = &mut *self.inner.get();
            if s.count > 0 {
                s.count -= 1;
                true
            } else {
                false
            }
        })
    }

    /// Acquire a token, blocking up to `timeout` if count is 0 (`xSemaphoreTake`).
    pub fn take(&self, timeout: Timeout) -> Result<(), KernelError> {
        let start_tick = scheduler::tick_count();
        let blocking_allowed = scheduler::can_block();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let s = &mut *self.inner.get();
                if s.count > 0 {
                    s.count -= 1;
                    return TakePoll::Acquired;
                }
                let now = scheduler::tick_count();
                match remaining_wait_ticks(timeout, start_tick, now) {
                    Err(error) => TakePoll::Failed(error),
                    Ok(rem) if blocking_allowed => match s.waiters.block_current_locked(rem) {
                        Ok(cur) => TakePoll::Blocked(cur),
                        Err(err) => TakePoll::Failed(err),
                    },
                    Ok(_) => TakePoll::Failed(KernelError::NotInTaskContext),
                }
            });

            match poll {
                TakePoll::Acquired => return Ok(()),
                TakePoll::Failed(e) => return Err(e),
                TakePoll::Blocked(cur) => {
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe {
                        (*self.inner.get()).waiters.remove(cur);
                        scheduler::wait_result_locked(cur)
                    })?;
                }
            }
        }
    }

    /// Release a token from task context (`xSemaphoreGive`).
    /// Returns `Err(KernelError::WouldBlock)` if already at `max_count`.
    pub fn give(&self) -> Result<(), KernelError> {
        let (res, preempt) = self.give_from_isr();
        if preempt {
            port::yield_cpu();
        }
        res
    }

    /// Release a token from an ISR (`xSemaphoreGiveFromISR`).
    /// Returns `(Ok(()), higher_priority_task_woken)` or `(Err(WouldBlock), false)` if full.
    pub fn give_from_isr(&self) -> (Result<(), KernelError>, bool) {
        port::assert_valid_isr_priority();
        port::with_critical_section(|| unsafe {
            let s = &mut *self.inner.get();
            if s.count >= s.max_count {
                return (Err(KernelError::WouldBlock), false);
            }
            s.count += 1;
            let woken = s.waiters.signal_available_locked();
            (Ok(()), woken)
        })
    }
}

/// Binary Semaphore (`xSemaphoreCreateBinary`) for task-to-task and ISR-to-task signaling.
pub struct BinarySemaphore {
    inner: CountingSemaphore,
}

impl Default for BinarySemaphore {
    fn default() -> Self {
        Self::new()
    }
}

impl BinarySemaphore {
    /// Construct an initially empty binary semaphore (`count = 0`, matching FreeRTOS `xSemaphoreCreateBinary`).
    pub const fn new() -> Self {
        Self {
            inner: CountingSemaphore::new(0, 1),
        }
    }

    /// Construct a binary semaphore with explicit initial state (`available = true` => `count = 1`).
    pub const fn with_initial(available: bool) -> Self {
        Self {
            inner: CountingSemaphore::new(if available { 1 } else { 0 }, 1),
        }
    }

    #[inline]
    pub fn is_available(&self) -> bool {
        self.inner.count() > 0
    }

    #[inline]
    pub fn try_take(&self) -> bool {
        self.inner.try_take()
    }

    #[inline]
    pub fn take(&self, timeout: Timeout) -> Result<(), KernelError> {
        self.inner.take(timeout)
    }

    #[inline]
    pub fn give(&self) -> Result<(), KernelError> {
        self.inner.give()
    }

    #[inline]
    pub fn give_from_isr(&self) -> (Result<(), KernelError>, bool) {
        self.inner.give_from_isr()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{dummy_task, setup_kernel};
    use crate::{spawn, task_info, TaskState};
    use core::ptr;

    #[test]
    fn a_suspended_consumer_cannot_strand_an_available_token() {
        let _guard = setup_kernel();
        let sem = CountingSemaphore::new(0, 1);
        let high = spawn("high", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        let low = spawn("low", 5, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        for id in [high, low] {
            port::with_critical_section(|| unsafe {
                assert_eq!(
                    (*sem.inner.get()).waiters.block_current_locked(None),
                    Ok(id)
                );
            });
            scheduler::test_step_switch();
        }
        scheduler::suspend_scheduler();
        port::host_mock::with_interrupt(|| assert_eq!(sem.give_from_isr().0, Ok(())));
        scheduler::suspend(high).unwrap();
        scheduler::resume_scheduler();
        assert_eq!(task_info(low).unwrap().state, TaskState::Running);
        assert!(sem.try_take());
        assert!(!sem.try_take());
    }

    #[test]
    fn give_wakes_only_one_highest_priority_waiter() {
        let _guard = setup_kernel();
        let sem = CountingSemaphore::new(0, 3);
        let low = spawn("low", 4, 512, dummy_task, ptr::null_mut()).unwrap();
        let high1 = spawn("high1", 8, 512, dummy_task, ptr::null_mut()).unwrap();
        let high2 = spawn("high2", 8, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        for id in [high1, high2, low] {
            port::with_critical_section(|| unsafe {
                assert_eq!(
                    (*sem.inner.get()).waiters.block_current_locked(None),
                    Ok(id)
                );
            });
            scheduler::test_step_switch();
        }

        assert_eq!(sem.give_from_isr(), (Ok(()), true));
        assert_eq!(task_info(high1).unwrap().state, TaskState::Ready);
        assert!(matches!(
            task_info(high2).unwrap().state,
            TaskState::Blocked { .. }
        ));
        assert!(matches!(
            task_info(low).unwrap().state,
            TaskState::Blocked { .. }
        ));
    }
}
