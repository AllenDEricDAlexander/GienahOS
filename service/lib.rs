//! Optional RTOS services and protocol codecs. Product routes, topics and
//! payloads live in the application components under `app/`.
#![no_std]

#[cfg(feature = "crypto")]
#[path = "support/crypto.rs"]
pub mod crypto;
#[cfg(any(feature = "http-server", feature = "ota"))]
#[path = "net/http-server/protocol.rs"]
pub mod http;
#[cfg(feature = "http-server")]
#[path = "net/http-server/runtime.rs"]
pub mod http_server;
#[cfg(feature = "json")]
#[path = "support/json.rs"]
pub mod json;
#[cfg(feature = "led-effect")]
#[path = "interaction/led-effect/mod.rs"]
pub mod led_fx;
#[cfg(feature = "mqtt-client")]
#[path = "net/mqtt-client/protocol.rs"]
pub mod mqtt;
#[cfg(feature = "mqtt-client")]
#[path = "net/mqtt-client/runtime.rs"]
pub mod mqtt_client;
#[cfg(feature = "ota")]
#[path = "system/ota/mod.rs"]
pub mod ota;
#[cfg(feature = "panel-link")]
#[path = "net/panel-link/session.rs"]
pub mod panel_link;
#[cfg(feature = "panel-link")]
#[path = "net/panel-link/mod.rs"]
pub mod panel_wire;
#[cfg(feature = "shell")]
#[path = "system/shell/mod.rs"]
pub mod shell;
#[cfg(feature = "tft-display")]
#[path = "interaction/tft-display/mod.rs"]
pub mod tft;
#[cfg(feature = "wifi-scan")]
#[path = "net/wifi-scan/mod.rs"]
pub mod wifi_probe;
