//! Full Multi-Socket `ESP-AT` Wi-Fi & TCP/IP Network Stack (`AtNetStack<S>`).
//!
//! Implements [`gienah_hal::NetStack`] in 100% pure bare-metal Rust (`no_std`, zero C blobs) over
//! any [`SerialPort`] (`UART` or `SoftUart`) connected to an external `ESP-AT` Wi-Fi co-processor:
//! - Multi-connection mode (`AT+CIPMUX=1`, 4 concurrent TCP sockets: inbound HTTP `:80` + outbound MQTT `:1883` + OTA `:8080`)
//! - Station association (`AT+CWJAP`), SoftAP provisioning portal (`AT+CWSAP`), & auto-resume of pre-saved Wi-Fi (`AT+CWJAP?` + `AT+CIFSR`)
//! - Surrounding 2.4 GHz AP scan parser (`AT+CWLAP` -> [`WifiApInfo`])
//! - Streaming `+IPD,<id>,<len>:<bytes>` demultiplexer into per-socket ring buffers

use core::fmt::{self, Write};
use gienah_hal::{
    HalError, NetStack, SerialPort, SocketId, WifiApInfo, WifiEncryption, WifiStationStatus,
    MAX_NET_SOCKETS,
};

const SOCK_RX_CAP: usize = 512;
const LINE_ACCUM_CAP: usize = 160;

#[derive(Clone, Copy)]
struct SocketSlot {
    connected: bool,
    inbound_pending_accept: bool,
    is_outbound: bool,
    rx_buf: [u8; SOCK_RX_CAP],
    rx_head: usize,
    rx_len: usize,
}

impl SocketSlot {
    const fn new() -> Self {
        Self {
            connected: false,
            inbound_pending_accept: false,
            is_outbound: false,
            rx_buf: [0; SOCK_RX_CAP],
            rx_head: 0,
            rx_len: 0,
        }
    }

    fn push_byte(&mut self, b: u8) {
        if self.rx_len < SOCK_RX_CAP {
            let idx = (self.rx_head + self.rx_len) % SOCK_RX_CAP;
            self.rx_buf[idx] = b;
            self.rx_len += 1;
        }
    }

    fn pop_bytes(&mut self, out: &mut [u8]) -> usize {
        let n = out.len().min(self.rx_len);
        for dst in out.iter_mut().take(n) {
            *dst = self.rx_buf[self.rx_head];
            self.rx_head = (self.rx_head + 1) % SOCK_RX_CAP;
            self.rx_len -= 1;
        }
        n
    }

    fn reset(&mut self) {
        self.connected = false;
        self.inbound_pending_accept = false;
        self.is_outbound = false;
        self.rx_head = 0;
        self.rx_len = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RxParseState {
    Line,
    IpdHeader { sock: u8, len: usize },
    IpdBody { sock: u8, remaining: usize },
}

pub struct ScanCollector<'a> {
    pub out: &'a mut [WifiApInfo],
    pub stored: usize,
    pub total_found: usize,
}

impl<'a> ScanCollector<'a> {
    #[inline(never)]
    fn record_line(&mut self, line: &str) {
        let Some(ap) = parse_cwlap_line(line) else {
            return;
        };
        self.total_found += 1;
        if self.stored < self.out.len() {
            self.out[self.stored] = ap;
            self.stored += 1;
        } else if !self.out.is_empty() {
            let mut weakest = 0usize;
            for i in 1..self.stored {
                if self.out[i].rssi < self.out[weakest].rssi {
                    weakest = i;
                }
            }
            if ap.rssi > self.out[weakest].rssi {
                self.out[weakest] = ap;
            }
        }
    }
}

struct CmdBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> CmdBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl<const N: usize> fmt::Write for CmdBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < N {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

pub struct AtNetStack<S> {
    uart: S,
    poll_budget: u32,
    station: WifiStationStatus,
    listening_port: Option<u16>,
    sockets: [SocketSlot; MAX_NET_SOCKETS],
    parse_state: RxParseState,
    line_buf: [u8; LINE_ACCUM_CAP],
    line_len: usize,
    last_ok: bool,
    last_err: bool,
    got_send_prompt: bool,
    got_send_ok: bool,
}

impl<S: SerialPort> AtNetStack<S> {
    pub const fn new(uart: S, poll_budget: u32) -> Self {
        Self {
            uart,
            poll_budget,
            station: WifiStationStatus::disconnected(),
            listening_port: None,
            sockets: [SocketSlot::new(); MAX_NET_SOCKETS],
            parse_state: RxParseState::Line,
            line_buf: [0; LINE_ACCUM_CAP],
            line_len: 0,
            last_ok: false,
            last_err: false,
            got_send_prompt: false,
            got_send_ok: false,
        }
    }

