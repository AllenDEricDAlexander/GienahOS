//! 64-Bit RISC-V (`RV64GC` / `riscv64gc-unknown-none-elf`) M-Mode Hardware Port.
//!
//! ## Architectural Mechanics on RV64GC M-Mode (`CV1812H` T-Head C906 & QEMU `virt`)
//! - **Privilege & ABI**: Pure Machine Mode (`M-mode`), `lp64` integer ABI, 16-byte stack alignment.
//! - **Context Frame**: 256-byte (`32 × u64`, `#[repr(C, align(16))]`) `Riscv64ContextFrame`
//!   saving all 30 non-`zero`, non-`sp` integer registers (`x1`, `x3..x31`) plus `mepc` and `mstatus`.
//! - **Dedicated 4 KiB ISR Stack**: Self-contained 16-byte-aligned `_gienah_riscv64_isr_stack`
//!   with a 16-byte (`4 × 0xA5A5_A5A5`) bottom guard band. Trap entry switches `sp` to the ISR
//!   stack top only when `sp` is not already within `[isr_stack_bottom, isr_stack_top]`, preventing
//!   nested faults from clobbering outer trap frames.
//! - **CLINT Timer & T-Head C906 Quirks**:
//!   - `CV1812H` secondary C906 defaults to `clint_base = 0x7400_0000`, `mtime_hz = 25_000_000`,
//!     `has_mmio_mtime = false` (reads 64-bit `time` CSR `0xC01` and writes `mtimecmp` exclusively
//!     via 3× 32-bit `sw` accesses to satisfy `thead,c906-clint` / `clint,has-no-64bit-mmio`).
//!   - QEMU `virt` configures `clint_base = 0x0200_0000`, `mtime_hz = 10_000_000`,
//!     `has_mmio_mtime = true` via [`configure_clint`].
//! - **Context Switching**:
//!   - Synchronous task yield (`yield_cpu`) executes M-mode `ecall` (advancing `mepc += 4`).
//!   - Asynchronous / ISR preemption (`request_yield`) sets `YIELD_PENDING` and asserts CLINT `msip`.

use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::config::STACK_CANARY_WORD;

/// `mstatus.MIE` (bit 3): global Machine Interrupt Enable.
pub const MSTATUS_MIE: usize = 1 << 3;
/// `mstatus.MPIE` (bit 7): previous Machine Interrupt Enable restored by `mret`.
pub const MSTATUS_MPIE: u64 = 1 << 7;
/// `mstatus.MPP` = `0b11` (bits 12:11): return to Machine Mode on `mret`.
pub const MSTATUS_MPP_M: u64 = 3 << 11;

/// `mie.MSIE` (bit 3): Machine Software Interrupt Enable.
const MIE_MSIE: usize = 1 << 3;
/// `mie.MTIE` (bit 7): Machine Timer Interrupt Enable.
const MIE_MTIE: usize = 1 << 7;
/// `mie.MEIE` (bit 11): Machine External Interrupt Enable (PLIC).
const MIE_MEIE: usize = 1 << 11;

/// MSB of `mcause` indicating an asynchronous interrupt rather than a synchronous exception.
const MCAUSE_INTERRUPT_BIT: usize = 1usize << (usize::BITS - 1);
/// Machine Software Interrupt (`MSIP`, `mcause` code 3).
const IRQ_M_SOFT: usize = 3;
/// Machine Timer Interrupt (`MTIP`, `mcause` code 7).
const IRQ_M_TIMER: usize = 7;
/// Machine External Interrupt (`MEIP`, `mcause` code 11).
const IRQ_M_EXT: usize = 11;
/// Environment Call from M-mode (`ecall`, synchronous `mcause` code 11).
const EXC_ECALL_FROM_M: usize = 11;

/// Default Sophgo CV1812H T-Head C906 CLINT MMIO base address.
pub const DEFAULT_CLINT_BASE: usize = 0x7400_0000;
/// Default Sophgo CV1812H 25 MHz crystal counter frequency driving `time` / `mtime`.
pub const DEFAULT_MTIME_HZ: u32 = 25_000_000;

const CLINT_MTIMECMP_OFFSET: usize = 0x4000;
const CLINT_MTIME_OFFSET: usize = 0xBFF8;

