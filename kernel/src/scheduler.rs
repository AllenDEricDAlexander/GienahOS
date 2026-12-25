//! O(1) Bitmap Preemptive Priority + Round-Robin Scheduler (`tasks.c` in FreeRTOS).
//!
//! Features:
//! - O(1) highest-priority ready lookup via `u32::leading_zeros` (`NSA` on Xtensa, `CLZ` on Cortex-M)
//! - Round-robin time-slicing among equal-priority ready tasks (`TIME_SLICE_TICKS`)
//! - Wrap-safe tick comparisons (`wrapping_sub`) for `delay_ticks` and `delay_until`
//! - Priority inheritance support (`inherit_priority` / `set_inherited_priority` / `restore_base_priority`)
//! - Built-in Idle task (slot `0`, priority `0`) performing deferred stack reclamation & optional idle hook

use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};

use crate::config::{
    IDLE_TASK_STACK_SIZE, MAX_PRIORITIES, MAX_TASKS, TICK_RATE_HZ, TIME_SLICE_TICKS,
};
use crate::heap::SYSTEM_HEAP;
use crate::port;
use crate::task::{KernelError, Priority, TaskControlBlock, TaskId, TaskInfo, TaskState};

const MIN_STACK_BYTES: usize = 192;

/// Fixed-capacity circular FIFO queue of ready task slot indices at a single priority level.
#[derive(Clone, Copy)]
struct ReadyRing {
    buf: [u8; MAX_TASKS],
    head: u8,
    len: u8,
}

