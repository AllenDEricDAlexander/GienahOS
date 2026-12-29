use crate::auth::AuthService;
use crate::models::{
    AckMessage, CommandRecord, DeviceEventMessage, DeviceStatus, DeviceStatusMessage,
    DeviceVisitsResponse, DiagnosticsMessage, DiagnosticsSnapshot, EventRecord, FirmwareSummary,
    HealthSummary, MetricPoint, OtaJobView, OtaProgressMessage, RealtimeEvent, RssiPoint,
    StatsResponse, VisitMessage, WifiProbeSnapshot, WifiScanMessage,
};
use crate::panel::{Changes, PanelService};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use md5::Md5;
use parking_lot::{Mutex, RwLock};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{info, warn};
use uuid::Uuid;

// ============================================================================
// Unified API Error Type
// ============================================================================

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    TooManyRequests(String),
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            Self::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m),
            Self::Forbidden(m) => (StatusCode::FORBIDDEN, m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::Conflict(m) => (StatusCode::CONFLICT, m),
            Self::TooManyRequests(m) => (StatusCode::TOO_MANY_REQUESTS, m),
            Self::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        };
        (status, Json(json!({ "error": msg }))).into_response()
    }
}

pub trait CommandPublisher: Send + Sync {
    fn publish_command(&self, topic: &str, payload: Bytes) -> Result<(), ApiError>;

    fn publish_panel_command(
        &self,
        _device: &str,
        _connection: u64,
        _command_id: &str,
        _payload: Bytes,
    ) -> Result<(), ApiError> {
        Err(ApiError::Internal("面板 MQTT 发布器未就绪".into()))
    }

    fn publish_vision_command(
        &self,
        _device: &str,
        _connection: u64,
        _payload: Bytes,
    ) -> Result<(), ApiError> {
        Err(ApiError::Internal("视觉 MQTT 发布器未就绪".into()))
    }
}

// ============================================================================
// 1. Device Visit Counter Service (Boot-Session Monotonic Deduplication)
// ============================================================================

#[derive(Default)]
struct DeviceVisitEntry {
    boot_sessions: HashMap<String, u64>,
    current_boot_id: Option<String>,
    session_visits: u64,
    total_visits: u64,
    last_path: Option<String>,
    last_seen: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub struct VisitService {
    devices: Mutex<HashMap<String, DeviceVisitEntry>>,
    global_total: AtomicU64,
}

impl VisitService {
    pub fn record_visit(&self, msg: VisitMessage) -> bool {
        let (Some(raw_id), Some(raw_boot), Some(raw_count)) =
            (msg.device_id, msg.boot_id, msg.count)
        else {
            return false;
        };
        let device_id = raw_id.trim();
        let boot_id = raw_boot.trim();
        if device_id.is_empty() || boot_id.is_empty() || raw_count < 0 {
            return false;
        }
        let new_count = raw_count as u64;
        let now = Utc::now();

        let mut map = self.devices.lock();
        let entry = map.entry(device_id.to_string()).or_default();
        let prev = entry.boot_sessions.get(boot_id).copied().unwrap_or(0);
        entry.last_seen = Some(now);

        if new_count > prev {
            let delta = new_count - prev;
            entry.boot_sessions.insert(boot_id.to_string(), new_count);
            entry.total_visits += delta;
            entry.current_boot_id = Some(boot_id.to_string());
            entry.session_visits = new_count;
            if let Some(p) = msg.path.filter(|s| !s.trim().is_empty()) {
                entry.last_path = Some(p);
            }
            self.global_total.fetch_add(delta, Ordering::Relaxed);
            info!(
                "[Visits] device={} boot={} +{} (session={}, total={})",
                device_id, boot_id, delta, new_count, entry.total_visits
            );
            true
        } else {
            entry.boot_sessions.entry(boot_id.to_string()).or_insert(0);
            if entry.current_boot_id.is_none() {
                entry.current_boot_id = Some(boot_id.to_string());
            }
            false
        }
    }

    pub fn get_all_devices(&self) -> Vec<DeviceVisitsResponse> {
        let map = self.devices.lock();
        let mut out: Vec<_> = map
            .iter()
            .map(|(id, e)| DeviceVisitsResponse {
                device_id: id.clone(),
                current_boot_id: e.current_boot_id.clone(),
                session_visits: e.session_visits,
                total_visits: e.total_visits,
                last_path: e.last_path.clone(),
                last_seen: e.last_seen,
                boot_count: e.boot_sessions.len(),
            })
            .collect();
        out.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        out
    }

    pub fn get_device_visits(&self, device_id: &str) -> Option<DeviceVisitsResponse> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        let map = self.devices.lock();
        map.get(trimmed).map(|e| DeviceVisitsResponse {
            device_id: trimmed.to_string(),
            current_boot_id: e.current_boot_id.clone(),
            session_visits: e.session_visits,
            total_visits: e.total_visits,
            last_path: e.last_path.clone(),
            last_seen: e.last_seen,
            boot_count: e.boot_sessions.len(),
        })
    }

    pub fn get_global_stats(&self) -> StatsResponse {
        let devices = self.get_all_devices();
        StatsResponse {
            total_visits: self.global_total.load(Ordering::Relaxed),
            device_count: devices.len(),
            devices,
        }
    }
}

// ============================================================================
// 2. Device Presence & Online Lifecycle Service
// ============================================================================

#[derive(Default)]
pub struct PresenceService {
    statuses: RwLock<HashMap<String, DeviceStatus>>,
    client_to_device: Mutex<HashMap<String, String>>,
}

