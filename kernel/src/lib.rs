//! # `gienah-kernel` — Pure Microkernel Core of GienahOS
//!
//! Strictly minimal, zero-dependency real-time microkernel providing ONLY core mechanisms:
//! - **Arch Portable Layer** (`port`: `xtensa-lx106`, `cortex-m3`, `host-mock`)
//! - **O(1) Preemptive Priority + Round-Robin Scheduler** (`scheduler`, `task`)
//! - **Core IPC & Synchronization** (`sync`: `Queue`, `Semaphore`, Priority-Inheriting `Mutex`)
//! - **Coalescing `heap_4` Dynamic Memory Allocator** (`heap`)
//!
//! Higher-level OS services (Console/Logging, Interactive Shell, Software Timers, EventGroups)
//! live in the chip-agnostic `gienah-os` crate layered above `gienah-kernel` and `gienah-hal`.

#![cfg_attr(not(test), no_std)]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod config;
pub mod heap;
pub mod port;
pub mod scheduler;
pub mod sync;
pub mod task;

pub use heap::{GienahHeap, HeapStats, SystemHeapProxy, SYSTEM_HEAP};
#[cfg(feature = "alloc")]
pub use scheduler::{spawn, spawn_closure};
pub use scheduler::{
    context_switch_count, current_task_id, delay_ms, delay_ticks, delay_until, exit_current_task,
    list_tasks, resume, resume_scheduler, set_external_tick_count, set_idle_hook,
    set_stack_overflow_hook, set_task_priority, set_tick_hook, spawn_static, start_scheduler,
    suspend, suspend_scheduler, task_info, tick_count, yield_now,
};
pub use sync::mutex::{Mutex, MutexGuard, RawMutex};
pub use sync::queue::Queue;
pub use sync::semaphore::{BinarySemaphore, CountingSemaphore};
pub use task::{KernelError, Priority, TaskId, TaskInfo, TaskState, Timeout};

#[cfg(test)]
mod tests {
    use super::*;
    use core::alloc::Layout;
    use core::ptr;
    use std::sync::Mutex as StdMutex;

    static TEST_LOCK: StdMutex<()> = StdMutex::new(());

    struct KernelTestGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    fn setup_kernel() -> KernelTestGuard {
        let guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        scheduler::test_reset_kernel();
        KernelTestGuard(guard)
    }

    fn dummy_task(_arg: *mut ()) {}

    #[test]
    fn heap_alloc_dealloc_and_full_coalescing() {
        let heap: GienahHeap<4096> = GienahHeap::new();
        heap.init();
        let initial = heap.stats();
        assert!(initial.total_bytes >= 3900);
        assert_eq!(initial.free_bytes, initial.total_bytes);

        let l1 = Layout::from_size_align(256, 16).unwrap();
        let l2 = Layout::from_size_align(512, 32).unwrap();
        let l3 = Layout::from_size_align(128, 64).unwrap();

        let p1 = heap.allocate(l1).expect("alloc 1");
        let p2 = heap.allocate(l2).expect("alloc 2");
        let p3 = heap.allocate(l3).expect("alloc 3");
        assert_eq!((p1.as_ptr() as usize) % 16, 0);
        assert_eq!((p2.as_ptr() as usize) % 32, 0);
        assert_eq!((p3.as_ptr() as usize) % 64, 0);

        unsafe {
            heap.deallocate(p2);
            heap.deallocate(p1);
            heap.deallocate(p3);
        }

        let after = heap.stats();
        assert_eq!(after.active_allocations, 0);
        assert_eq!(after.free_bytes, initial.total_bytes);

        let big = Layout::from_size_align(initial.total_bytes - 64, 16).unwrap();
        let p_big = heap.allocate(big).expect("coalesced full-arena allocation");
        unsafe { heap.deallocate(p_big) };
        assert_eq!(heap.stats().free_bytes, initial.total_bytes);
    }

    #[test]
    fn preemptive_priority_round_robin_and_task_listing() {
        let _g = setup_kernel();

        let t_low = spawn("low", 2, 512, dummy_task, ptr::null_mut()).unwrap();
        let t_rr1 = spawn("rr1", 5, 512, dummy_task, ptr::null_mut()).unwrap();
        let t_rr2 = spawn("rr2", 5, 512, dummy_task, ptr::null_mut()).unwrap();

        let first = scheduler::test_start_simulated();
        assert_eq!(first, t_rr1);

        let mut snap = [TaskInfo {
            id: first,
            name: "",
            state: TaskState::Unused,
            base_priority: 0,
            effective_priority: 0,
            stack_size: 0,
            stack_high_water_mark_bytes: 0,
            run_ticks: 0,
        }; 8];
        // IDLE + low + rr1 + rr2 = 4 active tasks
        assert_eq!(list_tasks(&mut snap), 4);

        for _ in 0..(config::TIME_SLICE_TICKS - 1) {
            assert!(!scheduler::on_tick_isr());
            assert_eq!(current_task_id(), Some(t_rr1));
        }

        assert!(scheduler::on_tick_isr());
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(t_rr2));

        let t_high = spawn("high", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        assert!(port::host_mock::take_yield_pending());
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(t_high));

        suspend(t_high).unwrap();
        suspend(t_rr1).unwrap();
        suspend(t_rr2).unwrap();
        assert_eq!(current_task_id(), Some(t_low));

