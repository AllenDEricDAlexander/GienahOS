//! Compact color vision metadata, RGB332 scanline chunks, and 10-strip cache
//! shared by the STM32 panel and the ESP8266 gateway.
use core::fmt::Write;

pub const VISION: u8 = 4;
pub const VISION_META: u8 = 0x30;
pub const VISION_ROW: u8 = 0x31;
pub const VISION_CMD: u8 = 0x32;
pub const VISION_ACK: u8 = 0x33;

pub const VISION_WIDTH: usize = 80;
pub const VISION_HEIGHT: usize = 60;
pub const VISION_FRAME_BYTES: usize = VISION_WIDTH * VISION_HEIGHT;
pub const VISION_STRIP_ROWS: usize = 6;
pub const VISION_STRIPS: usize = VISION_HEIGHT / VISION_STRIP_ROWS;
pub const VISION_STRIP_BYTES: usize = VISION_WIDTH * VISION_STRIP_ROWS;
pub const VISION_ROW_PACE_MS: u32 = 12;
pub const VISION_STALE_MS: u32 = 4_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum VisionMode {
    #[default]
    Idle = 0,
    Detect = 1,
    Recog = 2,
    Enroll = 3,
}

impl VisionMode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Detect => "DETECT",
            Self::Recog => "RECOG",
            Self::Enroll => "ENROLL",
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Idle),
            1 => Some(Self::Detect),
            2 => Some(Self::Recog),
            3 => Some(Self::Enroll),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum VisionStatus {
    #[default]
    NoFace = 0,
    Detected = 1,
    Match = 2,
    Stranger = 3,
    EnrollStep = 4,
    EnrollDone = 5,
}

impl VisionStatus {
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoFace => "NO_FACE",
            Self::Detected => "DETECTED",
            Self::Match => "MATCH",
            Self::Stranger => "STRANGER",
            Self::EnrollStep => "ENROLL_STEP",
            Self::EnrollDone => "ENROLL_DONE",
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::NoFace),
            1 => Some(Self::Detected),
            2 => Some(Self::Match),
            3 => Some(Self::Stranger),
            4 => Some(Self::EnrollStep),
            5 => Some(Self::EnrollDone),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisionMeta {
    pub frame_id: u16,
    pub mode: VisionMode,
    pub status: VisionStatus,
    pub uid: u8,
    pub enroll_step: u8,
    pub db_count: u8,
    pub fps_tenths: u8,
    pub dist: u16,
    pub box_rect: Option<[u8; 4]>,
}

