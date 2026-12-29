//! Bounded HTTP firmware download into the board's OTA staging partition.
//! The caller supplies policy, progress reporting and the final boot handoff.
//! A complete download has passed length, Flash readback and optional MD5
//! checks. The platform additionally verifies the image before installation.

use core::fmt::Write;
use gienah_hal::{HalError, SocketId};
use gienah_os_core::device;

use crate::crypto::Md5;
use crate::http::find_subslice;
use crate::json::FixedStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtaState {
    Idle,
    Connecting,
    WaitingTcp,
    ReadingHeaders,
    Downloading,
    Uploading,
    Rebooting,
    AwaitingBoot,
}

pub enum OtaStepEvent {
    None,
    Progress {
        command_id: FixedStr<40>,
        status: &'static str,
        progress: i32,
        message: FixedStr<96>,
    },
    TriggerReboot {
        ota_offset: u32,
        image_size: u32,
    },
}

struct Staging {
    total_size: u32,
    written: u32,
    ota_base_offset: u32,
    ota_capacity: u32,
    sector_size: u32,
    erased_up_to: u32,
    md5: Md5,
}

impl Staging {
    const fn new() -> Self {
        Self {
            total_size: 0,
            written: 0,
            ota_base_offset: 0,
            ota_capacity: 0,
            sector_size: 0,
            erased_up_to: 0,
            md5: Md5::new(),
        }
    }

    #[inline(never)]
    fn write_chunk(&mut self, data: &[u8]) -> Result<(), &'static str> {
        if data.is_empty() {
            return Ok(());
        }
        let rem = self.total_size.saturating_sub(self.written) as usize;
        if data.len() > rem {
            return Err("Unexpected data after image");
        }
        let flash_dst = self.ota_base_offset + self.written;
        let end_rel = self.written + data.len() as u32;
        gienah_os_core::storage::with_ota_flash(|fl| {
            while self.erased_up_to < end_rel {
                fl.erase_sector(self.ota_base_offset + self.erased_up_to)?;
                self.erased_up_to += self.sector_size;
            }
            fl.write(flash_dst, data)?;
            let mut readback = [0u8; 64];
            for (index, part) in data.chunks(readback.len()).enumerate() {
                fl.read(
                    flash_dst + (index * readback.len()) as u32,
                    &mut readback[..part.len()],
                )?;
                if &readback[..part.len()] != part {
                    return Err(gienah_hal::HalError::ProtocolError);
                }
            }
            Ok(())
        })
        .map_err(|_| "Flash erase/write/readback failed")?;

        self.md5.update(data);
        self.written = end_rel;
        Ok(())
    }
}

pub struct OtaManager {
    state: OtaState,
    sock: Option<SocketId>,
    command_id: FixedStr<40>,
    target_version: FixedStr<24>,
    url: FixedStr<220>,
    expected_size: u32,
    staging: Staging,
    expected_md5: Option<[u8; 32]>,
    hdr_buf: [u8; 512],
    hdr_len: usize,
    request_sent: usize,
    last_data_ms: u32,
    reboot_at_ms: u32,
    last_reported_pct: i32,
    last_status: &'static str,
    last_progress: i32,
    last_message: FixedStr<96>,
}

impl OtaManager {
    pub const fn new() -> Self {
        Self {
            state: OtaState::Idle,
            sock: None,
            command_id: FixedStr::new(),
            target_version: FixedStr::new(),
            url: FixedStr::new(),
            expected_size: 0,
            staging: Staging::new(),
            expected_md5: None,
            hdr_buf: [0; 512],
            hdr_len: 0,
            request_sent: 0,
            last_data_ms: 0,
            reboot_at_ms: 0,
            last_reported_pct: 0,
            last_status: "IDLE",
            last_progress: 0,
            last_message: FixedStr::new(),
        }
    }

    pub const fn is_busy(&self) -> bool {
        !matches!(self.state, OtaState::Idle)
    }