impl ReadyRing {
    const fn new() -> Self {
        Self {
            buf: [0; MAX_TASKS],
            head: 0,
            len: 0,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push_back(&mut self, slot: u8) {
        if self.contains(slot) {
            return;
        }
        debug_assert!((self.len as usize) < MAX_TASKS, "ReadyRing overflow");
        let idx = ((self.head as usize) + (self.len as usize)) % MAX_TASKS;
        self.buf[idx] = slot;
        self.len += 1;
    }

    fn pop_front(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let slot = self.buf[self.head as usize];
        self.head = ((self.head as usize + 1) % MAX_TASKS) as u8;
        self.len -= 1;
        Some(slot)
    }

    fn remove(&mut self, target: u8) -> bool {
        let count = self.len as usize;
        for i in 0..count {
            let idx = (self.head as usize + i) % MAX_TASKS;
            if self.buf[idx] == target {
                for j in i..(count - 1) {
                    let dst = (self.head as usize + j) % MAX_TASKS;
                    let src = (self.head as usize + j + 1) % MAX_TASKS;
                    self.buf[dst] = self.buf[src];
                }
                self.len -= 1;
                return true;
            }
        }
        false
    }

    fn contains(&self, target: u8) -> bool {
        let count = self.len as usize;
        for i in 0..count {
            let idx = (self.head as usize + i) % MAX_TASKS;
            if self.buf[idx] == target {
                return true;
            }
        }
        false
    }
}

struct SchedulerState {
    tcbs: [TaskControlBlock; MAX_TASKS],
    ready_queues: [ReadyRing; MAX_PRIORITIES],
    ready_bitmap: u32,
    current_slot: Option<u8>,
    tick_count: u32,
    running: bool,
    scheduler_suspended: u32,
    pending_yield_on_resume: bool,
    context_switches: u32,
    idle_hook: Option<fn()>,
    tick_hook: Option<fn(u32) -> bool>,
    stack_overflow_hook: Option<fn(TaskId, &'static str)>,
}

impl SchedulerState {
    const fn new() -> Self {
        const EMPTY_TCB: TaskControlBlock = TaskControlBlock::empty();
        const EMPTY_RING: ReadyRing = ReadyRing::new();
        Self {
            tcbs: [EMPTY_TCB; MAX_TASKS],
            ready_queues: [EMPTY_RING; MAX_PRIORITIES],
            ready_bitmap: 0,
            current_slot: None,
            tick_count: 0,
            running: false,
            scheduler_suspended: 0,
            pending_yield_on_resume: false,
            context_switches: 0,
            idle_hook: None,
            tick_hook: None,
            stack_overflow_hook: None,
        }
    }

    #[inline]
    fn enqueue_ready(&mut self, slot: u8) {
        let prio = self.tcbs[slot as usize].effective_priority as usize;
        self.tcbs[slot as usize].state = TaskState::Ready;
        self.ready_queues[prio].push_back(slot);
        self.ready_bitmap |= 1u32 << prio;
    }

    #[inline]
    fn dequeue_ready(&mut self, slot: u8) {
        let prio = self.tcbs[slot as usize].effective_priority as usize;
        if self.ready_queues[prio].remove(slot) && self.ready_queues[prio].is_empty() {
            self.ready_bitmap &= !(1u32 << prio);
        }
    }

    #[inline]
    fn highest_ready_priority(&self) -> Option<Priority> {
        if self.ready_bitmap == 0 {
            None
        } else {
            Some((31 - self.ready_bitmap.leading_zeros()) as Priority)
        }
    }

    #[inline]
    fn pop_highest_ready(&mut self) -> Option<u8> {
        let prio = self.highest_ready_priority()? as usize;
        let slot = self.ready_queues[prio].pop_front()?;
        if self.ready_queues[prio].is_empty() {
            self.ready_bitmap &= !(1u32 << prio);
        }
        Some(slot)
    }

    #[inline]
    fn should_preempt_current(&self) -> bool {
        let Some(cur) = self.current_slot else {
            return false;
        };
        if self.tcbs[cur as usize].state != TaskState::Running {
            return true;
        }
        if let Some(top_ready) = self.highest_ready_priority() {
            top_ready > self.tcbs[cur as usize].effective_priority
        } else {
            false
        }
    }

    #[inline]
    fn maybe_request_yield(&mut self) {
        if !self.running {
            return;
        }
        if self.scheduler_suspended > 0 {
            self.pending_yield_on_resume = true;
        } else if self.should_preempt_current() {
            port::request_yield();
        }
    }

    fn resolve_id(&self, id: TaskId) -> Result<usize, KernelError> {
        let idx = id.slot_index();
        if idx >= MAX_TASKS {
            return Err(KernelError::InvalidHandle);
        }
        let tcb = &self.tcbs[idx];
        if matches!(tcb.state, TaskState::Unused | TaskState::Terminated)
            || tcb.generation != id.generation
        {
            return Err(KernelError::InvalidHandle);
        }
        Ok(idx)
    }
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

#[repr(C, align(16))]
struct AlignedIdleStack([u8; IDLE_TASK_STACK_SIZE]);

static SCHED: SyncCell<SchedulerState> = SyncCell(UnsafeCell::new(SchedulerState::new()));
static IDLE_STACK: SyncCell<AlignedIdleStack> =
    SyncCell(UnsafeCell::new(AlignedIdleStack([0u8; IDLE_TASK_STACK_SIZE])));

#[inline]
unsafe fn state_mut<'a>() -> &'a mut SchedulerState {
    &mut *SCHED.0.get()
}

#[inline]
pub fn tick_reached(now: u32, target: u32) -> bool {
    (now.wrapping_sub(target) as i32) >= 0
}

/// C-ABI trampoline entered by every newly created task's initial hardware stack frame.
extern "C" fn task_entry_trampoline(slot_as_ptr: *mut ()) {
    let slot = slot_as_ptr as usize;
    let (entry, arg) = port::with_critical_section(|| unsafe {
        let s = state_mut();
        (s.tcbs[slot].entry_fn, s.tcbs[slot].entry_arg)
    });
    if let Some(func) = entry {
        func(arg);
    }
    exit_current_task();
}

/// System Idle Task (`prvIdleTask`, slot `0`, priority `0`).
fn idle_task_main(_arg: *mut ()) {
    loop {
        reap_terminated_tasks();
        let hook = port::with_critical_section(|| unsafe { state_mut().idle_hook });
        if let Some(h) = hook {
            h();
        }
        port::wait_for_interrupt();
    }
}

/// Reclaim dynamic heap stacks from tasks that have exited (`Terminated -> Unused`).
pub fn reap_terminated_tasks() -> usize {
    let mut reclaimed = 0usize;
    loop {
        let to_free = port::with_critical_section(|| unsafe {
            let s = state_mut();
            let mut found = None;
            for slot in 1..MAX_TASKS {
                if s.tcbs[slot].state == TaskState::Terminated {
                    let ptr = if s.tcbs[slot].heap_allocated_stack {
                        NonNull::new(s.tcbs[slot].stack_bottom)
                    } else {
                        None
                    };
                    s.tcbs[slot].sp = ptr::null_mut();
                    s.tcbs[slot].stack_bottom = ptr::null_mut();
                    s.tcbs[slot].stack_size = 0;
                    s.tcbs[slot].heap_allocated_stack = false;
                    s.tcbs[slot].state = TaskState::Unused;
                    s.tcbs[slot].entry_fn = None;
                    found = Some(ptr);
                    break;
                }
            }
            found
        });

        match to_free {
            Some(Some(ptr)) => {
                unsafe { SYSTEM_HEAP.deallocate(ptr) };
                reclaimed += 1;
            }
            Some(None) => {
                reclaimed += 1;
            }
            None => break,
        }
    }
    reclaimed
}

fn ensure_idle_task_created(s: &mut SchedulerState) {
    if s.tcbs[0].state != TaskState::Unused {
        return;
    }
    unsafe {
        let buf = (*IDLE_STACK.0.get()).0.as_mut_ptr();
        let len = IDLE_TASK_STACK_SIZE;
        TaskControlBlock::paint_stack(buf, len);
        let sp = port::init_task_stack(
            buf,
            buf.add(len),
            task_entry_trampoline,
            0usize as *mut (),
        );
        let gen = s.tcbs[0].generation.wrapping_add(1);
        s.tcbs[0] = TaskControlBlock {
            sp,
            stack_bottom: buf,
            stack_size: len,
            heap_allocated_stack: false,
            name: "IDLE",
            state: TaskState::Ready,
            base_priority: 0,
            effective_priority: 0,
            generation: gen,
            time_slice_remaining: TIME_SLICE_TICKS,
            run_ticks: 0,
            entry_fn: Some(idle_task_main),
            entry_arg: ptr::null_mut(),
        };
        s.enqueue_ready(0);
    }
}

/// Register an optional callback invoked on each iteration of the Idle task (`vApplicationIdleHook`).
pub fn set_idle_hook(hook: Option<fn()>) {
    port::with_critical_section(|| unsafe {
        state_mut().idle_hook = hook;
    });
}

/// Register an OS-layer tick extension hook (`vApplicationTickHook`, e.g. for `gienah-os` Software Timers).
/// The hook receives the updated `tick_count` and returns `true` if a context switch should be requested.
pub fn set_tick_hook(hook: Option<fn(u32) -> bool>) {
    port::with_critical_section(|| unsafe {
        state_mut().tick_hook = hook;
    });
}

/// Register an optional callback invoked if a task corrupts its stack canary (`vApplicationStackOverflowHook`).
pub fn set_stack_overflow_hook(hook: Option<fn(TaskId, &'static str)>) {
    port::with_critical_section(|| unsafe {
        state_mut().stack_overflow_hook = hook;
    });
}

/// Create a task backed by caller-provided static stack storage (`xTaskCreateStatic`).
pub fn spawn_static(
    name: &'static str,
    priority: Priority,
    stack: &'static mut [u8],
    entry: fn(*mut ()),
    arg: *mut (),
) -> Result<TaskId, KernelError> {
    TaskControlBlock::validate_priority(priority)?;
    if stack.len() < MIN_STACK_BYTES {
        return Err(KernelError::StackTooSmall);
    }

    port::with_critical_section(|| unsafe {
        let s = state_mut();
        ensure_idle_task_created(s);

        let slot = (1..MAX_TASKS)
            .find(|&i| s.tcbs[i].state == TaskState::Unused)
            .ok_or(KernelError::NoFreeSlots)?;

        let bottom = stack.as_mut_ptr();
        let size = stack.len();
        TaskControlBlock::paint_stack(bottom, size);
        let sp = port::init_task_stack(
            bottom,
            bottom.add(size),
            task_entry_trampoline,
            slot as *mut (),
        );

        let gen = s.tcbs[slot].generation.wrapping_add(1);
        s.tcbs[slot] = TaskControlBlock {
            sp,
            stack_bottom: bottom,
            stack_size: size,
            heap_allocated_stack: false,
            name,
            state: TaskState::Ready,
            base_priority: priority,
            effective_priority: priority,
            generation: gen,
            time_slice_remaining: TIME_SLICE_TICKS,
            run_ticks: 0,
            entry_fn: Some(entry),
            entry_arg: arg,
        };

        s.enqueue_ready(slot as u8);
        s.maybe_request_yield();
        Ok(TaskId {
            slot: slot as u8,
            generation: gen,
        })
    })
}

/// Create a task whose stack is dynamically allocated from `SYSTEM_HEAP` (`xTaskCreate`).
#[cfg(feature = "alloc")]
pub fn spawn(
    name: &'static str,
    priority: Priority,
    stack_bytes: usize,
    entry: fn(*mut ()),
    arg: *mut (),
) -> Result<TaskId, KernelError> {
    TaskControlBlock::validate_priority(priority)?;
    let aligned_size = (stack_bytes + 15) & !15;
    if aligned_size < MIN_STACK_BYTES {
        return Err(KernelError::StackTooSmall);
    }

    let layout = Layout::from_size_align(aligned_size, 16).map_err(|_| KernelError::StackTooSmall)?;
    let stack_nn = SYSTEM_HEAP.allocate(layout).ok_or(KernelError::OutOfMemory)?;

    let res = port::with_critical_section(|| unsafe {
        let s = state_mut();
        ensure_idle_task_created(s);

        let Some(slot) = (1..MAX_TASKS).find(|&i| s.tcbs[i].state == TaskState::Unused) else {
            return Err(KernelError::NoFreeSlots);
        };

        let bottom = stack_nn.as_ptr();
        TaskControlBlock::paint_stack(bottom, aligned_size);
        let sp = port::init_task_stack(
            bottom,
            bottom.add(aligned_size),
            task_entry_trampoline,
            slot as *mut (),
        );

        let gen = s.tcbs[slot].generation.wrapping_add(1);
        s.tcbs[slot] = TaskControlBlock {
            sp,
            stack_bottom: bottom,
            stack_size: aligned_size,
            heap_allocated_stack: true,
            name,
            state: TaskState::Ready,
            base_priority: priority,
            effective_priority: priority,
            generation: gen,
            time_slice_remaining: TIME_SLICE_TICKS,
            run_ticks: 0,
            entry_fn: Some(entry),
            entry_arg: arg,
        };

        s.enqueue_ready(slot as u8);
        s.maybe_request_yield();
        Ok(TaskId {
            slot: slot as u8,
            generation: gen,
        })
    });

    if res.is_err() {
        unsafe { SYSTEM_HEAP.deallocate(stack_nn) };
    }
    res
}

/// Spawn a task from an idiomatic Rust closure (`FnOnce() + Send + 'static`).
#[cfg(feature = "alloc")]
pub fn spawn_closure<F>(
    name: &'static str,
    priority: Priority,
    stack_bytes: usize,
    f: F,
) -> Result<TaskId, KernelError>
where
    F: FnOnce() + Send + 'static,
{
    fn closure_runner<F: FnOnce() + Send + 'static>(raw: *mut ()) {
        let boxed = unsafe { alloc::boxed::Box::from_raw(raw as *mut F) };
        (*boxed)();
    }

    let boxed = alloc::boxed::Box::new(f);
    let raw = alloc::boxed::Box::into_raw(boxed) as *mut ();
    match spawn(name, priority, stack_bytes, closure_runner::<F>, raw) {
        Ok(id) => Ok(id),
        Err(e) => {
            unsafe {
                drop(alloc::boxed::Box::from_raw(raw as *mut F));
            }
            Err(e)
        }
    }
}

/// Terminate the currently executing task (`vTaskDelete(NULL)`).
pub fn exit_current_task() {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        if let Some(cur) = s.current_slot {
            debug_assert!(cur != 0, "Idle task must never exit");
            s.tcbs[cur as usize].state = TaskState::Terminated;
            port::request_yield();
        }
    });
    port::yield_cpu();
}

/// Suspend a task (`vTaskSuspend`).
pub fn suspend(id: TaskId) -> Result<(), KernelError> {
    let mut yield_now = false;
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        if slot == 0 {
            return Err(KernelError::InvalidHandle);
        }
        match s.tcbs[slot].state {
            TaskState::Ready => {
                s.dequeue_ready(slot as u8);
                s.tcbs[slot].state = TaskState::Suspended;
            }
            TaskState::Running => {
                s.tcbs[slot].state = TaskState::Suspended;
                port::request_yield();
                yield_now = true;
            }
            TaskState::Blocked { .. } => {
                s.tcbs[slot].state = TaskState::Suspended;
            }
            TaskState::Suspended => {}
            TaskState::Unused | TaskState::Terminated => return Err(KernelError::InvalidHandle),
        }
        Ok(())
    })?;
    if yield_now {
        port::yield_cpu();
    }
    Ok(())
}

