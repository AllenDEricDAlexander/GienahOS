//! Drift-free periodic services executed as ordinary preemptible RTOS tasks.
//!
//! Each service owns a static stack. Mutable service state must be synchronized
//! by its implementation. The scheduler, including the idle/watchdog path,
//! remains in control between service invocations.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use gienah_kernel::{
    config::MAX_TASKS, delay_until, notification, port, scheduler, spawn_static, tick_count,
    KernelError, TaskId, Timeout,
};

/// Cumulative timing observations for one active task incarnation. Durations
/// are in kernel ticks, including time spent preempted or blocked in a step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeriodicStats {
    /// Steps which returned to the periodic runner.
    pub completed_runs: u32,
    /// Phase-aligned releases elapsed after the release serviced by a step,
    /// up to and including its completion tick. No catch-up steps are run.
    pub skipped_releases: u32,
    /// Longest interval between a step's scheduled release and actual start.
    pub max_start_delay_ticks: u32,
    /// Longest start-to-completion interval for a finished step.
    pub max_elapsed_ticks: u32,
}

impl PeriodicStats {
    fn record(&mut self, skipped: u32, start_delay: u32, elapsed: u32) {
        self.completed_runs = self.completed_runs.saturating_add(1);
        self.skipped_releases = self.skipped_releases.saturating_add(skipped);
        self.max_start_delay_ticks = self.max_start_delay_ticks.max(start_delay);
        self.max_elapsed_ticks = self.max_elapsed_ticks.max(elapsed);
    }
}

#[derive(Clone, Copy)]
struct StatsEntry {
    task: Option<TaskId>,
    stats: PeriodicStats,
}

impl StatsEntry {
    const EMPTY: Self = Self {
        task: None,
        stats: PeriodicStats {
            completed_runs: 0,
            skipped_releases: 0,
            max_start_delay_ticks: 0,
            max_elapsed_ticks: 0,
        },
    };
}

// Preserve the small-panel SRAM budget, including alignment.
const _: () = assert!(core::mem::size_of::<StatsEntry>() <= 24);

// Slot zero is the Idle task and can never own a blockable schedule.
const STATS_SLOTS: usize = MAX_TASKS - 1;
struct StatsTable(UnsafeCell<[StatsEntry; STATS_SLOTS]>);
// Safety: all table access uses the kernel's interrupt-masked critical
// section, which also serializes host threads in the simulation port.
unsafe impl Sync for StatsTable {}
static STATS: StatsTable = StatsTable(UnsafeCell::new([StatsEntry::EMPTY; STATS_SLOTS]));

/// Read a task's periodic timing counters, or return None if it has not
/// registered a periodic schedule or its task handle has expired.
///
/// Counters are cumulative across schedules in the same task incarnation,
/// saturate at u32::MAX, and never transfer to a different task generation.
pub fn stats(id: TaskId) -> Option<PeriodicStats> {
    let index = id.slot_index().checked_sub(1)?;
    port::with_critical_section(|| {
        // SAFETY: the critical section protects table reads against updates.
        let entry = unsafe { &*STATS.0.get() }.get(index)?;
        // Validate the generation and task lifetime under the same lock.
        if entry.task == Some(id) && scheduler::task_is_alive(id) {
            Some(entry.stats)
        } else {
            None
        }
    })
}

/// A statically allocated service that performs one step per scheduled period.
pub trait PeriodicTask: Sync + 'static {
    const NAME: &'static str;
    const PRIORITY: u8;
    const PERIOD_TICKS: u32;

    /// Execute one step in task context. `now` is the sampled kernel tick
    /// at invocation. Steps may block on ordinary RTOS primitives and must
    /// return with interrupts enabled and scheduler suspension released.
    fn step(&self, now: u32);

    /// Create a preemptible native RTOS task using caller-owned static storage.
    ///
    /// The first step runs as soon as the task is scheduled. Subsequent steps
    /// retain that phase and skip releases elapsed during execution, including
    /// a release at the completion tick. A delayed task executes only once
    /// before selecting its next future release. As with other 32-bit tick
    /// arithmetic, a complete unobserved counter wrap cannot be detected.
    ///
    /// Returns `KernelError::Timeout` for a period outside 1..=i32::MAX
    /// ticks (the kernel's wrap-safe deadline range). Priority, stack, context
    /// and capacity errors come from the kernel. Each successful start creates
    /// a separate task, so call it once per service intended as a singleton.
    fn start(&'static self, stack: &'static mut [u8]) -> Result<TaskId, KernelError>
    where
        Self: Sized,
    {
        validate_period(Self::PERIOD_TICKS)?;

        // Erasing the type for the kernel's task API preserves the original
        // static reference. Sync makes sharing this service across tasks safe.
        let arg = (self as *const Self).cast_mut().cast::<()>();
        spawn_static(Self::NAME, Self::PRIORITY, stack, trampoline::<Self>, arg)
    }
}

