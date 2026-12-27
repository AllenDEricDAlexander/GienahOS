//! Watchdog supervision for a single-core RTOS. Hardware is fed only when
//! idle runs, the system clock has advanced and every registered heartbeat
//! is within its deadline. Never feed from an exception or panic loop.
use core::cell::UnsafeCell;
use gienah_kernel::{port, scheduler, tick_count, KernelError};

pub const MAX_CLIENTS: usize = 6;
const FEED_INTERVAL_TICKS: u32 = 100;

#[derive(Clone, Copy)]
struct Heartbeat {
    name: Option<&'static str>,
    last_tick: u32,
    budget: u32, // zero means unused
}

impl Heartbeat {
    const EMPTY: Self = Self {
        name: None,
        last_tick: 0,
        budget: 0,
    };

    fn snapshot(&self, slot: usize, now: u32) -> Option<ClientStatus> {
        if self.budget == 0 {
            return None;
        }
        Some(ClientStatus {
            slot,
            name: self.name.unwrap_or("unnamed"),
            budget_ticks: self.budget,
            age_ticks: now.wrapping_sub(self.last_tick),
        })
    }
}

/// Snapshot of a currently registered heartbeat, sampled at one kernel tick.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct ClientStatus {
    pub slot: usize,
    pub name: &'static str,
    pub budget_ticks: u32,
    pub age_ticks: u32,
}

/// The first missed heartbeat. This record is retained until system reset,
/// including when the original client subsequently pulses or is dropped.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct ExpiredClient {
    pub slot: usize,
    pub name: &'static str,
    pub budget_ticks: u32,
    pub age_ticks: u32,
    pub detected_at: u32,
}

struct Monitor {
    clients: [Heartbeat; MAX_CLIENTS],
    feed: Option<fn()>,
    last_feed: u32,
    feeds: u32,
    first_expired: Option<ExpiredClient>,
}

impl Monitor {
    const fn new() -> Self {
        Self {
            clients: [Heartbeat::EMPTY; MAX_CLIENTS],
            feed: None,
            last_feed: 0,
            feeds: 0,
            first_expired: None,
        }
    }

    /// Check before any operation can change a heartbeat's deadline. If
    /// several deadlines have elapsed, record the earliest, breaking ties
    /// by slot order. All ages use the same tick and wrapping arithmetic.
    fn observe(&mut self, now: u32) {
        if self.first_expired.is_some() {
            return;
        }
        let mut first = None;
        let mut longest_overdue = 0;
        for (slot, client) in self.clients.iter().enumerate() {
            let age = now.wrapping_sub(client.last_tick);
            if client.budget != 0 && age >= client.budget {
                let overdue = age - client.budget;
                if first.is_none() || overdue > longest_overdue {
                    first = Some(slot);
                    longest_overdue = overdue;
                }
            }
        }
        if let Some(slot) = first {
            let client = &self.clients[slot];
            self.first_expired = Some(ExpiredClient {
                slot,
                name: client.name.unwrap_or("unnamed"),
                budget_ticks: client.budget,
                age_ticks: now.wrapping_sub(client.last_tick),
                detected_at: now,
            });
        }
    }

    fn check(&mut self, now: u32) -> Option<fn()> {
        let feed = self.feed?;
        self.observe(now);
        if self.first_expired.is_some() || now.wrapping_sub(self.last_feed) < FEED_INTERVAL_TICKS {
            return None;
        }
        self.last_feed = now;
        self.feeds = self.feeds.wrapping_add(1);
        Some(feed)
    }

    fn heartbeat(&mut self, slot: usize, now: u32) {
        self.observe(now);
        self.clients[slot].last_tick = now;
    }

    fn unregister(&mut self, slot: usize, now: u32) {
        self.observe(now);
        self.clients[slot] = Heartbeat::EMPTY;
    }

    fn register(
        &mut self,
        name: &'static str,
        budget_ticks: u32,
        now: u32,
    ) -> Result<usize, KernelError> {
        if !(1..=i32::MAX as u32).contains(&budget_ticks) {
            return Err(KernelError::Timeout);
        }
        self.observe(now);
        let slot = self
            .clients
            .iter()
            .position(|c| c.budget == 0)
            .ok_or(KernelError::NoFreeSlots)?;
        self.clients[slot] = Heartbeat {
            name: Some(name),
            last_tick: now,
            budget: budget_ticks,
        };
        Ok(slot)
    }