/// Resume a previously suspended task (`vTaskResume`).
pub fn resume(id: TaskId) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        if s.tcbs[slot].state == TaskState::Suspended {
            s.enqueue_ready(slot as u8);
            s.maybe_request_yield();
        }
        Ok(())
    })
}

/// Block the current task for `ticks` OS ticks (`vTaskDelay`).
pub fn delay_ticks(ticks: u32) {
    if ticks == 0 {
        yield_now();
        return;
    }
    let blocked = port::with_critical_section(|| unsafe {
        let s = state_mut();
        let Some(cur) = s.current_slot else {
            return false;
        };
        if cur == 0 {
            return false;
        }
        let wake = s.tick_count.wrapping_add(ticks);
        s.tcbs[cur as usize].state = TaskState::Blocked {
            wake_tick: Some(wake),
        };
        port::request_yield();
        true
    });
    if blocked {
        port::yield_cpu();
    }
}

/// Block the current task for `ms` milliseconds.
#[inline]
pub fn delay_ms(ms: u32) {
    let ticks = ((ms as u64 * TICK_RATE_HZ as u64) + 999) / 1000;
    delay_ticks(ticks as u32);
}

/// Drift-free periodic task delay (`vTaskDelayUntil`).
/// Advances `*last_wake_tick` by `period_ticks` and sleeps until that absolute tick if in the future.
pub fn delay_until(last_wake_tick: &mut u32, period_ticks: u32) {
    if period_ticks == 0 {
        return;
    }
    let target = last_wake_tick.wrapping_add(period_ticks);
    *last_wake_tick = target;

    let blocked = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if tick_reached(s.tick_count, target) {
            return false;
        }
        let Some(cur) = s.current_slot else {
            return false;
        };
        if cur == 0 {
            return false;
        }
        s.tcbs[cur as usize].state = TaskState::Blocked {
            wake_tick: Some(target),
        };
        port::request_yield();
        true
    });
    if blocked {
        port::yield_cpu();
    }
}

