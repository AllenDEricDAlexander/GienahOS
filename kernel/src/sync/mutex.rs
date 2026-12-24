//! Mutual Exclusion Lock with **Priority Inheritance** (`xSemaphoreCreateMutex`).
//!
//! Prevents unbounded priority inversion: when a higher-priority task blocks on a `Mutex`
//! held by a lower-priority owner, the owner's `effective_priority` is temporarily raised
//! to match the highest-priority waiting task and restored upon `unlock` (or waiter timeout).

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};

use crate::port;
use crate::scheduler;
use crate::sync::{remaining_wait_ticks, WaitQueue};
use crate::task::{KernelError, TaskId, Timeout};

struct RawMutexInner {
    owner: Option<TaskId>,
    waiters: WaitQueue,
}

/// Low-level priority-inheriting mutex primitive without wrapped payload.
pub struct RawMutex {
    inner: UnsafeCell<RawMutexInner>,
}

unsafe impl Send for RawMutex {}
unsafe impl Sync for RawMutex {}

enum LockPoll {
    Acquired,
    Failed(KernelError),
    Blocked(TaskId),
}

impl RawMutex {
    pub const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(RawMutexInner {
                owner: None,
                waiters: WaitQueue::new(),
            }),
        }
    }

    /// Return the current owning task, if locked.
    pub fn owner(&self) -> Option<TaskId> {
        port::with_critical_section(|| unsafe { (*self.inner.get()).owner })
    }

    /// Attempt to acquire the mutex without blocking.
    pub fn try_lock(&self) -> Result<(), KernelError> {
        port::with_critical_section(|| unsafe {
            let cur = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
            let m = &mut *self.inner.get();
            match m.owner {
                None => {
                    m.owner = Some(cur);
                    Ok(())
                }
                Some(_) => Err(KernelError::WouldBlock),
            }
        })
    }

    /// Acquire the mutex, boosting the current owner's priority if contended.
    pub fn lock(&self, timeout: Timeout) -> Result<(), KernelError> {
        let start_tick = scheduler::tick_count();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let Some(cur) = scheduler::current_task_id() else {
                    return LockPoll::Failed(KernelError::NotInTaskContext);
                };
                let m = &mut *self.inner.get();
                match m.owner {
                    None => {
                        m.owner = Some(cur);
                        LockPoll::Acquired
                    }
                    Some(owner) if owner == cur => LockPoll::Failed(KernelError::WouldBlock),
                    Some(owner) => {
                        let now = scheduler::tick_count();
                        match remaining_wait_ticks(timeout, start_tick, now) {
                            Err(()) => {
                                if timeout == Timeout::Immediate {
                                    LockPoll::Failed(KernelError::WouldBlock)
                                } else {
                                    LockPoll::Failed(KernelError::Timeout)
                                }
                            }
                            Ok(rem) => {
                                // Priority Inheritance: elevate owner to at least caller's priority!
                                if let Some(my_prio) = scheduler::effective_priority_locked(cur) {
                                    scheduler::inherit_priority_locked(owner, my_prio);
                                }
                                m.waiters.insert(cur);
                                scheduler::block_current_task_locked(rem);
                                LockPoll::Blocked(cur)
                            }
                        }
                    }
                }
            });

            match poll {
                LockPoll::Acquired => return Ok(()),
                LockPoll::Failed(e) => return Err(e),
                LockPoll::Blocked(cur) => {
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe {
                        let m = &mut *self.inner.get();
                        if m.waiters.remove(cur) {
                            // If we timed out, recompute owner's inherited priority from remaining waiters.
                            if let Some(owner) = m.owner {
                                let max_waiter = m.waiters.highest_waiter_priority_locked();
                                scheduler::adjust_inherited_priority_locked(owner, max_waiter);
                            }
                        }
                    });
                }
            }
        }
    }

    /// Release the mutex, restoring the owner's base priority and waking the highest-priority waiter.
    pub fn unlock(&self) -> Result<(), KernelError> {
        let mut preempt = false;
        port::with_critical_section(|| unsafe {
            let cur = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
            let m = &mut *self.inner.get();
            if m.owner != Some(cur) {
                return Err(KernelError::NotOwner);
            }
            m.owner = None;
            // Restore owner's base priority before waking next highest-priority waiter.
            scheduler::adjust_inherited_priority_locked(cur, None);
            if let Some(waiter) = m.waiters.pop_highest_priority_locked() {
                preempt = scheduler::unblock_task_locked(waiter);
            }
            Ok(())
        })?;
        if preempt {
            port::yield_cpu();
        }
        Ok(())
    }
}

/// Idiomatic Rust RAII Mutex wrapping protected data `T` with Priority Inheritance.
pub struct Mutex<T> {
    pub(crate) raw: RawMutex,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Send for Mutex<T> {}
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            raw: RawMutex::new(),
            data: UnsafeCell::new(value),
        }
    }

    #[inline]
    pub fn owner(&self) -> Option<TaskId> {
        self.raw.owner()
    }

    pub fn try_lock(&self) -> Result<MutexGuard<'_, T>, KernelError> {
        self.raw.try_lock()?;
        Ok(MutexGuard { mutex: self })
    }

    pub fn lock(&self, timeout: Timeout) -> Result<MutexGuard<'_, T>, KernelError> {
        self.raw.lock(timeout)?;
        Ok(MutexGuard { mutex: self })
    }
}

/// RAII guard that automatically releases `Mutex<T>` (and restores inherited priority) on drop.
pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    #[inline]
    fn drop(&mut self) {
        let _ = self.mutex.raw.unlock();
    }
}
