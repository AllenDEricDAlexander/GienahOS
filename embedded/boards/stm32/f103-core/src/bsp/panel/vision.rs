//! OpenMV4 H7 (OV7725) vision coprocessor coordinator on USART2 (PA2/PA3).
//!
//! Hardware targets double-buffer 80x60 RGB332 frames in the 1 MiB FSMC
//! external SRAM bank. QEMU synthesizes deterministic color portrait rows in
//! place so the 64 KiB LM3S SRAM footprint stays within its stack reserve.
use super::{APP, IO};
use core::cell::RefCell;
#[cfg(not(feature = "qemu"))]
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use cortex_m::interrupt::{free, Mutex};
use gienah_panel::VisionIntent;
use gienah_service::{
    panel_link::{
        PanelVisionSource, VisionAck, VisionCmdKind, VisionCommand, VisionMeta, VisionMode,
        VisionRow, VisionStatus, VISION_HEIGHT, VISION_STALE_MS, VISION_WIDTH,
    },
    tft::monitor::{VisionRowReader, VisionView},
};
#[cfg(not(feature = "qemu"))]
use gienah_service::{
    panel_link::{VISION_ACK, VISION_CMD, VISION_META, VISION_ROW},
    panel_wire::{Decoder, Frame, MAX_WIRE},
};

const MATCH_COOLDOWN_MS: u32 = 4_000;
const META_FORWARD_MS: u32 = 180;

#[derive(Clone, Copy, Default)]
struct SnapshotState {
    online: bool,
    revision: u32,
    meta: VisionMeta,
    rx_frames: u32,
}

static SNAPSHOT: Mutex<RefCell<SnapshotState>> = Mutex::new(RefCell::new(SnapshotState {
    online: false,
    revision: 0,
    meta: VisionMeta {
        frame_id: 0,
        mode: VisionMode::Idle,
        status: VisionStatus::NoFace,
        uid: 0,
        enroll_step: 0,
        db_count: 0,
        fps_tenths: 0,
        dist: 0,
        box_rect: None,
    },
    rx_frames: 0,
}));

static LOCAL_CMD: Mutex<RefCell<Option<(VisionCmdKind, u8)>>> = Mutex::new(RefCell::new(None));

#[cfg(not(feature = "qemu"))]
static EXT_FB: gienah_kernel::Mutex<Option<gienah_os::memory::external::Buffer<'static>>> =
    gienah_kernel::Mutex::new(None);
#[cfg(not(feature = "qemu"))]
static FRONT_BANK: AtomicU8 = AtomicU8::new(0);
#[cfg(not(feature = "qemu"))]
static HAS_FRAME: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "qemu")]
#[derive(Clone, Copy)]
struct SimCamera {
    enabled: bool,
    meta: VisionMeta,
}

#[cfg(feature = "qemu")]
static SIM: Mutex<RefCell<SimCamera>> = Mutex::new(RefCell::new(SimCamera {
    enabled: false,
    meta: VisionMeta {
        frame_id: 1,
        mode: VisionMode::Recog,
        status: VisionStatus::NoFace,
        uid: 0,
        enroll_step: 0,
        db_count: 1,
        fps_tenths: 180,
        dist: 0,
        box_rect: None,
    },
}));

#[cfg(not(feature = "qemu"))]
pub(super) fn init_storage() {
    if let Ok(buf) = gienah_os::memory::external::EXTERNAL_RAM.allocate(4800) {
        if let Ok(mut guard) = EXT_FB.lock(gienah_kernel::Timeout::from_ms(10)) {
            *guard = Some(buf);
        }
    }
}

#[cfg(feature = "qemu")]
pub(super) fn init_storage() {}

