use super::{PanelUartStats, Receiver, Ring};
use crate::{reg_read, reg_write, stm32f1xx_hal::pac, GPIOA_BASE, RCC_APB1ENR, RCC_APB2ENR};
use core::cell::RefCell;
use cortex_m::interrupt::{free, Mutex};

// RM0008: USART2 is an APB1 peripheral on PA2 (TX) and PA3 (RX).
const USART2: usize = 0x4000_4400;
const SR: usize = USART2;
const DR: usize = USART2 + 4;
const BRR: usize = USART2 + 8;
const CR1: usize = USART2 + 12;
const RX_ERRORS: u32 = 0x0f;
const RXNE: u32 = 1 << 5;
const TXE: u32 = 1 << 7;
const TXEIE: u32 = 1 << 7;
const BASE: u32 = (1 << 13) | (1 << 5) | (1 << 3) | (1 << 2);
const GPIOA_CRL: usize = GPIOA_BASE;
const GPIOA_BSRR: usize = GPIOA_BASE + 0x10;
const AFIO_MAPR: usize = 0x4001_0004;
const APB1RSTR: usize = 0x4002_1010;
const VISION_BAUD: u32 = 230_400;

struct Queues {
    rx: Receiver<1024>,
    tx: Ring<128>,
}

static QUEUES: Mutex<RefCell<Queues>> = Mutex::new(RefCell::new(Queues {
    rx: Receiver::new(),
    tx: Ring::new(),
}));

pub struct VisionUart {
    _uart: pac::USART2,
}

impl VisionUart {
    /// The caller owns USART2, PA2/PA3 and IRQ38 and installs the ISR.
    /// Configure while the scheduler is stopped.
    pub fn init(uart: pac::USART2, pclk1_hz: u32) -> Self {
        // SAFETY: exclusive USART2 ownership via the PAC, pins reserved
        // by the BSP. Internal pull-up on PA3 keeps an unplugged RX header
        // quietly at idle mark without spurious break interrupts.
        unsafe {
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | (1 << 2) | 1);
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 17));
            let _ = reg_read(RCC_APB1ENR);
            reg_write(APB1RSTR, reg_read(APB1RSTR) | (1 << 17));
            reg_write(APB1RSTR, reg_read(APB1RSTR) & !(1 << 17));
            // Preserve default SWJ configuration while selecting no-remap PA2/PA3.
            reg_write(AFIO_MAPR, reg_read(AFIO_MAPR) & !((7 << 24) | (1 << 3)));
            // PA2 TX alternate push-pull 10MHz (0b1001), PA3 RX pull-up input (0b1000).
            let pins = reg_read(GPIOA_CRL) & !((0xf << 8) | (0xf << 12));
            reg_write(GPIOA_CRL, pins | (0b1001 << 8) | (0b1000 << 12));
            reg_write(GPIOA_BSRR, 1 << 3);
            reg_write(BRR, (pclk1_hz + (VISION_BAUD / 2)) / VISION_BAUD);
            reg_write(USART2 + 16, 0); // CR2: 1 stop bit
            reg_write(USART2 + 20, 0); // CR3: no DMA, no flow control
            reg_write(CR1, BASE);
            pac::NVIC::unpend(pac::Interrupt::USART2);
            pac::NVIC::unmask(pac::Interrupt::USART2);
        }
        Self { _uart: uart }
    }

    pub fn service_interrupt() -> bool {
        free(|cs| {
            let mut queues = QUEUES.borrow(cs).borrow_mut();
            let mut wake = false;
            // SAFETY: only the owner and its ISR access these registers,
            // serialized by critical sections.
            unsafe {
                let status = reg_read(SR);
                if status & (RXNE | RX_ERRORS) != 0 {
                    let byte = reg_read(DR) as u8;
                    wake = byte == 0 || status & RX_ERRORS != 0;
                    if status & RX_ERRORS != 0 {
                        if status & (1 << 3) != 0 {
                            queues.rx.lost(true);
                        }
                        if status & 0x07 != 0 {
                            queues.rx.lost(false);
                        }
                    } else {
                        queues.rx.push(byte);
                    }
                }
                if status & TXE != 0 && reg_read(CR1) & TXEIE != 0 {
                    if let Some(byte) = queues.tx.pop() {
                        reg_write(DR, u32::from(byte));
                    } else {
                        reg_write(CR1, BASE);
                    }
                }
            }
            wake
        })
    }

    pub fn rx_pending(&self) -> bool {
        free(|cs| QUEUES.borrow(cs).borrow().rx.bytes.len != 0)
    }

    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        free(|cs| QUEUES.borrow(cs).borrow_mut().rx.bytes.drain_into(dst))
    }

    pub fn try_write(&mut self, frame: &[u8]) -> bool {
        free(|cs| {
            if !QUEUES.borrow(cs).borrow_mut().tx.push_all(frame) {
                return false;
            }
            // SAFETY: same register ownership as the ISR.
            unsafe { reg_write(CR1, BASE | TXEIE) };
            true
        })
    }

    pub fn stats(&self) -> PanelUartStats {
        free(|cs| QUEUES.borrow(cs).borrow().rx.stats)
    }
}