/// Dedicated M-mode Interrupt/Exception Stack size in bytes (4 KiB, 16-byte aligned).
pub const ISR_STACK_BYTES: usize = 4096;

/// Saved RV64GC M-mode task context frame (32 × `u64` = 256 bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct Riscv64ContextFrame {
    pub ra: u64,      // +0x00 (x1)
    pub gp: u64,      // +0x08 (x3)
    pub tp: u64,      // +0x10 (x4)
    pub t0: u64,      // +0x18 (x5)
    pub t1: u64,      // +0x20 (x6)
    pub t2: u64,      // +0x28 (x7)
    pub s0: u64,      // +0x30 (x8 / fp)
    pub s1: u64,      // +0x38 (x9)
    pub a0: u64,      // +0x40 (x10)
    pub a1: u64,      // +0x48 (x11)
    pub a2: u64,      // +0x50 (x12)
    pub a3: u64,      // +0x58 (x13)
    pub a4: u64,      // +0x60 (x14)
    pub a5: u64,      // +0x68 (x15)
    pub a6: u64,      // +0x70 (x16)
    pub a7: u64,      // +0x78 (x17)
    pub s2: u64,      // +0x80 (x18)
    pub s3: u64,      // +0x88 (x19)
    pub s4: u64,      // +0x90 (x20)
    pub s5: u64,      // +0x98 (x21)
    pub s6: u64,      // +0xA0 (x22)
    pub s7: u64,      // +0xA8 (x23)
    pub s8: u64,      // +0xB0 (x24)
    pub s9: u64,      // +0xB8 (x25)
    pub s10: u64,     // +0xC0 (x26)
    pub s11: u64,     // +0xC8 (x27)
    pub t3: u64,      // +0xD0 (x28)
    pub t4: u64,      // +0xD8 (x29)
    pub t5: u64,      // +0xE0 (x30)
    pub t6: u64,      // +0xE8 (x31)
    pub mepc: u64,    // +0xF0
    pub mstatus: u64, // +0xF8
}

const _: () = assert!(core::mem::size_of::<Riscv64ContextFrame>() == 256);
const _: () = assert!(core::mem::align_of::<Riscv64ContextFrame>() == 16);

/// Nestable interrupt-mask token holding the caller's previous `mstatus` value.
#[derive(Clone, Copy)]
pub struct CriticalToken(usize);

/// Board-installed Machine External Interrupt (`MEIP` / PLIC) dispatch callback.
pub type ExternalIrqHandler = fn();

#[repr(C, align(16))]
struct AlignedIsrStack([u8; ISR_STACK_BYTES]);

struct SyncIsrStack(UnsafeCell<AlignedIsrStack>);
// SAFETY: Single-hart M-mode kernel; `_gienah_riscv64_isr_stack` is used exclusively by
// the active hart's trap vector and bottom guard-band verifier.
unsafe impl Sync for SyncIsrStack {}

#[no_mangle]
static _gienah_riscv64_isr_stack: SyncIsrStack =
    SyncIsrStack(UnsafeCell::new(AlignedIsrStack([0u8; ISR_STACK_BYTES])));

struct SyncIrqHook(UnsafeCell<Option<ExternalIrqHandler>>);
// SAFETY: Mutated only inside `enter_critical`..`exit_critical` (`mstatus.MIE == 0`)
// and read inside M-mode trap dispatch (`mstatus.MIE == 0`).
unsafe impl Sync for SyncIrqHook {}

static EXTERNAL_IRQ_HANDLER: SyncIrqHook = SyncIrqHook(UnsafeCell::new(None));

static CLINT_BASE: AtomicUsize = AtomicUsize::new(DEFAULT_CLINT_BASE);
static MTIME_HZ: AtomicU32 = AtomicU32::new(DEFAULT_MTIME_HZ);
static HAS_MMIO_MTIME: AtomicBool = AtomicBool::new(false);

static MTIME_INTERVAL: AtomicU64 = AtomicU64::new(DEFAULT_MTIME_HZ as u64 / 1_000);
static NEXT_MTIMECMP: AtomicU64 = AtomicU64::new(0);
static TRAP_DEPTH: AtomicUsize = AtomicUsize::new(0);
static YIELD_PENDING: AtomicBool = AtomicBool::new(false);

