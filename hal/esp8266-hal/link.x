/* GienahOS SoC Linker Script for ESP8266EX (Tensilica Xtensa LX106)
 *
 * Memory Strategy:
 * - IRAM (32 KiB @ 0x40100000): Holds ONLY hardware exception vectors, `_start` boot assembly,
 *   and `_gienah_xtensa_exc_entry` (~512 B total), leaving >31 KiB IRAM free!
 * - IROM (960 KiB @ 0x40210000, SPI Flash 0x10000 XIP): Holds all Rust kernel, OS, driver & app code.
 * - DRAM (80 KiB @ 0x3FFE8000): Holds byte-addressable `.rodata`, `.data`, and `.bss` (Heap/Stacks).
 */
INCLUDE "rom.x"

MEMORY
{
    IRAM   (rwx) : ORIGIN = 0x40100000, LENGTH = 32K
    DRAM   (rw)  : ORIGIN = 0x3FFE8000, LENGTH = 80K
    IROM   (rx)  : ORIGIN = 0x40210000, LENGTH = 960K
    SYSROM (rx)  : ORIGIN = 0x50000000, LENGTH = 1K
}

EXTERN(_start)
EXTERN(_QemuResetVector)
EXTERN(_VecBase)
EXTERN(_DebugExceptionVector)
EXTERN(_NMIExceptionVector)
EXTERN(_KernelExceptionVector)
EXTERN(_UserExceptionVector)
EXTERN(_DoubleExceptionVector)

ENTRY(_start)

SECTIONS
{
    /* Optional QEMU `lx106` hardware reset vector @ 0x50000000 (empty on physical ESP8266 builds) */
    .ResetVector.text ORIGIN(SYSROM) : ALIGN(4)
    {
        KEEP(*(.ResetVector.text))
    } > SYSROM

    /* IRAM: Exception Vectors + Early Boot `_start` + Fast Trap Entry Stub */
    .text ORIGIN(IRAM) : ALIGN(1024)
    {
        _iram_start = ABSOLUTE(.);
        _init_vecbase = ABSOLUTE(.);
        KEEP(*(.VecBase.text))

        . = 0x10;
        KEEP(*(.DebugExceptionVector.text))

        . = 0x20;
        KEEP(*(.NMIExceptionVector.text))

        . = 0x30;
        KEEP(*(.KernelExceptionVector.text))

        . = 0x50;
        KEEP(*(.UserExceptionVector.text))

        . = 0x70;
        KEEP(*(.DoubleExceptionVector.text))

        . = 0x90;
        *(.iram1.literal .iram1.literal.* .entry.literal .entry.literal.*)
        KEEP(*(.entry.text))
        *(.iram1.text .iram1.text.*)
        . = ALIGN(4);
        _iram_end = ABSOLUTE(.);
    } > IRAM

    /* IROM: 960 KiB SPI Flash XIP (mapped via rom_Cache_Read_Enable(0, 0, 1) in `_start`) */
    .irom0.text ORIGIN(IROM) : ALIGN(16)
    {
        _irom0_start = ABSOLUTE(.);
        *(.irom0.literal .irom0.literal.* .literal .literal.* .text.*.literal)
        *(.irom0.text .irom0.text.* .text .text.*)
        . = ALIGN(4);
        _irom0_end = ABSOLUTE(.);
    } > IROM

    /* DRAM: Initialized data + byte-addressable read-only data (strings, font tables, vtables) */
    .data ORIGIN(DRAM) : ALIGN(16)
    {
        _data_start = ABSOLUTE(.);
        *(.rodata .rodata.*)
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(4);
        _data_end = ABSOLUTE(.);
    } > DRAM

    /* DRAM: Zero-initialized BSS (TCBs, RTOS heap, task stacks, ISR stack) */
    .bss (NOLOAD) : ALIGN(16)
    {
        _bss_start = ABSOLUTE(.);
        KEEP(*(.bss.isr_stack))
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(16);
        _bss_end = ABSOLUTE(.);
    } > DRAM

    _stack_top = ORIGIN(DRAM) + LENGTH(DRAM);
    ASSERT(_stack_top - _bss_end >= 3072, "ESP8266 DRAM exhausted: reserve at least 3 KiB for startup")

    /DISCARD/ :
    {
        *(.eh_frame .eh_frame_hdr)
        *(.comment)
    }
}
