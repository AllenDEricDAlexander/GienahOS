//! Task Control Block (TCB), task states, handles, and stack watermark inspection.

use core::{fmt, num::NonZeroU64, ptr};

use crate::config::{MAX_PRIORITIES, STACK_CANARY_WORD, STACK_FILL_BYTE};

/// Lightweight handle identifying a spawned task (`TaskHandle_t` in FreeRTOS).
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(NonZeroU64);

impl TaskId {
    pub(crate) const MAX_GENERATION: u64 = u64::MAX >> 8;

    pub(crate) fn new(slot: u8, generation: u64) -> Self {
        debug_assert!(generation > 0 && generation <= Self::MAX_GENERATION);
        Self(
            NonZeroU64::new((generation << 8) | u64::from(slot))
                .expect("task generation must be nonzero"),
        )
    }

    #[inline]
    pub const fn slot_index(self) -> usize {
        (self.0.get() & 0xff) as usize
    }

    #[inline]
    pub const fn generation(self) -> u64 {
        self.0.get() >> 8
    }
}

impl fmt::Debug for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskId")
            .field("slot", &self.slot_index())
            .field("generation", &self.generation())
            .finish()
    }
}

const _: () = assert!(core::mem::size_of::<Option<TaskId>>() == 8);

/// Scheduling priority (`0` = Idle, `MAX_PRIORITIES - 1` = highest real-time priority).
pub type Priority = u8;

/// Timeout specification for blocking RTOS primitives (`portMAX_DELAY` / `xTicksToWait`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    /// Non-blocking poll (`0` ticks).
    Immediate,
    /// Wait up to `ticks` OS ticks before returning `Err(KernelError::Timeout)`.
    Ticks(u32),
    /// Wait indefinitely (`portMAX_DELAY`).
    Never,
}

impl Timeout {
    #[inline]
    pub const fn from_ms(ms: u32) -> Self {
        let ticks = (ms as u64 * crate::config::TICK_RATE_HZ as u64).div_ceil(1000);
        Self::Ticks(ticks as u32)
    }
}

/// Error codes returned by GienahOS kernel operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelError {
    /// Maximum number of tasks or timers reached.
    NoFreeSlots,
    /// Priority is zero (reserved for Idle) or >= `MAX_PRIORITIES`.
    InvalidPriority,
    /// Stack size is too small to hold architectural context frame + canary.
    StackTooSmall,
    /// Dynamic heap allocation failed (`errCOULD_NOT_ALLOCATE_REQUIRED_MEMORY`).
    OutOfMemory,
    /// Invalid or stale `TaskId` / `TimerId`.
    InvalidHandle,
    /// Operation timed out before resource became available.
    Timeout,
    /// Non-blocking `try_*` found queue full / resource busy.
    WouldBlock,
    /// Blocking operation invoked outside of a running task (e.g. inside an ISR).
    NotInTaskContext,
    /// Recursive unlock or unlock by non-owner task on `Mutex`.
    NotOwner,
}

/// Task lifecycle state (`eTaskState` in FreeRTOS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Unused,
    Ready,
    Running,
    Blocked {
        /// `Some(wake_tick)` when waiting on `delay` or a timed sync operation; `None` for `Timeout::Never`.
        wake_tick: Option<u32>,
    },
    Suspended,
    /// Task returned or called `delete_self`; awaiting stack reclamation by the Idle task.
    Terminated,
}

/// Public read-only task diagnostic snapshot (`TaskStatus_t` / `vTaskGetInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskInfo {
    pub id: TaskId,
    pub name: &'static str,
    pub state: TaskState,
    pub base_priority: Priority,
    pub effective_priority: Priority,
    pub stack_size: usize,
    pub stack_high_water_mark_bytes: usize,
    pub run_ticks: u32,
}

/// Lightweight aggregate of scheduler and task stack usage, excluding heap
/// allocator metadata. Terminated tasks still awaiting reclamation occupy
/// slots and stack space until the reaper runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskResourceStats {
    pub max_tasks: usize,
    pub active_tasks: usize,
    pub ready_tasks: usize,
    pub running_tasks: usize,
    pub blocked_tasks: usize,
    pub suspended_tasks: usize,
    pub terminated_tasks: usize,
    pub static_stack_bytes: usize,
    pub dynamic_stack_bytes: usize,
    pub peak_tasks: usize,
    pub peak_stack_bytes: usize,
    pub reaped_tasks: u32,
}

