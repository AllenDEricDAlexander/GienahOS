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
    Full(T, Result<(), KernelError>),
    Blocked(TaskId, T),
}

enum RecvPoll<T> {
    Received { item: T, preempt: bool },
    Failed(KernelError),
    Blocked(TaskId),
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
        let mut preempt = false;
        let res = port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            q.push(item)?;
            if let Some(waiter) = q.rx_waiters.pop_highest_priority_locked() {
                preempt = scheduler::unblock_task_locked(waiter);
            }
            Ok(())
        });
        if preempt {
            port::yield_cpu();
        }
        res
    }

    /// ISR-safe non-blocking enqueue (`xQueueSendFromISR`).
    /// Returns `Ok(higher_priority_task_woken)` on success or `Err(item)` if full.
    pub fn send_from_isr(&self, item: T) -> Result<bool, T> {
        port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            q.push(item)?;
            let woken = if let Some(waiter) = q.rx_waiters.pop_highest_priority_locked() {
                scheduler::unblock_task_locked(waiter)
            } else {
                false
            };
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
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let q = &mut *self.inner.get();
                match q.push(item) {
                    Ok(()) => {
                        let preempt = if let Some(waiter) = q.rx_waiters.pop_highest_priority_locked() {
                            scheduler::unblock_task_locked(waiter)
                        } else {
                            false
                        };
                        SendPoll::Sent { preempt }
                    }
                    Err(returned_item) => {
                        let now = scheduler::tick_count();
                        match remaining_wait_ticks(timeout, start_tick, now) {
                            Err(()) => {
                                let err = if timeout == Timeout::Immediate {
                                    KernelError::WouldBlock
                                } else {
                                    KernelError::Timeout
                                };
                                SendPoll::Full(returned_item, Err(err))
                            }
                            Ok(rem) => match scheduler::current_task_id() {
                                Some(cur) => {
                                    q.tx_waiters.insert(cur);
                                    scheduler::block_current_task_locked(rem);
                                    SendPoll::Blocked(cur, returned_item)
                                }
                                None => SendPoll::Full(returned_item, Err(KernelError::NotInTaskContext)),
                            },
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
                SendPoll::Full(ret, Err(e)) => return Err((ret, e)),
                SendPoll::Full(_, Ok(())) => unreachable!(),
                SendPoll::Blocked(cur, returned_item) => {
                    item = returned_item;
                    port::yield_cpu();
                    port::with_critical_section(|| unsafe {
                        (*self.inner.get()).tx_waiters.remove(cur);
                    });
                }
            }
        }
    }

    /// Non-blocking dequeue (`xQueueReceive(..., 0)`).
    pub fn try_receive(&self) -> Option<T> {
        let mut preempt = false;
        let out = port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            let item = q.pop()?;
            if let Some(waiter) = q.tx_waiters.pop_highest_priority_locked() {
                preempt = scheduler::unblock_task_locked(waiter);
            }
            Some(item)
        });
        if preempt {
            port::yield_cpu();
        }
        out
    }

    /// ISR-safe non-blocking dequeue (`xQueueReceiveFromISR`).
    /// Returns `Some((item, higher_priority_task_woken))` if an item was available.
    pub fn receive_from_isr(&self) -> Option<(T, bool)> {
        port::with_critical_section(|| unsafe {
            let q = &mut *self.inner.get();
            let item = q.pop()?;
            let woken = if let Some(waiter) = q.tx_waiters.pop_highest_priority_locked() {
                scheduler::unblock_task_locked(waiter)
            } else {
                false
            };
            Some((item, woken))
        })
    }

    /// Dequeue an item, blocking up to `timeout` if the queue is currently empty (`xQueueReceive`).
    pub fn receive(&self, timeout: Timeout) -> Result<T, KernelError> {
        let start_tick = scheduler::tick_count();
        loop {
            let poll = port::with_critical_section(|| unsafe {
                let q = &mut *self.inner.get();
                if let Some(item) = q.pop() {
                    let preempt = if let Some(waiter) = q.tx_waiters.pop_highest_priority_locked() {
                        scheduler::unblock_task_locked(waiter)
                    } else {
                        false
                    };
                    return RecvPoll::Received { item, preempt };
                }

                let now = scheduler::tick_count();
                match remaining_wait_ticks(timeout, start_tick, now) {
                    Err(()) => {
                        if timeout == Timeout::Immediate {
                            RecvPoll::Failed(KernelError::WouldBlock)
                        } else {
                            RecvPoll::Failed(KernelError::Timeout)
                        }
                    }
                    Ok(rem) => match scheduler::current_task_id() {
                        Some(cur) => {
                            q.rx_waiters.insert(cur);
                            scheduler::block_current_task_locked(rem);
                            RecvPoll::Blocked(cur)
                        }
                        None => RecvPoll::Failed(KernelError::NotInTaskContext),
                    },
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
                    });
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
