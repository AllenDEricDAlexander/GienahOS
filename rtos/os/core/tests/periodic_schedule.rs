//! Dedicated test process for the kernel's global simulated scheduler.

use gienah_kernel::{
    self as kernel, port, port::host_mock, scheduler, KernelError, TaskId, TaskState,
};
use gienah_os_core::periodic::{
    run_periodic, stats, IrqPeriodicSchedule, IrqPeriodicStats, IrqPeriodicTrigger, IrqStepOutcome,
    PeriodicSchedule, PeriodicStats, PeriodicTask,
};
use std::panic::{catch_unwind, panic_any};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

static KERNEL_LOCK: Mutex<()> = Mutex::new(());

struct TestService<const PERIOD: u32, const PRIORITY: u8>;

impl<const PERIOD: u32, const PRIORITY: u8> PeriodicTask for TestService<PERIOD, PRIORITY> {
    const NAME: &'static str = "periodic-test";
    const PRIORITY: u8 = PRIORITY;
    const PERIOD_TICKS: u32 = PERIOD;

    fn step(&self, _now: u32) {}
}

struct Stop;

struct Fixture {
    expected_task: Mutex<Option<TaskId>>,
    starts: Mutex<Vec<u32>>,
}

impl PeriodicTask for Fixture {
    const NAME: &'static str = "periodic-fixture";
    const PRIORITY: u8 = 7;
    const PERIOD_TICKS: u32 = 10;

    fn step(&self, now: u32) {
        assert!(!port::in_interrupt());
        assert_eq!(
            kernel::current_task_id(),
            *self.expected_task.lock().unwrap()
        );
        assert_eq!(now, kernel::tick_count());
        let call = {
            let mut starts = self.starts.lock().unwrap();
            starts.push(now);
            starts.len()
        };
        match call {
            1 => {
                let id = kernel::current_task_id().unwrap();
                assert_eq!(stats(id), Some(PeriodicStats::default()));
                advance(2);
            }
            2 => {
                let id = kernel::current_task_id().unwrap();
                assert_eq!(
                    stats(id),
                    Some(PeriodicStats {
                        completed_runs: 1,
                        skipped_releases: 0,
                        max_start_delay_ticks: 0,
                        max_elapsed_ticks: 2,
                    })
                );
                advance(22);
            }
            3 => panic_any(Stop), // finish the test's indefinitely running service
            _ => panic!("unexpected catch-up step"),
        }
    }
}

fn advance(ticks: u32) {
    for _ in 0..ticks {
        host_mock::with_interrupt(scheduler::on_tick_isr);
    }
}

fn stack() -> &'static mut [u8] {
    Box::leak(Box::new([0u8; 1024]))
}