        resume(t_high).unwrap();
        assert!(port::host_mock::take_yield_pending());
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(t_high));
    }

    #[test]
    fn delay_ticks_and_stack_watermark() {
        let _g = setup_kernel();
        let t_worker = spawn("worker", 4, 512, dummy_task, ptr::null_mut()).unwrap();
        assert_eq!(scheduler::test_start_simulated(), t_worker);
        assert!(task_info(t_worker).unwrap().stack_high_water_mark_bytes > 200);

        port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(|| {
            scheduler::test_step_switch();
            assert_eq!(current_task_id().unwrap().slot_index(), 0);
            assert!(!scheduler::on_tick_isr());
            assert!(!scheduler::on_tick_isr());
            assert!(scheduler::on_tick_isr());
        })));

        delay_ticks(3);
        assert_eq!(tick_count(), 3);
        assert_eq!(current_task_id(), Some(t_worker));
    }

    #[test]
    fn queue_fifo_blocking_isr_wakeup_and_timeout() {
        let _g = setup_kernel();
        static QUEUE: Queue<u32, 4> = Queue::new();
        while QUEUE.try_receive().is_some() {}

        let t_consumer = spawn("consumer", 6, 512, dummy_task, ptr::null_mut()).unwrap();
        assert_eq!(scheduler::test_start_simulated(), t_consumer);

        QUEUE.try_send(10).unwrap();
        QUEUE.try_send(20).unwrap();
        assert_eq!(QUEUE.try_receive(), Some(10));
        assert_eq!(QUEUE.try_receive(), Some(20));

        port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(|| {
            scheduler::test_step_switch();
            for _ in 0..4 {
                scheduler::on_tick_isr();
            }
        })));
        assert_eq!(QUEUE.receive(Timeout::Ticks(4)), Err(KernelError::Timeout));

        port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(|| {
            scheduler::test_step_switch();
            scheduler::on_tick_isr();
            assert!(QUEUE.send_from_isr(99).unwrap());
        })));
        assert_eq!(QUEUE.receive(Timeout::Ticks(10)), Ok(99));
    }

    #[test]
    fn binary_and_counting_semaphores() {
        let _g = setup_kernel();
        let bin = BinarySemaphore::new();
        bin.give().unwrap();
        assert_eq!(bin.give(), Err(KernelError::WouldBlock));
        assert!(bin.try_take());

        let sem = CountingSemaphore::new(2, 3);
        sem.give().unwrap();
        assert_eq!(sem.count(), 3);
        sem.take(Timeout::Immediate).unwrap();
        assert_eq!(sem.count(), 2);
    }

    #[test]
    fn mutex_priority_inheritance_prevents_priority_inversion() {
        let _g = setup_kernel();
        static SHARED: Mutex<u32> = Mutex::new(0);

        let t_low = spawn("low", 2, 512, dummy_task, ptr::null_mut()).unwrap();
        let t_med = spawn("med", 6, 512, dummy_task, ptr::null_mut()).unwrap();
        let t_high = spawn("high", 10, 512, dummy_task, ptr::null_mut()).unwrap();

        suspend(t_med).unwrap();
        suspend(t_high).unwrap();
        assert_eq!(scheduler::test_start_simulated(), t_low);

        SHARED.raw.lock(Timeout::Immediate).unwrap();
        resume(t_med).unwrap();
        resume(t_high).unwrap();
        scheduler::test_step_switch();
        assert_eq!(current_task_id(), Some(t_high));

        port::host_mock::set_yield_hook(Some(alloc::boxed::Box::new(move || {
            scheduler::test_step_switch();
            assert_eq!(current_task_id(), Some(t_low));
            assert_eq!(task_info(t_low).unwrap().effective_priority, 10);
            port::host_mock::set_yield_hook(None);
            SHARED.raw.unlock().unwrap();
        })));

        let mut guard = SHARED.lock(Timeout::Ticks(20)).unwrap();
        assert_eq!(task_info(t_low).unwrap().effective_priority, 2);
        *guard += 42;
    }

    #[test]
    fn dual_level_stack_overflow_detection() {
        use core::sync::atomic::{AtomicUsize, Ordering};
        let _g = setup_kernel();

        static OVERFLOW_HITS: AtomicUsize = AtomicUsize::new(0);
        OVERFLOW_HITS.store(0, Ordering::SeqCst);

        fn on_overflow(_id: TaskId, _name: &'static str) {
            OVERFLOW_HITS.fetch_add(1, Ordering::SeqCst);
        }
        set_stack_overflow_hook(Some(on_overflow));

        static mut TEST_STACK: [u8; 256] = [0; 256];
        let (tid, bogus_sp) = unsafe {
            let stack_ptr = ptr::addr_of_mut!(TEST_STACK);
            let id = spawn_static("guarded", 5, &mut *stack_ptr, dummy_task, ptr::null_mut())
                .unwrap();
            (id, stack_ptr as *const u8)
        };
        assert_eq!(scheduler::test_start_simulated(), tid);

        // 1. Level-1 SP out-of-bounds jump (e.g. giant frame skipping over the 16-byte guard band!)
        scheduler::verify_current_stack_sp(bogus_sp);
        assert_eq!(OVERFLOW_HITS.load(Ordering::SeqCst), 1);

        // 2. Level-2 16-byte bottom guard band corruption caught on next tick ISR even without switching!
        unsafe {
            let base = ((ptr::addr_of_mut!(TEST_STACK) as usize + 3) & !3) as *mut u32;
            // Corrupt the 4th guard word (+12 bytes from bottom) — single-word canary would have MISSED this!
            ptr::write_volatile(base.add(3), 0xDEAD_BEEF);
        }
        scheduler::on_tick_isr();
        assert_eq!(OVERFLOW_HITS.load(Ordering::SeqCst), 2);
    }
}
