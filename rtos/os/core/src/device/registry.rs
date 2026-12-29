//! Fixed-capacity device registry, lifecycle and operation guards.

use core::cell::UnsafeCell;

use gienah_hal::{
    AdcController, BluetoothModule, DeviceClass, DisplayModule, FlashStorage, GpioController,
    HalError, I2cBus, NetStack, PlugState, PwmController, SerialPort, SpiBus, SystemControl,
    WifiLinkState, WifiModule,
};
use gienah_kernel::{port, MutexGuard, Timeout};
#[cfg(not(feature = "sdk-hosted"))]
use gienah_kernel::{KernelError, Mutex};

use super::{
    pins, Capability, DeviceDescriptor, DeviceHandle, DEFAULT_WAIT, DEVICE_SLOT_COUNT,
    MAX_GENERATION,
};
use crate::io::IoOptions;
use crate::resource::{self, Access, Owner, Resource};

pub(super) enum Driver {
    Gpio(&'static mut (dyn GpioController + Send)),
    Pwm(&'static mut (dyn PwmController + Send)),
    Adc(&'static mut (dyn AdcController + Send)),
    I2c(&'static mut (dyn I2cBus + Send)),
    Spi(&'static mut (dyn SpiBus + Send)),
    Display(&'static mut (dyn DisplayModule + Send)),
    Wifi(&'static mut (dyn WifiModule + Send)),
    Bluetooth(&'static mut (dyn BluetoothModule + Send)),
    Net(&'static mut (dyn NetStack + Send)),
    Flash(&'static mut (dyn FlashStorage + Send)),
    Serial(&'static mut (dyn SerialPort + Send)),
    SysControl(&'static mut (dyn SystemControl + Send)),
}

struct Entry {
    generation: u32,
    name: &'static str,
    class: DeviceClass,
    driver_name: &'static str,
    state: PlugState,
    busy: bool,
    driver: Option<Driver>,
}

impl Entry {
    const fn empty() -> Self {
        Self {
            generation: 0,
            name: "",
            class: DeviceClass::Gpio,
            driver_name: "",
            state: PlugState::Unmounted,
            busy: false,
            driver: None,
        }
    }

    fn descriptor(&self, index: usize) -> Option<DeviceDescriptor> {
        if self.state == PlugState::Unmounted {
            return None;
        }
        Some(DeviceDescriptor {
            handle: DeviceHandle::new(index, self.generation),
            slot_name: self.name,
            class: self.class,
            driver_name: self.driver_name,
            state: self.state,
            busy: self.busy,
        })
    }
}

struct Registry(UnsafeCell<[Entry; DEVICE_SLOT_COUNT]>);
// All accesses to registry storage are confined to a critical section;
// driver's mutable borrow is transferred into a private operation guard.
unsafe impl Sync for Registry {}

static REGISTRY: Registry = Registry(UnsafeCell::new(
    [const { Entry::empty() }; DEVICE_SLOT_COUNT],
));
#[cfg(not(feature = "sdk-hosted"))]
static LOCKS: [Mutex<()>; DEVICE_SLOT_COUNT] = [const { Mutex::new(()) }; DEVICE_SLOT_COUNT];

fn register(
    name: &'static str,
    class: DeviceClass,
    driver_name: &'static str,
    state: PlugState,
    driver: Driver,
) -> Result<DeviceHandle, HalError> {
    insert_driver(name, class, driver_name, state, &mut Some(driver))
}

fn insert_driver(
    name: &'static str,
    class: DeviceClass,
    driver_name: &'static str,
    state: PlugState,
    driver: &mut Option<Driver>,
) -> Result<DeviceHandle, HalError> {
    if driver.is_none() {
        return Err(HalError::NotAttached);
    }
    if name.is_empty() || name.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(HalError::InvalidChannel);
    }
    port::with_critical_section(|| unsafe {
        let entries = &mut *REGISTRY.0.get();
        if entries
            .iter()
            .any(|e| (e.state != PlugState::Unmounted || e.busy) && e.name == name)
        {
            return Err(HalError::Busy);
        }
        let (index, entry) = entries
            .iter_mut()
            .enumerate()
            .find(|(_, e)| {
                e.state == PlugState::Unmounted && !e.busy && e.generation != MAX_GENERATION
            })
            .ok_or(HalError::NoCapacity)?;

        entry.generation += 1;
        entry.name = name;
        entry.class = class;
        entry.driver_name = driver_name;
        entry.state = state;
        entry.driver = driver.take();
        Ok(DeviceHandle::new(index, entry.generation))
    })
}

fn checked_entry(
    entries: &mut [Entry; DEVICE_SLOT_COUNT],
    handle: DeviceHandle,
) -> Result<&mut Entry, HalError> {
    let entry = entries
        .get_mut(handle.slot_index())
        .ok_or(HalError::StaleHandle)?;
    if entry.state == PlugState::Unmounted || entry.generation != handle.generation() {
        Err(HalError::StaleHandle)
    } else {
        Ok(entry)
    }
}

/// Return the device registered under a specific name, including offline devices.
pub fn find(name: &str) -> Option<DeviceHandle> {
    port::with_critical_section(|| unsafe {
        (*REGISTRY.0.get()).iter().enumerate().find_map(|(i, e)| {
            if e.name == name {
                e.descriptor(i).map(|d| d.handle)
            } else {
                None
            }
        })
    })
}

/// Scan registered online devices for the first matching capability.
pub fn find_online(capability: Capability) -> Option<DeviceHandle> {
    port::with_critical_section(|| unsafe {
        (*REGISTRY.0.get()).iter().enumerate().find_map(|(i, e)| {
            e.descriptor(i)
                .filter(|d| d.state == PlugState::Online && d.supports(capability))
                .map(|d| d.handle)
        })
    })
}

/// A registry index is an enumeration cursor, not a persistent handle.
pub fn device_by_index(index: usize) -> Option<DeviceDescriptor> {
    port::with_critical_section(|| unsafe {
        (*REGISTRY.0.get())
            .get(index)
            .and_then(|entry| entry.descriptor(index))
    })
}

pub fn describe(handle: DeviceHandle) -> Result<DeviceDescriptor, HalError> {
    port::with_critical_section(|| unsafe {
        let entry = checked_entry(&mut *REGISTRY.0.get(), handle)?;
        entry
            .descriptor(handle.slot_index())
            .ok_or(HalError::StaleHandle)
    })
}

/// Snapshot includes empty slots as None. Use streaming device_by_index on small stacks.
pub fn snapshot_devices() -> [Option<DeviceDescriptor>; DEVICE_SLOT_COUNT] {
    core::array::from_fn(device_by_index)
}

/// Retain a shared or exclusive claim across several serialized operations.
pub struct DeviceLease {
    handle: DeviceHandle,
    owner: Owner,
    _lease: resource::Lease,
}

impl DeviceLease {
    pub const fn handle(&self) -> DeviceHandle {
        self.handle
    }
    pub const fn options(&self, timeout: Timeout) -> IoOptions<'_> {
        IoOptions::new(self.owner, timeout)
    }
}

pub fn lease(handle: DeviceHandle, owner: Owner, access: Access) -> Result<DeviceLease, HalError> {
    port::with_critical_section(|| unsafe {
        let entry = checked_entry(&mut *REGISTRY.0.get(), handle)?;
        if entry.state != PlugState::Online {
            return Err(HalError::NotAttached);
        }
        let claim = resource::claim(Resource::Device(handle), owner, access)?;
        Ok(DeviceLease {
            handle,
            owner,
            _lease: claim,
        })
    })
}

#[cfg(not(feature = "sdk-hosted"))]
fn map_lock_error(err: KernelError) -> HalError {
    match err {
        KernelError::Timeout => HalError::Timeout,
        KernelError::WouldBlock => HalError::Busy,
        _ => HalError::Unsupported,
    }
}

// No blocking mutex is available before the scheduler starts or in SDK-hosted
// callbacks. The same busy/transfer protocol still serializes those callers.
#[cfg(not(feature = "sdk-hosted"))]
fn lock_slot(
    index: usize,
    options: IoOptions<'_>,
) -> Result<Option<MutexGuard<'static, ()>>, HalError> {
    options.check_cancel()?;
    if port::in_interrupt() {
        return Err(HalError::Unsupported);
    }
    if !port::interrupts_enabled() || gienah_kernel::current_task_id().is_none() {
        return Ok(None);
    }
    let lock = LOCKS.get(index).ok_or(HalError::StaleHandle)?;
    if options.cancel.is_none() {
        return lock.lock(options.timeout).map(Some).map_err(map_lock_error);
    }
    let start = gienah_kernel::tick_count();
    loop {
        options.check_cancel()?;
        let wait = match options.timeout {
            Timeout::Immediate | Timeout::Ticks(0) => Timeout::Immediate,
            Timeout::Never => Timeout::Ticks(10),
            Timeout::Ticks(ticks) => {
                let elapsed = gienah_kernel::tick_count().wrapping_sub(start);
                if elapsed >= ticks {
                    return Err(HalError::Timeout);
                }
                Timeout::Ticks((ticks - elapsed).min(10))
            }
        };
        match lock.lock(wait) {
            Ok(guard) => {
                options.check_cancel()?;
                return Ok(Some(guard));
            }
            Err(KernelError::Timeout) if wait != Timeout::Immediate => {}
            Err(error) => return Err(map_lock_error(error)),
        }
    }
}

#[cfg(feature = "sdk-hosted")]
fn lock_slot(
    _index: usize,
    options: IoOptions<'_>,
) -> Result<Option<MutexGuard<'static, ()>>, HalError> {
    options.check_cancel()?;
    if port::in_interrupt() {
        Err(HalError::Unsupported)
    } else {
        Ok(None)
    }
}

pub(super) struct DriverGuard {
    handle: DeviceHandle,
    driver: Option<Driver>,
    _claim: resource::Lease,
    _lock: Option<MutexGuard<'static, ()>>,
}

impl DriverGuard {
    pub(super) fn driver_mut(&mut self) -> &mut Driver {
        // Every live operation guard owns exactly one driver.
        self.driver.as_mut().unwrap()
    }

    pub(super) fn set_state(&self, state: PlugState) {
        port::with_critical_section(|| unsafe {
            (*REGISTRY.0.get())[self.handle.slot_index()].state = state;
        });
    }
}

impl Drop for DriverGuard {
    fn drop(&mut self) {
        port::with_critical_section(|| unsafe {
            let entry = &mut (*REGISTRY.0.get())[self.handle.slot_index()];
            entry.driver = self.driver.take();
            entry.busy = false;
        });
        // Ownership and the task mutex are released after the driver returns.
    }
}

pub(super) fn take_driver(
    handle: DeviceHandle,
    options: IoOptions<'_>,
    allow_offline: bool,
    access: Access,
) -> Result<DriverGuard, HalError> {
    // Early validation avoids waiting behind a different device in a reused slot.
    describe(handle)?;
    let lock = lock_slot(handle.slot_index(), options)?;
    take_locked(handle, options, allow_offline, access, lock)
}

pub(super) fn take_locked(
    handle: DeviceHandle,
    options: IoOptions<'_>,
    allow_offline: bool,
    access: Access,
    lock: Option<MutexGuard<'static, ()>>,
) -> Result<DriverGuard, HalError> {
    options.check_cancel()?;
    let (driver, claim) = port::with_critical_section(|| unsafe {
        let entry = checked_entry(&mut *REGISTRY.0.get(), handle)?;
        if !allow_offline && entry.state != PlugState::Online {
            return Err(HalError::NotAttached);
        }
        if entry.busy {
            return Err(HalError::Busy);
        }
        let claim = resource::claim(Resource::Device(handle), options.owner, access)?;
        let driver = entry.driver.take().ok_or(HalError::NotAttached)?;
        entry.busy = true;
        Ok((driver, claim))
    })?;
    Ok(DriverGuard {
        handle,
        driver: Some(driver),
        _claim: claim,
        _lock: lock,
    })
}

macro_rules! register_controller {
    ($named:ident, $compat:ident, $name:literal, $class:ident, $variant:ident, $trait:ident) => {
        pub fn $named(
            name: &'static str,
            driver_name: &'static str,
            dev: &'static mut (dyn $trait + Send),
        ) -> Result<DeviceHandle, HalError> {
            register(
                name,
                DeviceClass::$class,
                driver_name,
                PlugState::Online,
                Driver::$variant(dev),
            )
        }
        /// Legacy board-init helper. For runtime registration use the fallible named API.
        pub fn $compat(driver_name: &'static str, dev: &'static mut (dyn $trait + Send)) {
            $named($name, driver_name, dev).expect("duplicate device or device table exhausted");
        }
    };
}
register_controller!(
    register_gpio_named,
    register_gpio,
    "gpio0",
    Gpio,
    Gpio,
    GpioController
);
register_controller!(
    register_pwm_named,
    register_pwm,
    "pwm0",
    Pwm,
    Pwm,
    PwmController
);
register_controller!(
    register_adc_named,
    register_adc,
    "adc0",
    Adc,
    Adc,
    AdcController
);
register_controller!(
    register_i2c_named,
    register_i2c,
    "i2c0",
    I2cBus,
    I2c,
    I2cBus
);
register_controller!(
    register_spi_named,
    register_spi,
    "spi0",
    SpiBus,
    Spi,
    SpiBus
);
register_controller!(
    register_serial_named,
    register_serial,
    "uart0",
    Serial,
    Serial,
    SerialPort
);

macro_rules! register_named_driver {
    ($named:ident, $compat:ident, $name:literal, $class:ident, $state:ident, $variant:ident, $trait:ident) => {
        pub fn $named(
            name: &'static str,
            dev: &'static mut (dyn $trait + Send),
        ) -> Result<DeviceHandle, HalError> {
            register(
                name,
                DeviceClass::$class,
                dev.driver_name(),
                PlugState::$state,
                Driver::$variant(dev),
            )
        }
        pub fn $compat(dev: &'static mut (dyn $trait + Send)) {
            $named($name, dev).expect("duplicate device or device table exhausted");
        }
    };
}
register_named_driver!(
    register_display_named,
    register_display,
    "disp0",
    Display,
    Offline,
    Display,
    DisplayModule
);
register_named_driver!(
    register_wifi_named,
    register_wifi,
    "wifi0",
    Wifi,
    Offline,
    Wifi,
    WifiModule
);
register_named_driver!(
    register_bluetooth_named,
    register_bluetooth,
    "ble0",
    Bluetooth,
    Offline,
    Bluetooth,
    BluetoothModule
);
register_named_driver!(
    register_net_named,
    register_net,
    "net0",
    NetStack,
    Offline,
    Net,
    NetStack
);
register_named_driver!(
    register_flash_named,
    register_flash,
    "flash0",
    Flash,
    Online,
    Flash,
    FlashStorage
);

pub fn register_sys_control_named(
    name: &'static str,
    dev: &'static mut (dyn SystemControl + Send),
) -> Result<DeviceHandle, HalError> {
    register(
        name,
        DeviceClass::SystemControl,
        "soc-sysctrl",
        PlugState::Online,
        Driver::SysControl(dev),
    )
}
pub fn register_sys_control(dev: &'static mut (dyn SystemControl + Send)) {
    register_sys_control_named("sys0", dev).expect("duplicate device or device table exhausted");
}

/// Probe one mounted device. Offline devices remain registered and can recover.
pub fn probe(handle: DeviceHandle, timeout: Timeout) -> Result<PlugState, HalError> {
    probe_request(handle, IoOptions::new(Owner::GENERAL, timeout))
}

pub fn probe_request(handle: DeviceHandle, options: IoOptions<'_>) -> Result<PlugState, HalError> {
    let mut guard = take_driver(handle, options, true, Access::Shared)?;
    let online = match guard.driver_mut() {
        Driver::Display(d) => d.probe(),
        Driver::Wifi(d) => d.probe(),
        Driver::Bluetooth(d) => d.probe(),
        Driver::Net(d) => d.probe(),
        _ => true,
    };
    let state = if online {
        PlugState::Online
    } else {
        PlugState::Offline
    };
    guard.set_state(state);
    Ok(state)
}

fn primary_state(name: &str) -> PlugState {
    find(name)
        .and_then(|h| describe(h).ok())
        .map(|d| d.state)
        .unwrap_or(PlugState::Unmounted)
}

fn probe_primary(name: &str) -> PlugState {
    match find(name) {
        None => PlugState::Unmounted,
        Some(handle) => probe(handle, DEFAULT_WAIT).unwrap_or_else(|_| primary_state(name)),
    }
}

pub fn probe_display() -> PlugState {
    probe_primary("disp0")
}
pub fn probe_wifi() -> PlugState {
    probe_primary("wifi0")
}
pub fn probe_bluetooth() -> PlugState {
    probe_primary("ble0")
}
pub fn probe_net() -> PlugState {
    probe_primary("net0")
}

pub fn probe_all() -> (PlugState, PlugState, PlugState) {
    for i in 0..DEVICE_SLOT_COUNT {
        if let Some(d) = device_by_index(i) {
            if matches!(
                d.class,
                DeviceClass::Display
                    | DeviceClass::Wifi
                    | DeviceClass::Bluetooth
                    | DeviceClass::NetStack
            ) {
                let _ = probe(d.handle, DEFAULT_WAIT);
            }
        }
    }
    (
        primary_state("disp0"),
        primary_state("wifi0"),
        primary_state("ble0"),
    )
}

/// Ownership of a deregistered static driver. The board can mount it again
/// without manufacturing another mutable reference to the driver's storage.
pub struct DetachedDevice {
    descriptor: DeviceDescriptor,
    driver: Option<Driver>,
}

impl DetachedDevice {
    pub fn remount(&mut self, name: &'static str) -> Result<DeviceHandle, HalError> {
        let d = self.descriptor;
        let state = if matches!(
            d.class,
            DeviceClass::Display
                | DeviceClass::Wifi
                | DeviceClass::Bluetooth
                | DeviceClass::NetStack
        ) {
            PlugState::Offline
        } else {
            PlugState::Online
        };
        insert_driver(name, d.class, d.driver_name, state, &mut self.driver)
    }
}

/// Deregister an instance when it has no conflicting leases, dependents or
/// active use. On failure the mounted driver remains accessible.
pub fn unregister(handle: DeviceHandle, timeout: Timeout) -> Result<DetachedDevice, HalError> {
    let mut guard = take_driver(
        handle,
        IoOptions::new(Owner::DETACH, timeout),
        true,
        Access::Exclusive,
    )?;
    let descriptor = describe(handle)?;
    match guard.driver_mut() {
        Driver::Display(driver) => driver.on_detach(),
        Driver::I2c(_) if resource::has_i2c_dependents(handle) => return Err(HalError::Busy),
        Driver::Pwm(driver) => pins::disable_all(handle, &mut **driver)?,
        Driver::Wifi(driver) if descriptor.state == PlugState::Online => {
            if matches!(driver.link_state(), WifiLinkState::Connected { .. }) {
                driver.disconnect_ap()?;
            }
        }
        Driver::Bluetooth(driver) if descriptor.state == PlugState::Online => {
            if driver.state() != gienah_hal::BleState::Idle {
                driver.set_advertising("", false)?;
            }
        }
        Driver::Net(driver) if descriptor.state == PlugState::Online => {
            if (0..gienah_hal::MAX_NET_SOCKETS as u8).any(|sock| driver.tcp_is_connected(sock)) {
                return Err(HalError::Busy);
            }
            if driver.station_status().connected {
                driver.disconnect_ap()?;
            }
        }
        _ => {}
    }
    let driver = guard.driver.take().ok_or(HalError::NotAttached)?;
    guard.set_state(PlugState::Unmounted);
    Ok(DetachedDevice {
        descriptor,
        driver: Some(driver),
    })
}

/// Remove the device from the registry. Use unregister if the driver must be
/// mounted again later. Its old handle is invalid in either case.
pub fn detach(handle: DeviceHandle, timeout: Timeout) -> Result<(), HalError> {
    unregister(handle, timeout).map(drop)
}

pub fn detach_named(name: &str, timeout: Timeout) -> Result<(), HalError> {
    detach(find(name).ok_or(HalError::NotAttached)?, timeout)
}

pub fn detach_display() -> Result<(), HalError> {
    detach_named("disp0", DEFAULT_WAIT)
}
pub fn detach_wifi() -> Result<(), HalError> {
    detach_named("wifi0", DEFAULT_WAIT)
}
pub fn detach_bluetooth() -> Result<(), HalError> {
    detach_named("ble0", DEFAULT_WAIT)
}

#[cfg(all(feature = "test-hooks", not(target_os = "none")))]
#[doc(hidden)]
pub fn reset_for_test() {
    // Tests invoke reset with all operations quiesced. Drop retained driver
    // claims before clearing table entries.
    pins::reset_for_test();
    for index in 0..DEVICE_SLOT_COUNT {
        let driver = port::with_critical_section(|| unsafe {
            let entry = &mut (*REGISTRY.0.get())[index];
            assert!(!entry.busy, "test reset requires quiescent devices");
            let driver = entry.driver.take();
            let generation = entry.generation;
            *entry = Entry::empty();
            entry.generation = generation;
            driver
        });
        if let Some(Driver::Display(display)) = driver {
            display.on_detach();
        }
    }
    resource::reset_for_test();
}