/// Cooperatively yield CPU to any equal- or higher-priority ready task (`taskYIELD`).
#[inline]
pub fn yield_now() {
    port::request_yield();
    port::yield_cpu();
}

/// Suspend task context switches without masking hardware interrupts (`vTaskSuspendAll`).
pub fn suspend_scheduler() {
    port::with_critical_section(|| unsafe {
        state_mut().scheduler_suspended += 1;
    });
}

/// Resume task context switches (`xTaskResumeAll`).
pub fn resume_scheduler() {
    let do_yield = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if s.scheduler_suspended > 0 {
            s.scheduler_suspended -= 1;
        }
        if s.scheduler_suspended == 0 && (s.pending_yield_on_resume || s.should_preempt_current()) {
            s.pending_yield_on_resume = false;
            port::request_yield();
            true
        } else {
            false
        }
    });
    if do_yield {
        port::yield_cpu();
    }
}

/// Current monotonic OS tick counter (`xTaskGetTickCount`).
#[inline]
pub fn tick_count() -> u32 {
    port::with_critical_section(|| unsafe { state_mut().tick_count })
}

/// Number of completed task context switches since boot.
#[inline]
pub fn context_switch_count() -> u32 {
    port::with_critical_section(|| unsafe { state_mut().context_switches })
}

