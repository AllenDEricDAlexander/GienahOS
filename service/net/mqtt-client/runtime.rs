//! MQTT 3.1.1 client session, transport and bounded I/O. All topic selection,
//! message construction and application effects are supplied by the caller.

use crate::mqtt::{
    encode_connect, encode_disconnect, encode_pingreq, encode_publish, encode_subscribe,
    parse_packet, InboundMqttPacket, MqttStreamAccum, MqttWill,
};
use gienah_hal::{HalError, SocketId};
use gienah_os_core::device;

/// The socket-level contract follows NetStack. A successful short write
/// consumes exactly that prefix; Busy consumes no bytes.
pub trait Transport {
    fn connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError>;
    fn connected(&mut self, sock: SocketId) -> Result<bool, HalError>;
    fn send(&mut self, sock: SocketId, bytes: &[u8]) -> Result<usize, HalError>;
    fn recv(&mut self, sock: SocketId, bytes: &mut [u8]) -> Result<usize, HalError>;
    fn close(&mut self, sock: SocketId) -> Result<(), HalError>;
    fn abort(&mut self, sock: SocketId) -> Result<(), HalError> {
        self.close(sock)
    }
}

/// Adapter for the OS's currently selected NetStack device. Each operation has
/// its own bounded device lease; the application callbacks run outside it.
pub struct DeviceTransport;
impl Transport for DeviceTransport {
    fn connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        device::with_net(|net| net.tcp_connect(host, port))
    }
    fn connected(&mut self, sock: SocketId) -> Result<bool, HalError> {
        device::with_net(|net| net.tcp_connection_status(sock))
    }
    fn send(&mut self, sock: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
        device::with_net(|net| net.tcp_send(sock, bytes))
    }
    fn recv(&mut self, sock: SocketId, bytes: &mut [u8]) -> Result<usize, HalError> {
        device::with_net(|net| net.tcp_recv(sock, bytes))
    }
    fn close(&mut self, sock: SocketId) -> Result<(), HalError> {
        device::with_net(|net| net.tcp_close(sock))
    }
    fn abort(&mut self, sock: SocketId) -> Result<(), HalError> {
        device::with_net(|net| net.tcp_abort(sock))
    }
}

/// The application selects the broker, identity, one optional QoS 0
/// subscription, and last will. Set restart when these settings change.
pub struct ConnectionOptions<'a> {
    pub enabled: bool,
    pub restart: bool,
    pub host: &'a str,
    pub port: u16,
    pub client_id: &'a str,
    pub subscription: Option<&'a str>,
    pub will: Option<MqttWill<'a>>,
    /// Zero disables MQTT keepalive.
    pub keep_alive_secs: u16,
    /// Maximum reconnect delay. Failed attempts back off exponentially from
    /// 250 ms up to this limit (at least one millisecond).
    pub retry_ms: u32,
}

/// Allocate one set of buffers per client. On an MCU these normally reside in
/// static storage, leaving the scheduler or SDK callback stack small. Keep
/// the same buffer instance paired with its client for the entire session.
pub struct ClientBuffers {
    tx: [u8; 1280],
    accum: MqttStreamAccum<512>,
    frame: [u8; 512],
}
impl ClientBuffers {
    pub const fn new() -> Self {
        Self {
            tx: [0; 1280],
            accum: MqttStreamAccum::new(),
            frame: [0; 512],
        }
    }
}

impl Default for ClientBuffers {
    fn default() -> Self {
        Self::new()
    }
}

/// Encoder for one application PUBLISH. The packet becomes immutable until
/// the client has accepted its final byte, or the session has been closed.
pub struct PacketWriter<'a> {
    tx: &'a mut [u8; 1280],
    len: Option<usize>,
}
impl PacketWriter<'_> {
    pub fn publish(&mut self, topic: &str, payload: &[u8], retain: bool) -> Result<(), HalError> {
        if self.len.is_some() {
            return Err(HalError::Busy);
        }
        if topic.is_empty()
            || topic.contains('#')
            || topic.contains('+')
            || topic.as_bytes().contains(&0)
        {
            return Err(HalError::InvalidChannel);
        }
        self.len =
            Some(encode_publish(topic, payload, retain, self.tx).ok_or(HalError::NoCapacity)?);
        Ok(())
    }
}