fn validate_period(period: u32) -> Result<(), KernelError> {
    if (1..=i32::MAX as u32).contains(&period) {
        Ok(())
    } else {
        Err(KernelError::Timeout)
    }
}

// Return the first phase-aligned release strictly after completion. Using
// elapsed ticks and a remainder avoids an unbounded loop over missed periods
// and avoids overflow when the tick counter wraps.
fn next_release(phase: u32, completed: u32, period: u32) -> (u32, u32) {
    let elapsed = completed.wrapping_sub(phase);
    (
        completed.wrapping_add(period - elapsed % period),
        elapsed / period,
    )
}

/// A fixed-phase periodic loop owned by its creating RTOS task. This is
/// suitable for hand-written task loops as well as [`PeriodicTask`].
pub struct PeriodicSchedule {
    owner: TaskId,
    period: u32,
    phase: u32,
}

impl PeriodicSchedule {
    /// Establish the initial release at the current tick. Must be created
    /// inside a blockable native RTOS task, with a legal nonzero period.
    pub fn new(period_ticks: u32) -> Result<Self, KernelError> {
        validate_period(period_ticks)?;
        if !scheduler::can_block() {
            return Err(KernelError::NotInTaskContext);
        }
        let owner = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
        port::with_critical_section(|| {
            // SAFETY: the blockable owner is never the Idle task, and no
            // other table access is possible in this section.
            let entry = unsafe { &mut (*STATS.0.get())[owner.slot_index() - 1] };
            if entry.task != Some(owner) {
                *entry = StatsEntry {
                    task: Some(owner),
                    ..StatsEntry::EMPTY
                };
            }
        });
        Ok(Self {
            owner,
            period: period_ticks,
            phase: tick_count(),
        })
    }

    fn check_context(&self) -> Result<(), KernelError> {
        if scheduler::can_block() && scheduler::current_task_id() == Some(self.owner) {
            Ok(())
        } else {
            Err(KernelError::NotInTaskContext)
        }
    }

    /// Run one step, record its timing, then wait for the next future release
    /// in the original phase. Finishing exactly at a release skips that
    /// release. If re-scheduled late, the next step starts only once.
    ///
    /// The callback receives the actual sampled start tick. Steps must
    /// return with blocking permitted. As with kernel delay arithmetic,
    /// a complete unobserved 32-bit clock wrap cannot be measured.
    pub fn run_step(&mut self, step: impl FnOnce(u32)) -> Result<(), KernelError> {
        self.check_context()?;
        let started = tick_count();
        step(started);
        let completed = tick_count();
        self.finish_step(started, completed)
    }

    fn finish_step(&mut self, started: u32, completed: u32) -> Result<(), KernelError> {
        self.check_context()?;
        let (target, skipped) = next_release(self.phase, completed, self.period);
        let start_delay = started.wrapping_sub(self.phase);
        let elapsed = completed.wrapping_sub(started);

        port::with_critical_section(|| {
            // SAFETY: the owner is the running task and its slot is valid.
            // Readers and other tasks cannot access the table concurrently.
            let entry = unsafe { &mut (*STATS.0.get())[self.owner.slot_index() - 1] };
            entry.stats.record(skipped, start_delay, elapsed);
        });
        let wait = target.wrapping_sub(completed);

        // Delay to the absolute release tick. This avoids a preemption race
        // between calculating the wait and actually blocking. A task can be
        // resumed early after an explicit suspension, so check the deadline
        // again if the delay returned before the release tick.
        while tick_count().wrapping_sub(completed) < wait {
            let mut previous = target.wrapping_sub(self.period);
            delay_until(&mut previous, self.period);
            self.check_context()?;
        }
        self.phase = target;
        Ok(())
    }
}

fn trampoline<T: PeriodicTask>(arg: *mut ()) {
    // SAFETY: only PeriodicTask::start installs this private generic entry,
    // passing a &'static T erased to *mut (). Recover a shared reference only.
    let task = unsafe { &*arg.cast::<T>() };
    run_periodic(task).expect("periodic task cannot continue");
}

