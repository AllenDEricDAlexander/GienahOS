//! QEMU word-spaced NS16550 console, independently available before HAL init.
use core::ptr;

const BASE: usize = 0x9D05_0020;

pub fn initialize() {
    unsafe {
        ptr::write_volatile((BASE + 0x0C) as *mut u32, 0x03);
        ptr::write_volatile((BASE + 0x08) as *mut u32, 0x07);
        ptr::write_volatile((BASE + 0x10) as *mut u32, 0x03);
    }
}

pub fn line(message: &str) {
    for byte in message.bytes().chain([b'\r', b'\n']) {
        unsafe {
            while ptr::read_volatile((BASE + 0x14) as *const u32) & 0x20 == 0 {}
            ptr::write_volatile(BASE as *mut u32, byte as u32);
        }
    }
}