    pub const fn last_status(&self) -> &'static str {
        self.last_status
    }

    pub const fn last_progress(&self) -> i32 {
        self.last_progress
    }

    pub fn last_message(&self) -> &str {
        self.last_message.as_str()
    }

    pub fn schedule(
        &mut self,
        command_id: &str,
        version: &str,
        url: &str,
        expected_size: u32,
    ) -> bool {
        if self.is_busy()
            || command_id.is_empty()
            || command_id.len() > 40
            || url.len() > 220
            || parse_http_url(url).is_none()
        {
            return false;
        }
        self.command_id.set_str(command_id);
        self.target_version.set_str(if version.is_empty() {
            "unknown"
        } else {
            version
        });
        self.url.set_str(url);
        self.expected_size = expected_size;
        self.state = OtaState::Connecting;
        true
    }

    fn make_progress(&mut self, status: &'static str, pct: i32, msg: &str) -> OtaStepEvent {
        self.last_status = status;
        self.last_progress = pct;
        self.last_message.set_str(msg);
        let mut m = FixedStr::<96>::new();
        m.set_str(msg);
        OtaStepEvent::Progress {
            command_id: self.command_id,
            status,
            progress: pct,
            message: m,
        }
    }

    /// Begin a browser/HTTP direct streaming firmware upload into the OTA partition.
    pub fn begin_upload(
        &mut self,
        command_id: &str,
        version: &str,
        total_size: u32,
        expected_md5: Option<[u8; 32]>,
        now_ms: u32,
    ) -> Result<OtaStepEvent, &'static str> {
        if self.is_busy() {
            return Err("OTA busy");
        }
        if command_id.is_empty() || command_id.len() > 40 {
            return Err("Invalid OTA command ID");
        }
        let layout = gienah_os_core::storage::with_ota_flash(|fl| {
            let (o, c) = fl.ota_region();
            Ok((o, c, fl.sector_size()))
        });
        let Ok((ota_off, ota_cap, sec_sz)) = layout else {
            return Err("OTA Flash partition unavailable");
        };
        if total_size == 0 || total_size > ota_cap {
            return Err("Invalid firmware size or insufficient flash");
        }
        self.command_id.set_str(command_id);
        self.target_version.set_str(if version.is_empty() {
            "web-upload"
        } else {
            version
        });
        self.url.clear();
        self.expected_size = total_size;
        self.staging.ota_base_offset = ota_off;
        self.staging.ota_capacity = ota_cap;
        self.staging.sector_size = sec_sz;
        self.staging.total_size = total_size;
        self.staging.written = 0;
        self.staging.erased_up_to = 0;
        self.staging.md5 = Md5::new();
        self.expected_md5 = expected_md5;
        self.last_reported_pct = 0;
        self.last_data_ms = now_ms;
        self.state = OtaState::Uploading;
        Ok(self.make_progress("DOWNLOADING", 0, "Receiving firmware upload"))
    }

    /// Stage a chunk of direct-uploaded firmware bytes with readback & MD5 tracking.
    pub fn write_upload_chunk(
        &mut self,
        data: &[u8],
        now_ms: u32,
    ) -> Result<OtaStepEvent, &'static str> {
        if self.state != OtaState::Uploading {
            return Err("No active OTA upload");
        }
        if data.is_empty() {
            return Ok(OtaStepEvent::None);
        }
        self.last_data_ms = now_ms;
        if let Err(err) = self.staging.write_chunk(data) {
            let _ = self.abort(err);
            return Err(err);
        }
        let pct =
            ((self.staging.written as u64 * 100) / (self.staging.total_size.max(1) as u64)) as i32;
        if pct >= self.last_reported_pct + 10 && pct < 100 {
            self.last_reported_pct = (pct / 10) * 10;
            return Ok(self.make_progress("DOWNLOADING", pct, "Flashing uploaded firmware"));
        }
        Ok(OtaStepEvent::None)
    }

    /// Verify complete uploaded length, optional MD5, and platform container/CRC before replying 200 OK.
    pub fn finish_upload(&mut self, now_ms: u32) -> Result<OtaStepEvent, &'static str> {
        if self.state != OtaState::Uploading {
            return Err("No active OTA upload");
        }
        if self.staging.written != self.staging.total_size {
            let msg = "Incomplete firmware upload";
            let _ = self.abort(msg);
            return Err(msg);
        }
        if let Some(expected_hex) = self.expected_md5 {
            let actual_hex = self.staging.md5.finalize_hex();
            if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                let msg = "Update verify failed (MD5 mismatch)";
                let _ = self.abort(msg);
                return Err(msg);
            }
        }
        let valid = device::with_sys_control(|sys| {
            sys.validate_ota_image(self.staging.ota_base_offset, self.staging.total_size)
        });
        if valid.is_err() {
            let msg = "Firmware container or CRC validation failed";
            let _ = self.abort(msg);
            return Err(msg);
        }
        self.reboot_at_ms = now_ms;
        self.state = OtaState::Rebooting;
        Ok(self.make_progress(
            "REBOOT_PENDING",
            100,
            "Upload verified; awaiting bootloader handoff",
        ))
    }

    /// Abort an interrupted direct upload connection so future OTA attempts are not blocked.
    pub fn cancel_upload(&mut self, reason: &'static str) -> OtaStepEvent {
        if self.state == OtaState::Uploading {
            self.abort(reason)
        } else {
            OtaStepEvent::None
        }
    }

    fn abort(&mut self, err_msg: &str) -> OtaStepEvent {
        if let Some(s) = self.sock.take() {
            let _ = device::with_net(|net| net.tcp_close(s));
        }
        self.state = OtaState::Idle;
        self.make_progress("FAILED", 0, err_msg)
    }

    /// A returning boot handoff may only report acceptance. Failure is visible
    /// in telemetry and never claims the new image was applied.
    pub fn reboot_failed(&mut self) -> OtaStepEvent {
        self.abort("Bootloader handoff failed")
    }

    #[inline(never)]
    pub fn step(&mut self, now_ms: u32) -> OtaStepEvent {
        match self.state {
            OtaState::Idle | OtaState::AwaitingBoot => OtaStepEvent::None,
            OtaState::Connecting => self.step_connecting(now_ms),
            OtaState::WaitingTcp => self.step_waiting_tcp(now_ms),
            OtaState::ReadingHeaders => self.step_reading_headers(now_ms),
            OtaState::Downloading => self.step_downloading(now_ms),
            OtaState::Uploading => {
                if now_ms.wrapping_sub(self.last_data_ms) >= 15_000 {
                    self.abort("OTA upload timeout")
                } else {
                    OtaStepEvent::None
                }
            }
            OtaState::Rebooting => {
                if now_ms.wrapping_sub(self.reboot_at_ms) >= 350 {
                    let off = self.staging.ota_base_offset;
                    let sz = self.staging.total_size;
                    self.state = OtaState::AwaitingBoot;
                    self.last_status = "REBOOT_PENDING";
                    self.last_progress = 100;
                    return OtaStepEvent::TriggerReboot {
                        ota_offset: off,
                        image_size: sz,
                    };
                }
                OtaStepEvent::None
            }
        }
    }

    #[inline(never)]
    fn step_connecting(&mut self, now_ms: u32) -> OtaStepEvent {
        let layout = gienah_os_core::storage::with_ota_flash(|fl| {
            let (o, c) = fl.ota_region();
            Ok((o, c, fl.sector_size()))
        });
        let Ok((ota_off, ota_cap, sec_sz)) = layout else {
            return self.abort("OTA Flash partition unavailable");
        };

        self.staging.ota_base_offset = ota_off;
        self.staging.ota_capacity = ota_cap;
        self.staging.sector_size = sec_sz;

        if self.expected_size > self.staging.ota_capacity {
            return self.abort("Flash space insufficient");
        }

        let Some((host, port, _)) = parse_http_url(self.url.as_str()) else {
            return self.abort("Invalid HTTP OTA URL");
        };
        let conn_res = device::with_net(|net| net.tcp_connect(host, port));

        match conn_res {
            Ok(sock) => {
                self.sock = Some(sock);
                self.hdr_len = 0;
                self.request_sent = 0;
                self.staging.written = 0;
                self.staging.total_size = 0;
                self.staging.erased_up_to = 0;
                self.expected_md5 = None;
                self.staging.md5 = Md5::new();
                self.last_reported_pct = 0;
                self.last_data_ms = now_ms;
                self.state = OtaState::WaitingTcp;
                self.make_progress("DOWNLOADING", 0, "Connecting to OTA server")
            }
            Err(_) => self.abort("HTTP connect failed"),
        }
    }

    #[inline(never)]
    fn step_waiting_tcp(&mut self, now_ms: u32) -> OtaStepEvent {
        let Some(sock) = self.sock else {
            return self.abort("OTA socket lost");
        };
        if !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false) {
            if now_ms.wrapping_sub(self.last_data_ms) >= 2_500 {
                return self.abort("OTA TCP connect timeout");
            }
            return OtaStepEvent::None;
        }
        // Reuse the 512-byte response workspace for the request. Once any
        // prefix has reached TCP, only retry the unsent suffix.
        if self.hdr_len == 0 {
            let Some((host, port, path)) = parse_http_url(self.url.as_str()) else {
                return self.abort("Invalid HTTP OTA URL");
            };
            let mut req = FixedStr::<288>::new();
            if write!(req, "GET {} HTTP/1.1\r\nHost: {}", path, host).is_err()
                || (port != 80 && write!(req, ":{}", port).is_err())
                || req.write_str("\r\nConnection: close\r\n\r\n").is_err()
            {
                return self.abort("HTTP request too long");
            }
            self.hdr_len = req.as_bytes().len();
            self.hdr_buf[..self.hdr_len].copy_from_slice(req.as_bytes());
        }
        let pending = &self.hdr_buf[self.request_sent..self.hdr_len];
        match device::with_net(|net| net.tcp_send(sock, pending)) {
            Ok(0) | Err(HalError::Busy) => {
                if now_ms.wrapping_sub(self.last_data_ms) >= 2500 {
                    return self.abort("OTA request timeout");
                }
                return OtaStepEvent::None;
            }
            Ok(n) if n <= pending.len() => {
                self.request_sent += n;
                self.last_data_ms = now_ms;
                if self.request_sent < self.hdr_len {
                    return OtaStepEvent::None;
                }
            }
            _ => return self.abort("HTTP request failed"),
        }
        self.hdr_len = 0;
        self.state = OtaState::ReadingHeaders;
        OtaStepEvent::None
    }

    #[inline(never)]
    fn step_reading_headers(&mut self, now_ms: u32) -> OtaStepEvent {
        let Some(sock) = self.sock else {
            return self.abort("OTA socket lost");
        };
        // Receive directly into the preallocated header buffer. Any bytes
        // following the terminator belong to the body and are staged in place.
        let remaining = self.hdr_buf.len() - self.hdr_len;
        let limit = remaining.min(192);
        let end = self.hdr_len + limit;
        let result =
            device::with_net(|net| net.tcp_recv(sock, &mut self.hdr_buf[self.hdr_len..end]));
        let n = match result {
            Ok(n) if n <= limit => n,
            Err(HalError::Busy) => 0,
            _ => return self.abort("HTTP header read failed"),
        };
        if n > 0 {
            self.last_data_ms = now_ms;
            self.hdr_len += n;
            if let Some(hdr_end) = find_subslice(&self.hdr_buf[..self.hdr_len], b"\r\n\r\n") {
                let Some((content_len, md5_opt)) =
                    parse_ota_response_headers(&self.hdr_buf[..hdr_end])
                else {
                    return self.abort("Invalid OTA HTTP response");
                };
                if self.expected_size != 0 && content_len != 0 && content_len != self.expected_size
                {
                    return self.abort("Firmware size mismatch");
                }
                let size = if content_len > 0 {
                    content_len
                } else {
                    self.expected_size
                };
                if size == 0 || size > self.staging.ota_capacity {
                    return self.abort("Invalid firmware size or insufficient flash");
                }
                self.staging.total_size = size;
                self.expected_md5 = md5_opt;
                self.state = OtaState::Downloading;
                if let Err(e) = self
                    .staging
                    .write_chunk(&self.hdr_buf[hdr_end + 4..self.hdr_len])
                {
                    return self.abort(e);
                }
                return self.check_download_progress_or_finish(now_ms);
            }
            if self.hdr_len == self.hdr_buf.len() {
                return self.abort("HTTP response headers too large");
            }
        } else if now_ms.wrapping_sub(self.last_data_ms) >= 15_000 {
            return self.abort("OTA header timeout");
        }
        OtaStepEvent::None
    }

    #[inline(never)]
    fn step_downloading(&mut self, now_ms: u32) -> OtaStepEvent {
        let Some(sock) = self.sock else {
            return self.abort("OTA stream lost");
        };
        // Headers are no longer needed, so the same buffer holds each body chunk.
        let (n, still_open) = match device::with_net(|net| {
            let n = net.tcp_recv(sock, &mut self.hdr_buf[..256])?;
            Ok((n, net.tcp_is_connected(sock)))
        }) {
            Ok((n, open)) if n <= 256 => (n, open),
            Err(HalError::Busy) => (0, true),
            _ => return self.abort("HTTP OTA read failed"),
        };
        if n > 0 {
            self.last_data_ms = now_ms;
            if let Err(e) = self.staging.write_chunk(&self.hdr_buf[..n]) {
                return self.abort(e);
            }
            return self.check_download_progress_or_finish(now_ms);
        }
        if self.staging.written >= self.staging.total_size {
            return self.check_download_progress_or_finish(now_ms);
        }
        if !still_open {
            return self.abort("HTTP connection closed prematurely");
        }
        if now_ms.wrapping_sub(self.last_data_ms) >= 15_000 {
            return self.abort("OTA download timeout");
        }
        OtaStepEvent::None
    }

    fn check_download_progress_or_finish(&mut self, now_ms: u32) -> OtaStepEvent {
        if self.staging.written >= self.staging.total_size {
            if let Some(s) = self.sock.take() {
                let _ = device::with_net(|net| net.tcp_close(s));
            }
            if let Some(expected_hex) = self.expected_md5 {
                let actual_hex = self.staging.md5.finalize_hex();
                if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                    return self.abort("Update verify failed (MD5 mismatch)");
                }
            }
            self.reboot_at_ms = now_ms;
            self.state = OtaState::Rebooting;
            return self.make_progress(
                "REBOOT_PENDING",
                100,
                "Download complete; awaiting bootloader handoff",
            );
        }

        let pct =
            ((self.staging.written as u64 * 100) / (self.staging.total_size.max(1) as u64)) as i32;
        if pct >= self.last_reported_pct + 10 && pct < 100 {
            self.last_reported_pct = (pct / 10) * 10;
            return self.make_progress("DOWNLOADING", pct, "Flashing firmware");
        }
        OtaStepEvent::None
    }
}

