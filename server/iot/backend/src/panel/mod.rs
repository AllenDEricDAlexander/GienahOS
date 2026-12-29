//! Pair management and the protected panel control path. MQTT connection IDs
//! are process-local ownership tokens, while boot/session IDs are wire values.
mod minute;
pub mod models;
mod store;
pub mod vision;

use self::models::*;
use self::store::{Store, Timed};
use self::vision::{
    empty_view as empty_vision_view, DeviceVisionState, VisionCommandReply, VisionInbound,
    VisionView,
};
use crate::services::{ApiError, CommandPublisher};
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use parking_lot::Mutex;
use rusqlite::Result as DbResult;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    path::Path,
    time::{Duration, Instant},
};
use tracing::warn;
use uuid::Uuid;

const FRESH_MS: u32 = 4_000;
const METRICS_FRESH_MS: u32 = 6_000;
const IDENTITY_CHANGED: &str = "面板会话已变化或无法确认，请刷新后重新确认";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(6);
const COMMAND_TTL_MS: u32 = 5_000;
const MAX_PACKET_BYTES: usize = 4096;

pub type Changes = Vec<(&'static str, String)>;

pub struct PanelService {
    core: Mutex<Core>,
}

struct Core {
    store: Store,
    connections: HashMap<String, Connection>,
    in_flight: HashMap<String, (String, Instant)>,
    vision: HashMap<String, DeviceVisionState>,
    last_prune: Instant,
}

struct Connection {
    id: u64,
    boot: u32,
    last_telemetry: Option<Instant>,
    sample_age_ms: u32,
    online: bool,
    last_metrics: Option<Instant>,
}

impl Connection {
    fn fresh(&self) -> bool {
        self.online
            && self.last_telemetry.is_some_and(|at| {
                at.elapsed().as_millis() + u128::from(self.sample_age_ms) <= u128::from(FRESH_MS)
            })
    }

    fn metrics_fresh(&self) -> bool {
        self.last_metrics
            .is_some_and(|at| at.elapsed() <= Duration::from_millis(METRICS_FRESH_MS.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTopic {
    Telemetry,
    History,
    Metrics,
    Events,
    Vision,
    VisionAck,
    Ack,
}

/// An exact device path; reject empty and wildcard IDs on the control boundary.
pub fn device_topic(topic: &str) -> Option<(&str, &str)> {
    let (device, suffix) = topic.strip_prefix("iot/devices/")?.split_once('/')?;
    valid_identifier(device).then_some((device, suffix))
}

/// New panel traffic is handled exclusively by the connection-aware service.
/// A malformed payload on a dedicated panel topic must never enter legacy logic.
pub fn panel_topic<'a>(topic: &'a str, payload: &[u8]) -> Option<(&'a str, PanelTopic)> {
    let (device, suffix) = device_topic(topic)?;
    let kind = match suffix {
        "panel/telemetry" => PanelTopic::Telemetry,
        "panel/history" => PanelTopic::History,
        "panel/vision" => PanelTopic::Vision,
        "link/metrics" => PanelTopic::Metrics,
        "link/events" => PanelTopic::Events,
        "ack" => {
            let v: Value = serde_json::from_slice(payload).ok()?;
            match v.get("type").and_then(Value::as_str) {
                Some("PANEL_BRIGHTNESS") => PanelTopic::Ack,
                Some("PANEL_VISION") => PanelTopic::VisionAck,
                _ => return None,
            }
        }
        _ => return None,
    };
    Some((device, kind))
}

/// Both wire boot ID and the MQTT client suffix originate in the same random u32.
pub fn gateway_client(client: &str) -> Option<(&str, u32)> {
    let (device, tail) = client.rsplit_once('-')?;
    if !valid_identifier(device) || tail.len() != 8 || !tail.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let boot = u32::from_str_radix(tail, 16).ok()?;
    (boot != 0).then_some((device, boot))
}

fn newer(previous: u32, next: u32) -> bool {
    let distance = next.wrapping_sub(previous);
    distance != 0 && distance < (1 << 31)
}

fn validate_device(device: &str) -> Result<(), ApiError> {
    if valid_identifier(device) {
        Ok(())
    } else {
        Err(ApiError::BadRequest("无效设备 ID".into()))
    }
}

fn db_error(error: rusqlite::Error) -> ApiError {
    warn!(%error, "Panel storage failure");
    ApiError::Internal("面板数据存储暂不可用".into())
}

fn change(changes: &mut Changes, kind: &'static str, device: &str) {
    if !changes.iter().any(|(k, d)| *k == kind && d == device) {
        changes.push((kind, device.to_string()));
    }
}

fn command_changes(changes: &mut Changes, device: &str) {
    change(changes, "panel-command", device);
    change(changes, "link-events", device);
}

fn server_event(device: &str, identity: Identity, tick: u32, kind: &str, level: &str) -> LinkEvent {
    LinkEvent {
        device_id: device.into(),
        identity,
        gateway_tick: tick,
        event_id: None,
        source: "server".into(),
        direction: "local".into(),
        kind: kind.into(),
        level: level.into(),
        seq: None,
        value: None,
        command_id: None,
    }
}

fn command_event(cmd: &PanelCommand, tick: u32) -> LinkEvent {
    let kind = match cmd.status {
        CommandStatus::Pending => "COMMAND_REQUEST",
        CommandStatus::Unknown => "COMMAND_UNKNOWN",
        _ => cmd.status.as_str(),
    };
    let level = if cmd.status.terminal() && cmd.status != CommandStatus::Applied {
        "WARN"
    } else {
        "INFO"
    };
    let mut event = server_event(&cmd.device_id, cmd.identity, tick, kind, level);
    event.seq = cmd.seq;
    event.value = cmd
        .actual_value
        .or(Some(cmd.requested_value))
        .map(u32::from);
    event.command_id = Some(cmd.command_id.clone());
    event
}

fn same_connection(c: &Connection, conn_id: u64, boot: u32) -> bool {
    c.id == conn_id && c.boot == boot
}

enum Inbound {
    Telemetry(Telemetry),
    History(Replay),
    Metrics(LinkMetrics),
    Event(LinkEvent),
    Vision(VisionInbound),
    VisionAck(PanelAck),
    Ack(PanelAck),
}

impl Inbound {
    fn parse(kind: PanelTopic, payload: &[u8]) -> Option<Self> {
        if payload.len() > MAX_PACKET_BYTES {
            return None;
        }
        match kind {
            PanelTopic::Telemetry => serde_json::from_slice(payload).ok().map(Self::Telemetry),
            PanelTopic::History => serde_json::from_slice(payload).ok().map(Self::History),
            PanelTopic::Metrics => serde_json::from_slice(payload).ok().map(Self::Metrics),
            PanelTopic::Events => serde_json::from_slice(payload).ok().map(Self::Event),
            PanelTopic::Vision => serde_json::from_slice(payload).ok().map(Self::Vision),
            PanelTopic::VisionAck => serde_json::from_slice(payload).ok().map(Self::VisionAck),
            PanelTopic::Ack => serde_json::from_slice(payload).ok().map(Self::Ack),
        }
    }

    fn identity(&self) -> (&str, Identity) {
        match self {
            Self::Telemetry(t) => (&t.device_id, t.identity),
            Self::History(t) => (&t.device_id, t.identity),
            Self::Metrics(t) => (&t.device_id, t.identity),
            Self::Event(t) => (&t.device_id, t.identity),
            Self::Vision(t) => (&t.device_id, t.identity),
            Self::VisionAck(t) => (&t.device_id, t.identity),
            Self::Ack(t) => (&t.device_id, t.identity),
        }
    }
}

impl PanelService {
    pub fn open(path: Option<&Path>) -> io::Result<Self> {
        if let Some(dir) = path
            .and_then(Path::parent)
            .filter(|d| !d.as_os_str().is_empty())
        {
            std::fs::create_dir_all(dir)?;
        }
        let store = Store::open(path).map_err(io::Error::other)?;
        let mut core = Core {
            store,
            connections: HashMap::new(),
            in_flight: HashMap::new(),
            vision: HashMap::new(),
            last_prune: Instant::now(),
        };
        // After restarting the server, the wire outcome of all in-flight
        // requests is uncertain. Never replay a persisted command.
        core.expire(i64::MAX, "服务器重启，命令结果未确认", &mut Changes::new())
            .map_err(io::Error::other)?;
        core.store
            .restart_gaps(Utc::now())
            .map_err(io::Error::other)?;
        core.store.prune(Utc::now()).map_err(io::Error::other)?;
        Ok(Self {
            core: Mutex::new(core),
        })
    }

    pub fn connected(&self, client_id: &str, conn_id: u64) -> Changes {
        let mut changes = Changes::new();
        if let Some((device, boot)) = gateway_client(client_id) {
            if let Err(error) = self
                .core
                .lock()
                .connect(device, boot, conn_id, &mut changes)
            {
                warn!(%error,device,"Failed to register panel connection");
            }
        }
        changes
    }

    /// Legacy clients without a board-style ID retain their existing broker
    /// flow. When a gateway uses that ID, its older transport is fenced.
    pub fn owns_connection(&self, client_id: &str, conn_id: u64) -> bool {
        let Some((device, boot)) = gateway_client(client_id) else {
            return true;
        };
        self.core
            .lock()
            .connections
            .get(device)
            .is_some_and(|c| same_connection(c, conn_id, boot))
    }

    pub fn disconnected(&self, client_id: &str, conn_id: u64) -> Changes {
        let mut changes = Changes::new();
        if let Some((device, boot)) = gateway_client(client_id) {
            if let Err(error) = self
                .core
                .lock()
                .disconnect(device, boot, conn_id, &mut changes)
            {
                warn!(%error,device,"Failed to finish panel connection");
            }
        }
        changes
    }

    pub fn ingest(&self, device: &str, kind: PanelTopic, conn_id: u64, payload: &[u8]) -> Changes {
        self.ingest_with_receipt(device, kind, conn_id, payload).0
    }

    /// The receipt acknowledges SQLite commit, not MQTT transmission. Send
    /// it only to the originating connection, never to retained subscribers.
    pub(crate) fn ingest_with_receipt(
        &self,
        device: &str,
        kind: PanelTopic,
        conn_id: u64,
        payload: &[u8],
    ) -> (Changes, Option<Bytes>) {
        let mut changes = Changes::new();
        let Some(msg) = Inbound::parse(kind, payload) else {
            warn!(device, ?kind, "Invalid panel message");
            return (changes, None);
        };
        let (claimed, identity) = msg.identity();
        if claimed != device {
            return (changes, None);
        }
        let mut core = self.core.lock();
        if !core
            .connections
            .get(device)
            .is_some_and(|c| same_connection(c, conn_id, identity.gateway_boot))
        {
            return (changes, None);
        }
        let stored = core.ingest(device, msg, &mut changes);
        let receipt = match stored {
            Ok(Some((tick, replay))) => Some(Bytes::from(format!(
                "{{\"panelStored\":[{},{},{},{},{}]}}",
                identity.gateway_boot, identity.panel_boot, identity.session, tick, replay
            ))),
            Ok(None) => None,
            Err(error) => {
                warn!(%error,device,?kind,"Failed to store panel message");
                None
            }
        };
        (changes, receipt)
    }

    pub fn maintain(&self) -> Changes {
        let mut changes = Changes::new();
        if let Err(error) = self.core.lock().maintain(&mut changes) {
            warn!(%error,"Panel maintenance failed");
        }
        changes
    }

    pub fn known_devices(&self) -> Result<Vec<(String, DateTime<Utc>, u32)>, ApiError> {
        self.core.lock().store.known_devices().map_err(db_error)
    }

    pub fn known_device(&self, device: &str) -> Result<Option<(DateTime<Utc>, u32)>, ApiError> {
        validate_device(device)?;
        self.core
            .lock()
            .store
            .latest(device)
            .map(|latest| latest.map(|t| (t.at, t.value.identity.gateway_boot)))
            .map_err(db_error)
    }

    pub fn snapshot(&self, device: &str) -> Result<PanelView, ApiError> {
        validate_device(device)?;
        self.core.lock().snapshot(device).map_err(db_error)
    }

    pub fn link(&self, device: &str) -> Result<LinkView, ApiError> {
        validate_device(device)?;
        self.core.lock().link(device).map_err(db_error)
    }

    pub fn vision(&self, device: &str) -> Result<VisionView, ApiError> {
        validate_device(device)?;
        let core = self.core.lock();
        let conn_fresh = core.connections.get(device).is_some_and(Connection::fresh);
        if let Some(state) = core.vision.get(device) {
            return Ok(state.view(device, conn_fresh));
        }
        let supported = core.store.latest(device).map_err(db_error)?.is_some()
            || core.connections.contains_key(device);
        Ok(empty_vision_view(device, supported))
    }

    pub fn submit_vision(
        &self,
        publisher: &dyn CommandPublisher,
        device: &str,
        action: &str,
        uid: u8,
        expected_identity: Option<Identity>,
    ) -> Result<VisionCommandReply, ApiError> {
        validate_device(device)?;
        let normalized = match action.trim().to_ascii_uppercase().as_str() {
            "IDLE" => "IDLE",
            "DETECT" => "DETECT",
            "RECOG" => "RECOG",
            "ENROLL" => "ENROLL",
            "CLEAR" => "CLEAR",
            "KEYFRAME" => "KEYFRAME",
            _ => return Err(ApiError::BadRequest("不支持的视觉调度动作".into())),
        };
        if matches!(normalized, "ENROLL" | "CLEAR") && !(1..=32).contains(&uid) {
            return Err(ApiError::BadRequest("用户编号必须为 1 到 32 的整数".into()));
        }
        let (conn_id, identity, tick) = {
            let core = self.core.lock();
            let latest = core
                .store
                .latest(device)
                .map_err(db_error)?
                .ok_or_else(|| {
                    if expected_identity.is_some() {
                        ApiError::Conflict(IDENTITY_CHANGED.into())
                    } else {
                        ApiError::NotFound("设备尚未提供面板遥测".into())
                    }
                })?;
            let live = core
                .connections
                .get(device)
                .filter(|c| c.fresh() && c.boot == latest.value.identity.gateway_boot);
            if expected_identity
                .is_some_and(|expected| live.is_none() || expected != latest.value.identity)
            {
                return Err(ApiError::Conflict(IDENTITY_CHANGED.into()));
            }
            let conn =
                live.ok_or_else(|| ApiError::Conflict("网关离线、面板失联或数据已过期".into()))?;
            (conn.id, latest.value.identity, latest.value.gateway_tick)
        };
        let command_id = format!("vis-{}", Uuid::new_v4().simple());
        let payload = serde_json::to_vec(&json!({
            "commandId": command_id,
            "type": "PANEL_VISION",
            "action": normalized,
            "uid": uid,
            "gatewayBoot": identity.gateway_boot,
            "panelBoot": identity.panel_boot,
            "session": identity.session,
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        publisher.publish_vision_command(device, conn_id, Bytes::from(payload))?;
        {
            let core = self.core.lock();
            let mut evt = server_event(device, identity, tick, "VISION_CMD", "INFO");
            evt.value = Some(u32::from(uid));
            evt.command_id = Some(command_id.clone());
            let _ = core.store.save_event(&evt, Utc::now());
        }
        Ok(VisionCommandReply {
            ok: true,
            command_id,
            action: normalized.into(),
            uid,
        })
    }

    pub fn history(&self, device: &str, query: &PageQuery) -> Result<Page<HistoryPoint>, ApiError> {
        validate_device(device)?;
        self.core
            .lock()
            .store
            .history(device, query)
            .map_err(db_error)
    }

    pub fn minute_history(
        &self,
        device: &str,
        query: &PageQuery,
    ) -> Result<Page<MinutePoint>, ApiError> {
        validate_device(device)?;
        self.core
            .lock()
            .store
            .minute_history(device, query)
            .map_err(db_error)
    }

    pub fn events(
        &self,
        device: &str,
        query: &EventQuery,
    ) -> Result<Page<LinkEventRecord>, ApiError> {
        validate_device(device)?;
        self.core
            .lock()
            .store
            .events(device, query)
            .map_err(db_error)
    }

    pub fn commands(
        &self,
        device: &str,
        query: &PageQuery,
    ) -> Result<Page<PanelCommand>, ApiError> {
        validate_device(device)?;
        self.core
            .lock()
            .store
            .commands(device, query)
            .map_err(db_error)
    }

    pub fn submit(
        &self,
        publisher: &dyn CommandPublisher,
        device: &str,
        value: u8,
        expected_identity: Option<Identity>,
    ) -> Result<PanelCommand, ApiError> {
        validate_device(device)?;
        if value > 100 {
            return Err(ApiError::BadRequest("亮度必须为 0 到 100 的整数".into()));
        }
        let (cmd, conn_id, tick) = self.core.lock().prepare(device, value, expected_identity)?;
        let payload = serde_json::to_vec(&json!({
            "commandId":cmd.command_id, "type":cmd.cmd_type, "value":value,
            "gatewayBoot":cmd.identity.gateway_boot, "panelBoot":cmd.identity.panel_boot,
            "session":cmd.identity.session, "gatewayTick":tick, "ttlMs":COMMAND_TTL_MS,
        }))
        .map_err(|e| ApiError::Internal(e.to_string()))?;
        // Persist before queueing. Do not hold the store lock across the broker.
        // The broker checks the command and connection once more when dispatching.
        let result =
            publisher.publish_panel_command(device, conn_id, &cmd.command_id, Bytes::from(payload));
        if let Err(err) = result {
            let mut core = self.core.lock();
            if let Some(mut stored) = core
                .store
                .command(device, &cmd.command_id)
                .map_err(db_error)?
            {
                if !stored.status.terminal() {
                    core.finish_unknown(&mut stored, "MQTT 未能可靠下发", tick)
                        .map_err(db_error)?;
                }
            }
            return Err(err);
        }
        Ok(cmd)
    }

    /// Recheck and enqueue a unicast command while holding the core lock.
    /// The broker supplies only its nonblocking queue operation. MQTT socket
    /// writes and response processing stay outside this critical section.
    pub(crate) fn dispatch_if_current(
        &self,
        device: &str,
        conn_id: u64,
        command_id: &str,
        enqueue: impl FnOnce() -> Result<(), ApiError>,
    ) -> Result<(), ApiError> {
        let core = self.core.lock();
        if !core
            .connections
            .get(device)
            .is_some_and(|c| c.id == conn_id && c.fresh())
        {
            return Err(ApiError::Conflict(IDENTITY_CHANGED.into()));
        }
        let latest = core
            .store
            .latest(device)
            .map_err(db_error)?
            .ok_or_else(|| ApiError::Conflict(IDENTITY_CHANGED.into()))?;
        let cmd = core
            .store
            .command(device, command_id)
            .map_err(db_error)?
            .ok_or_else(|| ApiError::Conflict(IDENTITY_CHANGED.into()))?;
        if cmd.status != CommandStatus::Pending
            || cmd.identity != latest.value.identity
            || core.command_expired(&cmd)
        {
            return Err(ApiError::Conflict(IDENTITY_CHANGED.into()));
        }
        enqueue()
    }
}

impl Core {
    fn connect(
        &mut self,
        device: &str,
        boot: u32,
        conn_id: u64,
        changes: &mut Changes,
    ) -> DbResult<()> {
        let latest = self.store.latest(device)?;
        // Previously used gateway boots may reconnect only if still current.
        if (latest
            .as_ref()
            .is_some_and(|t| t.value.identity.gateway_boot != boot)
            || self.connections.get(device).is_some_and(|c| c.boot != boot))
            && self.store.seen_gateway(device, boot)?
        {
            return Ok(());
        }
        if let Some(previous) = self.connections.get_mut(device) {
            if previous.id >= conn_id {
                return Ok(());
            }
            let was_online = previous.online;
            previous.online = false;
            if was_online {
                if let Some(last) = &latest {
                    self.store.gap(&last.value, Utc::now())?;
                }
            }
            self.invalidate(device, "网关已重连，原命令结果未确认", changes)?;
        }
        self.connections.insert(
            device.into(),
            Connection {
                id: conn_id,
                boot,
                last_telemetry: None,
                sample_age_ms: 0,
                online: false,
                last_metrics: None,
            },
        );
        if latest.is_some() {
            let event = server_event(
                device,
                Identity {
                    gateway_boot: boot,
                    panel_boot: 0,
                    session: 0,
                },
                0,
                "MQTT_UP",
                "INFO",
            );
            self.store.save_event(&event, Utc::now())?;
            change(changes, "link-events", device);
        }
        change(changes, "panel", device);
        change(changes, "link", device);
        Ok(())
    }

    fn disconnect(
        &mut self,
        device: &str,
        boot: u32,
        conn_id: u64,
        changes: &mut Changes,
    ) -> DbResult<()> {
        if !self
            .connections
            .get(device)
            .is_some_and(|c| same_connection(c, conn_id, boot))
        {
            return Ok(());
        }
        let c = self.connections.remove(device).expect("connection checked");
        if let Some(t) = self.store.latest(device)? {
            if c.online {
                self.store.gap(&t.value, Utc::now())?;
            }
            let event = server_event(
                device,
                t.value.identity,
                t.value.gateway_tick,
                "MQTT_DOWN",
                "WARN",
            );
            self.store.save_event(&event, Utc::now())?;
            change(changes, "link-events", device);
        }
        self.invalidate(device, "网关断开，命令结果未确认", changes)?;
        change(changes, "panel", device);
        change(changes, "link", device);
        Ok(())
    }

    // Only accepted, committed telemetry yields a receipt. Publication of a
    // UI change and storage success are deliberately independent outcomes.
    fn ingest(
        &mut self,
        device: &str,
        msg: Inbound,
        changes: &mut Changes,
    ) -> DbResult<Option<(u32, u8)>> {
        match msg {
            Inbound::Telemetry(t) if t.valid() => {
                let tick = t.sample.as_ref().map(|s| s.tick_ms);
                let requested = t.store_ack;
                if self.telemetry(device, t, changes)? && requested {
                    return Ok(tick.map(|tick| (tick, 0)));
                }
            }
            Inbound::History(h) => {
                let tick = h.sample.tick_ms;
                if self.replay(h, changes)? {
                    return Ok(Some((tick, 1)));
                }
            }
            Inbound::Metrics(m) => self.metrics(device, m, changes)?,
            Inbound::Event(e) if e.valid() => {
                if self.store.save_event(&e, Utc::now())? {
                    change(changes, "link-events", device);
                }
            }
            Inbound::Vision(v) if v.valid() => {
                let telemetry = self.store.latest(device)?;
                if self.permits_identity(
                    device,
                    v.identity,
                    telemetry.as_ref().map(|t| &t.value),
                )? {
                    let now = Utc::now();
                    let id = v.identity;
                    let entry = self
                        .vision
                        .entry(device.into())
                        .or_insert_with(|| DeviceVisionState::new(id, now));
                    if let Some((kind, uid)) = entry.apply(v, now) {
                        let tick = telemetry.map_or(0, |t| t.value.gateway_tick);
                        let mut evt = server_event(device, id, tick, kind, "INFO");
                        evt.value = Some(u32::from(uid));
                        let _ = self.store.save_event(&evt, now);
                        change(changes, "link-events", device);
                    }
                    change(changes, "vision", device);
                }
            }
            Inbound::VisionAck(a) => {
                let mut evt = server_event(
                    device,
                    a.identity,
                    0,
                    if a.status == CommandStatus::Applied {
                        "VISION_ACK"
                    } else {
                        "VISION_REJECTED"
                    },
                    if a.status == CommandStatus::Applied {
                        "INFO"
                    } else {
                        "WARN"
                    },
                );
                evt.seq = (a.seq != 0).then_some(a.seq);
                evt.value = a.value.map(u32::from);
                evt.command_id = Some(a.command_id);
                if self.store.save_event(&evt, Utc::now())? {
                    change(changes, "link-events", device);
                }
                change(changes, "vision", device);
            }
            Inbound::Ack(a) if a.valid() => self.ack(device, a, changes)?,
            _ => {}
        }
        Ok(None)
    }

    /// A stored live sample anchors the two wrapping clocks. A late packet
    /// can only fill history in the same boot/epoch, never renew liveness.
    fn replay(&mut self, message: Replay, changes: &mut Changes) -> DbResult<bool> {
        let device = &message.device_id;
        if !message.identity.bound()
            || !message.sample.valid()
            || !self.connections.get(device).is_some_and(Connection::fresh)
        {
            return Ok(false);
        }
        let Some(anchor) = self.store.latest(device)? else {
            return Ok(false);
        };
        let live = &anchor.value;
        if live.identity != message.identity || !live.online {
            return Ok(false);
        }
        let Some(current) = live.sample.as_ref() else {
            return Ok(false);
        };
        let delta = current.tick_ms.wrapping_sub(message.sample.tick_ms);
        // 120 seconds in the STM32 ring plus margin for slow or paused drains.
        if !(1..=600_000).contains(&delta) {
            return Ok(false);
        }
        let age = delta + live.sample_age_ms.unwrap_or(0);
        let sampled = anchor.at - TimeDelta::milliseconds(i64::from(age));
        let point = Telemetry {
            device_id: device.clone(),
            identity: message.identity,
            gateway_tick: live.gateway_tick.wrapping_sub(age),
            online: true,
            sample_age_ms: Some(0),
            sample: Some(message.sample),
            store_ack: false,
        };
        if self.store.save_replay(&point, sampled, Utc::now())? {
            change(changes, "panel-history", device);
        }
        // A repeated packet after a lost receipt is already durable.
        Ok(true)
    }

    fn telemetry(&mut self, device: &str, t: Telemetry, changes: &mut Changes) -> DbResult<bool> {
        let latest = self.store.latest(device)?;
        let previous = latest.as_ref().map(|last| &last.value);
        if let Some(last) =
            previous.filter(|last| last.identity.gateway_boot == t.identity.gateway_boot)
        {
            if !newer(last.gateway_tick, t.gateway_tick) {
                return Ok(false);
            }
        }
        if !self.permits_identity(device, t.identity, previous)? {
            return Ok(false);
        }
        let now = Utc::now();
        let fresh = t.online && t.sample_age_ms.is_some_and(|age| age <= FRESH_MS);
        let transition = previous.is_some_and(|last| last.identity != t.identity);
        let was_online = self.connections.get(device).is_some_and(|c| c.online);
        if transition && was_online {
            if let Some(last) = previous {
                self.store.gap(last, now)?;
            }
        }
        // Persist the observation before exposing it as dispatchable.
        self.store.save_telemetry(&t, now, fresh)?;
        let c = self
            .connections
            .get_mut(device)
            .expect("bound before ingestion");
        c.last_telemetry = Some(Instant::now());
        c.sample_age_ms = t.sample_age_ms.unwrap_or(0);
        c.online = fresh;
        if transition || !fresh {
            self.invalidate(device, "面板会话变化或采样失效，命令结果未确认", changes)?;
        }
        if was_online != fresh || transition || previous.is_none() {
            let event = server_event(
                device,
                t.identity,
                t.gateway_tick,
                if fresh { "UART_ONLINE" } else { "UART_OFFLINE" },
                if fresh { "INFO" } else { "WARN" },
            );
            self.store.save_event(&event, now)?;
            change(changes, "link-events", device);
        }
        change(changes, "panel", device);
        Ok(fresh)
    }

    fn permits_identity(
        &self,
        device: &str,
        identity: Identity,
        previous: Option<&Telemetry>,
    ) -> DbResult<bool> {
        if !identity.valid() {
            return Ok(false);
        }
        if let Some(previous) = previous {
            if !previous.identity.permits(identity) {
                return Ok(false);
            }
            // An online report updates the last sample in the same SQLite
            // transaction, so its identity is the current confirmed fence.
            if previous.online && previous.identity.bound() {
                return Ok(true);
            }
        }
        // A pre-upgrade database may contain an unbound or older offline
        // report following a newer sample. Preserve that sample's epoch.
        let last_sample = self.store.latest_sample(device)?;
        Ok(last_sample.map_or(true, |last| last.value.identity.permits(identity)))
    }

    fn metrics(&mut self, device: &str, mut m: LinkMetrics, changes: &mut Changes) -> DbResult<()> {
        let telemetry = self.store.latest(device)?;
        if !self.permits_identity(device, m.identity, telemetry.as_ref().map(|t| &t.value))? {
            return Ok(());
        }

        if let Some(old) = self.store.latest_metrics(device)? {
            if !old.value.identity.permits(m.identity)
                || (old.value.identity.gateway_boot == m.identity.gateway_boot
                    && !newer(old.value.gateway_tick, m.gateway_tick))
            {
                return Ok(());
            }
        }
        // Remote endpoint counters belong to a specific UART session.
        // Gateway-local counters are still useful during a session change.
        if !telemetry.is_some_and(|t| t.value.online && t.value.identity == m.identity) {
            m.panel = None;
        }
        self.store.save_metrics(&m, Utc::now())?;
        if let Some(c) = self.connections.get_mut(device) {
            c.last_metrics = Some(Instant::now());
        }
        change(changes, "link", device);
        Ok(())
    }

    fn ack(&mut self, device: &str, a: PanelAck, changes: &mut Changes) -> DbResult<()> {
        let Some(mut cmd) = self.store.command(device, &a.command_id)? else {
            return Ok(());
        };
        if cmd.status.terminal() || cmd.identity != a.identity {
            return Ok(());
        }
        let Some(latest) = self.store.latest(device)? else {
            return Ok(());
        };
        if latest.value.identity != cmd.identity {
            return Ok(());
        }
        if !self.connections.get(device).is_some_and(Connection::fresh)
            || self.command_expired(&cmd)
        {
            self.finish_unknown(&mut cmd, "等待面板执行回报超时", latest.value.gateway_tick)?;
            command_changes(changes, device);
            return Ok(());
        }
        if cmd.seq.is_some_and(|seq| seq != a.seq)
            || (a.status == CommandStatus::Applied && a.value != Some(cmd.requested_value))
            || (cmd.status == CommandStatus::Sent && a.status == CommandStatus::Sent)
        {
            return Ok(());
        }
        cmd.status = a.status;
        cmd.seq = (a.seq != 0).then_some(a.seq);
        cmd.actual_value = if a.status.terminal() { a.value } else { None };
        cmd.updated_at = Utc::now();
        cmd.acked_at = a.status.terminal().then_some(cmd.updated_at);
        cmd.message = a.message;
        let event = command_event(&cmd, latest.value.gateway_tick);
        self.store.update_command(&cmd, &event)?;
        if cmd.status.terminal() {
            self.clear_deadline(&cmd);
        }
        command_changes(changes, device);
        Ok(())
    }

    fn finish_unknown(&mut self, cmd: &mut PanelCommand, message: &str, tick: u32) -> DbResult<()> {
        cmd.status = CommandStatus::Unknown;
        cmd.message = message.into();
        cmd.updated_at = Utc::now();
        cmd.actual_value = None;
        cmd.acked_at = None;
        let event = command_event(cmd, tick);
        self.store.update_command(cmd, &event)?;
        self.clear_deadline(cmd);
        Ok(())
    }

    fn command_expired(&self, cmd: &PanelCommand) -> bool {
        self.in_flight
            .get(&cmd.device_id)
            .filter(|(id, _)| id == &cmd.command_id)
            .map_or(true, |(_, started)| started.elapsed() >= COMMAND_TIMEOUT)
    }

    fn clear_deadline(&mut self, cmd: &PanelCommand) {
        if self
            .in_flight
            .get(&cmd.device_id)
            .is_some_and(|(id, _)| id == &cmd.command_id)
        {
            self.in_flight.remove(&cmd.device_id);
        }
    }

    fn invalidate(&mut self, device: &str, message: &str, changes: &mut Changes) -> DbResult<()> {
        let tick = self
            .store
            .latest(device)?
            .map_or(0, |t| t.value.gateway_tick);
        for mut cmd in self.store.pending(device)? {
            self.finish_unknown(&mut cmd, message, tick)?;
            command_changes(changes, device);
        }
        Ok(())
    }

    fn expire(&mut self, cutoff: i64, message: &str, changes: &mut Changes) -> DbResult<()> {
        for mut cmd in self.store.expired(cutoff)? {
            let tick = self
                .store
                .latest(&cmd.device_id)?
                .map_or(0, |t| t.value.gateway_tick);
            self.finish_unknown(&mut cmd, message, tick)?;
            command_changes(changes, &cmd.device_id);
        }
        Ok(())
    }

    fn maintain(&mut self, changes: &mut Changes) -> DbResult<()> {
        let now = Utc::now();
        // Process-local deadlines use monotonic time. After a process
        // restart, open() resolves persisted in-flight commands as unknown.
        let due: Vec<(String, String)> = self
            .in_flight
            .iter()
            .filter(|(_, (_, started))| started.elapsed() >= COMMAND_TIMEOUT)
            .map(|(device, (id, _))| (device.clone(), id.clone()))
            .collect();
        for (device, id) in due {
            if let Some(mut cmd) = self.store.command(&device, &id)? {
                if !cmd.status.terminal() {
                    let tick = self
                        .store
                        .latest(&device)?
                        .map_or(0, |t| t.value.gateway_tick);
                    self.finish_unknown(&mut cmd, "等待面板执行回报超时", tick)?;
                    command_changes(changes, &device);
                    continue;
                }
            }
            self.in_flight.remove(&device);
        }
        let expired: Vec<String> = self
            .connections
            .iter()
            .filter(|(_, c)| c.online && !c.fresh())
            .map(|(device, _)| device.clone())
            .collect();
        for device in expired {
            if let Some(c) = self.connections.get_mut(&device) {
                c.online = false;
            }
            if let Some(t) = self.store.latest(&device)? {
                self.store.gap(&t.value, now)?;
                self.store.save_event(
                    &server_event(
                        &device,
                        t.value.identity,
                        t.value.gateway_tick,
                        "TELEMETRY_STALE",
                        "WARN",
                    ),
                    now,
                )?;
                change(changes, "link-events", &device);
            }
            self.invalidate(&device, "面板采样超时，命令结果未确认", changes)?;
            change(changes, "panel", &device);
            change(changes, "link", &device);
        }
        for (device, connection) in &mut self.connections {
            if connection.last_metrics.is_some() && !connection.metrics_fresh() {
                connection.last_metrics = None;
                change(changes, "link", device);
            }
        }
        if self.last_prune.elapsed() >= Duration::from_secs(60) {
            self.store.prune(now)?;
            self.last_prune = Instant::now();
        }
        Ok(())
    }

    fn prepare(
        &mut self,
        device: &str,
        value: u8,
        expected_identity: Option<Identity>,
    ) -> Result<(PanelCommand, u64, u32), ApiError> {
        let latest = self
            .store
            .latest(device)
            .map_err(db_error)?
            .ok_or_else(|| {
                if expected_identity.is_some() {
                    ApiError::Conflict(IDENTITY_CHANGED.into())
                } else {
                    ApiError::NotFound("设备尚未提供面板遥测".into())
                }
            })?;
        let live = self
            .connections
            .get(device)
            .filter(|c| c.fresh() && c.boot == latest.value.identity.gateway_boot);
        // Identity checking and command creation share the core lock. In
        // particular, a stale UI request must not even expire a previous
        // command, allocate a new ID, or create an audit row.
        if expected_identity
            .is_some_and(|expected| live.is_none() || expected != latest.value.identity)
        {
            return Err(ApiError::Conflict(IDENTITY_CHANGED.into()));
        }
        let conn_id = live
            .ok_or_else(|| ApiError::Conflict("网关离线、面板失联或数据已过期".into()))?
            .id;
        let now = Utc::now();
        let tick = latest.value.gateway_tick;
        for mut pending in self.store.pending(device).map_err(db_error)? {
            if !self.command_expired(&pending) {
                return Err(ApiError::Conflict("上一条亮度命令仍在执行".into()));
            }
            self.finish_unknown(&mut pending, "等待面板执行回报超时", tick)
                .map_err(db_error)?;
        }
        let mut cmd = PanelCommand {
            id: 0,
            command_id: Uuid::new_v4().to_string(),
            device_id: device.into(),
            cmd_type: "PANEL_BRIGHTNESS".into(),
            requested_value: value,
            identity: latest.value.identity,
            seq: None,
            status: CommandStatus::Pending,
            actual_value: None,
            message: "等待模块接收和执行结果".into(),
            issued_at: now,
            updated_at: now,
            acked_at: None,
        };
        let event = command_event(&cmd, tick);
        self.store
            .create_command(&mut cmd, &event)
            .map_err(db_error)?;
        self.in_flight
            .insert(device.to_string(), (cmd.command_id.clone(), Instant::now()));
        Ok((cmd, conn_id, tick))
    }

    fn snapshot(&self, device: &str) -> DbResult<PanelView> {
        let latest = self.store.latest(device)?;
        let last_sample = self.store.latest_sample(device)?;
        let latest_cmd = self.store.latest_command(device)?;
        let metrics = self.store.latest_metrics(device)?;
        let conn = self.connections.get(device);
        let online = conn.is_some_and(Connection::fresh);
        let gateway_online = conn.is_some();
        let gateway_report_age_ms = conn
            .and_then(|c| c.last_telemetry)
            .map(|at| at.elapsed().as_millis() as u64);
        let last_report = latest.as_ref().map(|t| &t.value);
        let telemetry =
            last_report.filter(|t| conn.map_or(true, |c| c.boot == t.identity.gateway_boot));
        // Do not inherit a report from a previous connection, even on the same boot.
        let uart_online = gateway_report_age_ms.and(telemetry).map(|t| t.online);
        let last_sample_at = last_sample
            .as_ref()
            .map(|t| t.at - TimeDelta::milliseconds(i64::from(t.value.sample_age_ms.unwrap_or(0))));
        let sample_age_ms =
            last_sample_at.map(|at| (Utc::now() - at).num_milliseconds().max(0) as u64);
        let sample = last_sample.and_then(|t| t.value.sample);
        let stale = !online && sample.is_some();
        let supported = latest.is_some();
        let metrics_current = metrics.as_ref().filter(|m| {
            conn.is_some_and(|c| c.metrics_fresh() && c.boot == m.value.identity.gateway_boot)
        });
        let mut alarms = alarms(
            supported,
            gateway_online,
            gateway_report_age_ms,
            online,
            sample.as_ref(),
            metrics_current,
            latest_cmd.as_ref(),
        );
        if let Some(c) = conn {
            if self.store.recent_crc_burst(
                device,
                c.boot,
                Utc::now().timestamp_millis() - 60_000,
            )? {
                alarms.push(Alarm {
                    code: "UART_CRC_BURST",
                    level: "ERROR",
                    message: "同一端点近一分钟至少 3 条 CRC 异常记录",
                });
            }
        }
        if self.store.unknown_command_streak(device)? {
            alarms.push(Alarm {
                code: "COMMAND_UNKNOWN_STREAK",
                level: "ERROR",
                message: "连续 3 条亮度命令结果未确认",
            });
        }
        Ok(PanelView {
            device_id: device.into(),
            supported,
            gateway_online,
            gateway_report_age_ms,
            uart_online,
            online,
            stale,
            gateway_boot: conn
                .map(|c| c.boot)
                .or_else(|| last_report.map(|t| t.identity.gateway_boot)),
            panel_boot: telemetry.map(|t| t.identity.panel_boot).filter(|&v| v != 0),
            session: telemetry.map(|t| t.identity.session).filter(|&v| v != 0),
            gateway_tick: telemetry.map(|t| t.gateway_tick),
            received_at: latest.map(|t| t.at),
            last_sample_at,
            sample_age_ms,
            sample,
            last_command: latest_cmd,
            alarms,
        })
    }

    fn link(&self, device: &str) -> DbResult<LinkView> {
        let latest = self.store.latest_metrics(device)?;
        let c = self.connections.get(device);
        let fresh = c.is_some_and(Connection::metrics_fresh);
        let supported = latest.is_some() || self.store.latest(device)?.is_some();
        Ok(LinkView {
            device_id: device.into(),
            supported,
            gateway_online: c.is_some(),
            stale: latest.is_some() && !fresh,
            received_at: latest.as_ref().map(|t| t.at),
            metrics: latest.map(|t| t.value),
        })
    }
}

fn alarms(
    supported: bool,
    gateway_online: bool,
    gateway_report_age_ms: Option<u64>,
    online: bool,
    sample: Option<&PanelSample>,
    metrics: Option<&Timed<LinkMetrics>>,
    command: Option<&PanelCommand>,
) -> Vec<Alarm> {
    let mut alarms = Vec::new();
    let mut add = |code, level, message| {
        alarms.push(Alarm {
            code,
            level,
            message,
        })
    };
    if !supported {
        return alarms;
    }
    if !gateway_online {
        add("GATEWAY_OFFLINE", "ERROR", "ESP8266 网关未连接");
    } else if gateway_report_age_ms.is_none() {
        add("GATEWAY_REPORT_PENDING", "WARN", "等待网关首次上报");
    } else if gateway_report_age_ms.is_some_and(|age| age > u64::from(FRESH_MS)) {
        add(
            "GATEWAY_REPORT_STALE",
            "WARN",
            "网关上报超时，UART 状态未知",
        );
    } else if !online {
        add(
            "PANEL_UNREACHABLE",
            "ERROR",
            "STM32 串口失联或面板数据已过期",
        );
    }
    if online {
        if let Some(s) = sample {
            if !s.watchdog {
                add("WATCHDOG", "ERROR", "面板看门狗状态异常");
            }
            if s.heap_total > 0 && s.heap_total.saturating_sub(s.heap_used) < s.heap_total / 8 {
                add("PANEL_HEAP_LOW", "WARN", "面板可用堆低于 12.5%");
            }
        }
    }
    if let Some(m) = metrics {
        if m.value.rx_overflow > 0 || m.value.panel.as_ref().is_some_and(|p| p.rx_overflow > 0) {
            add("UART_OVERFLOW", "ERROR", "本次统计存在 UART 接收溢出");
        }
        if m.value.crc_errors > 0 || m.value.panel.as_ref().is_some_and(|p| p.crc_errors > 0) {
            add("UART_CRC", "WARN", "本次统计存在 UART 校验错误");
        }
        if m.value.log_drops > 0 {
            add("EVENT_DROPS", "WARN", "网关通信事件存在丢失");
        }
    }
    if command.is_some_and(|c| c.status == CommandStatus::Unknown) {
        add("COMMAND_UNKNOWN", "WARN", "最近下发命令结果未确认");
    }
    alarms
}

#[cfg(test)]
mod tests;
