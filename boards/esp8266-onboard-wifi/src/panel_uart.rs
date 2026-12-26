//! The SDK UART0 transport and an isolated RAM-only OS console.

use gienah_hal::{SerialRead, SerialWrite};
use gienah_os::iot::panel::{PanelIo, UartStats};

#[repr(C)]
#[derive(Default)]
struct RawStats {
    rx_overflow: u32,
    rx_high_water: u32,
    rx_errors: u32,
}

extern "C" {
    fn gienah_sdk_panel_uart_init();
    fn gienah_sdk_panel_uart_stop();
    fn gienah_sdk_panel_uart_read(dst: *mut u8, capacity: usize) -> usize;
    fn gienah_sdk_panel_uart_try_write(frame: *const u8, len: usize) -> u8;
    fn gienah_sdk_panel_uart_stats(out: *mut RawStats);
}

/// Access to the transport is confined to the single SDK task callback.
pub struct PanelUart;

impl PanelUart {
    pub fn init() {
        // The C entry point switches UART0 only once, after SDK startup.
        unsafe { gienah_sdk_panel_uart_init() }
    }

    // Keep the UART frame buffers out of the shared SDK stack frame
    // while the HTTP, MQTT and Flash handlers are running.
    #[inline(never)]
    pub fn poll(now_ms: u32) {
        gienah_os::iot::panel::poll(now_ms, &mut Self);
    }

    /// Return the UART to its download pins before an intentional reboot.
    pub fn stop() {
        unsafe { gienah_sdk_panel_uart_stop() }
    }
}

impl PanelIo for PanelUart {
    fn read(&mut self, dst: &mut [u8]) -> usize {
        // The C function copies at most the provided capacity and retains no
        // pointers. It serializes ring access with the UART interrupt.
        unsafe { gienah_sdk_panel_uart_read(dst.as_mut_ptr(), dst.len()) }.min(dst.len())
    }

    fn try_write(&mut self, frame: &[u8]) -> bool {
        // The SDK transport either copies the complete encoded frame into the
        // UART FIFO or reports backpressure without transmitting a fragment.
        unsafe { gienah_sdk_panel_uart_try_write(frame.as_ptr(), frame.len()) != 0 }
    }

    fn stats(&self) -> UartStats {
        let mut raw = RawStats::default();
        unsafe { gienah_sdk_panel_uart_stats(&mut raw) }
        UartStats {
            rx_overflow: raw.rx_overflow,
            rx_high_water: raw.rx_high_water,
            rx_errors: raw.rx_errors,
        }
    }
}

/// Keep the most recent kernel console text in DRAM for debugger inspection.
/// This buffer is deliberately not exposed by a network API. Product link
/// diagnostics have their own bounded, structured event log.
pub struct RamConsole {
    bytes: [u8; 256],
    next: usize,
}

impl RamConsole {
    pub const fn new() -> Self {
        Self {
            bytes: [0; 256],
            next: 0,
        }
    }
}

impl SerialWrite for RamConsole {
    fn write_byte(&mut self, byte: u8) {
        self.bytes[self.next] = byte;
        self.next = (self.next + 1) % self.bytes.len();
    }

    fn flush(&mut self) {}
}

impl SerialRead for RamConsole {
    fn try_read_byte(&mut self) -> Option<u8> {
        None
    }
}
