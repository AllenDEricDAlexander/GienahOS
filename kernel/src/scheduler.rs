//! O(1) Bitmap Preemptive Priority + Round-Robin Scheduler (`tasks.c` in FreeRTOS).
//!
//! Features:
//! - O(1) highest-priority ready lookup via `u32::leading_zeros` (`NSA` on Xtensa, `CLZ` on Cortex-M)
//! - Round-robin time-slicing among equal-priority ready tasks (`TIME_SLICE_TICKS`)
//! - Wrap-safe tick comparisons (`wrapping_sub`) for `delay_ticks` and `delay_until`
//! - Priority inheritance support (`inherit_priority` / `set_inherited_priority` / `restore_base_priority`)
//! - Built-in Idle task (slot `0`, priority `0`) performing deferred stack reclamation & optional idle hook

#[cfg(feature = "alloc")]
use core::alloc::Layout;
use core::cell::UnsafeCell;
use core::ptr::{self, NonNull};

use crate::config::{
    IDLE_TASK_STACK_SIZE, MAX_PRIORITIES, MAX_TASKS, TICK_RATE_HZ, TIME_SLICE_TICKS,
};
use crate::heap::SYSTEM_HEAP;
use crate::port;
use crate::task::{
    KernelError, Priority, TaskControlBlock, TaskId, TaskInfo, TaskResourceStats, TaskState,
};

const MIN_STACK_BYTES: usize = 192;

#[cfg(test)]
mod tests;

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