impl PresenceService {
    pub fn update_from_status(&self, msg: &DeviceStatusMessage) {
        let Some(raw_id) = msg.device_id.as_deref() else {
            return;
        };
        let device_id = raw_id.trim();
        if device_id.is_empty() {
            return;
        }
        let now = Utc::now();
        let online = msg.online.unwrap_or(false);
        let cpu = msg.effective_cpu_mhz();

        let mut map = self.statuses.write();
        let prev = map.get(device_id).cloned();
        let next = DeviceStatus {
            device_id: device_id.to_string(),
            online,
            boot_id: msg
                .boot_id
                .clone()
                .or_else(|| prev.as_ref().and_then(|p| p.boot_id.clone())),
            target_model: msg
                .target_model
                .clone()
                .or_else(|| prev.as_ref().map(|p| p.target_model.clone()))
                .unwrap_or_else(|| "NodeMCU-ESP8266-12E".to_string()),
            firmware_version: msg
                .firmware_version
                .clone()
                .or_else(|| prev.as_ref().map(|p| p.firmware_version.clone()))
                .unwrap_or_else(|| "unknown".to_string()),
            firmware_tag: msg
                .firmware_tag
                .clone()
                .or_else(|| prev.as_ref().map(|p| p.firmware_tag.clone()))
                .unwrap_or_default(),
            build_time: msg
                .build_time
                .clone()
                .or_else(|| prev.as_ref().map(|p| p.build_time.clone()))
                .unwrap_or_default(),
            runtime_mode: msg
                .runtime_mode
                .clone()
                .or_else(|| prev.as_ref().and_then(|p| p.runtime_mode.clone())),
            cpu_freq_mhz: cpu.or_else(|| prev.as_ref().and_then(|p| p.cpu_freq_mhz)),
            free_heap: msg
                .free_heap
                .or_else(|| prev.as_ref().and_then(|p| p.free_heap)),
            led_state: msg
                .led_state
                .clone()
                .or_else(|| prev.as_ref().map(|p| p.led_state.clone()))
                .unwrap_or_else(|| "OFF".to_string()),
            free_sketch_space: msg
                .free_sketch_space
                .or_else(|| prev.as_ref().map(|p| p.free_sketch_space))
                .unwrap_or(0),
            rssi: if msg.runtime_mode.as_deref() == Some("rtos/qemu") {
                None
            } else {
                msg.rssi.or_else(|| prev.as_ref().and_then(|p| p.rssi))
            },
            last_online_at: if online {
                Some(now)
            } else {
                prev.as_ref().and_then(|p| p.last_online_at)
            },
            updated_at: now,
        };
        info!(
            "[Presence] Device {} -> online={} mode={:?} fw={} ({})",
            device_id, next.online, next.runtime_mode, next.firmware_version, next.firmware_tag
        );
        map.insert(device_id.to_string(), next);
    }

    pub fn update_from_diagnostics(&self, diag: &DiagnosticsMessage) {
        let Some(raw_id) = diag.device_id.as_deref() else {
            return;
        };
        let device_id = raw_id.trim();
        if device_id.is_empty() {
            return;
        }
        let mut map = self.statuses.write();
        if let Some(existing) = map.get_mut(device_id) {
            if let Some(ref b) = diag.boot_id {
                existing.boot_id = Some(b.clone());
            }
            if let Some(ref m) = diag.target_model {
                existing.target_model = m.clone();
            }
            if let Some(ref fw) = diag.firmware_version {
                existing.firmware_version = fw.clone();
            }
            if let Some(ref tag) = diag.firmware_tag {
                existing.firmware_tag = tag.clone();
            }
            if let Some(ref bt) = diag.build_time {
                existing.build_time = bt.clone();
            }
            if let Some(ref rm) = diag.runtime_mode {
                existing.runtime_mode = Some(rm.clone());
            }
            if let Some(cpu) = diag.cpu_freq_mhz {
                existing.cpu_freq_mhz = Some(cpu);
            }
            if let Some(fh) = diag.free_heap {
                existing.free_heap = Some(fh);
            }
            if let Some(ref led) = diag.led_state {
                existing.led_state = led.clone();
            }
            if let Some(fs) = diag.free_sketch_space {
                existing.free_sketch_space = fs;
            }
            if diag.rssi.is_some() || existing.runtime_mode.as_deref() == Some("rtos/qemu") {
                existing.rssi = diag.rssi;
            }
            existing.updated_at = Utc::now();
        }
    }

    pub fn update_led_state(&self, device_id: &str, led_state: &str) {
        if let Some(st) = self.statuses.write().get_mut(device_id.trim()) {
            st.led_state = led_state.to_string();
            st.updated_at = Utc::now();
        }
    }

    pub fn mark_client_connected(&self, client_id: &str) -> Option<String> {
        if let Some(idx) = client_id.rfind('-') {
            if idx > 0 {
                let candidate = &client_id[..idx];
                if candidate.starts_with("esp8266-")
                    || candidate.starts_with("gienah-")
                    || candidate.starts_with("stm32-")
                {
                    let mut clients = self.client_to_device.lock();
                    clients.retain(|_, device| device != candidate);
                    clients.insert(client_id.to_string(), candidate.to_string());
                    return Some(candidate.to_string());
                }
            }
        }
        None
    }

    pub fn mark_client_offline(&self, client_id: &str) -> Option<String> {
        let device_id = self.client_to_device.lock().remove(client_id)?;
        if let Some(st) = self.statuses.write().get_mut(&device_id) {
            st.online = false;
            st.updated_at = Utc::now();
            info!(
                "[Presence] Device {} marked offline (client {} disconnected)",
                device_id, client_id
            );
        }
        Some(device_id)
    }

    pub fn is_online(&self, device_id: &str) -> bool {
        self.statuses
            .read()
            .get(device_id.trim())
            .is_some_and(|s| s.online)
    }

    pub fn get_status(&self, device_id: &str) -> Option<DeviceStatus> {
        self.statuses.read().get(device_id.trim()).cloned()
    }

