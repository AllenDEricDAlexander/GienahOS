use core::cell::UnsafeCell;
use core::fmt::Write;

use gienah_hal::{SerialRead, SerialWrite};
#[cfg(all(feature = "shell", any(feature = "web", feature = "mqtt")))]
use gienah_kernel::delay_ms;
use gienah_kernel::port;

#[cfg(feature = "ota")]
use crate::iot::crypto::Md5;
#[cfg(feature = "web")]
use crate::iot::http::extract_cookie;
use crate::iot::json::FixedStr;
#[cfg(feature = "mqtt")]
use crate::iot::mqtt::{
    parse_packet, InboundMqttPacket, MQTT_PKT_CONNECT, MQTT_PKT_PINGREQ, MQTT_PKT_SUBSCRIBE,
};
#[cfg(all(feature = "shell", feature = "mqtt"))]
use crate::iot::{config::TOPIC_COMMANDS, mqtt::encode_publish};
#[cfg(feature = "shell")]
use crate::shell;

#[cfg(feature = "ota")]
const OTA_TEST_FIRMWARE: &[u8] =
    b"\xE9\x02\x02\x40GIENAH-OS-OTA-V2-QEMU00-TEST-IMAGE-PAYLOAD-0123456789ABCDEF\
      -PURE-RUST-RTOS-ESP8266-XTENSA-LX106-MD5-VERIFIED-END!!!!!!!!!!!!";

struct SyncCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

pub struct IotSimTelemetry {
    pub listeners: u32,
    pub mqtt_connects: u32,
    pub topic_visits: u32,
    pub topic_status: u32,
    pub topic_diagnostics: u32,
    pub topic_events: u32,
    pub topic_ack: u32,
    pub topic_wifi_scan: u32,
    pub topic_ota_progress: u32,
    pub last_ack: FixedStr<220>,
    pub last_http_resp_len: usize,
    pub last_http_status: u16,
    pub last_session_cookie: FixedStr<40>,
    pub last_csrf_token: FixedStr<40>,
    pub active_mqtt_sock: Option<u8>,
}

impl IotSimTelemetry {
    const fn new() -> Self {
        Self {
            listeners: 0,
            mqtt_connects: 0,
            topic_visits: 0,
            topic_status: 0,
            topic_diagnostics: 0,
            topic_events: 0,
            topic_ack: 0,
            topic_wifi_scan: 0,
            topic_ota_progress: 0,
            last_ack: FixedStr::new(),
            last_http_resp_len: 0,
            last_http_status: 0,
            last_session_cookie: FixedStr::new(),
            last_csrf_token: FixedStr::new(),
            active_mqtt_sock: None,
        }
    }
}

static SIM_TELEM: SyncCell<IotSimTelemetry> = SyncCell(UnsafeCell::new(IotSimTelemetry::new()));

struct PendingInject {
    buf: [u8; 640],
    len: usize,
}

static PENDING_INJECT: SyncCell<PendingInject> = SyncCell(UnsafeCell::new(PendingInject {
    buf: [0; 640],
    len: 0,
}));

/// Virtual `ESP-AT` UART device speaking real `AT+CIPMUX=1`, `AT+CWLAP`, `AT+CIPSEND`, & `+IPD`
/// to `AtNetStack`, backed by an in-process MQTT 3.1.1 broker & HTTP OTA file responder!
pub struct VirtualIotAtModem {
    rx_ring: [u8; 1024],
    rx_head: usize,
    rx_len: usize,
    cmd_line: [u8; 160],
    cmd_len: usize,
    sending_sock: Option<u8>,
    sending_rem: usize,
    sending_buf: [u8; 1024],
    sending_len: usize,
    sock_port: [u16; 4],
    station_online: bool,
    station_name: FixedStr<33>,
    ap_active: bool,
    #[cfg(feature = "web")]
    http_resp_accum: [u8; 768],
    #[cfg(feature = "web")]
    http_resp_len: usize,
    #[cfg(feature = "web")]
    http_resp_total: usize,
}