/// Run a periodic service from an already running native RTOS task, using
/// that task's existing stack and priority. Normally this loops indefinitely.
/// An invalid period or non-blockable task context returns an error.
pub fn run_periodic<T: PeriodicTask>(task: &T) -> Result<(), KernelError> {
    let mut schedule = PeriodicSchedule::new(T::PERIOD_TICKS)?;
    loop {
        schedule.run_step(|now| task.step(now))?;
    }
}

/// Per-step timing and overrun observation for an ISR-driven periodic wakeup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqStepOutcome {
    /// Monotonic ISR release sequence number serviced by this step.
    pub release_sequence: u32,
    /// Additional ISR triggers coalesced into this wakeup (`0` when on time).
    pub skipped_releases: u32,
    /// Hardware cycle timestamp recorded by the earliest unserviced ISR release.
    pub isr_cycles: u32,
    /// Elapsed hardware cycles from `isr_cycles` until task wakeup (`now_cycles() - isr_cycles`).
    pub release_latency_cycles: u32,
    /// Elapsed hardware cycles spent executing the `step` closure.
    pub step_elapsed_cycles: u32,
}

/// Cumulative sub-tick jitter and overrun diagnostics for [`IrqPeriodicTrigger`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IrqPeriodicStats {
    /// Total ISR releases triggered since [`IrqPeriodicTrigger::bind_current_task`].
    pub release_sequence: u32,
    /// Currently unserviced ISR releases waiting for task execution.
    pub pending_releases: u32,
    /// Steps that completed and returned to [`IrqPeriodicTrigger::wait_step`].
    pub completed_runs: u32,
    /// Cumulative ISR triggers coalesced when >1 release arrived before service.
    pub skipped_releases: u32,
    /// Maximum observed ISR-to-task wakeup latency in hardware cycles.
    pub max_release_latency_cycles: u32,
}

/// Hardware-timer ISR synchronization primitive for sub-tick periodic control loops.
///
/// Unlike [`PeriodicSchedule`], which quantizes wakeups to the 1 kHz `SysTick`,
/// a dedicated peripheral timer ISR (e.g. `TIMx` at 200 Hz–1 kHz) invokes
/// [`Self::trigger_from_isr`] with a cycle counter snapshot (e.g. `DWT::cycle_count()`),
/// waking the bound control task directly via `PendSV` task notifications while
/// coalescing overruns without catch-up bursts.
pub struct IrqPeriodicTrigger {
    notify_bits: u32,
    target_task: UnsafeCell<Option<TaskId>>,
    release_sequence: AtomicU32,
    pending_releases: AtomicU32,
    earliest_isr_cycles: AtomicU32,
    earliest_isr_tick: AtomicU32,
    completed_runs: AtomicU32,
    skipped_releases: AtomicU32,
    max_release_latency_cycles: AtomicU32,
}

// SAFETY: `target_task` and coordinated multi-counter updates are serialized
// by `port::with_critical_section`, which masks interrupts on single-core MCUs
// and acquires the global critical section lock on the host simulation port.
unsafe impl Sync for IrqPeriodicTrigger {}

impl Default for IrqPeriodicTrigger {
    fn default() -> Self {
        Self::new(Self::DEFAULT_NOTIFY_BITS)
    }
}

impl IrqPeriodicTrigger {
    /// Default direct-notification bit mask used when no custom mask is needed.
    pub const DEFAULT_NOTIFY_BITS: u32 = 1;

    /// Create an unbound ISR periodic trigger using `notify_bits`.
    ///
    /// `notify_bits` must be nonzero when binding or triggering; use
    /// [`Self::DEFAULT_NOTIFY_BITS`] (`1`) unless sharing notification bits.
    pub const fn new(notify_bits: u32) -> Self {
        Self {
            notify_bits,
            target_task: UnsafeCell::new(None),
            release_sequence: AtomicU32::new(0),
            pending_releases: AtomicU32::new(0),
            earliest_isr_cycles: AtomicU32::new(0),
            earliest_isr_tick: AtomicU32::new(0),
            completed_runs: AtomicU32::new(0),
            skipped_releases: AtomicU32::new(0),
            max_release_latency_cycles: AtomicU32::new(0),
        }
    }

