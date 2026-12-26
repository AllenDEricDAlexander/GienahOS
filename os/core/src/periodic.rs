//! Drift-free periodic services executed as ordinary preemptible RTOS tasks.
//!
//! Each service owns a static stack. Mutable service state must be synchronized
//! by its implementation. The scheduler, including the idle/watchdog path,
//! remains in control between service invocations.

use gienah_kernel::{delay_until, scheduler, spawn_static, tick_count, KernelError, TaskId};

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
fn next_release(phase: u32, completed: u32, period: u32) -> u32 {
    let elapsed = completed.wrapping_sub(phase);
    completed.wrapping_add(period - elapsed % period)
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
    let period = T::PERIOD_TICKS;
    validate_period(period)?;
    if !scheduler::can_block() {
        return Err(KernelError::NotInTaskContext);
    }
    let mut phase = tick_count();

    loop {
        task.step(tick_count());
        if !scheduler::can_block() {
            return Err(KernelError::NotInTaskContext);
        }
        let completed = tick_count();
        let target = next_release(phase, completed, period);
        let wait = target.wrapping_sub(completed);

        // Delay to the absolute release tick. This avoids a preemption race
        // between calculating the wait and actually blocking. A task can be
        // resumed early after an explicit suspension, so check the deadline
        // again if the delay returned before the release tick.
        while tick_count().wrapping_sub(completed) < wait {
            let mut previous = target.wrapping_sub(period);
            delay_until(&mut previous, period);
            if !scheduler::can_block() {
                return Err(KernelError::NotInTaskContext);
            }
        }
        phase = target;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_keep_the_original_phase() {
        assert_eq!(next_release(100, 100, 10), 110);
        assert_eq!(next_release(100, 106, 10), 110);
        assert_eq!(next_release(110, 117, 10), 120);
        assert_eq!(next_release(120, 154, 10), 160);
        // Finishing exactly at a release skips it and leaves time for
        // other tasks rather than immediately running another step.
        assert_eq!(next_release(160, 170, 10), 180);
        assert_eq!(next_release(8, 234, 1), 235);
    }

    #[test]
    fn releases_survive_tick_wrap() {
        let phase = u32::MAX - 7;
        assert_eq!(next_release(phase, u32::MAX - 5, 10), 2);
        assert_eq!(next_release(phase, 2, 10), 12);
        assert_eq!(next_release(phase, 20, 10), 22);
        assert_eq!(
            next_release(phase, phase, i32::MAX as u32),
            phase.wrapping_add(i32::MAX as u32)
        );
    }
}