impl VirtualIotAtModem {
    pub const fn new() -> Self {
        Self {
            rx_ring: [0; 1024],
            rx_head: 0,
            rx_len: 0,
            cmd_line: [0; 160],
            cmd_len: 0,
            sending_sock: None,
            sending_rem: 0,
            sending_buf: [0; 1024],
            sending_len: 0,
            sock_port: [0; 4],
            // A factory-fresh headless image must work without a station.
            station_online: cfg!(feature = "shell") || !cfg!(feature = "qemu"),
            station_name: FixedStr::new(),
            ap_active: false,
            #[cfg(feature = "web")]
            http_resp_accum: [0; 768],
            #[cfg(feature = "web")]
            http_resp_len: 0,
            #[cfg(feature = "web")]
            http_resp_total: 0,
        }
    }

    fn push_rx(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.rx_len < self.rx_ring.len() {
                let idx = (self.rx_head + self.rx_len) % self.rx_ring.len();
                self.rx_ring[idx] = b;
                self.rx_len += 1;
            }
        }
    }

    #[cfg(any(feature = "mqtt", all(feature = "web", not(feature = "shell"))))]
    fn push_ipd(&mut self, sock: u8, payload: &[u8]) {
        let mut hdr = FixedStr::<32>::new();
        let _ = write!(hdr, "\r\n+IPD,{},{}:", sock, payload.len());
        self.push_rx(hdr.as_bytes());
        self.push_rx(payload);
    }

    fn drain_pending_inject(&mut self) {
        port::with_critical_section(|| unsafe {
            let inj = &mut *PENDING_INJECT.0.get();
            if inj.len > 0 && self.rx_len + inj.len + 16 < self.rx_ring.len() {
                self.push_rx(&inj.buf[..inj.len]);
                inj.len = 0;
            }
        });
    }

    fn on_at_command(&mut self, cmd: &str) {
        if cmd == "AT" || cmd == "ATE0" || cmd == "AT+CIPMUX=1" {
            self.push_rx(b"\r\nOK\r\n");
        } else if cmd.starts_with("AT+CWMODE=") {
            if cmd.ends_with("=1") {
                self.ap_active = false;
            }
            self.push_rx(b"\r\nOK\r\n");
        } else if cmd == "AT+CWJAP?" {
            if self.station_online {
                let mut response = FixedStr::<100>::new();
                let name = if self.station_name.as_str().is_empty() {
                    "HomeLab-2.4G"
                } else {
                    self.station_name.as_str()
                };
                let _ = write!(
                    response,
                    "\r\n+CWJAP:\"{}\",\"aa:bb:cc:11:22:33\",6,-48\r\nOK\r\n",
                    name
                );
                self.push_rx(response.as_bytes());
            } else {
                self.push_rx(b"\r\nNo AP\r\nOK\r\n");
            }
        } else if cmd == "AT+CIFSR" {
            if self.ap_active {
                self.push_rx(b"\r\n+CIFSR:APIP,\"192.168.4.1\"\r\n");
            }
            if self.station_online {
                self.push_rx(b"\r\n+CIFSR:STAIP,\"192.168.9.35\"\r\nOK\r\n");
            } else {
                self.push_rx(b"\r\n+CIFSR:STAIP,\"0.0.0.0\"\r\nOK\r\n");
            }
        } else if let Some(fields) = cmd.strip_prefix("AT+CWJAP=\"") {
            let Some((name, pass)) = fields.split_once("\",\"") else {
                self.push_rx(b"\r\nERROR\r\n");
                return;
            };
            if pass == "bad-pass\"" {
                self.station_online = false;
                self.push_rx(b"\r\n+CWJAP:2\r\nFAIL\r\n");
            } else {
                self.station_online = true;
                self.station_name.set_str(name);
                self.push_rx(b"\r\nWIFI CONNECTED\r\nWIFI GOT IP\r\nOK\r\n");
            }
        } else if cmd.starts_with("AT+CWSAP=") {
            self.ap_active = true;
            self.push_rx(b"\r\nOK\r\n");
        } else if cmd == "AT+CWQAP" {
            self.station_online = false;
            self.push_rx(b"\r\nWIFI DISCONNECT\r\nOK\r\n");
        } else if cmd == "AT+CWLAP" {
            self.push_rx(
                b"\r\n+CWLAP:(3,\"HomeLab-2.4G\",-48,\"aa:bb:cc:11:22:33\",6)\r\n\
                  +CWLAP:(4,\"IoT-Gateway\",-61,\"18:fe:34:aa:bb:01\",1)\r\n\
                  +CWLAP:(0,\"Guest-Open\",-75,\"18:fe:34:aa:bb:02\",11)\r\n\
                  OK\r\n",
            );
        } else if cmd.starts_with("AT+CIPSERVER=") {
            if cmd == "AT+CIPSERVER=1,80" {
                port::with_critical_section(|| unsafe { (*SIM_TELEM.0.get()).listeners += 1 });
            }
            self.push_rx(b"\r\nOK\r\n");
            // With no shell, the virtual peer makes one unauthenticated request
            // on its own. This adds no tasks or buffers to the firmware.
            #[cfg(all(feature = "web", not(feature = "shell")))]
            if cmd == "AT+CIPSERVER=1,80" {
                self.push_rx(b"\r\n0,CONNECT\r\n");
                self.push_ipd(
                    0,
                    b"GET /login HTTP/1.1\r\nHost: node\r\nAccept-Encoding: gzip\r\n\r\n",
                );
            }
        } else if let Some(rest) = cmd.strip_prefix("AT+CIPSTART=") {
            // Format: `<id>,"TCP","<host>",<port>`
            let mut parts = rest.split(',');
            let id = parts
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .unwrap_or(2);
            let _proto = parts.next();
            let _host = parts.next();
            let port = parts
                .next()
                .and_then(|s| s.trim().parse::<u16>().ok())
                .unwrap_or(1883);
            if id < 4 {
                self.sock_port[id] = port;
            }
            let mut msg = FixedStr::<32>::new();
            let _ = write!(msg, "\r\n{},CONNECT\r\nOK\r\n", id);
            self.push_rx(msg.as_bytes());
        } else if let Some(rest) = cmd.strip_prefix("AT+CIPSEND=") {
            if let Some((id_s, len_s)) = rest.split_once(',') {
                if let (Ok(id), Ok(n)) = (id_s.trim().parse::<u8>(), len_s.trim().parse::<usize>())
                {
                    #[cfg(feature = "web")]
                    if (id as usize) < 4 && self.sock_port[id as usize] == 0 {
                        // Inbound HTTP `:80` socket response starting
                        if self.http_resp_total == 0 {
                            self.http_resp_len = 0;
                        }
                    }
                    self.sending_sock = Some(id);
                    self.sending_rem = n;
                    self.sending_len = 0;
                    self.push_rx(b">");
                    return;
                }
            }
            self.push_rx(b"\r\nERROR\r\n");
        } else if let Some(rest) = cmd.strip_prefix("AT+CIPCLOSE=") {
            if let Ok(id) = rest.trim().parse::<usize>() {
                if id < 4 {
                    #[cfg(feature = "web")]
                    if self.sock_port[id] == 0 && self.http_resp_total > 0 {
                        self.finalize_captured_http_response();
                    }
                    self.sock_port[id] = 0;
                }
                let mut msg = FixedStr::<32>::new();
                let _ = write!(msg, "\r\n{},CLOSED\r\nOK\r\n", id);
                self.push_rx(msg.as_bytes());
            } else {
                self.push_rx(b"\r\nOK\r\n");
            }
        } else if !cmd.is_empty() {
            self.push_rx(b"\r\nOK\r\n");
        }
    }

    #[inline(never)]
    fn on_cipsend_complete(&mut self, sock: u8) {
        self.push_rx(b"\r\nSEND OK\r\n");
        let len = self.sending_len;
        let _ = len;
        let port = if (sock as usize) < 4 {
            self.sock_port[sock as usize]
        } else {
            0
        };

        if port == 1883 {
            #[cfg(feature = "mqtt")]
            self.handle_virtual_mqtt_broker(sock, len);
        } else if port == 8080 {
            #[cfg(feature = "ota")]
            self.handle_virtual_ota_http_server(sock, len);
        } else {
            #[cfg(feature = "web")]
            {
                // Capture HTTP `:80` response headers & byte count emitted by `iot_http`!
                let space = self
                    .http_resp_accum
                    .len()
                    .saturating_sub(self.http_resp_len);
                let copy_n = len.min(space);
                if copy_n > 0 {
                    for i in 0..copy_n {
                        self.http_resp_accum[self.http_resp_len + i] = self.sending_buf[i];
                    }
                    self.http_resp_len += copy_n;
                }
                self.http_resp_total += len;
            }
        }
    }

    #[cfg(feature = "web")]
    fn finalize_captured_http_response(&mut self) {
        let hdr_slice = &self.http_resp_accum[..self.http_resp_len];
        let total_bytes = self.http_resp_total;
        self.http_resp_total = 0;

        let hdr_end =
            crate::iot::http::find_subslice(hdr_slice, b"\r\n\r\n").unwrap_or(hdr_slice.len());
        let Ok(hdr_str) = core::str::from_utf8(&hdr_slice[..hdr_end]) else {
            return;
        };
        let mut lines = hdr_str.split("\r\n");
        let status_code = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);

        #[cfg(not(feature = "shell"))]
        {
            let body_len = hdr_str
                .split("\r\n")
                .find_map(|s| s.strip_prefix("Content-Length: ")?.parse::<usize>().ok());
            let complete = hdr_str.contains("Content-Encoding: gzip")
                && body_len
                    .is_some_and(|n| n > 0 && Some(n) == total_bytes.checked_sub(hdr_end + 4));
            crate::kinfo!(
                "[sim] GET /login status={} complete={}",
                status_code,
                complete
            );
        }

        port::with_critical_section(|| unsafe {
            let t = &mut *SIM_TELEM.0.get();
            t.last_http_status = status_code;
            t.last_http_resp_len = total_bytes;
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if k.eq_ignore_ascii_case("Set-Cookie") {
                        if let Some(sess) = extract_cookie(v, "ESPSESSID") {
                            if !sess.is_empty() {
                                t.last_session_cookie.set_str(sess);
                            }
                        }
                    } else if k.eq_ignore_ascii_case("X-CSRF-Token") && !v.is_empty() {
                        t.last_csrf_token.set_str(v);
                    }
                }
            }
        });
    }

    #[inline(never)]
    #[cfg(feature = "mqtt")]
    fn handle_virtual_mqtt_broker(&mut self, sock: u8, total_len: usize) {
        let mut replies = [0u8; 16];
        let mut rep_len = 0usize;
        let mut pos = 0usize;
        while pos + 2 <= total_len {
            let bytes = &self.sending_buf[pos..total_len];
            let pkt_type = bytes[0] & 0xF0;
            let Ok(Some((rem_len, var_n))) = crate::iot::mqtt::decode_remaining_len(&bytes[1..])
            else {
                break;
            };
            let frame_len = 1 + var_n + rem_len;
            if bytes.len() < frame_len {
                break;
            }
            let frame = &bytes[..frame_len];
            pos += frame_len;

            match pkt_type {
                MQTT_PKT_CONNECT => {
                    port::with_critical_section(|| unsafe {
                        let t = &mut *SIM_TELEM.0.get();
                        t.mqtt_connects += 1;
                        t.active_mqtt_sock = Some(sock);
                    });
                    if rep_len + 4 <= replies.len() {
                        replies[rep_len..rep_len + 4].copy_from_slice(&[0x20, 0x02, 0x00, 0x00]);
                        rep_len += 4;
                    }
                }
                b if b == (MQTT_PKT_SUBSCRIBE & 0xF0) => {
                    if rep_len + 5 <= replies.len() {
                        replies[rep_len..rep_len + 5]
                            .copy_from_slice(&[0x90, 0x03, 0x00, 0x01, 0x00]);
                        rep_len += 5;
                    }
                }
                MQTT_PKT_PINGREQ => {
                    if rep_len + 2 <= replies.len() {
                        replies[rep_len..rep_len + 2].copy_from_slice(&[0xD0, 0x00]);
                        rep_len += 2;
                    }
                }
                0x30 => {
                    if let Ok(InboundMqttPacket::Publish { topic, payload }) = parse_packet(frame) {
                        port::with_critical_section(|| unsafe {
                            let t = &mut *SIM_TELEM.0.get();
                            if topic.ends_with("/visits") {
                                t.topic_visits += 1;
                            } else if topic.ends_with("/status") {
                                t.topic_status += 1;
                            } else if topic.ends_with("/diagnostics") {
                                t.topic_diagnostics += 1;
                            } else if topic.ends_with("/events") {
                                t.topic_events += 1;
                            } else if topic.ends_with("/ack") {
                                t.topic_ack += 1;
                                if let Ok(s) = core::str::from_utf8(payload) {
                                    t.last_ack.set_str(s);
                                }
                            } else if topic.ends_with("/wifi-scan") {
                                t.topic_wifi_scan += 1;
                            } else if topic.ends_with("/ota/progress") {
                                t.topic_ota_progress += 1;
                            }
                        });
                    }
                }
                _ => {}
            }
        }
        if rep_len > 0 {
            self.push_ipd(sock, &replies[..rep_len]);
        }
    }

    #[inline(never)]
    #[cfg(feature = "ota")]
    fn handle_virtual_ota_http_server(&mut self, sock: u8, total_len: usize) {
        if total_len < 4 || &self.sending_buf[..4] != b"GET " {
            return;
        }
        let mut md5 = Md5::new();
        md5.update(OTA_TEST_FIRMWARE);
        let md5_hex = md5.finalize_hex();
        let md5_s = core::str::from_utf8(&md5_hex).unwrap_or("");

        let mut hdr = FixedStr::<192>::new();
        let _ = write!(
            hdr,
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nx-MD5: {}\r\nConnection: close\r\n\r\n",
            OTA_TEST_FIRMWARE.len(),
            md5_s
        );
        let total_ipd = hdr.as_bytes().len() + OTA_TEST_FIRMWARE.len();
        let mut ipd_prefix = FixedStr::<32>::new();
        let _ = write!(ipd_prefix, "\r\n+IPD,{},{}:", sock, total_ipd);
        self.push_rx(ipd_prefix.as_bytes());
        self.push_rx(hdr.as_bytes());
        self.push_rx(OTA_TEST_FIRMWARE);

        let mut close_msg = FixedStr::<24>::new();
        let _ = write!(close_msg, "\r\n{},CLOSED\r\n", sock);
        self.push_rx(close_msg.as_bytes());
        if (sock as usize) < 4 {
            self.sock_port[sock as usize] = 0;
        }
    }
}

