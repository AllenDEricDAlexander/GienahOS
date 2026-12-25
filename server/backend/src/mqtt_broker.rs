//! Embedded Tokio MQTT 3.1.1 Broker directly integrated with `AppState`.
//!
//! Supports QoS 0 & QoS 1, retained messages, `+` / `#` wildcard subscriptions,
//! Last Will & Testament (LWT) on ungraceful disconnect, keep-alive timeouts,
//! and zero-hop downlink command publishing from the HTTP REST API.

use crate::mqtt_codec::{decode_packet, encode_packet, topic_matches, MqttPacket, PublishPacket};
use crate::services::{ApiError, AppState, CommandPublisher};
use bytes::{Bytes, BytesMut};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

struct ClientSession {
    client_id: String,
    subscriptions: Vec<(String, u8)>,
    tx: mpsc::UnboundedSender<MqttPacket>,
}

pub struct EmbeddedMqttBroker {
    sessions: RwLock<HashMap<u64, ClientSession>>,
    retained: RwLock<HashMap<String, Bytes>>,
    next_conn_id: AtomicU64,
    next_pkid: AtomicU16,
    state: Arc<AppState>,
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
        });

        info!("Embedded MQTT 3.1.1 Broker listening on {}", actual_addr);
        let broker_loop = Arc::clone(&broker);
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    accept_res = listener.accept() => {
                        match accept_res {
                            Ok((stream, peer)) => {
                                let _ = stream.set_nodelay(true);
                                let b = Arc::clone(&broker_loop);
                                let kill_rx = shutdown_rx.clone();
                                tokio::spawn(async move {
                                    b.handle_connection(stream, peer, kill_rx).await;
                                });
                            }
                            Err(e) => {
                                warn!("[Broker] TCP accept error: {}", e);
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            info!("Embedded MQTT Broker shutting down");
                            break;
                        }
                    }
                }
            }
        });

        Ok((broker, actual_addr, handle))
    }

    fn alloc_pkid(&self) -> u16 {
        let id = self.next_pkid.fetch_add(1, Ordering::Relaxed);
        if id == 0 { 1 } else { id }
    }

    pub fn route_publish(&self, topic: &str, payload: Bytes, retain: bool) {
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

        // Fan-out to subscribed MQTT clients
        let sessions = self.sessions.read();
        for sess in sessions.values() {
            let mut matched_qos: Option<u8> = None;
            for (filter, sub_qos) in &sess.subscriptions {
                if topic_matches(filter, topic) {
                    matched_qos = Some(matched_qos.map_or(*sub_qos, |q| q.max(*sub_qos)));
                }
            }
            if let Some(qos) = matched_qos {
                let pkt = MqttPacket::Publish(PublishPacket {
                    topic: topic.to_string(),
                    pkid: if qos > 0 { Some(self.alloc_pkid()) } else { None },
                    payload: payload.clone(),
                    qos,
                    retain: false,
                });
                let _ = sess.tx.send(pkt);
            }
        }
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
                    let _ = stream.write_all(&tx_buf).await;
                    return;
                }
                Ok(None) => {}
            }
            match tokio::time::timeout(Duration::from_secs(10), stream.read_buf(&mut rx_buf)).await
            {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
                Ok(Ok(_)) => {}
            }
        };

        let client_id = if connect.client_id.trim().is_empty() {
            format!("anon-{}", peer.port())
        } else {
            connect.client_id.clone()
        };

        // Disconnect any stale connection sharing the same client_id
        let conn_id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<MqttPacket>();
        {
            let mut sessions = self.sessions.write();
            sessions.retain(|_, existing| existing.client_id != client_id);
            sessions.insert(
                conn_id,
                ClientSession {
                    client_id: client_id.clone(),
                    subscriptions: Vec::new(),
                    tx,
                },
            );
        }

        // Send CONNACK
        tx_buf.clear();
        encode_packet(&MqttPacket::ConnAck { return_code: 0x00 }, &mut tx_buf);
        if stream.write_all(&tx_buf).await.is_err() {
            self.sessions.write().remove(&conn_id);
            return;
        }

        info!("[Broker] Client connected: {} ({})", client_id, peer);
        self.state.on_mqtt_client_connected(&client_id);

        let idle_timeout = if connect.keep_alive_secs == 0 {
            Duration::from_secs(300)
        } else {
            Duration::from_millis((connect.keep_alive_secs as u64) * 1500 + 2000)
        };

        let mut clean_disconnect = false;

        'conn: loop {
            // Process any already-buffered packets first
            loop {
                match decode_packet(&mut rx_buf) {
                    Ok(Some(pkt)) => {
                        if !self
                            .handle_client_packet(conn_id, &client_id, pkt, &mut stream, &mut tx_buf)
                            .await
                        {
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
                Some(outbound) = rx.recv() => {
                    tx_buf.clear();
                    encode_packet(&outbound, &mut tx_buf);
                    if stream.write_all(&tx_buf).await.is_err() {
                        break 'conn;
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        clean_disconnect = true;
                        break 'conn;
                    }
                }
            }
        }

        let removed = self.sessions.write().remove(&conn_id).is_some();
        if removed {
            if clean_disconnect {
                info!("[Broker] Client disconnected cleanly: {}", client_id);
            } else {
                warn!("[Broker] Client connection lost: {}", client_id);
                if let Some(will) = connect.will {
                    self.route_publish(&will.topic, will.payload, will.retain);
                }
            }
            self.state.on_mqtt_client_disconnected(&client_id);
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
                self.route_publish(&p.topic, p.payload, p.retain);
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
                            pkid: if qos > 0 { Some(self.alloc_pkid()) } else { None },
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
        self.route_publish(topic, payload, false);
        Ok(())
    }
}
