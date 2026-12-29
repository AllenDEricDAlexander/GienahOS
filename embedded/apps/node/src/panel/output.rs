//! Shared, bounded encoding for local HTTP and MQTT. All strings passed here
//! are constants or validated ASCII identifiers. No network-supplied text is
//! interpolated into JSON.
use super::{command::Command, log::Record, Identity, Policy};
use crate::config::DEVICE_ID;
use core::fmt::{self, Write};
use gienah_service::{
    json::FixedStr,
    panel_link::{write_base64_strip, GatewaySnapshot, GatewayVision, HistoryStats, Sample},
};

struct Checked<'a, const N: usize>(&'a mut FixedStr<N>);
impl<const N: usize> Write for Checked<'_, N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > N - self.0.len {
            return Err(fmt::Error);
        }
        self.0.write_str(s)
    }
}

/// Never transmit a truncated document, even when counters reach u32::MAX.
pub(super) fn encode<const N: usize>(
    buf: &mut FixedStr<N>,
    write: impl FnOnce(&mut dyn Write) -> fmt::Result,
) -> fmt::Result {
    buf.clear();
    if write(&mut Checked(buf)).is_err() {
        buf.clear();
        return Err(fmt::Error);
    }
    Ok(())
}

fn identity(out: &mut dyn Write, id: Identity) -> fmt::Result {
    write!(
        out,
        "{{\"deviceId\":\"{}\",\"gatewayBoot\":{},\"panelBoot\":{},\"session\":{}",
        DEVICE_ID, id.gateway, id.panel, id.session
    )
}

fn number(out: &mut dyn Write, v: Option<impl fmt::Display>) -> fmt::Result {
    match v {
        Some(n) => write!(out, "{}", n),
        None => out.write_str("null"),
    }
}
fn axes(out: &mut dyn Write, v: Option<[i32; 3]>) -> fmt::Result {
    match v {
        Some([x, y, z]) => write!(out, "[{},{},{}]", x, y, z),
        None => out.write_str("null"),
    }
}

fn sample(out: &mut dyn Write, s: &Sample) -> fmt::Result {
    write!(out, "{{\"brightness\":{},\"lightPct\":", s.brightness)?;
    number(out, s.light)?;
    write!(
        out,
        ",\"watchdog\":{},\"tasks\":{},\"tickMs\":{}",
        s.watchdog_ok, s.tasks, s.tick_ms
    )?;
    write!(
        out,
        ",\"heapUsed\":{},\"heapTotal\":{},\"mcuCentiC\":",
        s.heap_used, s.heap_total
    )?;
    number(out, s.mcu_temp)?;
    out.write_str(",\"mpuCentiC\":")?;
    number(out, s.motion_temp)?;
    out.write_str(",\"accelMg\":")?;
    axes(out, s.accel_mg)?;
    out.write_str(",\"gyroMdps\":")?;
    axes(out, s.gyro_mdps)?;
    write!(
        out,
        ",\"mode\":{},\"lights\":{},\"buzzer\":{},\"knob\":{}}}",
        s.mode, s.lights, s.buzzer, s.knob
    )
}

pub(super) fn telemetry(
    out: &mut dyn Write,
    s: &GatewaySnapshot,
    now: u32,
    local: Option<&Policy>,
    store_ack: bool,
) -> fmt::Result {
    identity(out, s.into())?;
    write!(
        out,
        ",\"gatewayTick\":{},\"online\":{},\"sampleAgeMs\":",
        now,
        s.sample.is_some()
    )?;
    number(out, s.sample_age_ms)?;
    out.write_str(",\"sample\":")?;
    if let Some(data) = &s.sample {
        sample(out, data)?;
    } else {
        out.write_str("null")?;
    }
    if store_ack && s.sample.is_some() {
        out.write_str(",\"storeAck\":true")?;
    }
    if let Some(p) = local {
        write!(
            out,
            ",\"busy\":{},\"lastCommand\":",
            p.updating || !p.history.can_enqueue(now)
        )?;
        if let Some(c) = p.history.latest() {
            command(out, c)?;
        } else {
            out.write_str("null")?;
        }
    }
    out.write_char('}')
}

#[cfg(feature = "mqtt")]
pub(super) fn history(out: &mut dyn Write, id: Identity, s: &Sample) -> fmt::Result {
    identity(out, id)?;
    out.write_str(",\"sample\":")?;
    sample(out, s)?;
    out.write_char('}')
}

