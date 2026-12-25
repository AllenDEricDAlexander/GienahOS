/* LX106 QEMU reset vector and isolated loader memory. The application
   executes at its existing IRAM, DRAM and IROM addresses. */
MEMORY
{
    BOOT (rwx) : ORIGIN = 0x50000000, LENGTH = 128K
    RAM  (rw)  : ORIGIN = 0x60000000, LENGTH = 64K
}
ENTRY(_start)
SECTIONS
{
    .text ORIGIN(BOOT) : ALIGN(16)
    {
        KEEP(*(.ResetVector.text))
        *(.literal .literal.* .text.*.literal)
        *(.text .text.*)
        *(.rodata .rodata.*)
        . = ALIGN(4);
    } > BOOT

    .data ORIGIN(RAM) : ALIGN(16)
    {
        *(.data .data.* .sdata .sdata.*)
        . = ALIGN(4);
    } > RAM

    .bss (NOLOAD) : ALIGN(16)
    {
        __bss_start = ABSOLUTE(.);
        *(.bss .bss.* .sbss .sbss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = ABSOLUTE(.);
    } > RAM

    __stack_top = ORIGIN(RAM) + LENGTH(RAM);
    ASSERT(__stack_top - __bss_end >= 4096, "Bootloader stack exhausted")
    /DISCARD/ : { *(.eh_frame .eh_frame_hdr .comment) }
}
