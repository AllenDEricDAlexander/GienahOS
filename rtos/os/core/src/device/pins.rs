//! Pin access adapters. Controller traits remain usable directly in the HAL,
//! while OS callers are checked against board and runtime reservations.

use core::cell::UnsafeCell;

use gienah_hal::{AdcController, GpioController, HalError, PinMode, PwmController};
use gienah_kernel::port;

use super::DeviceHandle;
use crate::resource::{self, Access, Lease, Owner, Resource};

fn claim_pin(pin: Option<u8>, owner: Owner) -> Result<Option<Lease>, HalError> {
    pin.map(|p| resource::claim(Resource::Pin(p), owner, Access::Exclusive))
        .transpose()
}

pub(super) struct Gpio<'a> {
    driver: &'a mut dyn GpioController,
    owner: Owner,
}

impl<'a> Gpio<'a> {
    pub(super) fn new(driver: &'a mut dyn GpioController, _: DeviceHandle, owner: Owner) -> Self {
        Self { driver, owner }
    }

    fn pin(&self, pin: u8) -> Result<Option<Lease>, HalError> {
        if !self.driver.is_pin_valid(pin) {
            return Err(HalError::InvalidChannel);
        }
        claim_pin(self.driver.gpio_pin(pin), self.owner)
    }
}

impl GpioController for Gpio<'_> {
    fn is_pin_valid(&self, pin: u8) -> bool {
        self.pin(pin).is_ok()
    }

    fn gpio_pin(&self, pin: u8) -> Option<u8> {
        self.driver.gpio_pin(pin)
    }

    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError> {
        let _lease = self.pin(pin)?;
        self.driver.set_pin_mode(pin, mode)
    }

    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        let _lease = self.pin(pin)?;
        self.driver.write_pin(pin, high)
    }

    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        let _lease = self.pin(pin)?;
        self.driver.read_pin(pin)
    }

    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        let _lease = self.pin(pin)?;
        self.driver.toggle_pin(pin)
    }
}

pub(super) struct Adc<'a> {
    driver: &'a mut dyn AdcController,
    owner: Owner,
}

impl<'a> Adc<'a> {
    pub(super) fn new(driver: &'a mut dyn AdcController, _: DeviceHandle, owner: Owner) -> Self {
        Self { driver, owner }
    }
}

impl AdcController for Adc<'_> {
    fn resolution_bits(&self) -> u8 {
        self.driver.resolution_bits()
    }

    fn gpio_pin(&self, channel: u8) -> Option<u8> {
        self.driver.gpio_pin(channel)
    }

    fn read_raw(&mut self, channel: u8) -> Result<u16, HalError> {
        let _lease = claim_pin(self.driver.gpio_pin(channel), self.owner)?;
        self.driver.read_raw(channel)
    }

    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError> {
        let _lease = claim_pin(self.driver.gpio_pin(channel), self.owner)?;
        self.driver.read_millivolts(channel)
    }

    fn read_sample(&mut self, channel: u8) -> Result<(u16, u16), HalError> {
        let _lease = claim_pin(self.driver.gpio_pin(channel), self.owner)?;
        self.driver.read_sample(channel)
    }
}

// PWM changes a pin continuously after set_pwm returns. Keep its pin lease
// until disable succeeds, and never replace a different channel using the same
// physical pin. No heap allocations are needed.
struct ActivePwm {
    handle: DeviceHandle,
    channel: u8,
    pin: u8,
    owner: Owner,
    _lease: Lease,
}

const MAX_ACTIVE_PWM: usize = 16;
struct ActiveRegistry(UnsafeCell<[Option<ActivePwm>; MAX_ACTIVE_PWM]>);
unsafe impl Sync for ActiveRegistry {}
static ACTIVE: ActiveRegistry = ActiveRegistry(UnsafeCell::new([const { None }; MAX_ACTIVE_PWM]));

