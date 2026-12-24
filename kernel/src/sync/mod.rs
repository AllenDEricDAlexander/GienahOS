//! Priority-ordered wait queues and synchronization primitives (`Queue`, `Semaphore`, `Mutex`).

pub mod mutex;
pub mod queue;
pub mod semaphore;

use crate::config::MAX_TASKS;
use crate::scheduler;
use crate::task::{Priority, TaskId, Timeout};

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
        for i in 0..self.len {
            if self.entries[i] == Some(task) {
                return;
            }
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

    /// Pop and return the waiting task with the highest effective priority (FIFO on ties).
    /// Automatically prunes any stale/terminated task handles.
    pub unsafe fn pop_highest_priority_locked(&mut self) -> Option<TaskId> {
        // Prune stale handles first
        let mut i = 0;
        while i < self.len {
            let valid = self.entries[i]
                .and_then(|id| scheduler::effective_priority_locked(id))
                .is_some();
            if !valid {
                for j in i..(self.len - 1) {
                    self.entries[j] = self.entries[j + 1];
                }
                self.entries[self.len - 1] = None;
                self.len -= 1;
            } else {
                i += 1;
            }
        }

        if self.len == 0 {
            return None;
        }

        let mut best_idx = 0usize;
        let mut best_prio = self.entries[0]
            .and_then(|id| scheduler::effective_priority_locked(id))
            .unwrap_or(0);

        for idx in 1..self.len {
            if let Some(id) = self.entries[idx] {
                let p = scheduler::effective_priority_locked(id).unwrap_or(0);
                if p > best_prio {
                    best_prio = p;
                    best_idx = idx;
                }
            }
        }

        let chosen = self.entries[best_idx];
        for j in best_idx..(self.len - 1) {
            self.entries[j] = self.entries[j + 1];
        }
        self.entries[self.len - 1] = None;
        self.len -= 1;
        chosen
    }

    /// Return the maximum effective priority among all currently waiting tasks.
    pub unsafe fn highest_waiter_priority_locked(&self) -> Option<Priority> {
        let mut max_p: Option<Priority> = None;
        for idx in 0..self.len {
            if let Some(id) = self.entries[idx] {
                if let Some(p) = scheduler::effective_priority_locked(id) {
                    max_p = Some(match max_p {
                        Some(cur) => cur.max(p),
                        None => p,
                    });
                }
            }
        }
        max_p
    }
    /// Return a snapshot slice of currently waiting task entries (`Some(TaskId)` in `0..self.len`).
    #[inline]
    pub fn entries(&self) -> &[Option<TaskId>] {
        &self.entries[..self.len]
    }
}

/// Compute remaining wait budget given `timeout`, `start_tick`, and `now_tick`:
/// - `Ok(None)` -> block indefinitely (`Timeout::Never`)
/// - `Ok(Some(rem))` with `rem > 0` -> block for `rem` ticks
/// - `Err(())` -> budget exhausted (`Timeout::Immediate` or deadline reached)
#[inline]
pub fn remaining_wait_ticks(
    timeout: Timeout,
    start_tick: u32,
    now_tick: u32,
) -> Result<Option<u32>, ()> {
    match timeout {
        Timeout::Immediate => Err(()),
        Timeout::Never => Ok(None),
        Timeout::Ticks(0) => Err(()),
        Timeout::Ticks(budget) => {
            let elapsed = now_tick.wrapping_sub(start_tick);
            if elapsed >= budget {
                Err(())
            } else {
                Ok(Some(budget - elapsed))
            }
        }
    }
}
