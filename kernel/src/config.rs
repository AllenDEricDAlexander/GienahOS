//! Compile-time configuration constants for GienahOS (analogous to `FreeRTOSConfig.h`).

/// Number of scheduling priority levels (`0 .. MAX_PRIORITIES - 1`).
/// Priority `0` is reserved for the Idle task; `MAX_PRIORITIES - 1` is highest.
pub const MAX_PRIORITIES: usize = 16;

/// Maximum number of concurrent tasks (including the system Idle task at slot 0).
pub const MAX_TASKS: usize = 16;

/// Maximum number of active software timers managed by the timer service.
pub const MAX_TIMERS: usize = 8;

/// Default RTOS tick frequency in Hz (1000 Hz = 1 ms per tick).
pub const TICK_RATE_HZ: u32 = 1_000;

/// Round-robin time-slice quantum in ticks for equal-priority ready tasks.
pub const TIME_SLICE_TICKS: u32 = 5;

/// Stack watermark fill pattern (`0xA5`, matching FreeRTOS `tskSTACK_FILL_BYTE`).
pub const STACK_FILL_BYTE: u8 = 0xA5;

/// Stack canary word placed at the bottom of every task stack to detect overflow.
pub const STACK_CANARY_WORD: u32 = 0xA5A5_A5A5;

/// Idle task stack size in bytes.
pub const IDLE_TASK_STACK_SIZE: usize = 1024;

/// Default kernel heap size in bytes per target architecture.
#[cfg(all(feature = "xtensa-lx106", feature = "sdk-hosted", not(test)))]
pub const KERNEL_HEAP_SIZE: usize = 1024;

#[cfg(all(feature = "xtensa-lx106", not(feature = "sdk-hosted"), not(test)))]
pub const KERNEL_HEAP_SIZE: usize = 24 * 1024;

#[cfg(all(
    feature = "cortex-m3",
    not(feature = "xtensa-lx106"),
    not(test)
))]
pub const KERNEL_HEAP_SIZE: usize = 6 * 1024;

#[cfg(any(
    test,
    all(not(feature = "xtensa-lx106"), not(feature = "cortex-m3"))
))]
pub const KERNEL_HEAP_SIZE: usize = 32 * 1024;