    /// Notification bit mask configured for this trigger.
    #[inline]
    pub const fn notify_bits(&self) -> u32 {
        self.notify_bits
    }

    /// Currently bound target task, if still alive.
    pub fn bound_task(&self) -> Option<TaskId> {
        port::with_critical_section(|| {
            // SAFETY: protected by critical section.
            let task = unsafe { *self.target_task.get() }?;
            scheduler::task_is_alive(task).then_some(task)
        })
    }

    /// Snapshot cumulative cycle-jitter and overrun counters.
    pub fn stats(&self) -> IrqPeriodicStats {
        port::with_critical_section(|| IrqPeriodicStats {
            release_sequence: self.release_sequence.load(Relaxed),
            pending_releases: self.pending_releases.load(Relaxed),
            completed_runs: self.completed_runs.load(Relaxed),
            skipped_releases: self.skipped_releases.load(Relaxed),
            max_release_latency_cycles: self.max_release_latency_cycles.load(Relaxed),
        })
    }

    /// High-water mark of ISR-to-task dispatch latency in hardware cycles.
    #[inline]
    pub fn max_release_latency_cycles(&self) -> u32 {
        self.max_release_latency_cycles.load(Relaxed)
    }

    /// Cumulative completed step count since binding.
    #[inline]
    pub fn completed_runs(&self) -> u32 {
        self.completed_runs.load(Relaxed)
    }

    /// Cumulative coalesced/missed ISR releases since binding.
    #[inline]
    pub fn skipped_releases(&self) -> u32 {
        self.skipped_releases.load(Relaxed)
    }

    /// Monotonic count of ISR triggers delivered since binding.
    #[inline]
    pub fn release_sequence(&self) -> u32 {
        self.release_sequence.load(Relaxed)
    }

    /// Bind the currently executing blockable RTOS task as the wakeup target.
    ///
    /// Clears any stale pending notification bits matching `notify_bits` on the
    /// calling task and resets both trigger jitter counters and the task's
    /// [`stats`] table entry.
    pub fn bind_current_task(&self) -> Result<TaskId, KernelError> {
        if self.notify_bits == 0 {
            return Err(KernelError::InvalidHandle);
        }
        if !scheduler::can_block() {
            return Err(KernelError::NotInTaskContext);
        }
        let owner = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
        port::with_critical_section(|| {
            // Consume any stale matching notification bits atomically with reset.
            let _ = notification::wait(self.notify_bits, Timeout::Immediate);
            // SAFETY: critical section serializes access against ISRs and tasks.
            unsafe { *self.target_task.get() = Some(owner) };
            self.release_sequence.store(0, Relaxed);
            self.pending_releases.store(0, Relaxed);
            self.earliest_isr_cycles.store(0, Relaxed);
            self.earliest_isr_tick.store(0, Relaxed);
            self.completed_runs.store(0, Relaxed);
            self.skipped_releases.store(0, Relaxed);
            self.max_release_latency_cycles.store(0, Relaxed);

            // SAFETY: blockable owner is never Idle (slot 0), and critical
            // section protects global `STATS` table updates.
            let entry = unsafe { &mut (*STATS.0.get())[owner.slot_index() - 1] };
            *entry = StatsEntry {
                task: Some(owner),
                ..StatsEntry::EMPTY
            };
        });
        Ok(owner)
    }

    /// Detach any bound task and discard unserviced pending release counts.
    pub fn unbind(&self) {
        port::with_critical_section(|| {
            // SAFETY: critical section serializes access against ISRs and tasks.
            unsafe { *self.target_task.get() = None };
            self.pending_releases.store(0, Relaxed);
        });
    }

    /// Signal one periodic release from a hardware timer ISR, recording
    /// `hw_cycles` (e.g. `DWT::cycle_count()`) for the earliest unserviced release.
    ///
    /// Returns `Ok(true)` if waking the bound task preempts the interrupted task.
    pub fn trigger_from_isr(&self, hw_cycles: u32) -> Result<bool, KernelError> {
        if self.notify_bits == 0 {
            return Err(KernelError::InvalidHandle);
        }
        port::with_critical_section(|| {
            // SAFETY: critical section protects `target_task` and keeps release
            // counters coherent with the kernel notification bit.
            let task = unsafe { *self.target_task.get() }.ok_or(KernelError::InvalidHandle)?;
            let preempt = notification::notify_from_isr(task, self.notify_bits)?;
            let pending = self.pending_releases.load(Relaxed);
            if pending == 0 {
                self.earliest_isr_cycles.store(hw_cycles, Relaxed);
                self.earliest_isr_tick.store(tick_count(), Relaxed);
            }
            self.pending_releases
                .store(pending.saturating_add(1), Relaxed);
            self.release_sequence
                .store(self.release_sequence.load(Relaxed).wrapping_add(1), Relaxed);
            Ok(preempt)
        })
    }