    pub fn uart_mut(&mut self) -> &mut S {
        &mut self.uart
    }

    fn clear_cmd_flags(&mut self) {
        self.last_ok = false;
        self.last_err = false;
        self.got_send_prompt = false;
        self.got_send_ok = false;
    }

    fn write_raw(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.uart.write_byte(b);
        }
        self.uart.flush();
    }

    fn feed_rx_byte(&mut self, b: u8, collector: &mut Option<&mut ScanCollector<'_>>) {
        match self.parse_state {
            RxParseState::IpdBody { sock, remaining } => {
                if (sock as usize) < MAX_NET_SOCKETS {
                    self.sockets[sock as usize].push_byte(b);
                    if !self.sockets[sock as usize].connected {
                        self.sockets[sock as usize].connected = true;
                        if !self.sockets[sock as usize].is_outbound {
                            self.sockets[sock as usize].inbound_pending_accept = true;
                        }
                    }
                }
                if remaining <= 1 {
                    self.parse_state = RxParseState::Line;
                } else {
                    self.parse_state = RxParseState::IpdBody {
                        sock,
                        remaining: remaining - 1,
                    };
                }
            }
            RxParseState::IpdHeader { sock, len } => {
                if b.is_ascii_digit() {
                    let next_len = len.saturating_mul(10).saturating_add((b - b'0') as usize);
                    self.parse_state = RxParseState::IpdHeader {
                        sock,
                        len: next_len,
                    };
                } else if b == b':' {
                    if len == 0 {
                        self.parse_state = RxParseState::Line;
                    } else {
                        self.parse_state = RxParseState::IpdBody {
                            sock,
                            remaining: len,
                        };
                    }
                } else {
                    self.parse_state = RxParseState::Line;
                }
            }
            RxParseState::Line => {
                if b == b'>' && self.line_len == 0 {
                    self.got_send_prompt = true;
                    return;
                }
                if b == b'\r' {
                    return;
                }
                if b == b'\n' {
                    if self.line_len > 0 {
                        let len = self.line_len;
                        self.line_len = 0;
                        self.dispatch_line_buf(len, collector);
                    }
                    return;
                }
                if self.line_len < LINE_ACCUM_CAP {
                    self.line_buf[self.line_len] = b;
                    self.line_len += 1;
                }
                // Detect `+IPD,<id>,` prefix immediately because `+IPD` frames do NOT end with `\n` before `:`!
                if self.line_len >= 7 && &self.line_buf[..5] == b"+IPD," && b == b',' {
                    let id_slice = &self.line_buf[5..self.line_len - 1];
                    if let Ok(id_str) = core::str::from_utf8(id_slice) {
                        if let Ok(sock) = id_str.parse::<u8>() {
                            self.line_len = 0;
                            self.parse_state = RxParseState::IpdHeader { sock, len: 0 };
                        }
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn dispatch_line_buf(
        &mut self,
        len: usize,
        collector: &mut Option<&mut ScanCollector<'_>>,
    ) {
        let mut local_copy = [0u8; LINE_ACCUM_CAP];
        local_copy[..len].copy_from_slice(&self.line_buf[..len]);
        let Ok(raw_line) = core::str::from_utf8(&local_copy[..len]) else {
            return;
        };
        let line = raw_line.trim();
        if line.is_empty() {
            return;
        }
        if let Some(sc) = collector.as_mut() {
            sc.record_line(line);
        }
        match line {
            "OK" => self.last_ok = true,
            "SEND OK" => {
                self.got_send_ok = true;
                self.last_ok = true;
            }
            "ERROR" | "FAIL" | "SEND FAIL" => self.last_err = true,
            _ => {
                if let Some(id_s) = line.strip_suffix(",CONNECT") {
                    if let Ok(id) = id_s.trim().parse::<usize>() {
                        if id < MAX_NET_SOCKETS {
                            self.sockets[id].connected = true;
                            if !self.sockets[id].is_outbound {
                                self.sockets[id].inbound_pending_accept = true;
                            }
                        }
                    }
                } else if let Some(id_s) = line
                    .strip_suffix(",CLOSED")
                    .or_else(|| line.strip_suffix(",CONNECT FAIL"))
                {
                    if let Ok(id) = id_s.trim().parse::<usize>() {
                        if id < MAX_NET_SOCKETS {
                            // Keep `is_outbound` intact until owner calls `tcp_close()` so `tcp_accept()`
                            // never steals unread `Connection: close` HTTP response bytes from an outbound client!
                            self.sockets[id].connected = false;
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("+CIFSR:STAIP,\"") {
                    if let Some(end_q) = rest.find('"') {
                        if let Some(ip) = parse_ipv4(&rest[..end_q]) {
                            self.station.ip = ip;
                            if ip != [0, 0, 0, 0] {
                                self.station.connected = true;
                            }
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("+CWJAP:\"") {
                    self.parse_cwjap_query(rest);
                }
            }
        }
    }

    fn parse_cwjap_query(&mut self, rest: &str) {
        // Format: `<ssid>","<bssid>",<channel>,<rssi>`
        let Some(q_end) = rest.find('"') else {
            return;
        };
        let ssid_b = rest[..q_end].as_bytes();
        let sl = ssid_b.len().min(self.station.ssid.len());
        self.station.ssid = [0; 32];
        self.station.ssid[..sl].copy_from_slice(&ssid_b[..sl]);
        self.station.ssid_len = sl as u8;

        let tail = &rest[q_end + 1..];
        let mut parts = tail.split(',');
        let _empty = parts.next();
        let _bssid = parts.next();
        if let Some(ch_s) = parts.next() {
            if let Ok(ch) = ch_s.trim().parse::<u8>() {
                self.station.channel = ch;
            }
        }
        if let Some(rssi_s) = parts.next() {
            if let Ok(r) = rssi_s.trim().parse::<i16>() {
                self.station.rssi = r.clamp(-127, 0) as i8;
            }
        }
        self.station.connected = true;
    }

    fn pump_rx_budget(&mut self, budget: u32, mut collector: Option<&mut ScanCollector<'_>>) {
        for _ in 0..budget {
            match self.uart.try_read_byte() {
                Some(b) => {
                    self.feed_rx_byte(b, &mut collector);
                    if self.last_ok || self.last_err {
                        // Drain trailing '\n' if immediately buffered
                        while let Some(nb) = self.uart.try_read_byte() {
                            self.feed_rx_byte(nb, &mut collector);
                        }
                        break;
                    }
                }
                None => core::hint::spin_loop(),
            }
        }
    }

    fn exec_at(&mut self, cmd: &[u8], mult: u32) -> bool {
        let _ = self.poll();
        self.clear_cmd_flags();
        self.write_raw(cmd);
        self.write_raw(b"\r\n");
        let budget = self.poll_budget.saturating_mul(mult).max(64);
        self.pump_rx_budget(budget, None);
        self.last_ok && !self.last_err
    }
}

pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in s.trim().split('.') {
        if count >= 4 {
            return None;
        }
        out[count] = part.parse::<u8>().ok()?;
        count += 1;
    }
    if count == 4 {
        Some(out)
    } else {
        None
    }
}

/// Parse an ESP-AT `+CWLAP:(<ecn>,"<ssid>",<rssi>,"<bssid>",<channel>...)` line into [`WifiApInfo`].
pub fn parse_cwlap_line(line: &str) -> Option<WifiApInfo> {
    let inner = line
        .strip_prefix("+CWLAP:(")
        .or_else(|| line.strip_prefix("+CWLAP:"))?;
    let inner = inner.strip_suffix(')').unwrap_or(inner);

    let comma1 = inner.find(',')?;
    let ecn = inner[..comma1].trim().parse::<u8>().ok()?;
    let after_ecn = inner[comma1 + 1..].trim_start();
    let after_q1 = after_ecn.strip_prefix('"')?;
    let q2 = after_q1.find('"')?;
    let ssid = &after_q1[..q2];

    let after_ssid = after_q1[q2 + 1..].trim_start().strip_prefix(',')?;
    let comma3 = after_ssid.find(',')?;
    let rssi = after_ssid[..comma3].trim().parse::<i16>().ok()?.clamp(-127, 0) as i8;

    let after_rssi = after_ssid[comma3 + 1..].trim_start();
    let after_bq1 = after_rssi.strip_prefix('"')?;
    let bq2 = after_bq1.find('"')?;
    let bssid = &after_bq1[..bq2];

    let mut channel = 1u8;
    if let Some(ch_part) = after_bq1[bq2 + 1..].trim_start().strip_prefix(',') {
        let ch_tok = ch_part.split(',').next().unwrap_or("1").trim();
        if let Ok(ch) = ch_tok.parse::<u8>() {
            channel = ch;
        }
    }

    Some(WifiApInfo::from_parts(
        ssid,
        bssid,
        rssi,
        channel,
        WifiEncryption::from_at_ecn(ecn),
    ))
}

impl<S: SerialPort> NetStack for AtNetStack<S> {
    fn driver_name(&self) -> &'static str {
        "esp-at-netstack(mux4)"
    }

    fn probe(&mut self) -> bool {
        if !self.exec_at(b"AT", 2) {
            self.station = WifiStationStatus::disconnected();
            return false;
        }
        let _ = self.exec_at(b"ATE0", 2);
        let _ = self.exec_at(b"AT+CWMODE=1", 2);
        let _ = self.exec_at(b"AT+CIPMUX=1", 2);
        // Check if the external AT co-processor already reconnected to saved home Wi-Fi!
        let _ = self.exec_at(b"AT+CWJAP?", 3);
        let _ = self.exec_at(b"AT+CIFSR", 3);
        true
    }

    fn poll(&mut self) -> Result<(), HalError> {
        let mut cap = 1024usize;
        let mut no_collector: Option<&mut ScanCollector<'_>> = None;
        while cap > 0 {
            match self.uart.try_read_byte() {
                Some(b) => {
                    self.feed_rx_byte(b, &mut no_collector);
                    cap -= 1;
                }
                None => break,
            }
        }
        Ok(())
    }

    fn station_status(&self) -> WifiStationStatus {
        self.station
    }

    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
        let _ = self.exec_at(b"AT+CWMODE=1", 2);
        let mut cmd = CmdBuf::<144>::new();
        let _ = write!(cmd, "AT+CWJAP=\"{}\",\"{}\"", ssid, password);
        if !self.exec_at(cmd.as_bytes(), 16) {
            self.station = WifiStationStatus::disconnected();
            return Err(HalError::Timeout);
        }
        let sb = ssid.as_bytes();
        let sl = sb.len().min(self.station.ssid.len());
        self.station.ssid = [0; 32];
        self.station.ssid[..sl].copy_from_slice(&sb[..sl]);
        self.station.ssid_len = sl as u8;
        self.station.connected = true;
        if self.station.ip == [0, 0, 0, 0] {
            self.station.ip = [192, 168, 4, 2];
        }
        if self.station.channel == 0 {
            self.station.channel = 6;
            self.station.rssi = -54;
        }
        let _ = self.exec_at(b"AT+CIFSR", 4);
        let _ = self.exec_at(b"AT+CWJAP?", 4);
        let _ = self.exec_at(b"AT+CIPMUX=1", 2);
        if let Some(port) = self.listening_port {
            let _ = self.tcp_listen(port);
        }
        Ok(self.station.ip)
    }

    fn start_config_portal(
        &mut self,
        ap_ssid: &str,
        ap_password: &str,
    ) -> Result<[u8; 4], HalError> {
        let _ = self.exec_at(b"AT+CWMODE=3", 2);
        let mut cmd = CmdBuf::<128>::new();
        let _ = write!(cmd, "AT+CWSAP=\"{}\",\"{}\",1,3", ap_ssid, ap_password);
        if !self.exec_at(cmd.as_bytes(), 6) {
            return Err(HalError::ProtocolError);
        }
        let _ = self.exec_at(b"AT+CIPMUX=1", 2);
        let portal_ip = [192, 168, 4, 1];
        self.station.ip = portal_ip;
        Ok(portal_ip)
    }

    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        let _ = self.exec_at(b"AT+CWQAP", 3);
        self.station = WifiStationStatus::disconnected();
        Ok(())
    }

    fn scan_networks(&mut self, out: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        let _ = self.poll();
        self.clear_cmd_flags();
        self.write_raw(b"AT+CWLAP\r\n");

        let budget = self.poll_budget.saturating_mul(20).max(256);
        let mut collector = ScanCollector {
            out,
            stored: 0,
            total_found: 0,
        };
        self.pump_rx_budget(budget, Some(&mut collector));
        let stored = collector.stored;
        let total_found = collector.total_found;

        if self.last_err {
            return Err(HalError::ProtocolError);
        }
        // Sort stored APs descending by RSSI (`wifi_probe.h` contract)
        for i in 0..stored {
            for j in (i + 1)..stored {
                if collector.out[j].rssi > collector.out[i].rssi {
                    collector.out.swap(i, j);
                }
            }
        }
        Ok((stored, total_found))
    }

    fn tcp_listen(&mut self, port: u16) -> Result<(), HalError> {
        let _ = self.exec_at(b"AT+CIPMUX=1", 2);
        let mut cmd = CmdBuf::<48>::new();
        let _ = write!(cmd, "AT+CIPSERVER=1,{}", port);
        if self.exec_at(cmd.as_bytes(), 4) {
            self.listening_port = Some(port);
            Ok(())
        } else {
            Err(HalError::ProtocolError)
        }
    }

    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        self.poll()?;
        for id in 0..MAX_NET_SOCKETS {
            if !self.sockets[id].is_outbound
                && (self.sockets[id].inbound_pending_accept || self.sockets[id].rx_len > 0)
            {
                self.sockets[id].inbound_pending_accept = false;
                self.sockets[id].connected = true;
                return Ok(Some(id as SocketId));
            }
        }
        Ok(None)
    }

    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        self.poll()?;
        // Prefer slots 2..4 for outbound connections so slots 0..1 stay free for inbound HTTP `:80`!
        let slot = (2..MAX_NET_SOCKETS)
            .chain(0..2)
            .find(|&i| !self.sockets[i].connected && self.sockets[i].rx_len == 0)
            .ok_or(HalError::Unsupported)?;

        self.sockets[slot].reset();
        self.sockets[slot].is_outbound = true;

        let mut cmd = CmdBuf::<96>::new();
        let _ = write!(cmd, "AT+CIPSTART={},\"TCP\",\"{}\",{}", slot, host, port);
        if self.exec_at(cmd.as_bytes(), 10) {
            self.sockets[slot].connected = true;
            Ok(slot as SocketId)
        } else {
            self.sockets[slot].reset();
            Err(HalError::Timeout)
        }
    }

    fn tcp_is_connected(&mut self, sock: SocketId) -> bool {
        let _ = self.poll();
        let idx = sock as usize;
        idx < MAX_NET_SOCKETS && (self.sockets[idx].connected || self.sockets[idx].rx_len > 0)
    }

    fn tcp_send(&mut self, sock: SocketId, data: &[u8]) -> Result<usize, HalError> {
        let idx = sock as usize;
        if idx >= MAX_NET_SOCKETS || !self.sockets[idx].connected {
            return Err(HalError::NotAttached);
        }
        if data.is_empty() {
            return Ok(0);
        }

        let mut sent = 0usize;
        while sent < data.len() {
            let chunk = &data[sent..(sent + 1024).min(data.len())];
            self.clear_cmd_flags();
            let mut cmd = CmdBuf::<40>::new();
            let _ = write!(cmd, "AT+CIPSEND={},{}", idx, chunk.len());
            self.write_raw(cmd.as_bytes());
            self.write_raw(b"\r\n");

            // Wait for `>` prompt while pumping any interleaved `+IPD` bytes
            let budget = self.poll_budget.saturating_mul(6).max(64);
            let mut no_collector: Option<&mut ScanCollector<'_>> = None;
            for _ in 0..budget {
                if self.got_send_prompt || self.last_err {
                    break;
                }
                if let Some(b) = self.uart.try_read_byte() {
                    self.feed_rx_byte(b, &mut no_collector);
                } else {
                    core::hint::spin_loop();
                }
            }
            if self.last_err || !self.got_send_prompt {
                return Err(HalError::Timeout);
            }

            self.got_send_ok = false;
            self.last_ok = false;
            self.last_err = false;
            self.write_raw(chunk);
            self.pump_rx_budget(budget, None);
            if self.last_err || !(self.got_send_ok || self.last_ok) {
                return Err(HalError::ProtocolError);
            }
            sent += chunk.len();
        }
        Ok(sent)
    }

    fn tcp_recv(&mut self, sock: SocketId, buf: &mut [u8]) -> Result<usize, HalError> {
        self.poll()?;
        let idx = sock as usize;
        if idx >= MAX_NET_SOCKETS {
            return Err(HalError::InvalidChannel);
        }
        Ok(self.sockets[idx].pop_bytes(buf))
    }

    fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError> {
        let idx = sock as usize;
        if idx >= MAX_NET_SOCKETS {
            return Err(HalError::InvalidChannel);
        }
        if self.sockets[idx].connected {
            let mut cmd = CmdBuf::<32>::new();
            let _ = write!(cmd, "AT+CIPCLOSE={}", idx);
            let _ = self.exec_at(cmd.as_bytes(), 3);
        }
        self.sockets[idx].reset();
        Ok(())
    }
}
