//! # `gienah-hal` — Unified Cross-Chip & Pluggable Hardware Abstraction Traits
//!
//! Provides zero-dependency traits across all hardware tiers of GienahOS:
//! - **Core Pins & Serial**: [`OutputPin`], [`StatefulOutputPin`], [`InputPin`], [`Led`], [`SerialPort`]
//! - **Board IO Controllers** ([`io`]): [`io::GpioController`], [`io::PwmController`], [`io::AdcController`]
//! - **Peripheral Buses** ([`bus`]): [`bus::I2cBus`], [`bus::SpiBus`], portable [`bus::SoftI2c`], [`bus::SoftSpi`]
//! - **Hot-Pluggable Expansions** ([`expansion`]): [`expansion::WifiModule`], [`expansion::BluetoothModule`], [`expansion::DisplayModule`]

#![no_std]

use core::fmt;

pub mod bus;
pub mod expansion;
pub mod io;
pub mod net;
pub mod storage;

pub use bus::{I2cBus, OpenDrainPin, SoftI2c, SoftSpi, SpiBus};
pub use expansion::{
    BleState, BluetoothModule, DeviceClass, DisplayModule, PlugState, WifiLinkState, WifiModule,
};
pub use io::{AdcController, GpioController, PinMode, PwmController};
pub use net::{
    parse_ipv4, NetStack, SocketId, WifiApInfo, WifiEncryption, WifiStationStatus, MAX_NET_SOCKETS,
};
pub use storage::{FlashStorage, PlatformHeap, SystemControl};

/// Unified hardware / peripheral error code across onboard IO and pluggable buses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HalError {
    /// Invalid or reserved pin/channel number (e.g. SPI Flash pins `GPIO6..11` on ESP8266).
    InvalidChannel,
    /// Target device did not acknowledge on I2C / UART bus (unplugged or powered off).
    BusNack,
    /// Hardware or bus operation timed out.
    Timeout,
    /// Peripheral slot is not mounted or currently offline.
    NotAttached,
    /// Requested mode or parameter is unsupported by this hardware driver.
    Unsupported,
    /// Low-level framing or protocol error.
    ProtocolError,
    /// A device or resource is currently held by an incompatible owner.
    Busy,
    /// A handle belongs to a previously detached device instance.
    StaleHandle,
    /// A fixed-capacity device or resource table has no available entry.
    NoCapacity,
    /// A pending I/O request was cancelled before it could finish.
    Cancelled,
}

/// Digital push-pull or open-drain output pin.
pub trait OutputPin {
    fn set_high(&mut self);
    fn set_low(&mut self);

    #[inline]
    fn set_level(&mut self, high: bool) {
        if high {
            self.set_high();
        } else {
            self.set_low();
        }
    }
}

/// Output pin whose driven state can be read back and toggled atomically.
pub trait StatefulOutputPin: OutputPin {
    fn is_set_high(&self) -> bool;

    #[inline]
    fn is_set_low(&self) -> bool {
        !self.is_set_high()
    }

    #[inline]
    fn toggle(&mut self) -> bool {
        let next = !self.is_set_high();
        self.set_level(next);
        next
    }
}

/// Digital input pin.
pub trait InputPin {
    fn is_high(&self) -> bool;

    #[inline]
    fn is_low(&self) -> bool {
        !self.is_high()
    }
}

/// Polarity-agnostic onboard LED abstraction.
pub trait Led {
    fn turn_on(&mut self);
    fn turn_off(&mut self);
    fn is_on(&self) -> bool;

    #[inline]
    fn toggle(&mut self) -> bool {
        if self.is_on() {
            self.turn_off();
            false
        } else {
            self.turn_on();
            true
        }
    }
}

pub struct ActiveLowLed<P>(pub P);

impl<P: StatefulOutputPin> Led for ActiveLowLed<P> {
    #[inline]
    fn turn_on(&mut self) {
        self.0.set_low();
    }

    #[inline]
    fn turn_off(&mut self) {
        self.0.set_high();
    }

    #[inline]
    fn is_on(&self) -> bool {
        self.0.is_set_low()
    }
}

pub struct ActiveHighLed<P>(pub P);

impl<P: StatefulOutputPin> Led for ActiveHighLed<P> {
    #[inline]
    fn turn_on(&mut self) {
        self.0.set_high();
    }

    #[inline]
    fn turn_off(&mut self) {
        self.0.set_low();
    }

    #[inline]
    fn is_on(&self) -> bool {
        self.0.is_set_high()
    }
}

pub trait SerialWrite {
    fn write_byte(&mut self, byte: u8);
    fn flush(&mut self);

    fn write_str_crlf(&mut self, s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
    }
}

pub trait SerialRead {
    fn try_read_byte(&mut self) -> Option<u8>;

    /// Buffered ports signal loss before returning any bytes after an overrun.
    /// Line-oriented consumers must discard the damaged line.
    fn try_read_byte_checked(&mut self) -> Result<Option<u8>, HalError> {
        Ok(self.try_read_byte())
    }

    /// Free-running counter and ticks per millisecond, when available even
    /// before the scheduler starts. Compare elapsed ticks with wrapping_sub
    /// and bound the wait to less than one counter period.
    fn rx_clock(&self) -> Option<(u32, u32)> {
        None
    }
}

pub trait SerialPort: SerialWrite + SerialRead {}
impl<T: SerialWrite + SerialRead + ?Sized> SerialPort for T {}

pub struct SerialWriter<'a, S: SerialWrite + ?Sized>(pub &'a mut S);

impl<S: SerialWrite + ?Sized> fmt::Write for SerialWriter<'_, S> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.0.write_str_crlf(s);
        Ok(())
    }
}

pub trait Watchdog {
    fn feed(&mut self);
}

pub trait ClockInfo {
    fn cpu_hz(&self) -> u32;
    fn bus_hz(&self) -> u32;
}
