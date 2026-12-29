//! USART1's one-byte receive register cannot wait for the 10 ms Shell poll.
//! The interrupt handler only touches RX, never the console lock or scheduler.

use super::rx_queue::{Rx, RX_ERRORS};
use super::{
    reg_read, reg_write, stm32f1xx_hal::pac, HalError, SerialRead, SerialWrite, Stm32Uart1,
    SR_RXNE, USART_CR1, USART_DR, USART_SR,
};
use core::cell::RefCell;
use cortex_m::interrupt::{free, Mutex};

const RXNEIE: u32 = 1 << 5;

static RX: Mutex<RefCell<Rx>> = Mutex::new(RefCell::new(Rx::new()));

pub struct BufferedUart1 {
    tx: Stm32Uart1,
    _uart: pac::USART1,
}

impl BufferedUart1 {
    /// The caller must install `on_interrupt` as the USART1 ISR.
    pub fn init(uart: pac::USART1, pclk2_hz: u32, baud: u32) -> Self {
        let tx = Stm32Uart1::init(pclk2_hz, baud);
        unsafe {
            reg_write(USART_CR1, reg_read(USART_CR1) | RXNEIE);
            pac::NVIC::unmask(pac::Interrupt::USART1);
        }
        Self { tx, _uart: uart }
    }

    pub fn on_interrupt() {
        let status = unsafe { reg_read(USART_SR) };
        if status & (SR_RXNE | RX_ERRORS) != 0 {
            // RM0008: a read of SR followed by DR acknowledges RXNE and errors.
            let byte = unsafe { reg_read(USART_DR) as u8 };
            free(|cs| RX.borrow(cs).borrow_mut().push(status, byte));
        }
    }
}

impl SerialWrite for BufferedUart1 {
    fn write_byte(&mut self, byte: u8) {
        self.tx.write_byte(byte);
    }

    fn flush(&mut self) {
        self.tx.flush();
    }
}

impl SerialRead for BufferedUart1 {
    fn try_read_byte(&mut self) -> Option<u8> {
        self.try_read_byte_checked().ok().flatten()
    }

    fn try_read_byte_checked(&mut self) -> Result<Option<u8>, HalError> {
        free(|cs| RX.borrow(cs).borrow_mut().pop())
    }
}
