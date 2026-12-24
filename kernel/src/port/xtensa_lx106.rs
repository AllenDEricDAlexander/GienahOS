//! Tensilica Xtensa LX106 Hardware Port for **ESP8266EX** (`CALL0` ABI, XEA2).
//!
//! ## Architectural Mechanics on ESP8266 (LX106)
//! - **ABI**: `CALL0` (`XCHAL_HAVE_WINDOWED = 0`), 16 physical registers `a0..a15`, 16-byte stack alignment.
//! - **Exception Model**: XEA2 (`VECBASE` relocatable vectors in IRAM `0x40100000`).
//!   Level-1 exceptions/interrupts save `PC` -> `EPC_1` (`SR 177`), set `PS.EXCM = 1` (bit 4 of `PS`, `SR 230`),
//!   and vector to `VECBASE + 0x50` (`_UserExceptionVector`) or `VECBASE + 0x30` (`_KernelExceptionVector`).
//!   Note: XEA2 has no `EPS_1`; `RFE` clears `PS.EXCM = 0` and jumps to `EPC_1`.
//! - **System Tick**: Internal cycle counter `CCOUNT` (`SR 234`) matched against `CCOMPARE_0` (`SR 240`),
//!   generating Level-1 Timer Interrupt **`INT 6`** (`XCHAL_TIMER0_INTERRUPT = 6`).
//! - **Deferred Context Switch (PendSV equivalent)**: Hardware Software-Triggered Interrupt **`INT 7`**
//!   (`XCHAL_INT7_TYPE = XTHAL_INTTYPE_SOFTWARE`), pended via `INTSET` (`SR 226`) and cleared via `INTCLEAR` (`SR 227`).

use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Processor Status (`PS`, SR 230) bit definitions (`xtensa/corebits.h`).
pub const PS_EXCM: u32 = 0x0000_0010; // Bit 4: Exception Mode (masks Level-1 interrupts)
pub const PS_UM: u32 = 0x0000_0020;   // Bit 5: User Mode vector selection

/// Xtensa LX106 Level-1 interrupt bitmasks (`xtensa/config/core-isa.h`).
pub const INT_TIMER0_BIT: u32 = 1 << 6;   // INT 6: CCOMPARE0 hardware cycle timer
pub const INT_SOFTWARE_BIT: u32 = 1 << 7; // INT 7: Software-triggered context switch

/// Xtensa `EXCCAUSE` (`SR 232`) values.
pub const EXCCAUSE_SYSCALL: u32 = 1;
pub const EXCCAUSE_LEVEL1_INTERRUPT: u32 = 4;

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

/// Dedicated 2 KiB Interrupt/Exception Stack in DRAM so task stacks stay compact.
#[repr(C, align(16))]
struct AlignedIsrStack([u8; 2048]);

struct SyncIsrStack(UnsafeCell<AlignedIsrStack>);
unsafe impl Sync for SyncIsrStack {}

static ISR_STACK: SyncIsrStack = SyncIsrStack(UnsafeCell::new(AlignedIsrStack([0; 2048])));

/// Exported pointer variable read by `_gienah_xtensa_exc_entry` via `l32r` to load the ISR stack top.
#[no_mangle]
pub static mut __gienah_isr_stack_top: usize = 0;

static CYCLES_PER_TICK: AtomicU32 = AtomicU32::new(80_000);
static NEXT_CCOMPARE0: AtomicU32 = AtomicU32::new(0);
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

/// Register a custom CPU fault handler (e.g. to dump `EXCCAUSE` / `EPC1` / `EXCVADDR` to UART0).
pub fn set_fault_handler(handler: FaultHandlerFn) {
    with_masked(|| unsafe {
        (*PORT_HOOKS.0.get()).fault_handler = Some(handler);
    });
}

/// Register an external peripheral Level-1 interrupt dispatcher (`pending_mask` excludes INT6/INT7).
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

/// Construct an initial `XtensaContextFrame` at the top of a newly allocated task stack.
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
            // PS_UM (User vector mode) | PS_EXCM (cleared atomically by RFE, unmasking Level-1 IRQs!)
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

/// Read the 32-bit free-running CPU cycle counter (`CCOUNT`, SR 234).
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

/// Pend software interrupt `INT 7` (`XTHAL_INTTYPE_SOFTWARE`) to perform an asynchronous context switch.
/// If interrupts are currently masked, `INT 7` fires immediately when the outermost critical section exits.
#[inline]
pub fn request_yield() {
    YIELD_FLAG.store(true, Ordering::Release);
    #[cfg(target_arch = "xtensa")]
    unsafe {
        write_intset(INT_SOFTWARE_BIT);
    }
}

