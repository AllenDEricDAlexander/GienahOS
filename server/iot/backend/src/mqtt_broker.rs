//! Embedded Tokio MQTT 3.1.1 Broker directly integrated with `AppState`.
//!
//! Supports QoS 0 & QoS 1, retained messages, `+` / `#` wildcard subscriptions,
//! Last Will & Testament (LWT) on ungraceful disconnect, keep-alive timeouts,
//! and zero-hop downlink command publishing from the HTTP REST API.

use crate::mqtt_codec::{decode_packet, encode_packet, topic_matches, MqttPacket, PublishPacket};
use crate::panel::{device_topic, gateway_client, panel_topic};
use crate::services::{ApiError, AppState, CommandPublisher};
use crate::{wait_for_shutdown, CONNECTION_GRACE};
use bytes::{Bytes, BytesMut};
use parking_lot::RwLock;
use serde::Deserialize;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlMode {
    Unknown,
    Legacy,
    Paired,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatewayCapability {
    device_id: String,
    online: bool,
    panel_link: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum LegacyCommandKind {
    Led,
    Ota,
    WifiScan,
    WifiConfig,
    SelfTest,
    DiagSync,
    Reboot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyCommand {
    #[serde(rename = "commandId")]
    command_id: String,
    #[serde(rename = "type")]
    _kind: LegacyCommandKind,
    #[serde(rename = "action")]
    _action: Option<String>,
    #[serde(rename = "intervalMs")]
    _interval_ms: Option<u32>,
    #[serde(rename = "issuedAt")]
    _issued_at: Option<i64>,
    #[serde(rename = "version")]
    _version: Option<String>,
    #[serde(rename = "url")]
    _url: Option<String>,
    #[serde(rename = "size")]
    _size: Option<u64>,
    #[serde(rename = "sha256")]
    _sha256: Option<String>,
    #[serde(rename = "md5")]
    _md5: Option<String>,
    #[serde(rename = "enabled")]
    _enabled: Option<bool>,
    #[serde(rename = "intervalSec")]
    _interval_sec: Option<u32>,
}

fn valid_legacy_command(payload: &[u8]) -> bool {
    payload.len() < 512
        && serde_json::from_slice::<LegacyCommand>(payload)
            .is_ok_and(|cmd| !cmd.command_id.is_empty() && cmd.command_id.len() < 40)
}

struct ClientSession {
    client_id: String,
    control_mode: ControlMode,
    subscriptions: Vec<(String, u8)>,
    tx: mpsc::Sender<MqttPacket>,
}

pub struct EmbeddedMqttBroker {
    sessions: RwLock<HashMap<u64, ClientSession>>,
    retained: RwLock<HashMap<String, Bytes>>,
    next_conn_id: AtomicU64,
    next_pkid: AtomicU16,
    state: Arc<AppState>,
    shutdown: watch::Receiver<bool>,
}

impl EmbeddedMqttBroker {
    pub async fn bind_and_start(
        addr: SocketAddr,
        state: Arc<AppState>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> io::Result<(Arc<Self>, SocketAddr, tokio::task::JoinHandle<()>)> {
        let listener = TcpListener::bind(addr).await?;
        let actual_addr = listener.local_addr()?;
        let broker = Arc::new(Self {
            sessions: RwLock::new(HashMap::new()),
            retained: RwLock::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            next_pkid: AtomicU16::new(1),
            state,
            shutdown: shutdown_rx.clone(),
        });

        info!("Embedded MQTT 3.1.1 Broker listening on {}", actual_addr);
        let broker_loop = Arc::clone(&broker);
        let handle = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    biased;
                    _ = wait_for_shutdown(&mut shutdown_rx) => {
                        info!("Embedded MQTT Broker shutting down");
                        break;
                    }
                    result = connections.join_next(), if !connections.is_empty() => {
                        if let Some(Err(error)) = result {
                            warn!("[Broker] Connection task failed: {error}");
                        }
                    }
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer)) => {
                                let _ = stream.set_nodelay(true);
                                let b = Arc::clone(&broker_loop);
                                let kill_rx = shutdown_rx.clone();
                                connections.spawn(async move {
                                    b.handle_connection(stream, peer, kill_rx).await;
                                });
                            }
                            Err(e) => {
                                warn!("[Broker] TCP accept error: {}", e);
                                tokio::select! {
                                    _ = wait_for_shutdown(&mut shutdown_rx) => break,
                                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                                }
                            }
                        }
                    }
                }
            }
            drop(listener);
            if tokio::time::timeout(CONNECTION_GRACE, async {
                while let Some(result) = connections.join_next().await {
                    if let Err(error) = result {
                        warn!("[Broker] Connection task failed: {error}");
                    }
                }
            })
            .await
            .is_err()
            {
                warn!("[Broker] Aborting remaining connection tasks after shutdown grace period");
                connections.shutdown().await;
            }
            let leftover = std::mem::take(&mut *broker_loop.sessions.write());
            for (conn_id, session) in leftover {
                broker_loop
                    .state
                    .on_mqtt_client_disconnected(&session.client_id, conn_id);
            }
        });

        Ok((broker, actual_addr, handle))
    }

    fn alloc_pkid(&self) -> u16 {
        let id = self.next_pkid.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            1
        } else {
            id
        }
    }

    fn route_publish(&self, topic: &str, payload: Bytes, retain: bool) {
        // This entry is for legacy publications and commands originated by
        // server services. Paired ingress needs the actual MQTT connection.
        if panel_topic(topic, &payload).is_some() {
            return;
        }
        if retain {
            let mut rmap = self.retained.write();
            if payload.is_empty() {
                rmap.remove(topic);
            } else {
                rmap.insert(topic.to_string(), payload.clone());
            }
        }

        // In-process telemetry ingestion into AppState
        self.state.ingest_mqtt_message(topic, &payload);

        self.fanout(&self.sessions.read(), topic, &payload);
    }

    fn fanout(&self, sessions: &HashMap<u64, ClientSession>, topic: &str, payload: &Bytes) {
        for (&id, sess) in sessions.iter() {
            if device_topic(topic).is_some_and(|(_, suffix)| suffix == "commands")
                && !self.state.panel.owns_connection(&sess.client_id, id)
            {
                continue;
            }
            let mut matched_qos: Option<u8> = None;
            for (filter, sub_qos) in &sess.subscriptions {
                if topic_matches(filter, topic) {
                    matched_qos = Some(matched_qos.map_or(*sub_qos, |q| q.max(*sub_qos)));
                }
            }
            if let Some(qos) = matched_qos {
                let pkt = MqttPacket::Publish(PublishPacket {
                    topic: topic.to_string(),
                    pkid: if qos > 0 {
                        Some(self.alloc_pkid())
                    } else {
                        None
                    },
                    payload: payload.clone(),
                    qos,
                    retain: false,
                });
                if sess.tx.try_send(pkt).is_err() {
                    warn!(client = %sess.client_id, "MQTT outbound queue unavailable");
                }
            }
        }
    }

    fn mark_capability(&self, conn_id: u64, client_id: &str, device: &str, mode: ControlMode) {
        if !gateway_client(client_id).is_some_and(|(claimed, _)| claimed == device)
            || !self.state.panel.owns_connection(client_id, conn_id)
        {
            return;
        }
        if let Some(session) = self.sessions.write().get_mut(&conn_id) {
            // Once this connection declares the paired protocol, a later
            // legacy or incomplete status cannot downgrade its control policy.
            if session.control_mode != ControlMode::Paired {
                session.control_mode = mode;
            }
        }
    }

    fn observe_status(&self, conn_id: u64, client_id: &str, topic: &str, payload: &[u8]) {
        let Some((device, "status")) = device_topic(topic) else {
            return;
        };
        let Ok(status) = serde_json::from_slice::<GatewayCapability>(payload) else {
            return;
        };
        if status.online && status.device_id == device {
            let mode = if status.panel_link == Some(true) {
                ControlMode::Paired
            } else {
                ControlMode::Legacy
            };
            self.mark_capability(conn_id, client_id, device, mode);
        }
    }

    fn publish_external(&self, topic: &str, payload: Bytes, retain: bool) {
        if let Some((device, "commands")) = device_topic(topic) {
            // Unknown connections are fenced until their live birth status.
            // Historical devices without a panelLink field remain legacy,
            // but previously paired devices remain protected after reconnect.
            if retain || !valid_legacy_command(&payload) {
                return;
            }
            let sessions = self.sessions.read();
            let target_is_legacy = sessions.iter().any(|(&id, s)| {
                s.control_mode == ControlMode::Legacy
                    && gateway_client(&s.client_id).is_some_and(|(name, _)| name == device)
                    && self.state.panel.owns_connection(&s.client_id, id)
            });
            if target_is_legacy && matches!(self.state.panel.known_device(device), Ok(None)) {
                self.fanout(&sessions, topic, &payload);
            }
            return;
        }
        self.route_publish(topic, payload, retain);
    }

    async fn handle_connection(
        self: Arc<Self>,
        mut stream: TcpStream,
        peer: SocketAddr,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        let mut rx_buf = BytesMut::with_capacity(4096);
        let mut tx_buf = BytesMut::with_capacity(4096);

        // 1. Wait up to 10 seconds for initial CONNECT packet
        let connect = loop {
            match decode_packet(&mut rx_buf) {
                Ok(Some(MqttPacket::Connect(c))) => break c,
                Ok(Some(_)) => return,
                Err(_) => {
                    encode_packet(&MqttPacket::ConnAck { return_code: 0x01 }, &mut tx_buf);
                    tokio::select! {
                        biased;
                        _ = wait_for_shutdown(&mut shutdown_rx) => {}
                        _ = stream.write_all(&tx_buf) => {}
                    }
                    return;
                }
                Ok(None) => {}
            }
            tokio::select! {
                biased;
                _ = wait_for_shutdown(&mut shutdown_rx) => return,
                result = tokio::time::timeout(Duration::from_secs(10), stream.read_buf(&mut rx_buf)) => {
                    match result {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
                        Ok(Ok(_)) => {}
                    }
                }
            }
        };

        let client_id = if connect.client_id.trim().is_empty() {
            format!("anon-{}", peer.port())
        } else {
            connect.client_id.clone()
        };

        // Disconnect any stale connection sharing the same client_id
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::channel::<MqttPacket>(128);
        {
            let mut sessions = self.sessions.write();
            sessions.retain(|_, existing| existing.client_id != client_id);
            sessions.insert(
                conn_id,
                ClientSession {
                    client_id: client_id.clone(),
                    control_mode: ControlMode::Unknown,
                    subscriptions: Vec::new(),
                    tx,
                },
            );
        }

        // Send CONNACK
        tx_buf.clear();
        encode_packet(&MqttPacket::ConnAck { return_code: 0x00 }, &mut tx_buf);
        let acknowledged = tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => false,
            result = stream.write_all(&tx_buf) => result.is_ok(),
        };
        if !acknowledged {
            self.sessions.write().remove(&conn_id);
            return;
        }

        info!("[Broker] Client connected: {} ({})", client_id, peer);
        self.state.on_mqtt_client_connected(&client_id, conn_id);

        let idle_timeout = if connect.keep_alive_secs == 0 {
            Duration::from_secs(300)
        } else {
            Duration::from_millis((connect.keep_alive_secs as u64) * 1500 + 2000)
        };

        let mut clean_disconnect = false;

        'conn: loop {
            if *shutdown_rx.borrow() {
                clean_disconnect = true;
                break 'conn;
            }
            // Process any already-buffered packets first
            loop {
                match decode_packet(&mut rx_buf) {
                    Ok(Some(pkt)) => {
                        let keep_open = tokio::select! {
                            biased;
                            _ = wait_for_shutdown(&mut shutdown_rx) => false,
                            result = self.handle_client_packet(conn_id, &client_id, pkt, &mut stream, &mut tx_buf) => result,
                        };
                        if !keep_open {
                            clean_disconnect = true;
                            break 'conn;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        warn!("[Broker] Protocol error from {}: {:?}", client_id, e);
                        break 'conn;
                    }
                }
            }

            tokio::select! {
                _ = wait_for_shutdown(&mut shutdown_rx) => {
                    clean_disconnect = true;
                    break 'conn;
                }
                read_res = tokio::time::timeout(idle_timeout, stream.read_buf(&mut rx_buf)) => {
                    match read_res {
                        Ok(Ok(0)) => break 'conn,
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => {
                            debug!("[Broker] Read error from {}: {}", client_id, e);
                            break 'conn;
                        }
                        Err(_) => {
                            warn!("[Broker] Keep-alive timeout for {}", client_id);
                            break 'conn;
                        }
                    }
                }
                outbound = rx.recv() => {
                    let Some(outbound) = outbound else { break 'conn; };
                    tx_buf.clear();
                    encode_packet(&outbound, &mut tx_buf);
                    tokio::select! {
                        biased;
                        _ = wait_for_shutdown(&mut shutdown_rx) => {
                            clean_disconnect = true;
                            break 'conn;
                        }
                        result = stream.write_all(&tx_buf) => {
                            if result.is_err() {
                                break 'conn;
                            }
                        }
                    }
                }
            }
        }

        let removed = self.sessions.write().remove(&conn_id).is_some();
        if removed {
            if clean_disconnect || *self.shutdown.borrow() {
                info!("[Broker] Client disconnected cleanly: {}", client_id);
            } else {
                warn!("[Broker] Client connection lost: {}", client_id);
                if let Some(will) = connect.will {
                    // A client cannot use its will to publish commands or
                    // paired telemetry / execution acknowledgements.
                    if self.state.panel.owns_connection(&client_id, conn_id) {
                        self.publish_external(&will.topic, will.payload, will.retain);
                    }
                }
            }
            self.state.on_mqtt_client_disconnected(&client_id, conn_id);
        }
    }

    async fn handle_client_packet(
        &self,
        conn_id: u64,
        client_id: &str,
        pkt: MqttPacket,
        stream: &mut TcpStream,
        tx_buf: &mut BytesMut,
    ) -> bool {
        if !self.sessions.read().contains_key(&conn_id)
            || !self.state.panel.owns_connection(client_id, conn_id)
        {
            return false;
        }
        match pkt {
            MqttPacket::Publish(p) => {
                if p.qos == 1 {
                    if let Some(pkid) = p.pkid {
                        tx_buf.clear();
                        encode_packet(&MqttPacket::PubAck { pkid }, tx_buf);
                        if stream.write_all(tx_buf).await.is_err() {
                            return false;
                        }
                    }
                }
                debug!(
                    "[Broker] PUBLISH from {} on {} ({} B)",
                    client_id,
                    p.topic,
                    p.payload.len()
                );
                if let Some((device, kind)) = panel_topic(&p.topic, &p.payload) {
                    if !p.retain {
                        self.mark_capability(conn_id, client_id, device, ControlMode::Paired);
                        let (changes, receipt) = self
                            .state
                            .panel
                            .ingest_with_receipt(device, kind, conn_id, &p.payload);
                        self.state.notify_panel(changes);
                        if let Some(payload) = receipt {
                            let topic = format!("iot/devices/{device}/commands");
                            if let Some(session) = self.sessions.read().get(&conn_id).filter(|s| {
                                s.subscriptions.iter().any(|(filter, _)| *filter == topic)
                            }) {
                                // A full queue can drop a receipt. The reader will
                                // retry the same sample, without reapplying a command.
                                let _ = session.tx.try_send(MqttPacket::Publish(PublishPacket {
                                    topic,
                                    payload,
                                    pkid: None,
                                    qos: 0,
                                    retain: false,
                                }));
                            }
                        }
                    }
                } else {
                    self.observe_status(conn_id, client_id, &p.topic, &p.payload);
                    self.publish_external(&p.topic, p.payload, p.retain);
                }
                true
            }
            MqttPacket::PubAck { .. } => true,
            MqttPacket::Subscribe { pkid, filters } => {
                let mut codes = Vec::with_capacity(filters.len());
                {
                    let mut sessions = self.sessions.write();
                    if let Some(sess) = sessions.get_mut(&conn_id) {
                        for (filter, qos) in &filters {
                            let granted = (*qos).min(1);
                            codes.push(granted);
                            if let Some(existing) =
                                sess.subscriptions.iter_mut().find(|(f, _)| f == filter)
                            {
                                existing.1 = granted;
                            } else {
                                sess.subscriptions.push((filter.clone(), granted));
                            }
                            info!("[Broker] Client {} subscribed to {}", client_id, filter);
                        }
                    }
                }
                tx_buf.clear();
                encode_packet(
                    &MqttPacket::SubAck {
                        pkid,
                        return_codes: codes,
                    },
                    tx_buf,
                );
                if stream.write_all(tx_buf).await.is_err() {
                    return false;
                }

                // Deliver matching retained messages immediately
                let matching_retained: Vec<(String, Bytes, u8)> = {
                    let rmap = self.retained.read();
                    rmap.iter()
                        .filter_map(|(topic, bytes)| {
                            let mut max_q: Option<u8> = None;
                            for (filter, qos) in &filters {
                                if topic_matches(filter, topic) {
                                    let q = (*qos).min(1);
                                    max_q = Some(max_q.map_or(q, |cur| cur.max(q)));
                                }
                            }
                            max_q.map(|q| (topic.clone(), bytes.clone(), q))
                        })
                        .collect()
                };
                for (topic, payload, qos) in matching_retained {
                    tx_buf.clear();
                    encode_packet(
                        &MqttPacket::Publish(PublishPacket {
                            topic,
                            pkid: if qos > 0 {
                                Some(self.alloc_pkid())
                            } else {
                                None
                            },
                            payload,
                            qos,
                            retain: true,
                        }),
                        tx_buf,
                    );
                    if stream.write_all(tx_buf).await.is_err() {
                        return false;
                    }
                }
                true
            }
            MqttPacket::Unsubscribe { pkid, filters } => {
                {
                    let mut sessions = self.sessions.write();
                    if let Some(sess) = sessions.get_mut(&conn_id) {
                        sess.subscriptions.retain(|(f, _)| !filters.contains(f));
                    }
                }
                tx_buf.clear();
                encode_packet(&MqttPacket::UnsubAck { pkid }, tx_buf);
                stream.write_all(tx_buf).await.is_ok()
            }
            MqttPacket::PingReq => {
                tx_buf.clear();
                encode_packet(&MqttPacket::PingResp, tx_buf);
                stream.write_all(tx_buf).await.is_ok()
            }
            MqttPacket::Disconnect => false,
            _ => true,
        }
    }
}

