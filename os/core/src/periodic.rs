//! Drift-free periodic services executed as ordinary preemptible RTOS tasks.
//!
//! Each service owns a static stack. Mutable service state must be synchronized
//! by its implementation. The scheduler, including the idle/watchdog path,
//! remains in control between service invocations.

use core::cell::UnsafeCell;
use gienah_kernel::{
    config::MAX_TASKS, delay_until, port, scheduler, spawn_static, tick_count, KernelError, TaskId,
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
