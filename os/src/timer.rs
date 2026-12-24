//! OS Software Timer Service (`OneShot` & `Periodic`), plugged into `gienah-kernel` via `set_tick_hook`.

use core::cell::UnsafeCell;
use core::ptr;

use gienah_kernel::config::MAX_TIMERS;
use gienah_kernel::port;
use gienah_kernel::scheduler::{self, tick_reached};
use gienah_kernel::KernelError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerMode {
    OneShot,
    Periodic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerId {
    slot: u8,
    generation: u16,
}

#[derive(Clone, Copy)]
struct TimerEntry {
    in_use: bool,
    active: bool,
    mode: TimerMode,
    generation: u16,
    name: &'static str,
    period_ticks: u32,
    next_expiry: u32,
    callback: Option<fn(*mut ())>,
    arg: *mut (),
}

impl TimerEntry {
    const fn empty() -> Self {
        Self {
            in_use: false,
            active: false,
            mode: TimerMode::OneShot,
            generation: 0,
            name: "",
            period_ticks: 1,
            next_expiry: 0,
            callback: None,
            arg: ptr::null_mut(),
        }
    }
}

struct TimerTable {
    entries: [TimerEntry; MAX_TIMERS],
}

impl TimerTable {
    const fn new() -> Self {
        Self {
            entries: [TimerEntry::empty(); MAX_TIMERS],
        }
    }

    fn resolve(&self, id: TimerId) -> Result<usize, KernelError> {
        let idx = id.slot as usize;
        if idx >= MAX_TIMERS {
            return Err(KernelError::InvalidHandle);
        }
        let e = &self.entries[idx];
        if !e.in_use || e.generation != id.generation {
            return Err(KernelError::InvalidHandle);
        }
        Ok(idx)
    }
}

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

static TIMERS: SyncCell<TimerTable> = SyncCell(UnsafeCell::new(TimerTable::new()));

#[inline]
unsafe fn table_mut<'a>() -> &'a mut TimerTable {
    &mut *TIMERS.0.get()
}

/// Register the OS software timer service into the microkernel tick hook.
pub fn init_service() {
    scheduler::set_tick_hook(Some(on_tick_hook));
}

pub fn create(
    name: &'static str,
    period_ticks: u32,
    mode: TimerMode,
    callback: fn(*mut ()),
    arg: *mut (),
) -> Result<TimerId, KernelError> {
    init_service();
    let period = period_ticks.max(1);
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let slot = (0..MAX_TIMERS)
            .find(|&i| !t.entries[i].in_use)
            .ok_or(KernelError::NoFreeSlots)?;
        let gen = t.entries[slot].generation.wrapping_add(1);
        t.entries[slot] = TimerEntry {
            in_use: true,
            active: false,
            mode,
            generation: gen,
            name,
            period_ticks: period,
            next_expiry: 0,
            callback: Some(callback),
            arg,
        };
        Ok(TimerId {
            slot: slot as u8,
            generation: gen,
        })
    })
}

pub fn start(id: TimerId) -> Result<(), KernelError> {
    let now = scheduler::tick_count();
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        let period = t.entries[idx].period_ticks;
        t.entries[idx].next_expiry = now.wrapping_add(period);
        t.entries[idx].active = true;
        Ok(())
    })
}

pub fn stop(id: TimerId) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        t.entries[idx].active = false;
        Ok(())
    })
}

pub fn change_period(id: TimerId, new_period_ticks: u32) -> Result<(), KernelError> {
    let period = new_period_ticks.max(1);
    let now = scheduler::tick_count();
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        t.entries[idx].period_ticks = period;
        t.entries[idx].next_expiry = now.wrapping_add(period);
        t.entries[idx].active = true;
        Ok(())
    })
}

pub fn delete(id: TimerId) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        t.entries[idx].in_use = false;
        t.entries[idx].active = false;
        t.entries[idx].callback = None;
        Ok(())
    })
}

pub fn is_active(id: TimerId) -> Result<bool, KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        Ok(t.entries[idx].active)
    })
}

pub fn name(id: TimerId) -> Result<&'static str, KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        Ok(t.entries[idx].name)
    })
}

fn on_tick_hook(now: u32) -> bool {
    let mut fired: [(Option<fn(*mut ())>, *mut ()); MAX_TIMERS] = [(None, ptr::null_mut()); MAX_TIMERS];
    let mut count = 0usize;

    port::with_critical_section(|| unsafe {
        let t = table_mut();
        for i in 0..MAX_TIMERS {
            let e = &mut t.entries[i];
            if e.in_use && e.active && tick_reached(now, e.next_expiry) {
                fired[count] = (e.callback, e.arg);
                count += 1;
                match e.mode {
                    TimerMode::OneShot => e.active = false,
                    TimerMode::Periodic => {
                        e.next_expiry = e.next_expiry.wrapping_add(e.period_ticks);
                    }
                }
            }
        }
    });

    for &(maybe_cb, arg) in &fired[..count] {
        if let Some(cb) = maybe_cb {
            cb(arg);
        }
    }

    count > 0
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        *table_mut() = TimerTable::new();
    });
    init_service();
}