    pub fn get_all_statuses(&self) -> Vec<DeviceStatus> {
        let mut list: Vec<_> = self.statuses.read().values().cloned().collect();
        list.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        list
    }
}

// ============================================================================
// 3. Diagnostics & System Event History Service
// ============================================================================

const MAX_DIAG_HISTORY: usize = 30;
const MAX_DEVICE_EVENTS: usize = 40;

#[derive(Default)]
pub struct DiagnosticsService {
    latest: RwLock<HashMap<String, DiagnosticsSnapshot>>,
    history: Mutex<HashMap<String, VecDeque<MetricPoint>>>,
    events: Mutex<HashMap<String, VecDeque<EventRecord>>>,
}

impl DiagnosticsService {
    pub fn record_diagnostics(&self, msg: DiagnosticsMessage) {
        let Some(raw_id) = msg.device_id.as_deref() else {
            return;
        };
        let device_id = raw_id.trim().to_string();
        if device_id.is_empty() {
            return;
        }
        let now = Utc::now();
        let free_heap = msg.free_heap.unwrap_or(0);
        let min_free = msg.min_free_heap.unwrap_or(free_heap);
        let max_block = msg.max_free_block_size.unwrap_or(free_heap);
        let heap_total = msg.heap_total.unwrap_or(0);
        let frag = msg.heap_fragmentation.unwrap_or(0);
        let ctx_sw = msg.context_switches.unwrap_or(0);
        let wdt = msg.watchdog_feeds.unwrap_or(0);

        let history_vec = {
            let mut h_map = self.history.lock();
            let q = h_map.entry(device_id.clone()).or_default();
            q.push_back(MetricPoint {
                timestamp: now,
                free_heap,
                min_free_heap: min_free,
                max_free_block_size: max_block,
                heap_total,
                heap_fragmentation: frag,
                rssi: msg.rssi,
                context_switches: ctx_sw,
                watchdog_feeds: wdt,
            });
            while q.len() > MAX_DIAG_HISTORY {
                q.pop_front();
            }
            q.iter().cloned().collect::<Vec<_>>()
        };

        let health = evaluate_health(&msg);
        self.latest.write().insert(
            device_id,
            DiagnosticsSnapshot {
                current: msg,
                history: history_vec,
                health,
                reported_at: now,
            },
        );
    }

    pub fn record_event(&self, msg: DeviceEventMessage) {
        let Some(raw_id) = msg.device_id.as_deref() else {
            return;
        };
        let device_id = raw_id.trim();
        if device_id.is_empty() {
            return;
        }
        let record = EventRecord {
            device_id: device_id.to_string(),
            firmware_version: msg.firmware_version.unwrap_or_default(),
            level: msg.level.unwrap_or_else(|| "INFO".to_string()),
            category: msg.category.unwrap_or_else(|| "SYSTEM".to_string()),
            message: msg.message.unwrap_or_default(),
            uptime_ms: msg.uptime_ms.unwrap_or(0),
            recorded_at: Utc::now(),
        };
        let mut map = self.events.lock();
        let q = map.entry(device_id.to_string()).or_default();
        q.push_front(record);
        while q.len() > MAX_DEVICE_EVENTS {
            q.pop_back();
        }
    }

    pub fn get_diagnostics(&self, device_id: &str) -> Option<DiagnosticsSnapshot> {
        self.latest.read().get(device_id.trim()).cloned()
    }

    pub fn get_events(&self, device_id: &str) -> Vec<EventRecord> {
        self.events
            .lock()
            .get(device_id.trim())
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }
}

fn evaluate_health(m: &DiagnosticsMessage) -> HealthSummary {
    let free = m.free_heap.unwrap_or(0);
    let total = m.heap_total.unwrap_or(0);
    let frag = m.heap_fragmentation.unwrap_or(0);
    let failures = m.heap_alloc_failures.unwrap_or(0);

    let heap_low = if total > 0 {
        free * 8 < total
    } else {
        free < 2048
    };
    let frag_high = frag > 60;
    let used_pct = if total > 0 {
        (((total.saturating_sub(free)) as f64 * 100.0) / (total as f64))
            .round()
            .clamp(0.0, 100.0) as u32
    } else {
        0
    };

    if failures > 0 || heap_low {
        HealthSummary {
            status: "WARN".to_string(),
            heap_used_pct: used_pct,
            note: if failures > 0 {
                format!("检测到堆分配失败计数 ({} 次)", failures)
            } else {
                "主堆空闲内存低于 12.5% 安全水位".to_string()
            },
        }
    } else if frag_high {
        HealthSummary {
            status: "WARN".to_string(),
            heap_used_pct: used_pct,
            note: format!("内存碎片率偏高 ({}%)", frag),
        }
    } else {
        HealthSummary {
            status: "HEALTHY".to_string(),
            heap_used_pct: used_pct,
            note: match m.runtime_mode.as_deref() {
                Some(mode) => format!("GienahOS {} 运行正常", mode.to_uppercase()),
                None => "设备运行指标正常".to_string(),
            },
        }
    }
}

// ============================================================================
// 4. Downlink Device Control & ACK Tracking Service
// ============================================================================

const VALID_LED_ACTIONS: &[&str] = &[
    "ON",
    "OFF",
    "BLINK",
    "SLOW_BLINK",
    "FAST_BLINK",
    "BREATHE",
    "SOS",
];
const VALID_SYS_COMMANDS: &[&str] = &["SELF_TEST", "REBOOT", "DIAG_SYNC"];
const MAX_CMD_HISTORY: usize = 20;

#[derive(Default)]
pub struct ControlService {
    by_id: Mutex<HashMap<String, CommandRecord>>,
    history: Mutex<HashMap<String, VecDeque<CommandRecord>>>,
}