#[test]
fn static_start_and_periodic_loop_use_the_normal_scheduler() {
    let _guard = KERNEL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    static ZERO: TestService<0, 2> = TestService;
    static TOO_LONG: TestService<{ i32::MAX as u32 + 1 }, 2> = TestService;
    static BAD_PRIORITY: TestService<10, 0> = TestService;
    static LOW: TestService<100, 2> = TestService;
    static HIGH: Fixture = Fixture {
        expected_task: Mutex::new(None),
        starts: Mutex::new(Vec::new()),
    };

    scheduler::test_reset_kernel();
    assert_eq!(ZERO.start(stack()), Err(KernelError::Timeout));
    assert_eq!(TOO_LONG.start(stack()), Err(KernelError::Timeout));
    assert_eq!(
        BAD_PRIORITY.start(stack()),
        Err(KernelError::InvalidPriority)
    );
    assert_eq!(
        LOW.start(Box::leak(Box::new([0; 1]))),
        Err(KernelError::StackTooSmall)
    );
    assert_eq!(
        host_mock::with_interrupt(|| LOW.start(stack())),
        Err(KernelError::NotInTaskContext)
    );
    assert_eq!(run_periodic(&ZERO), Err(KernelError::Timeout));
    assert_eq!(run_periodic(&LOW), Err(KernelError::NotInTaskContext));

    // The Idle task owns slot zero. Further static starts propagate the
    // kernel's capacity error without dispatching a callback.
    for _ in 1..kernel::config::MAX_TASKS {
        LOW.start(stack()).unwrap();
    }
    assert_eq!(LOW.start(stack()), Err(KernelError::NoFreeSlots));
    scheduler::test_reset_kernel();
    kernel::set_external_tick_count(u32::MAX - 4);

    let low = LOW.start(stack()).unwrap();
    let high = HIGH.start(stack()).unwrap();
    *HIGH.expected_task.lock().unwrap() = Some(high);
    let info = kernel::task_info(high).unwrap();
    assert_eq!(info.name, Fixture::NAME);
    assert_eq!(info.base_priority, Fixture::PRIORITY);
    assert_eq!(info.stack_size, 1024);
    assert_eq!(info.state, TaskState::Ready);
    assert_eq!(stats(low), None);
    assert_eq!(stats(high), None);
    assert_eq!(scheduler::test_start_simulated(), high);

    // Host mock simulates context switches without restoring hardware
    // stacks. Invoke the same periodic runner the static trampoline calls,
    // and model the other ready task and the idle task running while it is
    // blocked.
    let targets = Arc::new(Mutex::new(Vec::new()));
    let observed = targets.clone();
    host_mock::set_yield_hook(Some(Box::new(move || {
        let target = match kernel::task_info(high).unwrap().state {
            TaskState::Blocked {
                wake_tick: Some(tick),
            } => tick,
            state => panic!("periodic task not blocked: {state:?}"),
        };
        let call = {
            let mut observed = observed.lock().unwrap();
            observed.push(target);
            observed.len()
        };

        scheduler::test_step_switch();
        match call {
            1 => {
                assert_eq!(target, 5);
                assert_eq!(kernel::current_task_id(), Some(low));
                advance(3);
                assert_eq!(kernel::tick_count(), 0);
                // A manual resume before the deadline must not dispatch
                // the service early, or shift its fixed phase.
                kernel::suspend(high).unwrap();
                kernel::resume(high).unwrap();
            }
            2 => {
                assert_eq!(target, 5);
                assert_eq!(kernel::current_task_id(), Some(low));
                kernel::suspend(low).unwrap();
                assert_eq!(kernel::current_task_id().unwrap().slot_index(), 0);
                // Idle is schedulable while both services are blocked or
                // suspended. Model dispatch of the high task 3 ticks late.
                assert_eq!(stats(kernel::current_task_id().unwrap()), None);
                advance(8);
                assert_eq!(kernel::tick_count(), 8);
            }
            3 => {
                assert_eq!(target, 35); // phase 5, completion 30, no catch-up
                assert_eq!(kernel::current_task_id().unwrap().slot_index(), 0);
                advance(5);
                assert_eq!(kernel::tick_count(), 35);
            }
            _ => panic!("unexpected delay"),
        }
        scheduler::test_step_switch();
        assert_eq!(kernel::current_task_id(), Some(high));
    })));

    let result = catch_unwind(|| run_periodic(&HIGH));
    host_mock::set_yield_hook(None);
    assert!(matches!(result, Err(err) if err.is::<Stop>()));
    assert_eq!(*HIGH.starts.lock().unwrap(), [u32::MAX - 4, 8, 35]);
    assert_eq!(*targets.lock().unwrap(), [5, 5, 35]);
    assert_eq!(
        stats(high),
        Some(PeriodicStats {
            completed_runs: 2,
            skipped_releases: 2,
            max_start_delay_ticks: 3,
            max_elapsed_ticks: 22,
        })
    );
    assert_eq!(stats(low), None);

    // Retire the old task while keeping its previous slot in the metrics
    // table. A replacement must never inherit that task's observations.
    let mut prior_schedule = PeriodicSchedule::new(10).unwrap();
    assert_eq!(stats(high).unwrap().completed_runs, 2);
    kernel::try_exit_current_task().unwrap();
    assert_eq!(stats(high), None);
    assert_eq!(scheduler::reap_terminated_tasks(), 1);
    let replacement = HIGH.start(stack()).unwrap();
    scheduler::test_step_switch();
    assert_eq!(kernel::current_task_id(), Some(replacement));
    assert_eq!(replacement.slot_index(), high.slot_index());
    assert_ne!(replacement.generation(), high.generation());
    assert_eq!(stats(replacement), None);
    assert_eq!(
        prior_schedule.run_step(|_| panic!("another task's schedule must not run")),
        Err(KernelError::NotInTaskContext)
    );

    // A hand-written task uses the same phase, blocking and timing accounting.
    let mut schedule = PeriodicSchedule::new(5).unwrap();
    assert_eq!(stats(replacement), Some(PeriodicStats::default()));
    assert_eq!(stats(high), None);
    host_mock::set_yield_hook(Some(Box::new(move || {
        assert_eq!(
            kernel::task_info(replacement).unwrap().state,
            TaskState::Blocked {
                wake_tick: Some(45)
            }
        );
        scheduler::test_step_switch();
        advance(5);
        scheduler::test_step_switch();
    })));
    schedule
        .run_step(|now| {
            assert_eq!(now, 35);
            advance(5); // exactly at the next release, so skip it
        })
        .unwrap();
    host_mock::set_yield_hook(None);
    assert_eq!(kernel::tick_count(), 45);
    assert_eq!(
        stats(replacement),
        Some(PeriodicStats {
            completed_runs: 1,
            skipped_releases: 1,
            max_start_delay_ticks: 0,
            max_elapsed_ticks: 5,
        })
    );

    // Late dispatch by several complete periods also skips releases even
    // when the eventual step is short. The phase remains unchanged.
    advance(12);
    host_mock::set_yield_hook(Some(Box::new(move || {
        assert_eq!(
            kernel::task_info(replacement).unwrap().state,
            TaskState::Blocked {
                wake_tick: Some(60)
            }
        );
        scheduler::test_step_switch();
        advance(2);
        scheduler::test_step_switch();
    })));
    schedule
        .run_step(|now| {
            assert_eq!(now, 57);
            advance(1);
        })
        .unwrap();
    host_mock::set_yield_hook(None);
    assert_eq!(kernel::tick_count(), 60);
    assert_eq!(
        stats(replacement),
        Some(PeriodicStats {
            completed_runs: 2,
            skipped_releases: 3,
            max_start_delay_ticks: 12,
            max_elapsed_ticks: 5,
        })
    );
    scheduler::test_reset_kernel();
}

