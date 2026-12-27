//! Bounded HTTP transport for small RTOS and SDK-hosted systems.
//!
//! The caller supplies the request handler and one buffer group per active
//! server. This module owns the listener, accepted socket, I/O deadlines and
//! response cursor. Product routes, authentication and HTML are independent.

use core::ptr;

use gienah_hal::{HalError, SocketId};
use gienah_os_core::{device, kwarn};

use crate::http::{
    try_parse_http_headers, try_parse_http_request, ParsedHttpHeaders, ParsedHttpRequest,
};
use crate::json::FixedStr;

const TX_CHUNK: usize = 256;
const TX_STEPS_PER_POLL: usize = 2;
const TX_STALL_TIMEOUT_MS: u32 = 3_000;
const TX_TOTAL_TIMEOUT_MS: u32 = 15_000;
const RX_TIMEOUT_MS: u32 = 1_800;
const HANDLER_TIMEOUT_MS: u32 = 15_000;
const BIND_RETRY_MS: u32 = 1_000;

pub type HeaderBuffer = FixedStr<768>;
pub type BodyBuffer = FixedStr<896>;

/// An immutable word-aligned byte stream, suitable for Flash-XIP data.
/// The final word may contain padding after byte_len.
pub struct FlashAsset {
    pub words: &'static [u32],
    pub byte_len: usize,
}

impl FlashAsset {
    fn valid(&self) -> bool {
        self.byte_len <= self.words.len().saturating_mul(4)
    }

    /// Copy up to out.len() bytes from the requested offset. Only aligned
    /// 32-bit reads touch the underlying Flash storage.
    pub fn read_chunk(&self, offset: usize, out: &mut [u8]) -> usize {
        if !self.valid() || offset >= self.byte_len || out.is_empty() {
            return 0;
        }
        let to_copy = (self.byte_len - offset).min(out.len());
        let mut pos = 0;
        while pos < to_copy {
            let abs = offset + pos;
            let lane = abs % 4;
            // The slice and index enforce the alignment and bounds.
            let word = unsafe { ptr::read_volatile(&self.words[abs / 4]) };
            let bytes = word.to_le_bytes();
            let take = (4 - lane).min(to_copy - pos);
            out[pos..pos + take].copy_from_slice(&bytes[lane..lane + take]);
            pos += take;
        }
        to_copy
    }
}

/// Where the response body bytes are read. FlashPair permits a shared
/// compressed page header and individual body without allocating the whole
/// document. The handler supplies any required Content-Encoding header.
#[derive(Clone, Copy)]
pub enum ResponseBody {
    Empty,
    Buffer,
    FlashPair(&'static FlashAsset, &'static FlashAsset),
}

impl ResponseBody {
    fn len(self, buffers: &HttpBuffers) -> Option<usize> {
        match self {
            Self::Empty => Some(0),
            Self::Buffer => Some(buffers.body.as_bytes().len()),
            Self::FlashPair(first, second) if first.valid() && second.valid() => {
                first.byte_len.checked_add(second.byte_len)
            }
            Self::FlashPair(_, _) => None,
        }
    }
}

/// A handler can continue a long operation in later polls while the server
/// retains the same immutable request. Once Ready is returned, the handler
/// is reset and never called again for retries of that response.
pub enum RequestProgress {
    Pending,
    Ready(ResponseBody),
}

/// Disposition returned after inspecting complete HTTP headers for a route
/// that may consume an arbitrarily large binary payload stream (e.g. OTA upload).
pub enum UploadDecision {
    NotStreaming,
    Respond(ResponseBody),
    AcceptStream,
}

pub trait RequestHandler {
    fn poll_request(
        &mut self,
        request: &ParsedHttpRequest<'_>,
        now: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<RequestProgress, HalError>;

    fn begin_upload(
        &mut self,
        _headers: &ParsedHttpHeaders<'_>,
        _initial_body: &[u8],
        _now: u32,
        _header: &mut HeaderBuffer,
        _body: &mut BodyBuffer,
    ) -> Result<UploadDecision, HalError> {
        Ok(UploadDecision::NotStreaming)
    }

    fn write_upload(
        &mut self,
        _chunk: &[u8],
        _now: u32,
        _header: &mut HeaderBuffer,
        _body: &mut BodyBuffer,
    ) -> Result<Option<ResponseBody>, HalError> {
        Err(HalError::Unsupported)
    }

    fn finish_upload(
        &mut self,
        _now: u32,
        _header: &mut HeaderBuffer,
        _body: &mut BodyBuffer,
    ) -> Result<ResponseBody, HalError> {
        Err(HalError::Unsupported)
    }

    fn abort_upload(&mut self) {}

    /// Discard pending route state. Called on timeout/disconnect/rebind
    /// and once a complete response has been handed to the transport.
    fn reset(&mut self) {}
}

pub struct HttpBuffers {
    rx: [u8; 1152],
    hdr: HeaderBuffer,
    body: BodyBuffer,
}

impl HttpBuffers {
    pub const fn new() -> Self {
        Self {
            rx: [0; 1152],
            hdr: HeaderBuffer::new(),
            body: BodyBuffer::new(),
        }
    }

