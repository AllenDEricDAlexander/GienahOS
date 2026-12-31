//! Hardware Portable Layer (`portable` in FreeRTOS).
//!
//! Abstracts CPU-specific critical sections, initial stack frame construction,
//! software context-switch triggering, and scheduler startup across:
//! - **Xtensa LX106** (`ESP8266`, `CALL0` ABI, `INT6` CCOMPARE0 tick + `INT7` software yield)
//! - **ARM Cortex-M3** (`STM32F103`, `SysTick` + `PendSV` exception switching)
//! - **RISC-V RV64GC** (`CV1812H` C906 / QEMU `virt`, M-mode CLINT `MTIP`/`MSIP` + `ecall` switching)
//! - **Host Mock** (`macOS`/`Linux` `cargo test` deterministic simulation harness)

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "xtensa"))]
pub mod xtensa_lx106;

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "arm"))]
pub mod cortex_m3;

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "riscv64"))]
pub mod riscv64;

#[cfg(any(
    test,
    feature = "std-mock",
    all(
        not(target_arch = "xtensa"),
        not(target_arch = "arm"),
        not(target_arch = "riscv64")
    )
))]
pub mod host_mock;

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "xtensa"))]
pub use xtensa_lx106 as active;

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "arm"))]
pub use cortex_m3 as active;

#[cfg(all(not(test), not(feature = "std-mock"), target_arch = "riscv64"))]
pub use riscv64 as active;

#[cfg(any(
    test,
    feature = "std-mock",
    all(
        not(target_arch = "xtensa"),
        not(target_arch = "arm"),
        not(target_arch = "riscv64")
    )
))]
pub use host_mock as active;

/// Execute closure `f` inside a nestable interrupt-masked critical section
/// (`taskENTER_CRITICAL()` .. `taskEXIT_CRITICAL()`).
#[inline]
pub fn with_critical_section<R>(f: impl FnOnce() -> R) -> R {
    let token = active::enter_critical();
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    struct Guard(active::CriticalToken);
    impl Drop for Guard {
        #[inline]
        fn drop(&mut self) {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
            active::exit_critical(self.0);
        }
    }
    let _guard = Guard(token);
    f()
}

/// True while executing a hardware interrupt or exception handler.
#[inline]
pub fn in_interrupt() -> bool {
    active::in_interrupt()
}

/// Whether normal interrupt delivery is currently enabled. Blocking a task
/// with interrupts masked cannot safely hand control to the scheduler.
#[inline]
pub fn interrupts_enabled() -> bool {
    active::interrupts_enabled()
}

/// Verify that an active hardware interrupt is permitted to invoke kernel `*_from_isr` APIs.
/// On Cortex-M3, external IRQs must have NVIC priority `>= MAX_SYSCALL_PRIORITY` (`0x40`).
#[inline]
pub fn assert_valid_isr_priority() {
    #[cfg(all(not(test), not(feature = "std-mock"), target_arch = "arm"))]
    cortex_m3::assert_valid_isr_priority();
}

/// Prepare a newly created task stack so that restoring its context begins execution
/// at `entry(arg)` with interrupts enabled.
///
/// Returns the initial saved stack pointer (`sp`) to store in the task's TCB.
/// # Safety
/// The range must be one exclusive, writable task stack with space for
/// the architecture's saved frame, alignment padding and guard band.
/// The entry argument must remain valid until consumed by the task.
#[inline]
pub unsafe fn init_task_stack(
    stack_bottom: *mut u8,
    stack_top: *mut u8,
    entry: extern "C" fn(*mut ()),
    arg: *mut (),
) -> *mut u8 {
    active::init_task_stack(stack_bottom, stack_top, entry, arg)
}

/// Pend an asynchronous context switch (`portYIELD` / `PendSV` / Xtensa `INT7`).
/// Safe to call both inside and outside critical sections and ISRs.
#[inline]
pub fn request_yield() {
    active::request_yield();
}

/// Immediately yield execution from task context.
#[inline]
pub fn yield_cpu() {
    active::yield_cpu();
}

/// Low-power idle instruction executed by the Idle task (`waiti 0` on Xtensa, `wfi` on ARM).
#[inline]
pub fn wait_for_interrupt() {
    active::wait_for_interrupt();
}

/// Transfer CPU control to the first scheduled task (`first_sp`) and start the hardware tick timer.
/// # Safety
/// Only the scheduler may transfer control here, once, after installing
/// the first valid saved task context and the board's interrupt handlers.
#[inline]
pub unsafe fn start_first_task(first_sp: *mut u8, cpu_hz: u32, tick_hz: u32) -> ! {
    active::start_first_task(first_sp, cpu_hz, tick_hz)
}
