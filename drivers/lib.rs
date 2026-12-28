//! Built-in chip-agnostic peripheral drivers (OLED, motion sensor, motor bridges, NOR and AT networking).

#![no_std]
use gienah_os_core::{device, io, resource};
#[path = "net/at.rs"]
pub mod at_net;
pub mod motor;
#[path = "sensors/mpu6050.rs"]
pub mod mpu6050;
#[path = "sensors/mpu6050_dmp.rs"]
pub mod mpu6050_dmp;
#[path = "display/ssd1306.rs"]
pub mod ssd1306;
#[path = "storage/w25q128.rs"]
pub mod w25q128;
#[path = "serial/wireless.rs"]
pub mod wireless;
#[path = "input/xpt2046.rs"]
pub mod xpt2046;

pub use at_net::{parse_cwlap_line, parse_ipv4, AtNetStack};
pub use motor::{Tb6612BridgeMap, Tb6612ChannelConfig, Tb6612DualOutput};
pub use mpu6050::{MotionSample, Mpu6050};
pub use ssd1306::Ssd1306SharedI2c;
pub use w25q128::{SpiNor128, W25q128};
pub use wireless::{AtBleDriver, AtWifiDriver};