#[inline]
pub fn yield_cpu() {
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

/// Enable an external Level-1 interrupt line in `INTENABLE`.
#[cfg(target_arch = "xtensa")]
pub fn enable_interrupt_mask(bits: u32) {
    with_masked(|| unsafe {
        let cur = read_intenable();
        write_intenable(cur | bits);
    });
}

/// Disable an external Level-1 interrupt line in `INTENABLE`.
#[cfg(target_arch = "xtensa")]
pub fn disable_interrupt_mask(bits: u32) {
    with_masked(|| unsafe {
        let cur = read_intenable();
        write_intenable(cur & !bits);
    });
}

/// C-ABI trap dispatcher invoked on `ISR_STACK` by `_gienah_xtensa_exc_entry`.
///
/// Receives `saved_sp` (pointing to `XtensaContextFrame` on the interrupted task's stack)
/// and returns the stack pointer of the task to resume (`saved_sp` or newly scheduled task's `sp`).
#[cfg(target_arch = "xtensa")]
#[no_mangle]
pub unsafe extern "C" fn __gienah_xtensa_trap_dispatch(saved_sp: *mut u8) -> *mut u8 {
    let frame = &mut *(saved_sp as *mut XtensaContextFrame);
    let cause = frame.exccause & 0x3F;

    match cause {
        EXCCAUSE_LEVEL1_INTERRUPT => {
            let pending = read_interrupt() & read_intenable();
            let mut do_switch = false;

            // 1. Hardware Tick Timer (`CCOMPARE0`, INT 6)
            if (pending & INT_TIMER0_BIT) != 0 {
                let delta = CYCLES_PER_TICK.load(Ordering::Relaxed);
                let mut next = NEXT_CCOMPARE0.load(Ordering::Relaxed).wrapping_add(delta);
                let now = read_ccount();
                if (now.wrapping_sub(next) as i32) >= 0 {
                    next = now.wrapping_add(delta);
                }
                NEXT_CCOMPARE0.store(next, Ordering::Relaxed);
                write_ccompare0(next);

                if crate::scheduler::on_tick_isr() {
                    do_switch = true;
                }
            }

            // 2. Software Context-Switch Request (`INT 7`)
            if (pending & INT_SOFTWARE_BIT) != 0 {
                write_intclear(INT_SOFTWARE_BIT);
                do_switch = true;
            }

            // 3. External Peripheral Interrupts (`INT 0..5, 8..13`)
            let ext_pending = pending & !(INT_TIMER0_BIT | INT_SOFTWARE_BIT);
            if ext_pending != 0 {
                if let Some(handler) = (*PORT_HOOKS.0.get()).ext_irq_handler {
                    handler(ext_pending);
                } else {
                    // Mask unhandled external interrupt source so it cannot livelock
                    let cur_en = read_intenable();
                    write_intenable(cur_en & !ext_pending);
                    write_intclear(ext_pending);
                }
            }

            // LX106 has no S32C1I atomic RMW instruction; PS.EXCM=1 already masks Level-1 IRQs here.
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
            // Advance EPC_1 past the 3-byte `syscall` instruction and yield.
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

/// Start the hardware tick timer (`CCOMPARE0`) and jump into the first scheduled task via `RFE`.
pub unsafe fn start_first_task(first_sp: *mut u8, cpu_hz: u32, tick_hz: u32) -> ! {
    let isr_base = (*ISR_STACK.0.get()).0.as_ptr() as usize;
    __gienah_isr_stack_top = (isr_base + 2048) & !0xF;

    let cycles = (cpu_hz / tick_hz.max(1)).max(1_000);
    CYCLES_PER_TICK.store(cycles, Ordering::SeqCst);
    YIELD_FLAG.store(false, Ordering::SeqCst);

    #[cfg(target_arch = "xtensa")]
    {
        // Mask all interrupts during timer & VECBASE setup.
        let _ = enter_critical();

        // Point VECBASE (SR 231) to `_init_vecbase` (0x40100000 in IRAM).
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

        // Clear any stale software interrupt and arm CCOMPARE0 one tick ahead of CCOUNT.
        write_intclear(INT_SOFTWARE_BIT);
        let first_compare = read_ccount().wrapping_add(cycles);
        NEXT_CCOMPARE0.store(first_compare, Ordering::SeqCst);
        write_ccompare0(first_compare);

        // Enable Level-1 Timer0 (INT 6) + Software Yield (INT 7), preserving any pre-enabled external IRQs.
        let cur_en = read_intenable();
        write_intenable(cur_en | INT_TIMER0_BIT | INT_SOFTWARE_BIT);

        // Indirect 32-bit jump into IRAM `_gienah_xtensa_restore_first` from IROM!
        let restore_fn: usize = _gienah_xtensa_restore_first as usize;
        core::arch::asm!(
            "mov a2, {0}",
            "jx  {1}",
            in(reg) first_sp,
            in(reg) restore_fn,
            options(noreturn),
        );
    }

    #[cfg(not(target_arch = "xtensa"))]
    {
        let _ = first_sp;
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(target_arch = "xtensa")]
core::arch::global_asm!(
    r#"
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
.L_isr_stack_ptr_addr:
    .word __gienah_isr_stack_top
.L_trap_dispatch_fn:
    .word __gienah_xtensa_trap_dispatch

    .section .iram1.text, "ax"
    .global _gienah_xtensa_exc_entry
    .type _gienah_xtensa_exc_entry, @function
    .align 4
_gienah_xtensa_exc_entry:
    # Allocate 80-byte (16-byte aligned) XtensaContextFrame on current task stack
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

    # Pass saved_sp in a2; switch sp (a1) to 2 KiB ISR stack (or stay on boot stack if pre-scheduler)
    mov    a2, a1
    l32r   a3, .L_isr_stack_ptr_addr
    l32i   a1, a3, 0
    bnez   a1, 1f
    mov    a1, a2
1:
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
