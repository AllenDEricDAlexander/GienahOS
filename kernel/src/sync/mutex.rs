//! Mutual Exclusion Lock with **Priority Inheritance** (`xSemaphoreCreateMutex`).
//!
//! Prevents unbounded priority inversion: when a higher-priority task blocks on a `Mutex`
//! held by a lower-priority owner, the owner's `effective_priority` is temporarily raised
//! to match the highest-priority waiting task, including transitive
//! inheritance through multiple locks. Removing a wait relation recomputes
//! the owner's effective priority across every mutex.

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use crate::port;
use crate::scheduler;
use crate::sync::remaining_wait_ticks;
use crate::task::{KernelError, TaskId, Timeout};

struct RawMutexInner {
    owner: Option<TaskId>,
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
            inner: UnsafeCell::new(RawMutexInner { owner: None }),
        }
    }

    #[inline]
    fn key(&self) -> usize {
        // Every blocked task borrows this mutex until it resumes. The key
        // is compared as an opaque identity, and is never dereferenced by
        // scheduler code. A movable unlocked mutex needs no registration.
        self as *const Self as usize
    }

    /// Return the current owning task, if locked.
    pub fn owner(&self) -> Option<TaskId> {
        port::with_critical_section(|| unsafe {
            (*self.inner.get())
                .owner
                .filter(|id| scheduler::task_exists_locked(*id))
        })
    }

    /// A task that returns normally may abandon a raw lock. Its waiters
    /// are woken by the scheduler, and the stale generation is discarded
    /// here before the next access. Protected application invariants are
    /// still the responsibility of the owner.
    unsafe fn clear_abandoned_owner(m: &mut RawMutexInner) {
        if m.owner.is_some_and(|id| !scheduler::task_exists_locked(id)) {
            m.owner = None;
        }
    }

    /// Attempt to acquire the mutex without blocking.
    pub fn try_lock(&self) -> Result<(), KernelError> {
        port::with_critical_section(|| unsafe {
            let cur = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
            let m = &mut *self.inner.get();
            Self::clear_abandoned_owner(m);
            match m.owner {
                None => {
                    scheduler::mutex_acquired_locked(cur)?;
                    m.owner = Some(cur);
                    Ok(())
                }
                Some(owner)
                    if owner == cur && scheduler::consume_mutex_grant_locked(cur, self.key()) =>
                {
                    Ok(())
                }
                Some(_) => Err(KernelError::WouldBlock),
            }
        })
    }

    /// Acquire the mutex, boosting the current owner's priority if contended.
    pub fn lock(&self, timeout: Timeout) -> Result<(), KernelError> {
        let start_tick = scheduler::tick_count();
        let blocking_allowed = scheduler::can_block();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let Some(cur) = scheduler::current_task_id() else {
                    return LockPoll::Failed(KernelError::NotInTaskContext);
                };
                let m = &mut *self.inner.get();
                Self::clear_abandoned_owner(m);
                match m.owner {
                    None => match scheduler::mutex_acquired_locked(cur) {
                        Ok(()) => {
                            m.owner = Some(cur);
                            LockPoll::Acquired
                        }
                        Err(e) => LockPoll::Failed(e),
                    },
                    Some(owner) if owner == cur => {
                        if scheduler::consume_mutex_grant_locked(cur, self.key()) {
                            LockPoll::Acquired
                        } else {
                            LockPoll::Failed(KernelError::WouldBlock)
                        }
                    }
                    Some(owner) => {
                        let now = scheduler::tick_count();
                        match remaining_wait_ticks(timeout, start_tick, now) {
                            Err(error) => LockPoll::Failed(error),
                            Ok(rem) if blocking_allowed => {
                                match scheduler::block_current_on_locked(
                                    self.key(),
                                    Some(owner),
                                    rem,
                                ) {
                                    Ok(id) => LockPoll::Blocked(id),
                                    Err(e) => LockPoll::Failed(e),
                                }
                            }
                            Ok(_) => LockPoll::Failed(KernelError::NotInTaskContext),
                        }
                    }
                }
            });

            match poll {
                LockPoll::Acquired => return Ok(()),
                LockPoll::Failed(e) => return Err(e),
                LockPoll::Blocked(id) => {
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe { scheduler::wait_result_locked(id) })?;
                    // The kernel removed the wait and donation before
                    // scheduling this task; it can now retry acquisition.
                }
            }
        }
    }

    /// Release the mutex, retaining donations from other held locks.
    /// Ownership is handed directly to the highest-priority live waiter
    /// (FIFO on ties). Remaining waiters stay blocked on the new owner.
    pub fn unlock(&self) -> Result<(), KernelError> {
        let preempt = port::with_critical_section(|| unsafe {
            let cur = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
            let m = &mut *self.inner.get();
            if m.owner != Some(cur) {
                return Err(KernelError::NotOwner);
            }
            let (next_owner, preempt) = scheduler::mutex_released_locked(cur, self.key())?;
            m.owner = next_owner;
            Ok(preempt)
        })?;
        if preempt {
            port::yield_cpu();
        }
        Ok(())
    }
}

