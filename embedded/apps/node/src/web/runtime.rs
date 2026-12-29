//! Device-specific HTTP route adapter, cookies and Web Console responses.

use core::fmt::Write;
use gienah_hal::{HalError, WifiStationStatus};
use gienah_os_core::cell::SyncCell;
use gienah_service::http::{write_security_headers, ParsedHttpHeaders, ParsedHttpRequest};
use gienah_service::http_server::{
    http_reason, BodyBuffer, HeaderBuffer, HttpBuffers, HttpServer, RequestHandler,
    RequestProgress, ResponseBody, UploadDecision,
};

#[cfg(feature = "sdk-hosted")]
use super::routes::PendingAuth;
use super::routes::{self, handle_http_request, HttpAction};
use super::ui_assets::UI_HEAD_GZ;
use crate::with_iot_state;

// Exactly one shared group of buffers, usable both from the RTOS server
// task and the SDK's single polling runtime selected by the board.
static BUFFERS: SyncCell<HttpBuffers> = SyncCell::new(HttpBuffers::new());

pub struct HttpRuntime {
    server: HttpServer,
    handler: WebHandler,
}

impl HttpRuntime {
    pub const fn new() -> Self {
        Self {
            server: HttpServer::new(80),
            handler: WebHandler::new(),
        }
    }

    #[cfg_attr(all(feature = "panel-link", feature = "sdk-hosted"), inline(never))]
    pub fn poll(&mut self, now: u32, station: WifiStationStatus) {
        let _ = BUFFERS.try_with(|buffers| {
            let rebind =
                with_iot_state(|state| state.take_http_rebind(now, self.server.has_client()));
            if rebind {
                self.server.request_rebind();
            }
            self.server.poll(
                now,
                station.connected.then_some(station.ip),
                buffers,
                &mut self.handler,
            );
        });
    }
}

impl Default for HttpRuntime {
    fn default() -> Self {
        Self::new()
    }
}

struct WebHandler {
    #[cfg(feature = "sdk-hosted")]
    auth: Option<PendingAuth>,
}

impl WebHandler {
    const fn new() -> Self {
        Self {
            #[cfg(feature = "sdk-hosted")]
            auth: None,
        }
    }
}

