//! Pluggable Expansion Peripheral Traits (`WifiModule`, `BluetoothModule`, `DisplayModule`).
//!
//! Designed for hot-plug & optional-expansion boards:
//! - Boards **with** Wi-Fi, Bluetooth, or Display register their concrete driver; `probe()` detects
//!   whether the hardware module actually responds on the wire (e.g., I2C `0x3C` ACK or UART `AT -> OK`).
//! - Boards **without** these expansions either skip registration or let `probe()` mark them `Offline`,
//!   allowing the exact same OS & application code to run cleanly across all hardware variants!

use crate::HalError;

/// High-level device category tracked by `gienah-os` Device Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceClass {
    Gpio,
    Pwm,
    Adc,
    I2cBus,
    SpiBus,
    Wifi,
    Bluetooth,
    Display,
    NetStack,
    Flash,
    Serial,
    SystemControl,
}

impl DeviceClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpio => "GPIO",
            Self::Pwm => "PWM",
            Self::Adc => "ADC",
            Self::I2cBus => "I2C",
            Self::SpiBus => "SPI",
            Self::Wifi => "Wi-Fi",
            Self::Bluetooth => "BLE/BT",
            Self::Display => "Display",
            Self::NetStack => "NetStack",
            Self::Flash => "Flash",
            Self::Serial => "Serial",
            Self::SystemControl => "System",
        }
    }
}

/// Runtime hot-plug attachment & health status of a peripheral slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlugState {
    /// No driver mounted in this board configuration.
    Unmounted,
    /// Driver mounted, but physical device did not respond to `probe()` (unplugged / absent).
    Offline,
    /// Driver mounted and hardware responded (`Online` & ready for requests).
    Online,
}

impl PlugState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unmounted => "UNMOUNTED",
            Self::Offline => "OFFLINE",
            Self::Online => "ONLINE",
        }
    }
}

// ============================================================================
// Pluggable Wi-Fi Expansion Trait (`WifiModule`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiLinkState {
    Disconnected,
    Connected { ip: [u8; 4] },
}

pub trait WifiModule {
    fn driver_name(&self) -> &'static str;

    /// Check whether the Wi-Fi hardware/co-processor is physically present and responsive.
    fn probe(&mut self) -> bool;

    /// Associate with an 802.11 Access Point (`SSID` + `password`), returning assigned IPv4 address.
    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError>;

    /// Disconnect from the current Access Point.
    fn disconnect_ap(&mut self) -> Result<(), HalError>;

    /// Query current link & IPv4 status.
    fn link_state(&self) -> WifiLinkState;

    /// Transmit payload bytes over the module's active transport session.
    fn send_frame(&mut self, payload: &[u8]) -> Result<usize, HalError>;
}

// ============================================================================
// Pluggable Bluetooth / BLE Expansion Trait (`BluetoothModule`)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BleState {
    Idle,
    Advertising,
    Connected,
}

pub trait BluetoothModule {
    fn driver_name(&self) -> &'static str;

    /// Check whether the Bluetooth/BLE module is physically present and responsive.
    fn probe(&mut self) -> bool;

    /// Configure BLE peripheral advertising name and enable/disable advertising.
    fn set_advertising(&mut self, device_name: &str, enable: bool) -> Result<(), HalError>;

    /// Query current BLE state.
    fn state(&self) -> BleState;

    /// Transmit GATT notification / SPP data payload.
    fn send_data(&mut self, data: &[u8]) -> Result<usize, HalError>;

    /// Non-blocking receive of incoming BLE GATT / SPP bytes into `buf`, returning bytes read.
    fn recv_data(&mut self, buf: &mut [u8]) -> Result<usize, HalError>;
}

// ============================================================================
// Pluggable Display Screen Expansion Trait (`DisplayModule`)
// ============================================================================

pub trait DisplayModule {
    fn driver_name(&self) -> &'static str;

    /// Probe whether the display controller is connected on the bus (e.g. I2C `0x3C`) and initialize it.
    fn probe(&mut self) -> bool;

    /// Screen pixel dimensions `(width, height)`, e.g. `(128, 64)`.
    fn dimensions(&self) -> (u16, u16);

    /// Clear the entire display surface.
    fn clear(&mut self) -> Result<(), HalError>;

    /// Render an ASCII text string at character cell `(col, row)` (`row` = 8-pixel text line `0..7`).
    fn write_text(&mut self, col: u8, row: u8, text: &str) -> Result<(), HalError>;

    /// Adjust display contrast / brightness (`0..=255`).
    fn set_contrast(&mut self, contrast: u8) -> Result<(), HalError>;

    /// Release retained bus/address resources before deregistration.
    fn on_detach(&mut self) {}
}
