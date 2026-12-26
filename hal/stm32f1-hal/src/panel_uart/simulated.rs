use super::{PanelUartStats, Receiver, Ring};
use crate::{reg_read, reg_write};

const PL011: usize = 0x4000_d000; // lm3s6965evb UART1
const FR: usize = PL011 + 0x18;
const RXFE: u32 = 1 << 4;
const TXFF: u32 = 1 << 5;

pub struct PanelUart {
    rx: Receiver<256>,
    tx: Ring<256>,
}

impl PanelUart {
    pub fn init() -> Self {
        // SAFETY: UART1 is exclusively reserved for the panel connection.
        unsafe {
            reg_write(PL011 + 0x30, 0);
            reg_write(PL011 + 0x2c, (3 << 5) | (1 << 4)); // 8N1, FIFO
            reg_write(PL011 + 0x30, 1 | (1 << 8) | (1 << 9));
        }
        Self {
            rx: Receiver::new(),
            tx: Ring::new(),
        }
    }

    fn service(&mut self) {
        // SAFETY: no other task or ISR accesses UART1. Bound the poll even
        // if the emulated peer presents a continuous stream.
        unsafe {
            for _ in 0..128 {
                if reg_read(FR) & RXFE != 0 {
                    break;
                }
                let data = reg_read(PL011);
                if data & 0xf00 == 0 {
                    self.rx.push(data as u8);
                } else {
                    self.rx.lost(data & (1 << 11) != 0);
                }
            }
            for _ in 0..128 {
                if reg_read(FR) & TXFF != 0 {
                    break;
                }
                let Some(byte) = self.tx.pop() else { break };
                reg_write(PL011, u32::from(byte));
            }
        }
    }

    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        self.service();
        self.rx.bytes.drain_into(dst)
    }

    pub fn try_write(&mut self, frame: &[u8]) -> bool {
        self.service();
        let queued = self.tx.push_all(frame);
        if queued {
            self.service();
        }
        queued
    }

    pub fn stats(&self) -> PanelUartStats {
        self.rx.stats
    }
}