impl VisionMeta {
    pub const SIZE: usize = 16;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&self.frame_id.to_le_bytes());
        out[2] = self.mode as u8;
        out[3] = self.status as u8;
        out[4] = self.uid;
        out[5] = self.enroll_step;
        out[6] = self.db_count;
        out[7] = self.fps_tenths;
        out[8..10].copy_from_slice(&self.dist.to_le_bytes());
        if let Some([x, y, w, h]) = self.box_rect {
            out[10] = x;
            out[11] = y;
            out[12] = w;
            out[13] = h;
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE {
            return None;
        }
        let mode = VisionMode::from_u8(b[2])?;
        let status = VisionStatus::from_u8(b[3])?;
        let (x, y, w, h) = (b[10], b[11], b[12], b[13]);
        let box_rect = if w == 0 || h == 0 {
            None
        } else {
            let x_end = u16::from(x) + u16::from(w);
            let y_end = u16::from(y) + u16::from(h);
            if x_end > VISION_WIDTH as u16 || y_end > VISION_HEIGHT as u16 {
                return None;
            }
            Some([x, y, w, h])
        };
        Some(Self {
            frame_id: u16::from_le_bytes([b[0], b[1]]),
            mode,
            status,
            uid: b[4],
            enroll_step: b[5],
            db_count: b[6],
            fps_tenths: b[7],
            dist: u16::from_le_bytes([b[8], b[9]]),
            box_rect,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisionRow {
    pub frame_id: u16,
    pub row: u8,
    pub flags: u8,
    pub pixels: [u8; VISION_WIDTH],
}

impl VisionRow {
    pub const SIZE: usize = 4 + VISION_WIDTH;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..2].copy_from_slice(&self.frame_id.to_le_bytes());
        out[2] = self.row;
        out[3] = self.flags;
        out[4..].copy_from_slice(&self.pixels);
        out
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE || usize::from(b[2]) >= VISION_HEIGHT {
            return None;
        }
        let mut pixels = [0u8; VISION_WIDTH];
        pixels.copy_from_slice(&b[4..]);
        Some(Self {
            frame_id: u16::from_le_bytes([b[0], b[1]]),
            row: b[2],
            flags: b[3],
            pixels,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VisionCmdKind {
    Idle = 1,
    Detect = 2,
    Recog = 3,
    Enroll = 4,
    Clear = 5,
    Keyframe = 6,
}

impl VisionCmdKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Detect => "DETECT",
            Self::Recog => "RECOG",
            Self::Enroll => "ENROLL",
            Self::Clear => "CLEAR",
            Self::Keyframe => "KEYFRAME",
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Idle),
            2 => Some(Self::Detect),
            3 => Some(Self::Recog),
            4 => Some(Self::Enroll),
            5 => Some(Self::Clear),
            6 => Some(Self::Keyframe),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisionCommand {
    pub kind: VisionCmdKind,
    pub arg: u8,
    pub seq: u16,
}

impl VisionCommand {
    pub const SIZE: usize = 4;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let s = self.seq.to_le_bytes();
        [self.kind as u8, self.arg, s[0], s[1]]
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE {
            return None;
        }
        let kind = VisionCmdKind::from_u8(b[0])?;
        if matches!(kind, VisionCmdKind::Enroll | VisionCmdKind::Clear) && !(1..=32).contains(&b[1])
        {
            return None;
        }
        Some(Self {
            kind,
            arg: b[1],
            seq: u16::from_le_bytes([b[2], b[3]]),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisionAck {
    pub seq: u16,
    pub result: u8,
    pub active_mode: VisionMode,
}

impl VisionAck {
    pub const SIZE: usize = 4;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let s = self.seq.to_le_bytes();
        [s[0], s[1], self.result, self.active_mode as u8]
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE {
            return None;
        }
        Some(Self {
            seq: u16::from_le_bytes([b[0], b[1]]),
            result: b[2],
            active_mode: VisionMode::from_u8(b[3])?,
        })
    }
}

/// Expand an 8-bit `RGB332` (`RRRGGGBB`) pixel into 16-bit `RGB565` with full
/// dynamic range (`0x00 -> 0x0000`, `0xFF -> 0xFFFF`).
pub const fn rgb332_to_rgb565(px: u8) -> u16 {
    let r3 = (px >> 5) & 0x07;
    let g3 = (px >> 2) & 0x07;
    let b2 = px & 0x03;
    let r5 = (r3 << 2) | (r3 >> 1);
    let g6 = (g3 << 3) | g3;
    let b5 = (b2 << 3) | (b2 << 1) | (b2 >> 1);
    ((r5 as u16) << 11) | ((g6 as u16) << 5) | (b5 as u16)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode one 480-byte strip (`160 * 3` bytes, zero padding) as 640 Base64 chars.
#[inline(never)]
pub fn write_base64_strip(
    bytes: &[u8; VISION_STRIP_BYTES],
    out: &mut dyn Write,
) -> core::fmt::Result {
    let mut chunk_buf = [0u8; 64];
    let mut n = 0usize;
    let mut i = 0usize;
    while i < VISION_STRIP_BYTES {
        let b0 = bytes[i];
        let b1 = bytes[i + 1];
        let b2 = bytes[i + 2];
        i += 3;
        chunk_buf[n] = B64[(b0 >> 2) as usize];
        chunk_buf[n + 1] = B64[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize];
        chunk_buf[n + 2] = B64[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize];
        chunk_buf[n + 3] = B64[(b2 & 0x3f) as usize];
        n += 4;
        if n == chunk_buf.len() {
            let s = core::str::from_utf8(&chunk_buf).expect("base64 ascii");
            out.write_str(s)?;
            n = 0;
        }
    }
    if n > 0 {
        let s = core::str::from_utf8(&chunk_buf[..n]).expect("base64 ascii");
        out.write_str(s)?;
    }
    Ok(())
}

/// Panel-side hook supplying outbound OpenMV observations and accepting
/// gateway-originated vision commands without holding locks across UART writes.
pub trait PanelVisionSource {
    fn take_meta(&mut self, now: u32) -> Option<VisionMeta>;
    fn take_row(&mut self, now: u32) -> Option<VisionRow>;
    fn take_ack(&mut self, now: u32) -> Option<VisionAck>;
    fn handle_command(&mut self, now: u32, cmd: VisionCommand) -> Option<VisionAck>;
}

pub struct ReadyVisionStrip {
    pub seq: u32,
    pub frame_id: u16,
    pub strip: u8,
    pub pixels: [u8; VISION_STRIP_BYTES],
}

/// Compact (< 1.1 KiB) gateway-side vision cache holding the latest metadata
/// and one completed 6-row strip while assembling the next incoming strip.
pub struct GatewayVision {
    bound: (u32, u32),
    meta: Option<(u32, VisionMeta)>,
    assembling_frame: u16,
    assembling_strip: u8,
    assembling_mask: u8,
    assembling_pixels: [u8; VISION_STRIP_BYTES],
    ready_valid: bool,
    ready: ReadyVisionStrip,
    strip_seq: u32,
    mqtt_published_seq: u32,
    meta_seq: u32,
    mqtt_published_meta: u32,
    pending_cmd: Option<VisionCommand>,
    last_ack: Option<(u32, VisionAck)>,
    cmd_seq: u16,
}

impl GatewayVision {
    pub const fn new() -> Self {
        Self {
            bound: (0, 0),
            meta: None,
            assembling_frame: 0,
            assembling_strip: 0,
            assembling_mask: 0,
            assembling_pixels: [0; VISION_STRIP_BYTES],
            ready_valid: false,
            ready: ReadyVisionStrip {
                seq: 0,
                frame_id: 0,
                strip: 0,
                pixels: [0; VISION_STRIP_BYTES],
            },
            strip_seq: 0,
            mqtt_published_seq: 0,
            meta_seq: 0,
            mqtt_published_meta: 0,
            pending_cmd: None,
            last_ack: None,
            cmd_seq: 0,
        }
    }

    pub(super) fn sync_session(&mut self, panel_boot: u32, epoch: u32) {
        if self.bound != (panel_boot, epoch) {
            self.bound = (panel_boot, epoch);
            self.meta = None;
            self.assembling_mask = 0;
            self.ready_valid = false;
            self.pending_cmd = None;
            self.last_ack = None;
        }
    }

    pub(super) fn on_meta(&mut self, now: u32, meta: VisionMeta) {
        let changed = self.meta.map(|(_, prev)| prev) != Some(meta);
        self.meta = Some((now, meta));
        if changed {
            self.meta_seq = self.meta_seq.wrapping_add(1).max(1);
        }
    }

    #[inline(never)]
    pub(super) fn on_raw_row(&mut self, now: u32, b: &[u8]) -> bool {
        if b.len() != VisionRow::SIZE || usize::from(b[2]) >= VISION_HEIGHT {
            return false;
        }
        let frame_id = u16::from_le_bytes([b[0], b[1]]);
        let row_idx = b[2];
        let strip = row_idx / (VISION_STRIP_ROWS as u8);
        let sub = row_idx % (VISION_STRIP_ROWS as u8);
        if strip as usize >= VISION_STRIPS {
            return false;
        }
        if self.assembling_frame != frame_id || self.assembling_strip != strip {
            self.assembling_frame = frame_id;
            self.assembling_strip = strip;
            self.assembling_mask = 0;
        }
        let off = usize::from(sub) * VISION_WIDTH;
        self.assembling_pixels[off..off + VISION_WIDTH].copy_from_slice(&b[4..]);
        self.assembling_mask |= 1 << sub;
        let full_mask = (1u8 << VISION_STRIP_ROWS) - 1;
        if self.assembling_mask == full_mask {
            self.strip_seq = self.strip_seq.wrapping_add(1).max(1);
            self.ready.seq = self.strip_seq;
            self.ready.frame_id = frame_id;
            self.ready.strip = strip;
            self.ready.pixels.copy_from_slice(&self.assembling_pixels);
            self.ready_valid = true;
            self.assembling_mask = 0;
            // Refresh liveness timestamp if pixels are actively streaming.
            if let Some((at, _)) = self.meta.as_mut() {
                *at = now;
            }
        }
        true
    }

    pub(super) fn on_ack(&mut self, now: u32, ack: VisionAck) {
        self.last_ack = Some((now, ack));
        if let Some((_, meta)) = self.meta.as_mut() {
            meta.mode = ack.active_mode;
            self.meta_seq = self.meta_seq.wrapping_add(1).max(1);
        }
    }

    pub(super) fn take_outbound_command(&mut self) -> Option<VisionCommand> {
        self.pending_cmd.take()
    }

    pub fn enqueue_command(&mut self, kind: VisionCmdKind, arg: u8) -> Result<u16, ()> {
        if self.bound.1 == 0 || self.pending_cmd.is_some() {
            return Err(());
        }
        if matches!(kind, VisionCmdKind::Enroll | VisionCmdKind::Clear) && !(1..=32).contains(&arg)
        {
            return Err(());
        }
        self.cmd_seq = self.cmd_seq.wrapping_add(1).max(1);
        let seq = self.cmd_seq;
        self.pending_cmd = Some(VisionCommand { kind, arg, seq });
        Ok(seq)
    }

    pub fn meta(&self, now: u32) -> Option<VisionMeta> {
        self.meta
            .filter(|(at, _)| now.wrapping_sub(*at) < VISION_STALE_MS)
            .map(|(_, m)| m)
    }

    pub fn ready_strip(&self, now: u32) -> Option<&ReadyVisionStrip> {
        if !self.ready_valid || self.meta(now).is_none() {
            return None;
        }
        Some(&self.ready)
    }

    pub fn last_ack(&self) -> Option<(u32, VisionAck)> {
        self.last_ack
    }

    pub fn pending_mqtt_strip(&self, now: u32) -> Option<(VisionMeta, &ReadyVisionStrip)> {
        if !self.ready_valid {
            return None;
        }
        let meta = self.meta(now)?;
        (self.ready.seq != self.mqtt_published_seq).then_some((meta, &self.ready))
    }

    pub fn mark_mqtt_strip_published(&mut self, seq: u32) {
        self.mqtt_published_seq = seq;
        if let Some(meta_seq) = (self.meta_seq != 0).then_some(self.meta_seq) {
            self.mqtt_published_meta = meta_seq;
        }
    }

    pub fn pending_mqtt_meta(&self, now: u32) -> Option<(u32, VisionMeta)> {
        let meta = self.meta(now)?;
        (self.meta_seq != self.mqtt_published_meta).then_some((self.meta_seq, meta))
    }

    pub fn mark_mqtt_meta_published(&mut self, seq: u32) {
        self.mqtt_published_meta = seq;
    }
}

impl Default for GatewayVision {
    fn default() -> Self {
        Self::new()
    }
}
