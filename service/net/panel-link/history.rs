//! Session-scoped history. The STM32 holds exact samples in its larger SRAM.
//! The ESP8266 holds just one uncommitted result, never a queue of JSON.
use super::{transport::word, Sample};

pub const HISTORY_CAPACITY: usize = 120;
const PERIOD: u32 = 1_000;
const REPLY_BYTES: usize = 4 + Sample::SIZE;

/// Both bounds are exclusive, in the panel's wrapping sample clock.
/// The endpoints themselves already exist in the Server's live stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Gap {
    after: u32,
    until: u32,
}

impl Gap {
    fn contains(self, tick: u32) -> bool {
        (tick.wrapping_sub(self.after) as i32) > 0 && (self.until.wrapping_sub(tick) as i32) > 0
    }

    fn estimate(self) -> u32 {
        let distance = self.until.wrapping_sub(self.after);
        ((distance + PERIOD / 2) / PERIOD).saturating_sub(1)
    }
}

/// Allocate this once outside the small UART task stack. No EEPROM writes.
pub struct SampleHistory {
    samples: [[u8; Sample::SIZE]; HISTORY_CAPACITY],
    session: u32,
    head: usize,
    len: usize,
    next: u32,
    evicted: Option<u32>,
}

fn tick(bytes: &[u8]) -> u32 {
    word(&bytes[4..])
}

impl SampleHistory {
    pub const fn new() -> Self {
        Self {
            samples: [[0; Sample::SIZE]; HISTORY_CAPACITY],
            session: 0,
            head: 0,
            len: 0,
            next: 0,
            evicted: None,
        }
    }

    pub(super) fn observe(&mut self, session: u32, payload: &[u8]) {
        let now = tick(payload);
        if self.session != session {
            // A new peer may never read the previous peer's observations.
            self.len = 0;
            self.head = 0;
            self.evicted = None;
            self.session = session;
            self.next = now;
        }
        let late = now.wrapping_sub(self.next);
        if (late as i32) < 0 {
            return;
        }
        // Use deadlines, not a new 1s delay from an occasionally late PING.
        self.next = now.wrapping_add(PERIOD - late % PERIOD);
        if self.len == HISTORY_CAPACITY {
            self.evicted = Some(tick(&self.samples[self.head]));
        } else {
            self.len += 1;
        }
        self.samples[self.head].copy_from_slice(&payload[..Sample::SIZE]);
        self.head = (self.head + 1) % HISTORY_CAPACITY;
    }

    /// A read is idempotent. Retrying after a lost reply does not pop a sample.
    pub(super) fn read(
        &self,
        session: u32,
        request: &[u8],
        reply: &mut [u8; REPLY_BYTES],
    ) -> Option<usize> {
        if self.session != session || request.len() != 8 {
            return None;
        }
        let gap = Gap {
            after: word(request),
            until: word(&request[4..]),
        };
        if (gap.until.wrapping_sub(gap.after) as i32) <= 0 {
            return None;
        }
        let skipped = self
            .evicted
            .filter(|&t| (t.wrapping_sub(gap.after) as i32) > 0)
            .map_or(0, |t| {
                ((t.wrapping_sub(gap.after) + PERIOD / 2) / PERIOD)
                    .max(1)
                    .min(gap.estimate().max(1))
            });
        reply[..4].copy_from_slice(&skipped.to_le_bytes());
        let start = self.head + HISTORY_CAPACITY - self.len;
        for i in start..start + self.len {
            let entry = &self.samples[i % HISTORY_CAPACITY];
            if gap.contains(tick(entry)) {
                reply[4..].copy_from_slice(entry);
                return Some(REPLY_BYTES);
            }
        }
        Some(4)
    }
}

impl Default for SampleHistory {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryStats {
    pub capacity: u32,
    /// Estimate at the one-second cadence, including the current transfer.
    pub pending: u32,
    pub dropped: u32,
    pub replayed: u32,
}

/// Live acknowledgements delimit missed ranges, including the seconds before
/// the station or TCP stack can detect a dead link. A new live receipt never
/// skips a range which is already being transferred.
#[derive(Default)]
pub(super) struct Reader {
    last_live: Option<u32>,
    last_receipt: Option<u32>,
    interrupted: bool,
    unsent: u32,
    gap: Option<Gap>,
    fetched: Option<Sample>,
    request: Option<(u16, u32)>,
    last_pull: Option<u32>,
    seq: u16,
    dropped: u32,
    replayed: u32,
}

impl Reader {
    pub(super) fn bind(&mut self, first: u32) {
        self.dropped = self
            .dropped
            .saturating_add(self.pending())
            .saturating_add(self.unsent);
        self.last_live = Some(first.wrapping_sub(1));
        self.last_receipt = None;
        self.interrupted = false;
        self.unsent = 0;
        self.gap = None;
        self.fetched = None;
        self.request = None;
        self.last_pull = None;
    }