/// Internal Task Control Block (`tskTCB`).
pub(crate) struct TaskControlBlock {
    /// Saved top-of-stack pointer (`pxTopOfStack`) — MUST remain readily accessible for context switch.
    pub sp: *mut u8,
    pub stack_bottom: *mut u8,
    pub stack_size: usize,
    /// Whether `stack_bottom` was dynamically allocated from `SYSTEM_HEAP` and needs freeing on termination.
    pub heap_allocated_stack: bool,
    pub name: &'static str,
    pub state: TaskState,
    pub base_priority: Priority,
    pub effective_priority: Priority,
    pub generation: u64,
    /// Remaining ticks in the current round-robin time slice.
    pub time_slice_remaining: u32,
    /// Cumulative ticks during which this task was active.
    pub run_ticks: u32,
    /// Entry function & opaque user pointer for the C-ABI task trampoline.
    pub entry_fn: Option<fn(*mut ())>,
    pub entry_arg: *mut (),
    /// Identity of the current wait queue. For a ready/running/suspended
    /// task, a nonzero value may be a mutex handoff that the task has not
    /// consumed yet. This value is compared only, never dereferenced.
    pub wait_queue: usize,
    /// Mutex owner receiving this task's priority donation, if any.
    pub wait_owner: Option<TaskId>,
    /// Number of raw mutexes still owned by this task.
    pub owned_mutexes: u16,
    /// Per-incarnation, coalescing task notifications. Only the target can
    /// consume bits. A zero mask means it is not waiting for a notification.
    pub notifications: u32,
    pub notify_mask: u32,
}

impl TaskControlBlock {
    pub const fn empty() -> Self {
        Self {
            sp: ptr::null_mut(),
            stack_bottom: ptr::null_mut(),
            stack_size: 0,
            heap_allocated_stack: false,
            name: "",
            state: TaskState::Unused,
            base_priority: 0,
            effective_priority: 0,
            generation: 0,
            time_slice_remaining: 0,
            run_ticks: 0,
            entry_fn: None,
            entry_arg: ptr::null_mut(),
            wait_queue: 0,
            wait_owner: None,
            owned_mutexes: 0,
            notifications: 0,
            notify_mask: 0,
        }
    }

    #[inline]
    pub fn validate_priority(prio: Priority) -> Result<(), KernelError> {
        if prio != 0 && (prio as usize) < MAX_PRIORITIES {
            Ok(())
        } else {
            Err(KernelError::InvalidPriority)
        }
    }

    /// Fill stack with `0xA5` watermark bytes and write a 16-byte (4-word) bottom guard band
    /// (matching FreeRTOS `configCHECK_FOR_STACK_OVERFLOW == 2`).
    pub unsafe fn paint_stack(stack_bottom: *mut u8, stack_size: usize) {
        ptr::write_bytes(stack_bottom, STACK_FILL_BYTE, stack_size);
        let canary_ptr = align_canary_ptr(stack_bottom);
        for i in 0..STACK_GUARD_WORDS {
            ptr::write_volatile(canary_ptr.add(i), STACK_CANARY_WORD);
        }
    }

    /// Level-2 Check: Return `true` iff all 4 words (16 bytes) of the bottom stack guard band are intact.
    pub unsafe fn is_canary_intact(&self) -> bool {
        if self.stack_bottom.is_null() || self.stack_size < 32 {
            return true;
        }
        let canary_ptr = align_canary_ptr(self.stack_bottom);
        for i in 0..STACK_GUARD_WORDS {
            if ptr::read_volatile(canary_ptr.add(i)) != STACK_CANARY_WORD {
                return false;
            }
        }
        true
    }

    /// Level-1 Check: Return `true` iff `sp` lies strictly above the 16-byte bottom guard band
    /// and within `[guard_end .. stack_top]` (catches large stack frames jumping past the guard band!).
    #[inline]
    pub unsafe fn is_sp_within_bounds(&self, sp: *const u8) -> bool {
        if self.stack_bottom.is_null() || sp.is_null() || self.stack_size < 32 {
            return true;
        }
        let guard_end = (align_canary_ptr(self.stack_bottom) as usize) + (STACK_GUARD_WORDS * 4);
        let stack_top = (self.stack_bottom as usize) + self.stack_size;
        let sp_addr = sp as usize;
        sp_addr >= guard_end && sp_addr <= stack_top
    }

    /// Continue a watermark scan, touching at most 64 bytes while IRQs
    /// are masked. No pointer into this stack may outlive that section.
    pub unsafe fn scan_watermark(&self, offset: usize) -> (usize, bool) {
        let start = align_canary_ptr(self.stack_bottom) as usize + STACK_GUARD_WORDS * 4;
        let capacity = self.stack_bottom as usize + self.stack_size - start;
        let limit = (offset + 64).min(capacity);
        let mut cursor = offset;
        while cursor < limit {
            if ptr::read((start + cursor) as *const u8) != STACK_FILL_BYTE {
                return (cursor, true);
            }
            cursor += 1;
        }
        (cursor, cursor == capacity)
    }
}

const STACK_GUARD_WORDS: usize = 4;

#[inline]
unsafe fn align_canary_ptr(stack_bottom: *mut u8) -> *mut u32 {
    let aligned = ((stack_bottom as usize) + 3) & !3;
    aligned as *mut u32
}
