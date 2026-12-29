//! Device-specific MQTT topics and publication intervals.
macro_rules! topic {
    ($suffix:literal) => {
        concat!("iot/devices/", env!("GIENAH_NODE_DEVICE_ID"), "/", $suffix)
    };
}

pub const TOPIC_VISITS: &str = topic!("visits");
pub const TOPIC_STATUS: &str = topic!("status");
pub const TOPIC_COMMANDS: &str = topic!("commands");
pub const TOPIC_ACK: &str = topic!("ack");
pub const TOPIC_OTA_PROGRESS: &str = topic!("ota/progress");
pub const TOPIC_WIFI_SCAN: &str = topic!("wifi-scan");
pub const TOPIC_DIAGNOSTICS: &str = topic!("diagnostics");
pub const TOPIC_EVENTS: &str = topic!("events");

#[cfg(feature = "panel-link")]
pub const TOPIC_PANEL: &str = topic!("panel/telemetry");
#[cfg(feature = "panel-link")]
pub const TOPIC_HISTORY: &str = topic!("panel/history");
#[cfg(feature = "panel-link")]
pub const TOPIC_LINK_METRICS: &str = topic!("link/metrics");
#[cfg(feature = "panel-link")]
pub const TOPIC_LINK_EVENTS: &str = topic!("link/events");
#[cfg(feature = "panel-link")]
pub const TOPIC_VISION: &str = topic!("panel/vision");

pub const MQTT_RETRY_MS: u32 = 5_000;
pub const MQTT_SYNC_MS: u32 = 30_000;