impl ControlService {
    pub fn send_led_command(
        &self,
        presence: &PresenceService,
        publisher: &dyn CommandPublisher,
        device_id: &str,
        action: Option<&str>,
        interval_ms: Option<u32>,
    ) -> Result<CommandRecord, ApiError> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Err(ApiError::BadRequest("设备 ID 不能为空".to_string()));
        }
        let norm = action.unwrap_or("").trim().to_uppercase();
        if !VALID_LED_ACTIONS.contains(&norm.as_str()) {
            return Err(ApiError::BadRequest(
                "不支持的 LED 操作，支持 ON / OFF / SLOW_BLINK / FAST_BLINK / BREATHE / SOS"
                    .to_string(),
            ));
        }
        if !presence.is_online(dev) {
            return Err(ApiError::Conflict(
                "设备当前离线，拒绝下发指令以避免重连后误执行".to_string(),
            ));
        }

        let interval = interval_ms
            .filter(|&v| (100..=10_000).contains(&v))
            .unwrap_or(500);
        let command_id = short_id("cmd");
        let topic = format!("iot/devices/{}/commands", dev);
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": "LED",
            "action": norm,
            "intervalMs": interval,
            "issuedAt": Utc::now().timestamp_millis(),
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        publisher.publish_command(&topic, Bytes::from(payload))?;

        let record = CommandRecord {
            command_id: command_id.clone(),
            device_id: dev.to_string(),
            cmd_type: "LED".to_string(),
            action: norm.clone(),
            status: "PENDING".to_string(),
            message: Some("已下发至 MQTT".to_string()),
            actual_led_state: None,
            issued_at: Utc::now(),
            acked_at: None,
        };
        self.record_command(dev, &record);
        info!(
            "[Control] Dispatched LED {} -> {} ({})",
            norm, dev, command_id
        );
        Ok(record)
    }

    pub fn send_system_command(
        &self,
        presence: &PresenceService,
        publisher: &dyn CommandPublisher,
        device_id: &str,
        cmd_type: &str,
    ) -> Result<CommandRecord, ApiError> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Err(ApiError::BadRequest("设备 ID 不能为空".to_string()));
        }
        let norm = cmd_type.trim().to_uppercase();
        if !VALID_SYS_COMMANDS.contains(&norm.as_str()) {
            return Err(ApiError::BadRequest("不支持的系统指令".to_string()));
        }
        if !presence.is_online(dev) {
            return Err(ApiError::Conflict(
                "设备当前离线，拒绝下发系统指令".to_string(),
            ));
        }

        let command_id = short_id("cmd");
        let topic = format!("iot/devices/{}/commands", dev);
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": norm,
            "issuedAt": Utc::now().timestamp_millis(),
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        publisher.publish_command(&topic, Bytes::from(payload))?;

        let record = CommandRecord {
            command_id: command_id.clone(),
            device_id: dev.to_string(),
            cmd_type: norm.clone(),
            action: norm.clone(),
            status: "PENDING".to_string(),
            message: Some("已下发系统指令".to_string()),
            actual_led_state: None,
            issued_at: Utc::now(),
            acked_at: None,
        };
        self.record_command(dev, &record);
        info!("[Control] Dispatched {} -> {} ({})", norm, dev, command_id);
        Ok(record)
    }

    pub fn handle_ack(&self, presence: &PresenceService, ack: AckMessage) {
        let (Some(raw_dev), Some(raw_cid)) = (ack.device_id.as_deref(), ack.command_id.as_deref())
        else {
            return;
        };
        let dev = raw_dev.trim();
        let cid = raw_cid.trim();
        if dev.is_empty() || cid.is_empty() {
            return;
        }
        if let Some(ref led) = ack.led_state {
            if !led.trim().is_empty() {
                presence.update_led_state(dev, led.trim());
            }
        }

        let status = if ack.success.unwrap_or(false) {
            "SUCCESS"
        } else {
            "FAILED"
        };
        let mut by_id = self.by_id.lock();
        let existing = by_id.get(cid).cloned();
        let updated = CommandRecord {
            command_id: cid.to_string(),
            device_id: dev.to_string(),
            cmd_type: ack
                .cmd_type
                .clone()
                .or_else(|| existing.as_ref().map(|e| e.cmd_type.clone()))
                .unwrap_or_else(|| "UNKNOWN".to_string()),
            action: existing
                .as_ref()
                .map(|e| e.action.clone())
                .or(ack.cmd_type)
                .unwrap_or_else(|| "UNKNOWN".to_string()),
            status: status.to_string(),
            message: ack.message,
            actual_led_state: ack.led_state,
            issued_at: existing.map(|e| e.issued_at).unwrap_or_else(Utc::now),
            acked_at: Some(Utc::now()),
        };
        by_id.insert(cid.to_string(), updated.clone());
        drop(by_id);

        let mut hist = self.history.lock();
        let q = hist.entry(dev.to_string()).or_default();
        let mut replaced = false;
        for item in q.iter_mut() {
            if item.command_id == cid {
                *item = updated.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            q.push_front(updated);
            while q.len() > MAX_CMD_HISTORY {
                q.pop_back();
            }
        }
    }

    pub fn get_history(&self, device_id: &str) -> Vec<CommandRecord> {
        self.history
            .lock()
            .get(device_id.trim())
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn record_command(&self, dev: &str, record: &CommandRecord) {
        self.by_id
            .lock()
            .insert(record.command_id.clone(), record.clone());
        let mut hist = self.history.lock();
        let q = hist.entry(dev.to_string()).or_default();
        q.push_front(record.clone());
        while q.len() > MAX_CMD_HISTORY {
            q.pop_back();
        }
    }
}

// ============================================================================
// 5. GienahOS-Aware OTA Firmware Repository & Verification Service
// ============================================================================

const MAX_FIRMWARE_BYTES: usize = 1_048_576;
const GIENAH_FOOTER_BYTES: usize = 16;
const GIENAH_MIN_CONTAINER_BYTES: usize = 0x1000 + 16 + GIENAH_FOOTER_BYTES;
const GIENAH_FOOTER_VERSION: u32 = 1;
const ESP8266_MAGIC: u8 = 0xE9;

#[derive(Clone)]
pub struct FirmwareArtifact {
    pub summary: FirmwareSummary,
    pub md5: String,
    pub content: Bytes,
}

#[derive(Clone)]
struct OtaJob {
    view: OtaJobView,
    token: String,
}

#[derive(Default)]
pub struct OtaService {
    firmwares: RwLock<HashMap<String, FirmwareArtifact>>,
    jobs_by_id: Mutex<HashMap<String, OtaJob>>,
    job_id_by_cmd: Mutex<HashMap<String, String>>,
}

impl OtaService {
    pub fn upload_firmware(
        &self,
        filename: String,
        bytes: Bytes,
        version: Option<String>,
        target_model: Option<String>,
        notes: Option<String>,
    ) -> Result<FirmwareSummary, ApiError> {
        if !filename.to_ascii_lowercase().ends_with(".bin") {
            return Err(ApiError::BadRequest(
                "仅支持 .bin 固件升级镜像文件".to_string(),
            ));
        }
        if bytes.is_empty() || bytes.len() > MAX_FIRMWARE_BYTES {
            return Err(ApiError::BadRequest(
                "固件大小无效，必须在 1 字节～1MB 之间".to_string(),
            ));
        }
        if bytes[0] != ESP8266_MAGIC {
            return Err(ApiError::BadRequest(
                "固件格式校验失败（缺少 ESP8266 0xE9 引导魔数头）".to_string(),
            ));
        }

        let container_format = inspect_and_validate_container(&bytes)?;
        let ver = version
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "2.0.0-gienah".to_string());
        let model = target_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "NodeMCU-ESP8266-12E".to_string());
        let notes = notes.map(|s| s.trim().to_string()).unwrap_or_default();

        let sha256 = hex::encode(Sha256::digest(&bytes));
        let md5 = hex::encode(Md5::digest(&bytes));
        let id = short_id("fw");

        let summary = FirmwareSummary {
            id: id.clone(),
            version: ver.clone(),
            target_model: model.clone(),
            container_format: container_format.clone(),
            filename,
            size: bytes.len(),
            sha256: sha256.clone(),
            notes,
            uploaded_at: Utc::now(),
        };
        self.firmwares.write().insert(
            id.clone(),
            FirmwareArtifact {
                summary: summary.clone(),
                md5,
                content: bytes,
            },
        );
        info!(
            "[OTA] Uploaded firmware id={} version={} container={} size={} sha256={}",
            id, ver, container_format, summary.size, sha256
        );
        Ok(summary)
    }

    pub fn list_firmwares(&self) -> Vec<FirmwareSummary> {
        let mut list: Vec<_> = self
            .firmwares
            .read()
            .values()
            .map(|f| f.summary.clone())
            .collect();
        list.sort_by(|a, b| b.uploaded_at.cmp(&a.uploaded_at));
        list
    }

    pub fn delete_firmware(&self, firmware_id: &str) -> bool {
        self.firmwares.write().remove(firmware_id.trim()).is_some()
    }

    pub fn trigger_upgrade(
        &self,
        presence: &PresenceService,
        diagnostics: &DiagnosticsService,
        publisher: &dyn CommandPublisher,
        device_id: &str,
        firmware_id: &str,
        server_base_url: &str,
    ) -> Result<OtaJobView, ApiError> {
        let dev = device_id.trim();
        if dev.is_empty() {
            return Err(ApiError::BadRequest("设备 ID 不能为空".to_string()));
        }
        let firmware = self
            .firmwares
            .read()
            .get(firmware_id.trim())
            .cloned()
            .ok_or_else(|| ApiError::BadRequest("未找到指定的固件版本".to_string()))?;

        let status = presence
            .get_status(dev)
            .ok_or_else(|| ApiError::Conflict("设备未上线，无法下发 OTA 升级".to_string()))?;
        if !status.online {
            return Err(ApiError::Conflict(
                "设备当前离线，无法执行 OTA 升级".to_string(),
            ));
        }
        if !status
            .target_model
            .eq_ignore_ascii_case(&firmware.summary.target_model)
        {
            return Err(ApiError::BadRequest(format!(
                "目标设备型号不匹配：设备为 {}，固件为 {}",
                status.target_model, firmware.summary.target_model
            )));
        }
        if status.free_sketch_space > 0 && (firmware.summary.size as u64) > status.free_sketch_space
        {
            return Err(ApiError::BadRequest(format!(
                "设备可用 OTA 槽空间不足：需要 {} 字节，可用 {} 字节",
                firmware.summary.size, status.free_sketch_space
            )));
        }

        let runtime_mode = status.runtime_mode.or_else(|| {
            diagnostics
                .get_diagnostics(dev)
                .and_then(|d| d.current.runtime_mode)
        });
        if let Some(ref mode) = runtime_mode {
            if mode.eq_ignore_ascii_case("sdk") && firmware.summary.container_format == "GNBE" {
                return Err(ApiError::BadRequest(
                    "固件容器不兼容：目标设备运行在 GienahOS SDK 模式，请推送 GNSE 格式固件（当前为裸机 GNBE 包）"
                        .to_string(),
                ));
            }
            if mode.eq_ignore_ascii_case("rtos") && firmware.summary.container_format == "GNSE" {
                return Err(ApiError::BadRequest(
                    "固件容器不兼容：目标设备运行在 GienahOS 原生 RTOS 模式，请推送 GNBE 格式固件（当前为 SDK GNSE 包）"
                        .to_string(),
                ));
            }
        }

        let job_id = short_id("ota");
        let command_id = short_id("cmd");
        let token = Uuid::new_v4().simple().to_string();
        let download_url = format!(
            "{}/api/ota/download/{}?token={}",
            server_base_url, job_id, token
        );

        let view = OtaJobView {
            job_id: job_id.clone(),
            command_id: command_id.clone(),
            device_id: dev.to_string(),
            firmware_id: firmware.summary.id.clone(),
            source_version: Some(status.firmware_version.clone()),
            target_version: firmware.summary.version.clone(),
            container_format: firmware.summary.container_format.clone(),
            size: firmware.summary.size,
            sha256: firmware.summary.sha256.clone(),
            status: "DISPATCHED".to_string(),
            progress: 0,
            message: Some(format!(
                "已通过升级前检查 ({}) 并通知设备拉取固件",
                firmware.summary.container_format
            )),
            updated_at: Utc::now(),
        };

        self.jobs_by_id.lock().insert(
            job_id.clone(),
            OtaJob {
                view: view.clone(),
                token,
            },
        );
        self.job_id_by_cmd
            .lock()
            .insert(command_id.clone(), job_id.clone());

        let topic = format!("iot/devices/{}/commands", dev);
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": "OTA",
            "version": firmware.summary.version,
            "url": download_url,
            "size": firmware.summary.size,
            "sha256": firmware.summary.sha256,
            "issuedAt": Utc::now().timestamp_millis(),
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;

        publisher.publish_command(&topic, Bytes::from(payload))?;
        info!(
            "[OTA] Dispatched job={} device={} container={} {} -> {}",
            job_id,
            dev,
            firmware.summary.container_format,
            status.firmware_version,
            firmware.summary.version
        );
        Ok(view)
    }

    pub fn authorize_download(&self, job_id: &str, token: &str) -> Option<FirmwareArtifact> {
        let fw_id = {
            let jobs = self.jobs_by_id.lock();
            let job = jobs.get(job_id.trim())?;
            if job.token != token.trim() {
                return None;
            }
            job.view.firmware_id.clone()
        };
        self.firmwares.read().get(&fw_id).cloned()
    }

    pub fn handle_progress(&self, msg: OtaProgressMessage) {
        let Some(cid) = msg.command_id.as_deref() else {
            return;
        };
        let Some(job_id) = self.job_id_by_cmd.lock().get(cid.trim()).cloned() else {
            return;
        };
        let mut jobs = self.jobs_by_id.lock();
        let Some(job) = jobs.get_mut(&job_id) else {
            return;
        };
        let mut pct = msg.progress.unwrap_or(job.view.progress).clamp(0, 100);
        let raw_status = msg.status.unwrap_or_else(|| job.view.status.clone());
        let (mapped_status, mapped_msg) = if raw_status.eq_ignore_ascii_case("REBOOTING")
            || raw_status.eq_ignore_ascii_case("REBOOT_PENDING")
            || raw_status.eq_ignore_ascii_case("SUCCESS")
        {
            pct = 95;
            (
                "VERIFYING".to_string(),
                Some("固件已写入暂存区，等待 eboot 搬运重启并上报新版本验收".to_string()),
            )
        } else {
            (raw_status, msg.message)
        };

        job.view.status = mapped_status;
        job.view.progress = pct;
        job.view.message = mapped_msg;
        job.view.updated_at = Utc::now();
    }

    pub fn confirm_device_online_version(&self, device_id: &str, reported_version: &str) {
        let dev = device_id.trim();
        let ver = reported_version.trim();
        if dev.is_empty() || ver.is_empty() {
            return;
        }
        let mut jobs = self.jobs_by_id.lock();
        let target_job_id = jobs
            .values()
            .filter(|j| {
                j.view.device_id == dev
                    && matches!(
                        j.view.status.as_str(),
                        "VERIFYING" | "DOWNLOADING" | "DISPATCHED"
                    )
            })
            .max_by_key(|j| j.view.updated_at)
            .map(|j| j.view.job_id.clone());

        if let Some(jid) = target_job_id {
            if let Some(job) = jobs.get_mut(&jid) {
                let matched = ver == job.view.target_version;
                if !matched && job.view.status != "VERIFYING" {
                    return;
                }
                job.view.status = if matched { "SUCCESS" } else { "FAILED" }.to_string();
                job.view.progress = if matched { 100 } else { 0 };
                job.view.message = Some(if matched {
                    format!("升级验收通过：设备已重启并运行 {}", ver)
                } else {
                    format!("升级未生效：设备重启后上报版本仍为 {}", ver)
                });
                job.view.updated_at = Utc::now();
                info!(
                    "[OTA] Verification device={} job={} status={} reported={}",
                    dev, jid, job.view.status, ver
                );
            }
        }
    }

    pub fn list_jobs(&self, device_id: Option<&str>) -> Vec<OtaJobView> {
        let filter = device_id.map(str::trim).filter(|s| !s.is_empty());
        let mut list: Vec<_> = self
            .jobs_by_id
            .lock()
            .values()
            .filter(|j| filter.is_none_or(|f| j.view.device_id == f))
            .map(|j| j.view.clone())
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }
}