impl Default for VirtualIotAtModem {
    fn default() -> Self {
        Self::new()
    }
}

impl SerialWrite for VirtualIotAtModem {
    fn write_byte(&mut self, byte: u8) {
        if !super::SIM_WIFI_ATTACHED.load(core::sync::atomic::Ordering::Relaxed) {
            return;
        }
        if let Some(sock) = self.sending_sock {
            if self.sending_len < self.sending_buf.len() {
                self.sending_buf[self.sending_len] = byte;
                self.sending_len += 1;
            }
            if self.sending_rem <= 1 {
                self.sending_sock = None;
                self.sending_rem = 0;
                self.on_cipsend_complete(sock);
            } else {
                self.sending_rem -= 1;
            }
            return;
        }

        if byte == b'\r' {
            return;
        }
        if byte == b'\n' {
            let len = self.cmd_len;
            self.cmd_len = 0;
            let mut local = [0u8; 160];
            local[..len].copy_from_slice(&self.cmd_line[..len]);
            if let Ok(s) = core::str::from_utf8(&local[..len]) {
                self.on_at_command(s.trim());
            }
            return;
        }
        if self.cmd_len < self.cmd_line.len() {
            self.cmd_line[self.cmd_len] = byte;
            self.cmd_len += 1;
        }
    }

