//! Start the Gienah Node application on the RTOS or the SDK.
//! The board-facing `gienah_os::iot` facade keeps existing imports available.
#![no_std]

mod runtime;

#[cfg(feature = "panel-link")]
pub use gienah_node::panel;
pub use runtime::{init_iot_nonblocking, poll_iot_nonblocking, spawn_iot_suite};

// Compatibility for board integrations, the virtual device and host tools.
pub use gienah_node::{
    enabled_services, init_iot_state, led_fx, try_with_iot_state, with_iot_state, IotState,
};
pub mod config {
    pub use gienah_node::config::*;
    #[cfg(feature = "mqtt")]
    pub use gienah_node::mqtt::topics::*;
}

pub mod diagnostics {
    pub use gienah_node::diagnostics::*;
    #[cfg(feature = "mqtt")]
    pub use gienah_node::mqtt::telemetry::{
        build_ack_json, build_device_status_json, build_diagnostics_json, build_event_json,
        build_ota_progress_json, build_visit_json,
    };
}

pub mod wifi_probe {
    #[cfg(feature = "mqtt")]
    pub use gienah_node::mqtt::telemetry::{execute_scan_into_json, try_execute_scan_into_json};
    pub use gienah_node::wifi_probe::WifiProbeState;
}

#[cfg(feature = "mqtt")]
pub use gienah_node::mqtt::{process_mqtt_command, MqttCmdFlags};
#[cfg(feature = "web")]
pub use gienah_node::web::{handle_http_request, ui_assets, HttpAction};
#[cfg(any(feature = "web", feature = "ota"))]
pub use gienah_service::http;
#[cfg(feature = "mqtt")]
pub use gienah_service::mqtt;
#[cfg(feature = "ota")]
pub use gienah_service::ota;
pub use gienah_service::{crypto, json};
