//! Deterministic Host Simulation Port (`std` / `cargo test`).
//!
//! Allows the complete scheduler, priority bitmap, round-robin time-slicing,
//! blocking queues, semaphores, priority-inheritance mutexes, software timers,
//! and heap coalescing logic to be thoroughly tested on macOS/Linux without hardware.

#[cfg(any(
    test,
    feature = "std-mock",
    target_family = "unix",
    target_family = "windows"
))]
extern crate std;

#[cfg(any(
    test,
    feature = "std-mock",
    not(any(target_family = "unix", target_family = "windows"))
))]
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy)]
pub struct CriticalToken(#[allow(dead_code)] usize);

// Host native builds must serialize different threads as well as permit
// nested critical sections on the same thread.
#[cfg(any(
    test,
    feature = "std-mock",
    target_family = "unix",
    target_family = "windows"
))]
std::thread_local! {
    static CRITICAL_DEPTH: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    static INTERRUPT_DEPTH: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[cfg(any(
    test,
    feature = "std-mock",
    target_family = "unix",
    target_family = "windows"
))]
static CRITICAL_LOCK: AtomicBool = AtomicBool::new(false);

// The architecture fallback for freestanding targets is a single-threaded
// simulation only; real CPU targets must provide an interrupt port.
#[cfg(not(any(
    test,
    feature = "std-mock",
    target_family = "unix",
    target_family = "windows"
)))]
static CRITICAL_DEPTH: AtomicUsize = AtomicUsize::new(0);
static YIELD_PENDING: AtomicBool = AtomicBool::new(false);

/// Optional test hook invoked whenever `yield_cpu()` runs on the host port,
/// enabling single-thread tests to simulate concurrent tasks, ISRs, or tick progression.
#[cfg(any(test, feature = "std-mock"))]
type YieldHookFn = alloc::boxed::Box<dyn FnMut() + Send>;

#[cfg(any(test, feature = "std-mock"))]
static YIELD_HOOK: std::sync::Mutex<Option<YieldHookFn>> = std::sync::Mutex::new(None);
#[cfg(any(test, feature = "std-mock"))]
static YIELD_HOOK_VERSION: AtomicUsize = AtomicUsize::new(0);

#[cfg(any(test, feature = "std-mock"))]
pub fn set_yield_hook(hook: Option<YieldHookFn>) {
    let mut slot = YIELD_HOOK.lock().unwrap();
    *slot = hook;
    YIELD_HOOK_VERSION.fetch_add(1, Ordering::Relaxed);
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
    #[cfg(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    ))]
    {
        CRITICAL_DEPTH.with(|depth| {
            let prev = depth.get();
            if prev == 0 {
                while CRITICAL_LOCK
                    .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                    .is_err()
                {
                    std::thread::yield_now();
                }
            }
            depth.set(prev + 1);
            CriticalToken(prev)
        })
    }
    #[cfg(not(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    )))]
    {
        CriticalToken(CRITICAL_DEPTH.fetch_add(1, Ordering::SeqCst))
    }
}

#[inline]
pub fn exit_critical(token: CriticalToken) {
    #[cfg(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    ))]
    {
        CRITICAL_DEPTH.with(|depth| {
            let prev = depth.get();
            debug_assert_eq!(prev, token.0 + 1, "unbalanced exit_critical");
            depth.set(token.0);
            if token.0 == 0 {
                CRITICAL_LOCK.store(false, Ordering::Release);
            }
        });
    }
    #[cfg(not(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    )))]
    {
        let prev = CRITICAL_DEPTH.fetch_sub(1, Ordering::SeqCst);
        debug_assert_eq!(prev, token.0 + 1, "unbalanced exit_critical");
    }
}

#[inline]
pub fn critical_nesting_depth() -> usize {
    #[cfg(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    ))]
    {
        CRITICAL_DEPTH.with(|depth| depth.get())
    }
    #[cfg(not(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    )))]
    {
        CRITICAL_DEPTH.load(Ordering::SeqCst)
    }
}

#[inline]
pub fn in_interrupt() -> bool {
    #[cfg(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    ))]
    {
        INTERRUPT_DEPTH.with(|depth| depth.get() != 0)
    }
    #[cfg(not(any(
        test,
        feature = "std-mock",
        target_family = "unix",
        target_family = "windows"
    )))]
    {
        false
    }
}

#[inline]
pub fn interrupts_enabled() -> bool {
    !in_interrupt() && critical_nesting_depth() == 0
}

/// Simulate the interrupt context without creating another host thread.
#[cfg(any(test, feature = "std-mock"))]
pub fn with_interrupt<R>(f: impl FnOnce() -> R) -> R {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            INTERRUPT_DEPTH.with(|depth| depth.set(depth.get() - 1));
        }
    }
    INTERRUPT_DEPTH.with(|depth| depth.set(depth.get() + 1));
    let _guard = Guard;
    f()
}

#[inline]
pub fn take_yield_pending() -> bool {
    YIELD_PENDING.swap(false, Ordering::SeqCst)
}

#[inline]
pub fn is_yield_pending() -> bool {
    YIELD_PENDING.load(Ordering::SeqCst)
}

/// # Safety
/// The range must be one exclusive, writable task stack with space for
/// the architecture's saved frame, alignment padding and guard band.
/// The entry argument must remain valid until consumed by the task.
pub unsafe fn init_task_stack(
    _stack_bottom: *mut u8,
    stack_top: *mut u8,
    entry: extern "C" fn(*mut ()),
    arg: *mut (),
) -> *mut u8 {
    let aligned_top = (stack_top as usize) & !0xF;
    let frame_ptr =
        (aligned_top - core::mem::size_of::<MockContextFrame>()) as *mut MockContextFrame;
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
    if !interrupts_enabled() {
        return;
    }
    #[cfg(any(test, feature = "std-mock"))]
    {
        // Take hook temporarily so hook itself can call kernel APIs without deadlocking YIELD_HOOK.
        let (mut maybe_hook, version) = {
            let mut slot = YIELD_HOOK.lock().unwrap();
            (slot.take(), YIELD_HOOK_VERSION.load(Ordering::Relaxed))
        };
        if let Some(ref mut hook) = maybe_hook {
            hook();
        }
        // Restore hook unless test installed a replacement inside the callback.
        let mut slot = YIELD_HOOK.lock().unwrap();
        if slot.is_none() && YIELD_HOOK_VERSION.load(Ordering::Relaxed) == version {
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

/// # Safety
/// Only the scheduler may transfer control here, once, after installing
/// the first valid saved task context and the board's interrupt handlers.
pub unsafe fn start_first_task(_first_sp: *mut u8, _cpu_hz: u32, _tick_hz: u32) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
