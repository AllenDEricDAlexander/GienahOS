//! Typed instance access, pin and bus resource adapters, and network capabilities.

use gienah_hal::{
    AdcController, BluetoothModule, DeviceClass, DisplayModule, FlashStorage, GpioController,
    HalError, I2cBus, NetStack, PlugState, PwmController, SerialPort, SpiBus, SystemControl,
    WifiLinkState, WifiModule,
};
use gienah_kernel::{port, Timeout};

use super::registry::{device_by_index, find, take_driver, take_locked, Driver};
use super::{pins, DeviceHandle, DEFAULT_WAIT, DEVICE_SLOT_COUNT};
use crate::io::IoOptions;
use crate::resource::{self, Access, Owner, Resource};

fn primary(name: &str) -> Result<DeviceHandle, HalError> {
    find(name).ok_or(HalError::NotAttached)
}

macro_rules! accessor {
    ($compat:ident, $handled:ident, $request:ident, $name:literal, $variant:ident, $trait:ident) => {
        pub fn $request<R>(
            handle: DeviceHandle,
            options: IoOptions<'_>,
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            let mut guard = take_driver(handle, options, false, Access::Shared)?;
            let result = match guard.driver_mut() {
                Driver::$variant(driver) => f(&mut **driver),
                _ => Err(HalError::Unsupported),
            };
            result
        }
        pub fn $handled<R>(
            handle: DeviceHandle,
            timeout: Timeout,
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            $request(handle, IoOptions::new(Owner::GENERAL, timeout), f)
        }
        pub fn $compat<R>(
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            $handled(primary($name)?, DEFAULT_WAIT, f)
        }
    };
}

accessor!(
    with_spi,
    with_spi_handle,
    with_spi_request,
    "spi0",
    Spi,
    SpiBus
);
accessor!(
    with_wifi,
    with_wifi_handle,
    with_wifi_request,
    "wifi0",
    Wifi,
    WifiModule
);
accessor!(
    with_bluetooth,
    with_bluetooth_handle,
    with_bluetooth_request,
    "ble0",
    Bluetooth,
    BluetoothModule
);
accessor!(
    with_net,
    with_net_handle,
    with_net_request,
    "net0",
    Net,
    NetStack
);
accessor!(
    with_flash,
    with_flash_handle,
    with_flash_request,
    "flash0",
    Flash,
    FlashStorage
);
accessor!(
    with_sys_control,
    with_sys_control_handle,
    with_sys_control_request,
    "sys0",
    SysControl,
    SystemControl
);
accessor!(
    with_serial,
    with_serial_handle,
    with_serial_request,
    "uart0",
    Serial,
    SerialPort
);

/// Fault/boot console path. Never waits for a task mutex or takes a second
/// mutable UART borrow from a preempted writer. The caller runs with
/// interrupts masked while transmitting the final diagnostic.
pub(crate) fn with_console_emergency<R>(
    f: impl FnOnce(&mut dyn SerialPort) -> Result<R, HalError>,
) -> Result<R, HalError> {
    port::with_critical_section(|| {
        let handle = primary("uart0")?;
        let options = IoOptions::new(Owner::CONSOLE, Timeout::Immediate);
        let mut guard = take_locked(handle, options, false, Access::Shared, None)?;
        match guard.driver_mut() {
            Driver::Serial(driver) => f(&mut **driver),
            _ => Err(HalError::Unsupported),
        }
    })
}

struct I2c<'a> {
    driver: &'a mut dyn I2cBus,
    handle: DeviceHandle,
    owner: Owner,
}

impl I2c<'_> {
    fn address(&self, addr7: u8) -> Result<resource::Lease, HalError> {
        if addr7 > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        resource::claim(
            Resource::I2cAddress {
                bus: self.handle,
                addr7,
            },
            self.owner,
            Access::Exclusive,
        )
    }
}

impl I2cBus for I2c<'_> {
    fn write(&mut self, addr7: u8, bytes: &[u8]) -> Result<(), HalError> {
        let _lease = self.address(addr7)?;
        self.driver.write(addr7, bytes)
    }

    fn read(&mut self, addr7: u8, buffer: &mut [u8]) -> Result<(), HalError> {
        let _lease = self.address(addr7)?;
        self.driver.read(addr7, buffer)
    }

    fn write_read(&mut self, addr7: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), HalError> {
        let _lease = self.address(addr7)?;
        self.driver.write_read(addr7, wr, rd)
    }

    // A bus probe only emits an address+STOP. It is safe to discover
    // even an address already reserved by a driver.
    fn probe_address_result(&mut self, addr7: u8) -> Result<bool, HalError> {
        if addr7 > 0x7f {
            return Err(HalError::InvalidChannel);
        }
        self.driver.probe_address_result(addr7)
    }

    fn probe_address(&mut self, addr7: u8) -> bool {
        addr7 <= 0x7f && self.driver.probe_address(addr7)
    }
}

pub fn with_i2c_request<R>(
    handle: DeviceHandle,
    options: IoOptions<'_>,
    f: impl FnOnce(&mut dyn I2cBus) -> Result<R, HalError>,
) -> Result<R, HalError> {
    let mut guard = take_driver(handle, options, false, Access::Shared)?;
    match guard.driver_mut() {
        Driver::I2c(driver) => f(&mut I2c {
            driver: &mut **driver,
            handle,
            owner: options.owner,
        }),
        _ => Err(HalError::Unsupported),
    }
}