type TickHook = fn(u32) -> bool;
type StackOverflowHook = fn(TaskId, &'static str);

struct SchedulerState {
    tcbs: [TaskControlBlock; MAX_TASKS],
    ready_queues: [ReadyRing; MAX_PRIORITIES],
    /// All blocked mutex waiters share a single FIFO. Each TCB records its
    /// mutex identity and owner, so an individual RawMutex need not reserve
    /// a full MAX_TASKS wait array.
    mutex_waiters: ReadyRing,
    ready_bitmap: u32,
    current_slot: Option<u8>,
    tick_count: u32,
    running: bool,
    scheduler_suspended: u32,
    pending_yield_on_resume: bool,
    context_switches: u32,
    idle_hook: Option<fn()>,
    idle_wait_hook: Option<fn() -> bool>,
    tick_hook: Option<TickHook>,
    stack_overflow_hook: Option<StackOverflowHook>,
    peak_tasks: usize,
    peak_stack_bytes: usize,
    reaped_tasks: u32,
    terminated: u32,
}

impl SchedulerState {
    const fn new() -> Self {
        const EMPTY_TCB: TaskControlBlock = TaskControlBlock::empty();
        const EMPTY_RING: ReadyRing = ReadyRing::new();
        Self {
            tcbs: [EMPTY_TCB; MAX_TASKS],
            ready_queues: [EMPTY_RING; MAX_PRIORITIES],
            mutex_waiters: EMPTY_RING,
            ready_bitmap: 0,
            current_slot: None,
            tick_count: 0,
            running: false,
            scheduler_suspended: 0,
            pending_yield_on_resume: false,
            context_switches: 0,
            idle_hook: None,
            idle_wait_hook: None,
            tick_hook: None,
            stack_overflow_hook: None,
            peak_tasks: 0,
            peak_stack_bytes: 0,
            reaped_tasks: 0,
            terminated: 0,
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
        if !self.running || !self.should_preempt_current() {
            return;
        }
        if self.scheduler_suspended > 0 {
            self.pending_yield_on_resume = true;
        } else {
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
            || tcb.generation != id.generation()
        {
            return Err(KernelError::InvalidHandle);
        }
        Ok(idx)
    }

    /// Task stacks still awaiting reclamation also consume resources.
    fn record_task_usage(&mut self) {
        let mut slots = 0;
        let mut stack_bytes = 0;
        for tcb in &self.tcbs {
            if tcb.state != TaskState::Unused {
                slots += 1;
                stack_bytes += tcb.stack_size;
            }
        }
        self.peak_tasks = self.peak_tasks.max(slots);
        self.peak_stack_bytes = self.peak_stack_bytes.max(stack_bytes);
    }

    fn blocking_task(&self) -> Result<TaskId, KernelError> {
        if !self.running || port::in_interrupt() {
            return Err(KernelError::NotInTaskContext);
        }
        let Some(slot) = self.current_slot else {
            return Err(KernelError::NotInTaskContext);
        };
        let tcb = &self.tcbs[slot as usize];
        if slot == 0 || tcb.state != TaskState::Running {
            return Err(KernelError::NotInTaskContext);
        }
        if self.scheduler_suspended > 0 {
            return Err(KernelError::WouldBlock);
        }
        Ok(TaskId::new(slot, tcb.generation))
    }

    /// Remove a wait relation when a task leaves Blocked; returns whether
    /// the priority-inheritance graph changed.
    fn clear_wait(&mut self, slot: usize) -> bool {
        self.tcbs[slot].wait_queue = 0;
        if self.tcbs[slot].wait_owner.take().is_some() {
            self.mutex_waiters.remove(slot as u8);
            true
        } else {
            false
        }
    }

    /// Wake waiters of the released mutex, or all mutex waiters of an
    /// exiting owner. FIFO order is retained among equal priorities by the
    /// ready queues. No mutex or user memory is dereferenced.
    fn wake_mutex_waiters(&mut self, owner: TaskId, queue: Option<usize>) -> bool {
        let waiting = self.mutex_waiters;
        let mut changed = false;
        for i in 0..waiting.len as usize {
            let slot = waiting.buf[(waiting.head as usize + i) % MAX_TASKS] as usize;
            let tcb = &self.tcbs[slot];
            if tcb.wait_owner == Some(owner) && queue.map_or(true, |key| tcb.wait_queue == key) {
                self.clear_wait(slot);
                if matches!(self.tcbs[slot].state, TaskState::Blocked { .. }) {
                    self.enqueue_ready(slot as u8);
                }
                changed = true;
            }
        }
        changed
    }
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

#[repr(C, align(16))]
struct AlignedIdleStack([u8; IDLE_TASK_STACK_SIZE]);

static SCHED: SyncCell<SchedulerState> = SyncCell(UnsafeCell::new(SchedulerState::new()));
static IDLE_STACK: SyncCell<AlignedIdleStack> = SyncCell(UnsafeCell::new(AlignedIdleStack(
    [0u8; IDLE_TASK_STACK_SIZE],
)));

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
    // Normal Rust return has dropped the task's locals. Unlike an explicit
    // exit request, completion can also discard abandoned RawMutex ownership.
    finish_current_task(true).expect("task returned outside schedulable context");
    // A terminated task is never scheduled again. Do not return through
    // an artificial entry stack if the platform unexpectedly yields back.
    loop {
        port::yield_cpu();
    }
}

/// System Idle Task (`prvIdleTask`, slot `0`, priority `0`).
fn idle_task_main(_arg: *mut ()) {
    loop {
        reap_terminated_tasks();
        let (hook, wait_hook) = port::with_critical_section(|| unsafe {
            let s = state_mut();
            (s.idle_hook, s.idle_wait_hook)
        });
        if let Some(h) = hook {
            h();
        }
        if wait_hook.map_or(true, |h| h()) {
            port::wait_for_interrupt();
        }
    }
}

/// Reclaim dynamic heap stacks from tasks that have exited (`Terminated -> Unused`).
pub fn reap_terminated_tasks() -> usize {
    if port::in_interrupt() {
        return 0;
    }
    let mut reclaimed = 0;
    // Only visit slots pending at entry. Never free the stack that is
    // still carrying the current CPU context. Another reaper may preempt us.
    let mut pending = port::with_critical_section(|| unsafe { state_mut().terminated });
    while pending != 0 {
        let slot = pending.trailing_zeros() as usize;
        pending &= pending - 1;
        let stack = port::with_critical_section(|| unsafe {
            let s = state_mut();
            if s.tcbs[slot].state != TaskState::Terminated || s.current_slot == Some(slot as u8) {
                return None;
            }
            let tcb = &mut s.tcbs[slot];
            let ptr = if tcb.heap_allocated_stack {
                NonNull::new(tcb.stack_bottom)
            } else {
                None
            };
            *tcb = TaskControlBlock {
                generation: tcb.generation,
                ..TaskControlBlock::empty()
            };
            s.terminated &= !(1 << slot);
            s.reaped_tasks = s.reaped_tasks.saturating_add(1);
            reclaimed += 1;
            ptr
        });
        if let Some(ptr) = stack {
            unsafe { SYSTEM_HEAP.deallocate(ptr) };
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
        let sp = port::init_task_stack(buf, buf.add(len), task_entry_trampoline, ptr::null_mut());
        let gen = s.tcbs[0].generation + 1;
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
            wait_queue: 0,
            wait_owner: None,
            owned_mutexes: 0,
        };
        s.enqueue_ready(0);
        s.record_task_usage();
    }
}

/// Register an optional callback invoked on each iteration of the Idle task (`vApplicationIdleHook`).
pub fn set_idle_hook(hook: Option<fn()>) {
    port::with_critical_section(|| unsafe {
        state_mut().idle_hook = hook;
    });
}

/// An optional idle sleep policy. Returning false keeps the Idle task
/// running, while true permits the port's low-power wait instruction.
pub fn set_idle_wait_hook(hook: Option<fn() -> bool>) {
    port::with_critical_section(|| unsafe {
        state_mut().idle_wait_hook = hook;
    });
}

/// Register an OS-layer tick extension hook (`vApplicationTickHook`, e.g. for `gienah-os` Software Timers).
/// The hook receives the updated `tick_count` and returns `true` if a context switch should be requested.
pub fn set_tick_hook(hook: Option<TickHook>) {
    port::with_critical_section(|| unsafe {
        state_mut().tick_hook = hook;
    });
}

/// Register an optional callback invoked if a task corrupts its stack canary (`vApplicationStackOverflowHook`).
pub fn set_stack_overflow_hook(hook: Option<StackOverflowHook>) {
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
    if port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
    if cfg!(all(
        feature = "sdk-hosted",
        not(any(test, feature = "std-mock"))
    )) {
        return Err(KernelError::NotInTaskContext);
    }
    TaskControlBlock::validate_priority(priority)?;
    if stack.len() < MIN_STACK_BYTES {
        return Err(KernelError::StackTooSmall);
    }

    reap_terminated_tasks();
    // SAFETY: the caller transferred the exclusive static stack.
    unsafe {
        install_task(
            name,
            priority,
            stack.as_mut_ptr(),
            stack.len(),
            false,
            entry,
            arg,
        )
    }
}

/// Both stack sources follow the same publish sequence. The caller owns
/// an exclusive, valid stack until the task becomes visible to the scheduler.
unsafe fn install_task(
    name: &'static str,
    priority: Priority,
    bottom: *mut u8,
    size: usize,
    heap_allocated_stack: bool,
    entry: fn(*mut ()),
    arg: *mut (),
) -> Result<TaskId, KernelError> {
    // Filling a multi-KiB stack must not mask peripheral interrupts.
    TaskControlBlock::paint_stack(bottom, size);
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        ensure_idle_task_created(s);

        let slot = (1..MAX_TASKS)
            .find(|&i| {
                s.tcbs[i].state == TaskState::Unused
                    && s.tcbs[i].generation < TaskId::MAX_GENERATION
            })
            .ok_or(KernelError::NoFreeSlots)?;

        let sp = port::init_task_stack(
            bottom,
            bottom.add(size),
            task_entry_trampoline,
            slot as *mut (),
        );

        let gen = s.tcbs[slot].generation + 1;
        s.tcbs[slot] = TaskControlBlock {
            sp,
            stack_bottom: bottom,
            stack_size: size,
            heap_allocated_stack,
            name,
            state: TaskState::Ready,
            base_priority: priority,
            effective_priority: priority,
            generation: gen,
            time_slice_remaining: TIME_SLICE_TICKS,
            run_ticks: 0,
            entry_fn: Some(entry),
            entry_arg: arg,
            wait_queue: 0,
            wait_owner: None,
            owned_mutexes: 0,
        };

        s.enqueue_ready(slot as u8);
        s.record_task_usage();
        s.maybe_request_yield();
        Ok(TaskId::new(slot as u8, gen))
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
    if port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
    if cfg!(all(
        feature = "sdk-hosted",
        not(any(test, feature = "std-mock"))
    )) {
        return Err(KernelError::NotInTaskContext);
    }
    TaskControlBlock::validate_priority(priority)?;
    let aligned_size = stack_bytes
        .checked_add(15)
        .ok_or(KernelError::StackTooSmall)?
        & !15;
    if aligned_size < MIN_STACK_BYTES {
        return Err(KernelError::StackTooSmall);
    }

    let layout =
        Layout::from_size_align(aligned_size, 16).map_err(|_| KernelError::StackTooSmall)?;
    reap_terminated_tasks();
    let stack_nn = SYSTEM_HEAP
        .allocate(layout)
        .ok_or(KernelError::OutOfMemory)?;

    // SAFETY: this fresh allocation belongs exclusively to the new task.
    let res = unsafe {
        install_task(
            name,
            priority,
            stack_nn.as_ptr(),
            aligned_size,
            true,
            entry,
            arg,
        )
    };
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
        // Move the closure out before invoking it. The short-lived Box
        // allocation is released even if the function performs a task exit.
        let f = *unsafe { alloc::boxed::Box::from_raw(raw as *mut F) };
        f();
    }

    if port::in_interrupt()
        || cfg!(all(
            feature = "sdk-hosted",
            not(any(test, feature = "std-mock"))
        ))
    {
        return Err(KernelError::NotInTaskContext);
    }
    TaskControlBlock::validate_priority(priority)?;
    reap_terminated_tasks();
    // Box::new aborts on an exhausted allocator. Allocate fallibly so
    // spawn_closure honors its Result even if the closure capture is large.
    let layout = Layout::new::<F>();
    let closure_ptr = if layout.size() == 0 {
        NonNull::<F>::dangling().as_ptr()
    } else {
        NonNull::new(unsafe { alloc::alloc::alloc(layout) })
            .ok_or(KernelError::OutOfMemory)?
            .as_ptr() as *mut F
    };
    unsafe { closure_ptr.write(f) };
    let raw = closure_ptr.cast::<()>();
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

fn finish_current_task(allow_abandoned_mutexes: bool) -> Result<(), KernelError> {
    if !can_block() {
        return Err(KernelError::NotInTaskContext);
    }
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let id = s.blocking_task()?;
        let cur = id.slot_index();
        if s.tcbs[cur].owned_mutexes != 0 && !allow_abandoned_mutexes {
            return Err(KernelError::WouldBlock);
        }
        s.tcbs[cur].state = TaskState::Terminated;
        s.terminated |= 1 << cur;
        s.tcbs[cur].owned_mutexes = 0;
        s.clear_wait(cur);
        // Raw mutexes may be abandoned by a function that returns without
        // unlocking them. Wake every affected waiter; each mutex recognizes
        // the stale owner generation before its next acquisition.
        s.wake_mutex_waiters(id, None);
        recompute_inherited_priorities(s);
        port::request_yield();
        Ok(())
    })?;
    port::yield_cpu();
    // The host mock switches IDs but runs all test code on one simulated
    // call stack. Hardware must never resume a terminated task.
    #[cfg(all(
        not(any(test, feature = "std-mock")),
        any(target_arch = "arm", target_arch = "xtensa")
    ))]
    loop {
        port::yield_cpu();
    }
    #[cfg(any(
        test,
        feature = "std-mock",
        not(any(target_arch = "arm", target_arch = "xtensa"))
    ))]
    return Ok(());
}