pub fn inspect_and_validate_container(bytes: &[u8]) -> Result<String, ApiError> {
    if bytes.len() >= GIENAH_FOOTER_BYTES {
        let body_size = bytes.len() - GIENAH_FOOTER_BYTES;
        let magic = &bytes[body_size..body_size + 4];
        if magic == b"GNSE" || magic == b"GNBE" {
            let label = std::str::from_utf8(magic).unwrap_or("GNSE");
            if bytes.len() < GIENAH_MIN_CONTAINER_BYTES || (bytes.len() & 15) != 0 {
                return Err(ApiError::BadRequest(format!(
                    "GienahOS {} 升级包长度或 16 字节对齐无效",
                    label
                )));
            }
            let version = u32::from_le_bytes(
                bytes[body_size + 4..body_size + 8]
                    .try_into()
                    .unwrap_or_default(),
            );
            let recorded_body = u32::from_le_bytes(
                bytes[body_size + 8..body_size + 12]
                    .try_into()
                    .unwrap_or_default(),
            ) as usize;
            let expected_crc = u32::from_le_bytes(
                bytes[body_size + 12..body_size + 16]
                    .try_into()
                    .unwrap_or_default(),
            );
            let actual_crc = crc32fast::hash(&bytes[..body_size]);
            if version != GIENAH_FOOTER_VERSION
                || recorded_body != body_size
                || actual_crc != expected_crc
            {
                return Err(ApiError::BadRequest(format!(
                    "GienahOS {} 升级包尾部元数据或 CRC-32 校验失败",
                    label
                )));
            }
            return Ok(label.to_string());
        }
    }
    Ok("RAW-E9".to_string())
}

