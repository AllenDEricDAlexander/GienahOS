//! Passive A/B diagnostics. The counters describe electrical phase order,
//! independent of which motor is installed on which side of the chassis.
use super::wire::crc16;

#[derive(Clone, Copy, Default)]
pub struct PhaseCounts {
    previous: u8,
    seen: u16,
    a: u16,
    b: u16,
    a_first: u16,
    b_first: u16,
    invalid: u16,
    pub overflow: bool,
}

impl PhaseCounts {
    pub const fn new() -> Self {
        Self {
            previous: 0,
            seen: 0,
            a: 0,
            b: 0,
            a_first: 0,
            b_first: 0,
            invalid: 0,
            overflow: false,
        }
    }

    /// A is bit 0, B bit 1. Both bits changing together means that the
    /// direction cannot be resolved, including coalesced interrupt edges.
    pub fn sample(&mut self, ab: u8) {
        let next = ab & 3;
        let old = self.previous;
        self.previous = next;
        let initialized = self.seen != 0;
        self.seen |= 1 << next;
        if !initialized || next == old {
            return;
        }
        let changed = next ^ old;
        self.a = self.a.saturating_add(u16::from(changed & 1));
        self.b = self.b.saturating_add(u16::from(changed >> 1));
        if changed == 3 {
            self.invalid = self.invalid.saturating_add(1);
        } else if (next & 1) != (old >> 1) {
            self.a_first = self.a_first.saturating_add(1);
        } else {
            self.b_first = self.b_first.saturating_add(1);
        }
    }

    pub(crate) fn usable_pair(self) -> bool {
        let edges = self.edges();
        !self.overflow
            && self.seen == 15
            && edges >= 12
            && u32::from(self.a.abs_diff(self.b)) * 100 <= edges * 15
            && u32::from(self.invalid) * 10 <= edges
    }

    pub(crate) fn edges(self) -> u32 {
        u32::from(self.a) + u32::from(self.b)
    }

    /// Validate new EXTI transitions against the uncorrected TIM4 delta.
    /// The timer and GPIO snapshot are sampled a few instructions apart.
    pub(crate) fn confirms_delta(self, before: Self, raw: i32) -> bool {
        if self.overflow
            || before.overflow
            || self.invalid != before.invalid
            || self.a <= before.a
            || self.b <= before.b
            || self.a_first < before.a_first
            || self.b_first < before.b_first
        {
            return false;
        }
        let a = i32::from(self.a_first - before.a_first);
        let b = i32::from(self.b_first - before.b_first);
        let net = a - b;
        net.signum() == raw.signum()
            && net.abs() >= 3
            && net.abs() * 2 >= a + b
            && (net - raw).abs() <= 2
    }

    pub fn report(self, summary: &[u8; 24]) -> [u8; 24] {
        let mut data = [0u8; 24];
        data[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x82, summary[4], summary[5]]);
        for (dest, n) in data[6..16].chunks_exact_mut(2).zip([
            self.a,
            self.b,
            self.a_first,
            self.b_first,
            self.invalid,
        ]) {
            dest.copy_from_slice(&n.to_le_bytes());
        }
        data[16..18].copy_from_slice(&summary[8..10]);
        data[18..20].copy_from_slice(&self.seen.to_le_bytes());
        let crc = crc16(&data[..22]);
        data[22..].copy_from_slice(&crc.to_le_bytes());
        data
    }
}