/// Handle of the currently running task (`xTaskGetCurrentTaskHandle`).
pub fn current_task_id() -> Option<TaskId> {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.current_slot?;
        Some(TaskId {
            slot,
            generation: s.tcbs[slot as usize].generation,
        })
    })
}

/// Query diagnostic information for a task (`vTaskGetInfo`).
pub fn task_info(id: TaskId) -> Result<TaskInfo, KernelError> {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        let tcb = &s.tcbs[slot];
        Ok(TaskInfo {
            id,
            name: tcb.name,
            state: tcb.state,
            base_priority: tcb.base_priority,
            effective_priority: tcb.effective_priority,
            stack_size: tcb.stack_size,
            stack_high_water_mark_bytes: tcb.high_water_mark_bytes(),
            run_ticks: tcb.run_ticks,
        })
    })
}

/// Change a task's base priority (`vTaskPrioritySet`).
pub fn set_task_priority(id: TaskId, new_prio: Priority) -> Result<(), KernelError> {
    TaskControlBlock::validate_priority(new_prio)?;
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        if slot == 0 {
            return Err(KernelError::InvalidHandle);
        }
        let was_inherited = s.tcbs[slot].effective_priority > s.tcbs[slot].base_priority;
        s.tcbs[slot].base_priority = new_prio;
        let target_eff = if was_inherited {
            s.tcbs[slot].effective_priority.max(new_prio)
        } else {
            new_prio
        };
        update_effective_priority_locked(s, slot as u8, target_eff);
        s.maybe_request_yield();
        Ok(())
    })
}

#[inline]
unsafe fn update_effective_priority_locked(s: &mut SchedulerState, slot: u8, new_eff: Priority) {
    let old_eff = s.tcbs[slot as usize].effective_priority;
    if old_eff == new_eff {
        return;
    }
    if s.tcbs[slot as usize].state == TaskState::Ready {
        s.dequeue_ready(slot);
        s.tcbs[slot as usize].effective_priority = new_eff;
        s.enqueue_ready(slot);
    } else {
        s.tcbs[slot as usize].effective_priority = new_eff;
    }
}

