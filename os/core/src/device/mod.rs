//! Device registry for statically linked, single-core RTOS firmware.
//!
//! Each mounted driver occupies one slot and has an independent task mutex.
//! Metadata is accessed only in short critical sections. A driver is temporarily
//! moved out of the registry while a callback executes, so probes, registration
//! and metadata lookups never alias a mutable driver reference.

use gienah_hal::{DeviceClass, PlugState};
use gienah_kernel::Timeout;

mod access;
mod pins;
mod registry;

pub use access::*;
pub use registry::*;

// At most eleven device instances are mounted by the current full MCU
// configurations. One additional slot covers a second bus or peripheral.
// Host tests have extra capacity to exercise multi-instance registration.
#[cfg(target_os = "none")]
pub const DEVICE_SLOT_COUNT: usize = 12;
#[cfg(not(target_os = "none"))]
pub const DEVICE_SLOT_COUNT: usize = 16;
const MAX_GENERATION: u32 = 0x00ff_ffff;
const DEFAULT_WAIT: Timeout = Timeout::from_ms(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceHandle(u32);

impl DeviceHandle {
    const fn new(index: usize, generation: u32) -> Self {
        Self((generation << 8) | index as u32)
    }
    pub const fn slot_index(self) -> usize {
        self.0 as u8 as usize
    }
    pub const fn generation(self) -> u32 {
        self.0 >> 8
    }
}

/// Which services can be used on the device. NetStack devices offer both
/// TCP sockets and Wi-Fi link management with the current HAL contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Gpio,
    Pwm,
    Adc,
    I2c,
    Spi,
    Wifi,
    Bluetooth,
    Display,
    Tcp,
    Flash,
    Serial,
    SystemControl,
}

#[derive(Debug, Clone, Copy)]
pub struct DeviceDescriptor {
    pub handle: DeviceHandle,
    pub slot_name: &'static str,
    pub class: DeviceClass,
    pub driver_name: &'static str,
    pub state: PlugState,
    pub busy: bool,
}

impl DeviceDescriptor {
    pub const fn supports(self, capability: Capability) -> bool {
        matches!(
            (self.class, capability),
            (DeviceClass::Gpio, Capability::Gpio)
                | (DeviceClass::Pwm, Capability::Pwm)
                | (DeviceClass::Adc, Capability::Adc)
                | (DeviceClass::I2cBus, Capability::I2c)
                | (DeviceClass::SpiBus, Capability::Spi)
                | (DeviceClass::Wifi | DeviceClass::NetStack, Capability::Wifi)
                | (DeviceClass::Bluetooth, Capability::Bluetooth)
                | (DeviceClass::Display, Capability::Display)
                | (DeviceClass::NetStack, Capability::Tcp)
                | (DeviceClass::Flash, Capability::Flash)
                | (DeviceClass::Serial, Capability::Serial)
                | (DeviceClass::SystemControl, Capability::SystemControl)
        )
    }
}
