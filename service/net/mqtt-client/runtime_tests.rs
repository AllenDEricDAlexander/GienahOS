extern crate std;

use super::*;
use crate::mqtt::decode_remaining_len;
use std::vec::Vec;

#[derive(Default)]
struct FakeTransport {
    live: bool,
    attempts: u32,
    closes: u32,
    sends: u32,
    stall: bool,
    reject_subscription: bool,
    ping_reply: bool,
    tx: Vec<u8>,
    rx: Vec<u8>,
    packets: Vec<Vec<u8>>,
}

impl FakeTransport {
    fn inject(&mut self, topic: &str, payload: &[u8]) {
        let mut packet = [0; 128];
        let len = encode_publish(topic, payload, false, &mut packet).unwrap();
        self.rx.extend_from_slice(&packet[..len]);
    }
}

impl Transport for FakeTransport {
    fn connect(&mut self, _: &str, _: u16) -> Result<SocketId, HalError> {
        assert!(!self.live);
        self.live = true;
        self.attempts += 1;
        self.tx.clear();
        self.rx.clear();
        Ok(7)
    }
    fn connected(&mut self, sock: SocketId) -> Result<bool, HalError> {
        assert_eq!(sock, 7);
        Ok(self.live)
    }
    fn send(&mut self, sock: SocketId, bytes: &[u8]) -> Result<usize, HalError> {
        assert_eq!(sock, 7);
        assert!(self.live);
        self.sends += 1;
        if self.stall || self.sends % 4 == 2 {
            return Err(HalError::Busy);
        }
        if self.sends % 4 == 3 {
            return Ok(0);
        }
        let n = bytes.len().min(11);
        self.tx.extend_from_slice(&bytes[..n]);
        loop {
            if self.tx.len() < 2 {
                break;
            }
            let Some((remaining, var_len)) = decode_remaining_len(&self.tx[1..]).unwrap() else {
                break;
            };
            let len = 1 + var_len + remaining;
            if self.tx.len() < len {
                break;
            }
            let packet: Vec<u8> = self.tx.drain(..len).collect();
            match packet[0] {
                0x10 => self.rx.extend_from_slice(&[0x20, 2, 0, 0]),
                0x82 => {
                    let granted = if self.reject_subscription { 0x80 } else { 0 };
                    self.rx.extend_from_slice(&[0x90, 3, 0, 1, granted]);
                }
                0xc0 if self.ping_reply => self.rx.extend_from_slice(&[0xd0, 0]),
                _ => {}
            }
            self.packets.push(packet);
        }
        Ok(n)
    }
    fn recv(&mut self, sock: SocketId, bytes: &mut [u8]) -> Result<usize, HalError> {
        assert_eq!(sock, 7);
        let n = bytes.len().min(self.rx.len()).min(3);
        bytes[..n].copy_from_slice(&self.rx[..n]);
        self.rx.drain(..n);
        Ok(n)
    }
    fn close(&mut self, sock: SocketId) -> Result<(), HalError> {
        assert_eq!(sock, 7);
        self.live = false;
        self.tx.clear();
        self.rx.clear();
        self.closes += 1;
        Ok(())
    }
}

#[derive(Default)]
struct TestApp {
    connected: u32,
    disconnected: u32,
    received: u32,
    published: u32,
    pending: bool,
    reply_in_flight: bool,
    live_only: bool,
}
impl Application for TestApp {
    fn connected(&mut self, _: u32) {
        self.connected += 1;
    }
    fn disconnected(&mut self) {
        self.disconnected += 1;
        self.pending = false;
        self.reply_in_flight = false;
    }
    fn can_receive(&self) -> bool {
        !self.reply_in_flight
    }
    fn allow_retained(&self) -> bool {
        !self.live_only
    }
    fn received(&mut self, _: u32, topic: &str, payload: &[u8]) {
        assert_eq!(topic, "custom/command");
        assert_eq!(payload, b"request");
        self.received += 1;
        self.pending = true;
        self.reply_in_flight = true;
    }
    fn next_publish(&mut self, _: u32, writer: &mut PacketWriter<'_>) -> Result<(), HalError> {
        if self.pending {
            writer.publish("custom/result", b"response", false)?;
            assert_eq!(
                writer.publish("custom/unexpected", b"duplicate", false),
                Err(HalError::Busy)
            );
            self.pending = false;
        }
        Ok(())
    }
    fn published(&mut self, _: u32) {
        self.published += 1;
        self.reply_in_flight = false;
    }
}

fn options(subscription: Option<&str>, keep_alive_secs: u16) -> ConnectionOptions<'_> {
    ConnectionOptions {
        enabled: true,
        restart: false,
        host: "custom.host",
        port: 1883,
        client_id: "independent-client",
        subscription,
        will: Some(MqttWill {
            topic: "custom/offline",
            payload: b"gone",
            qos: 0,
            retain: false,
        }),
        keep_alive_secs,
        retry_ms: 5_000,
    }
}

