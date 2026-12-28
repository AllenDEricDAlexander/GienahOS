//! ARM Cortex-M3 Hardware Port for **STM32F103** (`thumbv7m-none-eabi`).
//!
//! ## Architectural Mechanics on ARM Cortex-M3
//! - Tasks execute in **Thread Mode** using `PSP` (Process Stack Pointer); ISRs execute in
//!   **Handler Mode** using `MSP` (Main Stack Pointer).
//! - **Initial Stack Frame** (16 words = 64 bytes, 8-byte AAPCS aligned):
//!   - Software-saved by `PendSV`: `R4 .. R11` (8 words at `[sp + 0 .. sp + 32)`)
//!   - Hardware exception frame popped on `EXC_RETURN = 0xFFFF_FFFD`:
//!     `R0, R1, R2, R3, R12, LR, PC, xPSR` (8 words at `[sp + 32 .. sp + 64)`, `xPSR = 0x0100_0000`).
//! - **System Tick**: Core `SysTick` timer (`0xE000_E010`) invokes `SysTick()` at `TICK_RATE_HZ`.
//! - **Deferred Context Switch**: `PendSV` (`SCB.ICSR.PENDSVSET`, lowest priority `0xFF`).

use core::ptr;

const SCB_ICSR: *mut u32 = 0xE000_ED04 as *mut u32;
const SCB_VTOR: *const u32 = 0xE000_ED08 as *const u32;
const SCB_SHPR2: *mut u32 = 0xE000_ED1C as *mut u32;
const SCB_SHPR3: *mut u32 = 0xE000_ED20 as *mut u32;
const NVIC_IPR: *mut u8 = 0xE000_E400 as *mut u8;
const ICSR_PENDSVSET: u32 = 1 << 28;

/// Highest (numerically lowest) NVIC priority allowed to invoke kernel `*_from_isr` APIs.
/// Kernel critical sections raise `BASEPRI` to `0x40`, masking priorities `0x40..=0xFF`
/// while leaving zero-latency non-kernel ISRs (`0x00..=0x30`) unmasked.
pub const MAX_SYSCALL_PRIORITY: u8 = 0x40;

/// Default NVIC priority assigned to external IRQs left at hardware reset default `0x00`.
pub const DEFAULT_IRQ_PRIORITY: u8 = 0x80;

const SYST_CSR: *mut u32 = 0xE000_E010 as *mut u32;
const SYST_RVR: *mut u32 = 0xE000_E014 as *mut u32;
const SYST_CVR: *mut u32 = 0xE000_E018 as *mut u32;
const SYST_CSR_ENABLE: u32 = 1 << 0;
const SYST_CSR_TICKINT: u32 = 1 << 1;
const SYST_CSR_CLKSOURCE: u32 = 1 << 2;

const INITIAL_XPSR: u32 = 0x0100_0000; // Thumb state bit (bit 24) MUST be 1 on Cortex-M3

#[repr(C)]
pub struct CortexMContextFrame {
    // Software-saved registers (popped manually by PendSV / SVCall)
    pub r4: u32,
    pub r5: u32,
    pub r6: u32,
    pub r7: u32,
    pub r8: u32,
    pub r9: u32,
    pub r10: u32,
    pub r11: u32,
    // Hardware-stacked exception frame (popped automatically by CPU on BX 0xFFFF_FFFD)
    pub r0: u32,
    pub r1: u32,
    pub r2: u32,
    pub r3: u32,
    pub r12: u32,
    pub lr: u32,
    pub pc: u32,
    pub xpsr: u32,
}

/// Nestable interrupt-mask token holding the caller's previous `BASEPRI` value.
#[derive(Clone, Copy)]
pub struct CriticalToken(#[allow(dead_code)] u32);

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
        (aligned_top - core::mem::size_of::<CortexMContextFrame>()) as *mut CortexMContextFrame;
    ptr::write(
        frame_ptr,
        CortexMContextFrame {
            r4: 0,
            r5: 0,
            r6: 0,
            r7: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r0: arg as usize as u32,
            r1: 0,
            r2: 0,
            r3: 0,
            r12: 0,
            lr: 0,
            pc: entry as usize as u32,
            xpsr: INITIAL_XPSR,
        },
    );
    frame_ptr as *mut u8
}

