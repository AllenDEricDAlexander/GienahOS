//! Built-in Chip-Agnostic Pluggable Expansion Drivers (`SSD1306` OLED, `AT` Wi-Fi, `AT` BLE).

#![no_std]
use gienah_os_core::{device, io, resource};
#[path = "net/at.rs"]
pub mod at_net;
#[path = "display/ssd1306.rs"]
pub mod ssd1306;
#[path = "storage/w25q128.rs"]
pub mod w25q128;
#[path = "serial/wireless.rs"]
pub mod wireless;

pub use at_net::{parse_cwlap_line, parse_ipv4, AtNetStack};
pub use ssd1306::Ssd1306SharedI2c;
pub use w25q128::{SpiNor128, W25q128};
pub use wireless::{AtBleDriver, AtWifiDriver};
