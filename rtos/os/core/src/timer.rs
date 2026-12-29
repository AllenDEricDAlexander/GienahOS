//! Bounded, phase-preserving software timers using the kernel tick hook.
//!
//! Callbacks execute synchronously in the native tick ISR or cooperative
//! SDK clock callback. Use short, nonblocking operations (such as ISR-safe
//! notifications) and delegate long work to ordinary tasks or services.

use core::cell::UnsafeCell;
use core::ptr;

use gienah_kernel::config::MAX_TIMERS;
use gienah_kernel::port;
use gienah_kernel::scheduler;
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

/// Timer allocation and dispatch diagnostics, sampled in one critical section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerDiagnostics {
    /// Allocated handles, including stopped and completed one-shot timers.
    pub registered: usize,
    pub active: usize,
    /// Callbacks that hold a reserved argument.
    pub dispatching: usize,
    /// Dispatches since service initialization.
    pub callbacks: u32,
    /// Additional periodic releases coalesced into a single dispatch.
    pub missed_periods: u32,
    /// Maximum lateness relative to the scheduled release.
    pub max_lateness_ticks: u32,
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
    next_expiry: u64,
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
    /// Extend the wrapping kernel clock while timers are active. External
    /// callers may advance by up to a full 32-bit interval minus one tick.
    /// A complete unobserved counter wrap is indistinguishable from zero.
    ticks: u64,
    last_tick: u32,
    next_check: u64,
    dispatching_batch: bool,
    callbacks: u32,
    missed_periods: u32,
    max_lateness_ticks: u32,
}

const RESCAN: u64 = 0;
const INACTIVE: u64 = u64::MAX;

impl TimerTable {
    const fn new() -> Self {
        Self {
            entries: [TimerEntry::empty(); MAX_TIMERS],
            ticks: 0,
            last_tick: 0,
            next_check: INACTIVE,
            dispatching_batch: false,
            callbacks: 0,
            missed_periods: 0,
            max_lateness_ticks: 0,
        }
    }