fn retain_pin(
    handle: DeviceHandle,
    channel: u8,
    pin: u8,
    owner: Owner,
) -> Result<Option<usize>, HalError> {
    port::with_critical_section(|| unsafe {
        let entries = &mut *ACTIVE.0.get();
        let mut free = None;
        for (i, entry) in entries.iter().enumerate() {
            match entry {
                Some(entry) if entry.handle == handle && entry.channel == channel => {
                    return if entry.owner == owner && entry.pin == pin {
                        Ok(None)
                    } else {
                        Err(HalError::Busy)
                    };
                }
                Some(entry) if entry.pin == pin => return Err(HalError::Busy),
                None if free.is_none() => free = Some(i),
                _ => {}
            }
        }
        let i = free.ok_or(HalError::NoCapacity)?;
        let lease = resource::claim(Resource::Pin(pin), owner, Access::Exclusive)?;
        entries[i] = Some(ActivePwm {
            handle,
            channel,
            pin,
            owner,
            _lease: lease,
        });
        Ok(Some(i))
    })
}

fn release_slot(index: usize) {
    let entry = port::with_critical_section(|| unsafe { (*ACTIVE.0.get())[index].take() });
    drop(entry);
}

fn current_slot(
    handle: DeviceHandle,
    channel: u8,
    owner: Owner,
) -> Result<Option<usize>, HalError> {
    port::with_critical_section(|| unsafe {
        for (i, entry) in (*ACTIVE.0.get()).iter().enumerate() {
            if let Some(entry) = entry {
                if entry.handle == handle && entry.channel == channel {
                    return if entry.owner == owner {
                        Ok(Some(i))
                    } else {
                        Err(HalError::Busy)
                    };
                }
            }
        }
        Ok(None)
    })
}

pub(super) struct Pwm<'a> {
    driver: &'a mut dyn PwmController,
    handle: DeviceHandle,
    owner: Owner,
}

impl<'a> Pwm<'a> {
    pub(super) fn new(
        driver: &'a mut dyn PwmController,
        handle: DeviceHandle,
        owner: Owner,
    ) -> Self {
        Self {
            driver,
            handle,
            owner,
        }
    }
}

impl PwmController for Pwm<'_> {
    fn max_channel(&self) -> u8 {
        self.driver.max_channel()
    }

    fn gpio_pin(&self, channel: u8) -> Option<u8> {
        self.driver.gpio_pin(channel)
    }

    fn set_pwm(&mut self, channel: u8, freq_hz: u32, duty_permille: u16) -> Result<(), HalError> {
        if channel > self.driver.max_channel() || freq_hz == 0 || duty_permille > 1_000 {
            return Err(HalError::InvalidChannel);
        }
        let fresh = if let Some(pin) = self.driver.gpio_pin(channel) {
            retain_pin(self.handle, channel, pin, self.owner)?
        } else {
            None
        };
        let result = self.driver.set_pwm(channel, freq_hz, duty_permille);
        if result.is_err() {
            if let Some(index) = fresh {
                release_slot(index);
            }
        }
        result
    }

    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError> {
        if channel > self.driver.max_channel() {
            return Err(HalError::InvalidChannel);
        }
        let slot = current_slot(self.handle, channel, self.owner)?;
        let _temporary = claim_pin(self.driver.gpio_pin(channel), self.owner)?;
        self.driver.disable_pwm(channel)?;
        if let Some(index) = slot {
            release_slot(index);
        }
        Ok(())
    }

    // Read the controller's cached status without altering the output pin.
    fn get_pwm(&self, channel: u8) -> Result<Option<(u32, u16)>, HalError> {
        self.driver.get_pwm(channel)
    }
}

/// A controller with active PWM channels remains mounted until callers stop
/// them. This avoids silently disrupting a service or releasing a live pin.
pub(super) fn disable_all(
    handle: DeviceHandle,
    driver: &mut dyn PwmController,
) -> Result<(), HalError> {
    let in_use = port::with_critical_section(|| unsafe {
        (*ACTIVE.0.get())
            .iter()
            .flatten()
            .any(|entry| entry.handle == handle)
    });
    if in_use {
        return Err(HalError::Busy);
    }
    for channel in 0..=driver.max_channel() {
        match driver.get_pwm(channel) {
            Ok(Some(_)) => driver.disable_pwm(channel)?,
            Ok(None) | Err(HalError::InvalidChannel) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(all(feature = "test-hooks", not(target_os = "none")))]
pub(super) fn reset_for_test() {
    // Test runners reset only while no task is using the devices.
    for i in 0..MAX_ACTIVE_PWM {
        release_slot(i);
    }
}
