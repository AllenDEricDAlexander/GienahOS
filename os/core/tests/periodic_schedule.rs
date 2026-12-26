//! Dedicated test process for the kernel's global simulated scheduler.

use gienah_kernel::{
    self as kernel, port, port::host_mock, scheduler, KernelError, TaskId, TaskState,
};
use gienah_os_core::periodic::{run_periodic, PeriodicTask};
use std::panic::{catch_unwind, panic_any};
use std::sync::{Arc, Mutex};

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
            1 => advance(2),
            2 => advance(22),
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
    scheduler::test_reset_kernel();
}
