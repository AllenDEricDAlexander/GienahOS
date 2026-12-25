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
    generation: u32,
}

#[derive(Clone, Copy)]
struct TimerEntry {
    in_use: bool,
    active: bool,
    dispatching: bool,
    mode: TimerMode,
    generation: u32,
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
            dispatching: false,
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
    let period = period_ticks.clamp(1, i32::MAX as u32);
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let slot = (0..MAX_TIMERS)
            .find(|&i| !t.entries[i].in_use && t.entries[i].generation != u32::MAX)
            .ok_or(KernelError::NoFreeSlots)?;
        let gen = t.entries[slot].generation + 1;
        t.entries[slot] = TimerEntry {
            in_use: true,
            active: false,
            dispatching: false,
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
    port::with_critical_section(|| unsafe {
        let now = scheduler::tick_count();
        let t = table_mut();
        let idx = t.resolve(id)?;
        let period = t.entries[idx].period_ticks;
        t.entries[idx].next_expiry = now.wrapping_add(period);
        t.entries[idx].active = true;
        Ok(())
    })
}

/// Prevent subsequent dispatches. A callback that has already been reserved
/// for execution may finish; delete() confirms when its argument can be freed.
pub fn stop(id: TimerId) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        t.entries[idx].active = false;
        Ok(())
    })
}

pub fn change_period(id: TimerId, new_period_ticks: u32) -> Result<(), KernelError> {
    let period = new_period_ticks.clamp(1, i32::MAX as u32);
    port::with_critical_section(|| unsafe {
        let now = scheduler::tick_count();
        let t = table_mut();
        let idx = t.resolve(id)?;
        t.entries[idx].period_ticks = period;
        t.entries[idx].next_expiry = now.wrapping_add(period);
        t.entries[idx].active = true;
        Ok(())
    })
}

/// Delete a timer only after its callback has finished. Returns WouldBlock
/// while dispatching, including a callback attempting to delete itself.
/// A successful delete guarantees that no dispatch still holds its argument.
pub fn delete(id: TimerId) -> Result<(), KernelError> {
    port::with_critical_section(|| unsafe {
        let t = table_mut();
        let idx = t.resolve(id)?;
        if t.entries[idx].dispatching {
            return Err(KernelError::WouldBlock);
        }
        t.entries[idx].in_use = false;
        t.entries[idx].active = false;
        t.entries[idx].callback = None;
        t.entries[idx].arg = ptr::null_mut();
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

pub fn active_count() -> usize {
    port::with_critical_section(|| unsafe {
        table_mut()
            .entries
            .iter()
            .filter(|e| e.in_use && e.active)
            .count()
    })
}

struct DispatchGuard {
    id: TimerId,
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        port::with_critical_section(|| unsafe {
            let t = table_mut();
            if let Ok(index) = t.resolve(self.id) {
                t.entries[index].dispatching = false;
            }
        });
    }
}

fn on_tick_hook(now: u32) -> bool {
    // Reserve each callback while reading its raw argument. Other callbacks
    // may still cancel pending timers that have not been reserved. The
    // reservation also prevents recursive or concurrent dispatch of the
    // same timer.
    let mut fired = false;
    for index in 0..MAX_TIMERS {
        let due = port::with_critical_section(|| unsafe {
            let e = &mut table_mut().entries[index];
            if !e.in_use || !e.active || e.dispatching || !tick_reached(now, e.next_expiry) {
                return None;
            }
            let callback = e.callback?;
            match e.mode {
                TimerMode::OneShot => e.active = false,
                TimerMode::Periodic => {
                    // An SDK callback may cover several RTOS ticks. Coalesce
                    // all missed periods while keeping the original phase.
                    let late = now.wrapping_sub(e.next_expiry);
                    let next = e.period_ticks - (late % e.period_ticks);
                    e.next_expiry = now.wrapping_add(next);
                }
            }
            e.dispatching = true;
            Some((
                callback,
                e.arg,
                TimerId {
                    slot: index as u8,
                    generation: e.generation,
                },
            ))
        });
        if let Some((cb, arg, id)) = due {
            let _dispatch = DispatchGuard { id };
            cb(arg);
            fired = true;
        }
    }
    fired
}

#[cfg(any(test, all(feature = "test-hooks", not(target_os = "none"))))]
#[doc(hidden)]
pub fn reset_for_test() {
    port::with_critical_section(|| unsafe {
        let table = table_mut();
        assert!(table.entries.iter().all(|e| !e.dispatching));
        for e in &mut table.entries {
            let generation = e.generation;
            *e = TimerEntry::empty();
            e.generation = generation;
        }
    });
    init_service();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Barrier,
    };

    struct CallbackState {
        entered: Barrier,
        release: Barrier,
        count: AtomicUsize,
    }

    fn callback(arg: *mut ()) {
        let state = unsafe { &*arg.cast::<CallbackState>() };
        if state.count.fetch_add(1, Ordering::Relaxed) == 0 {
            state.entered.wait();
            state.release.wait();
        }
    }

    #[test]
    fn cancellation_waits_for_reserved_callback_and_skips_concurrent_dispatch() {
        reset_for_test();
        let state = CallbackState {
            entered: Barrier::new(2),
            release: Barrier::new(2),
            count: AtomicUsize::new(0),
        };
        let id = create(
            "inflight",
            1,
            TimerMode::Periodic,
            callback,
            (&state as *const CallbackState).cast_mut().cast(),
        )
        .unwrap();
        start(id).unwrap();
        let now = scheduler::tick_count().wrapping_add(1);
        std::thread::scope(|scope| {
            let running = scope.spawn(move || on_tick_hook(now));
            state.entered.wait();
            // No caller may dispose of the raw argument while its callback
            // is reserved/running, even in the cooperative SDK path.
            let repeated = on_tick_hook(now.wrapping_add(10));
            let result = delete(id);
            let stopped = stop(id);
            state.release.wait();
            assert!(running.join().unwrap());
            assert!(!repeated);
            assert_eq!(result, Err(KernelError::WouldBlock));
            assert_eq!(stopped, Ok(()));
        });
        assert_eq!(state.count.load(Ordering::Relaxed), 1);
        assert_eq!(delete(id), Ok(()));
        assert_eq!(delete(id), Err(KernelError::InvalidHandle));
        assert!(!on_tick_hook(now.wrapping_add(100)));
        reset_for_test();
    }
}
