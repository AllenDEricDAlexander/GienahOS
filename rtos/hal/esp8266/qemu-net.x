/* The XTFPGA model has a separate system RAM bank. Keep the simulated
 * Ethernet controller's TCP socket storage out of the MCU application heap.
 * Only the QEMU linker script includes this file. */
MEMORY { NETRAM (rw) : ORIGIN = 0x60100000, LENGTH = 128K }
SECTIONS {
    .qemu_net (NOLOAD) : ALIGN(16) { *(.qemu_net .qemu_net.*) } > NETRAM
}
