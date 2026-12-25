//! Device-specific MQTT topics and publication intervals.
pub const TOPIC_VISITS: &str = "iot/devices/esp8266-001/visits";
pub const TOPIC_STATUS: &str = "iot/devices/esp8266-001/status";
pub const TOPIC_COMMANDS: &str = "iot/devices/esp8266-001/commands";
pub const TOPIC_ACK: &str = "iot/devices/esp8266-001/ack";
pub const TOPIC_OTA_PROGRESS: &str = "iot/devices/esp8266-001/ota/progress";
pub const TOPIC_WIFI_SCAN: &str = "iot/devices/esp8266-001/wifi-scan";
pub const TOPIC_DIAGNOSTICS: &str = "iot/devices/esp8266-001/diagnostics";
pub const TOPIC_EVENTS: &str = "iot/devices/esp8266-001/events";

pub const MQTT_RETRY_MS: u32 = 5_000;
pub const MQTT_SYNC_MS: u32 = 30_000;
