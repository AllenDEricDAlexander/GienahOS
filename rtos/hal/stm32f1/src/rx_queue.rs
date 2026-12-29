use gienah_hal::HalError;

pub(super) const RX_ERRORS: u32 = 0x0f; // ORE, NE, FE, PE

pub(super) struct Rx {
    data: [u8; 256],
    head: u8,
    len: u16,
    lost: bool,
}

impl Rx {
    pub(super) const fn new() -> Self {
        Self {
            data: [0; 256],
            head: 0,
            len: 0,
            lost: false,
        }
    }

    pub(super) fn push(&mut self, status: u32, byte: u8) {
        if self.len as usize == self.data.len() || status & RX_ERRORS != 0 {
            // Never splice the tail of a damaged command onto its prefix.
            self.len = 0;
            self.lost = true;
            if status & RX_ERRORS != 0 {
                return;
            }
        }
        self.data[self.head.wrapping_add(self.len as u8) as usize] = byte;
        self.len += 1;
    }

    pub(super) fn pop(&mut self) -> Result<Option<u8>, HalError> {
        if core::mem::take(&mut self.lost) {
            return Err(HalError::ProtocolError);
        }
        if self.len == 0 {
            return Ok(None);
        }
        let byte = self.data[self.head as usize];
        self.head = self.head.wrapping_add(1);
        self.len -= 1;
        Ok(Some(byte))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SR_RXNE: u32 = 1 << 5;

    #[test]
    fn ring_wraps_and_exposes_loss_before_the_next_byte() {
        let mut rx = Rx::new();
        for byte in 0..=u8::MAX {
            rx.push(SR_RXNE, byte);
        }
        for byte in 0..=u8::MAX {
            assert_eq!(rx.pop(), Ok(Some(byte)));
            rx.push(SR_RXNE, byte);
        }
        rx.push(SR_RXNE, b'\n');
        assert_eq!(rx.pop(), Err(HalError::ProtocolError));
        assert_eq!(rx.pop(), Ok(Some(b'\n')));
        assert_eq!(rx.pop(), Ok(None));
        rx.push(SR_RXNE, b'x');
        rx.push(SR_RXNE | (1 << 3), b'y');
        rx.push(SR_RXNE, b'z');
        assert_eq!(rx.pop(), Err(HalError::ProtocolError));
        assert_eq!(rx.pop(), Ok(Some(b'z')));
        assert_eq!(rx.pop(), Ok(None));
    }
}