impl CommandPublisher for EmbeddedMqttBroker {
    fn publish_command(&self, topic: &str, payload: Bytes) -> Result<(), ApiError> {
        if *self.shutdown.borrow() {
            return Err(ApiError::Conflict("MQTT 服务正在停止".into()));
        }
        if device_topic(topic).is_some_and(|(_, suffix)| suffix == "commands")
            && !valid_legacy_command(&payload)
        {
            return Err(ApiError::BadRequest("无效设备管理命令".into()));
        }
        self.route_publish(topic, payload, false);
        Ok(())
    }

    fn publish_panel_command(
        &self,
        device: &str,
        connection: u64,
        command_id: &str,
        payload: Bytes,
    ) -> Result<(), ApiError> {
        if *self.shutdown.borrow() {
            return Err(ApiError::Conflict("MQTT 服务正在停止".into()));
        }
        let topic = format!("iot/devices/{device}/commands");
        let sessions = self.sessions.read();
        let session = sessions
            .get(&connection)
            .filter(|s| s.subscriptions.iter().any(|(filter, _)| filter == &topic))
            .ok_or_else(|| ApiError::Conflict("网关 MQTT 指令订阅未就绪".into()))?;
        // Check the current panel identity and enqueue atomically with
        // respect to telemetry updates. Only this verified gateway receives
        // the command, and the queue operation cannot block.
        self.state
            .panel
            .dispatch_if_current(device, connection, command_id, || {
                session
                    .tx
                    .try_send(MqttPacket::Publish(PublishPacket {
                        topic,
                        payload,
                        pkid: None,
                        qos: 0,
                        retain: false,
                    }))
                    .map_err(|_| ApiError::Conflict("网关 MQTT 连接已断开或队列忙".into()))
            })
    }

    fn publish_vision_command(
        &self,
        device: &str,
        connection: u64,
        payload: Bytes,
    ) -> Result<(), ApiError> {
        if *self.shutdown.borrow() {
            return Err(ApiError::Conflict("MQTT 服务正在停止".into()));
        }
        let topic = format!("iot/devices/{device}/commands");
        let sessions = self.sessions.read();
        let session = sessions
            .get(&connection)
            .filter(|s| s.subscriptions.iter().any(|(filter, _)| filter == &topic))
            .ok_or_else(|| ApiError::Conflict("网关 MQTT 指令订阅未就绪".into()))?;
        session
            .tx
            .try_send(MqttPacket::Publish(PublishPacket {
                topic,
                payload,
                pkid: None,
                qos: 0,
                retain: false,
            }))
            .map_err(|_| ApiError::Conflict("网关 MQTT 连接已断开或队列忙".into()))
    }
}
