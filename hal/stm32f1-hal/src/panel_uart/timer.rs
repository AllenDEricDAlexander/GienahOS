//! Timer-paced full duplex 8N1 on otherwise unused header pins. The timers
//! only generate DMA requests. No alternate-function pins, per-bit IRQs or
//! masked bit-banging loops. RM0008 DMA2 mapping: TIM8_UP -> 1, TIM6_UP -> 3.
//! Channel 4 is SDIO and must never be stopped or acknowledged here.
use super::{waveform::*, PanelUartStats, Receiver, Ring};
use crate::{
    config_crl_crh, dma2::TimerChannels, reg_read, reg_write, stm32f1xx_hal::pac, GpioPort,
    Stm32Clock, RCC_APB1ENR, RCC_APB2ENR,
};
use core::{
    ptr,
    sync::atomic::{compiler_fence, Ordering},
};

const RCC_AHBENR: usize = 0x4002_1014;
const TIM8: usize = 0x4001_3400;
const TIM6: usize = 0x4000_1000;
const DMA: usize = 0x4002_0400;
const IFCR: usize = DMA + 4;
const RX: usize = DMA + 8;
const TX: usize = DMA + 0x30;
const COUNT: usize = 4;
const PERIPHERAL: usize = 8;
const MEMORY: usize = 12;
const RX_DONE: u32 = 1 << 1;
const RX_HALF: u32 = 1 << 2;
const RX_ERROR: u32 = 1 << 3;
const TX_ERROR: u32 = 1 << 11;
const MINC: u32 = 1 << 7;
const WORD_PORT: u32 = 2 << 8;
const RX_MODE: u32 = (2 << 12) | (1 << 10) | WORD_PORT | MINC | (1 << 5); // circular, word -> u16
const TX_MODE: u32 = (3 << 12) | (2 << 10) | WORD_PORT | MINC | (1 << 4); // u32 -> word
const BURST: usize = 114; // Maximum encoded panel frame in bytes.

// Never create a Rust reference into a buffer while DMA owns it. Use BSS,
// not the task stack, and keep addresses stable if PanelUart moves.
static mut SAMPLES: [u16; SAMPLE_COUNT] = [0; SAMPLE_COUNT];
static mut OUTPUT: [u32; BURST * SYMBOLS] = [0; BURST * SYMBOLS];

pub struct PanelUart {
    _owners: (pac::TIM8, pac::TIM6, TimerChannels),
    rx: Receiver<256>,
    tx: Ring<256>,
    decoder: Decoder,
    read: usize,
    tx_mask: u32,
    rx_mask: u16,
    active: bool,
    sampling: bool,
}

unsafe fn timer(addr: usize, ticks: u32) {
    reg_write(addr, 0);
    reg_write(addr + 0x0c, 0); // DIER disabled while setting up
    reg_write(addr + 0x28, 0); // PSC
    reg_write(addr + 0x2c, ticks - 1); // ARR
    reg_write(addr + 0x14, 1); // latch prescaler and reload CNT
    reg_write(addr + 0x10, 0);
    reg_write(addr + 0x0c, 1 << 8); // UDE, no interrupts
}