    fn pending(&self) -> u32 {
        self.gap.map_or(0, |g| g.estimate().max(1))
    }

    pub(super) fn observe(&mut self, now: u32, connected: bool, tick: u32) {
        // Evaluate reporting cadence in the publisher's clock. The STM32
        // clock is only for locating data, and can drift in independent VMs.
        self.interrupted |= !connected
            || self
                .last_receipt
                .is_some_and(|last| now.wrapping_sub(last) > 1600);
        if self.interrupted {
            if let Some(after) = self.last_live {
                let distance = tick.wrapping_sub(after);
                if (distance as i32) > 0 {
                    self.unsent = distance / PERIOD;
                }
            }
        }
    }

    pub(super) fn stats(&self, supported: bool) -> HistoryStats {
        HistoryStats {
            capacity: if supported {
                HISTORY_CAPACITY as u32
            } else {
                0
            },
            pending: (self.pending() + self.unsent).min(HISTORY_CAPACITY as u32),
            dropped: self.dropped,
            replayed: self.replayed,
        }
    }

    pub(super) fn stored(&mut self, now: u32, tick: u32, replay: bool) {
        if replay {
            if !self.fetched.is_some_and(|sample| sample.tick_ms == tick) {
                return;
            }
            self.fetched = None;
            self.replayed = self.replayed.saturating_add(1);
            if let Some(gap) = self.gap.as_mut() {
                gap.after = tick;
            }
            return;
        }
        let Some(after) = self.last_live else { return };
        let elapsed = tick.wrapping_sub(after);
        if (elapsed as i32) <= 0 {
            return;
        }
        let interrupted = core::mem::take(&mut self.interrupted)
            || self
                .last_receipt
                .map_or(true, |at| now.wrapping_sub(at) > 1600);
        self.last_receipt = Some(now);
        self.unsent = 0;
        self.last_live = Some(tick);
        // A second prolonged outage may leave a frame older than the
        // retention window parked in the gateway. Re-read at the same
        // cursor: the ring reports any evictions and continues with retained
        // data instead of retrying an unstoreable point forever.
        if self
            .fetched
            .is_some_and(|s| tick.wrapping_sub(s.tick_ms) > HISTORY_CAPACITY as u32 * PERIOD)
        {
            self.fetched = None;
        }
        if interrupted && elapsed >= PERIOD {
            let after = self.gap.map_or(after, |g| g.after);
            self.gap = Some(Gap { after, until: tick });
            self.request = None;
        }
    }

    pub(super) fn pull(&mut self, now: u32) -> Option<(u16, [u8; 8])> {
        let gap = self.gap?;
        if self.fetched.is_some()
            || self.last_pull.is_some_and(|at| now.wrapping_sub(at) < 75)
            || self
                .request
                .is_some_and(|(_, at)| now.wrapping_sub(at) < super::RETRY_MS)
        {
            return None;
        }
        let mut data = [0; 8];
        data[..4].copy_from_slice(&gap.after.to_le_bytes());
        data[4..].copy_from_slice(&gap.until.to_le_bytes());
        self.seq = self.seq.wrapping_add(1).max(1);
        self.request = Some((self.seq, now));
        self.last_pull = Some(now);
        Some((self.seq, data))
    }

    pub(super) fn accept(&mut self, seq: u16, data: &[u8]) -> bool {
        let Some(gap) = self.gap else { return false };
        if !self.request.is_some_and(|(n, _)| n == seq) || data.len() < 4 {
            return false;
        }
        let dropped = word(data);
        if dropped > gap.estimate().max(1) {
            return false;
        }
        if data.len() == 4 {
            self.gap = None;
        } else {
            let Some(sample) = Sample::decode(&data[4..]) else {
                return false;
            };
            if !gap.contains(sample.tick_ms) {
                return false;
            }
            self.fetched = Some(sample);
        }
        self.dropped = self.dropped.saturating_add(dropped);
        self.request = None;
        true
    }

