//! Single-producer/latest-sample handoff. The caller serializes access.
//! Start both clocks before reading the FIFO. SysTick covers possible
//! core-clock gating in idle. DWT also covers time before the RTOS starts.
use gienah_balance::stock::DmpPacket;

#[allow(dead_code)]
pub const TIMEOUT_MS: u32 = 40;
#[allow(dead_code)]
pub const HARDWARE_TIMEOUT_MS: u32 = 35;

pub(crate) struct ImuFeed {
    pending: Option<DmpPacket>,
    acquired: Option<(u32, u32)>,
    timeout_ms: u32,
    stale_count: u16,
    recoveries: u16,
    last_age_ms: u16,
    failed: bool,
    recoverable: bool,
    was_stale: bool,
}

impl ImuFeed {
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            pending: None,
            acquired: None,
            timeout_ms: TIMEOUT_MS,
            stale_count: 0,
            recoveries: 0,
            last_age_ms: 0,
            failed: false,
            recoverable: false,
            was_stale: false,
        }
    }

    #[allow(dead_code)]
    pub const fn new_recoverable(timeout_ms: u32) -> Self {
        Self {
            pending: None,
            acquired: None,
            timeout_ms,
            stale_count: 0,
            recoveries: 0,
            last_age_ms: 0,
            failed: false,
            recoverable: true,
            was_stale: false,
        }
    }

    pub fn publish(&mut self, tick: u32, cycles: u32, frame: DmpPacket) {
        if !self.failed {
            self.pending = Some(frame);
            self.acquired = Some((tick, cycles));
            self.last_age_ms = 0;
            if self.was_stale {
                self.was_stale = false;
                self.recoveries = self.recoveries.saturating_add(1);
            }
        }
    }

    pub fn fail(&mut self) {
        self.pending = None;
        self.acquired = None;
        self.failed = true;
    }

    pub fn take(
        &mut self,
        tick: u32,
        cycles: u32,
        cycles_per_ms: u32,
    ) -> (Option<DmpPacket>, bool) {
        if let Some((at, start)) = self.acquired {
            let tick_age = tick.wrapping_sub(at);
            let cycle_elapsed = cycles.wrapping_sub(start);
            let cycle_age = if cycles_per_ms != 0 {
                cycle_elapsed / cycles_per_ms
            } else {
                0
            };
            let age_ms = tick_age.max(cycle_age);
            self.last_age_ms = age_ms.min(u32::from(u16::MAX)) as u16;
            if tick_age >= self.timeout_ms
                || cycle_elapsed >= self.timeout_ms.saturating_mul(cycles_per_ms)
            {
                if self.recoverable {
                    self.pending = None;
                    self.acquired = None;
                    self.was_stale = true;
                    self.stale_count = self.stale_count.saturating_add(1);
                    return (None, false);
                }
                // A stalled producer must not look healthy again after a full
                // clock wrap or a late FIFO read. Require reinitialization.
                self.fail();
            }
        }
        (self.pending.take(), self.acquired.is_some())
    }

    #[allow(dead_code)]
    pub const fn stale_count(&self) -> u16 {
        self.stale_count
    }

    #[allow(dead_code)]
    pub const fn recoveries(&self) -> u16 {
        self.recoveries
    }

    #[allow(dead_code)]
    pub const fn last_age_ms(&self) -> u16 {
        self.last_age_ms
    }
}