impl Default for RawMutex {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RawMutex {
    fn drop(&mut self) {
        if let Some(owner) = self.inner.get_mut().owner.take() {
            let preempt = port::with_critical_section(|| unsafe {
                scheduler::mutex_destroyed_locked(owner, self.key())
            });
            if preempt {
                port::yield_cpu();
            }
        }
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
        Ok(MutexGuard {
            mutex: self,
            _task_local: PhantomData,
        })
    }

    pub fn lock(&self, timeout: Timeout) -> Result<MutexGuard<'_, T>, KernelError> {
        self.raw.lock(timeout)?;
        Ok(MutexGuard {
            mutex: self,
            _task_local: PhantomData,
        })
    }
}

/// RAII guard that automatically releases `Mutex<T>` (and restores inherited priority) on drop.
pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
    // The owner is a kernel task, not a movable guard token. In particular
    // dropping a guard from another task must not silently leave ownership
    // assigned to the original task.
    _task_local: PhantomData<*mut ()>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scheduler;
    use crate::tests::{dummy_task, setup_kernel};
    use crate::{current_task_id, resume, spawn, suspend, task_info, TaskState};
    use core::ptr;

    // Drive only the blocking half of lock() so the deterministic host
    // scheduler can simulate several outstanding waits on one host stack.
    fn block_on(mutex: &RawMutex, ticks: Option<u32>) -> Result<TaskId, KernelError> {
        port::with_critical_section(|| unsafe {
            let owner = (*mutex.inner.get()).owner;
            scheduler::block_current_on_locked(mutex.key(), owner, ticks)
        })
    }

    fn task(name: &'static str, priority: u8) -> TaskId {
        spawn(name, priority, 512, dummy_task, ptr::null_mut()).unwrap()
    }

    #[test]
    fn each_mutex_only_stores_the_owner_handle() {
        assert_eq!(
            core::mem::size_of::<RawMutex>(),
            core::mem::size_of::<Option<TaskId>>()
        );
    }

    #[test]
    fn donation_from_another_held_mutex_survives_unlock_and_expires_on_tick() {
        let _guard = setup_kernel();
        let first = RawMutex::new();
        let second = RawMutex::new();
        let low = task("low", 2);
        let mid = task("mid", 6);
        let high = task("high", 10);
        suspend(mid).unwrap();
        suspend(high).unwrap();
        assert_eq!(scheduler::test_start_simulated(), low);
        first.try_lock().unwrap();
        second.try_lock().unwrap();

        resume(mid).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&first, Some(20)), Ok(mid));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(low));
        assert_eq!(task_info(low).unwrap().effective_priority, 6);

        resume(high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&second, Some(5)), Ok(high));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(low));
        assert_eq!(task_info(low).unwrap().effective_priority, 10);

        first.unlock().unwrap();
        assert_eq!(task_info(mid).unwrap().state, TaskState::Ready);
        assert_eq!(task_info(low).unwrap().effective_priority, 10);
        for _ in 0..5 {
            scheduler::on_tick_isr();
        }
        assert_eq!(current_task_id(), Some(low));
        assert_eq!(task_info(high).unwrap().state, TaskState::Ready);
        // Donation is removed as soon as the deadline expires, even before
        // the timeout returns to the blocked task.
        assert_eq!(task_info(low).unwrap().effective_priority, 2);
        second.unlock().unwrap();
        assert_eq!(second.owner(), None);
    }

    #[test]
    fn chained_donation_tracks_waiter_priority_changes_and_detects_cycles() {
        let _guard = setup_kernel();
        let first = RawMutex::new();
        let second = RawMutex::new();
        let low = task("low", 2);
        let mid = task("mid", 5);
        let high = task("high", 11);
        suspend(mid).unwrap();
        suspend(high).unwrap();
        assert_eq!(scheduler::test_start_simulated(), low);
        first.try_lock().unwrap();

        resume(mid).unwrap();
        scheduler::test_step_switch();
        second.try_lock().unwrap();
        assert_eq!(block_on(&first, None), Ok(mid));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(low));
        assert_eq!(second.lock(Timeout::Never), Err(KernelError::WouldBlock));
        assert_eq!(task_info(low).unwrap().state, TaskState::Running);

        resume(high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&second, Some(3)), Ok(high));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(low));
        assert_eq!(task_info(low).unwrap().effective_priority, 11);
        assert_eq!(task_info(mid).unwrap().effective_priority, 11);

        scheduler::set_task_priority(high, 9).unwrap();
        assert_eq!(task_info(low).unwrap().effective_priority, 9);
        assert_eq!(task_info(mid).unwrap().effective_priority, 9);
        for _ in 0..3 {
            scheduler::on_tick_isr();
        }
        assert_eq!(task_info(low).unwrap().effective_priority, 5);
        assert_eq!(task_info(mid).unwrap().effective_priority, 5);
        suspend(high).unwrap();
        first.unlock().unwrap();
        assert_eq!(current_task_id(), Some(mid));
        first.try_lock().unwrap();
        first.unlock().unwrap();
        assert_eq!(task_info(low).unwrap().effective_priority, 2);
        second.unlock().unwrap();
    }

    #[test]
    fn suspended_mutex_waiter_no_longer_donates_and_unlock_wakes_live_waiters() {
        let _guard = setup_kernel();
        let lock = RawMutex::new();
        let owner = task("owner", 2);
        let high = task("high", 12);
        let mid = task("mid", 7);
        // First block the lower-priority waiter so the owner temporarily
        // inherits it. Then add a higher-priority waiter.
        suspend(high).unwrap();
        suspend(mid).unwrap();
        scheduler::test_start_simulated();
        lock.try_lock().unwrap();
        resume(mid).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&lock, None), Ok(mid));
        scheduler::test_step_switch();
        resume(high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&lock, None), Ok(high));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(owner));
        assert_eq!(task_info(owner).unwrap().effective_priority, 12);

        suspend(high).unwrap();
        assert_eq!(task_info(owner).unwrap().effective_priority, 7);
        lock.unlock().unwrap();
        assert_eq!(current_task_id(), Some(mid));
        assert_eq!(task_info(high).unwrap().state, TaskState::Suspended);
        assert_eq!(lock.try_lock(), Ok(()));
        lock.unlock().unwrap();
    }

    #[test]
    fn explicit_exit_with_a_mutex_is_rejected_and_completed_owner_releases_waiters() {
        let _guard = setup_kernel();
        let lock = RawMutex::new();
        let owner = task("owner", 2);
        let high = task("waiter", 8);
        suspend(high).unwrap();
        scheduler::test_start_simulated();
        lock.try_lock().unwrap();
        assert_eq!(
            scheduler::try_exit_current_task(),
            Err(KernelError::WouldBlock)
        );
        assert_eq!(current_task_id(), Some(owner));
        resume(high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&lock, None), Ok(high));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(owner));
        scheduler::test_complete_current_task().unwrap();
        assert_eq!(current_task_id(), Some(high));
        assert_eq!(task_info(owner), Err(KernelError::InvalidHandle));
        assert_eq!(lock.owner(), None);
        lock.try_lock().unwrap();
        lock.unlock().unwrap();

        let before = scheduler::task_resource_stats();
        assert_eq!(before.terminated_tasks, 1);
        assert_eq!(scheduler::reap_terminated_tasks(), 1);
        let after = scheduler::task_resource_stats();
        assert_eq!(after.terminated_tasks, 0);
        assert_eq!(after.dynamic_stack_bytes + 512, before.dynamic_stack_bytes);
        assert_eq!(after.reaped_tasks, before.reaped_tasks + 1);
        let replacement = task("replacement", 3);
        assert_eq!(replacement.slot_index(), owner.slot_index());
        assert_ne!(replacement, owner);
    }

    #[test]
    fn unlock_hands_off_to_one_fifo_waiter_and_others_remain_blocked() {
        let _guard = setup_kernel();
        let lock = RawMutex::new();
        let owner = task("owner", 2);
        let first = task("first", 9);
        let second = task("second", 9);
        suspend(first).unwrap();
        suspend(second).unwrap();
        scheduler::test_start_simulated();
        lock.try_lock().unwrap();
        resume(first).unwrap();
        scheduler::test_step_switch();
        assert_eq!(block_on(&lock, Some(1)), Ok(first));
        scheduler::test_step_switch();
        resume(second).unwrap();
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(second));
        assert_eq!(block_on(&lock, None), Ok(second));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(owner));

        lock.unlock().unwrap();
        assert_eq!(current_task_id(), Some(first));
        assert_eq!(lock.owner(), Some(first));
        assert!(matches!(
            task_info(second).unwrap().state,
            TaskState::Blocked { .. }
        ));
        // The original deadline no longer applies to a granted lock.
        scheduler::on_tick_isr();
        assert_eq!(lock.lock(Timeout::Immediate), Ok(()));
        assert_eq!(lock.try_lock(), Err(KernelError::WouldBlock));
        lock.unlock().unwrap();
        assert_eq!(lock.owner(), Some(second));
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(second));
        assert_eq!(lock.lock(Timeout::Immediate), Ok(()));
        lock.unlock().unwrap();
        assert_eq!(lock.owner(), None);
    }

    #[test]
    fn suspension_after_handoff_retains_ownership_until_granted_task_resumes() {
        let _guard = setup_kernel();
        let lock = RawMutex::new();
        let owner = task("owner", 2);
        let mid = task("mid", 6);
        let high = task("high", 10);
        suspend(mid).unwrap();
        suspend(high).unwrap();
        scheduler::test_start_simulated();
        lock.try_lock().unwrap();
        resume(mid).unwrap();
        scheduler::test_step_switch();
        block_on(&lock, None).unwrap();
        scheduler::test_step_switch();
        resume(high).unwrap();
        scheduler::test_step_switch();
        block_on(&lock, None).unwrap();
        scheduler::test_step_switch();
        lock.unlock().unwrap();
        assert_eq!(current_task_id(), Some(high));
        suspend(high).unwrap();
        assert_eq!(current_task_id(), Some(owner));
        assert_eq!(lock.owner(), Some(high));
        assert!(matches!(
            task_info(mid).unwrap().state,
            TaskState::Blocked { .. }
        ));
        assert_eq!(lock.try_lock(), Err(KernelError::WouldBlock));
        resume(high).unwrap();
        scheduler::test_step_switch();
        lock.lock(Timeout::Immediate).unwrap();
        lock.unlock().unwrap();
        assert_eq!(lock.owner(), Some(mid));
    }

    #[test]
    fn dropping_an_owned_raw_mutex_does_not_leave_a_phantom_ownership_count() {
        let _guard = setup_kernel();
        let owner = task("owner", 2);
        scheduler::test_start_simulated();
        let lock = RawMutex::new();
        lock.try_lock().unwrap();
        drop(lock);
        assert_eq!(current_task_id(), Some(owner));
        assert_eq!(scheduler::try_exit_current_task(), Ok(()));
    }
}