pub fn with_i2c_handle<R>(
    handle: DeviceHandle,
    timeout: Timeout,
    f: impl FnOnce(&mut dyn I2cBus) -> Result<R, HalError>,
) -> Result<R, HalError> {
    with_i2c_request(handle, IoOptions::new(Owner::GENERAL, timeout), f)
}

pub fn with_i2c<R>(f: impl FnOnce(&mut dyn I2cBus) -> Result<R, HalError>) -> Result<R, HalError> {
    with_i2c_handle(primary("i2c0")?, DEFAULT_WAIT, f)
}

macro_rules! pin_accessor {
    ($compat:ident, $owned:ident, $handled:ident, $request:ident, $name:literal, $variant:ident, $trait:ident, $proxy:ident, $owner:ident) => {
        pub fn $request<R>(
            handle: DeviceHandle,
            options: IoOptions<'_>,
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            let mut guard = take_driver(handle, options, false, Access::Shared)?;
            match guard.driver_mut() {
                Driver::$variant(driver) => {
                    f(&mut pins::$proxy::new(&mut **driver, handle, options.owner))
                }
                _ => Err(HalError::Unsupported),
            }
        }
        pub fn $handled<R>(
            handle: DeviceHandle,
            timeout: Timeout,
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            $request(handle, IoOptions::new(Owner::$owner, timeout), f)
        }
        pub fn $owned<R>(
            owner: Owner,
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            $request(primary($name)?, IoOptions::new(owner, DEFAULT_WAIT), f)
        }
        pub fn $compat<R>(
            f: impl FnOnce(&mut dyn $trait) -> Result<R, HalError>,
        ) -> Result<R, HalError> {
            $owned(Owner::$owner, f)
        }
    };
}
pin_accessor!(
    with_gpio,
    with_gpio_owned,
    with_gpio_handle,
    with_gpio_request,
    "gpio0",
    Gpio,
    GpioController,
    Gpio,
    GPIO
);
pin_accessor!(
    with_pwm,
    with_pwm_owned,
    with_pwm_handle,
    with_pwm_request,
    "pwm0",
    Pwm,
    PwmController,
    Pwm,
    PWM
);
pin_accessor!(
    with_adc,
    with_adc_owned,
    with_adc_handle,
    with_adc_request,
    "adc0",
    Adc,
    AdcController,
    Adc,
    ADC
);

pub fn with_display_request<R>(
    handle: DeviceHandle,
    options: IoOptions<'_>,
    f: impl FnOnce(&mut dyn DisplayModule) -> Result<R, HalError>,
) -> Result<R, HalError> {
    let mut guard = take_driver(handle, options, false, Access::Shared)?;
    match guard.driver_mut() {
        Driver::Display(d) => {
            let result = f(&mut **d);
            if matches!(
                result,
                Err(HalError::BusNack | HalError::NotAttached | HalError::StaleHandle)
            ) {
                guard.set_state(PlugState::Offline);
            }
            result
        }
        _ => Err(HalError::Unsupported),
    }
}
pub fn with_display_handle<R>(
    handle: DeviceHandle,
    timeout: Timeout,
    f: impl FnOnce(&mut dyn DisplayModule) -> Result<R, HalError>,
) -> Result<R, HalError> {
    with_display_request(handle, IoOptions::new(Owner::GENERAL, timeout), f)
}
pub fn with_display<R>(
    f: impl FnOnce(&mut dyn DisplayModule) -> Result<R, HalError>,
) -> Result<R, HalError> {
    with_display_handle(primary("disp0")?, DEFAULT_WAIT, f)
}

/// Legacy Wi-Fi modules and integrated NetStack radios share a capability.
/// Prefer an online WifiModule, then fall back to an online NetStack.
fn wifi_interface() -> Result<(DeviceHandle, DeviceClass), HalError> {
    let mut stack = None;
    for index in 0..DEVICE_SLOT_COUNT {
        if let Some(d) = device_by_index(index) {
            if d.state != PlugState::Online {
                continue;
            }
            match d.class {
                DeviceClass::Wifi => return Ok((d.handle, d.class)),
                DeviceClass::NetStack if stack.is_none() => {
                    stack = Some((d.handle, d.class));
                }
                _ => {}
            }
        }
    }
    stack.ok_or(HalError::NotAttached)
}

pub fn wifi_status() -> Result<(&'static str, WifiLinkState), HalError> {
    let (handle, class) = wifi_interface()?;
    if class == DeviceClass::Wifi {
        with_wifi_handle(handle, DEFAULT_WAIT, |w| {
            Ok((w.driver_name(), w.link_state()))
        })
    } else {
        with_net_handle(handle, DEFAULT_WAIT, |net| {
            let station = net.station_status();
            let state = if station.connected {
                WifiLinkState::Connected { ip: station.ip }
            } else {
                WifiLinkState::Disconnected
            };
            Ok((net.driver_name(), state))
        })
    }
}

pub fn wifi_connect(ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
    let (handle, class) = wifi_interface()?;
    if class == DeviceClass::Wifi {
        with_wifi_handle(handle, DEFAULT_WAIT, |w| w.connect_ap(ssid, password))
    } else {
        with_net_handle(handle, DEFAULT_WAIT, |n| n.connect_ap(ssid, password))
    }
}

pub fn wifi_disconnect() -> Result<(), HalError> {
    let (handle, class) = wifi_interface()?;
    if class == DeviceClass::Wifi {
        with_wifi_handle(handle, DEFAULT_WAIT, |w| w.disconnect_ap())
    } else {
        with_net_handle(handle, DEFAULT_WAIT, |n| n.disconnect_ap())
    }
}
