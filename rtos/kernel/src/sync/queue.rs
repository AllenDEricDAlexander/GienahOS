//! Bounded Ring-Buffer Message Queue (`xQueueCreate`, `xQueueSend`, `xQueueReceive`).
//!
//! Supports blocking sends (when full) and blocking receives (when empty) with timeouts,
//! priority-ordered task wakeup, and non-blocking `*_from_isr` variants.

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;

use crate::port;
use crate::scheduler;
use crate::sync::{remaining_wait_ticks, WaitQueue};
use crate::task::{KernelError, TaskId, Timeout};

struct QueueInner<T, const N: usize> {
    buf: [MaybeUninit<T>; N],
    head: usize,
    tail: usize,
    len: usize,
    rx_waiters: WaitQueue,
    tx_waiters: WaitQueue,
}

impl<T, const N: usize> QueueInner<T, N> {
    const fn new() -> Self {
        // Safety: an array of `MaybeUninit<T>` requires no initialization.
        let buf = unsafe { MaybeUninit::<[MaybeUninit<T>; N]>::uninit().assume_init() };
        Self {
            buf,
            head: 0,
            tail: 0,
            len: 0,
            rx_waiters: WaitQueue::new(),
            tx_waiters: WaitQueue::new(),
        }
    }

    #[inline]
    fn push(&mut self, item: T) -> Result<(), T> {
        if self.len >= N || N == 0 {
            return Err(item);
        }
        self.buf[self.tail].write(item);
        self.tail = (self.tail + 1) % N;
        self.len += 1;
        Ok(())
    }

    #[inline]
    fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let item = unsafe { self.buf[self.head].assume_init_read() };
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(item)
    }
}

impl<T, const N: usize> Drop for QueueInner<T, N> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}

/// Thread- and ISR-safe generic RTOS Message Queue with static capacity `N`.
pub struct Queue<T, const N: usize> {
    inner: UnsafeCell<QueueInner<T, N>>,
}

unsafe impl<T: Send, const N: usize> Send for Queue<T, N> {}
unsafe impl<T: Send, const N: usize> Sync for Queue<T, N> {}

enum SendPoll<T> {
    Sent { preempt: bool },
    Full(T, KernelError),
    Blocked(TaskId, T),
}

enum RecvPoll<T> {
    Received { item: T, preempt: bool },
    Failed(KernelError),
    Blocked(TaskId),
}

