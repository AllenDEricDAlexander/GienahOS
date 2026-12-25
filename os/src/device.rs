//! Runtime Pluggable Device & Capability Manager (`gienah_os::device`).
//!
//! Manages both **onboard IO controllers** (`gpio0`, `pwm0`, `adc0`, `i2c0`, `spi0`) and
//! **optional hot-pluggable expansion peripherals** (`disp0`, `wifi0`, `ble0`):
//! - Boards may mount any subset of peripherals (or none at all!).
//! - [`probe_all`] dynamically probes mounted expansion drivers on the bus: responsive hardware
//!   transitions to [`PlugState::Online`], while unplugged/absent hardware becomes [`PlugState::Offline`]
//!   without crashing or blocking boot.
//! - Calling `with_display` / `with_wifi` / `with_bluetooth` when a module is unmounted or offline
//!   returns `Err(HalError::NotAttached)`, enabling graceful degradation across diverse hardware SKUs.

use core::cell::UnsafeCell;

use gienah_hal::{
    AdcController, BluetoothModule, DeviceClass, DisplayModule, FlashStorage, GpioController,
    HalError, I2cBus, NetStack, PlugState, PwmController, SpiBus, SystemControl, WifiModule,
};
use gienah_kernel::{port, Mutex, Timeout};

/// Diagnostic snapshot of a managed device slot (`dev list`).
#[derive(Debug, Clone, Copy)]
pub struct DeviceDescriptor {
    pub slot_name: &'static str,
    pub class: DeviceClass,
    pub driver_name: &'static str,
    pub state: PlugState,
}

struct ManagedSlot<T: ?Sized + 'static> {
    driver_name: &'static str,
    state: PlugState,
    dev: Option<&'static mut T>,
}

impl<T: ?Sized + 'static> ManagedSlot<T> {
    fn clear(&mut self) {
        self.driver_name = "-";
        self.state = PlugState::Unmounted;
        self.dev = None;
    }
}

macro_rules! empty_sync_slot {
    () => {
        SyncSlot(UnsafeCell::new(ManagedSlot {
            driver_name: "-",
            state: PlugState::Unmounted,
            dev: None,
        }))
    };
}

struct SyncSlot<T: ?Sized + 'static>(UnsafeCell<ManagedSlot<T>>);
unsafe impl<T: ?Sized + Send + 'static> Sync for SyncSlot<T> {}

// Onboard IO & Bus Slots
static GPIO_SLOT: SyncSlot<dyn GpioController + Send> = empty_sync_slot!();
static PWM_SLOT: SyncSlot<dyn PwmController + Send> = empty_sync_slot!();
static ADC_SLOT: SyncSlot<dyn AdcController + Send> = empty_sync_slot!();
static I2C_SLOT: SyncSlot<dyn I2cBus + Send> = empty_sync_slot!();
static SPI_SLOT: SyncSlot<dyn SpiBus + Send> = empty_sync_slot!();

// Hot-Pluggable Expansion Peripheral Slots
static DISP_SLOT: SyncSlot<dyn DisplayModule + Send> = empty_sync_slot!();
static WIFI_SLOT: SyncSlot<dyn WifiModule + Send> = empty_sync_slot!();
static BLE_SLOT: SyncSlot<dyn BluetoothModule + Send> = empty_sync_slot!();
static NET_SLOT: SyncSlot<dyn NetStack + Send> = empty_sync_slot!();
static FLASH_SLOT: SyncSlot<dyn FlashStorage + Send> = empty_sync_slot!();
static SYS_SLOT: SyncSlot<dyn SystemControl + Send> = empty_sync_slot!();

// Per-subsystem Priority-Inheriting Mutexes (Lock hierarchy: Expansion -> Bus)
static GPIO_LOCK: Mutex<()> = Mutex::new(());
static PWM_LOCK: Mutex<()> = Mutex::new(());
static ADC_LOCK: Mutex<()> = Mutex::new(());
static I2C_LOCK: Mutex<()> = Mutex::new(());
static SPI_LOCK: Mutex<()> = Mutex::new(());
static DISP_LOCK: Mutex<()> = Mutex::new(());
static WIFI_LOCK: Mutex<()> = Mutex::new(());
static BLE_LOCK: Mutex<()> = Mutex::new(());
static NET_LOCK: Mutex<()> = Mutex::new(());
static FLASH_LOCK: Mutex<()> = Mutex::new(());
static SYS_LOCK: Mutex<()> = Mutex::new(());