    /// Block until the next ISR release (up to `timeout_ticks` kernel ticks),
    /// coalesce any extra triggers that arrived while busy, measure sub-tick
    /// dispatch latency via `now_cycles`, and execute `step(started_tick)` once.
    pub fn wait_step(
        &self,
        timeout_ticks: u32,
        now_cycles: impl Fn() -> u32,
        step: impl FnOnce(u32),
    ) -> Result<IrqStepOutcome, KernelError> {
        if self.notify_bits == 0 {
            return Err(KernelError::InvalidHandle);
        }
        if !scheduler::can_block() {
            return Err(KernelError::NotInTaskContext);
        }
        let owner = scheduler::current_task_id().ok_or(KernelError::NotInTaskContext)?;
        port::with_critical_section(|| {
            // SAFETY: critical section protects `target_task`.
            match unsafe { *self.target_task.get() } {
                None => Err(KernelError::InvalidHandle),
                Some(bound) if bound != owner => Err(KernelError::NotOwner),
                Some(_) => Ok(()),
            }
        })?;

        let wait_started = tick_count();
        let mut first_attempt = true;
        let (skipped_this_step, isr_cycles, isr_tick, release_sequence) = loop {
            let budget = if first_attempt {
                first_attempt = false;
                Timeout::Ticks(timeout_ticks)
            } else {
                let elapsed = tick_count().wrapping_sub(wait_started);
                if elapsed >= timeout_ticks {
                    return Err(KernelError::Timeout);
                }
                Timeout::Ticks(timeout_ticks - elapsed)
            };

            notification::wait(self.notify_bits, budget)?;

            let claimed = port::with_critical_section(|| {
                // SAFETY: critical section protects `target_task` and release state.
                match unsafe { *self.target_task.get() } {
                    None => return Err(KernelError::InvalidHandle),
                    Some(bound) if bound != owner => return Err(KernelError::NotOwner),
                    Some(_) => {}
                }
                let pending = self.pending_releases.load(Relaxed);
                if pending == 0 {
                    // Ignore an unrelated direct notification that did not come
                    // through `trigger_from_isr`, continuing within the deadline.
                    return Ok(None);
                }
                // Clear any coalesced notification bit set by an ISR that fired
                // between `notification::wait` returning and this critical section.
                let _ = notification::wait(self.notify_bits, Timeout::Immediate);
                let isr_cycles = self.earliest_isr_cycles.load(Relaxed);
                let isr_tick = self.earliest_isr_tick.load(Relaxed);
                let sequence = self.release_sequence.load(Relaxed);
                self.pending_releases.store(0, Relaxed);
                Ok(Some((pending - 1, isr_cycles, isr_tick, sequence)))
            })?;

            if let Some(release) = claimed {
                break release;
            }
        };

        let wake_cycles = now_cycles();
        let release_latency_cycles = wake_cycles.wrapping_sub(isr_cycles);
        let started_tick = tick_count();
        step(started_tick);
        if !scheduler::can_block() || scheduler::current_task_id() != Some(owner) {
            return Err(KernelError::NotInTaskContext);
        }
        let completed_tick = tick_count();
        let step_elapsed_cycles = now_cycles().wrapping_sub(wake_cycles);
        let start_delay_ticks = started_tick.wrapping_sub(isr_tick);
        let elapsed_ticks = completed_tick.wrapping_sub(started_tick);

        port::with_critical_section(|| {
            // SAFETY: owner is the active non-Idle task and critical section
            // serializes both trigger counters and `STATS` table updates.
            if unsafe { *self.target_task.get() } == Some(owner) {
                self.completed_runs
                    .store(self.completed_runs.load(Relaxed).saturating_add(1), Relaxed);
                self.skipped_releases.store(
                    self.skipped_releases
                        .load(Relaxed)
                        .saturating_add(skipped_this_step),
                    Relaxed,
                );
                let max_latency = self
                    .max_release_latency_cycles
                    .load(Relaxed)
                    .max(release_latency_cycles);
                self.max_release_latency_cycles.store(max_latency, Relaxed);
            }
            let entry = unsafe { &mut (*STATS.0.get())[owner.slot_index() - 1] };
            if entry.task != Some(owner) {
                *entry = StatsEntry {
                    task: Some(owner),
                    ..StatsEntry::EMPTY
                };
            }
            entry
                .stats
                .record(skipped_this_step, start_delay_ticks, elapsed_ticks);
        });

        Ok(IrqStepOutcome {
            release_sequence,
            skipped_releases: skipped_this_step,
            isr_cycles,
            release_latency_cycles,
            step_elapsed_cycles,
        })
    }
}

