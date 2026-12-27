use super::*;
use crate::port::host_mock;
use crate::tests::{dummy_task, setup_kernel};

fn worker(priority: u8) -> TaskId {
    spawn("worker", priority, 512, dummy_task, ptr::null_mut()).unwrap()
}

#[test]
fn scheduler_lock_defers_explicit_yield_until_outer_resume() {
    let _g = setup_kernel();
    let a = worker(4);
    let b = worker(4);
    assert_eq!(test_start_simulated(), a);
    suspend_scheduler();
    suspend_scheduler();
    yield_now();
    resume_scheduler();
    assert_eq!(current_task_id(), Some(a));
    resume_scheduler();
    assert_eq!(current_task_id(), Some(b));
}

#[test]
fn a_short_scheduler_lock_does_not_forfeit_the_time_slice() {
    let _g = setup_kernel();
    let a = worker(4);
    let b = worker(4);
    test_start_simulated();
    for _ in 1..TIME_SLICE_TICKS {
        suspend_scheduler();
        assert!(!on_tick_isr());
        resume_scheduler();
        assert_eq!(current_task_id(), Some(a));
    }
    suspend_scheduler();
    assert!(!on_tick_isr());
    resume_scheduler();
    assert_eq!(current_task_id(), Some(b));
}

#[test]
fn hook_requested_switch_respects_scheduler_lock() {
    let _g = setup_kernel();
    let a = worker(4);
    let b = worker(4);
    test_start_simulated();
    set_tick_hook(Some(|_| true));
    suspend_scheduler();
    assert!(!on_tick_isr());
    assert!(!host_mock::take_yield_pending());
    assert_eq!(current_task_id(), Some(a));
    resume_scheduler();
    assert_eq!(current_task_id(), Some(b));
}

#[test]
fn task_creation_reclaims_departed_workers_without_waiting_for_idle() {
    let _g = setup_kernel();
    let parent = worker(3);
    test_start_simulated();
    let baseline = SYSTEM_HEAP.stats();
    for _ in 0..MAX_TASKS * 2 {
        let child = worker(6);
        test_step_switch();
        assert_eq!(current_task_id(), Some(child));
        try_exit_current_task().unwrap();
        assert_eq!(current_task_id(), Some(parent));
        assert!(!task_is_alive(child));
    }
    reap_terminated_tasks();
    assert_eq!(SYSTEM_HEAP.stats().free_bytes, baseline.free_bytes);
    assert_eq!(task_resource_stats().reaped_tasks as usize, MAX_TASKS * 2);
}
