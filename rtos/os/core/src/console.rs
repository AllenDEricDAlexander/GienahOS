//! Cross-Chip Thread-Safe System Console & Leveled Logging Service (`kprintln!`, `kinfo!`, `kwarn!`, `kerror!`).
//!
//! Binds to any UART implementing [`gienah_hal::SerialPort`] (ESP8266 `Uart0`, STM32 `Stm32Uart1`,
//! or a host test mock buffer) and serializes task output through a **Priority-Inheriting `Mutex`**.

use core::fmt::{self, Write};

use crate::device;
use crate::io::IoOptions;
use crate::resource::{self, Owner, Resource};
use gienah_hal::{HalError, SerialPort, SerialWriter};
use gienah_kernel::{tick_count, Timeout};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    #[inline]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Info => "INFO ",
            Self::Warn => "WARN ",
            Self::Error => "ERROR",
        }
    }
}

/// Bind the system console to a registered serial device (uart0).
pub fn attach(serial: &'static mut (dyn SerialPort + Send)) {
    if let Some(old) = device::find("uart0") {
        resource::release_reservation(Resource::Device(old), Owner::CONSOLE)
            .expect("old console must be reserved");
        if let Err(error) = device::detach(old, Timeout::Immediate) {
            let _ = resource::reserve(Resource::Device(old), Owner::CONSOLE);
            panic!("cannot replace active console: {:?}", error);
        }
    }
    let handle = device::register_serial_named("uart0", "system-console", serial)
        .expect("cannot register system console");
    resource::reserve(Resource::Device(handle), Owner::CONSOLE)
        .expect("cannot reserve system console");
}

fn with_console<R>(
    timeout: Timeout,
    f: impl FnOnce(&mut dyn SerialPort) -> Result<R, HalError>,
) -> Result<R, HalError> {
    let handle = device::find("uart0").ok_or(HalError::NotAttached)?;
    device::with_serial_request(handle, IoOptions::new(Owner::CONSOLE, timeout), f)
}

/// Write formatted text serialized by the console device's task mutex.
pub fn write_fmt(args: fmt::Arguments<'_>) {
    let _ = with_console(Timeout::from_ms(250), |serial| {
        let mut writer = SerialWriter(serial);
        writer.write_fmt(args).map_err(|_| HalError::ProtocolError)
    });
}

/// Write leveled log record (`[   1250ms][INFO ] message\r\n`).
pub fn log_fmt(level: LogLevel, args: fmt::Arguments<'_>) {
    let now = tick_count();
    write_fmt(format_args!("[{:>7}ms][{}] {}\n", now, level.tag(), args));
}

/// Emergency write for panic or CPU fault handlers. If the interrupted
/// context already owns the UART, there is no safe second access; skip it.
pub fn write_emergency_fmt(args: fmt::Arguments<'_>) {
    let _ = device::with_console_emergency(|serial| {
        let mut writer = SerialWriter(serial);
        let result = writer.write_fmt(args);
        writer.0.flush();
        result.map_err(|_| HalError::ProtocolError)
    });
}

/// Poll one incoming byte from the system console UART.
pub fn try_read_byte() -> Option<u8> {
    try_read_byte_checked().ok().flatten()
}

pub fn try_read_byte_checked() -> Result<Option<u8>, HalError> {
    with_console(Timeout::from_ms(50), |serial| {
        serial.try_read_byte_checked()
    })
}

/// Echo a single raw byte to the system console UART.
pub fn write_byte(b: u8) {
    let _ = with_console(Timeout::from_ms(50), |serial| {
        serial.write_byte(b);
        Ok(())
    });
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {
        $crate::console::write_fmt(core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::console::write_fmt(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::console::write_fmt(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}

#[macro_export]
macro_rules! kinfo {
    ($($arg:tt)*) => {
        $crate::console::log_fmt($crate::console::LogLevel::Info, core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! kwarn {
    ($($arg:tt)*) => {
        $crate::console::log_fmt($crate::console::LogLevel::Warn, core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! kerror {
    ($($arg:tt)*) => {
        $crate::console::log_fmt($crate::console::LogLevel::Error, core::format_args!($($arg)*))
    };
}
