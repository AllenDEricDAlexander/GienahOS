//! Bare-metal ESP8266 (`Xtensa LX106`) IRAM reset entry (`_start`).
//!
//! - On physical ESP8266 hardware: disables WDT, zeroes `.bss`, enables 32 KiB SPI Flash XIP ICACHE
//!   via Mask ROM `rom_Cache_Read_Enable(0, 0, 1)`, and jumps into IROM `__esp8266_user_entry`.
//! - Under `feature = "qemu"` (`qemu-system-xtensa -M lx60-nommu -cpu lx106`): skips proprietary
//!   Mask ROM calls (QEMU ELF loader maps `.irom0.text` directly into `xtensa.instrom0` @ `0x40210000`),
//!   zeroes `.bss`, and jumps directly into `__esp8266_user_entry`.

#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
core::arch::global_asm!(
    r#"
    .section .iram1.literal, "a"
    .align 4
.L_boot_stack_top:
    .word _stack_top
.L_boot_vecbase:
    .word _init_vecbase
.L_bss_start:
    .word _bss_start
.L_bss_end:
    .word _bss_end
.L_wdt_cntl:
    .word 0x60000900
.L_rom_wdt_disable:
    .word rom_ets_wdt_disable
.L_rom_cache_enable:
    .word rom_Cache_Read_Enable
.L_user_entry:
    .word __esp8266_user_entry

    .section .entry.text, "ax"
    .global _start
    .type _start, @function
    .align 4
_start:
    movi.n a2, 0
    wsr    a2, intenable
    movi.n a2, 0x2F
    wsr    a2, ps
    rsync

    l32r   a1, .L_boot_stack_top
    l32r   a2, .L_boot_vecbase
    wsr    a2, vecbase
    rsync

    l32r   a3, .L_wdt_cntl
    l32i   a4, a3, 0
    movi.n a5, -2
    and    a4, a4, a5
    s32i   a4, a3, 0
    l32r   a0, .L_rom_wdt_disable
    callx0 a0

    l32r   a2, .L_bss_start
    l32r   a3, .L_bss_end
    movi.n a4, 0
.L_bss_loop:
    bgeu   a2, a3, .L_bss_done
    s32i   a4, a2, 0
    addi   a2, a2, 4
    j      .L_bss_loop
.L_bss_done:

    movi.n a2, 0
    movi.n a3, 0
    movi.n a4, 1
    l32r   a0, .L_rom_cache_enable
    callx0 a0

    l32r   a5, .L_user_entry
    movi.n a0, 0
    jx     a5
    "#
);

#[cfg(all(target_arch = "xtensa", feature = "qemu"))]
core::arch::global_asm!(
    r#"
    .section .ResetVector.text, "ax"
    .global _QemuResetVector
    .align 4
_QemuResetVector:
    j      1f
    .align 4
.L_qemu_reset_start:
    .word  _start
1:
    l32r   a2, .L_qemu_reset_start
    jx     a2

    .section .iram1.literal, "a"
    .align 4
.L_boot_stack_top:
    .word _stack_top
.L_boot_vecbase:
    .word _init_vecbase
.L_bss_start:
    .word _bss_start
.L_bss_end:
    .word _bss_end
.L_user_entry:
    .word __esp8266_user_entry

    .section .entry.text, "ax"
    .global _start
    .type _start, @function
    .align 4
_start:
    movi.n a2, 0
    wsr    a2, intenable
    movi.n a2, 0x2F
    wsr    a2, ps
    rsync

    l32r   a1, .L_boot_stack_top
    l32r   a2, .L_boot_vecbase
    wsr    a2, vecbase
    rsync

    l32r   a2, .L_bss_start
    l32r   a3, .L_bss_end
    movi.n a4, 0
.L_bss_loop:
    bgeu   a2, a3, .L_bss_done
    s32i   a4, a2, 0
    addi   a2, a2, 4
    j      .L_bss_loop
.L_bss_done:

    l32r   a5, .L_user_entry
    movi.n a0, 0
    jx     a5
    "#
);

#[inline(never)]
pub fn link_runtime() {}

#[macro_export]
macro_rules! entry {
    ($path:path) => {
        #[no_mangle]
        pub unsafe extern "C" fn __esp8266_user_entry() -> ! {
            $crate::rt::link_runtime();
            let f: fn() -> ! = $path;
            f()
        }
    };
}
