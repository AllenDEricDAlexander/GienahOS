//! Product MQTT bridge. A serial RESULT is the only source of APPLIED.
//! The transport owns the encoded packet until its final byte is written.
use super::{
    command::{self, State},
    output, LinkState, GATEWAY,
};
use crate::mqtt::{
    telemetry::PAYLOAD_BYTES,
    topics::{TOPIC_ACK, TOPIC_HISTORY, TOPIC_LINK_EVENTS, TOPIC_LINK_METRICS, TOPIC_PANEL},
};
use gienah_hal::HalError;
use gienah_service::{json::FixedStr, mqtt_client::PacketWriter};

// Single-key, fixed-length server response. Reject trailing fields, signs,
// oversized numbers and any token not emitted by the paired broker.
fn receipt(json: &str) -> Option<[u32; 5]> {
    let mut parts = json
        .strip_prefix("{\"panelStored\":[")?
        .strip_suffix("]}")?
        .split(',');
    let mut values = [0; 5];
    for value in &mut values {
        let item = parts.next()?;
        if item.len() > 10 || !item.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *value = item.parse().ok()?;
    }
    (parts.next().is_none() && values[4] <= 1).then_some(values)
}

pub(crate) fn stored(now: u32, json: &str) {
    if let Some([gateway, panel, session, tick, replay]) = receipt(json) {
        let _ = GATEWAY.try_with(|g| {
            if let Some(ep) = g.endpoint.as_mut() {
                ep.sample_stored(now, gateway, panel, session, tick, replay == 1);
            }
        });
    }
}

pub(crate) fn receive(now: u32, json: &str, locked: bool, ack: &mut FixedStr<320>) -> bool {
    let Some(cmd) = command::parse(json) else {
        return false;
    };
    let outcome = GATEWAY
        .try_with(|g| {
            let endpoint = g.endpoint.as_ref()?;
            let p = &mut g.policy;
            let link = LinkState::from(&endpoint.snapshot(now));
            p.history.remote(now, link, cmd, locked || p.updating)
        })
        .flatten();
    outcome.is_some_and(|c| output::encode(ack, |out| output::ack(out, &c)).is_ok())
}

#[derive(Clone, Copy)]
enum Pending {
    Event(u32),
    Ack {
        seq: u16,
        session: u32,
        status: State,
    },
}

pub(crate) struct Publisher {
    last_sample: Option<u32>,
    last_metrics: Option<u32>,
    last_history: Option<(u32, u32)>,
    pending: Option<Pending>,
}

impl Publisher {
    pub const fn new() -> Self {
        Self {
            last_sample: None,
            last_metrics: None,
            last_history: None,
            pending: None,
        }
    }

    pub fn publish(
        &mut self,
        now: u32,
        buf: &mut FixedStr<PAYLOAD_BYTES>,
        writer: &mut PacketWriter<'_>,
    ) -> Result<(), HalError> {
        GATEWAY
            .try_with(|g| {
                let Some(ep) = g.endpoint.as_ref() else {
                    return Ok(());
                };
                let p = &mut g.policy;
                if let Some(c) = p.history.next_ack() {
                    output::encode(buf, |out| output::ack(out, c))
                        .map_err(|_| HalError::NoCapacity)?;
                    writer.publish(TOPIC_ACK, buf.as_bytes(), false)?;
                    self.pending = Some(Pending::Ack {
                        seq: c.seq,
                        session: c.identity.session,
                        status: c.status,
                    });
                } else if p.report_now
                    || self
                        .last_sample
                        .map_or(true, |t| now.wrapping_sub(t) >= 1000)
                {
                    output::encode(buf, |out| {
                        output::telemetry(
                            out,
                            &ep.snapshot(now),
                            now,
                            None,
                            ep.history_stats().capacity > 0,
                        )
                    })
                    .map_err(|_| HalError::NoCapacity)?;
                    writer.publish(TOPIC_PANEL, buf.as_bytes(), false)?;
                    self.last_sample = Some(now);
                    if p.report_now {
                        self.last_metrics = None;
                    }
                    p.report_now = false;
                } else if self
                    .last_metrics
                    .map_or(true, |t| now.wrapping_sub(t) >= 2000)
                {
                    output::encode(buf, |out| {
                        output::metrics(
                            out,
                            &ep.snapshot(now),
                            now,
                            p.log.drops,
                            ep.history_stats(),
                        )
                    })
                    .map_err(|_| HalError::NoCapacity)?;
                    writer.publish(TOPIC_LINK_METRICS, buf.as_bytes(), false)?;
                    self.last_metrics = Some(now);
                } else if let Some(e) = p.log.pending() {
                    output::encode(buf, |out| output::event(out, e, false))
                        .map_err(|_| HalError::NoCapacity)?;
                    writer.publish(TOPIC_LINK_EVENTS, buf.as_bytes(), false)?;
                    self.pending = Some(Pending::Event(e.id));
                } else if let Some(sample) = ep.history_sample(now) {
                    // One unconfirmed measurement, always behind live data and
                    // commands. TCP completion is not a database receipt.
                    if self.last_history.map_or(true, |(tick, sent)| {
                        tick != sample.tick_ms || now.wrapping_sub(sent) >= 1000
                    }) {
                        output::encode(buf, |out| output::history(out, p.link.identity, sample))
                            .map_err(|_| HalError::NoCapacity)?;
                        writer.publish(TOPIC_HISTORY, buf.as_bytes(), false)?;
                        self.last_history = Some((sample.tick_ms, now));
                    }
                }
                Ok(())
            })
            .unwrap_or(Ok(()))
    }

    pub fn published(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let _ =
            GATEWAY.try_with(|g| match pending {
                Pending::Event(id) => g.policy.log.published(id),
                Pending::Ack {
                    seq,
                    session,
                    status,
                } => {
                    // If the final RESULT arrived while a SENT packet drained,
                    // the updated record must still be published on the next poll.
                    if let Some(c) = g.policy.history.next_ack().filter(|c| {
                        c.seq == seq && c.identity.session == session && c.status == status
                    }) {
                        c.ack_pending = false;
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::receipt;

    #[test]
    fn only_accept_a_complete_store_receipt() {
        assert_eq!(
            receipt(r#"{"panelStored":[1,2,3,4294967295,0]}"#),
            Some([1, 2, 3, u32::MAX, 0])
        );
        assert_eq!(
            receipt(r#"{"panelStored":[1,2,3,0,1]}"#),
            Some([1, 2, 3, 0, 1])
        );
        for raw in [
            r#"{"panelStored":[1,2,3,4,2]}"#,
            r#"{"panelStored":[1,2,3,-4,1]}"#,
            r#"{"panelStored":[1,2,3,4,1],"commandId":"x"}"#,
            r#"{"panelStored":[1,2,3,4]}"#,
            r#"{"panelStored":[1,2,3,4,0,1]}"#,
            r#"{"panelStored":[1,2,3,4294967296,1]}"#,
        ] {
            assert_eq!(receipt(raw), None);
        }
    }
}