/// Configure CLINT base address, timer counter frequency, and `mtime` read mechanism.
///
/// - **Sophgo CV1812H (T-Head C906)** defaults: `(0x7400_0000, 25_000_000, false)`
/// - **QEMU `virt`**: `(0x0200_0000, 10_000_000, true)`
pub fn configure_clint(clint_base: usize, mtime_hz: u32, has_mmio_mtime: bool) {
    CLINT_BASE.store(clint_base, Ordering::SeqCst);
    MTIME_HZ.store(mtime_hz.max(1), Ordering::SeqCst);
    HAS_MMIO_MTIME.store(has_mmio_mtime, Ordering::SeqCst);
}

/// Return the configured CLINT / `time` counter frequency in Hz.
#[inline]
pub fn mtime_hz() -> u32 {
    MTIME_HZ.load(Ordering::Relaxed)
}

/// Read the monotonic 64-bit hardware timer counter (`MMIO clint + 0xBFF8` or CSR `time` `0xC01`).
#[inline]
pub fn read_mtime() -> u64 {
    if HAS_MMIO_MTIME.load(Ordering::Relaxed) {
        let addr = (CLINT_BASE.load(Ordering::Relaxed) + CLINT_MTIME_OFFSET) as *const u64;
        // SAFETY: Caller configured a valid CLINT MMIO base implementing 64-bit `mtime` at `0xBFF8`.
        unsafe { ptr::read_volatile(addr) }
    } else {
        #[cfg(target_arch = "riscv64")]
        // SAFETY: Reading architectural unprivileged/M-mode `time` CSR (`0xC01`) has no side effects.
        unsafe {
            let val: u64;
            core::arch::asm!("csrr {}, time", out(reg) val, options(nomem, nostack));
            val
        }
        #[cfg(not(target_arch = "riscv64"))]
        {
            0
        }
    }
}

/// Register or clear the Machine External Interrupt (`MEIP` / PLIC) callback.
pub fn set_external_irq_handler(handler: Option<ExternalIrqHandler>) {
    let tok = enter_critical();
    // SAFETY: `mstatus.MIE` is masked across this single-hart critical section.
    unsafe {
        *EXTERNAL_IRQ_HANDLER.0.get() = handler;
    }
    exit_critical(tok);
}

