//! Software components. Product routes, topics, payloads and web assets live
//! with the firmware that selects them.
#![no_std]

#[cfg(feature = "iot-base")]
use gienah_os_core::resource;
#[cfg(feature = "alloc")]
use gienah_os_core::watchdog;
use gienah_os_core::{console, device};

#[cfg(feature = "iot-base")]
#[path = "support/crypto.rs"]
pub mod crypto;
#[cfg(any(feature = "web", feature = "ota"))]
#[path = "net/http-server/protocol.rs"]
pub mod http;
#[cfg(feature = "web")]
#[path = "net/http-server/runtime.rs"]
pub mod http_server;
#[cfg(feature = "iot-base")]
#[path = "support/json.rs"]
pub mod json;
#[cfg(feature = "iot-base")]
#[path = "interaction/led-effect/mod.rs"]
pub mod led_fx;
#[cfg(feature = "mqtt")]
#[path = "net/mqtt-client/protocol.rs"]
pub mod mqtt;
#[cfg(feature = "mqtt")]
#[path = "net/mqtt-client/runtime.rs"]
pub mod mqtt_client;
#[cfg(feature = "ota")]
#[path = "system/ota/mod.rs"]
pub mod ota;
#[path = "system/shell/mod.rs"]
pub mod shell;
#[cfg(feature = "iot-base")]
#[path = "net/wifi-scan/mod.rs"]
pub mod wifi_probe;