    fn status(&mut self, now: u32) -> Status {
        self.observe(now);
        Status {
            enabled: self.feed.is_some(),
            clients: self.clients.iter().filter(|c| c.budget != 0).count(),
            feeds: self.feeds,
            expired: self.first_expired.is_some(),
        }
    }

    fn diagnostics(&mut self, now: u32, out: &mut [ClientStatus]) -> Diagnostics {
        let status = self.status(now);
        let clients = self
            .clients
            .iter()
            .enumerate()
            .filter_map(|(slot, c)| c.snapshot(slot, now));
        for (record, client) in out.iter_mut().zip(clients) {
            *record = client;
        }
        Diagnostics {
            status,
            first_expired: self.first_expired,
        }
    }
}

struct Cell(UnsafeCell<Monitor>);
// All mutations are serialized by the uniprocessor port.
unsafe impl Sync for Cell {}
static MONITOR: Cell = Cell(UnsafeCell::new(Monitor::new()));

fn with_monitor<T>(f: impl FnOnce(&mut Monitor) -> T) -> T {
    port::with_critical_section(|| unsafe { f(&mut *MONITOR.0.get()) })
}

/// Install the bounded hardware feed operation, which must not block. Idle
/// calls it with interrupts masked so a validated feed cannot survive a
/// preemption across a client's deadline. A latched fault survives re-enabling.
pub fn enable(feed: fn()) {
    with_monitor(|m| {
        m.feed = Some(feed);
        let now = tick_count();
        m.observe(now);
        m.last_feed = now;
    });
    scheduler::set_idle_hook(Some(on_idle));
}

fn on_idle() {
    port::with_critical_section(|| {
        // End the mutable monitor borrow before invoking the hardware hook.
        let feed = unsafe { &mut *MONITOR.0.get() }.check(tick_count());
        if let Some(feed) = feed {
            feed();
        }
    });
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
        with_monitor(|m| m.unregister(self.0, tick_count()));
    }
}

/// Compatibility entry point for unnamed clients.
pub fn subscribe(budget_ticks: u32) -> Result<Client, KernelError> {
    subscribe_named("unnamed", budget_ticks)
}