/// Enable or disable Machine External Interrupts (`mie.MEIE`, bit 11).
pub fn enable_external_interrupts(enable: bool) {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Setting or clearing `mie.MEIE` only gates external PLIC interrupt delivery in M-mode.
    unsafe {
        if enable {
            core::arch::asm!("csrs mie, {}", in(reg) MIE_MEIE, options(nomem, nostack));
        } else {
            core::arch::asm!("csrc mie, {}", in(reg) MIE_MEIE, options(nomem, nostack));
        }
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = enable;
}

#[inline]
fn read_mstatus() -> usize {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Reading `mstatus` in M-mode has no memory or stack side effects.
    unsafe {
        let val: usize;
        core::arch::asm!("csrr {}, mstatus", out(reg) val, options(nomem, nostack));
        val
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}

#[inline]
fn read_mhartid() -> usize {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Reading `mhartid` in M-mode is pure and side-effect free.
    unsafe {
        let hart: usize;
        core::arch::asm!("csrr {}, mhartid", out(reg) hart, options(nomem, nostack));
        hart
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}

#[cfg(target_arch = "riscv64")]
#[inline]
fn read_mcause() -> usize {
    // SAFETY: Reading `mcause` in M-mode trap handler has no side effects.
    unsafe {
        let val: usize;
        core::arch::asm!("csrr {}, mcause", out(reg) val, options(nomem, nostack));
        val
    }
}

#[cfg(target_arch = "riscv64")]
#[inline]
fn read_mtval() -> usize {
    // SAFETY: Reading `mtval` in M-mode trap handler has no side effects.
    unsafe {
        let val: usize;
        core::arch::asm!("csrr {}, mtval", out(reg) val, options(nomem, nostack));
        val
    }
}

#[inline]
fn current_gp() -> u64 {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Snapshot of current global pointer `gp` (`x3`) for new task context frames.
    unsafe {
        let val: u64;
        core::arch::asm!("mv {}, gp", out(reg) val, options(nomem, nostack));
        val
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}

#[inline]
fn current_tp() -> u64 {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Snapshot of current thread/hart pointer `tp` (`x4`) for new task context frames.
    unsafe {
        let val: u64;
        core::arch::asm!("mv {}, tp", out(reg) val, options(nomem, nostack));
        val
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        0
    }
}

/// Program CLINT `mtimecmp` for `hart` using strictly 32-bit MMIO writes (`sw`),
/// complying with T-Head C906 `clint,has-no-64bit-mmio` while preventing glitch interrupts.
#[inline]
fn write_mtimecmp(hart: usize, next: u64) {
    #[cfg(target_arch = "riscv64")]
    {
        let base = CLINT_BASE.load(Ordering::Relaxed);
        let lo_ptr = (base + CLINT_MTIMECMP_OFFSET + 8 * hart) as *mut u32;
        let hi_ptr = (base + CLINT_MTIMECMP_OFFSET + 4 + 8 * hart) as *mut u32;
        // SAFETY: `lo_ptr` and `hi_ptr` point to the 32-bit halves of `mtimecmp[hart]` in CLINT.
        // Raising `hi` to `0xFFFF_FFFF` first prevents an intermediate false match when updating `lo`.
        unsafe {
            ptr::write_volatile(hi_ptr, 0xFFFF_FFFF);
            ptr::write_volatile(lo_ptr, next as u32);
            ptr::write_volatile(hi_ptr, (next >> 32) as u32);
        }
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = (hart, next);
}

#[inline]
fn write_msip(hart: usize, value: u32) {
    #[cfg(target_arch = "riscv64")]
    {
        let msip_ptr = (CLINT_BASE.load(Ordering::Relaxed) + 4 * hart) as *mut u32;
        // SAFETY: `msip_ptr` points to the 32-bit CLINT `msip[hart]` register.
        unsafe {
            ptr::write_volatile(msip_ptr, value);
        }
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = (hart, value);
}

/// Check whether the 16-byte bottom guard band of `ISR_STACK` is intact.
#[inline]
pub fn is_isr_stack_intact() -> bool {
    // SAFETY: Reading the 4 aligned `u32` guard words at the base of `_gienah_riscv64_isr_stack`.
    unsafe {
        let base = (*_gienah_riscv64_isr_stack.0.get()).0.as_ptr() as *const u32;
        ptr::read_volatile(base) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(1)) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(2)) == STACK_CANARY_WORD
            && ptr::read_volatile(base.add(3)) == STACK_CANARY_WORD
    }
}

unsafe fn paint_isr_stack_guard() {
    let base = (*_gienah_riscv64_isr_stack.0.get()).0.as_mut_ptr() as *mut u32;
    for i in 0..4 {
        ptr::write_volatile(base.add(i), STACK_CANARY_WORD);
    }
}

extern "C" fn task_exit_trampoline() -> ! {
    let _ = crate::scheduler::try_exit_current_task();
    loop {
        yield_cpu();
        wait_for_interrupt();
    }
}

#[inline]
pub fn enter_critical() -> CriticalToken {
    #[cfg(target_arch = "riscv64")]
    {
        let prev: usize;
        // SAFETY: Atomically reads `mstatus` and clears `MIE` (`0x8`), masking M-mode interrupts.
        unsafe {
            core::arch::asm!(
                "csrrc {prev}, mstatus, {mask}",
                prev = out(reg) prev,
                mask = in(reg) MSTATUS_MIE,
                options(nostack),
            );
        }
        CriticalToken(prev)
    }
    #[cfg(not(target_arch = "riscv64"))]
    {
        CriticalToken(0)
    }
}

#[inline]
pub fn exit_critical(token: CriticalToken) {
    #[cfg(target_arch = "riscv64")]
    {
        if (token.0 & MSTATUS_MIE) != 0 {
            // SAFETY: Restores `mstatus.MIE` only when interrupts were enabled at `enter_critical`.
            unsafe {
                core::arch::asm!(
                    "csrrs zero, mstatus, {mask}",
                    mask = in(reg) MSTATUS_MIE,
                    options(nostack),
                );
            }
        }
    }
    #[cfg(not(target_arch = "riscv64"))]
    let _ = token.0;
}

#[inline]
pub fn in_interrupt() -> bool {
    TRAP_DEPTH.load(Ordering::Relaxed) != 0
}

#[inline]
pub fn interrupts_enabled() -> bool {
    !in_interrupt() && ((read_mstatus() & MSTATUS_MIE) != 0)
}

/// # Safety
/// The `[stack_bottom, stack_top)` range must be an exclusive, writable task stack
/// large enough for a 16-byte-aligned 256-byte [`Riscv64ContextFrame`] and bottom guard band.
pub unsafe fn init_task_stack(
    stack_bottom: *mut u8,
    stack_top: *mut u8,
    entry: extern "C" fn(*mut ()),
    arg: *mut (),
) -> *mut u8 {
    let top = (stack_top as usize) & !0xF;
    let frame_addr = top
        .checked_sub(core::mem::size_of::<Riscv64ContextFrame>())
        .expect("RV64 task stack top underflow");
    assert!(
        frame_addr >= stack_bottom as usize,
        "RV64 task stack too small for context frame"
    );
    let frame_ptr = frame_addr as *mut Riscv64ContextFrame;
    ptr::write(
        frame_ptr,
        Riscv64ContextFrame {
            ra: task_exit_trampoline as *const () as usize as u64,
            gp: current_gp(),
            tp: current_tp(),
            t0: 0,
            t1: 0,
            t2: 0,
            s0: 0,
            s1: 0,
            a0: arg as usize as u64,
            a1: 0,
            a2: 0,
            a3: 0,
            a4: 0,
            a5: 0,
            a6: 0,
            a7: 0,
            s2: 0,
            s3: 0,
            s4: 0,
            s5: 0,
            s6: 0,
            s7: 0,
            s8: 0,
            s9: 0,
            s10: 0,
            s11: 0,
            t3: 0,
            t4: 0,
            t5: 0,
            t6: 0,
            mepc: entry as usize as u64,
            mstatus: MSTATUS_MPIE | MSTATUS_MPP_M,
        },
    );
    frame_ptr as *mut u8
}

#[inline]
pub fn request_yield() {
    if cfg!(feature = "sdk-hosted") {
        return;
    }
    YIELD_PENDING.store(true, Ordering::Release);
    write_msip(read_mhartid(), 1);
}

#[inline]
pub fn yield_cpu() {
    if cfg!(feature = "sdk-hosted") {
        return;
    }
    #[cfg(target_arch = "riscv64")]
    if interrupts_enabled() {
        // SAFETY: Invoking synchronous M-mode `ecall` in task context with interrupts enabled
        // traps cleanly into `_gienah_riscv64_trap_entry`, saving all GPRs in `Riscv64ContextFrame`.
        unsafe {
            core::arch::asm!("ecall", options(nostack));
        }
    }
}

#[inline]
pub fn wait_for_interrupt() {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: `wfi` hints the hart to stall until an enabled interrupt becomes pending.
    unsafe {
        core::arch::asm!("wfi", options(nomem, nostack));
    }
    #[cfg(not(target_arch = "riscv64"))]
    core::hint::spin_loop();
}

/// M-mode trap dispatcher invoked exclusively by `_gienah_riscv64_trap_entry`.
///
/// # Safety
/// `frame_sp` must point to a valid, 16-byte-aligned [`Riscv64ContextFrame`] pushed onto
/// the interrupted stack with `mstatus.MIE` masked, and the active `sp` must reference
/// `_gienah_riscv64_isr_stack`.
#[cfg(target_arch = "riscv64")]
#[no_mangle]
pub unsafe extern "C" fn _gienah_riscv64_trap_dispatch(frame_sp: *mut u8) -> *mut u8 {
    struct TrapDepthGuard;
    impl Drop for TrapDepthGuard {
        #[inline]
        fn drop(&mut self) {
            TRAP_DEPTH.fetch_sub(1, Ordering::AcqRel);
        }
    }

    let prev_depth = TRAP_DEPTH.fetch_add(1, Ordering::AcqRel);
    let _depth_guard = TrapDepthGuard;

    if !is_isr_stack_intact() {
        panic!("RV64 ISR stack guard corrupted");
    }

    let frame = &mut *(frame_sp as *mut Riscv64ContextFrame);
    let mcause = read_mcause();
    let is_interrupt = (mcause & MCAUSE_INTERRUPT_BIT) != 0;
    let cause_code = mcause & !MCAUSE_INTERRUPT_BIT;
    let mut do_switch = false;

    if is_interrupt {
        match cause_code {
            IRQ_M_TIMER => {
                if prev_depth == 0 {
                    crate::scheduler::verify_current_stack_sp(frame_sp);
                }
                let hart = read_mhartid();
                let interval = MTIME_INTERVAL.load(Ordering::Relaxed).max(1);
                let next_cmp = NEXT_MTIMECMP.load(Ordering::Relaxed);
                let now = read_mtime();
                let elapsed = if (now.wrapping_sub(next_cmp) as i64) >= 0 {
                    let span = now.wrapping_sub(next_cmp);
                    ((span / interval) + 1).min(u32::MAX as u64) as u32
                } else {
                    write_mtimecmp(hart, next_cmp);
                    0
                };
                if elapsed > 0 {
                    let advanced = next_cmp.wrapping_add((elapsed as u64).wrapping_mul(interval));
                    NEXT_MTIMECMP.store(advanced, Ordering::Relaxed);
                    write_mtimecmp(hart, advanced);
                    if crate::scheduler::on_elapsed_ticks_isr(elapsed) {
                        do_switch = true;
                    }
                }
            }
            IRQ_M_SOFT => {
                write_msip(read_mhartid(), 0);
                do_switch = true;
            }
            IRQ_M_EXT => {
                if let Some(handler) = *EXTERNAL_IRQ_HANDLER.0.get() {
                    handler();
                } else {
                    enable_external_interrupts(false);
                }
            }
            _ => {
                panic!(
                    "RV64 trap mcause={:#x} mepc={:#x} mtval={:#x}",
                    mcause,
                    frame.mepc,
                    read_mtval()
                );
            }
        }
    } else {
        match cause_code {
            EXC_ECALL_FROM_M => {
                if prev_depth == 0 {
                    crate::scheduler::verify_current_stack_sp(frame_sp);
                }
                frame.mepc = frame.mepc.wrapping_add(4);
                do_switch = true;
            }
            _ => {
                panic!(
                    "RV64 trap mcause={:#x} mepc={:#x} mtval={:#x}",
                    mcause,
                    frame.mepc,
                    read_mtval()
                );
            }
        }
    }

    if prev_depth == 0 {
        let yield_pending = YIELD_PENDING.swap(false, Ordering::AcqRel);
        if do_switch || yield_pending {
            write_msip(read_mhartid(), 0);
            return crate::scheduler::switch_context(frame_sp);
        }
    }

    frame_sp
}

/// Install `_gienah_riscv64_trap_entry` into `mtvec`, arm CLINT `mtimecmp`, enable
/// `mie.MTIE | mie.MSIE`, and transfer execution to `first_sp` via `mret`.
///
/// # Safety
/// Only the scheduler may transfer control here, once, after installing
/// the first valid saved task context.
pub unsafe fn start_first_task(first_sp: *mut u8, cpu_hz: u32, tick_hz: u32) -> ! {
    #[cfg(all(target_arch = "riscv64", not(feature = "sdk-hosted")))]
    {
        let _ = enter_critical();
        let core_irqs = MIE_MTIE | MIE_MSIE;
        core::arch::asm!("csrc mie, {}", in(reg) core_irqs, options(nomem, nostack));

        paint_isr_stack_guard();
        TRAP_DEPTH.store(0, Ordering::SeqCst);
        YIELD_PENDING.store(false, Ordering::SeqCst);

        let hart = read_mhartid();
        write_msip(hart, 0);

        let timer_hz = {
            let configured = mtime_hz();
            if configured != 0 {
                configured
            } else {
                cpu_hz.max(1)
            }
        };
        let interval = ((timer_hz / tick_hz.max(1)).max(1)) as u64;
        MTIME_INTERVAL.store(interval, Ordering::SeqCst);

        let first_cmp = read_mtime().wrapping_add(interval);
        NEXT_MTIMECMP.store(first_cmp, Ordering::SeqCst);
        write_mtimecmp(hart, first_cmp);

        extern "C" {
            fn _gienah_riscv64_trap_entry();
            fn _gienah_riscv64_restore_first(first_sp: *mut u8) -> !;
        }

        let trap_vec = (_gienah_riscv64_trap_entry as *const () as usize) & !0x3;
        core::arch::asm!("csrw mtvec, {}", in(reg) trap_vec, options(nomem, nostack));
        core::arch::asm!("csrs mie, {}", in(reg) core_irqs, options(nomem, nostack));

        _gienah_riscv64_restore_first(first_sp)
    }

    #[cfg(any(not(target_arch = "riscv64"), feature = "sdk-hosted"))]
    {
        let _ = (first_sp, cpu_hz, tick_hz);
        loop {
            core::hint::spin_loop();
        }
    }
}

#[cfg(all(target_arch = "riscv64", not(feature = "sdk-hosted")))]
core::arch::global_asm!(
    r#"
    .section .text._gienah_riscv64_trap_entry, "ax", @progbits
    .balign 64
    .global _gienah_riscv64_trap_entry
    .type _gienah_riscv64_trap_entry, @function
    .balign 4
_gienah_riscv64_trap_entry:
    addi sp, sp, -256
    sd   ra,    0(sp)
    sd   gp,    8(sp)
    sd   tp,   16(sp)
    sd   t0,   24(sp)
    sd   t1,   32(sp)
    sd   t2,   40(sp)
    sd   s0,   48(sp)
    sd   s1,   56(sp)
    sd   a0,   64(sp)
    sd   a1,   72(sp)
    sd   a2,   80(sp)
    sd   a3,   88(sp)
    sd   a4,   96(sp)
    sd   a5,  104(sp)
    sd   a6,  112(sp)
    sd   a7,  120(sp)
    sd   s2,  128(sp)
    sd   s3,  136(sp)
    sd   s4,  144(sp)
    sd   s5,  152(sp)
    sd   s6,  160(sp)
    sd   s7,  168(sp)
    sd   s8,  176(sp)
    sd   s9,  184(sp)
    sd   s10, 192(sp)
    sd   s11, 200(sp)
    sd   t3,  208(sp)
    sd   t4,  216(sp)
    sd   t5,  224(sp)
    sd   t6,  232(sp)

    csrr t0, mepc
    sd   t0, 240(sp)
    csrr t1, mstatus
    sd   t1, 248(sp)

    # Save interrupted frame_sp in callee-saved s0; switch sp to ISR_STACK top
    # ONLY when sp is not already within [_gienah_riscv64_isr_stack, +4096].
    mv   s0, sp
    la   t0, _gienah_riscv64_isr_stack
    li   t1, 4096
    add  t1, t0, t1
    bltu s0, t0, .L_rv64_use_isr_stack
    bltu s0, t1, .L_rv64_on_isr_stack
.L_rv64_use_isr_stack:
    mv   sp, t1
.L_rv64_on_isr_stack:
    andi sp, sp, -16
    mv   a0, s0
    call _gienah_riscv64_trap_dispatch

    .global _gienah_riscv64_restore_first
    .type _gienah_riscv64_restore_first, @function
_gienah_riscv64_restore_first:
    mv   sp, a0
    ld   t0, 240(sp)
    csrw mepc, t0
    ld   t1, 248(sp)
    andi t1, t1, -9
    csrw mstatus, t1

    ld   ra,    0(sp)
    ld   gp,    8(sp)
    ld   tp,   16(sp)
    ld   t0,   24(sp)
    ld   t1,   32(sp)
    ld   t2,   40(sp)
    ld   s0,   48(sp)
    ld   s1,   56(sp)
    ld   a0,   64(sp)
    ld   a1,   72(sp)
    ld   a2,   80(sp)
    ld   a3,   88(sp)
    ld   a4,   96(sp)
    ld   a5,  104(sp)
    ld   a6,  112(sp)
    ld   a7,  120(sp)
    ld   s2,  128(sp)
    ld   s3,  136(sp)
    ld   s4,  144(sp)
    ld   s5,  152(sp)
    ld   s6,  160(sp)
    ld   s7,  168(sp)
    ld   s8,  176(sp)
    ld   s9,  184(sp)
    ld   s10, 192(sp)
    ld   s11, 200(sp)
    ld   t3,  208(sp)
    ld   t4,  216(sp)
    ld   t5,  224(sp)
    ld   t6,  232(sp)
    addi sp, sp, 256
    mret
    "#
);