    fn clear(&mut self) {
        self.rx.fill(0);
        self.hdr.buf.fill(0);
        self.hdr.clear();
        self.body.buf.fill(0);
        self.body.clear();
    }
}

impl Default for HttpBuffers {
    fn default() -> Self {
        Self::new()
    }
}

/// Common status reason phrases used when preparing an HTTP/1.1 response.
pub const fn http_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

/// Cursor over the existing response buffers. Retries advance only past
/// bytes the network driver accepted.
struct ResponseTx {
    body: ResponseBody,
    body_len: usize,
    header_at: usize,
    body_at: usize,
    started_ms: u32,
    last_progress_ms: u32,
}

impl ResponseTx {
    fn new(body: ResponseBody, now: u32, buf: &HttpBuffers) -> Result<Self, HalError> {
        if buf.hdr.as_bytes().is_empty()
            || buf.hdr.as_bytes().len() == buf.hdr.buf.len()
            || buf.body.as_bytes().len() == buf.body.buf.len()
        {
            // The FixedStr writer saturates. Reject possibly truncated
            // responses instead of transmitting invalid headers/lengths.
            return Err(HalError::ProtocolError);
        }
        let body_len = body.len(buf).ok_or(HalError::ProtocolError)?;
        Ok(Self {
            body,
            body_len,
            header_at: 0,
            body_at: 0,
            started_ms: now,
            last_progress_ms: now,
        })
    }

    fn complete(&self, buf: &HttpBuffers) -> bool {
        self.header_at == buf.hdr.as_bytes().len() && self.body_at == self.body_len
    }

    /// At most two bounded sends per poll. A busy socket or zero accepted
    /// bytes keeps the cursor unchanged, including within a Flash word.
    #[inline(never)]
    fn poll(
        &mut self,
        now: u32,
        buf: &mut HttpBuffers,
        mut send: impl FnMut(&[u8]) -> Result<usize, HalError>,
    ) -> Result<bool, HalError> {
        if now.wrapping_sub(self.last_progress_ms) >= TX_STALL_TIMEOUT_MS
            || now.wrapping_sub(self.started_ms) >= TX_TOTAL_TIMEOUT_MS
        {
            return Err(HalError::Timeout);
        }
        for _ in 0..TX_STEPS_PER_POLL {
            let header = self.header_at < buf.hdr.as_bytes().len();
            let bytes = if header {
                let end = (self.header_at + TX_CHUNK).min(buf.hdr.as_bytes().len());
                &buf.hdr.as_bytes()[self.header_at..end]
            } else {
                if self.body_at == self.body_len {
                    return Ok(true);
                }
                match self.body {
                    ResponseBody::Empty => return Ok(true),
                    ResponseBody::Buffer => {
                        let end = (self.body_at + TX_CHUNK).min(self.body_len);
                        &buf.body.as_bytes()[self.body_at..end]
                    }
                    ResponseBody::FlashPair(first, second) => {
                        let (source, offset) = if self.body_at < first.byte_len {
                            (first, self.body_at)
                        } else {
                            (second, self.body_at - first.byte_len)
                        };
                        // After the handler finishes, the consumed request
                        // buffer doubles as the temporary Flash read buffer.
                        let n = source.read_chunk(offset, &mut buf.rx[..TX_CHUNK]);
                        if n == 0 {
                            return Err(HalError::ProtocolError);
                        }
                        &buf.rx[..n]
                    }
                }
            };
            let count = match send(bytes) {
                Ok(n) if n <= bytes.len() => n,
                Ok(_) => return Err(HalError::ProtocolError),
                Err(HalError::Busy) => 0,
                Err(e) => return Err(e),
            };
            if count == 0 {
                return Ok(false);
            }
            self.last_progress_ms = now;
            if header {
                self.header_at += count;
            } else {
                self.body_at += count;
            }
        }
        Ok(self.complete(buf))
    }
}

/// A single-client HTTP/1.1 server driven by scheduler or SDK polls.
/// Network driver access uses the registered default NetStack, releasing
/// its lock before invoking the caller's route handler.
pub struct HttpServer {
    port: u16,
    rebind: bool,
    listening: bool,
    last_bind: Option<u32>,
    last_ip: Option<[u8; 4]>,
    sock: Option<SocketId>,
    rx_len: usize,
    since_ms: u32,
    last_rx_ms: u32,
    upload_remaining: Option<usize>,
    handler_pending: bool,
    response: Option<ResponseTx>,
}

impl HttpServer {
    pub const fn new(port: u16) -> Self {
        Self {
            port,
            rebind: false,
            listening: false,
            last_bind: None,
            last_ip: None,
            sock: None,
            rx_len: 0,
            since_ms: 0,
            last_rx_ms: 0,
            upload_remaining: None,
            handler_pending: false,
            response: None,
        }
    }