    fn sample_clock(&mut self) -> u64 {
        // Read the latest tick under the same lock that protects the table.
        // In hosted tests a newer clock update may precede the invocation of
        // an older tick hook, which would otherwise move the clock backwards.
        let now = scheduler::tick_count();
        self.ticks += u64::from(now.wrapping_sub(self.last_tick));
        self.last_tick = now;
        self.ticks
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
// Every access is serialized by the port's interrupt/host thread lock.
// Raw callback arguments are only copied, and their use is the callback's
// responsibility.
unsafe impl<T> Sync for SyncCell<T> {}

static TIMERS: SyncCell<TimerTable> = SyncCell(UnsafeCell::new(TimerTable::new()));

#[inline]
fn with_table<R>(f: impl FnOnce(&mut TimerTable) -> R) -> R {
    port::with_critical_section(|| {
        // SAFETY: all timer table accesses use this critical section. The
        // closure does not reenter timer APIs or invoke a user callback.
        f(unsafe { &mut *TIMERS.0.get() })
    })
}

/// Register the OS software timer service into the microkernel tick hook.
pub fn init_service() {
    scheduler::set_tick_hook(Some(on_tick_hook));
}

/// Allocate an inactive timer. The period is clamped to 1..=i32::MAX ticks.
/// The argument is passed through unchanged and its pointee (if used)
/// must remain valid up to successful deletion. Timer callbacks must not
/// block; they can operate on other timers or restart their own timer.
pub fn create(
    name: &'static str,
    period_ticks: u32,
    mode: TimerMode,
    callback: fn(*mut ()),
    arg: *mut (),
) -> Result<TimerId, KernelError> {
    init_service();
    let period = period_ticks.clamp(1, i32::MAX as u32);
    with_table(|t| {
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
    with_table(|t| {
        let idx = t.resolve(id)?;
        let now = t.sample_clock();
        let period = u64::from(t.entries[idx].period_ticks);
        t.entries[idx].next_expiry = now + period;
        t.entries[idx].active = true;
        t.next_check = RESCAN;
        Ok(())
    })
}

/// Prevent subsequent dispatches. A callback that has already been reserved
/// for execution may finish; delete() confirms when its argument can be freed.
pub fn stop(id: TimerId) -> Result<(), KernelError> {
    with_table(|t| {
        let idx = t.resolve(id)?;
        t.entries[idx].active = false;
        t.next_check = RESCAN;
        Ok(())
    })
}

pub fn change_period(id: TimerId, new_period_ticks: u32) -> Result<(), KernelError> {
    let period = new_period_ticks.clamp(1, i32::MAX as u32);
    with_table(|t| {
        let idx = t.resolve(id)?;
        let now = t.sample_clock();
        t.entries[idx].period_ticks = period;
        t.entries[idx].next_expiry = now + u64::from(period);
        t.entries[idx].active = true;
        t.next_check = RESCAN;
        Ok(())
    })
}

/// Delete a timer only after its callback has finished. Returns WouldBlock
/// while dispatching, including a callback attempting to delete itself.
/// A successful delete guarantees that no dispatch still holds its argument.
pub fn delete(id: TimerId) -> Result<(), KernelError> {
    with_table(|t| {
        let idx = t.resolve(id)?;
        if t.entries[idx].dispatching {
            return Err(KernelError::WouldBlock);
        }
        let generation = t.entries[idx].generation;
        t.entries[idx] = TimerEntry::empty();
        t.entries[idx].generation = generation;
        t.next_check = RESCAN;
        Ok(())
    })
}

pub fn is_active(id: TimerId) -> Result<bool, KernelError> {
    with_table(|t| {
        let idx = t.resolve(id)?;
        Ok(t.entries[idx].active)
    })
}

pub fn name(id: TimerId) -> Result<&'static str, KernelError> {
    with_table(|t| {
        let idx = t.resolve(id)?;
        Ok(t.entries[idx].name)
    })
}

pub fn active_count() -> usize {
    with_table(|t| t.entries.iter().filter(|e| e.active).count())
}

pub fn diagnostics() -> TimerDiagnostics {
    with_table(|t| TimerDiagnostics {
        registered: t.entries.iter().filter(|e| e.in_use).count(),
        active: t.entries.iter().filter(|e| e.active).count(),
        dispatching: t.entries.iter().filter(|e| e.dispatching).count(),
        callbacks: t.callbacks,
        missed_periods: t.missed_periods,
        max_lateness_ticks: t.max_lateness_ticks,
    })
}

struct DispatchGuard {
    id: TimerId,
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        with_table(|t| {
            if let Ok(index) = t.resolve(self.id) {
                t.entries[index].dispatching = false;
            }
        });
    }
}

struct BatchGuard;

impl Drop for BatchGuard {
    fn drop(&mut self) {
        with_table(|t| {
            t.dispatching_batch = false;
            t.next_check = RESCAN;
        });
    }
}

fn dispatch_due() {
    let mut due = with_table(|t| {
        if t.next_check == INACTIVE && !t.dispatching_batch {
            return 0;
        }
        let now = t.sample_clock();
        if t.dispatching_batch || now < t.next_check {
            return 0;
        }
        let mut due = 0u32;
        let mut next = INACTIVE;
        for (index, entry) in t.entries.iter().enumerate() {
            if entry.active {
                if entry.next_expiry <= now {
                    due |= 1 << index;
                } else {
                    next = next.min(entry.next_expiry);
                }
            }
        }
        if due == 0 {
            // Skip all slot scans on future ticks until the nearest
            // deadline or an API mutation.
            t.next_check = next;
        } else {
            t.dispatching_batch = true;
            t.next_check = RESCAN;
        }
        due
    });
    if due == 0 {
        return;
    }

    let _batch = BatchGuard;
    while due != 0 {
        let index = due.trailing_zeros() as usize;
        due &= due - 1;
        let reserved = with_table(|t| {
            let now = t.sample_clock();
            let e = &mut t.entries[index];
            if !e.active || e.dispatching || now < e.next_expiry {
                return None;
            }
            let callback = e.callback?;
            let late = now - e.next_expiry;
            t.max_lateness_ticks = t
                .max_lateness_ticks
                .max(late.min(u64::from(u32::MAX)) as u32);
            match e.mode {
                TimerMode::OneShot => e.active = false,
                TimerMode::Periodic => {
                    let period = u64::from(e.period_ticks);
                    // Ordinary ISR lateness fits in a native word. Keep
                    // the wider arithmetic for unusually long SDK gaps.
                    let (missed, remainder) = if late <= u64::from(u32::MAX) {
                        let late = late as u32;
                        (late / e.period_ticks, late % e.period_ticks)
                    } else {
                        (
                            (late / period).min(u64::from(u32::MAX)) as u32,
                            (late % period) as u32,
                        )
                    };
                    t.missed_periods = t.missed_periods.saturating_add(missed);
                    e.next_expiry = now + period - u64::from(remainder);
                }
            }
            t.callbacks = t.callbacks.saturating_add(1);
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
        // Reserve callbacks individually so earlier callbacks can cancel
        // or reschedule later entries. Recursive/concurrent ticks update the
        // clock but defer further dispatch to the next hook invocation.
        if let Some((cb, arg, id)) = reserved {
            let _dispatch = DispatchGuard { id };
            cb(arg);
        }
    }
}

fn on_tick_hook(_now: u32) -> bool {
    dispatch_due();
    // ISR-safe wakeups already pend a context switch if required. Merely
    // executing a callback must not cut short the running task's quantum.
    false
}

#[cfg(any(test, all(feature = "test-hooks", not(target_os = "none"))))]
#[doc(hidden)]
pub fn reset_for_test() {
    with_table(|table| {
        assert!(table.entries.iter().all(|e| !e.dispatching));
        assert!(!table.dispatching_batch);
        for e in &mut table.entries {
            let generation = e.generation;
            *e = TimerEntry::empty();
            e.generation = generation;
        }
        table.ticks = 0;
        table.last_tick = 0;
        table.next_check = INACTIVE;
        table.callbacks = 0;
        table.missed_periods = 0;
        table.max_lateness_ticks = 0;
    });
    init_service();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Barrier, Mutex,
    };

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn count(arg: *mut ()) {
        let calls = unsafe { &*arg.cast::<AtomicUsize>() };
        calls.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn a_long_sdk_tick_gap_still_expires_the_timer() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        scheduler::set_external_tick_count(u32::MAX - 4);
        let calls = AtomicUsize::new(0);
        let id = create(
            "catch-up",
            7,
            TimerMode::Periodic,
            count,
            (&calls as *const AtomicUsize).cast_mut().cast(),
        )
        .unwrap();
        start(id).unwrap();
        let elapsed = 0x8000_0008;
        scheduler::advance_external_ticks(elapsed).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            diagnostics(),
            TimerDiagnostics {
                registered: 1,
                active: 1,
                dispatching: 0,
                callbacks: 1,
                missed_periods: elapsed / 7 - 1,
                max_lateness_ticks: elapsed - 7,
            }
        );
        let remaining = 7 - elapsed % 7;
        scheduler::advance_external_ticks(remaining - 1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        delete(id).unwrap();
        reset_for_test();
    }

    #[test]
    fn accumulated_period_age_can_exceed_one_wrap_without_losing_a_release() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        scheduler::set_external_tick_count(333);
        let calls = AtomicUsize::new(0);
        let id = create(
            "wrap",
            101,
            TimerMode::Periodic,
            count,
            (&calls as *const AtomicUsize).cast_mut().cast(),
        )
        .unwrap();
        start(id).unwrap();
        scheduler::advance_external_ticks(100).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        scheduler::advance_external_ticks(u32::MAX).unwrap();
        // Each observation advanced less than one complete wrap, although
        // the sum from start exceeded the kernel counter's range.
        let elapsed = 100 + u64::from(u32::MAX);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(diagnostics().missed_periods, (elapsed / 101 - 1) as u32);
        let remaining = 101 - (elapsed % 101) as u32;
        scheduler::advance_external_ticks(remaining - 1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        delete(id).unwrap();
        reset_for_test();
    }

    #[test]
    fn timer_expiry_without_a_wakeup_does_not_preempt() {
        use gienah_kernel::spawn_static;
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        let stack = std::boxed::Box::leak(std::boxed::Box::new([0; 512]));
        spawn_static("runner", 2, stack, |_| {}, ptr::null_mut()).unwrap();
        let calls = AtomicUsize::new(0);
        let id = create(
            "tick-only",
            1,
            TimerMode::OneShot,
            count,
            (&calls as *const AtomicUsize).cast_mut().cast(),
        )
        .unwrap();
        start(id).unwrap();
        scheduler::test_start_simulated();
        assert!(!scheduler::on_tick_isr());
        assert!(!port::host_mock::take_yield_pending());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        delete(id).unwrap();
        scheduler::test_reset_kernel();
        reset_for_test();
    }

    #[test]
    fn timer_notification_requests_a_switch_to_the_waiting_task() {
        use gienah_kernel::{spawn_static, BinarySemaphore, Timeout};
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        static READY: BinarySemaphore = BinarySemaphore::new();
        while READY.try_take() {}
        fn notify(_: *mut ()) {
            assert!(port::in_interrupt());
            assert_eq!(READY.give_from_isr(), (Ok(()), true));
        }
        let low = spawn_static(
            "low",
            2,
            std::boxed::Box::leak(std::boxed::Box::new([0; 512])),
            |_| {},
            ptr::null_mut(),
        )
        .unwrap();
        let high = spawn_static(
            "high",
            7,
            std::boxed::Box::leak(std::boxed::Box::new([0; 512])),
            |_| {},
            ptr::null_mut(),
        )
        .unwrap();
        let timer = create("notify", 1, TimerMode::OneShot, notify, ptr::null_mut()).unwrap();
        start(timer).unwrap();
        assert_eq!(scheduler::test_start_simulated(), high);
        port::host_mock::set_yield_hook(Some(std::boxed::Box::new(move || {
            scheduler::test_step_switch();
            assert_eq!(scheduler::current_task_id(), Some(low));
            let _ = port::host_mock::take_yield_pending();
            scheduler::on_tick_isr();
            assert!(port::host_mock::is_yield_pending());
        })));
        assert_eq!(READY.take(Timeout::Ticks(4)), Ok(()));
        assert_eq!(scheduler::current_task_id(), Some(high));
        delete(timer).unwrap();
        scheduler::test_reset_kernel();
        reset_for_test();
    }

    #[test]
    fn callbacks_cannot_dispatch_cancelled_or_rescheduled_entries() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        scheduler::set_external_tick_count(1_000);

        struct MutationState {
            ids: [Option<TimerId>; 4],
            replacement: Option<TimerId>,
            calls: *mut (),
        }
        let calls = AtomicUsize::new(0);
        let mut state = MutationState {
            ids: [None; 4],
            replacement: None,
            calls: (&calls as *const AtomicUsize).cast_mut().cast(),
        };
        fn reconfigure(arg: *mut ()) {
            // Only this callback accesses the fixture while dispatch runs.
            let state = unsafe { &mut *arg.cast::<MutationState>() };
            let [own, restarted, changed, removed] = state.ids.map(Option::unwrap);
            assert_eq!(diagnostics().dispatching, 1);
            assert_eq!(delete(own), Err(KernelError::WouldBlock));
            start(restarted).unwrap();
            change_period(changed, 3).unwrap();
            delete(removed).unwrap();
            let replacement =
                create("replacement", 4, TimerMode::OneShot, count, state.calls).unwrap();
            assert_eq!(removed.slot, replacement.slot);
            start(replacement).unwrap();
            state.replacement = Some(replacement);
        }
        state.ids[0] = Some(
            create(
                "owner",
                2,
                TimerMode::OneShot,
                reconfigure,
                core::ptr::addr_of_mut!(state).cast(),
            )
            .unwrap(),
        );
        for index in 1..4 {
            state.ids[index] =
                Some(create("victim", 2, TimerMode::OneShot, count, state.calls).unwrap());
        }
        for id in state.ids.into_iter().flatten() {
            start(id).unwrap();
        }
        scheduler::advance_external_ticks(2).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            is_active(state.ids[3].unwrap()),
            Err(KernelError::InvalidHandle)
        );
        assert_eq!(name(state.replacement.unwrap()), Ok("replacement"));
        assert_eq!(diagnostics().registered, 4);
        assert_eq!(diagnostics().active, 3);
        assert_eq!(diagnostics().callbacks, 1);
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        for expected in 1..=3 {
            scheduler::advance_external_ticks(1).unwrap();
            assert_eq!(calls.load(Ordering::Relaxed), expected);
        }
        assert_eq!(diagnostics().active, 0);
        for id in state.ids[..3].iter().flatten() {
            delete(*id).unwrap();
        }
        delete(state.replacement.unwrap()).unwrap();
        assert_eq!(diagnostics().registered, 0);
        reset_for_test();
    }

    #[test]
    fn nested_clock_updates_do_not_recursively_dispatch_callbacks() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        let calls = AtomicUsize::new(0);
        fn advance(arg: *mut ()) {
            scheduler::advance_external_ticks(4).unwrap();
            let calls = unsafe { &*arg.cast::<AtomicUsize>() };
            assert_eq!(calls.load(Ordering::Relaxed), 0);
        }
        let arg = (&calls as *const AtomicUsize).cast_mut().cast();
        let first = create("advance", 1, TimerMode::OneShot, advance, arg).unwrap();
        let later = create("later", 3, TimerMode::OneShot, count, arg).unwrap();
        start(first).unwrap();
        start(later).unwrap();
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(is_active(later).unwrap());
        scheduler::advance_external_ticks(0).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(diagnostics().max_lateness_ticks, 2);
        delete(first).unwrap();
        delete(later).unwrap();
        reset_for_test();
    }