pub(super) fn metrics(
    out: &mut dyn Write,
    s: &GatewaySnapshot,
    now: u32,
    drops: u32,
    history: HistoryStats,
) -> fmt::Result {
    identity(out, s.into())?;
    let t = &s.traffic;
    let c = &s.counters;
    write!(
        out,
        ",\"gatewayTick\":{},\"rxFrames\":{},\"txFrames\":{}",
        now, t.rx_frames, t.tx_frames
    )?;
    write!(
        out,
        ",\"rxBytes\":{},\"txBytes\":{},\"crcErrors\":{}",
        t.rx_bytes, t.tx_bytes, t.crc_errors
    )?;
    write!(
        out,
        ",\"formatErrors\":{},\"rxOverflow\":{},\"rxHighWater\":{}",
        t.format_errors.wrapping_add(c.invalid),
        t.uart.rx_overflow,
        t.uart.rx_high_water
    )?;
    write!(
        out,
        ",\"retries\":{},\"timeouts\":{},\"stale\":{},\"disconnects\":{}",
        c.retries, c.timeouts, c.stale, c.disconnects
    )?;
    out.write_str(",\"rttMs\":")?;
    number(out, c.ping_rtt_ms.filter(|_| s.sample.is_some()))?;
    out.write_str(",\"rttMaxMs\":")?;
    number(out, s.rtt_max_ms)?;
    write!(out, ",\"historyCapacity\":{},\"historyPending\":{},\"historyDropped\":{},\"historyReplayed\":{}",
        history.capacity, history.pending, history.dropped, history.replayed)?;
    write!(out, ",\"logDrops\":{},\"panel\":", drops)?;
    if let Some(p) = s.panel {
        write!(
            out,
            "{{\"rxFrames\":{},\"txFrames\":{},\"crcErrors\":{}",
            p.rx_frames, p.tx_frames, p.crc_errors
        )?;
        write!(
            out,
            ",\"formatErrors\":{},\"rxOverflow\":{}",
            p.format_errors, p.rx_overflow
        )?;
        write!(
            out,
            ",\"duplicates\":{},\"applied\":{},\"stale\":{}}}",
            p.duplicates, p.applied, p.stale
        )?;
    } else {
        out.write_str("null")?;
    }
    out.write_char('}')
}

pub(super) fn event(out: &mut dyn Write, e: &Record, local: bool) -> fmt::Result {
    if local {
        write!(
            out,
            "{{\"panelBoot\":{},\"session\":{}",
            e.identity.panel, e.identity.session
        )?;
    } else {
        identity(out, e.identity)?;
    }
    write!(
        out,
        ",\"gatewayTick\":{},\"eventId\":{},\"source\":\"{}\"",
        e.tick,
        e.id,
        e.path.source()
    )?;
    write!(
        out,
        ",\"direction\":\"{}\",\"kind\":\"{}\",\"level\":\"{}\",\"seq\":",
        e.path.direction(),
        e.kind,
        e.level()
    )?;
    number(out, (e.seq != 0).then_some(e.seq))?;
    out.write_str(",\"value\":")?;
    number(out, e.value)?;
    out.write_str(",\"commandId\":")?;
    if e.command_id.len != 0 {
        write!(out, "\"{}\"", e.command_id.as_str())?;
    } else {
        out.write_str("null")?;
    }
    out.write_char('}')
}

pub(super) fn command(out: &mut dyn Write, c: &Command) -> fmt::Result {
    let source = if c.remote { "server" } else { "web" };
    write!(
        out,
        "{{\"commandId\":\"{}\",\"source\":\"{}\",\"status\":\"{}\"",
        c.id.as_str(),
        source,
        c.status.name()
    )?;
    write!(
        out,
        ",\"requestedValue\":{},\"seq\":{},\"actualValue\":",
        c.target, c.seq
    )?;
    number(out, c.actual)?;
    write!(
        out,
        ",\"gatewayBoot\":{},\"panelBoot\":{},\"session\":{}",
        c.identity.gateway, c.identity.panel, c.identity.session
    )?;
    out.write_char('}')
}

#[cfg(feature = "mqtt")]
pub(super) fn ack(out: &mut dyn Write, c: &Command) -> fmt::Result {
    identity(out, c.identity)?;
    write!(
        out,
        ",\"commandId\":\"{}\",\"type\":\"PANEL_BRIGHTNESS\",\"seq\":{}",
        c.id.as_str(),
        c.seq
    )?;
    write!(
        out,
        ",\"status\":\"{}\",\"success\":{},\"value\":",
        c.status.name(),
        c.status == super::State::Applied
    )?;
    number(out, c.actual)?;
    write!(out, ",\"message\":\"{}\"}}", c.status.name())
}

#[inline(never)]
pub(super) fn vision(
    out: &mut dyn Write,
    id: Identity,
    now: u32,
    v: &GatewayVision,
    with_device: bool,
) -> fmt::Result {
    if with_device {
        identity(out, id)?;
    } else {
        write!(
            out,
            "{{\"gatewayBoot\":{},\"panelBoot\":{},\"session\":{}",
            id.gateway, id.panel, id.session
        )?;
    }
    let Some(meta) = v.meta(now) else {
        return out.write_str(",\"online\":false,\"mode\":\"OFFLINE\",\"status\":\"NO_FACE\",\"uid\":0,\"step\":0,\"db\":0,\"fps\":0,\"dist\":0,\"frame\":0,\"box\":null,\"strip\":null,\"b64\":null}");
    };
    write!(
        out,
        ",\"online\":true,\"frame\":{},\"mode\":\"{}\",\"status\":\"{}\",\"uid\":{},\"step\":{},\"db\":{},\"fps\":{},\"dist\":{},\"box\":",
        meta.frame_id,
        meta.mode.name(),
        meta.status.name(),
        meta.uid,
        meta.enroll_step,
        meta.db_count,
        meta.fps_tenths,
        meta.dist
    )?;
    if let Some([x, y, w, h]) = meta.box_rect {
        write!(out, "[{},{},{},{}]", x, y, w, h)?;
    } else {
        out.write_str("null")?;
    }
    if let Some(strip) = v.ready_strip(now) {
        write!(out, ",\"strip\":{},\"b64\":\"", strip.strip)?;
        write_base64_strip(&strip.pixels, out)?;
        out.write_char('"')?;
    } else {
        out.write_str(",\"strip\":null,\"b64\":null")?;
    }
    out.write_char('}')
}