    pub(super) fn pending_sample(&self) -> Option<&Sample> {
        self.fetched.as_ref()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn put(history: &mut SampleHistory, session: u32, tick_ms: u32) {
        history.observe(
            session,
            &Sample {
                tick_ms,
                brightness: 73,
                gyro_mdps: Some([i32::MAX, -37, 19]),
                ..Default::default()
            }
            .encode(),
        );
    }
    fn next(r: &mut Reader, h: &SampleHistory, now: u32) -> Option<Sample> {
        let (seq, req) = r.pull(now).unwrap();
        let mut data = [0; REPLY_BYTES];
        let len = h.read(9, &req, &mut data).unwrap();
        assert!(r.accept(seq, &data[..len]));
        r.pending_sample().copied()
    }

    #[test]
    fn cadence_ignores_duplicates_and_spans_tick_wrap() {
        let mut h = SampleHistory::new();
        let start = u32::MAX - 2300;
        for offset in [0, 0, 502, 1003, 1698, 2010, 2500, 3000, 4000, 4500] {
            put(&mut h, 9, start.wrapping_add(offset));
        }
        assert_eq!(h.len, 5);
        let mut r = Reader::default();
        r.bind(start);
        r.stored(start, start, false);
        r.stored(start.wrapping_add(4000), start.wrapping_add(4000), false);
        for (index, delta) in [1003, 2010, 3000].into_iter().enumerate() {
            let s = next(&mut r, &h, index as u32 * 100).unwrap();
            assert_eq!(s.tick_ms, start.wrapping_add(delta));
            assert_eq!(s.gyro_mdps, Some([i32::MAX, -37, 19]));
            r.stored(s.tick_ms, s.tick_ms, true);
        }
        assert!(next(&mut r, &h, 350).is_none());
        assert_eq!((r.replayed, r.dropped, r.pending()), (3, 0, 0));
    }

    #[test]
    fn lost_replies_duplicate_receipts_and_another_outage_never_skip_uncommitted_data() {
        let mut h = SampleHistory::new();
        for n in 0..=9 {
            put(&mut h, 9, n * 1000);
        }
        let mut r = Reader::default();
        r.bind(0);
        r.stored(0, 0, false);
        r.stored(4000, 4000, false);
        let (seq, req) = r.pull(100).unwrap();
        let mut data = [0; REPLY_BYTES];
        let len = h.read(9, &req, &mut data).unwrap();
        assert!(r.pull(400).is_none());
        let (retry, req2) = r.pull(450).unwrap();
        assert_eq!(req2, req);
        assert!(!r.accept(seq, &data[..len]));
        assert!(!r.accept(retry, &data[..10]));
        assert!(r.accept(retry, &data[..len]));
        r.stored(9000, 9000, false);
        r.stored(9000, 9000, true);
        assert_eq!(r.pending_sample().unwrap().tick_ms, 1000);
        assert!(r.pull(1200).is_none());
        r.stored(1000, 1000, true);
        r.stored(1000, 1000, true);
        assert_eq!(r.replayed, 1);
        assert_eq!(next(&mut r, &h, 1300).unwrap().tick_ms, 2000);
        r.bind(0);
        assert!(r.pending_sample().is_none() && r.pull(1500).is_none());
        put(&mut h, 10, 0);
        assert!(h.read(9, &req, &mut data).is_none());
        assert_eq!(h.len, 1);
    }

    #[test]
    fn fast_panel_clock_does_not_trigger_replay_but_an_interrupted_session_counts_losses() {
        let mut reader = Reader::default();
        reader.bind(7);
        for n in 0..=10 {
            reader.observe(n * 1000, true, 7 + n * 1800);
            reader.stored(n * 1000, 7 + n * 1800, false);
            assert_eq!(reader.stats(true).pending, 0);
            assert!(reader.pull(n * 1000).is_none());
        }
        reader.observe(14_000, false, 22_007);
        assert_eq!(reader.stats(true).pending, 4);
        reader.bind(0);
        assert_eq!(reader.stats(false).dropped, 4);
        assert_eq!(reader.stats(false).pending, 0);
    }

    #[test]
    fn another_long_outage_while_waiting_for_storage_cannot_block_newer_samples() {
        let mut h = SampleHistory::new();
        let mut r = Reader::default();
        r.bind(0);
        r.stored(0, 0, false);
        for n in 0..=4 {
            put(&mut h, 9, n * PERIOD);
        }
        r.stored(4000, 4000, false);
        assert_eq!(next(&mut r, &h, 4010).unwrap().tick_ms, 1000);
        for n in 5..=700 {
            put(&mut h, 9, n * PERIOD);
        }
        r.stored(700_000, 700_000, false);
        let oldest = (701 - HISTORY_CAPACITY as u32) * PERIOD;
        assert_eq!(next(&mut r, &h, 700_010).unwrap().tick_ms, oldest);
        r.stored(700_105, 1000, true);
        assert_eq!(r.pending_sample().unwrap().tick_ms, oldest);
        assert!(r.dropped > 0);
    }

    #[test]
    fn overflow_reports_skipped_seconds_and_prioritizes_retained_data() {
        let mut h = SampleHistory::new();
        let mut r = Reader::default();
        r.bind(0);
        r.stored(0, 0, false);
        let n = HISTORY_CAPACITY as u32 + 20;
        for n in 0..=n {
            put(&mut h, 9, n * 1000);
        }
        r.stored(n * PERIOD, n * PERIOD, false);
        let s = next(&mut r, &h, 0).unwrap();
        assert_eq!(s.tick_ms, 21_000);
        assert_eq!(r.dropped, 20);
        r.stored(s.tick_ms, s.tick_ms, true);
        assert_eq!(next(&mut r, &h, 100).unwrap().tick_ms, 22_000);
        assert_eq!(r.dropped, 20);
    }
}
