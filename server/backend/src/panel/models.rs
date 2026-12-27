//! Paired-device wire and HTTP DTOs. Samples retain the firmware's integer
//! units so history does not lose precision on conversion.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub gateway_boot: u32,
    pub panel_boot: u32,
    pub session: u32,
}

impl Identity {
    pub fn bound(self) -> bool {
        self.gateway_boot != 0 && self.panel_boot != 0 && self.session != 0
    }

    pub fn valid(self) -> bool {
        self.bound() || (self.gateway_boot != 0 && self.panel_boot == 0 && self.session == 0)
    }

    /// Formal paired HELLO exchanges allocate an increasing epoch per
    /// gateway boot. Panel backup-domain loss may reuse a panel boot ID.
    pub fn permits(self, next: Self) -> bool {
        if self.gateway_boot != next.gateway_boot || !self.bound() {
            return true;
        }
        next.bound()
            && (next.session > self.session
                || (next.session == self.session && next.panel_boot == self.panel_boot))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSample {
    pub brightness: u8,
    pub light_pct: Option<u8>,
    pub watchdog: bool,
    pub tasks: u8,
    pub tick_ms: u32,
    pub heap_used: u32,
    pub heap_total: u32,
    pub mcu_centi_c: Option<i32>,
    pub mpu_centi_c: Option<i32>,
    pub accel_mg: Option<[i32; 3]>,
    pub gyro_mdps: Option<[i32; 3]>,
    pub mode: u8,
    pub lights: u8,
    pub buzzer: bool,
    pub knob: bool,
}

impl PanelSample {
    pub fn valid(&self) -> bool {
        self.brightness <= 100
            && self.light_pct.map_or(true, |n| n <= 100)
            && self.mode <= 4
            && self.heap_used <= self.heap_total
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Telemetry {
    pub device_id: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub gateway_tick: u32,
    pub online: bool,
    pub sample_age_ms: Option<u32>,
    pub sample: Option<PanelSample>,
    /// Opt in per live packet. Stored snapshots cannot solicit receipts.
    #[serde(default, skip_serializing)]
    pub store_ack: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Replay {
    pub device_id: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub sample: PanelSample,
}

impl Telemetry {
    pub fn valid(&self) -> bool {
        if self.online {
            self.identity.bound()
                && self.sample_age_ms.is_some()
                && self.sample.as_ref().is_some_and(PanelSample::valid)
        } else {
            self.identity.valid() && self.sample_age_ms.is_none() && self.sample.is_none()
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelCounters {
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    pub rx_overflow: u32,
    pub duplicates: u32,
    pub applied: u32,
    pub stale: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkMetrics {
    pub device_id: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub gateway_tick: u32,
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    pub rx_overflow: u32,
    pub rx_high_water: u32,
    pub retries: u32,
    pub timeouts: u32,
    pub stale: u32,
    pub disconnects: u32,
    pub rtt_ms: Option<u32>,
    pub rtt_max_ms: Option<u32>,
    pub log_drops: u32,
    #[serde(default)]
    pub history_capacity: u32,
    #[serde(default)]
    pub history_pending: u32,
    #[serde(default)]
    pub history_dropped: u32,
    #[serde(default)]
    pub history_replayed: u32,
    pub panel: Option<PanelCounters>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEvent {
    pub device_id: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub gateway_tick: u32,
    pub event_id: Option<u32>,
    pub source: String,
    pub direction: String,
    pub kind: String,
    pub level: String,
    pub seq: Option<u16>,
    pub value: Option<u32>,
    pub command_id: Option<String>,
}

impl LinkEvent {
    pub fn valid(&self) -> bool {
        self.event_id.is_some_and(|n| n != 0)
            && matches!(self.source.as_str(), "gateway" | "panel")
            && matches!(self.direction.as_str(), "tx" | "rx" | "local")
            && matches!(self.level.as_str(), "INFO" | "WARN" | "ERROR")
            && !self.kind.is_empty()
            && self.kind.len() <= 32
            && self
                .kind
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            && self.command_id.as_deref().map_or(true, valid_identifier)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CommandStatus {
    Pending,
    Sent,
    Applied,
    Rejected,
    Busy,
    Offline,
    Unknown,
    Conflict,
    Expired,
}

impl CommandStatus {
    pub fn terminal(self) -> bool {
        !matches!(self, Self::Pending | Self::Sent)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Sent => "SENT",
            Self::Applied => "APPLIED",
            Self::Rejected => "REJECTED",
            Self::Busy => "BUSY",
            Self::Offline => "OFFLINE",
            Self::Unknown => "UNKNOWN",
            Self::Conflict => "CONFLICT",
            Self::Expired => "EXPIRED",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelAck {
    pub device_id: String,
    pub command_id: String,
    #[serde(rename = "type")]
    pub cmd_type: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub seq: u16,
    pub status: CommandStatus,
    pub success: bool,
    pub value: Option<u8>,
    pub message: String,
}

impl PanelAck {
    pub fn valid(&self) -> bool {
        self.cmd_type == "PANEL_BRIGHTNESS"
            && valid_identifier(&self.command_id)
            && self.identity.bound()
            && self.status != CommandStatus::Pending
            && self.success == (self.status == CommandStatus::Applied)
            && self.value.map_or(true, |n| n <= 100)
            && self.message.len() <= 160
            && !self.message.chars().any(char::is_control)
            && (!matches!(self.status, CommandStatus::Applied | CommandStatus::Sent)
                || self.seq != 0)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelCommand {
    pub id: i64,
    pub command_id: String,
    pub device_id: String,
    #[serde(rename = "type")]
    pub cmd_type: String,
    pub requested_value: u8,
    #[serde(flatten)]
    pub identity: Identity,
    pub seq: Option<u16>,
    pub status: CommandStatus,
    pub actual_value: Option<u8>,
    pub message: String,
    pub issued_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub acked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPoint {
    pub id: i64,
    pub received_at: DateTime<Utc>,
    pub sampled_at: DateTime<Utc>,
    pub backfilled: bool,
    pub transport_gap: bool,
    #[serde(flatten)]
    pub identity: Identity,
    pub gateway_tick: u32,
    pub online: bool,
    pub sample: Option<PanelSample>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricSummary {
    pub count: u32,
    pub min: i64,
    pub max: i64,
    pub avg: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MinutePoint {
    pub id: i64,
    pub bucket_start: DateTime<Utc>,
    pub first_received_at: DateTime<Utc>,
    pub last_received_at: DateTime<Utc>,
    #[serde(flatten)]
    pub identity: Identity,
    pub sample_count: u32,
    pub gap_count: u32,
    pub watchdog_failures: u32,
    pub brightness: Option<MetricSummary>,
    pub light_pct: Option<MetricSummary>,
    pub mcu_centi_c: Option<MetricSummary>,
    pub mpu_centi_c: Option<MetricSummary>,
    pub heap_used: Option<MetricSummary>,
    pub heap_total: Option<MetricSummary>,
    pub tasks: Option<MetricSummary>,
    pub accel_mg: Option<[MetricSummary; 3]>,
    pub gyro_mdps: Option<[MetricSummary; 3]>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEventRecord {
    pub id: i64,
    pub received_at: DateTime<Utc>,
    #[serde(flatten)]
    pub event: LinkEvent,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Alarm {
    pub code: &'static str,
    pub level: &'static str,
    pub message: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelView {
    pub device_id: String,
    pub supported: bool,
    /// MQTT still owns a session. This alone does not imply a responsive gateway.
    pub gateway_online: bool,
    pub gateway_report_age_ms: Option<u64>,
    pub uart_online: Option<bool>,
    pub online: bool,
    pub stale: bool,
    pub gateway_boot: Option<u32>,
    pub panel_boot: Option<u32>,
    pub session: Option<u32>,
    pub gateway_tick: Option<u32>,
    pub received_at: Option<DateTime<Utc>>,
    pub last_sample_at: Option<DateTime<Utc>>,
    pub sample_age_ms: Option<u64>,
    pub sample: Option<PanelSample>,
    pub last_command: Option<PanelCommand>,
    pub alarms: Vec<Alarm>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkView {
    pub device_id: String,
    pub supported: bool,
    pub gateway_online: bool,
    pub stale: bool,
    pub received_at: Option<DateTime<Utc>>,
    pub metrics: Option<LinkMetrics>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_before: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageQuery {
    pub limit: Option<u64>,
    pub before: Option<i64>,
}

impl PageQuery {
    pub fn limit(&self, default: u16) -> usize {
        self.limit
            .unwrap_or_else(|| u64::from(default))
            .clamp(1, 500) as usize
    }

    pub fn before(&self) -> i64 {
        self.before.unwrap_or(i64::MAX)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventQuery {
    pub limit: Option<u64>,
    pub before: Option<i64>,
    pub source: Option<String>,
    pub level: Option<String>,
    pub kind: Option<String>,
    pub command_id: Option<String>,
    pub direction: Option<String>,
}

impl EventQuery {
    pub fn page(&self) -> PageQuery {
        PageQuery {
            limit: self.limit,
            before: self.before,
        }
    }
}

pub fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 39
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