// ---- Internal kernel hooks used by `sync` and `port` ----

/// Query diagnostic snapshot of raw TCB `slot` (`0 .. MAX_TASKS`) if active, avoiding large stack arrays in callers.
pub fn task_info_by_slot(slot: usize) -> Option<TaskInfo> {
    if slot >= MAX_TASKS {
        return None;
    }
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let tcb = &s.tcbs[slot];
        if matches!(tcb.state, TaskState::Unused | TaskState::Terminated) {
            None
        } else {
            Some(TaskInfo {
                id: TaskId {
                    slot: slot as u8,
                    generation: tcb.generation,
                },
                name: tcb.name,
                state: tcb.state,
                base_priority: tcb.base_priority,
                effective_priority: tcb.effective_priority,
                stack_size: tcb.stack_size,
                stack_high_water_mark_bytes: tcb.high_water_mark_bytes(),
                run_ticks: tcb.run_ticks,
            })
        }
    })
}

/// Enumerate all active tasks (`uxTaskGetSystemState`) into `out`, returning the number of tasks written.
/// Used by `gienah-os` Shell (`ps` command) and system monitors.
pub fn list_tasks(out: &mut [TaskInfo]) -> usize {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let mut written = 0usize;
        for slot in 0..MAX_TASKS {
            if written >= out.len() {
                break;
            }
            let tcb = &s.tcbs[slot];
            if !matches!(tcb.state, TaskState::Unused | TaskState::Terminated) {
                out[written] = TaskInfo {
                    id: TaskId {
                        slot: slot as u8,
                        generation: tcb.generation,
                    },
                    name: tcb.name,
                    state: tcb.state,
                    base_priority: tcb.base_priority,
                    effective_priority: tcb.effective_priority,
                    stack_size: tcb.stack_size,
                    stack_high_water_mark_bytes: tcb.high_water_mark_bytes(),
                    run_ticks: tcb.run_ticks,
                };
                written += 1;
            }
        }
        written
    })
}

/// Block the current task inside an already-entered critical section.
///
/// # Safety
/// Must only be called from within `port::with_critical_section`.
pub unsafe fn block_current_task_locked(max_wait_ticks: Option<u32>) {
    let s = state_mut();
    let Some(cur) = s.current_slot else {
        return;
    };
    let wake_tick = max_wait_ticks.map(|dt| s.tick_count.wrapping_add(dt));
    s.tcbs[cur as usize].state = TaskState::Blocked { wake_tick };
    port::request_yield();
}

/// Unblock a waiting task inside an already-entered critical section.
/// Returns `true` if the unblocked task has higher effective priority than the currently running task.
///
/// # Safety
/// Must only be called from within `port::with_critical_section`.
pub unsafe fn unblock_task_locked(id: TaskId) -> bool {
    let s = state_mut();
    let Ok(slot) = s.resolve_id(id) else {
        return false;
    };
    if matches!(s.tcbs[slot].state, TaskState::Blocked { .. }) {
        s.enqueue_ready(slot as u8);
        let higher = s
            .current_slot
            .map_or(false, |cur| s.tcbs[slot].effective_priority > s.tcbs[cur as usize].effective_priority);
        s.maybe_request_yield();
        higher
    } else {
        false
    }
}

/// Read a task's current effective priority inside a critical section.
pub(crate) unsafe fn effective_priority_locked(id: TaskId) -> Option<Priority> {
    let s = state_mut();
    let slot = s.resolve_id(id).ok()?;
    Some(s.tcbs[slot].effective_priority)
}

/// Boost `owner`'s effective priority to at least `min_prio` (Priority Inheritance).
pub(crate) unsafe fn inherit_priority_locked(owner: TaskId, min_prio: Priority) {
    let s = state_mut();
    let Ok(slot) = s.resolve_id(owner) else {
        return;
    };
    if min_prio > s.tcbs[slot].effective_priority {
        update_effective_priority_locked(s, slot as u8, min_prio);
        s.maybe_request_yield();
    }
}

/// Recompute `owner`'s effective priority as `max(base_priority, max_waiter_prio)`.
pub(crate) unsafe fn adjust_inherited_priority_locked(
    owner: TaskId,
    max_waiter_prio: Option<Priority>,
) {
    let s = state_mut();
    let Ok(slot) = s.resolve_id(owner) else {
        return;
    };
    let target = match max_waiter_prio {
        Some(wp) => s.tcbs[slot].base_priority.max(wp),
        None => s.tcbs[slot].base_priority,
    };
    update_effective_priority_locked(s, slot as u8, target);
    s.maybe_request_yield();
}

