//! A nonblocking transport for the dedicated panel connection.
//! A frame enters the transmit queue in full or leaves it unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelUartStats {
    pub rx_overflow: u32,
    pub rx_high_water: u32,
    pub rx_errors: u32,
}

struct Ring<const N: usize> {
    data: [u8; N],
    read: usize,
    len: usize,
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            read: 0,
            len: 0,
        }
    }

    fn push(&mut self, byte: u8) -> bool {
        if self.len == N {
            return false;
        }
        self.data[(self.read + self.len) % N] = byte;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.data[self.read];
        self.read = (self.read + 1) % N;
        self.len -= 1;
        Some(byte)
    }

    fn clear(&mut self) {
        self.read = 0;
        self.len = 0;
    }

    fn drain_into(&mut self, dst: &mut [u8]) -> usize {
        let n = dst.len().min(self.len);
        let first = n.min(N - self.read);
        dst[..first].copy_from_slice(&self.data[self.read..self.read + first]);
        dst[first..n].copy_from_slice(&self.data[..n - first]);
        self.read = (self.read + n) % N;
        self.len -= n;
        n
    }

    fn push_all(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > N - self.len {
            return false;
        }
        let start = (self.read + self.len) % N;
        let first = bytes.len().min(N - start);
        self.data[start..start + first].copy_from_slice(&bytes[..first]);
        self.data[..bytes.len() - first].copy_from_slice(&bytes[first..]);
        self.len += bytes.len();
        true
    }
}

// On receiver loss, discard pending bytes and everything up to the next
// COBS delimiter. This avoids splicing damaged data into a valid frame.
struct Receiver<const N: usize> {
    bytes: Ring<N>,
    stats: PanelUartStats,
    discard: bool,
}

impl<const N: usize> Receiver<N> {
    const fn new() -> Self {
        Self {
            bytes: Ring::new(),
            stats: PanelUartStats {
                rx_overflow: 0,
                rx_high_water: 0,
                rx_errors: 0,
            },
            discard: false,
        }
    }

    fn lost(&mut self, overflow: bool) {
        if overflow {
            self.stats.rx_overflow = self.stats.rx_overflow.wrapping_add(1);
        } else {
            self.stats.rx_errors = self.stats.rx_errors.wrapping_add(1);
        }
        self.bytes.clear();
        self.discard = true;
    }

    fn push(&mut self, byte: u8) {
        if !self.discard && !self.bytes.push(byte) {
            self.lost(true);
        }
        if self.discard && byte == 0 {
            self.discard = false;
            let _ = self.bytes.push(0); // Terminate any earlier partial frame.
        }
        self.stats.rx_high_water = self.stats.rx_high_water.max(self.bytes.len as u32);
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
#[cfg_attr(feature = "panel-timer", path = "panel_uart/timer.rs")]
mod hardware;

#[cfg(all(target_arch = "arm", feature = "qemu"))]
mod simulated;
#[cfg(any(
    test,
    all(feature = "panel-timer", target_arch = "arm", not(feature = "qemu"))
))]
mod waveform;

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hardware::PanelUart;
#[cfg(all(target_arch = "arm", feature = "qemu"))]
pub use simulated::PanelUart;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_write_is_all_or_nothing_and_wraps() {
        let mut ring = Ring::<4>::new();
        assert!(ring.push_all(&[1, 2, 3]));
        assert!(!ring.push_all(&[9, 8]));
        assert_eq!(ring.pop(), Some(1));
        assert!(ring.push_all(&[4, 5]));
        let mut received = [0; 4];
        assert_eq!(ring.drain_into(&mut received), 4);
        assert_eq!(received, [2, 3, 4, 5]);
        assert_eq!(ring.pop(), None);
    }

    #[test]
    fn receiver_discards_partial_frame_after_error_or_overflow() {
        let mut rx = Receiver::<1024>::new();
        for _ in 0..1024 {
            rx.push(1);
        }
        assert_eq!(rx.stats.rx_high_water, 1024);
        rx.push(7);
        rx.push(8);
        assert_eq!(rx.stats.rx_overflow, 1);
        let mut received = [0; 8];
        assert_eq!(rx.bytes.drain_into(&mut received), 0);
        rx.push(0);
        rx.push(4);
        rx.push(0);
        assert_eq!(rx.bytes.drain_into(&mut received), 3);
        assert_eq!(received[..3], [0, 4, 0]);

        rx.push(3);
        rx.lost(false);
        rx.push(5);
        rx.push(0);
        assert_eq!(rx.stats.rx_errors, 1);
        assert_eq!(rx.bytes.drain_into(&mut received), 1);
        assert_eq!(received[0], 0);
    }
}