pub(super) fn read_front_row(ry: u8, dst: &mut [u8; VISION_WIDTH]) -> bool {
    if usize::from(ry) >= VISION_HEIGHT {
        return false;
    }
    #[cfg(not(feature = "qemu"))]
    {
        if !HAS_FRAME.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(mut guard) = EXT_FB.lock(gienah_kernel::Timeout::from_ms(5)) else {
            return false;
        };
        let Some(buf) = guard.as_mut() else {
            return false;
        };
        let bank = usize::from(FRONT_BANK.load(Ordering::Relaxed));
        let offset = bank * 2400 + usize::from(ry) * 40;
        let mut words = [0u16; 40];
        if buf.read(offset, &mut words).is_err() {
            return false;
        }
        for (pair, &w) in dst.chunks_exact_mut(2).zip(words.iter()) {
            pair.copy_from_slice(&w.to_le_bytes());
        }
        true
    }
    #[cfg(feature = "qemu")]
    {
        let sim = free(|cs| *SIM.borrow(cs).borrow());
        if !sim.enabled || sim.meta.mode == VisionMode::Idle {
            return false;
        }
        synth_row(sim.meta, ry, dst);
        true
    }
}

#[cfg(not(feature = "qemu"))]
fn write_back_row(ry: u8, pixels: &[u8; VISION_WIDTH], commit: bool) -> bool {
    if usize::from(ry) >= VISION_HEIGHT {
        return false;
    }
    let Ok(mut guard) = EXT_FB.lock(gienah_kernel::Timeout::from_ms(5)) else {
        return false;
    };
    let Some(buf) = guard.as_mut() else {
        return false;
    };
    let front = FRONT_BANK.load(Ordering::Relaxed);
    let back = 1 - (front & 1);
    let offset = usize::from(back) * 2400 + usize::from(ry) * 40;
    let mut words = [0u16; 40];
    for (w, pair) in words.iter_mut().zip(pixels.chunks_exact(2)) {
        *w = u16::from_le_bytes([pair[0], pair[1]]);
    }
    if buf.write(offset, &words).is_err() {
        return false;
    }
    if commit {
        FRONT_BANK.store(back, Ordering::Relaxed);
        HAS_FRAME.store(true, Ordering::Relaxed);
    }
    true
}

#[cfg(feature = "qemu")]
fn synth_row(meta: VisionMeta, ry: u8, dst: &mut [u8; VISION_WIDTH]) {
    let y = i32::from(ry);
    let scan_y = i32::from(meta.frame_id % (VISION_HEIGHT as u16));
    let bg = if (y - scan_y).abs() <= 1 {
        0b001_011_10
    } else {
        0b000_001_01 | ((ry >> 4) & 0x02)
    };
    dst.fill(bg);
    if let Some([bx, by, bw, bh]) = meta.box_rect {
        let rx = (i32::from(bw) >> 1).max(6);
        let ry_rad = (i32::from(bh) >> 1).max(8);
        let cx = i32::from(bx) + rx;
        let dy = y - (i32::from(by) + ry_rad);
        let v = dy * rx;
        let r = rx * ry_rad;
        let r2 = r * r;
        let v2 = v * v;
        if v2 <= r2 {
            for (i, slot) in dst.iter_mut().enumerate() {
                let dx = i as i32 - cx;
                let u = dx * ry_rad;
                if u * u + v2 <= r2 {
                    *slot = if dy >= -(ry_rad >> 1) && dy <= -(ry_rad >> 2) && dx.abs() * 3 == rx {
                        0b001_001_01
                    } else if dy >= (ry_rad >> 2) && dy <= (ry_rad >> 1) && dx.abs() * 3 <= rx {
                        0b101_010_01
                    } else {
                        0b110_100_01
                    };
                }
            }
        }
    }
}

pub(super) struct VisionBridge {
    #[cfg(not(feature = "qemu"))]
    uart: gienah_stm32f1_hal::VisionUart,
    #[cfg(not(feature = "qemu"))]
    decoder: Decoder,
    #[cfg(not(feature = "qemu"))]
    peer_boot: u32,
    #[cfg(not(feature = "qemu"))]
    tx_seq: u16,
    boot: u32,
    local_cmd_seq: u16,
    last_rx_ms: Option<u32>,
    meta: VisionMeta,
    revision: u32,
    rx_frames: u32,
    meta_dirty: bool,
    last_meta_tx_ms: Option<u32>,
    tx_row_cursor: u8,
    streaming_frame: Option<u16>,
    pending_gateway_ack: Option<VisionAck>,
    #[cfg(not(feature = "qemu"))]
    gateway_cmd_seq: Option<u16>,
    last_match_chime: Option<(u8, u32)>,
}

