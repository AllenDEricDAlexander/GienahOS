//! Priority-ordered wait queues and synchronization primitives (`Queue`, `Semaphore`, `Mutex`).

pub mod mutex;
pub mod queue;
pub mod semaphore;

use crate::config::MAX_TASKS;
use crate::scheduler;
use crate::task::{KernelError, Priority, TaskId, Timeout};

/// Fixed-capacity wait list that wakes the **highest-effective-priority** blocked task first
/// (with FIFO tie-breaking among tasks of equal priority, matching real-time FreeRTOS semantics).
///
/// Exposed publicly so upper `gienah-os` synchronization services (e.g. `EventGroup`, `StreamBuffer`)
/// can build first-class priority-ordered blocking primitives atop the microkernel.
pub struct WaitQueue {
    entries: [Option<TaskId>; MAX_TASKS],
    len: usize,
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            entries: [None; MAX_TASKS],
            len: 0,
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Insert `task` if not already present. Must be called inside a critical section.
    pub fn insert(&mut self, task: TaskId) {
        if self.entries().contains(&Some(task)) {
            return;
        }
        if self.len < MAX_TASKS {
            self.entries[self.len] = Some(task);
            self.len += 1;
        }
    }

    /// Remove `task` if present. Must be called inside a critical section.
    pub fn remove(&mut self, task: TaskId) -> bool {
        for i in 0..self.len {
            if self.entries[i] == Some(task) {
                for j in i..(self.len - 1) {
                    self.entries[j] = self.entries[j + 1];
                }
                self.entries[self.len - 1] = None;
                self.len -= 1;
                return true;
            }
        }
        false
    }

    #[inline]
    pub(crate) fn key(&self) -> usize {
        self as *const Self as usize
    }

    /// Register and block the current task as a single operation. The caller
    /// must have checked that the requested operation is unavailable and
    /// that `scheduler::can_block()` was true before entering its critical
    /// section. A timed-out, suspended, terminated, or already woken task
    /// never consumes a later notification.
    ///
    /// # Safety
    /// Call only inside the interrupt-masked critical section which also
    /// protects the condition tested by the caller.
    pub unsafe fn block_current_locked(
        &mut self,
        max_wait_ticks: Option<u32>,
    ) -> Result<TaskId, KernelError> {
        self.prune_inactive_locked();
        if self.len == MAX_TASKS {
            return Err(KernelError::NoFreeSlots);
        }
        let id = scheduler::block_current_on_locked(self.key(), None, max_wait_ticks)?;
        self.insert(id);
        Ok(id)
    }

    /// Compact dead/stale entries, preserving FIFO order.
    unsafe fn prune_inactive_locked(&mut self) {
        let mut written = 0;
        let key = self.key();
        for i in 0..self.len {
            let entry = self.entries[i];
            if entry
                .and_then(|id| scheduler::waiter_priority_locked(id, key))
                .is_some()
            {
                self.entries[written] = entry;
                written += 1;
            }
        }
        for idx in written..self.len {
            self.entries[idx] = None;
        }
        self.len = written;
    }

    /// Pop and return the waiting task with the highest effective priority (FIFO on ties).
    /// Automatically prunes stale task handles and tasks that are no
    /// longer blocked on this queue.
    ///
    /// # Safety
    /// Call with the scheduler and wait queue protected by the same
    /// interrupt-masked critical section.
    pub unsafe fn pop_highest_priority_locked(&mut self) -> Option<TaskId> {
        self.pop_matching_locked(|_| true)
    }

    /// Signal all matching live waiters in one pass. The ready queues
    /// select by effective priority and preserve FIFO for equal priorities.
    /// The predicate may record a delivery but must not reenter the scheduler.
    ///
    /// # Safety
    /// The caller must hold the interrupt-masked critical section protecting
    /// both this queue and the condition being signalled.
    pub unsafe fn wake_matching_locked(&mut self, mut matches: impl FnMut(TaskId) -> bool) -> bool {
        let key = self.key();
        let mut keep = 0;
        let mut preempt = false;
        for idx in 0..self.len {
            let Some(id) = self.entries[idx] else {
                continue;
            };
            if scheduler::waiter_priority_locked(id, key).is_none() {
                continue;
            }
            if matches(id) {
                preempt |= scheduler::unblock_task_locked(id);
            } else {
                self.entries[keep] = Some(id);
                keep += 1;
            }
        }
        self.entries[keep..self.len].fill(None);
        self.len = keep;
        preempt
    }