/// Product callbacks are invoked synchronously by poll, without a transport
/// lock. A false can_receive keeps complete packets in the RX accumulator
/// while the caller finishes the current command's reply.
pub trait Application {
    fn connected(&mut self, _now: u32) {}
    fn disconnected(&mut self) {}
    fn can_receive(&self) -> bool {
        true
    }
    /// State subscriptions can consume retained values. Command consumers
    /// opt out so a new connection cannot replay an old actuator command.
    fn allow_retained(&self) -> bool {
        true
    }
    fn received(&mut self, _now: u32, _topic: &str, _payload: &[u8]) {}
    /// Encode at most one outbound application packet in writer.
    fn next_publish(&mut self, _now: u32, _writer: &mut PacketWriter<'_>) -> Result<(), HalError> {
        Ok(())
    }
    /// The transport accepted the final byte of an application packet. This
    /// does not imply broker acknowledgment for MQTT QoS 0.
    fn published(&mut self, _now: u32) {}
}

#[derive(Clone, Copy)]
enum Phase {
    Disconnected,
    ConnectingTcp { sock: SocketId, since_ms: u32 },
    WaitingConnAck { sock: SocketId, since_ms: u32 },
    WaitingSubAck { sock: SocketId, since_ms: u32 },
    Connected { sock: SocketId },
}
impl Phase {
    fn socket(self) -> Option<SocketId> {
        match self {
            Self::Disconnected => None,
            Self::ConnectingTcp { sock, .. }
            | Self::WaitingConnAck { sock, .. }
            | Self::WaitingSubAck { sock, .. }
            | Self::Connected { sock } => Some(sock),
        }
    }
}

const TX_STALL_MS: u32 = 3_000;
const TX_TOTAL_MS: u32 = 8_000;
const HANDSHAKE_MS: u32 = 2_500;
const INITIAL_RETRY_MS: u32 = 250;
const TX_CHUNK: usize = if cfg!(feature = "sdk-hosted") {
    512
} else {
    1280
};
const TX_WRITES_PER_POLL: usize = if cfg!(feature = "sdk-hosted") { 1 } else { 4 };

#[derive(Clone, Copy)]
enum AfterSend {
    Publish,
    Connect,
    Subscribe,
    Ping,
}
struct TxCursor {
    len: usize,
    at: usize,
    started_ms: u32,
    last_progress_ms: u32,
    after: AfterSend,
}

/// One connection with reconnect, CONNECT/CONNACK, optional
/// SUBSCRIBE/SUBACK, bounded packet cursors and PINGREQ/PINGRESP.
pub struct MqttClient {
    phase: Phase,
    tx: Option<TxCursor>,
    retry: Option<(u32, u32)>, // (failure time, delay)
    closing: Option<(SocketId, u32)>,
    last_ping_ms: u32,
    ping_pending_since: Option<u32>,
}