impl VisionBridge {
    pub fn new(
        boot: u32,
        #[cfg(not(feature = "qemu"))] uart: gienah_stm32f1_hal::VisionUart,
    ) -> Self {
        let _ = boot;
        Self {
            #[cfg(not(feature = "qemu"))]
            uart,
            #[cfg(not(feature = "qemu"))]
            decoder: Decoder::new(),
            #[cfg(not(feature = "qemu"))]
            peer_boot: 0,
            #[cfg(not(feature = "qemu"))]
            tx_seq: 0,
            boot,
            local_cmd_seq: 0x8000,
            last_rx_ms: None,
            meta: VisionMeta::default(),
            revision: 0,
            rx_frames: 0,
            meta_dirty: false,
            last_meta_tx_ms: None,
            tx_row_cursor: 0,
            streaming_frame: None,
            pending_gateway_ack: None,
            #[cfg(not(feature = "qemu"))]
            gateway_cmd_seq: None,
            last_match_chime: None,
        }
    }

    #[cfg(not(feature = "qemu"))]
    pub fn rx_pending(&self) -> bool {
        self.uart.rx_pending()
    }

    fn online(&self, now: u32) -> bool {
        self.last_rx_ms
            .is_some_and(|last| now.wrapping_sub(last) < VISION_STALE_MS)
    }

    fn on_new_meta(&mut self, now: u32, meta: VisionMeta) {
        self.last_rx_ms = Some(now);
        if meta.status != VisionStatus::Match {
            if let Some((_, at)) = self.last_match_chime {
                if now.wrapping_sub(at) >= MATCH_COOLDOWN_MS {
                    self.last_match_chime = None;
                }
            }
        } else if meta.uid > 0 {
            let allow = match self.last_match_chime {
                None => true,
                Some((prev_uid, at)) => {
                    prev_uid != meta.uid || now.wrapping_sub(at) >= MATCH_COOLDOWN_MS
                }
            };
            if allow {
                self.last_match_chime = Some((meta.uid, now));
                APP.beep_short(now);
                IO.pulse_vision_match(now);
            }
        }
        if self.meta != meta {
            self.meta = meta;
            self.revision = self.revision.wrapping_add(1).max(1);
            self.meta_dirty = true;
        }
    }

    #[cfg(not(feature = "qemu"))]
    fn send_openmv_cmd(&mut self, cmd: VisionCommand) -> bool {
        self.tx_seq = self.tx_seq.wrapping_add(1).max(1);
        let Ok(frame) = Frame::new(
            VISION_CMD,
            self.boot,
            self.peer_boot,
            self.tx_seq,
            &cmd.encode(),
        ) else {
            return false;
        };
        let mut wire = [0u8; MAX_WIRE];
        let Ok(len) = frame.encode(&mut wire) else {
            return false;
        };
        self.uart.try_write(&wire[..len])
    }

