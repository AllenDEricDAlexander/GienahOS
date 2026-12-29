//! Local, authenticated panel routes. The Web router checks the login,
//! password-change gate and CSRF cookie before entering this module.
use super::{
    command::{Command, State},
    output, Identity, LinkState, GATEWAY,
};
use core::fmt::{self, Write};
use gienah_service::http_server::BodyBuffer;

pub(crate) fn get(now: u32, path: &str, body: &mut BodyBuffer) -> Result<u16, u16> {
    GATEWAY
        .try_with(|g| {
            let endpoint = g.endpoint.as_ref().ok_or(503u16)?;
            let p = &g.policy;
            let snapshot = endpoint.snapshot(now);
            let encoded = match path {
                "/api/panel" => output::encode(body, |out| {
                    output::telemetry(out, &snapshot, now, Some(p), false)
                }),
                "/api/link" => output::encode(body, |out| {
                    output::metrics(out, &snapshot, now, p.log.drops, endpoint.history_stats())
                }),
                _ if path.starts_with("/api/panel/commands/") => {
                    let id = &path["/api/panel/commands/".len()..];
                    let c = p.history.find(id).ok_or(404u16)?;
                    output::encode(body, |out| output::command(out, c))
                }
                _ => {
                    let (before, id) = event_query(path)?;
                    output::encode(body, |out| events(out, p, before, id))
                }
            };
            encoded.map(|_| 200).map_err(|_| 500)
        })
        .unwrap_or(Err(503))
}

/// Command traces filter the small ring *before* pagination. The command
/// may have completed more than a page ago when a user opens its trace.
pub(super) fn event_query(path: &str) -> Result<(Option<u32>, Option<&str>), u16> {
    let tail = path.strip_prefix("/api/link/events").ok_or(404u16)?;
    let (cursor, id) = if let Some(trace) = tail.strip_prefix("/command/") {
        let (id, cursor) = trace.split_at(trace.find('/').unwrap_or(trace.len()));
        if !super::command::valid_id(id) {
            return Err(400);
        }
        (cursor, Some(id))
    } else {
        (tail, None)
    };
    let before = if cursor.is_empty() {
        None
    } else {
        let n = cursor.strip_prefix('/').ok_or(400u16)?;
        if !n.bytes().all(|b| b.is_ascii_digit()) {
            return Err(400);
        }
        Some(n.parse::<u32>().ok().filter(|&n| n != 0).ok_or(400u16)?)
    };
    Ok((before, id))
}

pub(super) fn events(
    out: &mut dyn Write,
    p: &super::Policy,
    before: Option<u32>,
    id: Option<&str>,
) -> fmt::Result {
    out.write_str("{\"items\":[")?;
    let mut iter = p
        .log
        .recent(before)
        .filter(|e| id.is_none() || Some(e.command_id.as_str()) == id);
    let mut last = 0;
    for item in iter.by_ref().take(3) {
        if last != 0 {
            out.write_char(',')?;
        }
        output::event(out, item, true)?;
        last = item.id;
    }
    write!(out, "],\"logDrops\":{},\"nextBefore\":", p.log.drops)?;
    if iter.next().is_some() {
        write!(out, "{}", last)?;
    } else {
        out.write_str("null")?;
    }
    out.write_char('}')
}

/// A direct value-only request targets the current panel. The shipped
/// console always pins the full identity it observed when editing.
fn parse_brightness(form: &str) -> Option<(u8, Option<Identity>)> {
    let mut value = None;
    let mut expected = Identity::default();
    for field in form.split('&') {
        let (key, raw) = field.split_once('=')?;
        if raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = raw.parse::<u32>().ok()?;
        match key {
            "value" if raw.len() <= 3 && n <= 100 && value.is_none() => value = Some(n as u8),
            "gatewayBoot" if expected.gateway == 0 && n != 0 => expected.gateway = n,
            "panelBoot" if expected.panel == 0 && n != 0 => expected.panel = n,
            "session" if expected.session == 0 && n != 0 => expected.session = n,
            _ => return None,
        }
    }
    let id = match (expected.gateway, expected.panel, expected.session) {
        (0, 0, 0) => None,
        (0, _, _) | (_, 0, _) | (_, _, 0) => return None,
        _ => Some(expected),
    };
    Some((value?, id))
}

pub(crate) fn submit(now: u32, form: &str, body: &mut BodyBuffer) -> Result<u16, u16> {
    let (v, expected) = parse_brightness(form).ok_or(400u16)?;
    GATEWAY
        .try_with(|g| {
            let link = LinkState::from(&g.endpoint.as_ref().ok_or(503u16)?.snapshot(now));
            if g.policy.updating || expected.is_some_and(|id| id != link.identity) {
                return Err(409);
            }
            let c = g
                .policy
                .history
                .enqueue(now, link, Command::new(link.identity, now, v))
                .map_err(|status| match status {
                    State::Offline => 503u16,
                    _ => 409u16,
                })?;
            output::encode(body, |out| {
                write!(
                    out,
                    "{{\"ok\":true,\"status\":\"PENDING\",\"commandId\":\"{}\"}}",
                    c.id.as_str()
                )
            })
            .map_err(|_| 500u16)?;
            Ok(202)
        })
        .unwrap_or(Err(503))
}

#[cfg(test)]
#[test]
fn form_checks_the_whole_identity_or_explicit_value_only() {
    assert_eq!(parse_brightness("value=0"), Some((0, None)));
    assert_eq!(
        parse_brightness("session=4&gatewayBoot=4294967295&value=87&panelBoot=9"),
        Some((
            87,
            Some(Identity {
                gateway: u32::MAX,
                panel: 9,
                session: 4
            })
        ))
    );
    for invalid in [
        "value=",
        "value=+1",
        "value=-0",
        "value=22.5",
        "value=256",
        "value=101",
        "value=2&value=3",
        "value=2&session=1",
        "value=2&gatewayBoot=0&panelBoot=2&session=3",
        "value=2&gatewayBoot=1&panelBoot=2&session=3&session=3",
        "value=2&gatewayBoot=4294967296&panelBoot=2&session=3",
        "value=2&gatewayBoot=1&panelBoot=2&session=3&extra=0",
    ] {
        assert_eq!(parse_brightness(invalid), None, "{invalid}");
    }
}