    #[test]
    fn an_earlier_timer_invalidates_the_cached_deadline() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
        reset_for_test();
        let calls = AtomicUsize::new(0);
        let arg = (&calls as *const AtomicUsize).cast_mut().cast();
        let later = create("later", 10_000, TimerMode::OneShot, count, arg).unwrap();
        let earlier = create("earlier", 1, TimerMode::OneShot, count, arg).unwrap();
        start(later).unwrap();
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(with_table(|t| t.next_check - t.ticks), 9_999);
        scheduler::advance_external_ticks(200).unwrap();
        assert_eq!(with_table(|t| t.next_check - t.ticks), 9_799);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        start(earlier).unwrap();
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        stop(later).unwrap();
        scheduler::advance_external_ticks(1).unwrap();
        assert_eq!(with_table(|t| t.next_check), INACTIVE);
        delete(earlier).unwrap();
        delete(later).unwrap();
        reset_for_test();
    }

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
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        scheduler::test_reset_kernel();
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
        std::thread::scope(|scope| {
            let running = scope.spawn(|| scheduler::advance_external_ticks(1));
            state.entered.wait();
            // No caller may dispose of the raw argument while its callback
            // is reserved/running, even in the cooperative SDK path.
            let repeated = scheduler::advance_external_ticks(10);
            let in_flight = diagnostics().dispatching;
            let result = delete(id);
            let stopped = stop(id);
            state.release.wait();
            assert_eq!(running.join().unwrap(), Ok(1));
            assert_eq!(repeated, Ok(11));
            assert_eq!(in_flight, 1);
            assert_eq!(result, Err(KernelError::WouldBlock));
            assert_eq!(stopped, Ok(()));
        });
        assert_eq!(state.count.load(Ordering::Relaxed), 1);
        assert_eq!(delete(id), Ok(()));
        assert_eq!(delete(id), Err(KernelError::InvalidHandle));
        scheduler::advance_external_ticks(100).unwrap();
        assert_eq!(state.count.load(Ordering::Relaxed), 1);
        reset_for_test();
    }
}
