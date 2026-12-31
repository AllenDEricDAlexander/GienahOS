//! Sophgo CV1812H (Huashan Pi / C906L AMP) & QEMU `virt` physical memory map constants.

/// System DRAM base address on CV1812H (`DDR`).
pub const DRAM_BASE: usize = 0x8000_0000;
/// Total 256 MiB DDR capacity on CV1812H (`0x8000_0000 .. 0x9000_0000`).
pub const DRAM_BYTES_256M: usize = 256 * 1024 * 1024;
/// Default `BLCP_2ND` (`C906L` RTOS) reserved DRAM carveout base address.
pub const BLCP_2ND_RUNADDR: usize = 0x8FE0_0000;
/// Default `BLCP_2ND` (`C906L` RTOS) reserved DRAM carveout size (2 MiB).
pub const BLCP_2ND_BYTES: usize = 2 * 1024 * 1024;

/// DesignWare `DW_apb_uart` instance 0 physical base (`UART0`).
pub const UART0_BASE: usize = 0x0414_0000;
/// DesignWare `DW_apb_uart` instance 1 physical base (`UART1`).
pub const UART1_BASE: usize = 0x0415_0000;
/// DesignWare `DW_apb_uart` instance 2 physical base (`UART2`).
pub const UART2_BASE: usize = 0x0416_0000;
/// DesignWare `DW_apb_uart` instance 3 physical base (`UART3`).
pub const UART3_BASE: usize = 0x0417_0000;
/// DesignWare `DW_apb_uart` instance 4 physical base (`UART4`, RTC/RTOS domain).
pub const UART4_BASE: usize = 0x041C_0000;

/// DesignWare `DW_apb_wdt` instance 0 physical base (owned by Linux on `C906B`).
pub const WDT0_BASE: usize = 0x0301_0000;
/// DesignWare `DW_apb_wdt` instance 1 physical base (dedicated to `C906L` RTOS).
pub const WDT1_BASE: usize = 0x0301_1000;

/// DesignWare `DW_apb_gpio` bank 0 (`XGPIOA`) physical base (`0x1000` stride for `GPIO0..GPIO3`).
pub const GPIO0_BASE: usize = 0x0302_0000;
/// Stride in bytes between consecutive `DW_apb_gpio` banks (`GPIO0..GPIO3`).
pub const GPIO_BANK_STRIDE: usize = 0x1000;
/// DesignWare `DW_apb_gpio` bank 1 (`XGPIOB`) physical base.
pub const GPIO1_BASE: usize = GPIO0_BASE + GPIO_BANK_STRIDE;
/// DesignWare `DW_apb_gpio` bank 2 (`XGPIOC`) physical base.
pub const GPIO2_BASE: usize = GPIO0_BASE + 2 * GPIO_BANK_STRIDE;
/// DesignWare `DW_apb_gpio` bank 3 (`XGPIOD`) physical base.
pub const GPIO3_BASE: usize = GPIO0_BASE + 3 * GPIO_BANK_STRIDE;

/// 4-channel PWM controller block 0 (`PWM0..PWM3`) physical base.
pub const PWM0_BASE: usize = 0x0306_0000;
/// Active-domain 12-bit SAR ADC controller physical base.
pub const SARADC_BASE: usize = 0x030F_0000;

/// XuanTie C906 Platform-Level Interrupt Controller (`PLIC`) physical base.
pub const PLIC_BASE: usize = 0x7000_0000;
/// XuanTie C906 Core-Local Interruptor (`CLINT`) physical base.
pub const CLINT_BASE: usize = 0x7400_0000;

/// Sophgo/Cvitek inter-core AMP mailbox control register block physical base.
pub const MAILBOX_REG_BASE: usize = 0x0190_0000;
/// Sophgo/Cvitek inter-core AMP mailbox 8-slot message buffer physical base (`+0x400`).
pub const MAILBOX_REG_BUFF: usize = 0x0190_0400;
/// PLIC interrupt source number for mailbox doorbell targeting `C906_2ND` (`C906L`).
pub const MBOX_INT_C906_2ND: u32 = 61;

/// QEMU `riscv64` `virt` machine NS16550A `UART0` physical base.
pub const QEMU_UART0_BASE: usize = 0x1000_0000;
/// QEMU `riscv64` `virt` machine SiFive `CLINT` physical base.
pub const QEMU_CLINT_BASE: usize = 0x0200_0000;
/// QEMU `riscv64` `virt` machine SiFive `PLIC` physical base.
pub const QEMU_PLIC_BASE: usize = 0x0C00_0000;

/// Compute physical MMIO base address for `DW_apb_gpio` bank `0..4`.
#[inline]
pub const fn gpio_bank_base(bank: usize) -> usize {
    GPIO0_BASE + bank * GPIO_BANK_STRIDE
}
