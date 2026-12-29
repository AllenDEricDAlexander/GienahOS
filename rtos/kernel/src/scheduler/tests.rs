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
fn late_irq_charges_one_task_and_dispatches_the_hook_only_once() {
    use core::sync::atomic::{AtomicU32, Ordering};
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let _g = setup_kernel();
    let a = worker(5);
    let b = worker(5);
    test_start_simulated();
    set_tick_hook(Some(|now| {
        assert!(port::in_interrupt());
        assert_eq!(now, 3 * TIME_SLICE_TICKS);
        CALLS.fetch_add(1, Ordering::Relaxed);
        false
    }));
    suspend_scheduler();
    assert!(!on_elapsed_ticks_isr(3 * TIME_SLICE_TICKS));
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    assert_eq!(task_info(a).unwrap().run_ticks, 3 * TIME_SLICE_TICKS);
    assert_eq!(task_info(b).unwrap().run_ticks, 0);
    assert_eq!(current_task_id(), Some(a));
    resume_scheduler();
    assert_eq!(current_task_id(), Some(b));
}

#[test]
fn late_irq_expires_crossed_deadlines_including_full_range_waits() {
    use crate::{BinarySemaphore, Timeout};
    static SEM: BinarySemaphore = BinarySemaphore::new();
    let _g = setup_kernel();
    set_external_tick_count(u32::MAX - 2);
    let id = worker(5);
    test_start_simulated();
    host_mock::set_yield_hook(Some(Box::new(move || {
        test_step_switch();
        assert!(!on_elapsed_ticks_isr(4));
        assert_eq!(tick_count(), 1);
        assert!(matches!(
            task_info(id).unwrap().state,
            TaskState::Blocked { .. }
        ));
        assert!(on_elapsed_ticks_isr(9));
        assert_eq!(tick_count(), 10);
        SEM.give_from_isr().0.unwrap();
    })));
    assert_eq!(SEM.take(Timeout::Ticks(5)), Err(KernelError::Timeout));
    assert!(SEM.try_take());
    host_mock::set_yield_hook(Some(Box::new(|| {
        test_step_switch();
        assert!(!on_elapsed_ticks_isr(u32::MAX - 1));
        assert!(on_tick_isr());
    })));
    delay_ticks(u32::MAX);
    assert_eq!(tick_count(), 9);
    assert_eq!(current_task_id(), Some(id));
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

#[test]
fn watermark_scan_is_bounded_and_rejects_retired_slots() {
    let _g = setup_kernel();
    let id = worker(5);
    let slot = id.slot_index();
    assert_eq!(task_identity(slot), Some((id, "worker")));
    assert!(task_identity(MAX_TASKS).is_none());
    port::with_critical_section(|| unsafe {
        let t = &state_mut().tcbs[slot];
        assert_eq!(t.scan_watermark(0), (64, false));
        assert_eq!(t.scan_watermark(64), (128, false));
        t.stack_bottom.add(16 + 143).write(0);
        assert_eq!(t.scan_watermark(128), (143, true));
    });
    assert_eq!(
        task_info_by_slot(slot).unwrap().stack_high_water_mark_bytes,
        143
    );
    test_start_simulated();
    try_exit_current_task().unwrap();
    let new = worker(5);
    assert_eq!(new.slot_index(), slot);
    assert_eq!(task_info(id), Err(KernelError::InvalidHandle));
    assert!(task_info(new).unwrap().stack_high_water_mark_bytes > 143);
}

#[test]
fn returning_stack_overflow_hook_quarantines_corrupted_tasks_and_never_resumes_sp() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    let _g = setup_kernel();

    static HITS: AtomicUsize = AtomicUsize::new(0);
    HITS.store(0, Ordering::SeqCst);
    fn returning_hook(_id: TaskId, _name: &'static str) {
        HITS.fetch_add(1, Ordering::SeqCst);
    }
    set_stack_overflow_hook(Some(returning_hook));

    let healthy = worker(3);
    let corrupt_ready = worker(7);
    let corrupt_running = worker(10);
    assert_eq!(test_start_simulated(), corrupt_running);

    // Also corrupt the next highest-priority Ready candidate's stack canary before switching.
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let ready_bottom = s.tcbs[corrupt_ready.slot_index()].stack_bottom as *mut u32;
        ptr::write_volatile(ready_bottom, 0xBAD0_C0DE);
    });

    // Simulate outgoing task overflowing its SP even while holding suspend_scheduler().
    suspend_scheduler();
    let bogus_sp = core::ptr::NonNull::<u8>::dangling().as_ptr();
    let next_sp = unsafe { switch_context(bogus_sp) };

    assert_ne!(next_sp, bogus_sp);
    assert_eq!(HITS.load(Ordering::SeqCst), 2);
    assert_eq!(current_task_id(), Some(healthy));
    assert!(!task_is_alive(corrupt_running));
    assert!(!task_is_alive(corrupt_ready));
    // Quarantined dynamic stacks must NOT be freed back into SYSTEM_HEAP because
    // a downward stack overflow may have corrupted the adjacent heap BlockHeader.
    assert_eq!(reap_terminated_tasks(), 0);
}