fn with_subsys_lock<R>(lock: &Mutex<()>, f: impl FnOnce() -> Result<R, HalError>) -> Result<R, HalError> {
    if gienah_kernel::current_task_id().is_some() {
        let _guard = lock.lock(Timeout::from_ms(300)).map_err(|_| HalError::Timeout)?;
        f()
    } else {
        f()
    }
}

// ============================================================================
// Registration & Hot-Unplug APIs
// ============================================================================

pub fn register_gpio(driver_name: &'static str, dev: &'static mut (dyn GpioController + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *GPIO_SLOT.0.get();
        s.driver_name = driver_name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

pub fn register_pwm(driver_name: &'static str, dev: &'static mut (dyn PwmController + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *PWM_SLOT.0.get();
        s.driver_name = driver_name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

pub fn register_adc(driver_name: &'static str, dev: &'static mut (dyn AdcController + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *ADC_SLOT.0.get();
        s.driver_name = driver_name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

pub fn register_i2c(driver_name: &'static str, dev: &'static mut (dyn I2cBus + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *I2C_SLOT.0.get();
        s.driver_name = driver_name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

pub fn register_spi(driver_name: &'static str, dev: &'static mut (dyn SpiBus + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *SPI_SLOT.0.get();
        s.driver_name = driver_name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

/// Mount a hot-pluggable Display driver (starts in `Offline` until [`probe_display`] / [`probe_all`] succeeds).
pub fn register_display(dev: &'static mut (dyn DisplayModule + Send)) {
    let name = dev.driver_name();
    port::with_critical_section(|| unsafe {
        let s = &mut *DISP_SLOT.0.get();
        s.driver_name = name;
        s.state = PlugState::Offline;
        s.dev = Some(dev);
    });
}

/// Mount a hot-pluggable Wi-Fi expansion driver.
pub fn register_wifi(dev: &'static mut (dyn WifiModule + Send)) {
    let name = dev.driver_name();
    port::with_critical_section(|| unsafe {
        let s = &mut *WIFI_SLOT.0.get();
        s.driver_name = name;
        s.state = PlugState::Offline;
        s.dev = Some(dev);
    });
}

/// Mount a hot-pluggable Bluetooth/BLE expansion driver.
pub fn register_bluetooth(dev: &'static mut (dyn BluetoothModule + Send)) {
    let name = dev.driver_name();
    port::with_critical_section(|| unsafe {
        let s = &mut *BLE_SLOT.0.get();
        s.driver_name = name;
        s.state = PlugState::Offline;
        s.dev = Some(dev);
    });
}

/// Mount a hot-pluggable Multi-Socket TCP/IP + Wi-Fi `NetStack` driver (`net0`).
pub fn register_net(dev: &'static mut (dyn NetStack + Send)) {
    let name = dev.driver_name();
    port::with_critical_section(|| unsafe {
        let s = &mut *NET_SLOT.0.get();
        s.driver_name = name;
        s.state = PlugState::Offline;
        s.dev = Some(dev);
    });
}

/// Mount onboard SPI NOR Flash storage (`flash0`).
pub fn register_flash(dev: &'static mut (dyn FlashStorage + Send)) {
    let name = dev.driver_name();
    port::with_critical_section(|| unsafe {
        let s = &mut *FLASH_SLOT.0.get();
        s.driver_name = name;
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

/// Mount chip-level `SystemControl` (TRNG, Reset Reason, `eboot` OTA handoff & reboot).
pub fn register_sys_control(dev: &'static mut (dyn SystemControl + Send)) {
    port::with_critical_section(|| unsafe {
        let s = &mut *SYS_SLOT.0.get();
        s.driver_name = "soc-sysctrl";
        s.state = PlugState::Online;
        s.dev = Some(dev);
    });
}

pub fn detach_display() {
    let _ = with_subsys_lock(&DISP_LOCK, || {
        port::with_critical_section(|| unsafe {
            (*DISP_SLOT.0.get()).clear();
        });
        Ok(())
    });
}

pub fn detach_wifi() {
    let _ = with_subsys_lock(&WIFI_LOCK, || {
        port::with_critical_section(|| unsafe {
            (*WIFI_SLOT.0.get()).clear();
        });
        Ok(())
    });
}

pub fn detach_bluetooth() {
    let _ = with_subsys_lock(&BLE_LOCK, || {
        port::with_critical_section(|| unsafe {
            (*BLE_SLOT.0.get()).clear();
        });
        Ok(())
    });
}

// ============================================================================
// Hot-Plug Bus Probing & Re-Discovery (`probe_all` / `dev scan`)
// ============================================================================

pub fn probe_display() -> PlugState {
    with_subsys_lock(&DISP_LOCK, || unsafe {
        let s = &mut *DISP_SLOT.0.get();
        match s.dev.as_mut() {
            None => {
                s.state = PlugState::Unmounted;
                Ok(PlugState::Unmounted)
            }
            Some(drv) => {
                let ok = drv.probe();
                s.state = if ok { PlugState::Online } else { PlugState::Offline };
                Ok(s.state)
            }
        }
    })
    .unwrap_or(PlugState::Offline)
}

pub fn probe_wifi() -> PlugState {
    with_subsys_lock(&WIFI_LOCK, || unsafe {
        let s = &mut *WIFI_SLOT.0.get();
        match s.dev.as_mut() {
            None => {
                s.state = PlugState::Unmounted;
                Ok(PlugState::Unmounted)
            }
            Some(drv) => {
                let ok = drv.probe();
                s.state = if ok { PlugState::Online } else { PlugState::Offline };
                Ok(s.state)
            }
        }
    })
    .unwrap_or(PlugState::Offline)
}

pub fn probe_bluetooth() -> PlugState {
    with_subsys_lock(&BLE_LOCK, || unsafe {
        let s = &mut *BLE_SLOT.0.get();
        match s.dev.as_mut() {
            None => {
                s.state = PlugState::Unmounted;
                Ok(PlugState::Unmounted)
            }
            Some(drv) => {
                let ok = drv.probe();
                s.state = if ok { PlugState::Online } else { PlugState::Offline };
                Ok(s.state)
            }
        }
    })
    .unwrap_or(PlugState::Offline)
}

/// Probe the hot-pluggable `NetStack` co-processor (`net0`), transitioning to `Online` if responsive.
pub fn probe_net() -> PlugState {
    with_subsys_lock(&NET_LOCK, || unsafe {
        let s = &mut *NET_SLOT.0.get();
        match s.dev.as_mut() {
            None => {
                s.state = PlugState::Unmounted;
                Ok(PlugState::Unmounted)
            }
            Some(drv) => {
                let ok = drv.probe();
                s.state = if ok { PlugState::Online } else { PlugState::Offline };
                Ok(s.state)
            }
        }
    })
    .unwrap_or(PlugState::Offline)
}

/// Probe all mounted hot-pluggable expansion peripherals, returning `(display, wifi, bluetooth)` states.
pub fn probe_all() -> (PlugState, PlugState, PlugState) {
    let _ = probe_net();
    (probe_display(), probe_wifi(), probe_bluetooth())
}

/// Number of managed peripheral slots in the OS Device Manager.
pub const DEVICE_SLOT_COUNT: usize = 10;

/// Stream a single device descriptor by slot index (`0 .. DEVICE_SLOT_COUNT`),
/// avoiding copying a 256-byte `[DeviceDescriptor; 8]` array onto small task stacks (e.g. in `os_shell`).
pub fn device_by_index(index: usize) -> Option<DeviceDescriptor> {
    port::with_critical_section(|| unsafe {
        match index {
            0 => {
                let s = &*GPIO_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "gpio0", class: DeviceClass::Gpio, driver_name: s.driver_name, state: s.state })
            }
            1 => {
                let s = &*PWM_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "pwm0", class: DeviceClass::Pwm, driver_name: s.driver_name, state: s.state })
            }
            2 => {
                let s = &*ADC_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "adc0", class: DeviceClass::Adc, driver_name: s.driver_name, state: s.state })
            }
            3 => {
                let s = &*I2C_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "i2c0", class: DeviceClass::I2cBus, driver_name: s.driver_name, state: s.state })
            }
            4 => {
                let s = &*SPI_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "spi0", class: DeviceClass::SpiBus, driver_name: s.driver_name, state: s.state })
            }
            5 => {
                let s = &*DISP_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "disp0", class: DeviceClass::Display, driver_name: s.driver_name, state: s.state })
            }
            6 => {
                let s = &*WIFI_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "wifi0", class: DeviceClass::Wifi, driver_name: s.driver_name, state: s.state })
            }
            7 => {
                let s = &*BLE_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "ble0", class: DeviceClass::Bluetooth, driver_name: s.driver_name, state: s.state })
            }
            8 => {
                let s = &*NET_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "net0", class: DeviceClass::NetStack, driver_name: s.driver_name, state: s.state })
            }
            9 => {
                let s = &*FLASH_SLOT.0.get();
                Some(DeviceDescriptor { slot_name: "flash0", class: DeviceClass::Flash, driver_name: s.driver_name, state: s.state })
            }
            _ => None,
        }
    })
}