/// Explicitly exit the current non-Idle task. Its stack will be reaped after
/// switching away. The caller must release owned resources first; this API
/// does not unwind Rust frames or run their destructors. Prefer returning
/// normally from the task entry function.
pub fn try_exit_current_task() -> Result<(), KernelError> {
    finish_current_task(false)
}

/// Legacy self-exit API. If the caller cannot safely exit (e.g. while holding
/// a mutex or inside an ISR), leaves the task running. Use
/// `try_exit_current_task` when the rejection reason is needed.
pub fn exit_current_task() {
    let _ = try_exit_current_task();
}

/// Suspend a task (`vTaskSuspend`).
pub fn suspend(id: TaskId) -> Result<(), KernelError> {
    if port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
    let can_block = can_block();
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
                if !can_block {
                    return Err(KernelError::WouldBlock);
                }
                s.tcbs[slot].state = TaskState::Suspended;
                port::request_yield();
                yield_now = true;
            }
            TaskState::Blocked { .. } => {
                s.tcbs[slot].state = TaskState::Suspended;
                if s.clear_wait(slot) {
                    recompute_inherited_priorities(s);
                }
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
    if port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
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
    if !can_block() {
        return;
    }
    if ticks == 0 {
        yield_now();
        return;
    }
    let mut remaining = ticks;
    while remaining > 0 {
        // The wrap-safe deadline comparison supports at most half the
        // counter's range. Long waits are split into legal deadlines.
        let chunk = remaining.min(i32::MAX as u32);
        let blocked = port::with_critical_section(|| unsafe {
            block_current_on_locked(0, None, Some(chunk)).is_ok()
        });
        if !blocked {
            return;
        }
        port::yield_cpu();
        remaining -= chunk;
    }
}

