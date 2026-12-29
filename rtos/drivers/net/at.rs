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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Free,
    Incoming,
    IncomingClosed,
    Opening,
    Owned,
    OwnedClosed,
    // The modem has reused the ID while the previous owner still holds it.
    Reused,
    // A failed open/close may leave a live modem link with no caller.
    Orphan,
}

#[derive(Clone, Copy)]
struct SocketSlot {
    link: Link,
    outbound: bool,
    overflow: bool,
    rx_buf: [u8; SOCK_RX_CAP],
    rx_head: usize,
    rx_len: usize,
}

impl SocketSlot {
    const fn new() -> Self {
        Self {
            link: Link::Free,
            outbound: false,
            overflow: false,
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
        } else {
            // Never deliver a silently truncated TCP stream to a protocol.
            self.overflow = true;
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
        self.link = Link::Free;
        self.outbound = false;
        self.overflow = false;
        self.rx_head = 0;
        self.rx_len = 0;
    }

    fn connected(&mut self) {
        self.link = match self.link {
            Link::Free | Link::IncomingClosed => {
                self.reset();
                Link::Incoming
            }
            Link::Opening => Link::Owned,
            Link::OwnedClosed => Link::Reused,
            link => link,
        };
    }

    fn closed(&mut self) {
        self.link = match self.link {
            Link::Incoming if self.rx_len > 0 || self.overflow => Link::IncomingClosed,
            Link::Incoming | Link::Opening | Link::Orphan => {
                self.reset();
                Link::Free
            }
            Link::Owned | Link::Reused => Link::OwnedClosed,
            link => link,
        };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    Command,
    Prompt,
    Send,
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
        let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
        self.buf
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

fn valid_field(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len())
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\' | ','))
}

pub struct AtNetStack<S> {
    uart: S,
    poll_budget: u32,
    station: WifiStationStatus,
    ap_ip: [u8; 4],
    refresh_station: bool,
    next_ip_query: u32,
    mux_ready: bool,
    sockets: [SocketSlot; MAX_NET_SOCKETS],
    parse_state: RxParseState,
    line_buf: [u8; LINE_ACCUM_CAP],
    line_len: usize,
    last_ok: bool,
    last_err: bool,
    got_send_prompt: bool,
    got_send_ok: bool,
    invalid_link: bool,
    already_connected: bool,
    unfinished: Option<Reply>,
    line_overflow: bool,
}

impl<S: SerialPort> AtNetStack<S> {
    pub const fn new(uart: S, poll_budget: u32) -> Self {
        Self {
            uart,
            poll_budget,
            station: WifiStationStatus::disconnected(),
            ap_ip: [0; 4],
            refresh_station: false,
            next_ip_query: 0,
            mux_ready: false,
            sockets: [SocketSlot::new(); MAX_NET_SOCKETS],
            parse_state: RxParseState::Line,
            line_buf: [0; LINE_ACCUM_CAP],
            line_len: 0,
            last_ok: false,
            last_err: false,
            got_send_prompt: false,
            got_send_ok: false,
            invalid_link: false,
            already_connected: false,
            unfinished: None,
            line_overflow: false,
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
        self.invalid_link = false;
        self.already_connected = false;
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
                    let slot = &mut self.sockets[sock as usize];
                    slot.connected();
                    if matches!(slot.link, Link::Owned | Link::Incoming) {
                        slot.push_byte(b);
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
                    if self.line_len > 0 && !self.line_overflow {
                        let len = self.line_len;
                        self.line_len = 0;
                        self.dispatch_line_buf(len, collector);
                    }
                    self.line_len = 0;
                    self.line_overflow = false;
                    return;
                }
                if self.line_len < LINE_ACCUM_CAP {
                    self.line_buf[self.line_len] = b;
                    self.line_len += 1;
                } else {
                    self.line_overflow = true;
                }
                // Detect `+IPD,<id>,` prefix immediately because `+IPD` frames do NOT end with `\n` before `:`!
                if !self.line_overflow
                    && self.line_len >= 7
                    && &self.line_buf[..5] == b"+IPD,"
                    && b == b','
                {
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
    fn dispatch_line_buf(&mut self, len: usize, collector: &mut Option<&mut ScanCollector<'_>>) {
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
            "SEND OK" => self.got_send_ok = true,
            "ERROR" | "FAIL" | "SEND FAIL" => self.last_err = true,
            "link is not valid" => self.invalid_link = true,
            "ALREADY CONNECTED" => self.already_connected = true,
            "WIFI DISCONNECT" => self.station_disconnected(),
            "WIFI CONNECTED" | "WIFI GOT IP" => {
                self.station.ip = [0; 4];
                self.station.connected = false;
                self.refresh_station = true;
                self.next_ip_query = gienah_kernel::scheduler::tick_count();
            }
            "ready" => {
                self.ap_ip = [0; 4];
                self.station_disconnected();
                self.mux_ready = false;
                self.unfinished = None;
                self.last_err = true;
            }
            "No AP" => self.station_disconnected(),
            _ => {
                if let Some(id_s) = line.strip_suffix(",CONNECT") {
                    if let Ok(id) = id_s.trim().parse::<usize>() {
                        if id < MAX_NET_SOCKETS {
                            self.sockets[id].connected();
                        }
                    }
                } else if let Some(id_s) = line
                    .strip_suffix(",CLOSED")
                    .or_else(|| line.strip_suffix(",CONNECT FAIL"))
                {
                    if let Ok(id) = id_s.trim().parse::<usize>() {
                        if id < MAX_NET_SOCKETS {
                            self.sockets[id].closed();
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("+CIFSR:STAIP,\"") {
                    if let Some(ip) = rest.strip_suffix('"').and_then(parse_ipv4) {
                        self.station.ip = ip;
                        self.station.connected = ip != [0; 4];
                        if self.station.connected {
                            self.refresh_station = false;
                        }
                    }
                } else if let Some(rest) = line.strip_prefix("+CIFSR:APIP,\"") {
                    if let Some(ip) = rest.strip_suffix('"').and_then(parse_ipv4) {
                        self.ap_ip = ip;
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
        let ssid_b = &rest.as_bytes()[..q_end];
        if ssid_b.is_empty() || ssid_b.len() > self.station.ssid.len() {
            return;
        }
        let sl = ssid_b.len();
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
    }

    fn station_disconnected(&mut self) {
        self.station = WifiStationStatus::disconnected();
        self.refresh_station = false;
        for slot in &mut self.sockets {
            if slot.outbound || self.ap_ip == [0; 4] {
                slot.closed();
            }
        }
    }

    fn reply_complete(&self, reply: Reply) -> bool {
        self.last_err
            || match reply {
                Reply::Command => self.last_ok,
                Reply::Prompt => self.got_send_prompt,
                Reply::Send => self.got_send_ok,
            }
    }

    // All UART draining is bounded. Late responses to timed-out commands
    // are consumed before another command can claim their terminal result.
    fn drain_rx(&mut self) {
        for _ in 0..1024 {
            let Some(b) = self.uart.try_read_byte() else {
                break;
            };
            self.feed_rx_byte(b, &mut None);
        }
        if let Some(reply) = self.unfinished {
            // A late prompt leaves the modem in raw data mode. Do not send
            // command bytes as TCP data; await an error or modem reset.
            if self.last_err || (reply != Reply::Prompt && self.reply_complete(reply)) {
                self.unfinished = None;
            }
        }
    }

    fn prepare_command(&mut self) -> Result<(), HalError> {
        self.drain_rx();
        if self.unfinished.is_some() {
            return Err(HalError::Busy);
        }
        self.clear_cmd_flags();
        Ok(())
    }

    fn wait_reply(
        &mut self,
        reply: Reply,
        seconds: u32,
        mut collector: Option<&mut ScanCollector<'_>>,
    ) -> Result<(), HalError> {
        // A physical UART may need seconds to associate or scan. Its
        // wrapping counter also works before the scheduler starts. A
        // simulated UART without a clock uses reproducible poll budgets.
        let clock = self
            .uart
            .rx_clock()
            .filter(|(_, rate)| *rate != 0)
            .map(|(start, rate)| {
                (
                    start,
                    rate.saturating_mul(seconds.saturating_mul(1000))
                        .min(u32::MAX / 2),
                )
            });
        let mut budget = self.poll_budget.saturating_mul(seconds).max(64);
        loop {
            if self.reply_complete(reply) {
                return if self.last_err {
                    Err(HalError::ProtocolError)
                } else {
                    Ok(())
                };
            }
            let timed_out = if let Some((start, timeout)) = clock {
                self.uart
                    .rx_clock()
                    .map_or(true, |(now, _)| now.wrapping_sub(start) >= timeout)
            } else {
                budget == 0
            };
            if timed_out {
                self.unfinished = Some(reply);
                return Err(HalError::Timeout);
            }
            budget = budget.saturating_sub(1);
            match self.uart.try_read_byte() {
                Some(b) => self.feed_rx_byte(b, &mut collector),
                None => core::hint::spin_loop(),
            }
        }
    }

    fn exec_at(&mut self, cmd: &[u8], seconds: u32) -> Result<(), HalError> {
        self.prepare_command()?;
        self.write_raw(cmd);
        self.write_raw(b"\r\n");
        self.wait_reply(Reply::Command, seconds, None)
    }

    fn ensure_mux(&mut self) -> Result<(), HalError> {
        if !self.mux_ready {
            self.exec_at(b"AT+CIPMUX=1", 1)?;
            self.mux_ready = true;
        }
        Ok(())
    }

    fn query_ip(&mut self) -> Result<(), HalError> {
        let pending = self.refresh_station;
        self.station.ip = [0; 4];
        self.station.connected = false;
        self.ap_ip = [0; 4];
        let result = self.exec_at(b"AT+CIFSR", 1);
        if result.is_err() {
            self.station.ip = [0; 4];
            self.station.connected = false;
            self.ap_ip = [0; 4];
            self.refresh_station |= pending;
        }
        self.next_ip_query = gienah_kernel::scheduler::tick_count().wrapping_add(1000);
        result
    }

    fn close_link(&mut self, idx: usize) -> Result<(), HalError> {
        if matches!(
            self.sockets[idx].link,
            Link::Free | Link::OwnedClosed | Link::IncomingClosed
        ) {
            self.sockets[idx].reset();
            return Ok(());
        }
        let mut cmd = CmdBuf::<32>::new();
        write!(cmd, "AT+CIPCLOSE={}", idx).map_err(|_| HalError::InvalidChannel)?;
        let result = self.exec_at(cmd.as_bytes(), 1);
        if result.is_ok()
            || (result == Err(HalError::ProtocolError) && self.invalid_link)
            || matches!(self.sockets[idx].link, Link::Free | Link::OwnedClosed)
        {
            self.sockets[idx].reset();
            Ok(())
        } else {
            self.sockets[idx].reset();
            self.sockets[idx].link = Link::Orphan;
            result
        }
    }
}

pub use gienah_hal::parse_ipv4;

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
    let rssi = after_ssid[..comma3]
        .trim()
        .parse::<i16>()
        .ok()?
        .clamp(-127, 0) as i8;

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
        if self.exec_at(b"AT", 1).is_err() {
            self.ap_ip = [0; 4];
            self.station_disconnected();
            return false;
        }
        let _ = self.exec_at(b"ATE0", 1);
        if self.exec_at(b"AT+CWMODE=1", 1).is_err() || self.ensure_mux().is_err() {
            return false;
        }
        self.station = WifiStationStatus::disconnected();
        let _ = self.exec_at(b"AT+CWJAP?", 1);
        let _ = self.query_ip();
        true
    }

    fn poll(&mut self) -> Result<(), HalError> {
        self.drain_rx();
        if self.unfinished.is_none() {
            let now = gienah_kernel::scheduler::tick_count();
            if self.refresh_station
                && now.wrapping_sub(self.next_ip_query) as i32 >= 0
                && self.query_ip().is_ok()
                && self.station.connected
            {
                let _ = self.exec_at(b"AT+CWJAP?", 1);
            }
            if self.unfinished.is_none() {
                if let Some(idx) = self
                    .sockets
                    .iter()
                    .position(|slot| slot.link == Link::Orphan)
                {
                    let _ = self.close_link(idx);
                }
            }
        }
        Ok(())
    }

    fn station_status(&self) -> WifiStationStatus {
        self.station
    }

    fn connect_ap(&mut self, ssid: &str, password: &str) -> Result<[u8; 4], HalError> {
        if !valid_field(ssid, 1, 32) || !valid_field(password, 0, 64) {
            return Err(HalError::InvalidChannel);
        }
        let mut cmd = CmdBuf::<144>::new();
        write!(cmd, "AT+CWJAP=\"{}\",\"{}\"", ssid, password)
            .map_err(|_| HalError::InvalidChannel)?;
        self.exec_at(b"AT+CWMODE=1", 1)?;
        self.ap_ip = [0; 4];
        self.ensure_mux()?;
        self.station = WifiStationStatus::disconnected();
        self.refresh_station = false;
        if let Err(error) = self.exec_at(cmd.as_bytes(), 7) {
            self.station = WifiStationStatus::disconnected();
            return Err(error);
        }
        self.station.ssid[..ssid.len()].copy_from_slice(ssid.as_bytes());
        self.station.ssid_len = ssid.len() as u8;
        self.refresh_station = true;
        // Association may have completed before DHCP. Return the actual
        // assigned address, or zero while awaiting a later IP notification.
        if self.query_ip().is_ok()
            && self.station.connected
            && self.exec_at(b"AT+CWJAP?", 1).is_ok()
            && self.station.ssid_str() != ssid
        {
            self.station = WifiStationStatus::disconnected();
            self.refresh_station = false;
            return Err(HalError::ProtocolError);
        }
        Ok(self.station.ip)
    }

    fn start_config_portal(
        &mut self,
        ap_ssid: &str,
        ap_password: &str,
    ) -> Result<[u8; 4], HalError> {
        if !valid_field(ap_ssid, 1, 32)
            || !valid_field(ap_password, 0, 64)
            || (!ap_password.is_empty() && ap_password.len() < 8)
        {
            return Err(HalError::InvalidChannel);
        }
        let mut cmd = CmdBuf::<128>::new();
        let encryption = if ap_password.is_empty() { 0 } else { 3 };
        write!(
            cmd,
            "AT+CWSAP=\"{}\",\"{}\",1,{}",
            ap_ssid, ap_password, encryption
        )
        .map_err(|_| HalError::InvalidChannel)?;
        self.exec_at(b"AT+CWMODE=3", 1)?;
        self.ensure_mux()?;
        self.exec_at(cmd.as_bytes(), 2)?;
        self.query_ip()?;
        if self.ap_ip == [0; 4] {
            return Err(HalError::ProtocolError);
        }
        Ok(self.ap_ip)
    }

    fn disconnect_ap(&mut self) -> Result<(), HalError> {
        self.exec_at(b"AT+CWQAP", 2)?;
        self.station_disconnected();
        Ok(())
    }

    /// ESP-AT supports disabling persisted auto-connect and disconnecting.
    /// Its command interface does not guarantee erasure of saved NVS keys.
    /// The product owns its local Wi-Fi credentials separately.
    fn clear_wifi_credentials(&mut self) -> Result<(), HalError> {
        self.exec_at(b"AT+CWAUTOCONN=0", 1)?;
        self.disconnect_ap()
    }

    fn scan_networks(&mut self, out: &mut [WifiApInfo]) -> Result<(usize, usize), HalError> {
        self.prepare_command()?;
        self.write_raw(b"AT+CWLAP\r\n");

        let mut collector = ScanCollector {
            out,
            stored: 0,
            total_found: 0,
        };
        self.wait_reply(Reply::Command, 7, Some(&mut collector))?;
        let stored = collector.stored;
        let total_found = collector.total_found;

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
        if port == 0 {
            return Err(HalError::InvalidChannel);
        }
        self.ensure_mux()?;
        let mut cmd = CmdBuf::<48>::new();
        write!(cmd, "AT+CIPSERVER=1,{}", port).map_err(|_| HalError::InvalidChannel)?;
        self.exec_at(cmd.as_bytes(), 2)
    }

    fn tcp_accept(&mut self) -> Result<Option<SocketId>, HalError> {
        self.poll()?;
        for (id, slot) in self.sockets.iter_mut().enumerate() {
            if matches!(slot.link, Link::Incoming | Link::IncomingClosed) {
                slot.link = if slot.link == Link::Incoming {
                    Link::Owned
                } else {
                    Link::OwnedClosed
                };
                return Ok(Some(id as SocketId));
            }
        }
        Ok(None)
    }

    fn tcp_connect(&mut self, host: &str, port: u16) -> Result<SocketId, HalError> {
        if !valid_field(host, 1, 64) || port == 0 {
            return Err(HalError::InvalidChannel);
        }
        self.poll()?;
        self.ensure_mux()?;
        // Prefer slots 2..4 for outbound connections so slots 0..1 stay free for inbound HTTP `:80`!
        let slot = (2..MAX_NET_SOCKETS)
            .chain(0..2)
            .find(|&i| self.sockets[i].link == Link::Free)
            .ok_or(HalError::NoCapacity)?;

        let mut cmd = CmdBuf::<96>::new();
        write!(cmd, "AT+CIPSTART={},\"TCP\",\"{}\",{}", slot, host, port)
            .map_err(|_| HalError::InvalidChannel)?;
        // Reserve before sending; CONNECT/+IPD may arrive before the OK.
        self.sockets[slot].link = Link::Opening;
        self.sockets[slot].outbound = true;
        let result = self.exec_at(cmd.as_bytes(), 6);
        if result.is_ok() && matches!(self.sockets[slot].link, Link::Owned | Link::OwnedClosed) {
            return Ok(slot as SocketId);
        }
        let known_closed = matches!(self.sockets[slot].link, Link::OwnedClosed | Link::Free)
            || (self.sockets[slot].link == Link::Opening
                && result == Err(HalError::ProtocolError)
                && !self.already_connected)
            || result == Err(HalError::Busy);
        self.sockets[slot].reset();
        if !known_closed {
            self.sockets[slot].link = Link::Orphan;
        }
        Err(result.err().unwrap_or(HalError::ProtocolError))
    }

    fn tcp_is_connected(&mut self, sock: SocketId) -> bool {
        let _ = self.poll();
        let idx = sock as usize;
        self.sockets.get(idx).is_some_and(|slot| {
            matches!(slot.link, Link::Owned | Link::Incoming | Link::Orphan)
                || slot.rx_len > 0
                || slot.overflow
        })
    }

    fn tcp_send(&mut self, sock: SocketId, data: &[u8]) -> Result<usize, HalError> {
        let idx = sock as usize;
        self.poll()?;
        if idx >= MAX_NET_SOCKETS || self.sockets[idx].link != Link::Owned {
            return Err(HalError::NotAttached);
        }
        if data.is_empty() {
            return Ok(0);
        }

        // One bounded modem transaction per call. Callers can resume on a
        // successful short write without waiting through several deadlines.
        let chunk = &data[..data.len().min(1024)];
        self.prepare_command()?;
        if self.sockets[idx].link != Link::Owned {
            return Err(HalError::NotAttached);
        }
        let mut cmd = CmdBuf::<40>::new();
        write!(cmd, "AT+CIPSEND={},{}", idx, chunk.len()).map_err(|_| HalError::InvalidChannel)?;
        self.write_raw(cmd.as_bytes());
        self.write_raw(b"\r\n");
        self.wait_reply(Reply::Prompt, 2, None)?;
        self.got_send_ok = false;
        self.last_ok = false;
        self.last_err = false;
        self.write_raw(chunk);
        self.wait_reply(Reply::Send, 3, None)?;
        Ok(chunk.len())
    }

    fn tcp_recv(&mut self, sock: SocketId, buf: &mut [u8]) -> Result<usize, HalError> {
        self.poll()?;
        let idx = sock as usize;
        if idx >= MAX_NET_SOCKETS {
            return Err(HalError::InvalidChannel);
        }
        let slot = &mut self.sockets[idx];
        if slot.overflow {
            return Err(HalError::ProtocolError);
        }
        Ok(slot.pop_bytes(buf))
    }

    fn tcp_close(&mut self, sock: SocketId) -> Result<(), HalError> {
        let idx = sock as usize;
        if idx >= MAX_NET_SOCKETS {
            return Err(HalError::InvalidChannel);
        }
        self.drain_rx();
        self.close_link(idx)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use self::std::{collections::VecDeque, vec::Vec};
    use super::*;
    use gienah_hal::{SerialRead, SerialWrite};

    struct Exchange {
        tx: Vec<u8>,
        reply: Vec<u8>,
        delay: u32,
    }

    #[derive(Default)]
    struct MockUart {
        script: VecDeque<Exchange>,
        received: VecDeque<u8>,
        pos: usize,
        delay: u32,
        clock: Option<u32>,
    }

    impl MockUart {
        fn expect(&mut self, tx: &str, reply: &str) {
            self.expect_delayed(tx, reply, 0);
        }

        fn expect_delayed(&mut self, tx: &str, reply: &str, delay: u32) {
            self.script.push_back(Exchange {
                tx: tx.as_bytes().to_vec(),
                reply: reply.as_bytes().to_vec(),
                delay,
            });
        }

        fn inject(&mut self, bytes: &[u8]) {
            self.received.extend(bytes.iter().copied());
        }

        fn done(&self) {
            assert!(self.script.is_empty(), "expected further UART transmission");
        }
    }

    impl SerialWrite for MockUart {
        fn write_byte(&mut self, byte: u8) {
            let exchange = self.script.front().expect("unexpected UART transmission");
            assert_eq!(byte, exchange.tx[self.pos], "transmit byte {}", self.pos);
            self.pos += 1;
            if self.pos == exchange.tx.len() {
                let exchange = self.script.pop_front().unwrap();
                self.pos = 0;
                self.delay = exchange.delay;
                self.received.extend(exchange.reply);
            }
        }
        fn flush(&mut self) {}
    }

    impl SerialRead for MockUart {
        fn try_read_byte(&mut self) -> Option<u8> {
            if let Some(clock) = &mut self.clock {
                *clock = clock.wrapping_add(1);
            }
            if self.delay != 0 {
                self.delay -= 1;
                None
            } else {
                self.received.pop_front()
            }
        }
        fn rx_clock(&self) -> Option<(u32, u32)> {
            self.clock.map(|ticks| (ticks, 1))
        }
    }

    const OK: &str = "\r\nOK\r\n";
    const ERROR: &str = "\r\nERROR\r\n";

    #[test]
    fn invalid_wifi_and_host_fields_never_write_to_uart() {
        let mut net = AtNetStack::new(MockUart::default(), 128);
        for bad in [
            "",
            "a\r\nAT+RST",
            "a\"b",
            "a\\b",
            "a,b",
            "a\0b",
            "a\u{85}b",
            "123456789012345678901234567890123",
        ] {
            assert_eq!(
                net.connect_ap(bad, "password"),
                Err(HalError::InvalidChannel)
            );
            assert_eq!(
                net.start_config_portal(bad, "password"),
                Err(HalError::InvalidChannel)
            );
        }
        for bad in ["a\r\n", "a\"b", "a\\b", "a,b", "a\0b", "a\u{85}b"] {
            assert_eq!(net.connect_ap("Home", bad), Err(HalError::InvalidChannel));
            assert_eq!(
                net.start_config_portal("Portal", bad),
                Err(HalError::InvalidChannel)
            );
            assert_eq!(net.tcp_connect(bad, 80), Err(HalError::InvalidChannel));
        }
        let oversized = "x".repeat(65);
        assert_eq!(
            net.connect_ap("Home", &oversized),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            net.start_config_portal("Portal", "short"),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            net.tcp_connect(&oversized, 80),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(net.tcp_connect("host", 0), Err(HalError::InvalidChannel));
        assert_eq!(net.tcp_listen(0), Err(HalError::InvalidChannel));
        net.uart_mut().done();
    }

    #[test]
    fn station_and_portal_report_only_observed_addresses() {
        let mut uart = MockUart::default();
        uart.expect("AT+CWMODE=1\r\n", OK);
        uart.expect("AT+CIPMUX=1\r\n", OK);
        uart.expect("AT+CWJAP=\"咖啡\",\"\"\r\n", "\r\nWIFI CONNECTED\r\nOK\r\n");
        uart.expect("AT+CIFSR\r\n", "+CIFSR:STAIP,\"0.0.0.0\"\r\nOK\r\n");
        uart.expect("AT+CIFSR\r\n", "+CIFSR:STAIP,\"10.2.3.4\"\r\nOK\r\n");
        uart.expect(
            "AT+CWJAP?\r\n",
            "+CWJAP:\"咖啡\",\"aa:bb:cc:dd:ee:ff\",11,-63\r\nOK\r\n",
        );
        uart.expect("AT+CWMODE=3\r\n", OK);
        uart.expect("AT+CWSAP=\"Portal\",\"\",1,0\r\n", OK);
        uart.expect(
            "AT+CIFSR\r\n",
            "+CIFSR:APIP,\"172.16.5.1\"\r\n+CIFSR:STAIP,\"10.2.3.4\"\r\nOK\r\n",
        );
        uart.expect("AT+CWAUTOCONN=0\r\n", OK);
        uart.expect("AT+CWQAP\r\n", OK);
        let mut net = AtNetStack::new(uart, 512);
        assert_eq!(net.connect_ap("咖啡", ""), Ok([0; 4]));
        assert!(!net.station_status().connected);
        assert_eq!(net.station_status().ssid_str(), "咖啡");
        net.uart_mut().inject(b"\r\nWIFI GOT IP\r\n");
        net.poll().unwrap();
        let sta = net.station_status();
        assert!(sta.connected);
        assert_eq!(sta.ip, [10, 2, 3, 4]);
        assert_eq!((sta.channel, sta.rssi), (11, -63));
        assert_eq!(net.start_config_portal("Portal", ""), Ok([172, 16, 5, 1]));
        assert_eq!(net.station_status().ip, [10, 2, 3, 4]);
        net.clear_wifi_credentials().unwrap();
        assert!(!net.station_status().connected);
        assert_eq!(net.station_status().ip, [0; 4]);
        assert_eq!(net.ap_ip, [172, 16, 5, 1]);
        net.uart_mut().done();
    }

    #[test]
    fn join_failure_invalidates_old_station_and_commands_are_not_truncated() {
        let ssid = "é".repeat(16);
        let password = "a".repeat(64);
        let mut uart = MockUart::default();
        uart.expect("AT+CWMODE=1\r\n", OK);
        uart.expect("AT+CIPMUX=1\r\n", OK);
        let tx = self::std::format!("AT+CWJAP=\"{}\",\"{}\"\r\n", ssid, password);
        uart.expect(&tx, "+CWJAP:2\r\nERROR\r\n");
        let mut net = AtNetStack::new(uart, 512);
        net.station.connected = true;
        net.station.ip = [192, 168, 1, 23];
        assert_eq!(
            net.connect_ap(&ssid, &password),
            Err(HalError::ProtocolError)
        );
        assert!(!net.station_status().connected);
        assert_eq!(net.station_status().ip, [0; 4]);
        net.uart_mut().done();
        let mut buf = CmdBuf::<3>::new();
        assert!(write!(buf, "abcd").is_err());
        assert!(buf.as_bytes().is_empty());
    }

    #[test]
    fn portal_without_apip_fails_without_fabricating_an_address() {
        let mut uart = MockUart::default();
        uart.expect("AT+CWMODE=3\r\n", OK);
        uart.expect("AT+CIPMUX=1\r\n", OK);
        uart.expect("AT+CWSAP=\"Portal\",\"password\",1,3\r\n", OK);
        uart.expect("AT+CIFSR\r\n", "+CIFSR:STAIP,\"0.0.0.0\"\r\nOK\r\n");
        let mut net = AtNetStack::new(uart, 512);
        assert_eq!(
            net.start_config_portal("Portal", "password"),
            Err(HalError::ProtocolError)
        );
        assert_eq!(net.station_status().ip, [0; 4]);
        net.uart_mut().done();
    }

    #[test]
    fn physical_clock_waits_across_wrap_and_timeout_quarantines_late_reply() {
        let mut uart = MockUart {
            clock: Some(u32::MAX - 50),
            ..MockUart::default()
        };
        uart.expect_delayed("AT\r\n", OK, 200);
        uart.expect("AT+CWQAP\r\n", "");
        uart.expect("AT+CWQAP\r\n", ERROR);
        let mut net = AtNetStack::new(uart, 1);
        assert_eq!(net.exec_at(b"AT", 1), Ok(()));
        assert_eq!(net.disconnect_ap(), Err(HalError::Timeout));
        assert_eq!(net.disconnect_ap(), Err(HalError::Busy));
        net.uart_mut().inject(OK.as_bytes());
        assert_eq!(net.disconnect_ap(), Err(HalError::ProtocolError));
        net.uart_mut().done();
    }

    #[test]
    fn scan_requires_a_terminal_success_reply() {
        let mut uart = MockUart::default();
        uart.expect(
            "AT+CWLAP\r\n",
            "+CWLAP:(0,\"Open\",-70,\"aa:bb:cc:dd:ee:ff\",1)\r\n",
        );
        let mut net = AtNetStack::new(uart, 128);
        let mut list = [WifiApInfo::empty(); 2];
        assert_eq!(net.scan_networks(&mut list), Err(HalError::Timeout));
        net.uart_mut().done();
    }

    #[test]
    fn inbound_accept_is_one_shot_and_reused_link_does_not_replace_old_bytes() {
        let mut uart = MockUart::default();
        uart.expect("AT+CIPCLOSE=0\r\n", "\r\n0,CLOSED\r\nOK\r\n");
        uart.inject(b"0,CONNECT\r\n+IPD,0,3:old\r\n0,CLOSED\r\n");
        let mut net = AtNetStack::new(uart, 512);
        assert_eq!(net.tcp_accept(), Ok(Some(0)));
        assert_eq!(net.tcp_accept(), Ok(None));
        net.uart_mut().inject(b"0,CONNECT\r\n+IPD,0,3:new\r\n");
        let mut data = [0; 3];
        assert_eq!(net.tcp_recv(0, &mut data), Ok(3));
        assert_eq!(&data, b"old");
        assert!(!net.tcp_is_connected(0));
        assert_eq!(net.tcp_accept(), Ok(None));
        assert_eq!(net.tcp_send(0, b"reply"), Err(HalError::NotAttached));
        net.tcp_close(0).unwrap();
        net.uart_mut().inject(b"0,CONNECT\r\n");
        assert_eq!(net.tcp_accept(), Ok(Some(0)));
        net.uart_mut().done();
    }

    #[test]
    fn outgoing_closed_socket_is_reserved_until_owner_releases_it() {
        let mut uart = MockUart::default();
        uart.expect("AT+CIPMUX=1\r\n", OK);
        uart.expect(
            "AT+CIPSTART=2,\"TCP\",\"broker\",1883\r\n",
            "\r\n2,CONNECT\r\nOK\r\n",
        );
        uart.expect(
            "AT+CIPSTART=3,\"TCP\",\"broker\",1883\r\n",
            "\r\n3,CONNECT\r\nOK\r\n",
        );
        uart.expect(
            "AT+CIPSTART=2,\"TCP\",\"broker\",1883\r\n",
            "\r\n2,CONNECT FAIL\r\nERROR\r\n",
        );
        let mut net = AtNetStack::new(uart, 512);
        assert_eq!(net.tcp_connect("broker", 1883), Ok(2));
        net.uart_mut().inject(b"+IPD,2,2:hi\r\n2,CLOSED\r\n");
        assert_eq!(net.tcp_accept(), Ok(None));
        let mut data = [0; 2];
        assert_eq!(net.tcp_recv(2, &mut data), Ok(2));
        assert_eq!(&data, b"hi");
        assert!(!net.tcp_is_connected(2));
        assert_eq!(net.tcp_connect("broker", 1883), Ok(3));
        net.tcp_close(2).unwrap();
        assert_eq!(
            net.tcp_connect("broker", 1883),
            Err(HalError::ProtocolError)
        );
        net.uart_mut().done();
    }

    #[test]
    fn generic_ok_does_not_confirm_tcp_send_and_late_send_reply_releases_channel() {
        let mut uart = MockUart::default();
        uart.expect("AT+CIPMUX=1\r\n", OK);
        uart.expect(
            "AT+CIPSTART=2,\"TCP\",\"broker\",1883\r\n",
            "2,CONNECT\r\nOK\r\n",
        );
        uart.expect("AT+CIPSEND=2,3\r\n", "\r\nOK\r\n> ");
        uart.expect("xyz", OK);
        uart.expect("AT+CIPCLOSE=2\r\n", "\r\n2,CLOSED\r\nOK\r\n");
        let mut net = AtNetStack::new(uart, 512);
        let sock = net.tcp_connect("broker", 1883).unwrap();
        assert_eq!(net.tcp_send(sock, b"xyz"), Err(HalError::Timeout));
        assert_eq!(net.tcp_close(sock), Err(HalError::Busy));
        net.uart_mut().inject(b"\r\nSEND OK\r\n");
        net.poll().unwrap();
        net.uart_mut().done();
        assert!(!net.tcp_is_connected(sock));
    }

    #[test]
    fn tcp_send_returns_a_confirmed_prefix_and_reports_receive_overflow() {
        let mut uart = MockUart::default();
        uart.expect("AT+CIPMUX=1\r\n", OK);
        uart.expect(
            "AT+CIPSTART=2,\"TCP\",\"broker\",1883\r\n",
            "2,CONNECT\r\nOK\r\n",
        );
        uart.expect("AT+CIPSEND=2,1024\r\n", ">");
        uart.expect(&"x".repeat(1024), "\r\nSEND OK\r\n");
        let mut net = AtNetStack::new(uart, 512);
        let sock = net.tcp_connect("broker", 1883).unwrap();
        assert_eq!(net.tcp_send(sock, &[b'x'; 1025]), Ok(1024));
        net.uart_mut().inject(b"+IPD,2,513:");
        net.uart_mut().inject(&[b'y'; 513]);
        assert_eq!(
            net.tcp_recv(sock, &mut [0; 512]),
            Err(HalError::ProtocolError)
        );
        net.uart_mut().done();
    }
}
