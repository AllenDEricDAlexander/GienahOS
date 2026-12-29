//! Server-side reassembly of 10 RGB332 strips (80x60 = 4,800 bytes) and
//! recent face recognition observations for the React management console.
use super::models::Identity;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const FRAME_WIDTH: usize = 80;
pub const FRAME_HEIGHT: usize = 60;
pub const FRAME_BYTES: usize = FRAME_WIDTH * FRAME_HEIGHT;
pub const STRIP_BYTES: usize = FRAME_WIDTH * 6;
pub const STRIP_COUNT: u8 = 10;
const VISION_FRESH: Duration = Duration::from_secs(6);
const MAX_RECENT_EVENTS: usize = 10;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionInbound {
    pub device_id: String,
    #[serde(flatten)]
    pub identity: Identity,
    pub online: bool,
    pub frame: u16,
    pub mode: String,
    pub status: String,
    pub uid: u8,
    pub step: u8,
    pub db: u8,
    pub fps: u8,
    pub dist: u16,
    #[serde(rename = "box")]
    pub box_rect: Option<[u8; 4]>,
    pub strip: Option<u8>,
    pub b64: Option<String>,
}

impl VisionInbound {
    pub fn valid(&self) -> bool {
        if !self.identity.bound() {
            return false;
        }
        if self.mode.len() > 16 || self.status.len() > 20 {
            return false;
        }
        if let Some([x, y, w, h]) = self.box_rect {
            if w == 0
                || h == 0
                || usize::from(x) + usize::from(w) > FRAME_WIDTH
                || usize::from(y) + usize::from(h) > FRAME_HEIGHT
            {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionRecognitionItem {
    pub status: String,
    pub uid: u8,
    pub dist: u16,
    pub frame: u16,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionView {
    pub device_id: String,
    pub supported: bool,
    pub online: bool,
    pub gateway_boot: Option<u32>,
    pub panel_boot: Option<u32>,
    pub session: Option<u32>,
    pub frame: u16,
    pub mode: String,
    pub status: String,
    pub uid: u8,
    pub step: u8,
    pub db: u8,
    pub fps_tenths: u8,
    pub dist: u16,
    #[serde(rename = "box")]
    pub box_rect: Option<[u8; 4]>,
    pub strip_mask: u16,
    pub frame_b64: Option<String>,
    pub received_at: Option<DateTime<Utc>>,
    pub recent: Vec<VisionRecognitionItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionCommandReply {
    pub ok: bool,
    pub command_id: String,
    pub action: String,
    pub uid: u8,
}

pub struct DeviceVisionState {
    pub identity: Identity,
    pub online: bool,
    pub frame: u16,
    pub mode: String,
    pub status: String,
    pub uid: u8,
    pub step: u8,
    pub db: u8,
    pub fps: u8,
    pub dist: u16,
    pub box_rect: Option<[u8; 4]>,
    pub pixels: [u8; FRAME_BYTES],
    pub strip_mask: u16,
    pub updated_inst: Instant,
    pub received_at: DateTime<Utc>,
    pub last_logged_sig: (String, u8),
    pub recent: VecDeque<VisionRecognitionItem>,
}

impl DeviceVisionState {
    pub fn new(identity: Identity, now: DateTime<Utc>) -> Self {
        Self {
            identity,
            online: false,
            frame: 0,
            mode: "OFFLINE".into(),
            status: "NO_FACE".into(),
            uid: 0,
            step: 0,
            db: 0,
            fps: 0,
            dist: 0,
            box_rect: None,
            pixels: [0; FRAME_BYTES],
            strip_mask: 0,
            updated_inst: Instant::now(),
            received_at: now,
            last_logged_sig: (String::new(), 0),
            recent: VecDeque::new(),
        }
    }

    /// Update state from an inbound MQTT vision packet. Returns `Some((kind, uid))`
    /// when a notable recognition edge occurred (for durable SQLite event logging).
    pub fn apply(&mut self, msg: VisionInbound, now: DateTime<Utc>) -> Option<(&'static str, u8)> {
        if self.identity != msg.identity {
            self.identity = msg.identity;
            self.pixels.fill(0);
            self.strip_mask = 0;
            self.last_logged_sig = (String::new(), 0);
        }
        self.online = msg.online;
        self.frame = msg.frame;
        self.mode = msg.mode;
        self.status = msg.status;
        self.uid = msg.uid;
        self.step = msg.step;
        self.db = msg.db;
        self.fps = msg.fps;
        self.dist = msg.dist;
        self.box_rect = msg.box_rect;
        self.updated_inst = Instant::now();
        self.received_at = now;

        if let (Some(strip), Some(b64)) = (msg.strip, msg.b64.as_deref()) {
            if strip < STRIP_COUNT {
                let mut decoded = [0u8; STRIP_BYTES];
                if decode_strip_b64(b64, &mut decoded) {
                    let off = usize::from(strip) * STRIP_BYTES;
                    self.pixels[off..off + STRIP_BYTES].copy_from_slice(&decoded);
                    self.strip_mask |= 1u16 << strip;
                }
            }
        }

        let mut notable = None;
        let sig = (self.status.clone(), self.uid);
        if self.online && sig != self.last_logged_sig {
            self.last_logged_sig = sig;
            if matches!(self.status.as_str(), "MATCH" | "ENROLL_DONE" | "STRANGER") {
                if self.recent.len() >= MAX_RECENT_EVENTS {
                    self.recent.pop_back();
                }
                self.recent.push_front(VisionRecognitionItem {
                    status: self.status.clone(),
                    uid: self.uid,
                    dist: self.dist,
                    frame: self.frame,
                    at: now,
                });
                if self.status == "MATCH" && self.uid > 0 {
                    notable = Some(("VISION_MATCH", self.uid));
                } else if self.status == "ENROLL_DONE" && self.uid > 0 {
                    notable = Some(("VISION_ENROLL", self.uid));
                }
            }
        }
        notable
    }

    pub fn view(&self, device_id: &str, connection_fresh: bool) -> VisionView {
        let fresh = connection_fresh && self.online && self.updated_inst.elapsed() <= VISION_FRESH;
        VisionView {
            device_id: device_id.into(),
            supported: true,
            online: fresh,
            gateway_boot: Some(self.identity.gateway_boot),
            panel_boot: Some(self.identity.panel_boot),
            session: Some(self.identity.session),
            frame: self.frame,
            mode: if fresh {
                self.mode.clone()
            } else {
                "OFFLINE".into()
            },
            status: self.status.clone(),
            uid: self.uid,
            step: self.step,
            db: self.db,
            fps_tenths: if fresh { self.fps } else { 0 },
            dist: self.dist,
            box_rect: if fresh { self.box_rect } else { None },
            strip_mask: self.strip_mask,
            frame_b64: (self.strip_mask != 0).then(|| encode_b64(&self.pixels)),
            received_at: Some(self.received_at),
            recent: self.recent.iter().cloned().collect(),
        }
    }
}

pub fn empty_view(device_id: &str, supported: bool) -> VisionView {
    VisionView {
        device_id: device_id.into(),
        supported,
        online: false,
        gateway_boot: None,
        panel_boot: None,
        session: None,
        frame: 0,
        mode: "OFFLINE".into(),
        status: "NO_FACE".into(),
        uid: 0,
        step: 0,
        db: 0,
        fps_tenths: 0,
        dist: 0,
        box_rect: None,
        strip_mask: 0,
        frame_b64: None,
        received_at: None,
        recent: Vec::new(),
    }
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn decode_strip_b64(input: &str, out: &mut [u8; STRIP_BYTES]) -> bool {
    let bytes = input.as_bytes();
    if bytes.len() != (STRIP_BYTES / 3) * 4 {
        return false;
    }
    for (i, chunk) in bytes.chunks_exact(4).enumerate() {
        let (Some(a), Some(b), Some(c), Some(d)) = (
            b64_val(chunk[0]),
            b64_val(chunk[1]),
            b64_val(chunk[2]),
            b64_val(chunk[3]),
        ) else {
            return false;
        };
        let dst = i * 3;
        out[dst] = (a << 2) | (b >> 4);
        out[dst + 1] = ((b & 0x0f) << 4) | (c >> 2);
        out[dst + 2] = ((c & 0x03) << 6) | d;
    }
    true
}

pub fn encode_b64(bytes: &[u8; FRAME_BYTES]) -> String {
    let mut out = String::with_capacity((FRAME_BYTES / 3) * 4);
    for chunk in bytes.chunks_exact(3) {
        let (b0, b1, b2) = (chunk[0], chunk[1], chunk[2]);
        out.push(B64_ALPHABET[(b0 >> 2) as usize] as char);
        out.push(B64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(B64_ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        out.push(B64_ALPHABET[(b2 & 0x3f) as usize] as char);
    }
    out
}
