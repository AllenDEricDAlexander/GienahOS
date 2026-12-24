//! Cross-Chip Thread-Safe System Console & Leveled Logging Service (`kprintln!`, `kinfo!`, `kwarn!`, `kerror!`).
//!
//! Binds to any UART implementing [`gienah_hal::SerialPort`] (ESP8266 `Uart0`, STM32 `Stm32Uart1`,
//! or a host test mock buffer) and serializes task output through a **Priority-Inheriting `Mutex`**.

use core::cell::UnsafeCell;
use core::fmt::{self, Write};

use gienah_hal::{SerialPort, SerialWriter};
use gienah_kernel::{port, tick_count, Mutex, Timeout};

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

struct ConsoleSlot {
    port: Option<&'static mut (dyn SerialPort + Send)>,
}

struct SyncConsole(UnsafeCell<ConsoleSlot>);
unsafe impl Sync for SyncConsole {}

static CONSOLE_IO: SyncConsole = SyncConsole(UnsafeCell::new(ConsoleSlot { port: None }));
static CONSOLE_LOCK: Mutex<()> = Mutex::new(());

/// Bind a hardware (or mock) [`SerialPort`] as the global GienahOS console.
pub fn attach(serial: &'static mut (dyn SerialPort + Send)) {
    port::with_critical_section(|| unsafe {
        (*CONSOLE_IO.0.get()).port = Some(serial);
    });
}

/// Write formatted text safely from either pre-scheduler boot context or running RTOS task context.
pub fn write_fmt(args: fmt::Arguments<'_>) {
    if gienah_kernel::current_task_id().is_some() {
        if let Ok(_guard) = CONSOLE_LOCK.lock(Timeout::from_ms(250)) {
            write_raw_unlocked(args);
        }
    } else {
        port::with_critical_section(|| write_raw_unlocked(args));
    }
}

/// Write leveled log record (`[   1250ms][INFO ] message\r\n`).
pub fn log_fmt(level: LogLevel, args: fmt::Arguments<'_>) {
    let now = tick_count();
    write_fmt(format_args!("[{:>7}ms][{}] {}\n", now, level.tag(), args));
}

/// Emergency lock-free write for panic / CPU fault handlers when interrupts are masked.
pub fn write_emergency_fmt(args: fmt::Arguments<'_>) {
    let _ = port::with_critical_section(|| {
        write_raw_unlocked(args);
        unsafe {
            if let Some(ref mut p) = (*CONSOLE_IO.0.get()).port {
                p.flush();
            }
        }
    });
}

/// Poll one incoming byte from the system console UART (used by `gienah_os::shell`).
pub fn try_read_byte() -> Option<u8> {
    if gienah_kernel::current_task_id().is_some() {
        if let Ok(_guard) = CONSOLE_LOCK.lock(Timeout::from_ms(50)) {
            unsafe {
                return (*CONSOLE_IO.0.get())
                    .port
                    .as_mut()
                    .and_then(|p| p.try_read_byte());
            }
        }
        None
    } else {
        port::with_critical_section(|| unsafe {
            (*CONSOLE_IO.0.get())
                .port
                .as_mut()
                .and_then(|p| p.try_read_byte())
        })
    }
}

/// Echo a single raw byte to the system console UART.
pub fn write_byte(b: u8) {
    if gienah_kernel::current_task_id().is_some() {
        if let Ok(_guard) = CONSOLE_LOCK.lock(Timeout::from_ms(50)) {
            unsafe {
                if let Some(ref mut p) = (*CONSOLE_IO.0.get()).port {
                    p.write_byte(b);
                }
            }
        }
    } else {
        port::with_critical_section(|| unsafe {
            if let Some(ref mut p) = (*CONSOLE_IO.0.get()).port {
                p.write_byte(b);
            }
        });
    }
}

fn write_raw_unlocked(args: fmt::Arguments<'_>) {
    unsafe {
        if let Some(ref mut p) = (*CONSOLE_IO.0.get()).port {
            let mut writer = SerialWriter(&mut **p);
            let _ = writer.write_fmt(args);
        }
    }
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
