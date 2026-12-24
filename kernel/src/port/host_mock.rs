//! Deterministic Host Simulation Port (`std` / `cargo test`).
//!
//! Allows the complete scheduler, priority bitmap, round-robin time-slicing,
//! blocking queues, semaphores, priority-inheritance mutexes, software timers,
//! and heap coalescing logic to be thoroughly tested on macOS/Linux without hardware.

#[cfg(feature = "std-mock")]
extern crate std;

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone, Copy)]
pub struct CriticalToken(#[allow(dead_code)] usize);

static CRITICAL_DEPTH: AtomicUsize = AtomicUsize::new(0);
static YIELD_PENDING: AtomicBool = AtomicBool::new(false);

/// Optional test hook invoked whenever `yield_cpu()` runs on the host port,
/// enabling single-thread tests to simulate concurrent tasks, ISRs, or tick progression.
#[cfg(any(test, feature = "std-mock"))]
type YieldHookFn = alloc::boxed::Box<dyn FnMut() + Send>;

#[cfg(any(test, feature = "std-mock"))]
static YIELD_HOOK: std::sync::Mutex<Option<YieldHookFn>> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "std-mock"))]
pub fn set_yield_hook(hook: Option<YieldHookFn>) {
    *YIELD_HOOK.lock().unwrap() = hook;
}

#[repr(C)]
pub struct MockContextFrame {
    pub entry: usize,
    pub arg: usize,
    pub magic: u32,
    pub _pad: u32,
}

#[inline]
pub fn enter_critical() -> CriticalToken {
    let prev = CRITICAL_DEPTH.fetch_add(1, Ordering::SeqCst);
    CriticalToken(prev)
}

#[inline]
pub fn exit_critical(_token: CriticalToken) {
    let prev = CRITICAL_DEPTH.fetch_sub(1, Ordering::SeqCst);
    debug_assert!(prev > 0, "unbalanced exit_critical");
}

#[inline]
pub fn critical_nesting_depth() -> usize {
    CRITICAL_DEPTH.load(Ordering::SeqCst)
}

#[inline]
pub fn take_yield_pending() -> bool {
    YIELD_PENDING.swap(false, Ordering::SeqCst)
}

#[inline]
pub fn is_yield_pending() -> bool {
    YIELD_PENDING.load(Ordering::SeqCst)
}

pub unsafe fn init_task_stack(
    _stack_bottom: *mut u8,
    stack_top: *mut u8,
    entry: extern "C" fn(*mut ()),
    arg: *mut (),
) -> *mut u8 {
    let aligned_top = (stack_top as usize) & !0xF;
    let frame_ptr = (aligned_top - core::mem::size_of::<MockContextFrame>()) as *mut MockContextFrame;
    (*frame_ptr).entry = entry as usize;
    (*frame_ptr).arg = arg as usize;
    (*frame_ptr).magic = 0x61E4_A405;
    (*frame_ptr)._pad = 0;
    frame_ptr as *mut u8
}

#[inline]
pub fn request_yield() {
    YIELD_PENDING.store(true, Ordering::SeqCst);
}

#[inline]
pub fn yield_cpu() {
    YIELD_PENDING.store(true, Ordering::SeqCst);
    #[cfg(any(test, feature = "std-mock"))]
    {
        // Take hook temporarily so hook itself can call kernel APIs without deadlocking YIELD_HOOK.
        let mut maybe_hook = YIELD_HOOK.lock().unwrap().take();
        if let Some(ref mut hook) = maybe_hook {
            hook();
        }
        // Restore hook unless test installed a replacement inside the callback.
        let mut slot = YIELD_HOOK.lock().unwrap();
        if slot.is_none() {
            *slot = maybe_hook;
        }
    }
    if YIELD_PENDING.swap(false, Ordering::SeqCst) {
        unsafe {
            let cur_sp = crate::scheduler::current_task_sp();
            if !cur_sp.is_null() {
                let _ = crate::scheduler::switch_context(cur_sp);
            }
        }
    }
}

#[inline]
pub fn wait_for_interrupt() {
    core::hint::spin_loop();
}

pub unsafe fn start_first_task(_first_sp: *mut u8, _cpu_hz: u32, _tick_hz: u32) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