// ============================================================================
// 6. Wi-Fi Spectrum Probe Service
// ============================================================================

const MAX_RSSI_HISTORY: usize = 30;

#[derive(Default)]
pub struct WifiProbeService {
    snapshots: RwLock<HashMap<String, WifiProbeSnapshot>>,
    rssi_history: Mutex<HashMap<String, VecDeque<RssiPoint>>>,
}

impl WifiProbeService {
    pub fn handle_scan_report(&self, report: WifiScanMessage) {
        let Some(raw_id) = report.device_id.as_deref() else {
            return;
        };
        let device_id = raw_id.trim().to_string();
        if device_id.is_empty() {
            return;
        }
        let now = Utc::now();
        let aps = report.aps.unwrap_or_default();

        let mut channel_dist = BTreeMap::new();
        for ch in 1..=13 {
            channel_dist.insert(ch, 0usize);
        }
        for ap in &aps {
            if let Some(ch) = ap.channel {
                if (1..=14).contains(&ch) {
                    *channel_dist.entry(ch).or_insert(0) += 1;
                }
            }
        }

        let rssi_hist = {
            let mut map = self.rssi_history.lock();
            let q = map.entry(device_id.clone()).or_default();
            if let Some(rssi) = report.connected_rssi {
                q.push_back(RssiPoint {
                    timestamp: now,
                    rssi,
                });
                while q.len() > MAX_RSSI_HISTORY {
                    q.pop_front();
                }
            }
            q.iter().cloned().collect::<Vec<_>>()
        };

        let total_found = report.total_found.unwrap_or(aps.len());
        let snapshot = WifiProbeSnapshot {
            device_id: device_id.clone(),
            connected_ssid: report.connected_ssid,
            connected_rssi: report.connected_rssi,
            connected_channel: report.connected_channel,
            total_found,
            aps,
            channel_distribution: channel_dist,
            rssi_history: rssi_hist,
            scanned_at: now,
        };
        self.snapshots.write().insert(device_id, snapshot);
    }