#[cfg(target_arch = "arm")]
#[inline]
pub fn enter_critical() -> CriticalToken {
    let prev: u32;
    let mask = u32::from(MAX_SYSCALL_PRIORITY);
    unsafe {
        core::arch::asm!(
            "mrs {prev}, BASEPRI",
            "msr BASEPRI_MAX, {mask}",
            "dsb",
            "isb",
            prev = out(reg) prev,
            mask = in(reg) mask,
            options(nostack, preserves_flags),
        );
    }
    CriticalToken(prev)
}

#[cfg(not(target_arch = "arm"))]
#[inline]
pub fn enter_critical() -> CriticalToken {
    CriticalToken(0)
}

#[cfg(target_arch = "arm")]
#[inline]
pub fn exit_critical(token: CriticalToken) {
    unsafe {
        core::arch::asm!(
            "msr BASEPRI, {prev}",
            prev = in(reg) token.0,
            options(nostack, preserves_flags),
        );
    }
}

#[cfg(not(target_arch = "arm"))]
#[inline]
pub fn exit_critical(_token: CriticalToken) {}

#[inline]
pub fn in_interrupt() -> bool {
    #[cfg(target_arch = "arm")]
    unsafe {
        let ipsr: u32;
        core::arch::asm!("mrs {}, IPSR", out(reg) ipsr, options(nomem, nostack, preserves_flags));
        ipsr != 0
    }
    #[cfg(not(target_arch = "arm"))]
    {
        false
    }
}

#[inline]
pub fn interrupts_enabled() -> bool {
    #[cfg(target_arch = "arm")]
    unsafe {
        let primask: u32;
        let basepri: u32;
        core::arch::asm!(
            "mrs {primask}, PRIMASK",
            "mrs {basepri}, BASEPRI",
            primask = out(reg) primask,
            basepri = out(reg) basepri,
            options(nostack, preserves_flags),
        );
        (primask & 1 == 0) && (basepri == 0)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        true
    }
}

#[cfg(target_arch = "arm")]
#[cold]
#[inline(never)]
fn invalid_isr_priority() -> ! {
    panic!("ISR prio");
}

/// Assert that an external Cortex-M ISR invoking a kernel `*_from_isr` API runs at
/// NVIC priority numerically `>= MAX_SYSCALL_PRIORITY` (`0x40`).
#[inline]
pub fn assert_valid_isr_priority() {
    #[cfg(target_arch = "arm")]
    unsafe {
        let ipsr: usize;
        core::arch::asm!(
            "mrs {}, IPSR",
            out(reg) ipsr,
            options(nomem, nostack, preserves_flags),
        );
        if ipsr >= 16 {
            let irq = ipsr - 16;
            if irq < 240
                && ptr::read_volatile((NVIC_IPR as *const u8).add(irq)) < MAX_SYSCALL_PRIORITY
            {
                invalid_isr_priority();
            }
        }
    }
}