/// Block the current task for `ms` milliseconds.
#[inline]
pub fn delay_ms(ms: u32) {
    let ticks = (ms as u64 * TICK_RATE_HZ as u64).div_ceil(1000);
    delay_ticks(ticks.min(u32::MAX as u64) as u32);
}

/// Drift-free periodic task delay (`vTaskDelayUntil`).
/// Advances `*last_wake_tick` by `period_ticks` and sleeps until that absolute tick if in the future.
pub fn delay_until(last_wake_tick: &mut u32, period_ticks: u32) {
    if period_ticks == 0 || !can_block() {
        return;
    }
    let previous = *last_wake_tick;
    let target = previous.wrapping_add(period_ticks);
    *last_wake_tick = target;
    if period_ticks > i32::MAX as u32 {
        // For long periods, compare elapsed time from the caller's previous
        // wake, not signed distance to a target beyond half the tick range.
        delay_ticks(period_ticks.saturating_sub(tick_count().wrapping_sub(previous)));
        return;
    }

    let blocked = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if tick_reached(s.tick_count, target) {
            return false;
        }
        let Ok(id) = s.blocking_task() else {
            return false;
        };
        s.clear_wait(id.slot_index());
        s.tcbs[id.slot_index()].state = TaskState::Blocked {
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
    if !port::interrupts_enabled() || port::in_interrupt() || current_task_id().is_none() {
        return;
    }
    let deferred = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if s.scheduler_suspended == 0 {
            return false;
        }
        s.pending_yield_on_resume = true;
        true
    });
    if !deferred {
        port::yield_cpu();
    }
}