    /// Wake only the single highest-effective-priority live blocked waiter
    /// (preserving FIFO arrival order among equal-priority tasks).
    ///
    /// # Safety
    /// The caller must hold the interrupt-masked critical section protecting
    /// both this queue and the condition being signalled.
    pub unsafe fn wake_highest_priority_locked(&mut self) -> bool {
        let key = self.key();
        if let Some(id) = self.pop_highest_priority_locked() {
            scheduler::unblock_signaled_locked(id, key)
        } else {
            false
        }
    }

    // Wake only the single highest-priority live waiter. If that waiter is
    // suspended before resuming to consume the item/token, the scheduler
    // forwards the unconsumed wakeup to the next eligible waiter.
    unsafe fn signal_available_locked(&mut self) -> bool {
        self.wake_highest_priority_locked()
    }

    /// Select the highest-priority live blocked waiter satisfying a
    /// condition, preserving FIFO tie-breaking and retaining unmatched
    /// waiters. The condition must not mutate scheduler or queue state.
    ///
    /// # Safety
    /// Call only inside the interrupt-masked critical section that
    /// protects this wait queue.
    pub unsafe fn pop_matching_locked(
        &mut self,
        matches: impl Fn(TaskId) -> bool,
    ) -> Option<TaskId> {
        self.prune_inactive_locked();
        if self.len == 0 {
            return None;
        }

        let key = self.key();
        let mut best: Option<(usize, Priority)> = None;
        for (idx, &entry) in self.entries().iter().enumerate() {
            if let Some(id) = entry {
                if !matches(id) {
                    continue;
                }
                if let Some(priority) = scheduler::waiter_priority_locked(id, key) {
                    if best.map_or(true, |(_, best_priority)| priority > best_priority) {
                        best = Some((idx, priority));
                    }
                }
            }
        }

        let (best_idx, _) = best?;
        let chosen = self.entries[best_idx];
        for j in best_idx..(self.len - 1) {
            self.entries[j] = self.entries[j + 1];
        }
        self.entries[self.len - 1] = None;
        self.len -= 1;
        chosen
    }

    /// Return the maximum effective priority among all currently waiting tasks.
    ///
    /// # Safety
    /// Call with the scheduler and wait queue protected by the same
    /// interrupt-masked critical section.
    pub unsafe fn highest_waiter_priority_locked(&self) -> Option<Priority> {
        let key = self.key();
        self.entries()
            .iter()
            .flatten()
            .filter_map(|&id| scheduler::waiter_priority_locked(id, key))
            .max()
    }
    /// Return a snapshot slice of currently waiting task entries (`Some(TaskId)` in `0..self.len`).
    #[inline]
    pub fn entries(&self) -> &[Option<TaskId>] {
        &self.entries[..self.len]
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Compute remaining wait budget given `timeout`, `start_tick`, and `now_tick`:
/// - `Ok(None)` -> block indefinitely (`Timeout::Never`)
/// - `Ok(Some(rem))` with `rem > 0` -> block for `rem` ticks
/// - Immediate polls return `WouldBlock`, elapsed deadlines return `Timeout`.
#[inline]
pub fn remaining_wait_ticks(
    timeout: Timeout,
    start_tick: u32,
    now_tick: u32,
) -> Result<Option<u32>, KernelError> {
    match timeout {
        Timeout::Immediate => Err(KernelError::WouldBlock),
        Timeout::Never => Ok(None),
        Timeout::Ticks(0) => Err(KernelError::Timeout),
        Timeout::Ticks(budget) => {
            let elapsed = now_tick.wrapping_sub(start_tick);
            if elapsed >= budget {
                Err(KernelError::Timeout)
            } else {
                Ok(Some(budget - elapsed))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_budget_reports_poll_vs_elapsed_and_wraps_safely() {
        let start = u32::MAX - 2;
        assert_eq!(
            remaining_wait_ticks(Timeout::Immediate, start, start),
            Err(KernelError::WouldBlock)
        );
        assert_eq!(
            remaining_wait_ticks(Timeout::Ticks(0), start, start),
            Err(KernelError::Timeout)
        );
        assert_eq!(
            remaining_wait_ticks(Timeout::Ticks(6), start, 1),
            Ok(Some(2))
        );
        assert_eq!(
            remaining_wait_ticks(Timeout::Ticks(6), start, 3),
            Err(KernelError::Timeout)
        );
        assert_eq!(remaining_wait_ticks(Timeout::Never, start, 42), Ok(None));
    }
}