#[test]
fn skipping_a_retained_command_still_delivers_the_next_live_message() {
    for live_only in [true, false] {
        let mut client = MqttClient::new();
        let mut buf = ClientBuffers::new();
        let mut network = FakeTransport::default();
        let mut app = TestApp {
            live_only,
            ..TestApp::default()
        };
        for step in 0..300 {
            if step == 150 {
                assert!(client.is_connected());
                network.inject("custom/command", b"request");
                network.rx[0] |= 1; // RETAIN
                network.inject("custom/command", b"request");
            }
            client
                .poll(
                    step * 10,
                    options(Some("custom/command"), 0),
                    &mut buf,
                    &mut network,
                    &mut app,
                )
                .unwrap();
        }
        let expected = if live_only { 1 } else { 2 };
        assert_eq!((app.received, app.published), (expected, expected));
        assert_eq!(network.attempts, 1);
    }
}

#[test]
fn application_topics_and_transport_backpressure_are_independent() {
    let mut client = MqttClient::new();
    let mut buf = ClientBuffers::new();
    let mut network = FakeTransport::default();
    let mut app = TestApp::default();

    for step in 0..200 {
        client
            .poll(
                step * 10,
                options(Some("custom/command"), 0),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
    }
    assert!(client.is_connected());
    assert_eq!((app.connected, network.attempts), (1, 1));
    assert!(network.packets[0]
        .windows(b"independent-client".len())
        .any(|w| w == b"independent-client"));
    assert!(network.packets[0]
        .windows(b"custom/offline".len())
        .any(|w| w == b"custom/offline"));
    assert!(network.packets[1]
        .windows(b"custom/command".len())
        .any(|w| w == b"custom/command"));

    network.inject("custom/command", b"request");
    network.inject("custom/command", b"request");
    for step in 200..500 {
        client
            .poll(
                step * 10,
                options(Some("custom/command"), 0),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
    }
    assert_eq!((app.received, app.published), (2, 2));
    let mut replies = 0;
    for frame in &network.packets {
        if let Ok(InboundMqttPacket::Publish { topic, payload }) = parse_packet(frame) {
            assert_eq!((topic, payload), ("custom/result", &b"response"[..]));
            replies += 1;
        }
    }
    assert_eq!(replies, 2);
    assert_eq!(network.attempts, 1);

    network.inject("custom/command", b"request");
    for step in 500..550 {
        client
            .poll(
                step * 10,
                options(Some("custom/command"), 0),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
        if app.received == 3 {
            network.stall = true;
            break;
        }
    }
    assert_eq!(app.received, 3);
    let mut timed_out = false;
    for step in 550..900 {
        let result = client.poll(
            step * 10,
            options(Some("custom/command"), 0),
            &mut buf,
            &mut network,
            &mut app,
        );
        if result == Err(HalError::Timeout) {
            timed_out = true;
            break;
        }
        result.unwrap();
    }
    assert!(timed_out);
    assert_eq!((app.received, app.published, app.disconnected), (3, 2, 1));
    assert!(!client.is_connected());
    assert_eq!(network.closes, 1);
}

#[test]
fn subscription_rejection_has_a_retry_deadline_and_no_false_connection() {
    let mut client = MqttClient::new();
    let mut buf = ClientBuffers::new();
    let mut network = FakeTransport {
        reject_subscription: true,
        ..FakeTransport::default()
    };
    let mut app = TestApp::default();
    let mut rejected = false;
    for step in 0..250 {
        match client.poll(
            step * 10,
            options(Some("custom/command"), 20),
            &mut buf,
            &mut network,
            &mut app,
        ) {
            Err(HalError::ProtocolError) => rejected = true,
            Ok(()) => {}
            err => panic!("unexpected result {:?}", err),
        }
    }
    assert!(rejected);
    assert_eq!(
        (
            network.attempts,
            network.closes,
            app.connected,
            app.disconnected
        ),
        (1, 1, 0, 1)
    );
    network.reject_subscription = false;
    for step in 250..500 {
        client
            .poll(
                step * 10,
                options(Some("custom/command"), 20),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
    }
    assert_eq!(network.attempts, 1);
    for step in 500..700 {
        client
            .poll(
                step * 10,
                options(Some("custom/command"), 20),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
    }
    assert_eq!((network.attempts, app.connected), (2, 1));
    assert!(client.is_connected());
}

#[test]
fn publish_only_client_finishes_connack_and_keeps_alive() {
    let mut client = MqttClient::new();
    let mut buf = ClientBuffers::new();
    let mut network = FakeTransport::default();
    let mut app = TestApp::default();
    for step in 0..200 {
        client
            .poll(
                step * 10,
                options(None, 20),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
    }
    assert!(client.is_connected());
    assert_eq!(network.packets.len(), 1); // CONNECT only, no subscription.
    for step in 1202..1400 {
        client
            .poll(
                step * 10,
                options(None, 20),
                &mut buf,
                &mut network,
                &mut app,
            )
            .unwrap();
        if network.packets.iter().any(|p| p == &[0xc0, 0]) {
            break;
        }
    }
    assert!(network.packets.iter().any(|p| p == &[0xc0, 0]));
    assert_eq!(
        client.poll(23_000, options(None, 20), &mut buf, &mut network, &mut app),
        Err(HalError::Timeout)
    );
    assert_eq!(network.closes, 1);
}
