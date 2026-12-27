//! Embedded `no_std` HTTP/1.1 Parser, URL-Form Decoder, Cookie/CSRF Helpers & Response Builder.

use core::fmt::Write;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct ParsedHttpHeaders<'a> {
    pub method: HttpMethod,
    pub path: &'a str,
    pub cookie: &'a str,
    pub csrf_token: &'a str,
    pub accepts_gzip: bool,
    pub content_length: usize,
    pub md5_hex: Option<[u8; 32]>,
}

#[derive(Debug)]
pub struct ParsedHttpRequest<'a> {
    pub method: HttpMethod,
    pub path: &'a str,
    pub cookie: &'a str,
    pub csrf_token: &'a str,
    pub accepts_gzip: bool,
    pub content_length: usize,
    pub body: &'a str,
}

/// Parse complete HTTP/1.1 request headers once `\r\n\r\n` has arrived, without
/// requiring the trailing payload bytes to be buffered or UTF-8 text.
pub fn try_parse_http_headers(raw: &[u8]) -> Option<(ParsedHttpHeaders<'_>, usize)> {
    let hdr_end = find_subslice(raw, b"\r\n\r\n")?;
    let body_start = hdr_end + 4;
    let hdr_str = core::str::from_utf8(&raw[..hdr_end]).ok()?;

    let mut lines = hdr_str.split("\r\n");
    let req_line = lines.next()?;
    let mut req_parts = req_line.split_whitespace();
    let method_s = req_parts.next()?;
    let raw_target = req_parts.next()?;
    let path = raw_target.split('?').next().unwrap_or(raw_target);

    let method = match method_s {
        "GET" => HttpMethod::Get,
        "POST" => HttpMethod::Post,
        _ => HttpMethod::Other,
    };

    let mut cookie = "";
    let mut csrf_token = "";
    let mut accepts_gzip = false;
    let mut content_length = None;
    let mut md5_hex: Option<[u8; 32]> = None;

    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("Cookie") {
                cookie = val;
            } else if name.eq_ignore_ascii_case("X-CSRF-Token") {
                csrf_token = val;
            } else if name.eq_ignore_ascii_case("Accept-Encoding") {
                if contains_ascii_case_insensitive(val, "gzip") {
                    accepts_gzip = true;
                }
            } else if name.eq_ignore_ascii_case("Content-Length") {
                let len = val.parse::<usize>().ok()?;
                if content_length.is_some_and(|previous| previous != len) {
                    return None;
                }
                content_length = Some(len);
            } else if name.eq_ignore_ascii_case("X-OTA-MD5") || name.eq_ignore_ascii_case("x-MD5") {
                if val.len() != 32 || !val.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                let mut digest = [0u8; 32];
                digest.copy_from_slice(val.as_bytes());
                if md5_hex.is_some_and(|prev| !prev.eq_ignore_ascii_case(&digest)) {
                    return None;
                }
                md5_hex = Some(digest);
            } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
                return None; // Chunked encodings are not supported by this bounded parser.
            }
        }
    }

    Some((
        ParsedHttpHeaders {
            method,
            path,
            cookie,
            csrf_token,
            accepts_gzip,
            content_length: content_length.unwrap_or(0),
            md5_hex,
        },
        body_start,
    ))
}

/// Check if `raw` contains a complete HTTP/1.1 request (`\r\n\r\n` header terminator + `Content-Length` body bytes).
pub fn try_parse_http_request(raw: &[u8]) -> Option<ParsedHttpRequest<'_>> {
    let (headers, body_start) = try_parse_http_headers(raw)?;
    let body_end = body_start.checked_add(headers.content_length)?;
    let body = core::str::from_utf8(raw.get(body_start..body_end)?).ok()?;

    Some(ParsedHttpRequest {
        method: headers.method,
        path: headers.path,
        cookie: headers.cookie,
        csrf_token: headers.csrf_token,
        accepts_gzip: headers.accepts_gzip,
        content_length: headers.content_length,
        body,
    })
}

pub fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=(haystack.len() - needle.len())).find(|&i| &haystack[i..i + needle.len()] == needle)
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || hb.len() < nb.len() {
        return false;
    }
    for i in 0..=(hb.len() - nb.len()) {
        if hb[i..i + nb.len()].eq_ignore_ascii_case(nb) {
            return true;
        }
    }
    false
}

/// Extract a named cookie value (e.g. `"ESPSESSID"`) from an HTTP `Cookie` header.
pub fn extract_cookie<'a>(cookie_hdr: &'a str, name: &str) -> Option<&'a str> {
    for pair in cookie_hdr.split(';') {
        let pair = pair.trim();
        if let Some(rest) = pair.strip_prefix(name) {
            if let Some(val) = rest.strip_prefix('=') {
                return Some(val.trim());
            }
        }
    }
    None
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Extract & percent-decode an `application/x-www-form-urlencoded` field (`+` -> `' '`, `%XX` -> byte).
pub fn extract_form_field<'a>(body: &str, key: &str, out: &'a mut [u8]) -> Option<&'a str> {
    for pair in body.trim().split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            let vb = v.as_bytes();
            let mut i = 0usize;
            let mut w = 0usize;
            while i < vb.len() {
                if w >= out.len() {
                    return None;
                }
                if vb[i] == b'+' {
                    out[w] = b' ';
                    w += 1;
                    i += 1;
                } else if vb[i] == b'%' {
                    let hi = hex_nibble(*vb.get(i + 1)?)?;
                    let lo = hex_nibble(*vb.get(i + 2)?)?;
                    out[w] = (hi << 4) | lo;
                    w += 1;
                    i += 3;
                } else {
                    out[w] = vb[i];
                    w += 1;
                    i += 1;
                }
            }
            return core::str::from_utf8(&out[..w]).ok();
        }
    }
    None
}

/// Write standard hardened HTTP security headers.
pub fn write_security_headers(out: &mut dyn Write) {
    let _ = out.write_str(
        "Cache-Control: no-store, max-age=0\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'\r\n\
         Connection: close\r\n",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_overflow_conflicting_length_and_truncated_form() {
        assert!(try_parse_http_request(
            b"POST / HTTP/1.1\r\nContent-Length: 18446744073709551615\r\n\r\n"
        )
        .is_none());
        assert!(try_parse_http_request(
            b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nxy"
        )
        .is_none());
        assert!(
            try_parse_http_request(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n")
                .is_none()
        );
        assert!(try_parse_http_request(b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\nx").is_none());
        let mut out = [0u8; 4];
        assert_eq!(
            extract_form_field("name=ab%2B+", "name", &mut out),
            Some("ab+ ")
        );
        assert_eq!(extract_form_field("name=12345", "name", &mut out), None);
        assert_eq!(extract_form_field("name=a%X0", "name", &mut out), None);
    }
}
