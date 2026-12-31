//! RV64GC M-mode entry shared by Sophgo CV1812H Huashan Pi (`C906L` AMP `BLCP_2ND` @ `0x8FE0_0000`)
//! and QEMU `riscv64` (`-M virt -bios none` @ `0x8000_0000` under `--features qemu`).

#![no_std]
#![no_main]

mod bsp;

use core::panic::PanicInfo;

use bsp::HuashanPiBoard;
use gienah_os::prelude::*;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    r#"
    .section .text.entry, "ax", @progbits
    .global _start
    .type _start, @function
_start:
    csrw mstatus, zero
    csrw mie, zero
    .option push
    .option norelax
    la gp, __global_pointer$
    .option pop
    la sp, _boot_stack_top
    andi sp, sp, -16

    la t0, __bss_start
    la t1, __bss_end
1:
    bgeu t0, t1, 2f
    sd zero, 0(t0)
    addi t0, t0, 8
    j 1b
2:
    tail _huashan_rust_main
    "#
);

#[no_mangle]
pub extern "C" fn _huashan_rust_main() -> ! {
    let board = HuashanPiBoard::init();
    let cpu_hz = board.clock.cpu_hz();

    #[cfg(feature = "qemu")]
    let (board_name, arch_name) = (
        "Sophgo CV1812H Huashan Pi (QEMU virt)",
        "RISC-V RV64GC M-Mode",
    );
    #[cfg(not(feature = "qemu"))]
    let (board_name, arch_name) = ("Sophgo CV1812H Huashan Pi", "XuanTie C906L RV64GC");

    gienah_os::init(board_name, arch_name, cpu_hz, board.console);
    #[cfg(feature = "qemu")]
    kinfo!("NS16550A console ready @ 0x10000000 @ 115200 8N1 (simulated AMP mailbox)");
    #[cfg(not(feature = "qemu"))]
    kinfo!("DW_apb_uart1 ready @ 0x04150000 @ 115200 8N1 (C906L BLCP_2ND AMP)");

    gienah_os::runtime::probe();
    #[cfg(feature = "shell")]
    {
        bsp::register_mailbox_shell().expect("register mbox shell");
        gienah_os::runtime::start_shell().expect("start shell");
    }
    #[cfg(not(feature = "demo"))]
    let _led = board.led;
    #[cfg(feature = "demo")]
    gienah_os::demo::spawn_portable_suite(board.led).expect("spawn demo");
    #[cfg(feature = "watchdog")]
    bsp::enable_watchdog();

    start_scheduler(cpu_hz)
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: Clearing `mstatus.MIE` (`0x8`) masks M-mode interrupts prior to emergency output.
    unsafe {
        core::arch::asm!("csrci mstatus, 0x8", options(nomem, nostack));
    }
    gienah_os::console::write_emergency_fmt(format_args!("\n[CV1812H PANIC] {}\n", info));
    loop {
        #[cfg(target_arch = "riscv64")]
        // SAFETY: `wfi` halts the M-mode hart in low-power wait with interrupts disabled.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
        #[cfg(not(target_arch = "riscv64"))]
        core::hint::spin_loop();
    }
}
