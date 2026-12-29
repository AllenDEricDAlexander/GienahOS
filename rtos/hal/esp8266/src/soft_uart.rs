//! Cycle-Timed Software UART (`Esp8266SoftUart`) for External AT Wireless Modules.
//!
//! Because ESP8266's `UART0` (`GPIO1/GPIO3`) is wired to the NodeMCU USB-Serial bridge for the
//! GienahOS console & shell and `UART1` (`GPIO2`) is TX-only, `Esp8266SoftUart` provides a clean
//! polled 8N1 UART on two GPIOs (default `TX = GPIO14/D5`, `RX = GPIO12/D6`).
//! CCOUNT supplies bit timing. There is no hardware RX FIFO during transmit.

use gienah_hal::{InputPin, OutputPin, SerialRead, SerialWrite};

use crate::gpio::GpioPin;

pub struct Esp8266SoftUart {
    tx: GpioPin,
    rx: GpioPin,
    cycles_per_bit: u32,
    cycles_per_ms: u32,
}

impl Esp8266SoftUart {
    /// Initialize an 8N1 software UART on `tx_pin` (idle HIGH) and `rx_pin` (input pull-up).
    pub fn new(tx_pin: u8, rx_pin: u8, cpu_hz: u32, baud: u32) -> Self {
        let tx = GpioPin::into_output(tx_pin, true);
        let rx = GpioPin::into_input(rx_pin, true);
        let cycles_per_bit = (cpu_hz / baud.max(1200)).max(100);
        Self {
            tx,
            rx,
            cycles_per_bit,
            cycles_per_ms: (cpu_hz / 1_000).max(1),
        }
    }

    #[inline]
    fn read_ccount() -> u32 {
        #[cfg(target_arch = "xtensa")]
        {
            let v: u32;
            unsafe {
                core::arch::asm!("rsr {0}, ccount", out(reg) v, options(nomem, nostack));
            }
            v
        }
        #[cfg(not(target_arch = "xtensa"))]
        {
            0
        }
    }

    #[inline]
    fn wait_until(start: u32, target_delta: u32) {
        #[cfg(target_arch = "xtensa")]
        while (Self::read_ccount().wrapping_sub(start)) < target_delta {
            core::hint::spin_loop();
        }
        #[cfg(not(target_arch = "xtensa"))]
        let _ = (start, target_delta);
    }
}

impl SerialWrite for Esp8266SoftUart {
    fn write_byte(&mut self, byte: u8) {
        let cpb = self.cycles_per_bit;
        #[cfg(target_arch = "xtensa")]
        let prev_ps: u32;
        #[cfg(target_arch = "xtensa")]
        unsafe {
            core::arch::asm!("rsil {0}, 15", out(reg) prev_ps, options(nomem, nostack));
        }

        let t0 = Self::read_ccount();
        // Start bit (LOW)
        self.tx.set_low();
        let mut step = cpb;
        Self::wait_until(t0, step);

        // 8 data bits (LSB first)
        let mut b = byte;
        for _ in 0..8 {
            if (b & 1) != 0 {
                self.tx.set_high();
            } else {
                self.tx.set_low();
            }
            b >>= 1;
            step = step.wrapping_add(cpb);
            Self::wait_until(t0, step);
        }

        // Stop bit (HIGH)
        self.tx.set_high();
        step = step.wrapping_add(cpb);
        Self::wait_until(t0, step);

        #[cfg(target_arch = "xtensa")]
        unsafe {
            core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
        }
    }

    fn flush(&mut self) {}
}

impl SerialRead for Esp8266SoftUart {
    fn rx_clock(&self) -> Option<(u32, u32)> {
        cfg!(target_arch = "xtensa").then(|| (Self::read_ccount(), self.cycles_per_ms))
    }

    fn try_read_byte(&mut self) -> Option<u8> {
        // Non-blocking start-bit check: idle UART line sits HIGH (pull-up).
        if self.rx.is_high() {
            return None;
        }

        let cpb = self.cycles_per_bit;
        #[cfg(target_arch = "xtensa")]
        let prev_ps: u32;
        #[cfg(target_arch = "xtensa")]
        unsafe {
            core::arch::asm!("rsil {0}, 15", out(reg) prev_ps, options(nomem, nostack));
        }

        let t0 = Self::read_ccount();
        // Sample center of start bit (+0.5 bit) to reject short glitches
        let mut step = cpb / 2;
        Self::wait_until(t0, step);
        if self.rx.is_high() {
            #[cfg(target_arch = "xtensa")]
            unsafe {
                core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
            }
            return None;
        }

        let mut val = 0u8;
        for bit in 0..8 {
            step = step.wrapping_add(cpb);
            Self::wait_until(t0, step);
            if self.rx.is_high() {
                val |= 1u8 << bit;
            }
        }
        // Wait through stop bit center
        step = step.wrapping_add(cpb);
        Self::wait_until(t0, step);

        #[cfg(target_arch = "xtensa")]
        unsafe {
            core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
        }
        Some(val)
    }
}