/// Snapshot all onboard & expansion peripheral slots.
pub fn snapshot_devices() -> [DeviceDescriptor; DEVICE_SLOT_COUNT] {
    [
        device_by_index(0).unwrap(),
        device_by_index(1).unwrap(),
        device_by_index(2).unwrap(),
        device_by_index(3).unwrap(),
        device_by_index(4).unwrap(),
        device_by_index(5).unwrap(),
        device_by_index(6).unwrap(),
        device_by_index(7).unwrap(),
        device_by_index(8).unwrap(),
        device_by_index(9).unwrap(),
    ]
}

// ============================================================================
// Safe Thread-Serialized Accessors (Graceful `Err(HalError::NotAttached)` when absent!)
// ============================================================================

pub fn with_gpio<R>(f: impl FnOnce(&mut dyn GpioController) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&GPIO_LOCK, || unsafe {
        let s = &mut *GPIO_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_pwm<R>(f: impl FnOnce(&mut dyn PwmController) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&PWM_LOCK, || unsafe {
        let s = &mut *PWM_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_adc<R>(f: impl FnOnce(&mut dyn AdcController) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&ADC_LOCK, || unsafe {
        let s = &mut *ADC_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_i2c<R>(f: impl FnOnce(&mut dyn I2cBus) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&I2C_LOCK, || unsafe {
        let s = &mut *I2C_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_spi<R>(f: impl FnOnce(&mut dyn SpiBus) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&SPI_LOCK, || unsafe {
        let s = &mut *SPI_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_display<R>(f: impl FnOnce(&mut dyn DisplayModule) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&DISP_LOCK, || unsafe {
        let s = &mut *DISP_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => {
                let res = f(&mut **d);
                // If an I2C bus NACK occurs mid-operation (hot-unplugged!), transition automatically to Offline!
                if matches!(res, Err(HalError::BusNack)) {
                    s.state = PlugState::Offline;
                }
                res
            }
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_wifi<R>(f: impl FnOnce(&mut dyn WifiModule) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&WIFI_LOCK, || unsafe {
        let s = &mut *WIFI_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_bluetooth<R>(f: impl FnOnce(&mut dyn BluetoothModule) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&BLE_LOCK, || unsafe {
        let s = &mut *BLE_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_net<R>(f: impl FnOnce(&mut dyn NetStack) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&NET_LOCK, || unsafe {
        let s = &mut *NET_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_flash<R>(f: impl FnOnce(&mut dyn FlashStorage) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&FLASH_LOCK, || unsafe {
        let s = &mut *FLASH_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

pub fn with_sys_control<R>(f: impl FnOnce(&mut dyn SystemControl) -> Result<R, HalError>) -> Result<R, HalError> {
    with_subsys_lock(&SYS_LOCK, || unsafe {
        let s = &mut *SYS_SLOT.0.get();
        match (s.state, s.dev.as_mut()) {
            (PlugState::Online, Some(d)) => f(&mut **d),
            _ => Err(HalError::NotAttached),
        }
    })
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        (*GPIO_SLOT.0.get()).clear();
        (*PWM_SLOT.0.get()).clear();
        (*ADC_SLOT.0.get()).clear();
        (*I2C_SLOT.0.get()).clear();
        (*SPI_SLOT.0.get()).clear();
        (*DISP_SLOT.0.get()).clear();
        (*WIFI_SLOT.0.get()).clear();
        (*BLE_SLOT.0.get()).clear();
        (*NET_SLOT.0.get()).clear();
        (*FLASH_SLOT.0.get()).clear();
        (*SYS_SLOT.0.get()).clear();
    });
}