    pub fn poll(&mut self, now: u32) {
        // 1. Dispatch local TFT touch or Shell commands.
        let mut local_action = free(|cs| LOCAL_CMD.borrow(cs).borrow_mut().take());
        if local_action.is_none() {
            if let Some(intent) = APP.take_vision_intent() {
                local_action = Some(match intent {
                    VisionIntent::ToggleRun => {
                        let kind = if self.meta.mode == VisionMode::Idle {
                            VisionCmdKind::Recog
                        } else {
                            VisionCmdKind::Idle
                        };
                        (kind, 0)
                    }
                    VisionIntent::EnrollNext => {
                        let next_uid = self.meta.db_count.saturating_add(1).clamp(1, 32);
                        (VisionCmdKind::Enroll, next_uid)
                    }
                });
            }
        }
        if let Some((kind, arg)) = local_action {
            self.local_cmd_seq = self.local_cmd_seq.wrapping_add(1).max(0x8000);
            let cmd = VisionCommand {
                kind,
                arg,
                seq: self.local_cmd_seq,
            };
            let _ = self.apply_or_forward_command(now, cmd, false);
        }

        // 2. Drain physical USART2 or advance QEMU synthetic camera.
        #[cfg(not(feature = "qemu"))]
        {
            let _ = self.boot;
            let mut buf = [0u8; 256];
            let n = self.uart.read(&mut buf);
            for &b in &buf[..n] {
                match self.decoder.push(b) {
                    Some(Ok(frame)) => {
                        self.rx_frames = self.rx_frames.wrapping_add(1);
                        self.peer_boot = frame.boot_id;
                        match frame.kind {
                            VISION_META => {
                                if let Some(meta) = VisionMeta::decode(frame.payload()) {
                                    self.on_new_meta(now, meta);
                                }
                            }
                            VISION_ROW => {
                                if let Some(row) = VisionRow::decode(frame.payload()) {
                                    self.last_rx_ms = Some(now);
                                    let commit = row.row + 1 == VISION_HEIGHT as u8
                                        || (row.flags & 0x02) != 0;
                                    if write_back_row(row.row, &row.pixels, commit) && commit {
                                        self.revision = self.revision.wrapping_add(1).max(1);
                                        if self.streaming_frame.is_none() {
                                            self.streaming_frame = Some(row.frame_id);
                                            self.tx_row_cursor = 0;
                                        }
                                    }
                                }
                            }
                            VISION_ACK => {
                                if let Some(ack) = VisionAck::decode(frame.payload()) {
                                    self.last_rx_ms = Some(now);
                                    self.meta.mode = ack.active_mode;
                                    self.revision = self.revision.wrapping_add(1).max(1);
                                    self.meta_dirty = true;
                                    if self.gateway_cmd_seq == Some(ack.seq) {
                                        self.pending_gateway_ack = Some(ack);
                                        self.gateway_cmd_seq = None;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }

        #[cfg(feature = "qemu")]
        {
            let _ = self.boot;
            let sim = free(|cs| *SIM.borrow(cs).borrow());
            if sim.enabled {
                if self.last_rx_ms.map_or(true, |t| now.wrapping_sub(t) >= 120) {
                    let mut next_meta = sim.meta;
                    if next_meta.mode != VisionMode::Idle {
                        next_meta.frame_id = next_meta.frame_id.wrapping_add(1).max(1);
                        free(|cs| SIM.borrow(cs).borrow_mut().meta.frame_id = next_meta.frame_id);
                    }
                    self.rx_frames = self.rx_frames.wrapping_add(1);
                    self.on_new_meta(now, next_meta);
                    if self.streaming_frame.is_none() && next_meta.mode != VisionMode::Idle {
                        self.streaming_frame = Some(next_meta.frame_id);
                        self.tx_row_cursor = 0;
                    }
                }
            } else {
                self.last_rx_ms = None;
            }
        }

        // 3. Publish lock-free snapshot for TFT and Shell.
        let snap = SnapshotState {
            online: self.online(now),
            revision: self.revision,
            meta: self.meta,
            rx_frames: self.rx_frames,
        };
        free(|cs| *SNAPSHOT.borrow(cs).borrow_mut() = snap);
    }

    fn apply_or_forward_command(
        &mut self,
        now: u32,
        cmd: VisionCommand,
        from_gateway: bool,
    ) -> Option<VisionAck> {
        #[cfg(not(feature = "qemu"))]
        {
            let _ = now;
            if from_gateway {
                self.gateway_cmd_seq = Some(cmd.seq);
            }
            if !self.send_openmv_cmd(cmd) && from_gateway {
                self.gateway_cmd_seq = None;
                return Some(VisionAck {
                    seq: cmd.seq,
                    result: 2,
                    active_mode: self.meta.mode,
                });
            }
            None
        }
        #[cfg(feature = "qemu")]
        {
            let _ = from_gateway;
            let active_mode = free(|cs| {
                let mut sim = SIM.borrow(cs).borrow_mut();
                sim.enabled = true;
                match cmd.kind {
                    VisionCmdKind::Idle => {
                        sim.meta.mode = VisionMode::Idle;
                        sim.meta.status = VisionStatus::NoFace;
                        sim.meta.box_rect = None;
                    }
                    VisionCmdKind::Detect => {
                        sim.meta.mode = VisionMode::Detect;
                        sim.meta.status = VisionStatus::Detected;
                        sim.meta.uid = 0;
                        sim.meta.box_rect = Some([24, 12, 30, 36]);
                    }
                    VisionCmdKind::Recog => {
                        sim.meta.mode = VisionMode::Recog;
                        sim.meta.status = VisionStatus::Match;
                        sim.meta.uid = sim.meta.uid.max(1);
                        sim.meta.dist = 6350;
                        sim.meta.box_rect = Some([24, 12, 30, 36]);
                    }
                    VisionCmdKind::Enroll => {
                        let uid = cmd.arg.clamp(1, 32);
                        sim.meta.mode = VisionMode::Recog;
                        sim.meta.status = VisionStatus::Match;
                        sim.meta.uid = uid;
                        sim.meta.enroll_step = 6;
                        sim.meta.db_count = sim.meta.db_count.max(uid);
                        sim.meta.dist = 5820;
                        sim.meta.box_rect = Some([24, 12, 30, 36]);
                    }
                    VisionCmdKind::Clear => {
                        if sim.meta.uid == cmd.arg {
                            sim.meta.uid = 0;
                            sim.meta.status = VisionStatus::Stranger;
                        }
                        sim.meta.db_count = sim.meta.db_count.saturating_sub(1);
                    }
                    VisionCmdKind::Keyframe => {}
                }
                sim.meta.mode
            });
            let next_meta = free(|cs| SIM.borrow(cs).borrow().meta);
            self.on_new_meta(now, next_meta);
            self.streaming_frame = Some(next_meta.frame_id);
            self.tx_row_cursor = 0;
            Some(VisionAck {
                seq: cmd.seq,
                result: 0,
                active_mode,
            })
        }
    }
}

impl PanelVisionSource for VisionBridge {
    fn take_meta(&mut self, now: u32) -> Option<VisionMeta> {
        if !self.online(now) {
            return None;
        }
        let due = self.meta_dirty
            || self
                .last_meta_tx_ms
                .map_or(true, |last| now.wrapping_sub(last) >= META_FORWARD_MS);
        if !due {
            return None;
        }
        self.meta_dirty = false;
        self.last_meta_tx_ms = Some(now);
        Some(self.meta)
    }

    fn take_row(&mut self, now: u32) -> Option<VisionRow> {
        if !self.online(now) || self.meta.mode == VisionMode::Idle {
            return None;
        }
        let frame_id = self.streaming_frame.unwrap_or(self.meta.frame_id.max(1));
        let row = self.tx_row_cursor;
        let mut pixels = [0u8; VISION_WIDTH];
        if !read_front_row(row, &mut pixels) {
            return None;
        }
        self.tx_row_cursor += 1;
        let flags = if self.tx_row_cursor >= VISION_HEIGHT as u8 {
            self.tx_row_cursor = 0;
            self.streaming_frame = Some(self.meta.frame_id.max(1));
            0x03
        } else {
            0x01
        };
        Some(VisionRow {
            frame_id,
            row,
            flags,
            pixels,
        })
    }

    fn take_ack(&mut self, _: u32) -> Option<VisionAck> {
        self.pending_gateway_ack.take()
    }

    fn handle_command(&mut self, now: u32, cmd: VisionCommand) -> Option<VisionAck> {
        self.apply_or_forward_command(now, cmd, true)
    }
}

pub(in crate::bsp) fn view() -> VisionView {
    let s = free(|cs| *SNAPSHOT.borrow(cs).borrow());
    VisionView {
        online: s.online,
        revision: s.revision,
        frame_id: s.meta.frame_id,
        mode: s.meta.mode as u8,
        status: s.meta.status as u8,
        uid: s.meta.uid,
        enroll_step: s.meta.enroll_step,
        db_count: s.meta.db_count,
        fps_tenths: s.meta.fps_tenths,
        dist: s.meta.dist,
        box_rect: s.meta.box_rect,
        rx_frames: s.rx_frames,
        rows: Some(VisionRowReader(read_front_row)),
    }
}

fn parse_slot(s: &str) -> Option<u8> {
    let bytes = s.trim().as_bytes();
    if bytes.is_empty() || bytes.len() > 2 {
        return None;
    }
    let mut n = 0u8;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        n = n * 10 + (b - b'0');
    }
    (1..=32).contains(&n).then_some(n)
}

pub(in crate::bsp) fn command(args: &str, out: &mut dyn core::fmt::Write) {
    let mut parts = args.split_ascii_whitespace();
    match parts.next().unwrap_or("status") {
        "status" if parts.next().is_none() => {
            let s = free(|cs| *SNAPSHOT.borrow(cs).borrow());
            let _ = writeln!(
                out,
                "vision={} mode={} status={} uid={} dist={} db={} frame={} rx={}",
                if s.online { "online" } else { "offline" },
                s.meta.mode.name(),
                s.meta.status.name(),
                u32::from(s.meta.uid),
                u32::from(s.meta.dist),
                u32::from(s.meta.db_count),
                u32::from(s.meta.frame_id),
                s.rx_frames,
            );
            return;
        }
        "mode" => {
            let kind = match parts.next() {
                Some("idle") => Some(VisionCmdKind::Idle),
                Some("detect") => Some(VisionCmdKind::Detect),
                Some("recog") => Some(VisionCmdKind::Recog),
                _ => None,
            };
            if let Some(kind) = kind {
                free(|cs| *LOCAL_CMD.borrow(cs).borrow_mut() = Some((kind, 0)));
                let _ = writeln!(out, "queued={}", kind.name());
                return;
            }
        }
        op @ ("enroll" | "clear") => {
            if let Some(uid) = parts.next().and_then(parse_slot) {
                let kind = if op == "enroll" {
                    VisionCmdKind::Enroll
                } else {
                    VisionCmdKind::Clear
                };
                free(|cs| *LOCAL_CMD.borrow(cs).borrow_mut() = Some((kind, uid)));
                let _ = writeln!(out, "queued={} uid={}", kind.name(), u32::from(uid));
                return;
            }
        }
        #[cfg(feature = "qemu")]
        "sim" => {
            let sub = parts.next().unwrap_or("");
            let arg = parts.next();
            let preset = match sub {
                "off" => Some(None),
                "detect" => Some(Some((VisionMode::Detect, VisionStatus::Detected, 0, 0))),
                "stranger" => Some(Some((VisionMode::Recog, VisionStatus::Stranger, 0, 11420))),
                "match" => {
                    let uid = arg.map_or(Some(1), parse_slot);
                    uid.map(|u| Some((VisionMode::Recog, VisionStatus::Match, u, 6420)))
                }
                _ => None,
            };
            if let Some(preset) = preset {
                free(|cs| {
                    let mut sim = SIM.borrow(cs).borrow_mut();
                    if let Some((mode, status, uid, dist)) = preset {
                        sim.enabled = true;
                        sim.meta.mode = mode;
                        sim.meta.status = status;
                        sim.meta.uid = uid;
                        sim.meta.db_count = sim.meta.db_count.max(uid);
                        sim.meta.dist = dist;
                        sim.meta.box_rect = Some([24, 12, 30, 36]);
                    } else {
                        sim.enabled = false;
                    }
                });
                let _ = write!(out, "sim={sub}");
                if let Some(a) = arg {
                    let _ = write!(out, " {a}");
                }
                let _ = out.write_str("\n");
                return;
            }
        }
        _ => {}
    }
    let _ =
        out.write_str("Usage: vision [status|mode idle/detect/recog|enroll 1..32|clear 1..32]\n");
}