/// Task-owned periodic schedule driven by a hardware-timer [`IrqPeriodicTrigger`].
pub struct IrqPeriodicSchedule<'a> {
    trigger: &'a IrqPeriodicTrigger,
    owner: TaskId,
    timeout_ticks: u32,
}

impl<'a> IrqPeriodicSchedule<'a> {
    /// Bind the current blockable RTOS task to `trigger` with a watchdog/liveness
    /// wait deadline of `timeout_ticks` (must be in `1..=u32::MAX`).
    pub fn new(trigger: &'a IrqPeriodicTrigger, timeout_ticks: u32) -> Result<Self, KernelError> {
        if timeout_ticks == 0 {
            return Err(KernelError::Timeout);
        }
        let owner = trigger.bind_current_task()?;
        Ok(Self {
            trigger,
            owner,
            timeout_ticks,
        })
    }

    /// Underlying [`IrqPeriodicTrigger`] shared with the timer ISR.
    #[inline]
    pub const fn trigger(&self) -> &'a IrqPeriodicTrigger {
        self.trigger
    }

    /// Task handle bound when this schedule was created.
    #[inline]
    pub const fn owner(&self) -> TaskId {
        self.owner
    }

    /// Maximum ticks [`Self::run_step`] waits for the hardware timer ISR.
    #[inline]
    pub const fn timeout_ticks(&self) -> u32 {
        self.timeout_ticks
    }

    /// Snapshot cumulative cycle-jitter and overrun counters from the trigger.
    #[inline]
    pub fn stats(&self) -> IrqPeriodicStats {
        self.trigger.stats()
    }

    /// Wait for the next hardware-timer ISR release and execute `step` once.
    pub fn run_step(
        &mut self,
        now_cycles: impl Fn() -> u32,
        step: impl FnOnce(u32),
    ) -> Result<IrqStepOutcome, KernelError> {
        if !scheduler::can_block() || scheduler::current_task_id() != Some(self.owner) {
            return Err(KernelError::NotInTaskContext);
        }
        self.trigger.wait_step(self.timeout_ticks, now_cycles, step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_keep_the_original_phase() {
        assert_eq!(next_release(100, 100, 10), (110, 0));
        assert_eq!(next_release(100, 106, 10), (110, 0));
        assert_eq!(next_release(110, 117, 10), (120, 0));
        assert_eq!(next_release(120, 154, 10), (160, 3));
        // Finishing exactly at a release skips it and leaves time for
        // other tasks rather than immediately running another step.
        assert_eq!(next_release(160, 170, 10), (180, 1));
        assert_eq!(next_release(8, 234, 1), (235, 226));
    }

    #[test]
    fn releases_survive_tick_wrap() {
        let phase = u32::MAX - 7;
        assert_eq!(next_release(phase, u32::MAX - 5, 10), (2, 0));
        assert_eq!(next_release(phase, 2, 10), (12, 1));
        assert_eq!(next_release(phase, 20, 10), (22, 2));
        assert_eq!(
            next_release(phase, phase, i32::MAX as u32),
            (phase.wrapping_add(i32::MAX as u32), 0)
        );
        assert_eq!(next_release(1, 0, 1), (1, u32::MAX));
    }

    #[test]
    fn counters_saturate_and_keep_longest_observations() {
        let mut stats = PeriodicStats {
            completed_runs: u32::MAX - 1,
            skipped_releases: u32::MAX - 5,
            max_start_delay_ticks: 12,
            max_elapsed_ticks: 3,
        };
        stats.record(8, 4, 40);
        stats.record(1, 16, 30);
        assert_eq!(
            stats,
            PeriodicStats {
                completed_runs: u32::MAX,
                skipped_releases: u32::MAX,
                max_start_delay_ticks: 16,
                max_elapsed_ticks: 40,
            }
        );
    }
}