    pub fn get_snapshot(&self, device_id: &str) -> Option<WifiProbeSnapshot> {
        self.snapshots.read().get(device_id.trim()).cloned()
    }

    pub fn trigger_scan(
        &self,
        presence: &PresenceService,
        publisher: &dyn CommandPublisher,
        device_id: &str,
    ) -> Result<String, ApiError> {
        let dev = device_id.trim();
        if !presence.is_online(dev) {
            return Err(ApiError::Conflict(
                "设备当前离线，无法触发 Wi-Fi 扫描".to_string(),
            ));
        }
        let command_id = short_id("cmd");
        let topic = format!("iot/devices/{}/commands", dev);
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": "WIFI_SCAN",
            "issuedAt": Utc::now().timestamp_millis(),
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        publisher.publish_command(&topic, Bytes::from(payload))?;
        Ok(command_id)
    }

    pub fn update_scan_config(
        &self,
        presence: &PresenceService,
        publisher: &dyn CommandPublisher,
        device_id: &str,
        enabled: bool,
        interval_sec: u32,
    ) -> Result<String, ApiError> {
        if !(15..=3600).contains(&interval_sec) {
            return Err(ApiError::BadRequest(
                "扫描周期需在 15～3600 秒之间".to_string(),
            ));
        }
        let dev = device_id.trim();
        if !presence.is_online(dev) {
            return Err(ApiError::Conflict(
                "设备当前离线，无法更新扫描配置".to_string(),
            ));
        }
        let command_id = short_id("cmd");
        let topic = format!("iot/devices/{}/commands", dev);
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": "WIFI_CONFIG",
            "enabled": enabled,
            "intervalSec": interval_sec,
            "issuedAt": Utc::now().timestamp_millis(),
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        publisher.publish_command(&topic, Bytes::from(payload))?;
        Ok(command_id)
    }
}

// ============================================================================
// Shared Application State
// ============================================================================

pub struct AppState {
    pub auth: AuthService,
    pub visits: VisitService,
    pub presence: PresenceService,
    pub diagnostics: DiagnosticsService,
    pub control: ControlService,
    pub ota: OtaService,
    pub wifi_probe: WifiProbeService,
    pub panel: PanelService,
    pub publisher: RwLock<Option<Arc<dyn CommandPublisher>>>,
    pub sse_tx: broadcast::Sender<RealtimeEvent>,
    http_port: AtomicU16,
}

