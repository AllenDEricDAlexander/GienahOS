//! Single-producer/latest-sample handoff. The caller serializes access.
//! Start both clocks before reading the FIFO. SysTick covers possible
//! core-clock gating in idle. DWT also covers time before the RTOS starts.
use gienah_balance::stock::DmpPacket;

pub const TIMEOUT_MS: u32 = 40;

pub(crate) struct ImuFeed {
    pending: Option<DmpPacket>,
    acquired: Option<(u32, u32)>,
    failed: bool,
}

impl ImuFeed {
    pub const fn new() -> Self {
        Self {
            pending: None,
            acquired: None,
            failed: false,
        }
    }

    pub fn publish(&mut self, tick: u32, cycles: u32, frame: DmpPacket) {
        if !self.failed {
            self.pending = Some(frame);
            self.acquired = Some((tick, cycles));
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
        if self.acquired.is_some_and(|(at, start)| {
            tick.wrapping_sub(at) >= TIMEOUT_MS
                || cycles.wrapping_sub(start) >= TIMEOUT_MS * cycles_per_ms
        }) {
            // A stalled producer must not look healthy again after a full
            // clock wrap or a late FIFO read. Require reinitialization.
            self.fail();
        }
        (self.pending.take(), self.acquired.is_some())
    }
}
