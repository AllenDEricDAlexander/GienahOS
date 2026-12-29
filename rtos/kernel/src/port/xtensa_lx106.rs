//! Tensilica Xtensa LX106 Hardware Port for **ESP8266EX** (`CALL0` ABI, XEA2).
//!
//! ## Architectural Mechanics on ESP8266 (LX106)
//! - **ABI**: `CALL0` (`XCHAL_HAVE_WINDOWED = 0`), 16 physical registers `a0..a15`, 16-byte stack alignment.
//! - **Exception Model**: XEA2 (`VECBASE` relocatable vectors in IRAM `0x40100000`).
//!   Level-1 exceptions/interrupts save `PC` -> `EPC_1` (`SR 177`), set `PS.EXCM = 1` (bit 4 of `PS`, `SR 230`),
//!   and vector to `VECBASE + 0x50` (`_UserExceptionVector`) or `VECBASE + 0x30` (`_KernelExceptionVector`).
//!   `RFE` atomically clears `PS.EXCM = 0` and jumps to `EPC_1`.
//! - **Dedicated Link-Time ISR Stack**: `__gienah_isr_stack_bottom .. __gienah_isr_stack_top` (2 KiB in DRAM)
//!   is resolved at link time (valid from cycle 0 of reset, with range check preventing nested fault clobbering).
//! - **System Tick**: Internal cycle counter `CCOUNT` (`SR 234`) matched against `CCOMPARE_0` (`SR 240`),
//!   generating Level-1 Timer Interrupt **`INT 6`** (`XCHAL_TIMER0_INTERRUPT = 6`).
//! - **Deferred Context Switch**: Hardware Software-Triggered Interrupt **`INT 7`**
//!   (`XCHAL_INT7_TYPE = XTHAL_INTTYPE_SOFTWARE`), pended via `INTSET` (`SR 226`) and cleared via `INTCLEAR` (`SR 227`).

use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

#[cfg(all(target_arch = "xtensa", not(feature = "sdk-hosted")))]
use crate::config::STACK_CANARY_WORD;

/// Processor Status (`PS`, SR 230) bit definitions (`xtensa/corebits.h`).
pub const PS_EXCM: u32 = 0x0000_0010;
pub const PS_UM: u32 = 0x0000_0020;

/// Xtensa LX106 Level-1 interrupt bitmasks (`xtensa/config/core-isa.h`).
pub const INT_TIMER0_BIT: u32 = 1 << 6;
pub const INT_SOFTWARE_BIT: u32 = 1 << 7;

/// Xtensa `EXCCAUSE` (`SR 232`) values.
pub const EXCCAUSE_SYSCALL: u32 = 1;
pub const EXCCAUSE_LEVEL1_INTERRUPT: u32 = 4;

/// Dedicated Interrupt/Exception Stack size in bytes (16-byte aligned in DRAM `.bss`).
pub const ISR_STACK_BYTES: usize = 2048;

/// Saved `CALL0` task context frame (20 words = 80 bytes, 16-byte aligned) on each task's stack.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct XtensaContextFrame {
    pub pc: u32,       // +0x00 (EPC_1)
    pub ps: u32,       // +0x04 (PS with PS_EXCM set; RFE clears PS_EXCM)
    pub sar: u32,      // +0x08 (SAR)
    pub a0: u32,       // +0x0C (Return Address)
    pub a2: u32,       // +0x10 (First argument in CALL0 ABI)
    pub a3: u32,       // +0x14
    pub a4: u32,       // +0x18
    pub a5: u32,       // +0x1C
    pub a6: u32,       // +0x20
    pub a7: u32,       // +0x24
    pub a8: u32,       // +0x28
    pub a9: u32,       // +0x2C
    pub a10: u32,      // +0x30
    pub a11: u32,      // +0x34
    pub a12: u32,      // +0x38
    pub a13: u32,      // +0x3C
    pub a14: u32,      // +0x40
    pub a15: u32,      // +0x44
    pub exccause: u32, // +0x48
    pub excvaddr: u32, // +0x4C
}