/// Register a heartbeat with a static name and a wrap-safe tick budget.
/// The deadline is exclusive. A pulse at exactly the deadline is late.
pub fn subscribe_named(name: &'static str, budget_ticks: u32) -> Result<Client, KernelError> {
    with_monitor(|m| m.register(name, budget_ticks, tick_count()).map(Client))
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Status {
    pub enabled: bool,
    pub clients: usize,
    pub feeds: u32,
    pub expired: bool,
}

pub fn status() -> Status {
    with_monitor(|m| m.status(tick_count()))
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Diagnostics {
    pub status: Status,
    pub first_expired: Option<ExpiredClient>,
}

/// Snapshot the monitor and current clients at one tick. Fills the first
/// min(out.len(), status.clients) slots in registration slot order, leaving
/// any trailing output unchanged.
pub fn diagnostics(out: &mut [ClientStatus]) -> Diagnostics {
    with_monitor(|m| m.diagnostics(tick_count(), out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn feed_needs_clock_and_all_clients_even_after_tick_wrap() {
        let mut m = Monitor::new();
        m.feed = Some(|| {});
        m.last_feed = u32::MAX - 50;
        m.register("keys", 200, m.last_feed).unwrap();
        m.register("io", 200, m.last_feed).unwrap();
        assert!(m.check(48).is_none());
        assert!(m.check(49).is_some());
        assert!(m.check(49).is_none());
        m.heartbeat(0, 100);
        assert!(m.check(149).is_none());
        let expired = m.first_expired.unwrap();
        assert_eq!(expired.name, "io");
        assert_eq!(expired.age_ticks, 200);
        assert_eq!(expired.detected_at, 149);
        m.heartbeat(1, 150);
        assert!(m.check(250).is_none());
        assert_eq!(m.first_expired, Some(expired));
        assert_eq!(m.feeds, 1);
    }

    #[test]
    fn deadline_miss_cannot_be_hidden_by_a_late_pulse_or_unregister() {
        let mut m = Monitor::new();
        m.feed = Some(|| {});
        let a = m.register("shell", 10, 100).unwrap();
        m.heartbeat(a, 109);
        m.unregister(a, 118);
        assert!(!m.status(118).expired);

        let b = m.register("sensor", 10, 120).unwrap();
        assert_eq!(a, b);
        m.unregister(b, 130);
        let first = m.first_expired.unwrap();
        assert_eq!(first.name, "sensor");
        assert_eq!(first.age_ticks, 10);
        assert_eq!(m.status(130).clients, 0);

        let c = m.register("replacement", 10, 140).unwrap();
        assert_eq!(b, c);
        m.heartbeat(c, 150);
        assert_eq!(m.first_expired, Some(first));
        assert!(m.check(300).is_none());

        let mut retry = Monitor::new();
        let d = retry.register("net", 5, 10).unwrap();
        retry.heartbeat(d, 15);
        assert_eq!(retry.first_expired.unwrap().name, "net");
        assert!(retry.status(15).expired);
    }

    #[test]
    fn earliest_missed_deadline_wins_even_when_a_different_client_reports() {
        let mut m = Monitor::new();
        let latest = m.register("late", 30, 0).unwrap();
        m.register("earliest", 10, 0).unwrap();
        m.register("tie", 10, 0).unwrap();
        m.heartbeat(latest, 35);
        let missed = m.first_expired.unwrap();
        assert_eq!(missed.name, "earliest");
        assert_eq!(missed.slot, 1);
        assert_eq!(missed.budget_ticks, 10);
        assert_eq!(missed.age_ticks, 35);
        assert_eq!(missed.detected_at, 35);
    }

    #[test]
    fn diagnostics_detects_an_expired_client_before_idle_can_run() {
        let mut m = Monitor::new();
        m.feed = Some(|| {});
        let slot = m.register("io", 20, u32::MAX - 9).unwrap();
        let mut out = [ClientStatus::default(); 1];
        assert!(m.diagnostics(9, &mut out).first_expired.is_none());
        assert_eq!(out[0].age_ticks, 19);

        // The equality boundary crosses the tick counter wrap, and no idle
        // feed, pulse or unregister operation has observed it yet.
        let snapshot = m.diagnostics(10, &mut out);
        assert!(snapshot.status.expired);
        assert_eq!(out[0].age_ticks, 20);
        assert_eq!(
            snapshot.first_expired,
            Some(ExpiredClient {
                slot,
                name: "io",
                budget_ticks: 20,
                age_ticks: 20,
                detected_at: 10,
            })
        );
        m.heartbeat(slot, 11);
        let current = m.diagnostics(12, &mut out);
        assert_eq!(out[0].age_ticks, 1);
        assert_eq!(current.first_expired, snapshot.first_expired);
        assert!(m.check(100).is_none());
    }

    #[test]
    fn registration_limits_and_diagnostic_snapshot_cover_wrap_and_truncation() {
        let mut m = Monitor::new();
        m.feed = Some(|| {});
        assert_eq!(m.register("bad", 0, 0), Err(KernelError::Timeout));
        assert_eq!(
            m.register("too long", i32::MAX as u32 + 1, 0),
            Err(KernelError::Timeout)
        );
        let now = u32::MAX - 10;
        for _ in 0..MAX_CLIENTS {
            m.register("worker", i32::MAX as u32, now).unwrap();
        }
        assert_eq!(m.register("extra", 1, now), Err(KernelError::NoFreeSlots));
        let mut out = [ClientStatus::default(); 1];
        let snapshot = m.diagnostics(9, &mut out);
        assert_eq!(snapshot.status.clients, MAX_CLIENTS);
        assert_eq!(out[0].slot, 0);
        assert_eq!(out[0].name, "worker");
        assert_eq!(out[0].budget_ticks, i32::MAX as u32);
        assert_eq!(out[0].age_ticks, 20);
        assert!(snapshot.first_expired.is_none());

        m.unregister(0, 9);
        let mut all = [ClientStatus::default(); MAX_CLIENTS];
        let snapshot = m.diagnostics(9, &mut all);
        assert_eq!(snapshot.status.clients, MAX_CLIENTS - 1);
        assert_eq!(all[0].slot, 1);
        assert_eq!(all[MAX_CLIENTS - 2].slot, MAX_CLIENTS - 1);
        assert_eq!(all[MAX_CLIENTS - 1], ClientStatus::default());
        assert_eq!(m.diagnostics(9, &mut []), snapshot);
    }
}
