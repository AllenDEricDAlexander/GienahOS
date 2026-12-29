//! Minimal, strict MQTT 3.1.1 wire codec supporting CONNECT, CONNACK, PUBLISH (QoS 0/1),
//! PUBACK, SUBSCRIBE, SUBACK, UNSUBSCRIBE, UNSUBACK, PINGREQ, PINGRESP, and DISCONNECT.

use bytes::{Buf, BufMut, Bytes, BytesMut};

const MAX_PACKET_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone)]
pub struct LastWill {
    pub topic: String,
    pub payload: Bytes,
    pub qos: u8,
    pub retain: bool,
}

#[derive(Debug, Clone)]
pub struct ConnectPacket {
    pub client_id: String,
    pub clean_session: bool,
    pub keep_alive_secs: u16,
    pub will: Option<LastWill>,
}

#[derive(Debug, Clone)]
pub struct PublishPacket {
    pub topic: String,
    pub pkid: Option<u16>,
    pub payload: Bytes,
    pub qos: u8,
    pub retain: bool,
}

#[derive(Debug, Clone)]
pub enum MqttPacket {
    Connect(ConnectPacket),
    ConnAck {
        return_code: u8,
    },
    Publish(PublishPacket),
    PubAck {
        pkid: u16,
    },
    Subscribe {
        pkid: u16,
        filters: Vec<(String, u8)>,
    },
    SubAck {
        pkid: u16,
        return_codes: Vec<u8>,
    },
    Unsubscribe {
        pkid: u16,
        filters: Vec<String>,
    },
    UnsubAck {
        pkid: u16,
    },
    PingReq,
    PingResp,
    Disconnect,
}