    /// A client owns the connection until its full response is accepted by
    /// the transport, or the request is aborted and its socket released.
    pub fn has_client(&self) -> bool {
        self.sock.is_some()
    }

    /// Request a bind even if the observed station IP did not change.
    /// Useful when a product changes its Wi-Fi/AP configuration.
    pub fn request_rebind(&mut self) {
        self.rebind = true;
    }

    fn close_client(&mut self, buf: &mut HttpBuffers, handler: &mut impl RequestHandler) {
        if self.upload_remaining.take().is_some() {
            handler.abort_upload();
        }
        if let Some(sock) = self.sock.take() {
            let _ = device::with_net(|net| net.tcp_close(sock));
        }
        self.rx_len = 0;
        self.response = None;
        self.handler_pending = false;
        buf.clear();
        handler.reset();
    }

    fn commit_response(
        &mut self,
        sock: SocketId,
        body: ResponseBody,
        now: u32,
        buf: &mut HttpBuffers,
        handler: &mut impl RequestHandler,
    ) {
        let response = ResponseTx::new(body, now, buf);
        self.rx_len = 0;
        self.upload_remaining = None;
        self.handler_pending = false;
        buf.rx.fill(0);
        handler.reset();
        match response {
            Ok(tx) => {
                self.response = Some(tx);
                self.poll_response(sock, now, buf, handler);
            }
            Err(_) => self.close_client(buf, handler),
        }
    }

    pub fn poll(
        &mut self,
        now: u32,
        ip: Option<[u8; 4]>,
        buf: &mut HttpBuffers,
        handler: &mut impl RequestHandler,
    ) {
        if self.rebind || self.last_ip != ip {
            self.rebind = false;
            self.last_ip = ip;
            self.listening = false;
            self.last_bind = None;
            self.close_client(buf, handler);
        }
        if !self.listening {
            if self
                .last_bind
                .is_some_and(|at| now.wrapping_sub(at) < BIND_RETRY_MS)
            {
                return;
            }
            self.last_bind = Some(now);
            self.listening = device::with_net(|net| net.tcp_listen(self.port)).is_ok();
            if !self.listening {
                return;
            }
        }

        if self.sock.is_none() {
            match device::with_net(|net| net.tcp_accept()) {
                Ok(Some(sock)) => {
                    self.sock = Some(sock);
                    self.rx_len = 0;
                    self.since_ms = now;
                    self.last_rx_ms = now;
                    self.upload_remaining = None;
                }
                Ok(None) => {}
                Err(_) => {
                    self.listening = false;
                    return;
                }
            }
        }
        let Some(sock) = self.sock else {
            return;
        };
        if self.response.is_some() {
            self.poll_response(sock, now, buf, handler);
            return;
        }

        if let Some(rem) = self.upload_remaining {
            if rem == 0 {
                match handler.finish_upload(now, &mut buf.hdr, &mut buf.body) {
                    Ok(body) => self.commit_response(sock, body, now, buf, handler),
                    Err(_) => self.close_client(buf, handler),
                }
                return;
            }
            let limit = rem.min(512).min(buf.rx.len());
            let read = match device::with_net(|net| net.tcp_recv(sock, &mut buf.rx[..limit])) {
                Ok(n) if n <= limit => n,
                Err(HalError::Busy) => 0,
                _ => {
                    self.close_client(buf, handler);
                    return;
                }
            };
            if read > 0 {
                self.last_rx_ms = now;
                let next_rem = rem - read;
                self.upload_remaining = Some(next_rem);
                match handler.write_upload(&buf.rx[..read], now, &mut buf.hdr, &mut buf.body) {
                    Ok(Some(early_body)) => {
                        self.commit_response(sock, early_body, now, buf, handler);
                    }
                    Ok(None) if next_rem == 0 => {
                        match handler.finish_upload(now, &mut buf.hdr, &mut buf.body) {
                            Ok(body) => self.commit_response(sock, body, now, buf, handler),
                            Err(_) => self.close_client(buf, handler),
                        }
                    }
                    Ok(None) => {}
                    Err(_) => self.close_client(buf, handler),
                }
            } else if now.wrapping_sub(self.last_rx_ms) >= HANDLER_TIMEOUT_MS
                || !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false)
            {
                self.close_client(buf, handler);
            }
            return;
        }