impl<T, const N: usize> Default for Queue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Queue<T, N> {
    /// Construct a new empty queue (`xQueueCreate`). `const`-evaluatable for static globals!
    pub const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(QueueInner::new()),
        }
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Number of items currently buffered (`uxQueueMessagesWaiting`).
    pub fn len(&self) -> usize {
        port::with_critical_section(|| unsafe { (*self.inner.get()).len })
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_full(&self) -> bool {
        self.len() >= N
    }

    /// Non-blocking enqueue (`xQueueSend(..., 0)`). Returns `Err(item)` if full.
    pub fn try_send(&self, item: T) -> Result<(), T> {
        if self.send_from_isr(item)? {
            port::yield_cpu();
        }
        Ok(())
    }

    /// ISR-safe non-blocking enqueue (`xQueueSendFromISR`).
    /// Returns `Ok(higher_priority_task_woken)` on success or `Err(item)` if full.
    pub fn send_from_isr(&self, item: T) -> Result<bool, T> {
        port::assert_valid_isr_priority();
        port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            q.push(item)?;
            let woken = q.rx_waiters.signal_available_locked();
            Ok(woken)
        })
    }

    /// Enqueue `item`, blocking up to `timeout` if the queue is currently full (`xQueueSend`).
    /// On timeout or error, returns `Err((item, KernelError))` so ownership is never lost.
    pub fn send(&self, mut item: T, timeout: Timeout) -> Result<(), (T, KernelError)> {
        if N == 0 {
            return Err((item, KernelError::WouldBlock));
        }
        let start_tick = scheduler::tick_count();
        let blocking_allowed = scheduler::can_block();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let q = &mut *self.inner.get();
                match q.push(item) {
                    Ok(()) => {
                        let preempt = q.rx_waiters.signal_available_locked();
                        SendPoll::Sent { preempt }
                    }
                    Err(returned_item) => {
                        let now = scheduler::tick_count();
                        match remaining_wait_ticks(timeout, start_tick, now) {
                            Err(error) => SendPoll::Full(returned_item, error),
                            Ok(rem) if blocking_allowed => {
                                match q.tx_waiters.block_current_locked(rem) {
                                    Ok(cur) => SendPoll::Blocked(cur, returned_item),
                                    Err(err) => SendPoll::Full(returned_item, err),
                                }
                            }
                            Ok(_) => SendPoll::Full(returned_item, KernelError::NotInTaskContext),
                        }
                    }
                }
            });

            match poll {
                SendPoll::Sent { preempt } => {
                    if preempt {
                        port::yield_cpu();
                    }
                    return Ok(());
                }
                SendPoll::Full(ret, e) => return Err((ret, e)),
                SendPoll::Blocked(cur, returned_item) => {
                    item = returned_item;
                    port::yield_cpu();
                    if let Err(e) = port::with_critical_section(|| unsafe {
                        (*self.inner.get()).tx_waiters.remove(cur);
                        scheduler::wait_result_locked(cur)
                    }) {
                        return Err((item, e));
                    }
                }
            }
        }
    }

    /// Non-blocking dequeue (`xQueueReceive(..., 0)`).
    pub fn try_receive(&self) -> Option<T> {
        let (item, preempt) = self.receive_from_isr()?;
        if preempt {
            port::yield_cpu();
        }
        Some(item)
    }

    /// ISR-safe non-blocking dequeue (`xQueueReceiveFromISR`).
    /// Returns `Some((item, higher_priority_task_woken))` if an item was available.
    pub fn receive_from_isr(&self) -> Option<(T, bool)> {
        port::assert_valid_isr_priority();
        port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            let item = q.pop()?;
            let woken = q.tx_waiters.signal_available_locked();
            Some((item, woken))
        })
    }

    /// Dequeue an item, blocking up to `timeout` if the queue is currently empty (`xQueueReceive`).
    pub fn receive(&self, timeout: Timeout) -> Result<T, KernelError> {
        if N == 0 {
            return Err(KernelError::WouldBlock);
        }
        let start_tick = scheduler::tick_count();
        let blocking_allowed = scheduler::can_block();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let q = &mut *self.inner.get();
                if let Some(item) = q.pop() {
                    let preempt = q.tx_waiters.signal_available_locked();
                    return RecvPoll::Received { item, preempt };
                }

                let now = scheduler::tick_count();
                match remaining_wait_ticks(timeout, start_tick, now) {
                    Err(error) => RecvPoll::Failed(error),
                    Ok(rem) if blocking_allowed => match q.rx_waiters.block_current_locked(rem) {
                        Ok(cur) => RecvPoll::Blocked(cur),
                        Err(err) => RecvPoll::Failed(err),
                    },
                    Ok(_) => RecvPoll::Failed(KernelError::NotInTaskContext),
                }
            });

            match poll {
                RecvPoll::Received { item, preempt } => {
                    if preempt {
                        port::yield_cpu();
                    }
                    return Ok(item);
                }
                RecvPoll::Failed(e) => return Err(e),
                RecvPoll::Blocked(cur) => {
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe {
                        (*self.inner.get()).rx_waiters.remove(cur);
                        scheduler::wait_result_locked(cur)
                    })?;
                }
            }
        }
    }
}