/// Nestable interrupt-mask token holding the caller's previous `PS` register value.
#[derive(Clone, Copy)]
pub struct CriticalToken(#[allow(dead_code)] u32);

static CYCLES_PER_TICK: AtomicU32 = AtomicU32::new(80_000);
// Last accounted phase, independent of any safety margin needed when
// arming CCOMPARE0. Interrupt delivery must occur within a CCOUNT wrap.
static LAST_TICK_CYCLE: AtomicU32 = AtomicU32::new(0);
static YIELD_FLAG: AtomicBool = AtomicBool::new(false);

type FaultHandlerFn = fn(&XtensaContextFrame) -> !;
type ExternalIrqFn = fn(u32);

struct PortHooks {
    fault_handler: Option<FaultHandlerFn>,
    ext_irq_handler: Option<ExternalIrqFn>,
}

struct SyncHooks(UnsafeCell<PortHooks>);
unsafe impl Sync for SyncHooks {}

static PORT_HOOKS: SyncHooks = SyncHooks(UnsafeCell::new(PortHooks {
    fault_handler: None,
    ext_irq_handler: None,
}));

pub fn set_fault_handler(handler: FaultHandlerFn) {
    with_masked(|| unsafe {
        (*PORT_HOOKS.0.get()).fault_handler = Some(handler);
    });
}

pub fn set_external_irq_handler(handler: ExternalIrqFn) {
    with_masked(|| unsafe {
        (*PORT_HOOKS.0.get()).ext_irq_handler = Some(handler);
    });
}

#[inline]
fn with_masked<R>(f: impl FnOnce() -> R) -> R {
    let tok = enter_critical();
    let r = f();
    exit_critical(tok);
    r
}

/// Check whether the 16-byte ISR stack bottom guard band is still intact.
#[cfg(all(target_arch = "xtensa", not(feature = "sdk-hosted")))]
#[inline]
pub fn is_isr_stack_intact() -> bool {
    extern "C" {
        static __gienah_isr_stack_bottom: u32;
    }
    unsafe {
        let base = ptr::addr_of!(__gienah_isr_stack_bottom);
        ptr::read_volatile(base) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(1)) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(2)) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(3)) == STACK_CANARY_WORD
    }
}

#[cfg(all(target_arch = "xtensa", feature = "sdk-hosted"))]
#[inline]
pub fn is_isr_stack_intact() -> bool {
    true
}

#[cfg(all(target_arch = "xtensa", not(feature = "sdk-hosted")))]
unsafe fn paint_isr_stack_guard() {
    extern "C" {
        static mut __gienah_isr_stack_bottom: u32;
    }
    let base = ptr::addr_of_mut!(__gienah_isr_stack_bottom);
    for i in 0..4 {
        ptr::write_volatile(base.add(i), STACK_CANARY_WORD);
    }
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
        (aligned_top - core::mem::size_of::<XtensaContextFrame>()) as *mut XtensaContextFrame;
    ptr::write(
        frame_ptr,
        XtensaContextFrame {
            pc: entry as usize as u32,
            ps: PS_UM | PS_EXCM,
            sar: 0,
            a0: 0,
            a2: arg as usize as u32,
            a3: 0,
            a4: 0,
            a5: 0,
            a6: 0,
            a7: 0,
            a8: 0,
            a9: 0,
            a10: 0,
            a11: 0,
            a12: 0,
            a13: 0,
            a14: 0,
            a15: 0,
            exccause: 0,
            excvaddr: 0,
        },
    );
    frame_ptr as *mut u8
}

#[cfg(target_arch = "xtensa")]
#[inline]
pub fn enter_critical() -> CriticalToken {
    let prev_ps: u32;
    unsafe {
        core::arch::asm!(
            "rsil {0}, 15",
            out(reg) prev_ps,
            options(nomem, nostack),
        );
    }
    CriticalToken(prev_ps)
}

#[cfg(not(target_arch = "xtensa"))]
#[inline]
pub fn enter_critical() -> CriticalToken {
    CriticalToken(0)
}

#[cfg(target_arch = "xtensa")]
#[inline]
pub fn exit_critical(token: CriticalToken) {
    unsafe {
        core::arch::asm!(
            "wsr {0}, ps",
            "rsync",
            in(reg) token.0,
            options(nomem, nostack),
        );
    }
}

#[cfg(not(target_arch = "xtensa"))]
#[inline]
pub fn exit_critical(_token: CriticalToken) {}

#[inline]
pub fn in_interrupt() -> bool {
    #[cfg(target_arch = "xtensa")]
    unsafe {
        let ps: u32;
        core::arch::asm!("rsr {0}, ps", out(reg) ps, options(nomem, nostack));
        ps & PS_EXCM != 0
    }
    #[cfg(not(target_arch = "xtensa"))]
    {
        false
    }
}

