//! Fixed-capacity hardware resource ownership for a statically linked RTOS.
//!
//! A reservation persists until explicitly released. A lease releases its
//! claim on drop. Owners represent cooperating board components/services;
//! the shared-address-space RTOS does not treat them as security principals.

use core::cell::UnsafeCell;

use gienah_hal::HalError;
use gienah_kernel::port;

use crate::device::DeviceHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner(u16);

impl Owner {
    pub const GENERAL: Self = Self(0);
    pub const BOARD: Self = Self(1);
    pub const CONSOLE: Self = Self(2);
    pub const LED: Self = Self(3);
    pub const BUTTON: Self = Self(4);
    pub const I2C: Self = Self(5);
    pub const SPI: Self = Self(6);
    pub const AT: Self = Self(7);
    pub const GPIO: Self = Self(8);
    pub const PWM: Self = Self(9);
    pub const ADC: Self = Self(10);
    pub const DISPLAY: Self = Self(11);
    pub(crate) const DETACH: Self = Self(12);

    /// User-defined owner IDs occupy 256..=65535. Keep IDs unique per firmware.
    pub const fn new(id: u16) -> Option<Self> {
        if id >= 256 {
            Some(Self(id))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    Pin(u8),
    Irq(u8),
    Timer(u8),
    Device(DeviceHandle),
    I2cAddress { bus: DeviceHandle, addr7: u8 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Other owners may also obtain shared leases.
    Shared,
    /// Access is restricted to one owner; operations are still serialized by the device lock.
    Exclusive,
}

#[derive(Clone, Copy)]
struct Claim {
    resource: Resource,
    owner: Owner,
    shared: u8,
    exclusive: u8,
    reserved: bool,
}

// Covers board pin reservations plus concurrent resource and device claims,
// without a dynamic allocator. Exhaustion is reported to the caller.
// The Z400 panel alone reserves more than 32 resources with the matrix,
// eight discrete LEDs, touch, and IR enabled. Keep other profiles compact.
// On the expanded Z400, fixed pin/peripheral claims include USART3, its
// interrupt and the external sensor bus. Leave slots for concurrent leases.
const MAX_CLAIMS: usize = if cfg!(feature = "large-resource-table") {
    56
} else {
    32
};
struct Registry(UnsafeCell<[Option<Claim>; MAX_CLAIMS]>);
unsafe impl Sync for Registry {}
static CLAIMS: Registry = Registry(UnsafeCell::new([None; MAX_CLAIMS]));

#[derive(Debug)]
pub struct Lease {
    slot: u8,
    access: Access,
}

impl Drop for Lease {
    fn drop(&mut self) {
        port::with_critical_section(|| unsafe {
            // Only this lease can release its count. A slot cannot be reused
            // until all leases and its reservation have disappeared.
            let slot = &mut (*CLAIMS.0.get())[self.slot as usize];
            if let Some(claim) = slot {
                match self.access {
                    Access::Shared => claim.shared -= 1,
                    Access::Exclusive => claim.exclusive -= 1,
                }
                if claim.shared == 0 && claim.exclusive == 0 && !claim.reserved {
                    *slot = None;
                }
            }
        });
    }
}

fn acquire(
    resource: Resource,
    owner: Owner,
    access: Access,
    reserve: bool,
) -> Result<u8, HalError> {
    port::with_critical_section(|| unsafe {
        let claims = &mut *CLAIMS.0.get();
        let mut own = None;
        let mut free = None;
        for (i, entry) in claims.iter().enumerate() {
            match entry {
                None => {
                    if free.is_none() {
                        free = Some(i);
                    }
                }
                Some(claim) if claim.resource == resource => {
                    if claim.owner == owner {
                        own = Some(i);
                    } else if access == Access::Exclusive || claim.exclusive != 0 || claim.reserved
                    {
                        return Err(HalError::Busy);
                    }
                }
                _ => {}
            }
        }

        // Upgrading an existing shared claim requires the conflict check
        // above to succeed against every other owner.
        if let Some(i) = own {
            let claim = claims[i].as_mut().unwrap();
            if reserve {
                claim.reserved = true;
            } else {
                let count = match access {
                    Access::Shared => &mut claim.shared,
                    Access::Exclusive => &mut claim.exclusive,
                };
                *count = count.checked_add(1).ok_or(HalError::NoCapacity)?;
            }
            return Ok(i as u8);
        }

        let i = free.ok_or(HalError::NoCapacity)?;
        claims[i] = Some(Claim {
            resource,
            owner,
            shared: (!reserve && access == Access::Shared) as u8,
            exclusive: (!reserve && access == Access::Exclusive) as u8,
            reserved: reserve,
        });
        Ok(i as u8)
    })
}

/// Claim a resource for a scoped operation or retained device lease.
pub fn claim(resource: Resource, owner: Owner, access: Access) -> Result<Lease, HalError> {
    Ok(Lease {
        slot: acquire(resource, owner, access, false)?,
        access,
    })
}

/// Claim an address/instance exactly once. Unlike ordinary exclusive
/// claims, even another instance using the same owner is rejected.
pub fn claim_unique(resource: Resource, owner: Owner) -> Result<Lease, HalError> {
    port::with_critical_section(|| {
        let exists = unsafe {
            (&*CLAIMS.0.get())
                .iter()
                .flatten()
                .any(|c| c.resource == resource)
        };
        if exists {
            return Err(HalError::Busy);
        }
        claim(resource, owner, Access::Exclusive)
    })
}

/// Reserve a resource for a board or service, idempotently for the same owner.
pub fn reserve(resource: Resource, owner: Owner) -> Result<(), HalError> {
    acquire(resource, owner, Access::Exclusive, true).map(|_| ())
}

pub fn reserve_pin(pin: u8, owner: Owner) -> Result<(), HalError> {
    reserve(Resource::Pin(pin), owner)
}

/// Release an explicit reservation. Existing scoped leases continue
/// to protect the resource until their operations finish.
pub fn release_reservation(resource: Resource, owner: Owner) -> Result<(), HalError> {
    port::with_critical_section(|| unsafe {
        for entry in &mut *CLAIMS.0.get() {
            if let Some(claim) = entry {
                if claim.resource == resource && claim.owner == owner && claim.reserved {
                    claim.reserved = false;
                    if claim.shared == 0 && claim.exclusive == 0 {
                        *entry = None;
                    }
                    return Ok(());
                }
            }
        }
        Err(HalError::NotAttached)
    })
}

/// Clear all reservations belonging to a quiescent owner. Check first
/// that it has no retained or in-flight leases, so cleanup is all-or-nothing
/// and never invalidates a live operation. Stop hardware such as PWM before
/// calling this method.
pub fn release_owner_reservations(owner: Owner) -> Result<usize, HalError> {
    port::with_critical_section(|| unsafe {
        let claims = &mut *CLAIMS.0.get();
        if claims
            .iter()
            .flatten()
            .any(|claim| claim.owner == owner && (claim.shared != 0 || claim.exclusive != 0))
        {
            return Err(HalError::Busy);
        }
        let mut released = 0;
        for entry in claims {
            if entry.is_some_and(|claim| claim.owner == owner && claim.reserved) {
                *entry = None;
                released += 1;
            }
        }
        Ok(released)
    })
}

/// Stream small diagnostic snapshots without building a table on the task
/// stack. Firmware can omit this inspection code through dead-code elimination.
pub const RESOURCE_CLAIM_CAPACITY: usize = MAX_CLAIMS;

#[derive(Debug, Clone, Copy)]
pub struct ResourceDescriptor {
    pub resource: Resource,
    pub owner: Owner,
    pub shared_leases: u8,
    pub exclusive_leases: u8,
    pub reserved: bool,
}

pub fn claim_by_index(index: usize) -> Option<ResourceDescriptor> {
    port::with_critical_section(|| unsafe {
        (&*CLAIMS.0.get())
            .get(index)
            .copied()
            .flatten()
            .map(|claim| ResourceDescriptor {
                resource: claim.resource,
                owner: claim.owner,
                shared_leases: claim.shared,
                exclusive_leases: claim.exclusive,
                reserved: claim.reserved,
            })
    })
}

/// A bus cannot be removed while an address is retained by a dependent driver.
pub(crate) fn has_i2c_dependents(bus: DeviceHandle) -> bool {
    port::with_critical_section(|| unsafe {
        (&*CLAIMS.0.get())
            .iter()
            .flatten()
            .any(|claim| matches!(claim.resource, Resource::I2cAddress { bus: b, .. } if b == bus))
    })
}

#[cfg(all(feature = "test-hooks", not(target_os = "none")))]
#[doc(hidden)]
pub fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        // Device tests reset only after all operations and driver claims end.
        let claims = &mut *CLAIMS.0.get();
        for entry in claims {
            if entry.is_some_and(|claim| claim.shared == 0 && claim.exclusive == 0) {
                *entry = None;
            }
        }
    });
}
