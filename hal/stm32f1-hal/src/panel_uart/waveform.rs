//! 115200 8N1. TIM8 samples at 72 MHz / 156 (4.006 samples per bit).
//! TIM6 emits one atomic GPIO set/reset every 625 timer ticks.
use super::Receiver;

pub(super) const BIT_TICKS: u32 = 625;
pub(super) const SAMPLE_TICKS: u32 = BIT_TICKS / 4;
pub(super) const SYMBOLS: usize = 10;
pub(super) const SAMPLE_COUNT: usize = 4096;
pub(super) const HALF: usize = SAMPLE_COUNT / 2;

// BSRR writes never read or overwrite the other GPIOs on the same port.
#[inline]
pub(super) fn encode(byte: u8, mask: u32, mut emit: impl FnMut(u32)) {
    emit(mask << 16);
    for i in 0..8 {
        emit(if byte & (1 << i) != 0 {
            mask
        } else {
            mask << 16
        });
    }
    emit(mask);
}

// At most one half-buffer may be pending. If polling fell behind, prefer
// losing a frame to decoding overwritten samples as a different message.
pub(super) fn pending(read: usize, write: usize, both_halves: bool) -> Option<usize> {
    let n = write.wrapping_sub(read) & (SAMPLE_COUNT - 1);
    (!both_halves && n <= HALF).then_some(n)
}

pub(super) struct Decoder {
    phase: u8,
    byte: u8,
    armed: bool,
}

impl Decoder {
    pub(super) const fn new() -> Self {
        Self {
            phase: 0,
            byte: 0,
            armed: false,
        }
    }

    // Require idle high before a falling edge. A low boot strap / BREAK
    // never generates an unbounded stream of framing errors or zeroes.
    #[inline]
    pub(super) fn sample<const N: usize>(&mut self, high: bool, rx: &mut Receiver<N>) {
        match self.phase {
            0 => {
                if self.armed && !high {
                    self.phase = 1;
                    self.byte = 0;
                }
                self.armed = high;
                return;
            }
            1 | 2 if high => {
                self.phase = 0;
                self.armed = true;
                return;
            }
            6 | 10 | 14 | 18 | 22 | 26 | 30 | 34 => {
                self.byte = (self.byte >> 1) | (u8::from(high) << 7);
            }
            38 => {
                if high {
                    rx.push(self.byte)
                } else {
                    rx.lost(false)
                }
                self.armed = high;
                self.phase = 0;
                return;
            }
            _ => {}
        }
        self.phase += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_tx_only_changes_the_selected_pin() {
        for mask in [1 << 6, 1 << 14] {
            for byte in 0..=255 {
                let mut bits = 0;
                let mut index = 0;
                encode(byte, mask, |bsrr| {
                    assert!(bsrr == mask || bsrr == mask << 16);
                    bits |= u16::from(bsrr == mask) << index;
                    index += 1;
                });
                assert_eq!(index, SYMBOLS);
                assert_eq!(bits, (1 << 9) | (u16::from(byte) << 1));
            }
        }
    }

    #[test]
    fn continuous_bytes_at_all_sample_phases_with_clock_skew() {
        // Independent 8N1 source (not encode). One continuous stream at each
        // frequency, deliberately drifting across bit and byte boundaries.
        for ticks in [613, 625, 637] {
            for phase in 0..SAMPLE_TICKS {
                let mut d = Decoder::new();
                let mut rx = Receiver::<256>::new();
                d.sample(true, &mut rx);
                let mut t = phase;
                while t < 256 * 10 * ticks {
                    let symbol = t / ticks;
                    let byte = (symbol / 10) as u8;
                    let level = match symbol % 10 {
                        0 => false,
                        9 => true,
                        i => byte & (1 << (i - 1)) != 0,
                    };
                    d.sample(level, &mut rx);
                    t += SAMPLE_TICKS;
                }
                for expected in 0..=255 {
                    assert_eq!(
                        rx.bytes.pop(),
                        Some(expected),
                        "bit ticks {ticks}, phase {phase}"
                    );
                }
                assert_eq!(rx.stats.rx_errors, 0);
            }
        }
    }

    #[test]
    fn startup_low_noise_and_bad_stop_recover_at_delimiter() {
        let mut d = Decoder::new();
        let mut rx = Receiver::<16>::new();
        for _ in 0..1000 {
            d.sample(false, &mut rx);
        }
        for level in [true, false, true, true, true, true] {
            d.sample(level, &mut rx);
        }
        let mut send = |byte, stop| {
            let mut i = 0;
            encode(byte, 1, |word| {
                for _ in 0..4 {
                    d.sample(word == 1 && (i != 9 || stop), &mut rx);
                }
                i += 1;
            });
            d.sample(true, &mut rx);
        };
        send(1, true);
        send(0xfe, false);
        send(7, true);
        send(0, true);
        send(0xa5, true);
        assert_eq!(rx.stats.rx_errors, 1);
        assert_eq!(rx.bytes.pop(), Some(0));
        assert_eq!(rx.bytes.pop(), Some(0xa5));
        assert_eq!(rx.bytes.pop(), None);
    }

    #[test]
    fn producer_wrap_and_late_consumer_are_distinct() {
        assert_eq!(pending(4090, 12, false), Some(18));
        assert_eq!(pending(0, HALF, false), Some(HALF));
        assert_eq!(pending(0, HALF + 1, false), None);
        assert_eq!(pending(47, 47, true), None);
        assert_eq!(pending(100, 250, true), None);
    }
}