impl AppState {
    pub fn new(auth: AuthService, panel: PanelService) -> Arc<Self> {
        let (sse_tx, _) = broadcast::channel(256);
        Arc::new(Self {
            auth,
            visits: VisitService::default(),
            presence: PresenceService::default(),
            diagnostics: DiagnosticsService::default(),
            control: ControlService::default(),
            ota: OtaService::default(),
            wifi_probe: WifiProbeService::default(),
            panel,
            publisher: RwLock::new(None),
            sse_tx,
            http_port: AtomicU16::new(8080),
        })
    }

    pub fn set_http_port(&self, port: u16) {
        self.http_port.store(port, Ordering::Relaxed);
    }

    pub fn http_port(&self) -> u16 {
        self.http_port.load(Ordering::Relaxed)
    }

    pub fn set_publisher(&self, publisher: Arc<dyn CommandPublisher>) {
        *self.publisher.write() = Some(publisher);
    }

    pub fn publisher(&self) -> Result<Arc<dyn CommandPublisher>, ApiError> {
        self.publisher
            .read()
            .clone()
            .ok_or_else(|| ApiError::Internal("MQTT 发布器未就绪".to_string()))
    }

    pub fn notify(&self, kind: &'static str, device_id: Option<String>) {
        let _ = self.sse_tx.send(RealtimeEvent {
            kind,
            device_id,
            timestamp: Utc::now(),
        });
    }

    pub fn notify_panel(&self, changes: Changes) {
        for (kind, device) in changes {
            self.notify(kind, Some(device));
        }
    }

    pub fn on_mqtt_client_connected(&self, client_id: &str, conn_id: u64) {
        self.notify_panel(self.panel.connected(client_id, conn_id));
        if self.panel.owns_connection(client_id, conn_id) {
            if let Some(dev) = self.presence.mark_client_connected(client_id) {
                self.notify("presence", Some(dev));
            }
        }
    }

    pub fn on_mqtt_client_disconnected(&self, client_id: &str, conn_id: u64) {
        let current = self.panel.owns_connection(client_id, conn_id);
        self.notify_panel(self.panel.disconnected(client_id, conn_id));
        if current {
            if let Some(dev) = self.presence.mark_client_offline(client_id) {
                self.notify("presence", Some(dev));
            }
        }
    }

    pub fn ingest_mqtt_message(&self, topic: &str, payload: &[u8]) {
        if !topic.starts_with("iot/devices/") || crate::panel::panel_topic(topic, payload).is_some()
        {
            return;
        }
        if topic.ends_with("/visits") {
            match serde_json::from_slice::<VisitMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.visits.record_visit(msg);
                    self.notify("visits", dev);
                }
                Err(e) => warn!("[MQTT] Invalid visit payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/status") {
            match serde_json::from_slice::<DeviceStatusMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.presence.update_from_status(&msg);
                    if msg.online == Some(true) {
                        if let (Some(d), Some(fw)) =
                            (msg.device_id.as_deref(), msg.firmware_version.as_deref())
                        {
                            self.ota.confirm_device_online_version(d, fw);
                        }
                    }
                    self.notify("status", dev);
                }
                Err(e) => warn!("[MQTT] Invalid status payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/ack") {
            match serde_json::from_slice::<AckMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.control.handle_ack(&self.presence, msg);
                    self.notify("ack", dev);
                }
                Err(e) => warn!("[MQTT] Invalid ack payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/ota/progress") {
            match serde_json::from_slice::<OtaProgressMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.ota.handle_progress(msg);
                    self.notify("ota", dev);
                }
                Err(e) => warn!("[MQTT] Invalid ota/progress payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/wifi-scan") {
            match serde_json::from_slice::<WifiScanMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.wifi_probe.handle_scan_report(msg);
                    self.notify("wifi-scan", dev);
                }
                Err(e) => warn!("[MQTT] Invalid wifi-scan payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/diagnostics") {
            match serde_json::from_slice::<DiagnosticsMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    if let (Some(d), Some(fw)) =
                        (msg.device_id.as_deref(), msg.firmware_version.as_deref())
                    {
                        self.ota.confirm_device_online_version(d, fw);
                    }
                    self.presence.update_from_diagnostics(&msg);
                    self.diagnostics.record_diagnostics(msg);
                    self.notify("diagnostics", dev);
                }
                Err(e) => warn!("[MQTT] Invalid diagnostics payload on {}: {}", topic, e),
            }
        } else if topic.ends_with("/events") {
            match serde_json::from_slice::<DeviceEventMessage>(payload) {
                Ok(msg) => {
                    let dev = msg.device_id.clone();
                    self.diagnostics.record_event(msg);
                    self.notify("events", dev);
                }
                Err(e) => warn!("[MQTT] Invalid events payload on {}: {}", topic, e),
            }
        }
    }
}

pub fn resolve_lan_base_url(
    override_host: Option<&str>,
    request_host: Option<&str>,
    backend_http_port: u16,
) -> String {
    if let Some(h) = override_host.map(str::trim).filter(|s| !s.is_empty()) {
        if h.contains(':') {
            return format!("http://{}", h);
        }
        return format!("http://{}:{}", h, backend_http_port);
    }
    if let Some(req_h) = request_host {
        let host_only = req_h.split(':').next().unwrap_or("").trim();
        if !host_only.is_empty()
            && !host_only.eq_ignore_ascii_case("localhost")
            && host_only != "127.0.0.1"
            && host_only != "0.0.0.0"
        {
            return format!("http://{}:{}", host_only, backend_http_port);
        }
    }
    let lan_ip = detect_lan_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
    format!("http://{}:{}", lan_ip, backend_http_port)
}

fn detect_lan_ipv4() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("223.5.5.5:53").ok()?;
    let addr = sock.local_addr().ok()?;
    let ip = addr.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

fn short_id(prefix: &str) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("{}-{}", prefix, &raw[..8])
}
