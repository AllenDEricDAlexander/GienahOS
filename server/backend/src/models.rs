use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ============================================================================
// Inbound MQTT Telemetry & Device Messages
// ============================================================================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisitMessage {
    pub device_id: Option<String>,
    pub boot_id: Option<String>,
    pub count: Option<i64>,
    pub path: Option<String>,
    pub uptime_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatusMessage {
    pub device_id: Option<String>,
    pub online: Option<bool>,
    pub boot_id: Option<String>,
    pub target_model: Option<String>,
    pub firmware_version: Option<String>,
    pub firmware_tag: Option<String>,
    pub build_time: Option<String>,
    pub runtime_mode: Option<String>,
    pub cpu_freq_mhz: Option<u32>,
    #[serde(alias = "cpuFreqMHz")]
    pub cpu_freq_mhz_alt: Option<u32>,
    pub free_heap: Option<u64>,
    pub led_state: Option<String>,
    pub free_sketch_space: Option<u64>,
    pub rssi: Option<i32>,
}

impl DeviceStatusMessage {
    pub fn effective_cpu_mhz(&self) -> Option<u32> {
        self.cpu_freq_mhz_alt.or(self.cpu_freq_mhz)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsMessage {
    pub device_id: Option<String>,
    pub boot_id: Option<String>,
    pub target_model: Option<String>,
    pub firmware_version: Option<String>,
    pub firmware_tag: Option<String>,
    pub build_time: Option<String>,
    pub chip_id: Option<String>,
    pub runtime_mode: Option<String>,
    #[serde(rename = "cpuFreqMHz", alias = "cpuFreqMhz")]
    pub cpu_freq_mhz: Option<u32>,
    pub heap_source: Option<String>,
    pub heap_total: Option<u64>,
    pub free_heap: Option<u64>,
    pub min_free_heap: Option<u64>,
    pub max_free_block_size: Option<u64>,
    pub heap_fragmentation: Option<u32>,
    pub heap_alloc_failures: Option<u64>,
    pub kernel_heap_total: Option<u64>,
    pub kernel_heap_free: Option<u64>,
    pub kernel_active_allocs: Option<u64>,
    pub active_tasks: Option<u32>,
    pub max_tasks: Option<u32>,
    pub task_stack_bytes: Option<u64>,
    pub context_switches: Option<u64>,
    pub active_timers: Option<u32>,
    pub max_timers: Option<u32>,
    pub watchdog_feeds: Option<u64>,
    pub idle_waits: Option<u64>,
    pub online_devices: Option<u32>,
    pub mounted_devices: Option<u32>,
    pub flash_size: Option<u64>,
    pub sketch_size: Option<u64>,
    pub free_sketch_space: Option<u64>,
    pub ota_offset: Option<u64>,
    pub ota_status: Option<String>,
    pub config_seq: Option<u64>,
    pub config_sector: Option<String>,
    pub ip: Option<String>,
    pub wifi_ssid: Option<String>,
    pub wifi_channel: Option<u32>,
    pub wifi_scan_count: Option<i32>,
    pub page_visits: Option<u64>,
    pub uptime_ms: Option<u64>,
    pub rssi: Option<i32>,
    pub led_state: Option<String>,
    pub reset_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AckMessage {
    pub device_id: Option<String>,
    pub command_id: Option<String>,
    #[serde(rename = "type")]
    pub cmd_type: Option<String>,
    pub success: Option<bool>,
    pub led_state: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OtaProgressMessage {
    pub device_id: Option<String>,
    pub command_id: Option<String>,
    pub status: Option<String>,
    pub progress: Option<i32>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceEventMessage {
    pub device_id: Option<String>,
    pub firmware_version: Option<String>,
    pub level: Option<String>,
    pub category: Option<String>,
    pub message: Option<String>,
    pub uptime_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WifiApItem {
    pub ssid: Option<String>,
    pub bssid: Option<String>,
    pub rssi: Option<i32>,
    pub channel: Option<u32>,
    pub encryption: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WifiScanMessage {
    pub device_id: Option<String>,
    pub connected_ssid: Option<String>,
    pub connected_rssi: Option<i32>,
    pub connected_channel: Option<u32>,
    pub total_found: Option<usize>,
    pub aps: Option<Vec<WifiApItem>>,
}

// ============================================================================
// REST API Request & Response Payloads
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginRequest {
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordRequest {
    pub old_password: Option<String>,
    pub new_password: Option<String>,
    pub confirm_password: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedControlRequest {
    pub action: Option<String>,
    pub interval_ms: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WifiConfigRequest {
    pub enabled: Option<bool>,
    pub interval_sec: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OtaUpgradeRequest {
    pub firmware_id: String,
    pub download_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceVisitsResponse {
    pub device_id: String,
    pub current_boot_id: Option<String>,
    pub session_visits: u64,
    pub total_visits: u64,
    pub last_path: Option<String>,
    pub last_seen: Option<DateTime<Utc>>,
    pub boot_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsResponse {
    pub total_visits: u64,
    pub device_count: usize,
    pub devices: Vec<DeviceVisitsResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    pub device_id: String,
    pub online: bool,
    pub boot_id: Option<String>,
    pub target_model: String,
    pub firmware_version: String,
    pub firmware_tag: String,
    pub build_time: String,
    pub runtime_mode: Option<String>,
    #[serde(rename = "cpuFreqMHz")]
    pub cpu_freq_mhz: Option<u32>,
    pub free_heap: Option<u64>,
    pub led_state: String,
    pub free_sketch_space: u64,
    pub rssi: Option<i32>,
    pub last_online_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandRecord {
    pub command_id: String,
    pub device_id: String,
    #[serde(rename = "type")]
    pub cmd_type: String,
    pub action: String,
    pub status: String,
    pub message: Option<String>,
    pub actual_led_state: Option<String>,
    pub issued_at: DateTime<Utc>,
    pub acked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricPoint {
    pub timestamp: DateTime<Utc>,
    pub free_heap: u64,
    pub min_free_heap: u64,
    pub max_free_block_size: u64,
    pub heap_total: u64,
    pub heap_fragmentation: u32,
    pub rssi: Option<i32>,
    pub context_switches: u64,
    pub watchdog_feeds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthSummary {
    pub status: String,
    pub heap_used_pct: u32,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsSnapshot {
    pub current: DiagnosticsMessage,
    pub history: Vec<MetricPoint>,
    pub health: HealthSummary,
    pub reported_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventRecord {
    pub device_id: String,
    pub firmware_version: String,
    pub level: String,
    pub category: String,
    pub message: String,
    pub uptime_ms: u64,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareSummary {
    pub id: String,
    pub version: String,
    pub target_model: String,
    pub container_format: String,
    pub filename: String,
    pub size: usize,
    pub sha256: String,
    pub notes: String,
    pub uploaded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OtaJobView {
    pub job_id: String,
    pub command_id: String,
    pub device_id: String,
    pub firmware_id: String,
    pub source_version: Option<String>,
    pub target_version: String,
    pub container_format: String,
    pub size: usize,
    pub sha256: String,
    pub status: String,
    pub progress: i32,
    pub message: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RssiPoint {
    pub timestamp: DateTime<Utc>,
    pub rssi: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WifiProbeSnapshot {
    pub device_id: String,
    pub connected_ssid: Option<String>,
    pub connected_rssi: Option<i32>,
    pub connected_channel: Option<u32>,
    pub total_found: usize,
    pub aps: Vec<WifiApItem>,
    pub channel_distribution: BTreeMap<u32, usize>,
    pub rssi_history: Vec<RssiPoint>,
    pub scanned_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeEvent {
    pub kind: &'static str,
    pub device_id: Option<String>,
    pub timestamp: DateTime<Utc>,
}