    fn flush(&mut self) {}
}

impl SerialRead for VirtualIotAtModem {
    fn try_read_byte(&mut self) -> Option<u8> {
        if !super::SIM_WIFI_ATTACHED.load(core::sync::atomic::Ordering::Relaxed) {
            self.rx_len = 0;
            return None;
        }
        self.drain_pending_inject();
        if self.rx_len == 0 {
            return None;
        }
        let b = self.rx_ring[self.rx_head];
        self.rx_head = (self.rx_head + 1) % self.rx_ring.len();
        self.rx_len -= 1;
        Some(b)
    }
}

#[inline(never)]
#[cfg(all(feature = "shell", feature = "web"))]
fn send_sim_http_req(raw_http: &str) -> (u16, usize) {
    port::with_critical_section(|| unsafe {
        let t = &mut *SIM_TELEM.0.get();
        t.last_http_status = 0;
        t.last_http_resp_len = 0;
    });

    for _ in 0..40 {
        let queued = port::with_critical_section(|| unsafe {
            let inj = &mut *PENDING_INJECT.0.get();
            if inj.len == 0 {
                let mut hdr = FixedStr::<40>::new();
                let _ = write!(hdr, "\r\n0,CONNECT\r\n+IPD,0,{}:", raw_http.len());
                let hl = hdr.as_bytes().len();
                let total = hl + raw_http.len();
                if total <= inj.buf.len() {
                    inj.buf[..hl].copy_from_slice(hdr.as_bytes());
                    inj.buf[hl..total].copy_from_slice(raw_http.as_bytes());
                    inj.len = total;
                }
                true
            } else {
                false
            }
        });
        if queued {
            break;
        }
        delay_ms(10);
    }
    let _ = crate::device::with_net(|n| n.poll());

    for _ in 0..80 {
        delay_ms(20);
        let _ = crate::device::with_net(|n| n.poll());
        let (st, ln) = port::with_critical_section(|| unsafe {
            let t = &*SIM_TELEM.0.get();
            (t.last_http_status, t.last_http_resp_len)
        });
        if st != 0 {
            return (st, ln);
        }
    }
    (0, 0)
}

