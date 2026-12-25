//! Watchdog supervision for a single-core RTOS. Hardware is fed only when
//! idle runs, the system clock has advanced and every registered heartbeat
//! is within its deadline. Never feed from an exception or panic loop.
use core::cell::UnsafeCell;
use gienah_kernel::{port, scheduler, tick_count, KernelError};

#[derive(Clone, Copy)]
struct Heartbeat {
    last_tick: u32,
    budget: u32, // zero means unused
}

struct Monitor {
    clients: [Heartbeat; 6],
    feed: Option<fn()>,
    last_feed: u32,
    feeds: u32,
    expired: bool,
}

impl Monitor {
    const fn new() -> Self {
        Self {
            clients: [Heartbeat {
                last_tick: 0,
                budget: 0,
            }; 6],
            feed: None,
            last_feed: 0,
            feeds: 0,
            expired: false,
        }
    }

    fn check(&mut self, now: u32) -> Option<fn()> {
        let feed = self.feed?;
        if self.expired {
            return None;
        }
        if self
            .clients
            .iter()
            .any(|c| c.budget != 0 && now.wrapping_sub(c.last_tick) >= c.budget)
        {
            self.expired = true;
            return None;
        }
        if now.wrapping_sub(self.last_feed) < 100 {
            return None;
        }
        self.last_feed = now;
        self.feeds = self.feeds.wrapping_add(1);
        Some(feed)
    }

    fn heartbeat(&mut self, slot: usize, now: u32) {
        let c = &mut self.clients[slot];
        if now.wrapping_sub(c.last_tick) >= c.budget {
            self.expired = true;
        }
        c.last_tick = now;
    }
}

struct Cell(UnsafeCell<Monitor>);
// All mutations are serialized by the uniprocessor port. User hooks run outside.
unsafe impl Sync for Cell {}
static MONITOR: Cell = Cell(UnsafeCell::new(Monitor::new()));

fn with_monitor<T>(f: impl FnOnce(&mut Monitor) -> T) -> T {
    port::with_critical_section(|| unsafe { f(&mut *MONITOR.0.get()) })
}

pub fn enable(feed: fn()) {
    with_monitor(|m| {
        m.feed = Some(feed);
        m.last_feed = tick_count();
    });
    scheduler::set_idle_hook(Some(on_idle));
}

fn on_idle() {
    if let Some(feed) = with_monitor(|m| m.check(tick_count())) {
        feed();
    }
}

#[must_use = "dropping a client unregisters it"]
pub struct Client(usize);

impl Client {
    pub fn pulse(&self) {
        with_monitor(|m| m.heartbeat(self.0, tick_count()));
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        with_monitor(|m| m.clients[self.0].budget = 0);
    }
}

pub fn subscribe(budget_ticks: u32) -> Result<Client, KernelError> {
    if budget_ticks == 0 || budget_ticks > i32::MAX as u32 {
        return Err(KernelError::Timeout);
    }
    with_monitor(|m| {
        let index = m
            .clients
            .iter()
            .position(|c| c.budget == 0)
            .ok_or(KernelError::NoFreeSlots)?;
        m.clients[index] = Heartbeat {
            last_tick: tick_count(),
            budget: budget_ticks,
        };
        Ok(Client(index))
    })
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Status {
    pub enabled: bool,
    pub clients: usize,
    pub feeds: u32,
    pub expired: bool,
}

pub fn status() -> Status {
    with_monitor(|m| Status {
        enabled: m.feed.is_some(),
        clients: m.clients.iter().filter(|c| c.budget != 0).count(),
        feeds: m.feeds,
        expired: m.expired,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feed_needs_clock_and_all_clients_even_after_tick_wrap() {
        let mut m = Monitor::new();
        m.feed = Some(|| {});
        m.last_feed = u32::MAX - 50;
        m.clients[0] = Heartbeat {
            last_tick: m.last_feed,
            budget: 200,
        };
        m.clients[1] = m.clients[0];
        assert!(m.check(48).is_none());
        assert!(m.check(49).is_some());
        assert!(m.check(49).is_none());
        m.heartbeat(0, 100);
        assert!(m.check(149).is_none());
        assert!(m.expired);
        m.heartbeat(1, 150);
        assert!(m.check(250).is_none());
        assert_eq!(m.feeds, 1);
    }
}
