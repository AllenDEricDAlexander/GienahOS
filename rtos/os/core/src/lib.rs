//! Resource management for the RTOS, independent of products, peripheral
//! drivers, network protocols, the diagnostic shell and simulated devices.
#![cfg_attr(not(test), no_std)]

pub mod cell;
pub mod console;
pub mod device;
pub mod event_group;
#[cfg(feature = "fs")]
pub mod fs;
pub mod io;
pub mod memory;
pub mod periodic;
pub mod power;
pub mod resource;
pub mod storage;
pub mod timer;
pub mod watchdog;

pub use event_group::{EventGroup, EventWaitMode};
pub use gienah_hal as hal;
pub use gienah_kernel as kernel;
pub use gienah_kernel::notification;
pub use timer::{TimerId, TimerMode};

pub mod prelude {
    pub use crate::event_group::{EventGroup, EventWaitMode};
    pub use crate::notification;
    pub use crate::periodic::{PeriodicSchedule, PeriodicTask};
    pub use crate::timer::{TimerId, TimerMode};
    pub use crate::{kerror, kinfo, kprint, kprintln, kwarn};
    pub use gienah_hal::{
        ActiveHighLed, ActiveLowLed, AdcController, BleState, BluetoothModule, ClockInfo,
        DeviceClass, DisplayModule, GpioController, HalError, I2cBus, InputPin, Led, OpenDrainPin,
        OutputPin, PinMode, PlugState, PwmController, SerialPort, SerialRead, SerialWrite, SoftI2c,
        SoftSpi, SpiBus, StatefulOutputPin, Watchdog, WifiLinkState, WifiModule,
    };
    pub use gienah_kernel::{
        context_switch_count, current_task_id, delay_ms, delay_ticks, delay_until, list_tasks,
        spawn_static, start_scheduler, task_info, task_is_alive, tick_count, yield_now,
        BinarySemaphore, CountingSemaphore, KernelError, Mutex, Priority, Queue, SystemHeapProxy,
        TaskId, TaskInfo, TaskState, Timeout, SYSTEM_HEAP,
    };
    #[cfg(feature = "alloc")]
    pub use gienah_kernel::{spawn, spawn_closure};
}

pub fn init(
    board_name: &'static str,
    arch_name: &'static str,
    cpu_hz: u32,
    console_port: &'static mut (dyn gienah_hal::SerialPort + Send),
) {
    gienah_kernel::SYSTEM_HEAP.init();
    timer::init_service();
    power::init();
    console::attach(console_port);
    #[cfg(feature = "fs")]
    if let Err(e) = fs::with(fs::Volume::mount_default) {
        kwarn!("File volume unavailable: {:?}", e);
    }

    kprintln!("\n============================================================");
    kprintln!("  GienahOS v0.3.0 | Embedded RTOS");
    kprintln!(
        "  Board: {} | Arch: {} @ {} MHz",
        board_name,
        arch_name,
        cpu_hz / 1_000_000
    );
    kprintln!("  RTOS tick: {} Hz", gienah_kernel::config::TICK_RATE_HZ);
    kprintln!("============================================================");
}