/// Helper used by `host_mock` to obtain the current task's saved stack pointer.
#[allow(dead_code)]
pub(crate) unsafe fn current_task_sp() -> *mut u8 {
    let s = state_mut();
    match s.current_slot {
        Some(slot) => s.tcbs[slot as usize].sp,
        None => ptr::null_mut(),
    }
}

/// Verify both Level-1 (`sp` bounds) and Level-2 (16-byte bottom guard band) stack integrity
/// for the currently running task, invoking `stack_overflow_hook` immediately on violation.
#[cfg_attr(
    not(any(target_arch = "xtensa", target_arch = "arm", test)),
    allow(dead_code)
)]
pub(crate) fn verify_current_stack_sp(current_sp: *const u8) {
    let overflow = port::with_critical_section(|| unsafe {
        let s = state_mut();
        let cur = s.current_slot?;
        let tcb = &s.tcbs[cur as usize];
        if !tcb.is_sp_within_bounds(current_sp) || !tcb.is_canary_intact() {
            let hook = s.stack_overflow_hook?;
            let id = TaskId {
                slot: cur,
                generation: tcb.generation,
            };
            Some((hook, id, tcb.name))
        } else {
            None
        }
    });
    if let Some((hook, id, name)) = overflow {
        hook(id, name);
    }
}

/// Hardware Tick ISR entry point (`xTaskIncrementTick`).
///
/// Advances `tick_count`, wakes any timed-blocked tasks whose `wake_tick` has arrived,
/// updates round-robin time-slice quantum, dispatches expired software timers,
/// and returns `true` if a context switch is required.
pub fn on_tick_isr() -> bool {
    let mut need_switch = false;
    let mut tick_hook_and_now: Option<(fn(u32) -> bool, u32)> = None;
    let mut overflow_alert: Option<(fn(TaskId, &'static str), TaskId, &'static str)> = None;
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        if !s.running {
            return;
        }
        let now = s.tick_count.wrapping_add(1);
        s.tick_count = now;
        if let Some(h) = s.tick_hook {
            tick_hook_and_now = Some((h, now));
        }

        if let Some(cur) = s.current_slot {
            let cur_idx = cur as usize;
            s.tcbs[cur_idx].run_ticks = s.tcbs[cur_idx].run_ticks.wrapping_add(1);
            if s.tcbs[cur_idx].time_slice_remaining > 0 {
                s.tcbs[cur_idx].time_slice_remaining -= 1;
            }
            // Periodic Level-2 16-byte guard check on every tick (catches overflow even without switching!)
            if !s.tcbs[cur_idx].is_canary_intact() {
                if let Some(hook) = s.stack_overflow_hook {
                    let id = TaskId {
                        slot: cur,
                        generation: s.tcbs[cur_idx].generation,
                    };
                    overflow_alert = Some((hook, id, s.tcbs[cur_idx].name));
                }
            }
        }

        // Wake tasks whose delay or timed-wait deadline expired.
        for slot in 1..MAX_TASKS {
            if let TaskState::Blocked {
                wake_tick: Some(wake),
            } = s.tcbs[slot].state
            {
                if tick_reached(now, wake) {
                    s.enqueue_ready(slot as u8);
                }
            }
        }

        if s.scheduler_suspended > 0 {
            s.pending_yield_on_resume = true;
            return;
        }

        if let Some(cur) = s.current_slot {
            let cur_prio = s.tcbs[cur as usize].effective_priority;
            if s.should_preempt_current() {
                need_switch = true;
            } else if s.tcbs[cur as usize].time_slice_remaining == 0
                && !s.ready_queues[cur_prio as usize].is_empty()
            {
                // Equal-priority task waiting -> round-robin time slice expired!
                need_switch = true;
            }
        }
    });

    if let Some((hook, id, name)) = overflow_alert {
        hook(id, name);
    }

    // Invoke optional OS-layer tick hook (e.g. `gienah-os` Software Timer service).
    if let Some((hook, now)) = tick_hook_and_now {
        if hook(now) {
            need_switch = true;
        }
    }

    if need_switch {
        port::request_yield();
    }
    need_switch
}