        if self.handler_pending
            && (now.wrapping_sub(self.since_ms) >= HANDLER_TIMEOUT_MS
                || !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false))
        {
            self.close_client(buf, handler);
            return;
        }
        if !self.handler_pending && self.rx_len < buf.rx.len() {
            match device::with_net(|net| net.tcp_recv(sock, &mut buf.rx[self.rx_len..])) {
                Ok(n) if n <= buf.rx.len() - self.rx_len => {
                    if n > 0 {
                        self.last_rx_ms = now;
                    }
                    self.rx_len += n;
                }
                _ => {
                    self.close_client(buf, handler);
                    return;
                }
            }
        }

        if !self.handler_pending {
            if let Some((headers, body_start)) = try_parse_http_headers(&buf.rx[..self.rx_len]) {
                let initial_len = self.rx_len.saturating_sub(body_start);
                let take_initial = initial_len.min(headers.content_length);
                let initial_end = body_start + take_initial;
                match handler.begin_upload(
                    &headers,
                    &buf.rx[body_start..initial_end],
                    now,
                    &mut buf.hdr,
                    &mut buf.body,
                ) {
                    Ok(UploadDecision::NotStreaming) => {}
                    Ok(UploadDecision::Respond(body)) => {
                        self.commit_response(sock, body, now, buf, handler);
                        return;
                    }
                    Ok(UploadDecision::AcceptStream) => {
                        let rem = headers.content_length - take_initial;
                        if rem == 0 {
                            match handler.finish_upload(now, &mut buf.hdr, &mut buf.body) {
                                Ok(body) => self.commit_response(sock, body, now, buf, handler),
                                Err(_) => self.close_client(buf, handler),
                            }
                        } else {
                            self.upload_remaining = Some(rem);
                            self.last_rx_ms = now;
                            self.rx_len = 0;
                        }
                        return;
                    }
                    Err(_) => {
                        self.close_client(buf, handler);
                        return;
                    }
                }
            }
        }