/// Suspend task context switches without masking hardware interrupts (`vTaskSuspendAll`).
pub fn suspend_scheduler() {
    if port::in_interrupt() {
        return;
    }
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        if s.running {
            s.scheduler_suspended = s.scheduler_suspended.saturating_add(1);
        }
    });
}

/// Resume task context switches (`xTaskResumeAll`).
pub fn resume_scheduler() {
    if port::in_interrupt() {
        return;
    }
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
    if port::in_interrupt() {
        return None;
    }
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.current_slot?;
        if !s.running || s.tcbs[slot as usize].state != TaskState::Running {
            return None;
        }
        Some(TaskId::new(slot, s.tcbs[slot as usize].generation))
    })
}

/// Check before entering a packet/queue/driver critical section if a
/// blocking wait can be performed in this execution context.
pub fn can_block() -> bool {
    port::interrupts_enabled()
        && !port::in_interrupt()
        && port::with_critical_section(|| unsafe { state_mut().blocking_task().is_ok() })
}

/// Check slot and generation without inspecting the task's stack. Suspended
/// tasks are alive; terminated tasks are not, even before idle reaps them.
pub fn task_is_alive(id: TaskId) -> bool {
    port::with_critical_section(|| unsafe { state_mut().resolve_id(id).is_ok() })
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
    if port::in_interrupt() {
        return Err(KernelError::NotInTaskContext);
    }
    TaskControlBlock::validate_priority(new_prio)?;
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        if slot == 0 {
            return Err(KernelError::InvalidHandle);
        }
        s.tcbs[slot].base_priority = new_prio;
        recompute_inherited_priorities(s);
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

/// Recompute inherited priorities from the live waiter->owner graph. Each
/// task can wait on only one mutex at a time, but may own any number of
/// mutexes. This bounded fixed-point calculation handles nested locks,
/// chains of arbitrary task length, priority changes and timeout removal
/// using MAX_TASKS bytes of scratch space. It does not scan or retain any
/// raw pointer to mutex objects.
fn recompute_inherited_priorities(s: &mut SchedulerState) {
    let mut effective = [0; MAX_TASKS];
    for (slot, tcb) in s.tcbs.iter().enumerate() {
        effective[slot] = tcb.base_priority;
    }
    for _ in 0..MAX_TASKS {
        let mut changed = false;
        for slot in 1..MAX_TASKS {
            let tcb = &s.tcbs[slot];
            if !matches!(tcb.state, TaskState::Blocked { .. }) {
                continue;
            }
            if let Some(owner) = tcb.wait_owner.and_then(|id| s.resolve_id(id).ok()) {
                if effective[owner] < effective[slot] {
                    effective[owner] = effective[slot];
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    for (slot, priority) in effective.into_iter().enumerate() {
        if !matches!(
            s.tcbs[slot].state,
            TaskState::Unused | TaskState::Terminated
        ) {
            unsafe { update_effective_priority_locked(s, slot as u8, priority) };
        }
    }
    s.maybe_request_yield();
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
                id: TaskId::new(slot as u8, tcb.generation),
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
        for (slot, tcb) in s.tcbs.iter().enumerate() {
            if written >= out.len() {
                break;
            }
            if !matches!(tcb.state, TaskState::Unused | TaskState::Terminated) {
                out[written] = TaskInfo {
                    id: TaskId::new(slot as u8, tcb.generation),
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

/// Snapshot task counts and reserved stack bytes without scanning stack
/// watermarks or allocating a task array on the caller's stack.
pub fn task_resource_stats() -> TaskResourceStats {
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let mut stats = TaskResourceStats {
            max_tasks: MAX_TASKS,
            peak_tasks: s.peak_tasks,
            peak_stack_bytes: s.peak_stack_bytes,
            reaped_tasks: s.reaped_tasks,
            ..TaskResourceStats::default()
        };
        for tcb in &s.tcbs {
            match tcb.state {
                TaskState::Unused => continue,
                TaskState::Ready => stats.ready_tasks += 1,
                TaskState::Running => stats.running_tasks += 1,
                TaskState::Blocked { .. } => stats.blocked_tasks += 1,
                TaskState::Suspended => stats.suspended_tasks += 1,
                TaskState::Terminated => stats.terminated_tasks += 1,
            }
            if tcb.state != TaskState::Terminated {
                stats.active_tasks += 1;
            }
            if tcb.heap_allocated_stack {
                stats.dynamic_stack_bytes += tcb.stack_size;
            } else {
                stats.static_stack_bytes += tcb.stack_size;
            }
        }
        stats
    })
}

/// Block the current task inside an already-entered critical section.
///
/// # Safety
/// Must only be called from within `port::with_critical_section`.
pub unsafe fn block_current_task_locked(max_wait_ticks: Option<u32>) {
    let _ = block_current_on_locked(0, None, max_wait_ticks);
}

/// Internal wait registration. The caller must hold the same interrupt
/// critical section across testing the protected object, registering the
/// wait queue, and blocking the current task.
pub(crate) unsafe fn block_current_on_locked(
    queue: usize,
    owner: Option<TaskId>,
    max_wait_ticks: Option<u32>,
) -> Result<TaskId, KernelError> {
    let s = state_mut();
    let cur = s.blocking_task()?;
    if owner.is_some() && s.tcbs[cur.slot_index()].owned_mutexes == u16::MAX {
        return Err(KernelError::NoFreeSlots);
    }
    if max_wait_ticks == Some(0) {
        return Err(KernelError::Timeout);
    }
    // Reject cycles instead of permanently increasing their priorities.
    // A recursive RawMutex lock already reports WouldBlock.
    if let Some(owner) = owner {
        s.resolve_id(owner)?;
        let mut next = Some(owner);
        for _ in 0..MAX_TASKS {
            let Some(id) = next else { break };
            if id == cur {
                return Err(KernelError::WouldBlock);
            }
            let Ok(slot) = s.resolve_id(id) else { break };
            next = s.tcbs[slot].wait_owner;
        }
    }
    let wake_tick = max_wait_ticks.map(|dt| s.tick_count.wrapping_add(dt.min(i32::MAX as u32)));
    let slot = cur.slot_index();
    s.tcbs[slot].wait_queue = queue;
    s.tcbs[slot].wait_owner = owner;
    s.tcbs[slot].state = TaskState::Blocked { wake_tick };
    if owner.is_some() {
        s.mutex_waiters.push_back(cur.slot_index() as u8);
        recompute_inherited_priorities(s);
    }
    port::request_yield();
    Ok(cur)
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
        let donation_removed = s.clear_wait(slot);
        s.enqueue_ready(slot as u8);
        if donation_removed {
            recompute_inherited_priorities(s);
        }
        let higher = s.scheduler_suspended == 0
            && s.current_slot.is_some_and(|cur| {
                s.tcbs[slot].effective_priority > s.tcbs[cur as usize].effective_priority
            });
        s.maybe_request_yield();
        higher
    } else {
        false
    }
}

/// Only a task currently blocked on this queue may consume its wakeup.
/// A zero queue tag is accepted for the legacy WaitQueue extension API.
pub(crate) unsafe fn waiter_priority_locked(id: TaskId, queue: usize) -> Option<Priority> {
    let s = state_mut();
    let slot = s.resolve_id(id).ok()?;
    let tcb = &s.tcbs[slot];
    if !matches!(tcb.state, TaskState::Blocked { .. })
        || (tcb.wait_queue != 0 && tcb.wait_queue != queue)
    {
        None
    } else {
        Some(tcb.effective_priority)
    }
}

pub(crate) unsafe fn task_exists_locked(id: TaskId) -> bool {
    state_mut().resolve_id(id).is_ok()
}

/// Register ownership without storing the address of a movable mutex in a
/// TCB; only active waiter relations participate in priority inheritance.
pub(crate) unsafe fn mutex_acquired_locked(id: TaskId) -> Result<(), KernelError> {
    let s = state_mut();
    let slot = s.resolve_id(id)?;
    s.tcbs[slot].owned_mutexes = s.tcbs[slot]
        .owned_mutexes
        .checked_add(1)
        .ok_or(KernelError::NoFreeSlots)?;
    Ok(())
}

/// Transfer mutex ownership to the highest-priority (FIFO on ties) live
/// waiter. Only the chosen waiter is made ready; remaining waiters now
/// donate to the new owner. A handoff counts as ownership immediately,
/// even if the task is suspended before its lock call resumes.
pub(crate) unsafe fn mutex_released_locked(
    id: TaskId,
    queue: usize,
) -> Result<(Option<TaskId>, bool), KernelError> {
    let s = state_mut();
    let slot = s.resolve_id(id)?;
    let old_count = s.tcbs[slot]
        .owned_mutexes
        .checked_sub(1)
        .ok_or(KernelError::NotOwner)?;

    let mut next: Option<usize> = None;
    for i in 0..s.mutex_waiters.len as usize {
        let waiter = s.mutex_waiters.buf[(s.mutex_waiters.head as usize + i) % MAX_TASKS] as usize;
        let tcb = &s.tcbs[waiter];
        if tcb.wait_owner == Some(id)
            && tcb.wait_queue == queue
            && matches!(tcb.state, TaskState::Blocked { .. })
            && next.map_or(true, |best| {
                tcb.effective_priority > s.tcbs[best].effective_priority
            })
        {
            next = Some(waiter);
        }
    }

    let mut next_owner = None;
    if let Some(next) = next {
        let next_count = s.tcbs[next]
            .owned_mutexes
            .checked_add(1)
            .ok_or(KernelError::NoFreeSlots)?;
        let next_id = TaskId::new(next as u8, s.tcbs[next].generation);
        s.clear_wait(next);
        // Reuse wait_queue as the ready task's pending handoff token.
        // The blocking lock loop consumes it exactly once.
        s.tcbs[next].wait_queue = queue;
        s.tcbs[next].owned_mutexes = next_count;
        for tcb in &mut s.tcbs {
            if tcb.wait_queue == queue && tcb.wait_owner == Some(id) {
                tcb.wait_owner = Some(next_id);
            }
        }
        s.enqueue_ready(next as u8);
        next_owner = Some(next_id);
    }
    s.tcbs[slot].owned_mutexes = old_count;
    if s.tcbs[slot].wait_owner.is_none() && s.tcbs[slot].wait_queue == queue {
        s.tcbs[slot].wait_queue = 0;
    }
    if next_owner.is_some() {
        recompute_inherited_priorities(s);
    }
    Ok((
        next_owner,
        s.scheduler_suspended == 0 && s.should_preempt_current(),
    ))
}

pub(crate) unsafe fn consume_mutex_grant_locked(id: TaskId, queue: usize) -> bool {
    let s = state_mut();
    let Ok(slot) = s.resolve_id(id) else {
        return false;
    };
    let tcb = &mut s.tcbs[slot];
    if tcb.state == TaskState::Running && tcb.wait_owner.is_none() && tcb.wait_queue == queue {
        tcb.wait_queue = 0;
        true
    } else {
        false
    }
}

/// Dropping a RawMutex is possible because its low-level acquisition does
/// not return a borrowed guard. Remove ownership accounting rather than
/// leaving an unreachable lock attached to the task. Safe Rust cannot
/// destroy a mutex with callers currently borrowing it.
pub(crate) unsafe fn mutex_destroyed_locked(id: TaskId, queue: usize) -> bool {
    let s = state_mut();
    let Ok(slot) = s.resolve_id(id) else {
        return false;
    };
    s.tcbs[slot].owned_mutexes = s.tcbs[slot].owned_mutexes.saturating_sub(1);
    if s.tcbs[slot].wait_owner.is_none() && s.tcbs[slot].wait_queue == queue {
        s.tcbs[slot].wait_queue = 0;
    }
    if s.wake_mutex_waiters(id, Some(queue)) {
        recompute_inherited_priorities(s);
    }
    s.scheduler_suspended == 0 && s.should_preempt_current()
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
            let id = TaskId::new(cur, tcb.generation);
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
    #[cfg(any(test, feature = "std-mock"))]
    return port::host_mock::with_interrupt(on_tick_isr_inner);
    #[cfg(not(any(test, feature = "std-mock")))]
    return on_tick_isr_inner();
}

fn on_tick_isr_inner() -> bool {
    let mut tick_hook_and_now: Option<(TickHook, u32)> = None;
    let mut overflow_alert: Option<(StackOverflowHook, TaskId, &'static str)> = None;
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
                    let id = TaskId::new(cur, s.tcbs[cur_idx].generation);
                    overflow_alert = Some((hook, id, s.tcbs[cur_idx].name));
                }
            }
        }

        // Wake tasks whose delay or timed-wait deadline expired.
        let mut donation_removed = false;
        for slot in 1..MAX_TASKS {
            if let TaskState::Blocked {
                wake_tick: Some(wake),
            } = s.tcbs[slot].state
            {
                if tick_reached(now, wake) {
                    donation_removed |= s.clear_wait(slot);
                    s.enqueue_ready(slot as u8);
                }
            }
        }
        if donation_removed {
            recompute_inherited_priorities(s);
        }
    });

    if let Some((hook, id, name)) = overflow_alert {
        hook(id, name);
    }

    // Invoke optional OS-layer tick hook (e.g. `gienah-os` Software Timer service).
    let requested = tick_hook_and_now.is_some_and(|(hook, now)| hook(now));
    // A callback can make a higher priority task ready without requesting
    // a switch itself. Re-evaluate after callbacks, respecting nested locks.
    let need_switch = port::with_critical_section(|| unsafe {
        let s = state_mut();
        let Some(cur) = s.current_slot else {
            return false;
        };
        let task = &s.tcbs[cur as usize];
        let rotate = task.time_slice_remaining == 0
            && !s.ready_queues[task.effective_priority as usize].is_empty();
        let due = requested || rotate || s.should_preempt_current();
        if s.scheduler_suspended != 0 {
            s.pending_yield_on_resume |= due;
            return false;
        }
        due
    });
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
///
/// # Safety
/// The active port must have saved the outgoing context on its task stack.
/// Pass the actual saved frame pointer and restore only the returned frame
/// before resuming task execution.
#[no_mangle]
pub unsafe extern "C" fn switch_context(current_sp: *mut u8) -> *mut u8 {
    port::with_critical_section(|| {
        let overflow = {
            let s = state_mut();
            if !s.running {
                return current_sp;
            }
            if s.scheduler_suspended > 0 {
                s.pending_yield_on_resume = true;
                return current_sp;
            }
            s.current_slot.and_then(|cur| {
                let cur_idx = cur as usize;
                s.tcbs[cur_idx].sp = current_sp;
                if !s.tcbs[cur_idx].is_sp_within_bounds(current_sp)
                    || !s.tcbs[cur_idx].is_canary_intact()
                {
                    s.stack_overflow_hook.map(|hook| {
                        (
                            hook,
                            TaskId::new(cur, s.tcbs[cur_idx].generation),
                            s.tcbs[cur_idx].name,
                        )
                    })
                } else {
                    None
                }
            })
        };
        // A user hook may query kernel state. Do not hold a mutable
        // SchedulerState reference across that callback.
        if let Some((hook, id, name)) = overflow {
            hook(id, name);
        }

        let s = state_mut();
        if let Some(cur) = s.current_slot {
            let cur_idx = cur as usize;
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
        if prev_slot != Some(next_slot) || s.tcbs[next_slot as usize].time_slice_remaining == 0 {
            s.tcbs[next_slot as usize].time_slice_remaining = TIME_SLICE_TICKS;
        }
        if prev_slot != Some(next_slot) {
            s.context_switches = s.context_switches.wrapping_add(1);
        }

        s.tcbs[next_slot as usize].sp
    })
}

/// Synchronize kernel millisecond tick counter from an external hardware/SDK timer (`sdk-hosted`).
/// Does nothing once the native RTOS scheduler has started.
pub fn set_external_tick_count(ms: u32) {
    let hook = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if s.running {
            return None;
        }
        s.tick_count = ms;
        s.tick_hook
    });
    if let Some(h) = hook {
        let _ = h(ms);
    }
}

/// Advance time in a cooperative SDK or host execution mode. The external
/// runtime owns the clock, so this API refuses to advance an active RTOS
/// scheduler. The OS timer hook observes only the final time.
#[cfg(any(feature = "sdk-hosted", feature = "std-mock", test))]
pub fn advance_external_ticks(delta: u32) -> Result<u32, KernelError> {
    let (now, hook) = port::with_critical_section(|| unsafe {
        let s = state_mut();
        if s.running {
            return Err(KernelError::WouldBlock);
        }
        s.tick_count = s.tick_count.wrapping_add(delta);
        Ok((s.tick_count, s.tick_hook))
    })?;
    if let Some(hook) = hook {
        let _ = hook(now);
    }
    Ok(now)
}

/// Start the RTOS scheduler (`vTaskStartScheduler`) on hardware with CPU clock `cpu_hz`.
/// Never returns once started.
pub fn start_scheduler(cpu_hz: u32) -> ! {
    if cfg!(all(
        feature = "sdk-hosted",
        not(any(test, feature = "std-mock"))
    )) {
        panic!("sdk-hosted mode is driven by its external runtime");
    }
    assert!(!port::in_interrupt(), "cannot start scheduler in an ISR");
    SYSTEM_HEAP.init();
    let first_sp = port::with_critical_section(|| unsafe {
        let s = state_mut();
        assert!(!s.running, "scheduler is already running");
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
        TaskId::new(first_slot, s.tcbs[first_slot as usize].generation)
    })
}

#[cfg(any(test, feature = "std-mock"))]
pub fn test_step_switch() {
    unsafe {
        let sp = current_task_sp();
        let _ = switch_context(sp);
    }
}

#[cfg(test)]
pub(crate) fn test_complete_current_task() -> Result<(), KernelError> {
    finish_current_task(true)
}

#[cfg(any(test, feature = "std-mock"))]
pub fn test_reset_kernel() {
    port::host_mock::set_yield_hook(None);
    let _ = port::host_mock::take_yield_pending();
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        for tcb in &s.tcbs[1..] {
            if tcb.heap_allocated_stack {
                if let Some(nn) = NonNull::new(tcb.stack_bottom) {
                    SYSTEM_HEAP.deallocate(nn);
                }
            }
        }
        // Retain generations so stale handles and abandoned mutex owners
        // cannot accidentally become valid again after a host reset.
        let generations: [u64; MAX_TASKS] = core::array::from_fn(|slot| s.tcbs[slot].generation);
        *s = SchedulerState::new();
        for (slot, generation) in generations.into_iter().enumerate() {
            s.tcbs[slot].generation = generation;
        }
    });
}