#[inline(never)]
#[cfg(all(feature = "shell", feature = "mqtt"))]
fn inject_mqtt_command_json(json_cmd: &str) -> bool {
    let Some(sock) =
        port::with_critical_section(|| unsafe { (*SIM_TELEM.0.get()).active_mqtt_sock })
    else {
        return false;
    };
    for _ in 0..40 {
        let res = port::with_critical_section(|| unsafe {
            let inj = &mut *PENDING_INJECT.0.get();
            if inj.len != 0 {
                return None;
            }
            let mut pkt = [0u8; 256];
            let Some(pkt_len) =
                encode_publish(TOPIC_COMMANDS, json_cmd.as_bytes(), false, &mut pkt)
            else {
                return Some(false);
            };
            let mut hdr = FixedStr::<32>::new();
            let _ = write!(hdr, "\r\n+IPD,{},{}:", sock, pkt_len);
            let hl = hdr.as_bytes().len();
            if hl + pkt_len <= inj.buf.len() {
                inj.buf[..hl].copy_from_slice(hdr.as_bytes());
                inj.buf[hl..hl + pkt_len].copy_from_slice(&pkt[..pkt_len]);
                inj.len = hl + pkt_len;
                Some(true)
            } else {
                Some(false)
            }
        });
        if let Some(ok) = res {
            let _ = crate::device::with_net(|n| n.poll());
            return ok;
        }
        delay_ms(10);
    }
    false
}

