//! Bounded panel serial frame codec shared by the two firmware targets.
//!
//! Little-endian wire header: version, kind, sender boot ID, peer boot ID,
//! sequence number and payload length. CRC-16/CCITT-FALSE covers the header
//! and payload. COBS encodes the raw frame and zero terminates each frame.

pub const VERSION: u8 = 1;
pub const MAX_PAYLOAD: usize = 96;
const HEADER_BYTES: usize = 14;
const CRC_BYTES: usize = 2;
const MAX_RAW: usize = HEADER_BYTES + MAX_PAYLOAD + CRC_BYTES;
const MAX_ENCODED: usize = MAX_RAW + 1;
/// Maximum encoded frame length, including its zero delimiter.
pub const MAX_WIRE: usize = MAX_ENCODED + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    PayloadTooLong,
    BufferTooSmall,
    TooLong,
    Malformed,
    Version,
    Length,
    Crc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub boot_id: u32,
    pub peer_boot: u32,
    pub seq: u16,
    payload_len: usize,
    payload: [u8; MAX_PAYLOAD],
}

impl Frame {
    pub fn new(
        kind: u8,
        boot_id: u32,
        peer_boot: u32,
        seq: u16,
        payload: &[u8],
    ) -> Result<Self, Error> {
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::PayloadTooLong);
        }
        let mut frame = Self {
            kind,
            boot_id,
            peer_boot,
            seq,
            payload_len: payload.len(),
            payload: [0; MAX_PAYLOAD],
        };
        frame.payload[..payload.len()].copy_from_slice(payload);
        Ok(frame)
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload[..self.payload_len]
    }

    /// Write the complete COBS frame, including the zero delimiter.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        let data_len = HEADER_BYTES + self.payload_len;
        let raw_len = data_len + CRC_BYTES;
        // The raw frame is always shorter than 254 bytes, so COBS adds one
        // code byte regardless of how many zero bytes the frame contains.
        if out.len() < raw_len + 2 {
            return Err(Error::BufferTooSmall);
        }

        let mut raw = [0; MAX_RAW];
        raw[0] = VERSION;
        raw[1] = self.kind;
        raw[2..6].copy_from_slice(&self.boot_id.to_le_bytes());
        raw[6..10].copy_from_slice(&self.peer_boot.to_le_bytes());
        raw[10..12].copy_from_slice(&self.seq.to_le_bytes());
        raw[12..14].copy_from_slice(&(self.payload_len as u16).to_le_bytes());
        raw[HEADER_BYTES..data_len].copy_from_slice(self.payload());
        let crc = crc16_ccitt_false(&raw[..data_len]);
        raw[data_len..raw_len].copy_from_slice(&crc.to_le_bytes());
        Ok(cobs_encode(&raw[..raw_len], out))
    }

    fn decode(raw: &[u8]) -> Result<Self, Error> {
        if raw.len() < HEADER_BYTES + CRC_BYTES {
            return Err(Error::Malformed);
        }
        let data_len = raw.len() - CRC_BYTES;
        let expected_crc = u16::from_le_bytes([raw[data_len], raw[data_len + 1]]);
        if crc16_ccitt_false(&raw[..data_len]) != expected_crc {
            return Err(Error::Crc);
        }
        if raw[0] != VERSION {
            return Err(Error::Version);
        }
        let payload_len = u16::from_le_bytes([raw[12], raw[13]]) as usize;
        if payload_len > MAX_PAYLOAD || data_len != HEADER_BYTES + payload_len {
            return Err(Error::Length);
        }
        Self::new(
            raw[1],
            u32::from_le_bytes([raw[2], raw[3], raw[4], raw[5]]),
            u32::from_le_bytes([raw[6], raw[7], raw[8], raw[9]]),
            u16::from_le_bytes([raw[10], raw[11]]),
            &raw[HEADER_BYTES..data_len],
        )
    }
}

/// Incremental, allocation-free decoder. Every nonempty delimiter-terminated
/// frame reports either a complete frame or an error. Oversized frames are
/// discarded through their terminating delimiter, so a suffix cannot be
/// interpreted as a new frame.
pub struct Decoder {
    encoded: [u8; MAX_ENCODED],
    len: usize,
    discarding: bool,
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            encoded: [0; MAX_ENCODED],
            len: 0,
            discarding: false,
        }
    }

    pub fn push(&mut self, byte: u8) -> Option<Result<Frame, Error>> {
        if byte == 0 {
            if self.discarding {
                self.discarding = false;
                self.len = 0;
                return Some(Err(Error::TooLong));
            }
            if self.len == 0 {
                return None;
            }
            let mut raw = [0; MAX_RAW];
            let result = cobs_decode(&self.encoded[..self.len], &mut raw)
                .and_then(|len| Frame::decode(&raw[..len]));
            self.len = 0;
            return Some(result);
        }

        if !self.discarding {
            if self.len == self.encoded.len() {
                self.discarding = true;
            } else {
                self.encoded[self.len] = byte;
                self.len += 1;
            }
        }
        None
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

/// CRC-16/CCITT-FALSE (polynomial 0x1021, initial value 0xFFFF, no
/// reflection or final XOR). The result detects data corruption.
pub fn crc16_ccitt_false(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

// With a raw limit of 112 bytes, each run has at most 112 nonzero bytes.
// A 0xFF continuation code is therefore never necessary for these frames.
fn cobs_encode(raw: &[u8], out: &mut [u8]) -> usize {
    let mut code_index = 0;
    let mut write = 1;
    let mut code = 1u8;
    for &byte in raw {
        if byte == 0 {
            out[code_index] = code;
            code_index = write;
            write += 1;
            code = 1;
        } else {
            out[write] = byte;
            write += 1;
            code += 1;
        }
    }
    out[code_index] = code;
    out[write] = 0;
    write + 1
}

fn cobs_decode(encoded: &[u8], raw: &mut [u8; MAX_RAW]) -> Result<usize, Error> {
    let mut read = 0;
    let mut write = 0;
    while read < encoded.len() {
        let code = encoded[read];
        read += 1;
        if code == 0 {
            return Err(Error::Malformed);
        }
        let count = usize::from(code - 1);
        if count > encoded.len() - read || count > raw.len() - write {
            return Err(Error::Malformed);
        }
        raw[write..write + count].copy_from_slice(&encoded[read..read + count]);
        read += count;
        write += count;
        if code != 0xff && read < encoded.len() {
            if write == raw.len() {
                return Err(Error::TooLong);
            }
            raw[write] = 0;
            write += 1;
        }
    }
    Ok(write)
}

#[cfg(test)]
mod tests;
