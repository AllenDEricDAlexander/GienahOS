//! Streaming HTTP Firmware OTA Updater with Pure-Rust MD5 Verification (`ota_manager.h` Parity).
//!
//! Downloads a `.bin` firmware image over `NetStack` in non-blocking chunks, erases & programs
//! 4 KiB sectors in the inactive SPI Flash OTA slot (`0x10_0000`), validates `x-MD5` if supplied,
//! emits `10%` progress telemetry for `iot/devices/esp8266-001/ota/progress`, and triggers
//! `eboot` `RTC_MEM` boot handoff!

use core::fmt::Write;
use gienah_hal::SocketId;

use crate::device;
use crate::iot::crypto::Md5;
use crate::iot::http::find_subslice;
use crate::iot::json::FixedStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtaState {
    Idle,
    Connecting,
    ReadingHeaders,
    Downloading,
    Rebooting,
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

pub struct OtaManager {
    state: OtaState,
    sock: Option<SocketId>,
    command_id: FixedStr<40>,
    target_version: FixedStr<24>,
    url: FixedStr<220>,
    expected_size: u32,
    total_size: u32,
    written: u32,
    ota_base_offset: u32,
    ota_capacity: u32,
    sector_size: u32,
    erased_up_to: u32,
    expected_md5: Option<[u8; 32]>,
    md5: Md5,
    hdr_buf: [u8; 512],
    hdr_len: usize,
    last_data_ms: u32,
    reboot_at_ms: u32,
    last_reported_pct: i32,
    last_status: &'static str,
    last_progress: i32,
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
            total_size: 0,
            written: 0,
            ota_base_offset: 0x10_0000,
            ota_capacity: 960 * 1024,
            sector_size: 4096,
            erased_up_to: 0,
            expected_md5: None,
            md5: Md5::new(),
            hdr_buf: [0; 512],
            hdr_len: 0,
            last_data_ms: 0,
            reboot_at_ms: 0,
            last_reported_pct: 0,
            last_status: "IDLE",
            last_progress: 0,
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

    pub fn schedule(
        &mut self,
        command_id: &str,
        version: &str,
        url: &str,
        expected_size: u32,
    ) -> bool {
        if self.is_busy()
            || command_id.is_empty()
            || parse_http_url(url).is_none()
        {
            return false;
        }
        self.command_id.set_str(command_id);
        self.target_version
            .set_str(if version.is_empty() { "unknown" } else { version });
        self.url.set_str(url);
        self.expected_size = expected_size;
        self.state = OtaState::Connecting;
        true
    }

    fn make_progress(&mut self, status: &'static str, pct: i32, msg: &str) -> OtaStepEvent {
        self.last_status = status;
        self.last_progress = pct;
        let mut m = FixedStr::<96>::new();
        m.set_str(msg);
        OtaStepEvent::Progress {
            command_id: self.command_id,
            status,
            progress: pct,
            message: m,
        }
    }

    fn abort(&mut self, err_msg: &str) -> OtaStepEvent {
        if let Some(s) = self.sock.take() {
            let _ = device::with_net(|net| net.tcp_close(s));
        }
        self.state = OtaState::Idle;
        self.make_progress("FAILED", 0, err_msg)
    }

    fn write_firmware_chunk(&mut self, mut data: &[u8]) -> Result<(), &'static str> {
        while !data.is_empty() {
            let rem = self.total_size.saturating_sub(self.written) as usize;
            if rem == 0 {
                break;
            }
            let take = data.len().min(rem);
            let slice = &data[..take];

            let flash_dst = self.ota_base_offset + self.written;
            let end_rel = self.written + (take as u32);
            // Erase any newly entered 4 KiB SPI Flash sectors before programming!
            while self.erased_up_to < end_rel {
                let sec_off = self.ota_base_offset + self.erased_up_to;
                device::with_flash(|fl| fl.erase_sector(sec_off))
                    .map_err(|_| "Flash sector erase failed")?;
                self.erased_up_to += self.sector_size;
            }
            device::with_flash(|fl| fl.write(flash_dst, slice))
                .map_err(|_| "Flash write failed")?;

            self.md5.update(slice);
            self.written += take as u32;
            data = &data[take..];
        }
        Ok(())
    }

    #[inline(never)]
    pub fn step(&mut self, now_ms: u32) -> OtaStepEvent {
        match self.state {
            OtaState::Idle => OtaStepEvent::None,
            OtaState::Connecting => self.step_connecting(now_ms),
            OtaState::ReadingHeaders => self.step_reading_headers(now_ms),
            OtaState::Downloading => self.step_downloading(now_ms),
            OtaState::Rebooting => {
                if now_ms.wrapping_sub(self.reboot_at_ms) >= 350 {
                    let off = self.ota_base_offset;
                    let sz = self.total_size;
                    self.state = OtaState::Idle;
                    self.last_status = "APPLIED";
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
        let (ota_off, ota_cap, sec_sz) = device::with_flash(|fl| {
            let (o, c) = fl.ota_region();
            Ok((o, c, fl.sector_size()))
        })
        .unwrap_or((0x10_0000, 960 * 1024, 4096));

        self.ota_base_offset = ota_off;
        self.ota_capacity = ota_cap;
        self.sector_size = sec_sz.max(4096);

        if self.expected_size > self.ota_capacity {
            return self.abort("Flash space insufficient");
        }

        let mut req = FixedStr::<256>::new();
        {
            let Some((host, _port, path)) = parse_http_url(self.url.as_str()) else {
                return self.abort("Invalid HTTP OTA URL");
            };
            let _ = write!(
                req,
                "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                path, host
            );
        }

        let conn_res = {
            let Some((host, port, _)) = parse_http_url(self.url.as_str()) else {
                return self.abort("Invalid HTTP OTA URL");
            };
            device::with_net(|net| {
                let s = net.tcp_connect(host, port)?;
                if let Err(e) = net.tcp_send(s, req.as_bytes()) {
                    let _ = net.tcp_close(s);
                    return Err(e);
                }
                Ok(s)
            })
        };

        match conn_res {
            Ok(sock) => {
                self.sock = Some(sock);
                self.hdr_len = 0;
                self.written = 0;
                self.total_size = 0;
                self.erased_up_to = 0;
                self.expected_md5 = None;
                self.md5 = Md5::new();
                self.last_reported_pct = 0;
                self.last_data_ms = now_ms;
                self.state = OtaState::ReadingHeaders;
                self.make_progress("DOWNLOADING", 0, "Connecting to OTA server")
            }
            Err(_) => self.abort("HTTP connect failed"),
        }
    }

    #[inline(never)]
    fn step_reading_headers(&mut self, now_ms: u32) -> OtaStepEvent {
        let Some(sock) = self.sock else {
            return self.abort("OTA socket lost");
        };
        let mut chunk = [0u8; 192];
        let n = device::with_net(|net| net.tcp_recv(sock, &mut chunk)).unwrap_or(0);
        if n > 0 {
            self.last_data_ms = now_ms;
            let space = self.hdr_buf.len().saturating_sub(self.hdr_len);
            let copy_n = n.min(space);
            self.hdr_buf[self.hdr_len..self.hdr_len + copy_n].copy_from_slice(&chunk[..copy_n]);
            self.hdr_len += copy_n;

            if let Some(hdr_end) = find_subslice(&self.hdr_buf[..self.hdr_len], b"\r\n\r\n") {
                let (status_ok, content_len, md5_opt) =
                    parse_ota_response_headers(&self.hdr_buf[..hdr_end]);
                if !status_ok {
                    return self.abort("HTTP status not 200 OK");
                }
                let total = if content_len > 0 {
                    content_len
                } else {
                    self.expected_size
                };
                if total == 0 || total > self.ota_capacity {
                    return self.abort("Invalid firmware size or insufficient flash");
                }
                self.total_size = total;
                self.expected_md5 = md5_opt;
                self.state = OtaState::Downloading;

                let body_start = hdr_end + 4;
                let mut cur = body_start;
                while cur < self.hdr_len {
                    let end = (cur + 128).min(self.hdr_len);
                    let mut sub = [0u8; 128];
                    let sl = end - cur;
                    sub[..sl].copy_from_slice(&self.hdr_buf[cur..end]);
                    if let Err(e) = self.write_firmware_chunk(&sub[..sl]) {
                        return self.abort(e);
                    }
                    cur = end;
                }
                if n > copy_n {
                    if let Err(e) = self.write_firmware_chunk(&chunk[copy_n..n]) {
                        return self.abort(e);
                    }
                }
                return self.check_download_progress_or_finish(now_ms);
            } else if self.hdr_len >= self.hdr_buf.len() {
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
        let mut buf = [0u8; 256];
        let (n, still_open) = device::with_net(|net| {
            let read_n = net.tcp_recv(sock, &mut buf)?;
            let open = net.tcp_is_connected(sock);
            Ok((read_n, open))
        })
        .unwrap_or((0, false));

        if n > 0 {
            self.last_data_ms = now_ms;
            if let Err(e) = self.write_firmware_chunk(&buf[..n]) {
                return self.abort(e);
            }
            return self.check_download_progress_or_finish(now_ms);
        }

        if self.written >= self.total_size {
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
        if self.written >= self.total_size {
            if let Some(s) = self.sock.take() {
                let _ = device::with_net(|net| net.tcp_close(s));
            }
            if let Some(expected_hex) = self.expected_md5 {
                let actual_hex = self.md5.finalize_hex();
                if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                    return self.abort("Update verify failed (MD5 mismatch)");
                }
            }
            self.reboot_at_ms = now_ms;
            self.state = OtaState::Rebooting;
            return self.make_progress("REBOOTING", 95, "Firmware verified, rebooting");
        }

        let pct = ((self.written as u64 * 100) / (self.total_size.max(1) as u64)) as i32;
        if pct >= self.last_reported_pct + 10 && pct < 100 {
            self.last_reported_pct = (pct / 10) * 10;
            return self.make_progress("DOWNLOADING", pct, "Flashing firmware");
        }
        OtaStepEvent::None
    }
}

/// Parse `http://<host>[:<port>]/<path>` into `(host, port, path)`.
pub fn parse_http_url(url: &str) -> Option<(&str, u16, &str)> {
    let rest = url.trim().strip_prefix("http://")?;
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

fn parse_ota_response_headers(raw_hdr: &[u8]) -> (bool, u32, Option<[u8; 32]>) {
    let Ok(hdr_s) = core::str::from_utf8(raw_hdr) else {
        return (false, 0, None);
    };
    let mut lines = hdr_s.split("\r\n");
    let Some(status_line) = lines.next() else {
        return (false, 0, None);
    };
    let status_ok = status_line.contains(" 200 ") || status_line.ends_with(" 200");
    let mut content_len = 0u32;
    let mut md5_hex: Option<[u8; 32]> = None;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if k.eq_ignore_ascii_case("Content-Length") {
                content_len = v.parse::<u32>().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("x-MD5") || k.eq_ignore_ascii_case("Content-MD5") {
                if v.len() == 32 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
                    let mut arr = [0u8; 32];
                    arr.copy_from_slice(v.as_bytes());
                    md5_hex = Some(arr);
                }
            }
        }
    }
    (status_ok, content_len, md5_hex)
}