#[inline(never)]
#[cfg(feature = "shell")]
fn cmd_sim_iot(args: &str, out: &mut dyn Write) {
    let sub = args.trim();
    match sub {
        "counts" => {
            let (listeners, connects) = port::with_critical_section(|| unsafe {
                let t = &*SIM_TELEM.0.get();
                (t.listeners, t.mqtt_connects)
            });
            let _ = writeln!(out, "AT listen80={} MQTT connects={}", listeners, connects);
        }
        #[cfg(feature = "web")]
        "wifi-bad" | "wifi-good" => {
            let (sess, csrf) = port::with_critical_section(|| unsafe {
                let t = &*SIM_TELEM.0.get();
                (t.last_session_cookie, t.last_csrf_token)
            });
            let body = if sub == "wifi-bad" {
                "ssid=Test+LAN&password=bad-pass"
            } else {
                "ssid=Test+LAN&password=valid-pass"
            };
            let mut request = FixedStr::<384>::new();
            let _ = write!(request, "POST /api/wifi HTTP/1.1\r\nHost: node\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}", sess.as_str(),csrf.as_str(),body.len(),body);
            let (status, _) = send_sim_http_req(request.as_str());
            let _ = writeln!(out, "Wi-Fi configuration status={}", status);
        }
        #[cfg(feature = "web")]
        "web-flow" => {
            let mut req = FixedStr::<384>::new();

            // 1. Login with default admin / 123456
            let b1 = "username=admin&password=123456";
            let _ = write!(
                req,
                "POST /api/login HTTP/1.1\r\nHost: 192.168.9.35\r\nContent-Length: {}\r\n\r\n{}",
                b1.len(),
                b1
            );
            let (s1, _) = send_sim_http_req(req.as_str());

            let (sess, csrf) = port::with_critical_section(|| unsafe {
                let t = &*SIM_TELEM.0.get();
                (t.last_session_cookie, t.last_csrf_token)
            });

            // 2. First-login mandatory password change -> `GienahRust2026`
            req.clear();
            let b2 = "old=123456&newpass=GienahRust2026&confirm=GienahRust2026";
            let _ = write!(
                req,
                "POST /api/password HTTP/1.1\r\nHost: 192.168.9.35\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
                sess.as_str(),
                csrf.as_str(),
                b2.len(),
                b2
            );
            let (s2, _) = send_sim_http_req(req.as_str());

            // 3. Configure Spring Boot MQTT Broker `192.168.9.10:1883` over Web REST API!
            req.clear();
            let b3 = "host=192.168.9.10&port=1883";
            let _ = write!(
                req,
                "POST /api/mqtt HTTP/1.1\r\nHost: 192.168.9.35\r\nCookie: ESPSESSID={}\r\nX-CSRF-Token: {}\r\nContent-Length: {}\r\n\r\n{}",
                sess.as_str(),
                csrf.as_str(),
                b3.len(),
                b3
            );
            let (s3, _) = send_sim_http_req(req.as_str());

            // Give `iot_mqtt` 160ms to complete TCP connect + MQTT CONNECT/CONNACK/SUBSCRIBE + birth messages
            delay_ms(160);

            // 4. Visit `GET /` with `Accept-Encoding: gzip` -> increments visit counter, streams IROM Gzip UI, & publishes MQTT visit!
            req.clear();
            let _ = write!(
                req,
                "GET / HTTP/1.1\r\nHost: 192.168.9.35\r\nAccept-Encoding: gzip\r\nCookie: ESPSESSID={}\r\n\r\n",
                sess.as_str()
            );
            let (s4, dash_bytes) = send_sim_http_req(req.as_str());
            delay_ms(80);

            let _ = writeln!(
                out,
                "IoT Web Flow: login={} pwd={} mqtt_cfg={} dash={}({}B gzip)",
                s1, s2, s3, s4, dash_bytes
            );
        }
        #[cfg(feature = "mqtt")]
        "mqtt-ops" => {
            // Inject real binary MQTT `PUBLISH` commands on `iot/devices/esp8266-001/commands`:
            // 1) LED -> BREATHE, 2) WIFI_SCAN, 3) SELF_TEST, 4) OTA (128B MD5-verified HTTP firmware!)
            let _ = inject_mqtt_command_json(
                "{\"commandId\":\"cmd-led-1\",\"type\":\"LED\",\"action\":\"BREATHE\",\"intervalMs\":25}",
            );
            delay_ms(80);
            let _ =
                inject_mqtt_command_json("{\"commandId\":\"cmd-scan-2\",\"type\":\"WIFI_SCAN\"}");
            delay_ms(100);
            let _ =
                inject_mqtt_command_json("{\"commandId\":\"cmd-self-3\",\"type\":\"SELF_TEST\"}");
            delay_ms(80);
            #[cfg(feature = "ota")]
            let _ = inject_mqtt_command_json(
                "{\"commandId\":\"cmd-ota-4\",\"type\":\"OTA\",\"version\":\"2.1.0\",\"url\":\"http://192.168.9.10:8080/fw.bin\",\"size\":128}",
            );
            // Allow streaming OTA HTTP download + MD5 check + 350ms reboot handoff
            delay_ms(600);

            port::with_critical_section(|| unsafe {
                let t = &*SIM_TELEM.0.get();
                let _ = writeln!(
                    out,
                    "IoT MQTT Broker Rx: connects={} visits={} status={} diag={} events={} ack={} scan={} ota_prog={}",
                    t.mqtt_connects,
                    t.topic_visits,
                    t.topic_status,
                    t.topic_diagnostics,
                    t.topic_events,
                    t.topic_ack,
                    t.topic_wifi_scan,
                    t.topic_ota_progress
                );
            });
        }
        _ => {
            let _ = writeln!(
                out,
                "Usage: sim-iot <counts | web-flow | wifi-bad | wifi-good | mqtt-ops>"
            );
        }
    }
}

#[cfg(feature = "shell")]
pub fn register_qemu_iot_command() {
    let _ = shell::register_command(
        "sim-iot",
        "Run QEMU end-to-end HTTP/MQTT/OTA IoT verification (web-flow / mqtt-ops)",
        cmd_sim_iot,
    );
}