#[derive(Debug)]
pub enum CodecError {
    Malformed(&'static str),
    UnsupportedProtocol,
    PacketTooLarge,
}

pub fn decode_packet(src: &mut BytesMut) -> Result<Option<MqttPacket>, CodecError> {
    if src.len() < 2 {
        return Ok(None);
    }
    let first = src[0];
    let mut rem_len: usize = 0;
    let mut mult: usize = 1;
    let mut idx: usize = 1;
    loop {
        if idx >= src.len() {
            return Ok(None);
        }
        let b = src[idx];
        rem_len += ((b & 0x7F) as usize) * mult;
        idx += 1;
        if (b & 0x80) == 0 {
            break;
        }
        if idx > 4 {
            return Err(CodecError::Malformed("remaining length exceeds 4 bytes"));
        }
        mult *= 128;
    }

    if rem_len > MAX_PACKET_SIZE {
        return Err(CodecError::PacketTooLarge);
    }
    let total_len = idx + rem_len;
    if src.len() < total_len {
        return Ok(None);
    }

    let mut frame = src.split_to(total_len);
    frame.advance(idx);
    let pkt_type = first >> 4;
    let flags = first & 0x0F;

    match pkt_type {
        1 => {
            let proto = read_mqtt_str(&mut frame)?;
            if frame.remaining() < 4 {
                return Err(CodecError::Malformed("truncated CONNECT header"));
            }
            let level = frame.get_u8();
            if !((proto == "MQTT" && level == 4) || (proto == "MQIsdp" && level == 3)) {
                return Err(CodecError::UnsupportedProtocol);
            }
            let conn_flags = frame.get_u8();
            let keep_alive_secs = frame.get_u16();
            let clean_session = (conn_flags & 0x02) != 0;
            let will_flag = (conn_flags & 0x04) != 0;
            let will_qos = (conn_flags >> 3) & 0x03;
            let will_retain = (conn_flags & 0x20) != 0;
            let has_username = (conn_flags & 0x80) != 0;
            let has_password = (conn_flags & 0x40) != 0;

            let client_id = read_mqtt_str(&mut frame)?;
            let will = if will_flag {
                let topic = read_mqtt_str(&mut frame)?;
                let payload = read_mqtt_bytes(&mut frame)?;
                Some(LastWill {
                    topic,
                    payload,
                    qos: will_qos,
                    retain: will_retain,
                })
            } else {
                None
            };
            if has_username {
                let _ = read_mqtt_bytes(&mut frame)?;
            }
            if has_password {
                let _ = read_mqtt_bytes(&mut frame)?;
            }
            Ok(Some(MqttPacket::Connect(ConnectPacket {
                client_id,
                clean_session,
                keep_alive_secs,
                will,
            })))
        }
        3 => {
            let retain = (flags & 0x01) != 0;
            let qos = (flags >> 1) & 0x03;
            if qos > 1 {
                return Err(CodecError::Malformed("QoS 2 not supported"));
            }
            let topic = read_mqtt_str(&mut frame)?;
            if topic.is_empty() || topic.contains('+') || topic.contains('#') {
                return Err(CodecError::Malformed("invalid PUBLISH topic"));
            }
            let pkid = if qos > 0 {
                if frame.remaining() < 2 {
                    return Err(CodecError::Malformed("missing PUBLISH packet id"));
                }
                Some(frame.get_u16())
            } else {
                None
            };
            let payload = frame.freeze();
            Ok(Some(MqttPacket::Publish(PublishPacket {
                topic,
                pkid,
                payload,
                qos,
                retain,
            })))
        }
        4 => {
            if frame.remaining() < 2 {
                return Err(CodecError::Malformed("truncated PUBACK"));
            }
            Ok(Some(MqttPacket::PubAck {
                pkid: frame.get_u16(),
            }))
        }
        8 => {
            if frame.remaining() < 2 {
                return Err(CodecError::Malformed("truncated SUBSCRIBE"));
            }
            let pkid = frame.get_u16();
            let mut filters = Vec::new();
            while frame.has_remaining() {
                let filter = read_mqtt_str(&mut frame)?;
                if !frame.has_remaining() {
                    return Err(CodecError::Malformed("missing SUBSCRIBE qos"));
                }
                let req_qos = frame.get_u8() & 0x03;
                filters.push((filter, req_qos.min(1)));
            }
            if filters.is_empty() {
                return Err(CodecError::Malformed("empty SUBSCRIBE"));
            }
            Ok(Some(MqttPacket::Subscribe { pkid, filters }))
        }
        10 => {
            if frame.remaining() < 2 {
                return Err(CodecError::Malformed("truncated UNSUBSCRIBE"));
            }
            let pkid = frame.get_u16();
            let mut filters = Vec::new();
            while frame.has_remaining() {
                filters.push(read_mqtt_str(&mut frame)?);
            }
            Ok(Some(MqttPacket::Unsubscribe { pkid, filters }))
        }
        12 => Ok(Some(MqttPacket::PingReq)),
        14 => Ok(Some(MqttPacket::Disconnect)),
        _ => Err(CodecError::Malformed("unexpected client packet type")),
    }
}

pub fn encode_packet(pkt: &MqttPacket, dst: &mut BytesMut) {
    match pkt {
        MqttPacket::ConnAck { return_code } => {
            dst.put_slice(&[0x20, 0x02, 0x00, *return_code]);
        }
        MqttPacket::Publish(p) => {
            let qos = p.qos.min(1);
            let mut first = 0x30 | ((qos & 0x03) << 1);
            if p.retain {
                first |= 0x01;
            }
            let pkid_len = if qos > 0 { 2 } else { 0 };
            let rem_len = 2 + p.topic.len() + pkid_len + p.payload.len();
            dst.put_u8(first);
            put_remaining_len(dst, rem_len);
            dst.put_u16(p.topic.len() as u16);
            dst.put_slice(p.topic.as_bytes());
            if qos > 0 {
                dst.put_u16(p.pkid.unwrap_or(1));
            }
            dst.put_slice(&p.payload);
        }
        MqttPacket::PubAck { pkid } => {
            dst.put_slice(&[0x40, 0x02]);
            dst.put_u16(*pkid);
        }
        MqttPacket::SubAck { pkid, return_codes } => {
            dst.put_u8(0x90);
            put_remaining_len(dst, 2 + return_codes.len());
            dst.put_u16(*pkid);
            dst.put_slice(return_codes);
        }
        MqttPacket::UnsubAck { pkid } => {
            dst.put_slice(&[0xB0, 0x02]);
            dst.put_u16(*pkid);
        }
        MqttPacket::PingResp => {
            dst.put_slice(&[0xD0, 0x00]);
        }
        _ => {}
    }
}

pub fn topic_matches(filter: &str, topic: &str) -> bool {
    if filter == "#" {
        return true;
    }
    let mut f_parts = filter.split('/').peekable();
    let mut t_parts = topic.split('/').peekable();

    while let Some(fp) = f_parts.next() {
        if fp == "#" {
            return f_parts.peek().is_none();
        }
        let Some(tp) = t_parts.next() else {
            return false;
        };
        if fp != "+" && fp != tp {
            return false;
        }
    }
    t_parts.peek().is_none()
}

fn read_mqtt_bytes(buf: &mut BytesMut) -> Result<Bytes, CodecError> {
    if buf.remaining() < 2 {
        return Err(CodecError::Malformed("truncated length prefix"));
    }
    let len = buf.get_u16() as usize;
    if buf.remaining() < len {
        return Err(CodecError::Malformed("truncated field payload"));
    }
    Ok(buf.split_to(len).freeze())
}

fn read_mqtt_str(buf: &mut BytesMut) -> Result<String, CodecError> {
    let raw = read_mqtt_bytes(buf)?;
    String::from_utf8(raw.to_vec()).map_err(|_| CodecError::Malformed("invalid UTF-8 string"))
}

fn put_remaining_len(dst: &mut BytesMut, mut len: usize) {
    loop {
        let mut digit = (len % 128) as u8;
        len /= 128;
        if len > 0 {
            digit |= 0x80;
        }
        dst.put_u8(digit);
        if len == 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mqtt_topic_wildcards_match_standard_filters() {
        assert!(topic_matches(
            "iot/devices/+/visits",
            "iot/devices/esp8266-001/visits"
        ));
        assert!(!topic_matches(
            "iot/devices/+/visits",
            "iot/devices/esp8266-001/status"
        ));
        assert!(topic_matches(
            "iot/devices/#",
            "iot/devices/esp8266-001/ota/progress"
        ));
        assert!(topic_matches("#", "iot/devices/esp8266-001/status"));
    }
}
