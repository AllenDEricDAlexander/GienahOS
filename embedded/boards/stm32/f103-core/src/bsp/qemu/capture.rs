//! A single opt-in RGB565 capture of the emulated GRAM update stream.
//! UART2 has a separate QEMU file backend; UART0 and UART1 are untouched.
//!
//! Format (little endian): GTF1, id:u32, width:u16, height:u16,
//! then sequential full-width tiles (y:u16, rows:u16, RLE runs of
//! count:u16/pixel:u16). END! and the capture ID terminate the frame.
use gienah_hal::HalError;

const UART: usize = 0x4000_e000;
const FR: usize = UART + 0x18;
const TX_FULL: u32 = 1 << 5;

pub(super) struct Capture {
    id: u32,
    next_y: Option<u16>,
}

impl Capture {
    pub(super) const fn new() -> Self {
        Self {
            id: 0,
            next_y: None,
        }
    }

    pub(super) fn arm(&mut self) -> Result<u32, HalError> {
        if self.next_y.is_some() {
            return Err(HalError::Busy);
        }
        // SAFETY: the paired simulated board owns PL011 UART2 exclusively.
        // This UART is initialized only when a capture is explicitly armed.
        unsafe {
            put(UART + 0x30, 0);
            put(UART + 0x2c, (3 << 5) | (1 << 4)); // 8N1, FIFO enabled
            put(UART + 0x30, 1 | (1 << 8)); // UARTEN, TXE
        }
        self.id = self.id.wrapping_add(1).max(1);
        self.next_y = Some(0);
        Ok(self.id)
    }

    pub(super) fn abort(&mut self) {
        self.next_y = None;
    }

    pub(super) fn tile(&mut self, x: u16, y: u16, w: u16, pixels: &[u16]) {
        let Some(expected_y) = self.next_y else {
            return;
        };
        let rows = pixels.len() / 480;
        // Capture only an entire, sequential redraw. The ordinary monitor
        // renderer uses one coherent Snapshot for all tiles of this frame.
        if x != 0
            || y != expected_y
            || w != 480
            || !(1..=4).contains(&rows)
            || pixels.len() != rows * 480
            || rows > usize::from(320 - y)
        {
            self.abort();
            return;
        }
        let end_y = y + rows as u16;
        // Each transfer is bounded by the existing small TFT tile; no full
        // frame or RLE staging allocation is required. A full TX FIFO aborts
        // capture without delaying or failing the normal panel update.
        let ok = (y != 0 || self.header())
            && pair(y, rows as u16)
            && encode(pixels)
            && (end_y != 320 || (write(b"END!") && write(&self.id.to_le_bytes())));
        self.next_y = (ok && end_y < 320).then_some(end_y);
    }

    fn header(&self) -> bool {
        write(b"GTF1") && write(&self.id.to_le_bytes()) && pair(480, 320)
    }
}

fn encode(pixels: &[u16]) -> bool {
    let Some((&first, rest)) = pixels.split_first() else {
        return false;
    };
    let mut color = first;
    let mut count = 1u16;
    for &pixel in rest {
        if pixel == color {
            count += 1; // the validated tile contains <= 2304 pixels
        } else {
            if !pair(count, color) {
                return false;
            }
            color = pixel;
            count = 1;
        }
    }
    pair(count, color)
}

fn pair(a: u16, b: u16) -> bool {
    write(&a.to_le_bytes()) && write(&b.to_le_bytes())
}

fn write(data: &[u8]) -> bool {
    // SAFETY: capture is serialized by the display lease, and no other
    // task/board component uses UART2. QEMU's file chardev avoids socket
    // backpressure. Never wait for a receiver or spin on a full FIFO.
    unsafe {
        for &byte in data {
            if core::ptr::read_volatile(FR as *const u32) & TX_FULL != 0 {
                return false;
            }
            put(UART, u32::from(byte));
        }
    }
    true
}

unsafe fn put(addr: usize, value: u32) {
    core::ptr::write_volatile(addr as *mut u32, value);
}
