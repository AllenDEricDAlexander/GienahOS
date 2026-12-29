//! USART3 interrupt-driven, bounded RX and frame-atomic TX queues.
//! A single board consumer owns the USART3 peripheral on PB10/PB11.

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
use super::{
    config_crl_crh, reg_read, reg_write, stm32f1xx_hal::pac, GpioPort, RCC_APB1ENR, RCC_APB2ENR,
};
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
use core::cell::RefCell;
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
use cortex_m::interrupt::{free, Mutex};

struct Ring<const N: usize> {
    data: [u8; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Self {
            data: [0; N],
            head: 0,
            len: 0,
        }
    }

    fn push(&mut self, byte: u8) -> bool {
        if self.len == N {
            return false;
        }
        self.data[(self.head + self.len) % N] = byte;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.data[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(byte)
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn push_frame(&mut self, frame: &[u8]) -> bool {
        if frame.len() > N - self.len {
            return false;
        }
        for &b in frame {
            let _ = self.push(b);
        }
        true
    }
}

struct Queues {
    rx: Ring<128>,
    tx: Ring<64>,
    lost: bool,
}

impl Queues {
    const fn new() -> Self {
        Self {
            rx: Ring::new(),
            tx: Ring::new(),
            lost: false,
        }
    }

    fn receive(&mut self, byte: u8, error: bool) {
        // Expose loss before the next byte. Drop unread bytes so the frame
        // parser cannot splice a damaged prefix to a subsequent suffix.
        if error || !self.rx.push(byte) {
            self.rx.clear();
            self.lost = true;
        }
    }

    fn take(&mut self, dst: &mut [u8]) -> (usize, bool) {
        let lost = core::mem::take(&mut self.lost);
        let mut n = 0;
        for slot in dst {
            let Some(byte) = self.rx.pop() else {
                break;
            };
            *slot = byte;
            n += 1;
        }
        (n, lost)
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod hw {
    use super::*;
    use gienah_hal::HalError;

    const BASE: usize = 0x4000_4800;
    const SR: usize = BASE;
    const DR: usize = BASE + 4;
    const BRR: usize = BASE + 8;
    const CR1: usize = BASE + 12;
    const APB1RSTR: usize = 0x4002_1010;
    const MAPR: usize = 0x4001_0004;
    const RX_ERRORS: u32 = 0x0f;
    const RXNE: u32 = 1 << 5;
    const TXE: u32 = 1 << 7;
    const TXEIE: u32 = 1 << 7;
    const CONTROL: u32 = (1 << 13) | (1 << 5) | (1 << 3) | (1 << 2);
    static QUEUES: Mutex<RefCell<Queues>> = Mutex::new(RefCell::new(Queues::new()));

    pub struct BufferedUart3 {
        _uart: pac::USART3,
    }

    impl BufferedUart3 {
        /// Initialize before starting the scheduler. The caller must install
        /// on_interrupt as the USART3 IRQ and reserve PB10/PB11.
        pub fn init(uart: pac::USART3, pclk1_hz: u32, baud: u32) -> Result<Self, HalError> {
            let divisor = pclk1_hz
                .checked_add(baud / 2)
                .and_then(|value| value.checked_div(baud))
                .filter(|value| (16..=65535).contains(value))
                .ok_or(HalError::Unsupported)?;
            // SAFETY: PAC peripheral token and BSP pin reservations ensure
            // no other driver programs this USART or the two pins.
            unsafe {
                reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | 1 | (1 << 3));
                let _ = reg_read(RCC_APB2ENR);
                reg_write(MAPR, reg_read(MAPR) & !((7 << 24) | (3 << 4)));
                config_crl_crh(GpioPort::B, 10, 0b1010);
                // USART idle is high. Keep RX defined even if the external
                // Bluetooth module is absent during standalone operation.
                reg_write(GpioPort::B.base() + 0x10, 1 << 11);
                config_crl_crh(GpioPort::B, 11, 0b1000);
                reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 18));
                let _ = reg_read(RCC_APB1ENR);
                reg_write(APB1RSTR, reg_read(APB1RSTR) | (1 << 18));
                reg_write(APB1RSTR, reg_read(APB1RSTR) & !(1 << 18));
                reg_write(BRR, divisor);
                reg_write(BASE + 16, 0); // 1 stop bit
                reg_write(BASE + 20, 0); // no flow control/DMA
                reg_write(CR1, CONTROL); // 8N1, RXNE interrupt
                pac::NVIC::unpend(pac::Interrupt::USART3);
                pac::NVIC::unmask(pac::Interrupt::USART3);
            }
            Ok(Self { _uart: uart })
        }

        /// Returns the bytes consumed and whether any preceding input was
        /// lost or damaged. The parser must reset when the loss flag is set.
        pub fn take_rx(&mut self, dst: &mut [u8]) -> (usize, bool) {
            free(|cs| QUEUES.borrow(cs).borrow_mut().take(dst))
        }

        /// Enqueue the entire frame immediately, or reject if it does not
        /// fit. The UART ISR shifts bytes without blocking the caller.
        pub fn try_send_frame(&mut self, frame: &[u8]) -> bool {
            free(|cs| {
                let mut queues = QUEUES.borrow(cs).borrow_mut();
                if !queues.tx.push_frame(frame) {
                    return false;
                }
                if queues.tx.len != 0 {
                    unsafe { reg_write(CR1, CONTROL | TXEIE) };
                }
                true
            })
        }

        /// IRQ touches only the hardware and queues. It performs no OS
        /// calls, allocations, logging or blocking work.
        pub fn on_interrupt() {
            free(|cs| {
                let mut queues = QUEUES.borrow(cs).borrow_mut();
                unsafe {
                    let status = reg_read(SR);
                    if status & (RXNE | RX_ERRORS) != 0 {
                        // SR followed by DR acknowledges RXNE and errors.
                        let byte = reg_read(DR) as u8;
                        queues.receive(byte, status & RX_ERRORS != 0);
                    }
                    if status & TXE != 0 && reg_read(CR1) & TXEIE != 0 {
                        if let Some(byte) = queues.tx.pop() {
                            reg_write(DR, u32::from(byte));
                        } else {
                            reg_write(CR1, CONTROL);
                        }
                    }
                }
            });
        }
    }
}

#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use hw::BufferedUart3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx_wrap_and_loss_detected_before_subsequent_input() {
        let mut q = Queues::new();
        for byte in 0..128u8 {
            q.receive(byte, false);
        }
        let mut first = [0; 32];
        assert_eq!(q.take(&mut first), (32, false));
        assert_eq!(first[31], 31);
        for _ in 0..32 {
            q.receive(201, false);
        }
        q.receive(202, false); // overflow invalidates pending input
        q.receive(203, false);
        let mut after = [0];
        assert_eq!(q.take(&mut after), (1, true));
        assert_eq!(after[0], 203);
        q.receive(204, false);
        q.receive(205, true);
        assert_eq!(q.take(&mut after), (0, true));
        assert_eq!(q.take(&mut after), (0, false));
    }

    #[test]
    fn tx_is_frame_atomic_even_across_ring_wrap() {
        let mut q = Queues::new();
        assert!(q.tx.push_frame(&[1; 40]));
        assert!(!q.tx.push_frame(&[2; 40]));
        for _ in 0..16 {
            assert_eq!(q.tx.pop(), Some(1));
        }
        assert!(q.tx.push_frame(&[3; 40]));
        for _ in 0..24 {
            assert_eq!(q.tx.pop(), Some(1));
        }
        for _ in 0..40 {
            assert_eq!(q.tx.pop(), Some(3));
        }
        assert_eq!(q.tx.pop(), None);
    }
}
