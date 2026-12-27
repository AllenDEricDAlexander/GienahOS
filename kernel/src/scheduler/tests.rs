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
#[test]
fn a_late_producer_cannot_reverse_a_wait_deadline() {
    use crate::{BinarySemaphore, Queue, Timeout};
    let _g = setup_kernel();
    static Q: Queue<u8, 1> = Queue::new();
    static SEM: BinarySemaphore = BinarySemaphore::new();
    set_external_tick_count(u32::MAX);
    worker(6);
    test_start_simulated();
    host_mock::set_yield_hook(Some(Box::new(|| {
        test_step_switch();
        assert!(on_tick_isr());
        // The deadline already made the consumer ready. It has not run yet.
        Q.send_from_isr(7).unwrap();
    })));
    assert_eq!(Q.receive(Timeout::Ticks(1)), Err(KernelError::Timeout));
    assert_eq!(Q.try_receive(), Some(7));
    host_mock::set_yield_hook(Some(Box::new(|| {
        test_step_switch();
        assert!(on_tick_isr());
        SEM.give_from_isr().0.unwrap();
    })));
    assert_eq!(SEM.take(Timeout::Ticks(1)), Err(KernelError::Timeout));
    assert!(SEM.try_take());
    Q.try_send(1).unwrap();
    host_mock::set_yield_hook(Some(Box::new(|| {
        test_step_switch();
        assert!(on_tick_isr());
        assert_eq!(Q.receive_from_isr().unwrap().0, 1);
    })));
    assert_eq!(Q.send(2, Timeout::Ticks(1)), Err((2, KernelError::Timeout)));
    assert!(Q.is_empty());
}

#[test]
fn a_signal_before_timeout_is_valid_even_if_dispatch_is_late() {
    use crate::{BinarySemaphore, Timeout};
    let _g = setup_kernel();
    static SEM: BinarySemaphore = BinarySemaphore::new();
    worker(6);
    test_start_simulated();
    host_mock::set_yield_hook(Some(Box::new(|| {
        test_step_switch();
        SEM.give_from_isr().0.unwrap();
        on_tick_isr();
        on_tick_isr();
    })));
    assert_eq!(SEM.take(Timeout::Ticks(1)), Ok(()));
}