impl MqttClient {
    pub const fn new() -> Self {
        Self {
            phase: Phase::Disconnected,
            tx: None,
            retry: None,
            closing: None,
            last_ping_ms: 0,
            ping_pending_since: None,
        }
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.phase, Phase::Connected { .. })
    }

    fn needs_close_retry(result: Result<(), HalError>) -> bool {
        matches!(result, Err(HalError::Busy | HalError::Timeout))
    }

    fn close(
        &mut self,
        now: u32,
        buf: &mut ClientBuffers,
        transport: &mut impl Transport,
        app: &mut impl Application,
        graceful: bool,
    ) {
        let Some(sock) = self.phase.socket() else {
            return;
        };
        // A partial frame must never be followed by another control packet.
        // Even DISCONNECT may be a short write. Abort unless a deliberate
        // restart could hand off that entire packet to the transport.
        let packet = encode_disconnect();
        let result = if graceful
            && self.tx.is_none()
            && self.is_connected()
            && transport.send(sock, &packet) == Ok(packet.len())
        {
            transport.close(sock)
        } else {
            transport.abort(sock)
        };
        if Self::needs_close_retry(result) {
            // A busy device lease may have prevented the close entirely.
            // Retain ownership until a subsequent abort can release it.
            self.closing = Some((sock, now));
        }
        self.phase = Phase::Disconnected;
        self.tx = None;
        buf.accum.clear();
        self.ping_pending_since = None;
        app.disconnected();
    }

    fn closing_done(&mut self, now: u32, transport: &mut impl Transport) -> bool {
        if let Some((sock, last)) = self.closing {
            if now.wrapping_sub(last) < INITIAL_RETRY_MS {
                return false;
            }
            if Self::needs_close_retry(transport.abort(sock)) {
                self.closing = Some((sock, now));
                return false;
            }
            self.closing = None;
        }
        true
    }

    fn delay_retry(&mut self, now: u32, maximum_ms: u32) {
        let delay = self
            .retry
            .map_or(INITIAL_RETRY_MS, |(_, delay)| delay.saturating_mul(2));
        self.retry = Some((now, delay.min(maximum_ms.max(1))));
    }

    fn queue(&mut self, now: u32, len: usize, after: AfterSend) -> Result<(), HalError> {
        if self.tx.is_some() || len == 0 || len > 1280 {
            return Err(HalError::ProtocolError);
        }
        self.tx = Some(TxCursor {
            len,
            at: 0,
            started_ms: now,
            last_progress_ms: now,
            after,
        });
        Ok(())
    }

    /// Advance only the unaccepted suffix. A busy or short write keeps the
    /// complete immutable packet in the caller's buffer for the next poll.
    fn flush_tx(
        &mut self,
        sock: SocketId,
        now: u32,
        buf: &ClientBuffers,
        transport: &mut impl Transport,
        app: &mut impl Application,
    ) -> Result<bool, HalError> {
        let Some(tx) = self.tx.as_mut() else {
            return Ok(true);
        };
        if now.wrapping_sub(tx.last_progress_ms) >= TX_STALL_MS
            || now.wrapping_sub(tx.started_ms) >= TX_TOTAL_MS
        {
            return Err(HalError::Timeout);
        }
        let end = (tx.at + TX_CHUNK).min(tx.len);
        let bytes = &buf.tx[tx.at..end];
        let accepted = match transport.send(sock, bytes) {
            Ok(n) if n <= bytes.len() => n,
            Ok(_) => return Err(HalError::ProtocolError),
            Err(HalError::Busy) => 0,
            Err(e) => return Err(e),
        };
        if accepted == 0 {
            return Ok(false);
        }
        tx.last_progress_ms = now;
        tx.at += accepted;
        if tx.at != tx.len {
            return Ok(false);
        }
        let after = tx.after;
        self.tx = None;
        match after {
            AfterSend::Publish => app.published(now),
            AfterSend::Connect => {
                self.phase = Phase::WaitingConnAck {
                    sock,
                    since_ms: now,
                }
            }
            AfterSend::Subscribe => {
                self.phase = Phase::WaitingSubAck {
                    sock,
                    since_ms: now,
                }
            }
            AfterSend::Ping => {
                self.last_ping_ms = now;
                self.ping_pending_since = Some(now);
            }
        }
        Ok(true)
    }

    /// Drive one bounded iteration. Transport/packet errors close the session
    /// before being returned, and the reconnect deadline remains in force.
    pub fn poll(
        &mut self,
        now: u32,
        config: ConnectionOptions<'_>,
        buf: &mut ClientBuffers,
        transport: &mut impl Transport,
        app: &mut impl Application,
    ) -> Result<(), HalError> {
        let enabled = config.enabled && !config.host.is_empty() && config.port != 0;
        if !enabled || config.restart {
            self.close(now, buf, transport, app, enabled);
            // The next usable station snapshot/explicit restart starts a
            // fresh retry series regardless of the old broker's backoff.
            self.retry = None;
        }
        if !self.closing_done(now, transport) || !enabled {
            return Ok(());
        }

        let retry_ms = config.retry_ms;
        let result = self.drive(now, config, buf, transport, app);
        if result.is_err() {
            self.close(now, buf, transport, app, false);
            self.delay_retry(now, retry_ms);
        }
        result
    }

    fn finish_handshake(&mut self, sock: SocketId, now: u32, app: &mut impl Application) {
        self.phase = Phase::Connected { sock };
        self.retry = None;
        self.last_ping_ms = now;
        self.ping_pending_since = None;
        app.connected(now);
    }

    fn drive(
        &mut self,
        now: u32,
        mut config: ConnectionOptions<'_>,
        buf: &mut ClientBuffers,
        transport: &mut impl Transport,
        app: &mut impl Application,
    ) -> Result<(), HalError> {
        if matches!(self.phase, Phase::Disconnected) {
            if self
                .retry
                .map_or(true, |(last, delay)| now.wrapping_sub(last) >= delay)
            {
                let sock = transport.connect(config.host, config.port)?;
                buf.accum.clear();
                self.phase = Phase::ConnectingTcp {
                    sock,
                    since_ms: now,
                };
            }
            return Ok(());
        }
        let sock = self.phase.socket().ok_or(HalError::NotAttached)?;
        if !transport.connected(sock)? {
            if let Phase::ConnectingTcp { since_ms, .. } = self.phase {
                if now.wrapping_sub(since_ms) < HANDSHAKE_MS && self.tx.is_none() {
                    return Ok(());
                }
            }
            return Err(if matches!(self.phase, Phase::ConnectingTcp { .. }) {
                HalError::Timeout
            } else {
                HalError::NotAttached
            });
        }

        let mut writes = 0;
        let mut read_done = false;
        for _ in 0..(TX_WRITES_PER_POLL * 2 + 4) {
            if self.tx.is_some() {
                if writes == TX_WRITES_PER_POLL {
                    return Ok(());
                }
                writes += 1;
                if !self.flush_tx(sock, now, buf, transport, app)? {
                    return Ok(());
                }
                continue;
            }
            match self.phase {
                Phase::ConnectingTcp { .. } => {
                    let n = encode_connect(
                        config.client_id,
                        config.keep_alive_secs,
                        config.will.take(),
                        &mut buf.tx,
                    )
                    .ok_or(HalError::ProtocolError)?;
                    self.queue(now, n, AfterSend::Connect)?;
                }
                Phase::WaitingConnAck { since_ms, .. } | Phase::WaitingSubAck { since_ms, .. } => {
                    if now.wrapping_sub(since_ms) >= HANDSHAKE_MS {
                        return Err(HalError::Timeout);
                    }
                    if read_done {
                        return Ok(());
                    }
                    read_done = true;
                    let waiting_conn = matches!(self.phase, Phase::WaitingConnAck { .. });
                    Self::read_rx(sock, buf, transport)?;
                    let Some(frame) = buf
                        .accum
                        .next_frame(&mut buf.frame)
                        .map_err(|_| HalError::ProtocolError)?
                    else {
                        return Ok(());
                    };
                    if waiting_conn
                        && matches!(
                            parse_packet(frame),
                            Ok(InboundMqttPacket::ConnAck { return_code: 0 })
                        )
                    {
                        if let Some(topic) = config.subscription {
                            let n = encode_subscribe(1, topic, 0, &mut buf.tx)
                                .ok_or(HalError::ProtocolError)?;
                            self.queue(now, n, AfterSend::Subscribe)?;
                        } else {
                            self.finish_handshake(sock, now, app);
                        }
                    } else if !waiting_conn && frame == [0x90, 0x03, 0, 1, 0] {
                        // Exactly one subscription with granted QoS 0.
                        self.finish_handshake(sock, now, app);
                    } else {
                        return Err(HalError::ProtocolError);
                    }
                }
                Phase::Connected { .. } => {
                    let ping_interval = u32::from(config.keep_alive_secs) * 600;
                    let ping_timeout = u32::from(config.keep_alive_secs) * 400;
                    if let Some(sent) = self.ping_pending_since {
                        if ping_timeout != 0 && now.wrapping_sub(sent) >= ping_timeout {
                            return Err(HalError::Timeout);
                        }
                    }
                    if !read_done && app.can_receive() {
                        read_done = true;
                        Self::read_rx(sock, buf, transport)?;
                        self.process_packets(now, buf, app)?;
                    }
                    if ping_interval != 0
                        && self.ping_pending_since.is_none()
                        && now.wrapping_sub(self.last_ping_ms) >= ping_interval
                    {
                        buf.tx[..2].copy_from_slice(&encode_pingreq());
                        self.queue(now, 2, AfterSend::Ping)?;
                    } else {
                        let mut writer = PacketWriter {
                            tx: &mut buf.tx,
                            len: None,
                        };
                        app.next_publish(now, &mut writer)?;
                        match writer.len {
                            Some(n) => self.queue(now, n, AfterSend::Publish)?,
                            None => return Ok(()),
                        }
                    }
                }
                Phase::Disconnected => return Ok(()),
            }
        }
        Ok(())
    }

    fn read_rx(
        sock: SocketId,
        buf: &mut ClientBuffers,
        transport: &mut impl Transport,
    ) -> Result<(), HalError> {
        let mut chunk = [0u8; 128];
        let room = chunk.len().min(buf.accum.remaining_capacity());
        if room != 0 {
            let n = match transport.recv(sock, &mut chunk[..room]) {
                Ok(n) if n <= room => n,
                Ok(_) => return Err(HalError::ProtocolError),
                Err(HalError::Busy) => 0,
                Err(e) => return Err(e),
            };
            buf.accum
                .try_push(&chunk[..n])
                .map_err(|_| HalError::ProtocolError)?;
        }
        Ok(())
    }

    fn process_packets(
        &mut self,
        now: u32,
        buf: &mut ClientBuffers,
        app: &mut impl Application,
    ) -> Result<(), HalError> {
        for _ in 0..4 {
            if !app.can_receive() {
                break;
            }
            let Some(frame) = buf
                .accum
                .next_frame(&mut buf.frame)
                .map_err(|_| HalError::ProtocolError)?
            else {
                return Ok(());
            };
            match parse_packet(frame).map_err(|_| HalError::ProtocolError)? {
                InboundMqttPacket::Publish { topic, payload }
                    if frame[0] & 1 == 0 || app.allow_retained() =>
                {
                    app.received(now, topic, payload)
                }
                InboundMqttPacket::PingResp => self.ping_pending_since = None,
                _ => {}
            }
        }
        Ok(())
    }
}

impl Default for MqttClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