impl RequestHandler for WebHandler {
    fn poll_request(
        &mut self,
        req: &ParsedHttpRequest<'_>,
        now: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<RequestProgress, HalError> {
        #[cfg(feature = "sdk-hosted")]
        let action = {
            if self.auth.is_none() {
                self.auth = PendingAuth::prepare(req, now);
            }
            if let Some(auth) = self.auth.as_mut() {
                let Some(proof) = auth.advance(req, now) else {
                    return Ok(RequestProgress::Pending);
                };
                routes::handle_http_request_with_proof(req, now, body, Some(&proof))
            } else {
                handle_http_request(req, now, body)
            }
        };

        #[cfg(not(feature = "sdk-hosted"))]
        let action = handle_http_request(req, now, body);

        let response = prepare_http_action(&action, body, req.accepts_gzip, header)?;
        Ok(RequestProgress::Ready(response))
    }

    fn begin_upload(
        &mut self,
        headers: &ParsedHttpHeaders<'_>,
        initial_body: &[u8],
        now: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<UploadDecision, HalError> {
        match routes::handle_ota_upload_begin(headers, initial_body, now, body) {
            None => Ok(UploadDecision::NotStreaming),
            Some(Ok(())) => Ok(UploadDecision::AcceptStream),
            Some(Err(action)) => {
                let resp = prepare_http_action(&action, body, headers.accepts_gzip, header)?;
                Ok(UploadDecision::Respond(resp))
            }
        }
    }

    fn write_upload(
        &mut self,
        chunk: &[u8],
        now: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<Option<ResponseBody>, HalError> {
        match routes::handle_ota_upload_chunk(chunk, now, body) {
            None => Ok(None),
            Some(action) => {
                let resp = prepare_http_action(&action, body, false, header)?;
                Ok(Some(resp))
            }
        }
    }

    fn finish_upload(
        &mut self,
        now: u32,
        header: &mut HeaderBuffer,
        body: &mut BodyBuffer,
    ) -> Result<ResponseBody, HalError> {
        let action = routes::handle_ota_upload_finish(now, body);
        prepare_http_action(&action, body, false, header)
    }

    fn abort_upload(&mut self) {
        routes::handle_ota_upload_abort();
    }

    fn reset(&mut self) {
        #[cfg(feature = "sdk-hosted")]
        {
            self.auth = None;
        }
    }
}

#[inline(never)]
fn prepare_http_action(
    action: &HttpAction,
    body_buf: &mut BodyBuffer,
    accepts_gzip: bool,
    hdr: &mut HeaderBuffer,
) -> Result<ResponseBody, HalError> {
    hdr.clear();
    let mut body = ResponseBody::Empty;
    match action {
        HttpAction::Empty204 => {
            let _ = write!(hdr, "HTTP/1.1 204 No Content\r\n");
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: 0\r\n\r\n");
        }
        HttpAction::ServiceUnavailable503 => {
            let msg = "设备存储不可用或配置损坏，请查看串口日志，避免自动重置密码。";
            let _ = write!(
                hdr,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain; charset=utf-8\r\n"
            );
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: {}\r\n\r\n{}", msg.len(), msg);
        }
        HttpAction::Redirect { location } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 303 See Other\r\nLocation: {}\r\nContent-Type: text/plain\r\n",
                location
            );
            write_security_headers(hdr);
            let _ = write!(hdr, "Content-Length: 11\r\n\r\nRedirecting");
        }
        HttpAction::Json {
            status,
            set_session_cookies,
            clear_cookies,
        } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\n",
                status,
                http_reason(*status)
            );
            write_security_headers(hdr);
            if let Some((sess, csrf)) = set_session_cookies {
                let ss = core::str::from_utf8(sess).unwrap_or("");
                let cs = core::str::from_utf8(csrf).unwrap_or("");
                let _ = write!(
                    hdr,
                    "Set-Cookie: ESPSESSID={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=3600\r\n\
                     Set-Cookie: GIENAH_CSRF={}; Path=/; SameSite=Strict; Max-Age=3600\r\n\
                     X-CSRF-Token: {}\r\n",
                    ss, cs, cs
                );
            } else if *clear_cookies {
                let _ = write!(
                    hdr,
                    "Set-Cookie: ESPSESSID=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0\r\n\
                     Set-Cookie: GIENAH_CSRF=; Path=/; SameSite=Strict; Max-Age=0\r\n"
                );
            }
            let _ = write!(hdr, "Content-Length: {}\r\n\r\n", body_buf.as_bytes().len());
            body = ResponseBody::Buffer;
        }
        HttpAction::HtmlPage {
            body_asset,
            plain_title,
            csrf_cookie,
        } => {
            let _ = write!(
                hdr,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n"
            );
            write_security_headers(hdr);
            if let Some(csrf) = csrf_cookie {
                let cs = core::str::from_utf8(csrf).unwrap_or("");
                let _ = write!(
                    hdr,
                    "Set-Cookie: GIENAH_CSRF={}; Path=/; SameSite=Strict; Max-Age=3600\r\n\
                     X-CSRF-Token: {}\r\n",
                    cs, cs
                );
            }
            if accepts_gzip {
                let total_gz = UI_HEAD_GZ
                    .byte_len
                    .checked_add(body_asset.byte_len)
                    .ok_or(HalError::ProtocolError)?;
                let _ = write!(
                    hdr,
                    "Content-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
                    total_gz
                );
                body = ResponseBody::FlashPair(&UI_HEAD_GZ, body_asset);
            } else {
                body_buf.clear();
                let cs = csrf_cookie
                    .as_ref()
                    .and_then(|c| core::str::from_utf8(c).ok())
                    .unwrap_or("");
                let _ = write!(
                    body_buf,
                    "<!doctype html><html><head><meta name=\"csrf-token\" content=\"{}\"><title>{}</title></head><body><h1>{}</h1></body></html>",
                    cs, plain_title, plain_title
                );
                let _ = write!(hdr, "Content-Length: {}\r\n\r\n", body_buf.as_bytes().len());
                body = ResponseBody::Buffer;
            }
        }
    }
    Ok(body)
}