impl<T: Copy, const N: usize> Queue<T, N> {
    /// Inspect the front element without removing it (`xQueuePeek(..., 0)`).
    pub fn peek(&self) -> Option<T> {
        port::with_critical_section(|| unsafe {
            let q = &*self.inner.get();
            if q.len == 0 {
                None
            } else {
                Some(q.buf[q.head].assume_init_read())
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{dummy_task, setup_kernel};
    use crate::{spawn, task_info, TaskState};
    use core::ptr;

    #[test]
    fn suspended_first_waiter_cannot_strand_data_or_capacity() {
        let _guard = setup_kernel();
        for receiving in [true, false] {
            scheduler::test_reset_kernel();
            let queue: Queue<u8, 1> = Queue::new();
            if !receiving {
                queue.try_send(3).unwrap();
            }
            let high = spawn("high", 9, 512, dummy_task, ptr::null_mut()).unwrap();
            let low = spawn("low", 5, 512, dummy_task, ptr::null_mut()).unwrap();
            scheduler::test_start_simulated();
            for id in [high, low] {
                port::with_critical_section(|| unsafe {
                    let q = &mut *queue.inner.get();
                    let list = if receiving {
                        &mut q.rx_waiters
                    } else {
                        &mut q.tx_waiters
                    };
                    assert_eq!(list.block_current_locked(None), Ok(id));
                });
                scheduler::test_step_switch();
            }
            if receiving {
                assert_eq!(queue.send_from_isr(9), Ok(true));
            } else {
                assert_eq!(queue.receive_from_isr(), Some((3, true)));
            }
            scheduler::suspend(high).unwrap();
            scheduler::test_step_switch();
            assert_eq!(scheduler::current_task_id(), Some(low));
            if receiving {
                assert_eq!(queue.try_receive(), Some(9));
                assert!(queue.is_empty());
            } else {
                queue.try_send(1).unwrap();
                assert!(queue.is_full());
            }
        }
    }

    #[test]
    fn expired_high_priority_receiver_does_not_steal_the_next_wakeup() {
        let _guard = setup_kernel();
        let queue: Queue<u8, 1> = Queue::new();
        let high = spawn("high", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        let low = spawn("low", 6, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        port::with_critical_section(|| unsafe {
            assert_eq!(
                (*queue.inner.get())
                    .rx_waiters
                    .block_current_locked(Some(1)),
                Ok(high)
            );
        });
        scheduler::test_step_switch();
        port::with_critical_section(|| unsafe {
            assert_eq!(
                (*queue.inner.get()).rx_waiters.block_current_locked(None),
                Ok(low)
            );
        });
        scheduler::test_step_switch();
        scheduler::on_tick_isr();
        assert_eq!(task_info(high).unwrap().state, TaskState::Ready);
        assert!(matches!(
            task_info(low).unwrap().state,
            TaskState::Blocked { .. }
        ));

        assert_eq!(queue.send_from_isr(23), Ok(true));
        assert_eq!(task_info(low).unwrap().state, TaskState::Ready);
        assert_eq!(queue.try_receive(), Some(23));
    }

    #[test]
    fn suspended_sender_does_not_consume_the_next_available_slot_notification() {
        let _guard = setup_kernel();
        let queue: Queue<u8, 1> = Queue::new();
        queue.try_send(1).unwrap();
        let high = spawn("high", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        let low = spawn("low", 6, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        port::with_critical_section(|| unsafe {
            assert_eq!(
                (*queue.inner.get()).tx_waiters.block_current_locked(None),
                Ok(high)
            );
        });
        scheduler::test_step_switch();
        port::with_critical_section(|| unsafe {
            assert_eq!(
                (*queue.inner.get()).tx_waiters.block_current_locked(None),
                Ok(low)
            );
        });
        scheduler::test_step_switch();
        scheduler::suspend(high).unwrap();

        assert_eq!(queue.receive_from_isr(), Some((1, true)));
        assert_eq!(task_info(high).unwrap().state, TaskState::Suspended);
        assert_eq!(task_info(low).unwrap().state, TaskState::Ready);
        assert_eq!(queue.try_send(2), Ok(()));
    }

    #[test]
    fn blocking_api_rejects_isr_and_masked_context_instead_of_suspending_a_task() {
        let _guard = setup_kernel();
        let queue: Queue<u8, 1> = Queue::new();
        let semaphore = crate::BinarySemaphore::new();
        let mutex = crate::RawMutex::new();
        let task = spawn("app", 5, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        port::host_mock::with_interrupt(|| {
            assert_eq!(scheduler::current_task_id(), None);
            assert!(!scheduler::can_block());
            assert_eq!(mutex.try_lock(), Err(KernelError::NotInTaskContext));
            assert_eq!(
                queue.receive(Timeout::Never),
                Err(KernelError::NotInTaskContext)
            );
            assert_eq!(
                semaphore.take(Timeout::Never),
                Err(KernelError::NotInTaskContext)
            );
            assert_eq!(
                scheduler::try_exit_current_task(),
                Err(KernelError::NotInTaskContext)
            );
            assert_eq!(queue.send_from_isr(1), Ok(false));
        });
        assert_eq!(task_info(task).unwrap().state, TaskState::Running);
        assert_eq!(queue.try_receive(), Some(1));
        port::with_critical_section(|| {
            assert!(!scheduler::can_block());
            assert_eq!(
                queue.receive(Timeout::Ticks(1)),
                Err(KernelError::NotInTaskContext)
            );
        });
        assert_eq!(task_info(task).unwrap().state, TaskState::Running);
        assert_eq!(
            Queue::<u8, 0>::new().receive(Timeout::Never),
            Err(KernelError::WouldBlock)
        );
    }

    #[test]
    fn single_send_wakes_only_highest_priority_waiter_in_fifo_order() {
        let _guard = setup_kernel();
        let queue: Queue<u8, 4> = Queue::new();
        let low = spawn("low", 4, 512, dummy_task, ptr::null_mut()).unwrap();
        let high1 = spawn("high1", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        let high2 = spawn("high2", 9, 512, dummy_task, ptr::null_mut()).unwrap();
        scheduler::test_start_simulated();
        for id in [high1, high2, low] {
            port::with_critical_section(|| unsafe {
                assert_eq!(
                    (*queue.inner.get()).rx_waiters.block_current_locked(None),
                    Ok(id)
                );
            });
            scheduler::test_step_switch();
        }

        assert_eq!(queue.send_from_isr(10), Ok(true));
        assert_eq!(task_info(high1).unwrap().state, TaskState::Ready);
        assert!(matches!(
            task_info(high2).unwrap().state,
            TaskState::Blocked { .. }
        ));
        assert!(matches!(
            task_info(low).unwrap().state,
            TaskState::Blocked { .. }
        ));

        assert_eq!(queue.send_from_isr(20), Ok(true));
        assert_eq!(task_info(high2).unwrap().state, TaskState::Ready);
        assert!(matches!(
            task_info(low).unwrap().state,
            TaskState::Blocked { .. }
        ));

        assert_eq!(queue.send_from_isr(30), Ok(true));
        assert_eq!(task_info(low).unwrap().state, TaskState::Ready);
    }
}
