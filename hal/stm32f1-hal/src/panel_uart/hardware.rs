use super::{PanelUartStats, Receiver, Ring};
use crate::{reg_read, reg_write, stm32f1xx_hal::pac, RCC_APB1ENR, RCC_APB2ENR};
use core::cell::RefCell;
use cortex_m::interrupt::{free, Mutex};

// RM0008: USART3 is an APB1 peripheral. Reading SR followed by DR
// acknowledges RXNE and receiver errors.
const USART3: usize = 0x4000_4800;
const SR: usize = USART3;
const DR: usize = USART3 + 4;
const CR1: usize = USART3 + 12;
const RX_ERRORS: u32 = 0x0f;
const RXNE: u32 = 1 << 5;
const TXE: u32 = 1 << 7;
const TXEIE: u32 = 1 << 7;
const BASE: u32 = (1 << 13) | (1 << 5) | (1 << 3) | (1 << 2);
const GPIOB_CRH: usize = 0x4001_0c04;
const AFIO_MAPR: usize = 0x4001_0004;
const APB1RSTR: usize = 0x4002_1010;

struct Queues {
    rx: Receiver<1024>,
    tx: Ring<256>,
}

static QUEUES: Mutex<RefCell<Queues>> = Mutex::new(RefCell::new(Queues {
    rx: Receiver::new(),
    tx: Ring::new(),
}));

pub struct PanelUart {
    _uart: pac::USART3,
}

impl PanelUart {
    /// The caller owns USART3, PB10/PB11 and IRQ39 and installs the ISR.
    /// Configure while the scheduler is stopped.
    pub fn init(uart: pac::USART3, pclk1_hz: u32) -> Self {
        // SAFETY: exclusive USART3 ownership via the PAC, pins reserved
        // by the BSP. RMW preserves neighboring GPIO pins and clock gates.
        unsafe {
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | (1 << 3) | 1);
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 18));
            let _ = reg_read(RCC_APB1ENR);
            reg_write(APB1RSTR, reg_read(APB1RSTR) | (1 << 18));
            reg_write(APB1RSTR, reg_read(APB1RSTR) & !(1 << 18));
            // The Z400 keeps the default full SWJ configuration. SWJ_CFG
            // reads are undefined, so clear its readback when selecting
            // the no-remap PB10/11 setting.
            reg_write(AFIO_MAPR, reg_read(AFIO_MAPR) & !((7 << 24) | (3 << 4)));
            // PB10 TX alternate push-pull, 2MHz. PB11 RX floating input
            // to avoid loading ESP8266 GPIO15 with an internal pull-up.
            let pins = reg_read(GPIOB_CRH) & !((0xf << 8) | (0xf << 12));
            reg_write(GPIOB_CRH, pins | (0b1010 << 8) | (0b0100 << 12));
            reg_write(USART3 + 8, (pclk1_hz + 57_600) / 115_200);
            reg_write(USART3 + 16, 0); // CR2: 1 stop bit
            reg_write(USART3 + 20, 0); // CR3: no DMA, no flow control
            reg_write(CR1, BASE);
            pac::NVIC::unpend(pac::Interrupt::USART3);
            pac::NVIC::unmask(pac::Interrupt::USART3);
        }
        Self { _uart: uart }
    }

    /// No OS locks, allocations, blocking operations or logs in the ISR.
    pub fn on_interrupt() {
        Self::service_interrupt();
    }

    /// Drain the peripheral and report a frame delimiter or receive error.
    /// TX and intermediate RX bytes do not need to wake the parser task.
    pub fn service_interrupt() -> bool {
        free(|cs| {
            let mut queues = QUEUES.borrow(cs).borrow_mut();
            let mut wake = false;
            // SAFETY: only the owner and its ISR access these registers,
            // serialized by the corresponding critical sections.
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
            // SAFETY: same register and critical-section ownership as the
            // ISR. Enabling TXEIE kicks transmission when DR is empty.
            unsafe { reg_write(CR1, BASE | TXEIE) };
            true
        })
    }

    pub fn stats(&self) -> PanelUartStats {
        free(|cs| QUEUES.borrow(cs).borrow().rx.stats)
    }
}