        if let Some(req) = try_parse_http_request(&buf.rx[..self.rx_len]) {
            match handler.poll_request(&req, now, &mut buf.hdr, &mut buf.body) {
                Ok(RequestProgress::Pending) => {
                    if now.wrapping_sub(self.since_ms) >= HANDLER_TIMEOUT_MS {
                        self.close_client(buf, handler);
                    } else {
                        self.handler_pending = true;
                    }
                }
                Ok(RequestProgress::Ready(body)) => {
                    self.commit_response(sock, body, now, buf, handler);
                }
                Err(_) => self.close_client(buf, handler),
            }
        } else if self.rx_len == buf.rx.len()
            || now.wrapping_sub(self.since_ms) >= RX_TIMEOUT_MS
            || !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false)
        {
            self.close_client(buf, handler);
        }
    }

    fn poll_response(
        &mut self,
        sock: SocketId,
        now: u32,
        buf: &mut HttpBuffers,
        handler: &mut impl RequestHandler,
    ) {
        if !device::with_net(|net| Ok(net.tcp_is_connected(sock))).unwrap_or(false) {
            self.close_client(buf, handler);
            return;
        }
        match self.response.as_mut().map(|tx| {
            tx.poll(now, buf, |bytes| {
                device::with_net(|net| net.tcp_send(sock, bytes))
            })
        }) {
            Some(Ok(true)) => self.close_client(buf, handler),
            Some(Ok(false)) => {}
            _ => {
                kwarn!("[HTTP] Response transfer failed");
                self.close_client(buf, handler);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::*;

    static FIRST_WORDS: [u32; 75] = [0x44332211; 75];
    static SECOND_WORDS: [u32; 80] = [0xAABBCCDD; 80];
    static FIRST: FlashAsset = FlashAsset {
        words: &FIRST_WORDS,
        byte_len: 297,
    };
    static SECOND: FlashAsset = FlashAsset {
        words: &SECOND_WORDS,
        byte_len: 319,
    };

    #[test]
    fn flash_response_retries_short_and_busy_writes_without_repeating_bytes() {
        let mut buffers = HttpBuffers::new();
        buffers
            .hdr
            .set_str("HTTP/1.1 200 OK\r\nContent-Length: 616\r\n\r\n");
        let mut expected = Vec::from(buffers.hdr.as_bytes());
        for asset in [&FIRST, &SECOND] {
            for i in 0..asset.byte_len {
                expected.push(asset.words[i / 4].to_le_bytes()[i % 4]);
            }
        }

        let mut tx =
            ResponseTx::new(ResponseBody::FlashPair(&FIRST, &SECOND), 0, &buffers).unwrap();
        let mut actual = Vec::new();
        let mut sends = 0;
        let mut complete = false;
        for poll in 0..300u32 {
            let previous_sends = sends;
            complete = tx
                .poll(poll * 10, &mut buffers, |bytes| {
                    assert!(bytes.len() <= 256);
                    sends += 1;
                    match sends % 7 {
                        0 => Err(HalError::Busy),
                        1 => Ok(0),
                        _ => {
                            // Unaligned short writes deliberately cross both
                            // Flash member boundaries and 32-bit word lanes.
                            let accepted = bytes.len().min(17);
                            actual.extend_from_slice(&bytes[..accepted]);
                            Ok(accepted)
                        }
                    }
                })
                .unwrap();
            assert!(sends - previous_sends <= 2);
            if complete {
                break;
            }
        }
        assert!(complete);
        assert_eq!(actual, expected);
    }

    #[test]
    fn transfer_deadlines_wrap_and_total_timeout_cannot_be_starved_by_progress() {
        let mut buffers = HttpBuffers::new();
        buffers.hdr.set_str("HTTP/1.1 200 OK\r\n\r\n");
        buffers
            .body
            .set_str("long enough to remain partially transmitted");
        let start = u32::MAX - 30;
        let mut stalled = ResponseTx::new(ResponseBody::Buffer, start, &buffers).unwrap();
        assert_eq!(
            stalled.poll(start.wrapping_add(2_999), &mut buffers, |_| Ok(0)),
            Ok(false)
        );
        assert_eq!(
            stalled.poll(start.wrapping_add(3_000), &mut buffers, |_| Ok(1)),
            Err(HalError::Timeout)
        );
        assert_eq!(stalled.header_at, 0);

        let mut slow = ResponseTx::new(ResponseBody::Buffer, start, &buffers).unwrap();
        for elapsed in [2_500, 5_000, 7_500, 10_000, 12_500] {
            assert_eq!(
                slow.poll(start.wrapping_add(elapsed), &mut buffers, |_| Ok(1)),
                Ok(false)
            );
        }
        assert_eq!(
            slow.poll(start.wrapping_add(15_000), &mut buffers, |_| Ok(1)),
            Err(HalError::Timeout)
        );
    }

    #[test]
    fn invalid_asset_or_overreported_send_is_explicit_error() {
        static INVALID: FlashAsset = FlashAsset {
            words: &[0],
            byte_len: 5,
        };
        let mut chunk = [0; 7];
        assert_eq!(INVALID.read_chunk(0, &mut chunk), 0);

        let mut buffers = HttpBuffers::new();
        buffers.hdr.set_str("HTTP/1.1 204 No Content\r\n\r\n");
        assert!(matches!(
            ResponseTx::new(ResponseBody::FlashPair(&INVALID, &SECOND), 0, &buffers),
            Err(HalError::ProtocolError)
        ));
        let mut tx = ResponseTx::new(ResponseBody::Empty, 0, &buffers).unwrap();
        assert_eq!(
            tx.poll(1, &mut buffers, |bytes| Ok(bytes.len() + 1)),
            Err(HalError::ProtocolError)
        );
        assert_eq!(tx.header_at, 0);
    }
}
