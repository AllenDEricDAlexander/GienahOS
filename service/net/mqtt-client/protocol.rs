//! MQTT 3.1.1 packet codec and bounded frame decoder.
//! The client publishes and subscribes at QoS 0. Decoding a packet that
//! carries a packet identifier does not imply QoS 1 delivery support.

pub const MQTT_PKT_CONNECT: u8 = 0x10;
pub const MQTT_PKT_CONNACK: u8 = 0x20;
pub const MQTT_PKT_PUBLISH: u8 = 0x30;
pub const MQTT_PKT_SUBSCRIBE: u8 = 0x82;
pub const MQTT_PKT_SUBACK: u8 = 0x90;
pub const MQTT_PKT_PINGREQ: u8 = 0xC0;
pub const MQTT_PKT_PINGRESP: u8 = 0xD0;
pub const MQTT_PKT_DISCONNECT: u8 = 0xE0;

/// Encode MQTT 3.1.1 variable-length Remaining Length (`1..=4` bytes).
pub fn encode_remaining_len(mut len: usize, out: &mut [u8]) -> Option<usize> {
    let mut idx = 0usize;
    loop {
        if idx >= 4 || idx >= out.len() {
            return None;
        }
        let mut encoded = (len & 0x7F) as u8;
        len >>= 7;
        if len > 0 {
            encoded |= 0x80;
        }
        out[idx] = encoded;
        idx += 1;
        if len == 0 {
            return Some(idx);
        }
    }
}

/// Decode MQTT 3.1.1 variable-length Remaining Length from `buf`, returning `Some((value, header_bytes_used))`.
/// Returns `Ok(None)` if more header bytes are still needed, or `Err(())` on malformed >4-byte varint.
pub fn decode_remaining_len(buf: &[u8]) -> Result<Option<(usize, usize)>, ()> {
    let mut mult = 1usize;
    let mut value = 0usize;
    for (i, &b) in buf.iter().take(4).enumerate() {
        value += ((b & 0x7F) as usize) * mult;
        if (b & 0x80) == 0 {
            return Ok(Some((value, i + 1)));
        }
        mult *= 128;
    }
    if buf.len() >= 4 {
        Err(())
    } else {
        Ok(None)
    }
}

fn write_mqtt_utf8(s: &[u8], dst: &mut [u8], pos: &mut usize) -> Option<()> {
    if s.len() > u16::MAX as usize || *pos + 2 + s.len() > dst.len() {
        return None;
    }
    let len_be = (s.len() as u16).to_be_bytes();
    dst[*pos] = len_be[0];
    dst[*pos + 1] = len_be[1];
    *pos += 2;
    dst[*pos..*pos + s.len()].copy_from_slice(s);
    *pos += s.len();
    Some(())
}

pub struct MqttWill<'a> {
    pub topic: &'a str,
    pub payload: &'a [u8],
    pub qos: u8,
    pub retain: bool,
}

/// Encode an MQTT 3.1.1 `CONNECT` packet with optional Last Will & Testament (`CleanSession = 1`).
pub fn encode_connect(
    client_id: &str,
    keep_alive_sec: u16,
    will: Option<MqttWill<'_>>,
    out: &mut [u8],
) -> Option<usize> {
    let mut rem_len = 10 + (2 + client_id.len()); // 10-byte MQTT 3.1.1 variable header
    let mut flags: u8 = 0x02; // CleanSession = 1
    if let Some(ref w) = will {
        flags |= 0x04 | ((w.qos & 0x03) << 3);
        if w.retain {
            flags |= 0x20;
        }
        rem_len += (2 + w.topic.len()) + (2 + w.payload.len());
    }

    if out.len() < 6 + rem_len {
        return None;
    }
    out[0] = MQTT_PKT_CONNECT;
    let var_n = encode_remaining_len(rem_len, &mut out[1..5])?;
    let mut pos = 1 + var_n;

    // Protocol Name "MQTT" + Protocol Level 4 (3.1.1) + Flags + KeepAlive
    write_mqtt_utf8(b"MQTT", out, &mut pos)?;
    out[pos] = 0x04;
    out[pos + 1] = flags;
    let ka = keep_alive_sec.to_be_bytes();
    out[pos + 2] = ka[0];
    out[pos + 3] = ka[1];
    pos += 4;

    // Payload: ClientId, [WillTopic, WillMessage]
    write_mqtt_utf8(client_id.as_bytes(), out, &mut pos)?;
    if let Some(w) = will {
        write_mqtt_utf8(w.topic.as_bytes(), out, &mut pos)?;
        write_mqtt_utf8(w.payload, out, &mut pos)?;
    }
    Some(pos)
}

/// Encode an MQTT 3.1.1 `SUBSCRIBE` packet (`QoS 0/1`).
pub fn encode_subscribe(
    packet_id: u16,
    topic_filter: &str,
    qos: u8,
    out: &mut [u8],
) -> Option<usize> {
    let rem_len = 2 + (2 + topic_filter.len()) + 1;
    if out.len() < 6 + rem_len {
        return None;
    }
    out[0] = MQTT_PKT_SUBSCRIBE;
    let var_n = encode_remaining_len(rem_len, &mut out[1..5])?;
    let mut pos = 1 + var_n;

    let pid = packet_id.to_be_bytes();
    out[pos] = pid[0];
    out[pos + 1] = pid[1];
    pos += 2;

    write_mqtt_utf8(topic_filter.as_bytes(), out, &mut pos)?;
    out[pos] = qos & 0x03;
    pos += 1;
    Some(pos)
}