/// Architecture context-switch core (`vTaskSwitchContext`), invoked from the assembly
/// trap/PendSV handler with the interrupted task's saved stack pointer `current_sp`.
///
/// Saves `current_sp` into the outgoing task's TCB, checks its stack canary, selects
/// the highest-priority `Ready` task, and returns the incoming task's saved stack pointer.
#[no_mangle]
pub unsafe extern "C" fn switch_context(current_sp: *mut u8) -> *mut u8 {
    port::with_critical_section(|| {
        let s = state_mut();
        if !s.running || s.scheduler_suspended > 0 {
            return current_sp;
        }

        if let Some(cur) = s.current_slot {
            let cur_idx = cur as usize;
            s.tcbs[cur_idx].sp = current_sp;

            // Both Level-1 (`sp` bounds) AND Level-2 (16-byte bottom guard band) verification!
            if !s.tcbs[cur_idx].is_sp_within_bounds(current_sp)
                || !s.tcbs[cur_idx].is_canary_intact()
            {
                if let Some(hook) = s.stack_overflow_hook {
                    let id = TaskId {
                        slot: cur,
                        generation: s.tcbs[cur_idx].generation,
                    };
                    hook(id, s.tcbs[cur_idx].name);
                }
            }

            // If still `Running` (i.e. preempted or yielded rather than blocked/suspended/terminated),
            // put back at the tail of its priority ready ring for round-robin fairness.
            if s.tcbs[cur_idx].state == TaskState::Running {
                s.enqueue_ready(cur);
            }
        }

        let next_slot = s.pop_highest_ready().unwrap_or(0);
        let prev_slot = s.current_slot;
        s.current_slot = Some(next_slot);
        s.tcbs[next_slot as usize].state = TaskState::Running;
        if prev_slot != Some(next_slot)
            || s.tcbs[next_slot as usize].time_slice_remaining == 0
        {
            s.tcbs[next_slot as usize].time_slice_remaining = TIME_SLICE_TICKS;
        }
        if prev_slot != Some(next_slot) {
            s.context_switches = s.context_switches.wrapping_add(1);
        }

        s.tcbs[next_slot as usize].sp
    })
}

/// Synchronize kernel millisecond tick counter from an external hardware/SDK timer (`sdk-hosted`).
pub fn set_external_tick_count(ms: u32) {
    let hook = port::with_critical_section(|| unsafe {
        let s = state_mut();
        s.tick_count = ms;
        s.tick_hook
    });
    if let Some(h) = hook {
        let _ = h(ms);
    }
}

/// Start the RTOS scheduler (`vTaskStartScheduler`) on hardware with CPU clock `cpu_hz`.
/// Never returns once started.
pub fn start_scheduler(cpu_hz: u32) -> ! {
    SYSTEM_HEAP.init();
    let first_sp = port::with_critical_section(|| unsafe {
        let s = state_mut();
        ensure_idle_task_created(s);
        let first_slot = s.pop_highest_ready().unwrap_or(0);
        s.current_slot = Some(first_slot);
        s.tcbs[first_slot as usize].state = TaskState::Running;
        s.tcbs[first_slot as usize].time_slice_remaining = TIME_SLICE_TICKS;
        s.running = true;
        s.tcbs[first_slot as usize].sp
    });

    unsafe { port::start_first_task(first_sp, cpu_hz, TICK_RATE_HZ) }
}

// ---- Host Simulation Helpers (`#[cfg(any(test, feature = "std-mock"))]`) ----

#[cfg(any(test, feature = "std-mock"))]
pub fn test_start_simulated() -> TaskId {
    SYSTEM_HEAP.init();
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        ensure_idle_task_created(s);
        let first_slot = s.pop_highest_ready().unwrap_or(0);
        s.current_slot = Some(first_slot);
        s.tcbs[first_slot as usize].state = TaskState::Running;
        s.tcbs[first_slot as usize].time_slice_remaining = TIME_SLICE_TICKS;
        s.running = true;
        TaskId {
            slot: first_slot,
            generation: s.tcbs[first_slot as usize].generation,
        }
    })
}

#[cfg(any(test, feature = "std-mock"))]
pub fn test_step_switch() {
    unsafe {
        let sp = current_task_sp();
        let _ = switch_context(sp);
    }
}

#[cfg(any(test, feature = "std-mock"))]
pub fn test_reset_kernel() {
    port::host_mock::set_yield_hook(None);
    let _ = port::host_mock::take_yield_pending();
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        for slot in 1..MAX_TASKS {
            if s.tcbs[slot].heap_allocated_stack && !s.tcbs[slot].stack_bottom.is_null() {
                if let Some(nn) = NonNull::new(s.tcbs[slot].stack_bottom) {
                    SYSTEM_HEAP.deallocate(nn);
                }
            }
        }
        *s = SchedulerState::new();
    });
}
