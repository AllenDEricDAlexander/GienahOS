//! STM32F103C8 YB-BST01 direct-boot firmware and QEMU replay target.
#![no_std]
#![no_main]

mod boot;
#[cfg(not(feature = "qemu"))]
mod bsp;
#[cfg(not(feature = "qemu"))]
mod dmp;
mod imu_feed;
#[cfg(not(feature = "qemu"))]
mod motor;
#[cfg(not(feature = "qemu"))]
mod phase;
#[cfg(feature = "qemu")]
mod qemu;

use cortex_m_rt::{entry, exception, ExceptionFrame};
use gienah_kernel::SystemHeapProxy;
#[cfg(not(feature = "qemu"))]
use gienah_kernel::TaskId;
#[cfg(not(feature = "qemu"))]
use gienah_stm32f1_hal::{stm32f1xx_hal::pac::interrupt, BufferedUart3};
// Link the PAC's interrupt vector table even for the virtual board.
#[cfg(feature = "qemu")]
use gienah_stm32f1_hal as _;

#[global_allocator]
static ALLOCATOR: SystemHeapProxy = SystemHeapProxy;

#[entry]
fn main() -> ! {
    #[cfg(feature = "qemu")]
    qemu::run();
    #[cfg(not(feature = "qemu"))]
    bsp::run()
}

#[cfg(not(feature = "qemu"))]
#[interrupt]
fn USART3() {
    BufferedUart3::on_interrupt();
}

#[cfg(not(feature = "qemu"))]
#[interrupt]
fn TIM1_UP() {
    motor::deadline_interrupt();
}

#[cfg(not(feature = "qemu"))]
#[interrupt]
fn EXTI9_5() {
    phase::on_interrupt();
}

fn fatal_stop() -> ! {
    #[cfg(not(feature = "qemu"))]
    motor::emergency_stop();
    // Do not return to interrupted code or service the watchdog. Reset
    // starts with the app disarmed and the bridge outputs inactive.
    cortex_m::interrupt::disable();
    loop {
        cortex_m::asm::wfi();
    }
}

#[cfg(not(feature = "qemu"))]
pub(crate) fn stack_overflow(_task: TaskId, _name: &'static str) {
    fatal_stop()
}

#[exception]
unsafe fn HardFault(_: &ExceptionFrame) -> ! {
    fatal_stop()
}

#[exception]
unsafe fn DefaultHandler(_: i16) {
    fatal_stop()
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    fatal_stop()
}
