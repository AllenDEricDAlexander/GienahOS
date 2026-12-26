use core::ptr;

pub fn initialize() {
    #[cfg(feature = "qemu")]
    unsafe {
        ptr::write_volatile(0x4000_C030 as *mut u32, 0x301);
    }
    #[cfg(not(feature = "qemu"))]
    unsafe {
        let rcc = 0x4002_1018 as *mut u32;
        ptr::write_volatile(rcc, ptr::read_volatile(rcc) | (1 << 2) | (1 << 14));
        let _ = ptr::read_volatile(rcc);
        let gpio = 0x4001_0804 as *mut u32;
        ptr::write_volatile(gpio, (ptr::read_volatile(gpio) & !0xF0) | 0xB0);
        ptr::write_volatile(0x4001_3808 as *mut u32, 69);
        ptr::write_volatile(0x4001_380C as *mut u32, (1 << 13) | (1 << 3));
    }
}

pub fn line(message: &str) {
    for byte in message.bytes().chain([b'\r', b'\n']) {
        #[cfg(feature = "qemu")]
        unsafe {
            while ptr::read_volatile(0x4000_C018 as *const u32) & (1 << 5) != 0 {}
            ptr::write_volatile(0x4000_C000 as *mut u32, byte as u32);
        }
        #[cfg(not(feature = "qemu"))]
        unsafe {
            while ptr::read_volatile(0x4001_3800 as *const u32) & (1 << 7) == 0 {}
            ptr::write_volatile(0x4001_3804 as *mut u32, byte as u32);
        }
    }
}

/// Wait until the final byte has left the UART shift register. The application
/// reset entry can change the system clock immediately after the handoff.
pub fn flush() {
    #[cfg(feature = "qemu")]
    unsafe {
        while ptr::read_volatile(0x4000_C018 as *const u32) & (1 << 3) != 0 {}
    }
    #[cfg(not(feature = "qemu"))]
    unsafe {
        while ptr::read_volatile(0x4001_3800 as *const u32) & (1 << 6) == 0 {}
    }
}