#[test]
fn irq_periodic_trigger_wake_coalescing_jitter_watermark_timeout_and_guards() {
    let _guard = KERNEL_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    static TRIGGER: IrqPeriodicTrigger =
        IrqPeriodicTrigger::new(IrqPeriodicTrigger::DEFAULT_NOTIFY_BITS);
    static ZERO_MASK: IrqPeriodicTrigger = IrqPeriodicTrigger::new(0);
    static LOW: TestService<100, 2> = TestService;
    static CONTROL: TestService<5, 12> = TestService;
    static PEER: TestService<10, 6> = TestService;

    scheduler::test_reset_kernel();
    TRIGGER.unbind();

    // Pre-scheduler / unbound / zero-mask rejections.
    assert_eq!(TRIGGER.bound_task(), None);
    assert_eq!(
        TRIGGER.trigger_from_isr(100),
        Err(KernelError::InvalidHandle)
    );
    assert_eq!(
        TRIGGER.bind_current_task(),
        Err(KernelError::NotInTaskContext)
    );
    assert_eq!(
        TRIGGER.wait_step(5, || 0, |_| panic!("pre-scheduler step must not run")),
        Err(KernelError::NotInTaskContext)
    );

    kernel::set_external_tick_count(40);
    let low = LOW.start(stack()).unwrap();
    let control = CONTROL.start(stack()).unwrap();
    let peer = PEER.start(stack()).unwrap();
    assert_eq!(scheduler::test_start_simulated(), control);

    // Reject zero notification mask, zero schedule timeout, ISR context,
    // scheduler-suspended context, and unbound wait/trigger.
    assert_eq!(
        ZERO_MASK.bind_current_task(),
        Err(KernelError::InvalidHandle)
    );
    assert_eq!(
        ZERO_MASK.trigger_from_isr(1),
        Err(KernelError::InvalidHandle)
    );
    assert_eq!(
        ZERO_MASK.wait_step(5, || 0, |_| {}),
        Err(KernelError::InvalidHandle)
    );
    assert!(matches!(
        IrqPeriodicSchedule::new(&TRIGGER, 0),
        Err(KernelError::Timeout)
    ));
    assert_eq!(
        host_mock::with_interrupt(|| TRIGGER.bind_current_task()),
        Err(KernelError::NotInTaskContext)
    );
    assert_eq!(
        host_mock::with_interrupt(|| TRIGGER.wait_step(5, || 0, |_| {})),
        Err(KernelError::NotInTaskContext)
    );
    kernel::suspend_scheduler();
    assert_eq!(
        TRIGGER.bind_current_task(),
        Err(KernelError::NotInTaskContext)
    );
    kernel::resume_scheduler();
    assert_eq!(
        TRIGGER.wait_step(5, || 0, |_| panic!("unbound step must not run")),
        Err(KernelError::InvalidHandle)
    );
    assert_eq!(
        host_mock::with_interrupt(|| TRIGGER.trigger_from_isr(999)),
        Err(KernelError::InvalidHandle)
    );

    // Pre-existing notification bit on `control` must be cleared by bind_current_task
    // so the first wait_step blocks until a genuine hardware timer ISR arrives.
    kernel::notification::notify(control, IrqPeriodicTrigger::DEFAULT_NOTIFY_BITS).unwrap();
    let mut schedule = IrqPeriodicSchedule::new(&TRIGGER, 6).unwrap();
    assert_eq!(schedule.owner(), control);
    assert_eq!(TRIGGER.bound_task(), Some(control));
    assert_eq!(stats(control), Some(PeriodicStats::default()));
    assert_eq!(TRIGGER.stats(), IrqPeriodicStats::default());
    assert_eq!(
        TRIGGER.wait_step(0, || 0, |_| panic!("stale notify bit was not cleared")),
        Err(KernelError::Timeout)
    );

    // 1. Sub-tick hardware timer ISR wakes the blocked control task directly
    //    without advancing the 1 kHz SysTick, and wrap-safe cycle latency is recorded.
    let cycles = Arc::new(AtomicU32::new(u32::MAX - 199));
    let cycles_isr = cycles.clone();
    host_mock::set_yield_hook(Some(Box::new(move || {
        assert_eq!(
            kernel::task_info(control).unwrap().state,
            TaskState::Blocked {
                wake_tick: Some(46)
            }
        );
        scheduler::test_step_switch();
        assert_eq!(kernel::current_task_id(), Some(peer));
        // Unrelated raw task notification must not spoof a timer ISR release;
        // peer also cannot hijack `TRIGGER.wait_step` or `schedule.run_step`.
        assert_eq!(
            TRIGGER.wait_step(1, || 0, |_| panic!("non-owner must be rejected")),
            Err(KernelError::NotOwner)
        );
        host_mock::with_interrupt(|| {
            assert!(TRIGGER.trigger_from_isr(u32::MAX - 199).unwrap());
        });
        // Sub-tick latency: 250 cycles elapsed across u32 wrap before task entry.
        cycles_isr.store(50, Ordering::Relaxed);
        scheduler::test_step_switch();
        assert_eq!(kernel::current_task_id(), Some(control));
    })));

    let outcome1 = schedule
        .run_step(
            || cycles.load(Ordering::Relaxed),
            |now| {
                assert_eq!(now, 40); // Woken immediately with 0 SysTick ticks elapsed!
                cycles.store(1_250, Ordering::Relaxed);
            },
        )
        .unwrap();
    host_mock::set_yield_hook(None);
    assert_eq!(
        outcome1,
        IrqStepOutcome {
            release_sequence: 1,
            skipped_releases: 0,
            isr_cycles: u32::MAX - 199,
            release_latency_cycles: 250,
            step_elapsed_cycles: 1_200,
        }
    );
    assert_eq!(TRIGGER.max_release_latency_cycles(), 250);
    assert_eq!(
        stats(control),
        Some(PeriodicStats {
            completed_runs: 1,
            skipped_releases: 0,
            max_start_delay_ticks: 0,
            max_elapsed_ticks: 0,
        })
    );

    // 2. Multi-trigger overrun coalescing: 4 timer ISRs arrive before the next
    //    step runs (with 2 ticks of dispatch delay). Exactly ONE step runs with
    //    `skipped_releases == 3`, earliest ISR cycle timestamp preserved,
    //    higher latency watermark (640 cycles) latched, and NO catch-up burst.
    host_mock::with_interrupt(|| {
        // Already running `control`, so notify_from_isr sets pending without preempting.
        assert!(!TRIGGER.trigger_from_isr(10_000).unwrap());
    });
    advance(1);
    host_mock::with_interrupt(|| {
        assert!(!TRIGGER.trigger_from_isr(20_000).unwrap());
        assert!(!TRIGGER.trigger_from_isr(30_000).unwrap());
    });
    advance(1);
    host_mock::with_interrupt(|| {
        assert!(!TRIGGER.trigger_from_isr(40_000).unwrap());
    });
    cycles.store(10_640, Ordering::Relaxed);

    let outcome2 = schedule
        .run_step(
            || cycles.load(Ordering::Relaxed),
            |now| {
                assert_eq!(now, 42);
                advance(3);
                cycles.store(14_640, Ordering::Relaxed);
            },
        )
        .unwrap();
    assert_eq!(
        outcome2,
        IrqStepOutcome {
            release_sequence: 5,
            skipped_releases: 3,
            isr_cycles: 10_000,
            release_latency_cycles: 640,
            step_elapsed_cycles: 4_000,
        }
    );
    // All 4 pending releases were coalesced; polling immediately must NOT run a catch-up step!
    assert_eq!(
        TRIGGER.wait_step(
            0,
            || cycles.load(Ordering::Relaxed),
            |_| {
                panic!("coalesced overrun must not trigger catch-up burst");
            }
        ),
        Err(KernelError::Timeout)
    );

    // 3. Lower latency step (90 cycles) keeps the 640-cycle high-water mark intact.
    host_mock::with_interrupt(|| {
        assert!(!TRIGGER.trigger_from_isr(50_000).unwrap());
    });
    cycles.store(50_090, Ordering::Relaxed);
    let outcome3 = schedule
        .run_step(
            || cycles.load(Ordering::Relaxed),
            |now| {
                assert_eq!(now, 45);
                cycles.store(50_590, Ordering::Relaxed);
            },
        )
        .unwrap();
    assert_eq!(outcome3.release_latency_cycles, 90);
    assert_eq!(outcome3.skipped_releases, 0);
    assert_eq!(
        schedule.stats(),
        IrqPeriodicStats {
            release_sequence: 6,
            pending_releases: 0,
            completed_runs: 3,
            skipped_releases: 3,
            max_release_latency_cycles: 640,
        }
    );
    assert_eq!(
        stats(control),
        Some(PeriodicStats {
            completed_runs: 3,
            skipped_releases: 3,
            max_start_delay_ticks: 2,
            max_elapsed_ticks: 3,
        })
    );

    // 4. Timeout detection when the hardware timer stops firing (even if a
    //    spurious direct notification arrives without `trigger_from_isr`).
    host_mock::set_yield_hook(Some(Box::new(move || {
        scheduler::test_step_switch();
        advance(2);
        // Spurious raw notification without `trigger_from_isr` must not satisfy `wait_step`.
        host_mock::with_interrupt(|| {
            let _ = kernel::notification::notify_from_isr(
                control,
                IrqPeriodicTrigger::DEFAULT_NOTIFY_BITS,
            );
        });
        scheduler::test_step_switch();
        if kernel::current_task_id() != Some(control) {
            advance(4);
            scheduler::test_step_switch();
        }
    })));
    let timed_out = schedule.run_step(
        || cycles.load(Ordering::Relaxed),
        |_| panic!("stopped hardware timer must time out without running step"),
    );
    host_mock::set_yield_hook(None);
    assert_eq!(timed_out, Err(KernelError::Timeout));
    assert_eq!(schedule.stats().completed_runs, 3);
    assert_eq!(stats(control).unwrap().completed_runs, 3);

    // 5. Retiring the bound task invalidates ISR triggers and prevents another
    //    task from driving the retired task's IrqPeriodicSchedule.
    kernel::suspend(peer).unwrap();
    kernel::try_exit_current_task().unwrap();
    assert_eq!(kernel::current_task_id(), Some(low));
    assert_eq!(TRIGGER.bound_task(), None);
    assert_eq!(stats(control), None);
    assert_eq!(
        host_mock::with_interrupt(|| TRIGGER.trigger_from_isr(70_000)),
        Err(KernelError::InvalidHandle)
    );
    assert_eq!(
        schedule.run_step(|| 0, |_| panic!("foreign task must not run schedule")),
        Err(KernelError::NotInTaskContext)
    );

    TRIGGER.unbind();
    scheduler::test_reset_kernel();
}