/// Pend `PendSV` for deferred context switching.
#[inline]
pub fn request_yield() {
    #[cfg(target_arch = "arm")]
    unsafe {
        ptr::write_volatile(SCB_ICSR, ICSR_PENDSVSET);
        core::arch::asm!("dsb", "isb", options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub fn yield_cpu() {
    request_yield();
}

#[inline]
pub fn wait_for_interrupt() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("wfi", options(nomem, nostack, preserves_flags));
    }
}

/// Cortex-M `SysTick` exception handler (`cortex-m-rt` vector table symbol).
#[cfg(target_arch = "arm")]
#[no_mangle]
pub unsafe extern "C" fn SysTick() {
    let psp: usize;
    core::arch::asm!(
        "mrs {0}, psp",
        out(reg) psp,
        options(nomem, nostack, preserves_flags),
    );
    let _ = crate::scheduler::on_tick_isr_with_sp(psp as *const u8);
}

/// Configure `PendSV`/`SysTick` priorities, arm `SysTick`, load `first_sp` into `PSP`,
/// and launch the first task via `SVC 0`.
/// # Safety
/// Only the scheduler may transfer control here, once, after installing
/// the first valid saved task context and the board's interrupt handlers.
pub unsafe fn start_first_task(first_sp: *mut u8, cpu_hz: u32, tick_hz: u32) -> ! {
    #[cfg(target_arch = "arm")]
    {
        let _ = enter_critical();

        // Set PendSV (bits 23:16) and SysTick (bits 31:24) to lowest priority (0xFF),
        // and SVCall (SHPR2 bits 31:24) to highest priority (0x00).
        let shpr3 = ptr::read_volatile(SCB_SHPR3);
        ptr::write_volatile(SCB_SHPR3, shpr3 | 0xFFFF_0000);
        let shpr2 = ptr::read_volatile(SCB_SHPR2);
        ptr::write_volatile(SCB_SHPR2, shpr2 & 0x00FF_FFFF);

        // Sanitize external NVIC IRQ priorities left at reset default 0x00 to DEFAULT_IRQ_PRIORITY
        // (0x80 >= MAX_SYSCALL_PRIORITY), preserving explicitly configured priorities (e.g. 0x10).
        for i in 0..68 {
            if ptr::read_volatile(NVIC_IPR.add(i)) == 0 {
                ptr::write_volatile(NVIC_IPR.add(i), DEFAULT_IRQ_PRIORITY);
            }
        }

        // Configure SysTick timer
        let reload = (cpu_hz / tick_hz.max(1)).saturating_sub(1).min(0x00FF_FFFF);
        ptr::write_volatile(SYST_CSR, 0);
        ptr::write_volatile(SYST_RVR, reload);
        ptr::write_volatile(SYST_CVR, 0);
        ptr::write_volatile(
            SYST_CSR,
            SYST_CSR_CLKSOURCE | SYST_CSR_TICKINT | SYST_CSR_ENABLE,
        );

        // Reclaim full MSP interrupt stack top from the active vector table's initial SP word
        // (matching FreeRTOS `prvPortStartFirstTask` via `SCB->VTOR`), seed PSP, and fire `svc 0`.
        let vtor_base = ptr::read_volatile(SCB_VTOR) as *const u32;
        let initial_msp = ptr::read_volatile(vtor_base);

        core::arch::asm!(
            "msr msp, {1}",
            "msr psp, {0}",
            "cpsie i",
            "cpsie f",
            "dsb",
            "isb",
            "svc 0",
            "2: b 2b",
            in(reg) first_sp,
            in(reg) initial_msp,
            options(noreturn),
        );
    }

    #[cfg(not(target_arch = "arm"))]
    {
        let _ = (first_sp, cpu_hz, tick_hz);
        loop {
            core::hint::spin_loop();
        }
    }
}

const _: () = assert!(MAX_SYSCALL_PRIORITY == 0x40);

#[cfg(target_arch = "arm")]
core::arch::global_asm!(
    r#"
    .section .text.SVCall, "ax", %progbits
    .global SVCall
    .type SVCall, %function
    .thumb_func
SVCall:
    mrs   r0, psp
    ldmia r0!, {{r4-r11}}
    msr   psp, r0
    isb
    movs  r0, #0
    msr   basepri, r0
    ldr   lr, =0xFFFFFFFD
    bx    lr

    .section .text.PendSV, "ax", %progbits
    .global PendSV
    .type PendSV, %function
    .thumb_func
PendSV:
    mrs   r0, psp
    isb
    stmdb r0!, {{r4-r11}}
    movs  r1, #0x40
    msr   basepri, r1
    dsb
    isb
    bl    switch_context
    movs  r1, #0
    msr   basepri, r1
    ldmia r0!, {{r4-r11}}
    msr   psp, r0
    isb
    ldr   lr, =0xFFFFFFFD
    bx    lr
    "#
);
