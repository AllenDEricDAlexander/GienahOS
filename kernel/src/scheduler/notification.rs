//! Direct task notifications. Each task owns 32 sticky bits; repeated
//! signals coalesce. Use a queue or counting semaphore for individual items.
//! No allocations or waiter search are needed on the interrupt path.

use super::{block_current_on_locked, state_mut, unblock_task_locked, wait_result_locked};
use crate::{port, sync::remaining_wait_ticks, KernelError, TaskId, Timeout};

/// Set bits from an interrupt. Returns whether a higher-priority task can
/// preempt the interrupted task. The kernel also pends the required switch.
/// Signals to a suspended task are retained but do not resume it.
pub fn notify_from_isr(id: TaskId, bits: u32) -> Result<bool, KernelError> {
    port::assert_valid_isr_priority();
    port::with_critical_section(|| unsafe {
        let s = state_mut();
        let slot = s.resolve_id(id)?;
        if slot == 0 {
            return Err(KernelError::InvalidHandle);
        }
        let t = &mut s.tcbs[slot];
        t.notifications |= bits;
        let wake = t.notify_mask & bits != 0;
        Ok(wake && unblock_task_locked(id))
    })
}

/// Set bits from a task. A stale handle never addresses a reused slot.
pub fn notify(id: TaskId, bits: u32) -> Result<(), KernelError> {
    if notify_from_isr(id, bits)? {
        port::yield_cpu();
    }
    Ok(())
}

/// Wait for any selected bit, consume all matching pending bits, and leave
/// other bits untouched. A zero mask is a no-op. Only the owning non-idle
/// task may wait. Immediate polls are permitted while scheduling is locked.
pub fn wait(mask: u32, timeout: Timeout) -> Result<u32, KernelError> {
    let id = super::current_task_id()
        .filter(|id| id.slot_index() != 0)
        .ok_or(KernelError::NotInTaskContext)?;
    if mask == 0 {
        return Ok(0);
    }
    let start = super::tick_count();
    let can_block = super::can_block();
    loop {
        let bits = port::with_critical_section(|| unsafe {
            let s = state_mut();
            let slot = s.resolve_id(id)?;
            let t = &mut s.tcbs[slot];
            let ready = t.notifications & mask;
            if ready != 0 {
                t.notifications &= !ready;
                return Ok(ready);
            }
            let rem = remaining_wait_ticks(timeout, start, s.tick_count)?;
            if !can_block {
                return Err(KernelError::NotInTaskContext);
            }
            // A unique nonzero queue tag keeps legacy WaitQueue entries
            // from mistaking this wait for their own.
            let key = core::ptr::addr_of!(t.notifications) as usize;
            block_current_on_locked(key, None, rem)?;
            state_mut().tcbs[slot].notify_mask = mask;
            Ok(0)
        })?;
        if bits != 0 {
            return Ok(bits);
        }
        port::yield_cpu();
        port::with_critical_section(|| unsafe { wait_result_locked(id) })?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{dummy_task, setup_kernel};
    use crate::{current_task_id, port::host_mock, scheduler, spawn, task_info, TaskState};
    use core::ptr;

    fn worker() -> TaskId {
        spawn("worker", 6, 512, dummy_task, ptr::null_mut()).unwrap()
    }

    #[test]
    fn sticky_bits_are_selective_and_scoped_to_one_incarnation() {
        let _g = setup_kernel();
        assert_eq!(wait(1, Timeout::Never), Err(KernelError::NotInTaskContext));
        let old = worker();
        notify(old, 0b1011).unwrap();
        notify(old, 1).unwrap();
        scheduler::test_start_simulated();
        assert_eq!(wait(3, Timeout::Immediate), Ok(3));
        assert_eq!(wait(1, Timeout::Immediate), Err(KernelError::WouldBlock));
        assert_eq!(wait(0, Timeout::Never), Ok(0));
        scheduler::try_exit_current_task().unwrap();
        let idle = current_task_id().unwrap();
        assert_eq!(notify(idle, 1), Err(KernelError::InvalidHandle));
        let new = worker();
        assert_eq!(new.slot_index(), old.slot_index());
        assert_eq!(notify(old, 4), Err(KernelError::InvalidHandle));
        scheduler::test_step_switch();
        assert_eq!(
            wait(u32::MAX, Timeout::Immediate),
            Err(KernelError::WouldBlock)
        );
    }

    #[test]
    fn irq_only_wakes_a_matching_wait_and_late_bits_remain_pending() {
        let _g = setup_kernel();
        scheduler::set_external_tick_count(u32::MAX - 1);
        let id = worker();
        scheduler::test_start_simulated();
        host_mock::set_yield_hook(Some(Box::new(move || {
            scheduler::test_step_switch();
            host_mock::with_interrupt(|| {
                assert_eq!(
                    wait(1, Timeout::Immediate),
                    Err(KernelError::NotInTaskContext)
                );
                assert!(!notify_from_isr(id, 4).unwrap());
                assert!(matches!(
                    task_info(id).unwrap().state,
                    TaskState::Blocked { .. }
                ));
                assert!(notify_from_isr(id, 1).unwrap());
                assert!(!notify_from_isr(id, 2).unwrap());
            });
        })));
        assert_eq!(wait(3, Timeout::Never), Ok(3));
        assert_eq!(wait(4, Timeout::Immediate), Ok(4));
        host_mock::set_yield_hook(Some(Box::new(move || {
            scheduler::test_step_switch();
            assert!(!scheduler::on_tick_isr());
            assert!(scheduler::on_tick_isr());
            assert!(!notify_from_isr(id, 1).unwrap());
        })));
        assert_eq!(wait(1, Timeout::Ticks(2)), Err(KernelError::Timeout));
        assert_eq!(wait(1, Timeout::Immediate), Ok(1));
    }

    #[test]
    fn sending_does_not_interrupt_delay_or_resume_suspended_task() {
        let _g = setup_kernel();
        let id = worker();
        scheduler::test_start_simulated();
        host_mock::set_yield_hook(Some(Box::new(move || {
            scheduler::test_step_switch();
            assert!(!notify_from_isr(id, 1).unwrap());
            assert!(!scheduler::on_tick_isr());
            scheduler::suspend(id).unwrap();
            assert!(!notify_from_isr(id, 2).unwrap());
            assert_eq!(task_info(id).unwrap().state, TaskState::Suspended);
            scheduler::resume(id).unwrap();
        })));
        scheduler::delay_ticks(8);
        assert_eq!(wait(3, Timeout::Immediate), Ok(3));
    }
}