impl Default for OtaManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse `http://<host>[:<port>]/<path>` into `(host, port, path)`.
pub fn parse_http_url(url: &str) -> Option<(&str, u16, &str)> {
    if url.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return None;
    }
    let rest = url.strip_prefix("http://")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return None;
    }
    let (host, port) = match host_port.split_once(':') {
        Some((h, p_s)) => {
            let p = p_s.parse::<u16>().ok()?;
            if h.is_empty() || p == 0 {
                return None;
            }
            (h, p)
        }
        None => (host_port, 80u16),
    };
    Some((host, port, path))
}

fn parse_ota_response_headers(raw_hdr: &[u8]) -> Option<(u32, Option<[u8; 32]>)> {
    let hdr_s = core::str::from_utf8(raw_hdr).ok()?;
    let mut lines = hdr_s.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    if !matches!(parts.next()?, "HTTP/1.0" | "HTTP/1.1") || parts.next()? != "200" {
        return None;
    }
    let mut content_len = None;
    let mut md5_hex: Option<[u8; 32]> = None;
    for line in lines {
        let (key, value) = line.split_once(':')?;
        let key = key.trim();
        let value = value.trim();
        if key.eq_ignore_ascii_case("Content-Length") {
            let len = value.parse::<u32>().ok()?;
            if len == 0 || content_len.is_some_and(|previous| previous != len) {
                return None;
            }
            content_len = Some(len);
        } else if key.eq_ignore_ascii_case("x-MD5") || key.eq_ignore_ascii_case("Content-MD5") {
            if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let mut digest = [0u8; 32];
            digest.copy_from_slice(value.as_bytes());
            if md5_hex.is_some_and(|previous| !previous.eq_ignore_ascii_case(&digest)) {
                return None;
            }
            md5_hex = Some(digest);
        } else if key.eq_ignore_ascii_case("Transfer-Encoding") {
            return None;
        }
    }
    Some((content_len.unwrap_or(0), md5_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_http_metadata_and_url_without_truncation() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:8080/fw"),
            Some(("127.0.0.1", 8080, "/fw"))
        );
        assert!(parse_http_url("http://127.0.0.1/fw\r\nOther: x").is_none());
        assert!(parse_ota_response_headers(b"HTTP/1.1 404 x\r\nContent-Length: 20").is_none());
        assert!(parse_ota_response_headers(
            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nContent-Length: 30"
        )
        .is_none());
        assert!(parse_ota_response_headers(
            b"HTTP/1.1 200 OK\r\nContent-Length: 20\r\nx-MD5: invalid"
        )
        .is_none());
        assert_eq!(
            parse_ota_response_headers(b"HTTP/1.1 200 OK\r\nContent-Length: 20"),
            Some((20, None))
        );
    }

    #[test]
    fn handoff_is_once_and_has_no_applied_claim() {
        let mut ota = OtaManager::new();
        ota.state = OtaState::Rebooting;
        ota.reboot_at_ms = 100;
        ota.staging.total_size = 42;
        assert!(matches!(ota.step(449), OtaStepEvent::None));
        assert!(matches!(
            ota.step(450),
            OtaStepEvent::TriggerReboot { image_size: 42, .. }
        ));
        assert_eq!(ota.last_status(), "REBOOT_PENDING");
        assert!(!ota.schedule("next", "v2", "http://127.0.0.1/a", 1));
        assert!(matches!(ota.step(451), OtaStepEvent::None));
        let _ = ota.reboot_failed();
        assert_eq!(ota.last_status(), "FAILED");
        assert!(!ota.is_busy());
    }
}