impl PanelUart {
    /// The board must reserve these GPIOs and leave their extension sockets empty.
    pub fn init(
        tim8: pac::TIM8,
        tim6: pac::TIM6,
        channels: TimerChannels,
        clock: Stm32Clock,
        pins: (GpioPort, u8, u8),
    ) -> Self {
        let (port, tx, rx) = pins;
        assert!(matches!(pins, (GpioPort::F, 6, 7) | (GpioPort::G, 14, 15)));
        let mut uart = Self {
            _owners: (tim8, tim6, channels),
            rx: Receiver::new(),
            tx: Ring::new(),
            decoder: Decoder::new(),
            read: 0,
            tx_mask: 1 << tx,
            rx_mask: 1 << rx,
            active: false,
            sampling: false,
        };
        // Fail closed when the external clock failed. Keep the panel usable.
        if clock.pclk2_hz != 72_000_000
            || clock.tim2_hz() != 72_000_000
            || port.require_clock().is_err()
        {
            uart.rx.stats.rx_errors = 1;
            return uart;
        }
        // SAFETY: channel tokens come from one DMA2 split before the scheduler
        // starts. Only the two timers and their two assigned channels are touched.
        unsafe {
            reg_write(RCC_AHBENR, reg_read(RCC_AHBENR) | (1 << 1));
            if reg_read(RCC_AHBENR) & (1 << 1) == 0 {
                uart.rx.stats.rx_errors = 1;
                return uart;
            }
            reg_write(RX, 0);
            reg_write(TX, 0);
            reg_write(TX + COUNT, 0);
            reg_write(IFCR, 0xf | (0xf << 8));
            reg_write(port.base() + 0x10, uart.tx_mask); // idle high before output enable
            config_crl_crh(port, tx, 0b0010);
            config_crl_crh(port, rx, 0b0100); // floating: do not pull up GPIO15
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | (1 << 13));
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | (1 << 4));
            let _ = reg_read(RCC_APB1ENR);
            timer(TIM8, SAMPLE_TICKS);
            timer(TIM6, BIT_TICKS);
            reg_write(RX + PERIPHERAL, (port.base() + 8) as u32); // IDR
            reg_write(RX + MEMORY, ptr::addr_of_mut!(SAMPLES) as u32);
            reg_write(TX + PERIPHERAL, (port.base() + 0x10) as u32); // BSRR
            reg_write(TX + MEMORY, ptr::addr_of_mut!(OUTPUT) as u32);
        }
        uart.active = true;
        uart
    }

    // Kick a queued batch only once the previous DMA transfer is complete.
    // Resetting CNT guarantees a whole stop bit between consecutive batches.
    fn transmit(&mut self) {
        if !self.active {
            return;
        }
        // SAFETY: channel 3 is exclusively owned by this task. The waveform
        // is immutable until the last BSRR transfer has finished.
        unsafe {
            if reg_read(DMA) & TX_ERROR != 0 {
                reg_write(TIM6, 0);
                reg_write(TX, 0);
                reg_write(IFCR, 0xf << 8);
                reg_write(reg_read(TX + PERIPHERAL) as usize, self.tx_mask);
                reg_write(TX + COUNT, 0);
                // Fence the failed frame before sending another complete one.
                self.tx.clear();
                self.tx.push(0);
            }
            if self.tx.len == 0 || reg_read(TX + COUNT) != 0 {
                return;
            }
            reg_write(TIM6, 0);
            reg_write(TX, 0);
            reg_write(IFCR, 0xf << 8);
            compiler_fence(Ordering::Acquire);
            let wave = ptr::addr_of_mut!(OUTPUT).cast::<u32>();
            let mut n = 0;
            for _ in 0..self.tx.len.min(BURST) {
                let b = self.tx.pop().unwrap();
                encode(b, self.tx_mask, |word| {
                    wave.add(n).write(word);
                    n += 1;
                });
            }
            reg_write(TX + COUNT, n as u32);
            reg_write(TIM6 + 0x24, 0);
            compiler_fence(Ordering::Release);
            reg_write(TX, TX_MODE | 1);
            reg_write(TIM6, 1);
        }
    }

    fn receive(&mut self) {
        // SAFETY: DMA writes IDR samples in a circular buffer. Only read
        // completed samples. Check for overtake again after preemptible work
        // and invalidate the batch before exposing bytes to the protocol.
        unsafe {
            let flags = reg_read(DMA);
            if !self.sampling || flags & RX_ERROR != 0 {
                if self.sampling {
                    self.rx.lost(false);
                }
                self.decoder = Decoder::new();
                reg_write(TIM8, 0);
                reg_write(RX, 0);
                reg_write(IFCR, 0xf);
                reg_write(RX + COUNT, SAMPLE_COUNT as u32);
                self.read = 0;
                self.sampling = true;
                compiler_fence(Ordering::Release);
                reg_write(RX, RX_MODE | 1);
                reg_write(TIM8, 1);
                return;
            }
            let boundaries = RX_DONE | RX_HALF;
            // Clear only the observed channel-1 boundaries, never SDIO flags.
            reg_write(IFCR, flags & boundaries);
            let pos = (SAMPLE_COUNT - reg_read(RX + COUNT) as usize) & (SAMPLE_COUNT - 1);
            let Some(n) = pending(self.read, pos, flags & boundaries == boundaries) else {
                self.decoder = Decoder::new();
                self.rx.lost(true);
                self.read = pos;
                return;
            };
            compiler_fence(Ordering::Acquire);
            let samples = ptr::addr_of!(SAMPLES).cast::<u16>();
            for _ in 0..n {
                let high = samples.add(self.read).read_volatile() & self.rx_mask != 0;
                self.decoder.sample(high, &mut self.rx);
                self.read = (self.read + 1) & (SAMPLE_COUNT - 1);
            }
            compiler_fence(Ordering::Acquire);
            if reg_read(DMA) & (boundaries | RX_ERROR) != 0 {
                let now = (SAMPLE_COUNT - reg_read(RX + COUNT) as usize) & (SAMPLE_COUNT - 1);
                if reg_read(DMA) & RX_ERROR != 0
                    || now.wrapping_sub(pos) & (SAMPLE_COUNT - 1) >= HALF
                    || reg_read(DMA) & boundaries == boundaries
                {
                    self.rx.lost(true);
                    self.decoder = Decoder::new();
                    self.read = now;
                }
            }
        }
    }

    pub fn read(&mut self, dst: &mut [u8]) -> usize {
        if !self.active {
            return 0;
        }
        self.transmit();
        self.receive();
        self.rx.bytes.drain_into(dst)
    }

    pub fn try_write(&mut self, frame: &[u8]) -> bool {
        if !self.active || !self.tx.push_all(frame) {
            return false;
        }
        self.transmit();
        true
    }

    pub fn stats(&self) -> PanelUartStats {
        self.rx.stats
    }
}