#[inline]
pub fn interrupts_enabled() -> bool {
    #[cfg(target_arch = "xtensa")]
    unsafe {
        let ps: u32;
        core::arch::asm!("rsr {0}, ps", out(reg) ps, options(nomem, nostack));
        ps & (PS_EXCM | 0xf) == 0
    }
    #[cfg(not(target_arch = "xtensa"))]
    {
        true
    }
}

#[cfg(target_arch = "xtensa")]
#[inline]
pub fn read_ccount() -> u32 {
    let val: u32;
    unsafe {
        core::arch::asm!("rsr {0}, ccount", out(reg) val, options(nomem, nostack));
    }
    val
}

#[cfg(not(target_arch = "xtensa"))]
#[inline]
pub fn read_ccount() -> u32 {
    0
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn write_ccompare0(val: u32) {
    core::arch::asm!(
        "wsr {0}, ccompare0",
        "esync",
        in(reg) val,
        options(nomem, nostack),
    );
}

/// Arm `CCOMPARE0` with post-write `CCOUNT` verification so a cache miss, NMI, or QEMU host
/// thread stall between `rsr ccount` and `wsr ccompare0` can never miss the match and wrap `2^32` cycles (~85.9s).
#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn arm_next_ccompare0(mut next: u32, delta: u32) -> u32 {
    const MIN_LEAD_CYCLES: i32 = 128;
    loop {
        let now = read_ccount();
        if (next.wrapping_sub(now) as i32) < MIN_LEAD_CYCLES {
            next = now.wrapping_add(delta);
        }
        write_ccompare0(next);
        let after = read_ccount();
        if (next.wrapping_sub(after) as i32) > 0 || (read_interrupt() & INT_TIMER0_BIT) != 0 {
            return next;
        }
        next = after.wrapping_add(delta);
    }
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn read_interrupt() -> u32 {
    let v: u32;
    core::arch::asm!("rsr {0}, interrupt", out(reg) v, options(nomem, nostack));
    v
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn read_intenable() -> u32 {
    let v: u32;
    core::arch::asm!("rsr {0}, intenable", out(reg) v, options(nomem, nostack));
    v
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn write_intenable(mask: u32) {
    core::arch::asm!("wsr {0}, intenable", "rsync", in(reg) mask, options(nomem, nostack));
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn write_intset(mask: u32) {
    core::arch::asm!("wsr {0}, intset", "rsync", in(reg) mask, options(nomem, nostack));
}

#[cfg(target_arch = "xtensa")]
#[inline]
unsafe fn write_intclear(mask: u32) {
    core::arch::asm!("wsr {0}, intclear", "esync", in(reg) mask, options(nomem, nostack));
}

#[inline]
pub fn request_yield() {
    if cfg!(feature = "sdk-hosted") {
        // The SDK owns exception vectors and scheduling on this target.
        return;
    }
    YIELD_FLAG.store(true, Ordering::Release);
    #[cfg(target_arch = "xtensa")]
    unsafe {
        write_intset(INT_SOFTWARE_BIT);
    }
}

#[inline]
pub fn yield_cpu() {
    if cfg!(feature = "sdk-hosted") {
        return;
    }
    request_yield();
    #[cfg(target_arch = "xtensa")]
    unsafe {
        core::arch::asm!("esync", options(nomem, nostack));
    }
}

#[inline]
pub fn wait_for_interrupt() {
    #[cfg(target_arch = "xtensa")]
    unsafe {
        core::arch::asm!("waiti 0", options(nomem, nostack));
    }
}

#[cfg(target_arch = "xtensa")]
pub fn enable_interrupt_mask(bits: u32) {
    with_masked(|| unsafe {
        let cur = read_intenable();
        write_intenable(cur | bits);
    });
}

#[cfg(target_arch = "xtensa")]
pub fn disable_interrupt_mask(bits: u32) {
    with_masked(|| unsafe {
        let cur = read_intenable();
        write_intenable(cur & !bits);
    });
}

#[cfg(target_arch = "xtensa")]
#[no_mangle]
pub unsafe extern "C" fn __gienah_xtensa_trap_dispatch(saved_sp: *mut u8) -> *mut u8 {
    let frame = &mut *(saved_sp as *mut XtensaContextFrame);
    let cause = frame.exccause & 0x3F;

    match cause {
        EXCCAUSE_LEVEL1_INTERRUPT => {
            if !is_isr_stack_intact() {
                panic!("Xtensa ISR stack guard corrupted");
            }
            // Immediately verify outgoing task SP bounds & 16-byte stack guard before touching state!
            crate::scheduler::verify_current_stack_sp(saved_sp);

            let pending = read_interrupt() & read_intenable();
            let mut do_switch = false;

            if (pending & INT_TIMER0_BIT) != 0 {
                let delta = CYCLES_PER_TICK.load(Ordering::Relaxed);
                let last = LAST_TICK_CYCLE.load(Ordering::Relaxed);
                let span = read_ccount().wrapping_sub(last);
                // LX106 has no hardware integer division. Only pay for it
                // when two or more complete intervals actually elapsed.
                let elapsed = if span < delta.saturating_mul(2) {
                    1
                } else {
                    span / delta
                };
                let accounted = last.wrapping_add(elapsed.wrapping_mul(delta));
                LAST_TICK_CYCLE.store(accounted, Ordering::Relaxed);
                arm_next_ccompare0(accounted.wrapping_add(delta), delta);

                if crate::scheduler::on_elapsed_ticks_isr(elapsed) {
                    do_switch = true;
                }
            }

            if (pending & INT_SOFTWARE_BIT) != 0 {
                write_intclear(INT_SOFTWARE_BIT);
                do_switch = true;
            }

            let ext_pending = pending & !(INT_TIMER0_BIT | INT_SOFTWARE_BIT);
            if ext_pending != 0 {
                if let Some(handler) = (*PORT_HOOKS.0.get()).ext_irq_handler {
                    handler(ext_pending);
                } else {
                    let cur_en = read_intenable();
                    write_intenable(cur_en & !ext_pending);
                    write_intclear(ext_pending);
                }
            }

            if YIELD_FLAG.load(Ordering::Acquire) {
                YIELD_FLAG.store(false, Ordering::Release);
                write_intclear(INT_SOFTWARE_BIT);
                do_switch = true;
            }

            if do_switch {
                write_intclear(INT_SOFTWARE_BIT);
                crate::scheduler::switch_context(saved_sp)
            } else {
                saved_sp
            }
        }
        EXCCAUSE_SYSCALL => {
            crate::scheduler::verify_current_stack_sp(saved_sp);
            frame.pc = frame.pc.wrapping_add(3);
            YIELD_FLAG.store(false, Ordering::Release);
            write_intclear(INT_SOFTWARE_BIT);
            crate::scheduler::switch_context(saved_sp)
        }
        _ => {
            if let Some(fault_fn) = (*PORT_HOOKS.0.get()).fault_handler {
                fault_fn(frame)
            }
            loop {
                core::hint::spin_loop();
            }
        }
    }
}

/// # Safety
/// Only the scheduler may transfer control here, once, after installing
/// the first valid saved task context and the board's interrupt handlers.
pub unsafe fn start_first_task(first_sp: *mut u8, cpu_hz: u32, tick_hz: u32) -> ! {
    let cycles = (cpu_hz / tick_hz.max(1)).max(1_000);
    CYCLES_PER_TICK.store(cycles, Ordering::SeqCst);
    YIELD_FLAG.store(false, Ordering::SeqCst);

    #[cfg(all(target_arch = "xtensa", not(feature = "sdk-hosted")))]
    {
        let _ = enter_critical();
        paint_isr_stack_guard();

        extern "C" {
            static _init_vecbase: u8;
            fn _gienah_xtensa_restore_first(first_sp: *mut u8) -> !;
        }
        let vecbase_addr = ptr::addr_of!(_init_vecbase) as usize as u32;
        core::arch::asm!(
            "wsr {0}, vecbase",
            "rsync",
            in(reg) vecbase_addr,
            options(nomem, nostack),
        );

        write_intclear(INT_SOFTWARE_BIT);
        let first_compare = arm_next_ccompare0(read_ccount().wrapping_add(cycles), cycles);
        LAST_TICK_CYCLE.store(first_compare.wrapping_sub(cycles), Ordering::SeqCst);

        let cur_en = read_intenable();
        write_intenable(cur_en | INT_TIMER0_BIT | INT_SOFTWARE_BIT);

        let restore_fn: usize = _gienah_xtensa_restore_first as usize;
        core::arch::asm!(
            "mov a2, {0}",
            "jx  {1}",
            in(reg) first_sp,
            in(reg) restore_fn,
            options(noreturn),
        );
    }

    #[cfg(any(not(target_arch = "xtensa"), feature = "sdk-hosted"))]
    {
        let _ = first_sp;
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(all(target_arch = "xtensa", not(feature = "sdk-hosted")))]
core::arch::global_asm!(
    r#"
    # Link-time 2 KiB 16-byte-aligned ISR stack in DRAM (valid from cycle 0, never NULL!)
    .section .bss.isr_stack, "aw", @nobits
    .align 16
    .global __gienah_isr_stack_bottom
    .global __gienah_isr_stack_top
__gienah_isr_stack_bottom:
    .space 2048
    .align 16
__gienah_isr_stack_top:

    .section .VecBase.text, "ax"
    .global _VecBase
    .align 4
_VecBase:
    j _VecBase

    .section .DebugExceptionVector.text, "ax"
    .global _DebugExceptionVector
    .align 4
_DebugExceptionVector:
    j _DebugExceptionVector

    .section .NMIExceptionVector.text, "ax"
    .global _NMIExceptionVector
    .align 4
_NMIExceptionVector:
    rfi 3

    .section .KernelExceptionVector.text, "ax"
    .global _KernelExceptionVector
    .align 4
_KernelExceptionVector:
    j _gienah_xtensa_exc_entry

    .section .UserExceptionVector.text, "ax"
    .global _UserExceptionVector
    .align 4
_UserExceptionVector:
    j _gienah_xtensa_exc_entry

    .section .DoubleExceptionVector.text, "ax"
    .global _DoubleExceptionVector
    .align 4
_DoubleExceptionVector:
    j _DoubleExceptionVector

    .section .iram1.literal, "a"
    .align 4
.L_isr_stack_bottom_addr:
    .word __gienah_isr_stack_bottom
.L_isr_stack_top_addr:
    .word __gienah_isr_stack_top
.L_trap_dispatch_fn:
    .word __gienah_xtensa_trap_dispatch

    .section .iram1.text, "ax"
    .global _gienah_xtensa_exc_entry
    .type _gienah_xtensa_exc_entry, @function
    .align 4
_gienah_xtensa_exc_entry:
    # Allocate 80-byte (16-byte aligned) XtensaContextFrame on interrupted stack
    addi a1, a1, -80
    s32i a0,  a1, 12
    s32i a2,  a1, 16
    s32i a3,  a1, 20
    s32i a4,  a1, 24
    s32i a5,  a1, 28
    s32i a6,  a1, 32
    s32i a7,  a1, 36
    s32i a8,  a1, 40
    s32i a9,  a1, 44
    s32i a10, a1, 48
    s32i a11, a1, 52
    s32i a12, a1, 56
    s32i a13, a1, 60
    s32i a14, a1, 64
    s32i a15, a1, 68

    rsr  a2, epc1
    s32i a2, a1, 0
    rsr  a2, ps
    s32i a2, a1, 4
    rsr  a2, sar
    s32i a2, a1, 8
    rsr  a3, exccause
    s32i a3, a1, 72
    rsr  a4, excvaddr
    s32i a4, a1, 76

    # Pass saved_sp in a2. Switch to __gienah_isr_stack_top ONLY if not already on ISR stack
    # (prevents nested fault/exception inside ISR from overwriting the outer frame on ISR stack!).
    mov    a2, a1
    l32r   a3, .L_isr_stack_bottom_addr
    bltu   a2, a3, .L_use_isr_stack
    l32r   a3, .L_isr_stack_top_addr
    bltu   a2, a3, .L_keep_current_stack
.L_use_isr_stack:
    l32r   a1, .L_isr_stack_top_addr
.L_keep_current_stack:
    l32r   a4, .L_trap_dispatch_fn
    callx0 a4

    # __gienah_xtensa_trap_dispatch returns next_sp in a2
    .global _gienah_xtensa_restore_first
    .type _gienah_xtensa_restore_first, @function
_gienah_xtensa_restore_first:
    mov  a1, a2

    l32i a2, a1, 8
    wsr  a2, sar
    l32i a2, a1, 0
    wsr  a2, epc1
    l32i a2, a1, 4
    movi.n a3, 0x10
    or   a2, a2, a3
    wsr  a2, ps
    rsync

    l32i a0,  a1, 12
    l32i a2,  a1, 16
    l32i a3,  a1, 20
    l32i a4,  a1, 24
    l32i a5,  a1, 28
    l32i a6,  a1, 32
    l32i a7,  a1, 36
    l32i a8,  a1, 40
    l32i a9,  a1, 44
    l32i a10, a1, 48
    l32i a11, a1, 52
    l32i a12, a1, 56
    l32i a13, a1, 60
    l32i a14, a1, 64
    l32i a15, a1, 68
    addi a1,  a1, 80
    rfe
    "#
);