/// Encode an MQTT 3.1.1 `PUBLISH` (QoS 0) packet with optional `retain`.
pub fn encode_publish(topic: &str, payload: &[u8], retain: bool, out: &mut [u8]) -> Option<usize> {
    let rem_len = (2 + topic.len()) + payload.len();
    if out.len() < 6 + rem_len {
        return None;
    }
    out[0] = MQTT_PKT_PUBLISH | (retain as u8);
    let var_n = encode_remaining_len(rem_len, &mut out[1..5])?;
    let mut pos = 1 + var_n;

    write_mqtt_utf8(topic.as_bytes(), out, &mut pos)?;
    out[pos..pos + payload.len()].copy_from_slice(payload);
    pos += payload.len();
    Some(pos)
}

#[inline]
pub const fn encode_pingreq() -> [u8; 2] {
    [MQTT_PKT_PINGREQ, 0x00]
}

#[inline]
pub const fn encode_disconnect() -> [u8; 2] {
    [MQTT_PKT_DISCONNECT, 0x00]
}

/// Parsed inbound MQTT packet borrowed from a scratch slice.
#[derive(Debug, PartialEq, Eq)]
pub enum InboundMqttPacket<'a> {
    ConnAck { return_code: u8 },
    SubAck { packet_id: u16 },
    Publish { topic: &'a str, payload: &'a [u8] },
    PingResp,
    Other { pkt_type: u8 },
}

/// Parse a single complete MQTT packet of total byte length `1 + var_n + rem_len`.
pub fn parse_packet(frame: &[u8]) -> Result<InboundMqttPacket<'_>, ()> {
    if frame.len() < 2 {
        return Err(());
    }
    let first = frame[0];
    let pkt_type = first & 0xF0;
    let (rem_len, var_n) = decode_remaining_len(&frame[1..])?.ok_or(())?;
    let hdr_len = 1 + var_n;
    if frame.len() < hdr_len + rem_len {
        return Err(());
    }
    let body = &frame[hdr_len..hdr_len + rem_len];

    match pkt_type {
        MQTT_PKT_CONNACK => {
            if body.len() < 2 {
                return Err(());
            }
            Ok(InboundMqttPacket::ConnAck {
                return_code: body[1],
            })
        }
        MQTT_PKT_SUBACK => {
            if body.len() < 2 {
                return Err(());
            }
            let packet_id = u16::from_be_bytes([body[0], body[1]]);
            Ok(InboundMqttPacket::SubAck { packet_id })
        }
        MQTT_PKT_PUBLISH => {
            if body.len() < 2 {
                return Err(());
            }
            let topic_len = u16::from_be_bytes([body[0], body[1]]) as usize;
            let qos = (first >> 1) & 0x03;
            let pid_len = if qos > 0 { 2usize } else { 0usize };
            if body.len() < 2 + topic_len + pid_len {
                return Err(());
            }
            let topic = core::str::from_utf8(&body[2..2 + topic_len]).map_err(|_| ())?;
            let payload = &body[2 + topic_len + pid_len..];
            Ok(InboundMqttPacket::Publish { topic, payload })
        }
        MQTT_PKT_PINGRESP => Ok(InboundMqttPacket::PingResp),
        _ => Ok(InboundMqttPacket::Other { pkt_type }),
    }
}

/// Streaming MQTT frame accumulator tolerating arbitrary TCP segmentation / coalescing.
pub struct MqttStreamAccum<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> MqttStreamAccum<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub const fn remaining_capacity(&self) -> usize {
        N - self.len
    }

    /// Append bytes without losing any frame data on buffer overflow.
    pub fn try_push(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if bytes.len() > self.remaining_capacity() {
            return Err(());
        }
        self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }

    /// Compatibility entry point. An oversized packet clears the accumulator.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.try_push(bytes).is_err() {
            self.clear();
        }
    }

    /// Copy the next complete MQTT frame into `scratch`, shifting remaining bytes forward.
    pub fn next_frame<'a>(&mut self, scratch: &'a mut [u8]) -> Result<Option<&'a [u8]>, ()> {
        if self.len < 2 {
            return Ok(None);
        }
        let Some((rem_len, var_n)) = decode_remaining_len(&self.buf[1..self.len])? else {
            return Ok(None);
        };
        let total = 1 + var_n + rem_len;
        if total > N || total > scratch.len() {
            self.len = 0;
            return Err(());
        }
        if self.len < total {
            return Ok(None);
        }
        scratch[..total].copy_from_slice(&self.buf[..total]);
        let leftover = self.len - total;
        if leftover > 0 {
            self.buf.copy_within(total..self.len, 0);
        }
        self.len = leftover;
        Ok(Some(&scratch[..total]))
    }
}

impl<const N: usize> Default for MqttStreamAccum<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_segmented_frames_and_rejects_overflow() {
        let mut rx = MqttStreamAccum::<8>::new();
        let mut frame = [0; 8];
        rx.try_push(&[0x20, 0x02, 0x00]).unwrap();
        assert!(rx.next_frame(&mut frame).unwrap().is_none());
        assert_eq!(rx.try_push(&[0; 6]), Err(()));
        rx.try_push(&[0x00, 0xd0, 0x00]).unwrap();
        assert!(matches!(
            parse_packet(rx.next_frame(&mut frame).unwrap().unwrap()),
            Ok(InboundMqttPacket::ConnAck { return_code: 0 })
        ));
        assert!(matches!(
            parse_packet(rx.next_frame(&mut frame).unwrap().unwrap()),
            Ok(InboundMqttPacket::PingResp)
        ));
        assert!(rx.next_frame(&mut frame).unwrap().is_none());
    }
}
