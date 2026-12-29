# OpenMV4 H7 (OV7725) Color Vision & Face Recognition Coprocessor for GienahOS
# 硬件连接: P4 (UART3_TX) -> STM32 PA3 (USART2_RX)
#           P5 (UART3_RX) -> STM32 PA2 (USART2_TX)
#           GND           -> STM32 GND
# 协议标准: GienahOS panel-link v1 COBS + CRC-16/CCITT-FALSE @ 230400 8N1

import gc
import image
import os
import struct
import time

# ==================== 业务与协议常量 ====================
UART_BAUD = 230400            # 对接 STM32F103ZET6 USART2 波特率
DB_DIR = "faces"              # LBP 特征库目录 (SD卡或内置Flash自动适配)
TEMPLATES_PER_USER = 6        # 每位用户采集 6 帧微表情/微角度特征
MIN_FACE_SIZE = 24            # QQVGA (160x120) 下最小有效人脸框像素尺寸
MATCH_THRESHOLD = 9500        # LBP 汉明距离阈值 (实测可在 6000~11000 微调)
VOTE_WINDOW = 5               # 连续帧滑动投票窗口
VOTE_PASS = 3                 # 窗口内至少命中次数
AUTO_ENROLL_IF_EMPTY = True   # 首次上电库为空时自动引导录入 s1
ROWS_PER_CYCLE = 10           # 每轮视觉帧顺带滴灌发送的 RGB332 行数 (兼顾 18FPS 识别)

PROTOCOL_VERSION = 1
BOOT_ID = 0x4F4D5634          # "OMV4" 固定协处理器标识
KIND_VISION_META = 0x30
KIND_VISION_ROW = 0x31
KIND_VISION_CMD = 0x32
KIND_VISION_ACK = 0x33

MODE_IDLE = 0
MODE_DETECT = 1
MODE_RECOG = 2
MODE_ENROLL = 3

STATUS_NO_FACE = 0
STATUS_DETECTED = 1
STATUS_MATCH = 2
STATUS_STRANGER = 3
STATUS_ENROLL_STEP = 4
STATUS_ENROLL_DONE = 5
# ========================================================


def now_ms():
    if hasattr(time, "ticks_ms"):
        return time.ticks_ms()
    import pyb
    return pyb.millis()


def diff_ms(t1, t0):
    if hasattr(time, "ticks_diff"):
        return time.ticks_diff(t1, t0)
    return t1 - t0


def delay_ms(ms):
    if hasattr(time, "sleep_ms"):
        time.sleep_ms(ms)
    else:
        time.sleep(ms / 1000.0)


class Ov7725ColorCam:
    def __init__(self):
        self._csi = None
        self._sensor = None
        try:
            import csi
            c = csi.CSI()
            c.reset()
            c.pixformat(csi.RGB565)
            c.framesize(csi.QQVGA)  # 160x120 彩色: 恰好 2x 整除生成 80x60 缩略图
            c.snapshot(time=1500)
            self._csi = c
            self.api = "csi"
        except Exception:
            import sensor
            sensor.reset()
            sensor.set_contrast(2)
            sensor.set_pixformat(sensor.RGB565)
            sensor.set_framesize(sensor.QQVGA)
            sensor.skip_frames(time=1500)
            self._sensor = sensor
            self.api = "sensor"

        # 自动校准当前固件 RGB565 bytearray() 高低字节序，杜绝红蓝反色
        probe = image.Image(2, 2, image.RGB565)
        probe.set_pixel(0, 0, (255, 0, 0))
        pb = probe.bytearray()
        self.little_endian = (pb[1] & 0xF8) > (pb[0] & 0xF8)
        del probe

    def snapshot(self):
        if self._csi is not None:
            return self._csi.snapshot()
        return self._sensor.snapshot()


def make_led(name, pyb_idx):
    try:
        import machine
        if hasattr(machine, "LED"):
            l = machine.LED(name)
            l.off()
            return l
    except Exception:
        pass
    try:
        import pyb
        l = pyb.LED(pyb_idx)
        l.off()
        return l
    except Exception:
        class _Dummy:
            def on(self): pass
            def off(self): pass
        return _Dummy()


def make_uart(baud):
    for bus in (3, 1):
        try:
            from machine import UART
            return UART(bus, baud, timeout_char=5)
        except Exception:
            try:
                import pyb
                return pyb.UART(bus, baud, timeout_char=5)
            except Exception:
                pass
    return None


def load_face_cascade():
    for path in ("frontalface", "/rom/haarcascade_frontalface.cascade"):
        try:
            return image.HaarCascade(path, stages=25)
        except Exception:
            pass
    raise RuntimeError("HaarCascade missing! Run Tools -> ROM File System -> Reset ROMFS")


def detect_faces(gray_img, cascade):
    try:
        return gray_img.find_features(cascade, threshold=0.75, scale_factor=1.25)
    except TypeError:
        return gray_img.find_features(cascade, threshold=0.75, scale=1.25)


def crc16_ccitt_false(data, length):
    crc = 0xFFFF
    for i in range(length):
        crc ^= (data[i] << 8)
        for _ in range(8):
            if crc & 0x8000:
                crc = ((crc << 1) ^ 0x1021) & 0xFFFF
            else:
                crc = (crc << 1) & 0xFFFF
    return crc


class GienahLink:
    def __init__(self, uart):
        self.uart = uart
        self.tx_seq = 0
        self.peer_boot = 0
        self._raw = bytearray(112)
        self._wire = bytearray(114)
        self._rx_enc = bytearray(113)
        self._rx_len = 0
        self._rx_discard = False

    def send(self, kind, payload):
        if self.uart is None:
            return
        plen = len(payload)
        if plen > 96:
            return
        self.tx_seq = (self.tx_seq + 1) & 0xFFFF
        struct.pack_into(
            "<BBIIHH",
            self._raw,
            0,
            PROTOCOL_VERSION,
            kind,
            BOOT_ID,
            self.peer_boot,
            self.tx_seq,
            plen,
        )
        for i in range(plen):
            self._raw[14 + i] = payload[i]
        data_len = 14 + plen
        crc = crc16_ccitt_false(self._raw, data_len)
        self._raw[data_len] = crc & 0xFF
        self._raw[data_len + 1] = (crc >> 8) & 0xFF
        raw_len = data_len + 2

        code_idx = 0
        write_idx = 1
        code = 1
        for i in range(raw_len):
            b = self._raw[i]
            if b == 0:
                self._wire[code_idx] = code
                code_idx = write_idx
                write_idx += 1
                code = 1
            else:
                self._wire[write_idx] = b
                write_idx += 1
                code += 1
        self._wire[code_idx] = code
        self._wire[write_idx] = 0
        try:
            self.uart.write(memoryview(self._wire)[: write_idx + 1])
        except Exception:
            pass

    def poll_cmd(self):
        if self.uart is None or not self.uart.any():
            return None
        chunk = self.uart.read()
        if not chunk:
            return None
        for b in chunk:
            if b == 0:
                if self._rx_discard:
                    self._rx_discard = False
                    self._rx_len = 0
                    continue
                if self._rx_len == 0:
                    continue
                frame = self._decode_cobs(self._rx_len)
                self._rx_len = 0
                if frame is not None:
                    return frame
            else:
                if not self._rx_discard:
                    if self._rx_len >= 113:
                        self._rx_discard = True
                    else:
                        self._rx_enc[self._rx_len] = b
                        self._rx_len += 1
        return None

    def _decode_cobs(self, enc_len):
        read = 0
        write = 0
        while read < enc_len:
            code = self._rx_enc[read]
            read += 1
            if code == 0 or (code - 1) > (enc_len - read) or (code - 1) > (112 - write):
                return None
            cnt = code - 1
            for i in range(cnt):
                self._raw[write + i] = self._rx_enc[read + i]
            read += cnt
            write += cnt
            if code != 0xFF and read < enc_len:
                if write >= 112:
                    return None
                self._raw[write] = 0
                write += 1
        if write < 16:
            return None
        data_len = write - 2
        expected = self._raw[data_len] | (self._raw[data_len + 1] << 8)
        if crc16_ccitt_false(self._raw, data_len) != expected:
            return None
        if self._raw[0] != PROTOCOL_VERSION:
            return None
        plen = self._raw[12] | (self._raw[13] << 8)
        if 14 + plen != data_len:
            return None
        self.peer_boot = struct.unpack_from("<I", self._raw, 2)[0]
        kind = self._raw[1]
        return (kind, bytes(memoryview(self._raw)[14:data_len]))


def extract_rgb332_80x60(img_160x120, out_4800, little_endian):
    raw = img_160x120.bytearray()
    dst = 0
    if little_endian:
        for ry in range(60):
            row_off = (ry * 2) * 320
            for rx in range(80):
                idx = row_off + (rx * 4)
                lo = raw[idx]
                hi = raw[idx + 1]
                out_4800[dst] = (hi & 0xE0) | ((hi & 0x07) << 2) | ((lo >> 3) & 0x03)
                dst += 1
    else:
        for ry in range(60):
            row_off = (ry * 2) * 320
            for rx in range(80):
                idx = row_off + (rx * 4)
                hi = raw[idx]
                lo = raw[idx + 1]
                out_4800[dst] = (hi & 0xE0) | ((hi & 0x07) << 2) | ((lo >> 3) & 0x03)
                dst += 1


def dir_exists(path):
    try:
        os.stat(path)
        return True
    except OSError:
        return False


def ensure_dir(path):
    if not dir_exists(path):
        os.mkdir(path)


def sync_fs():
    if hasattr(os, "sync"):
        try:
            os.sync()
        except Exception:
            pass


def load_database():
    ensure_dir(DB_DIR)
    db = {}
    for entry in os.listdir(DB_DIR):
        if not entry.startswith("s"):
            continue
        try:
            uid = int(entry[1:])
        except ValueError:
            continue
        sub = "%s/%s" % (DB_DIR, entry)
        tpls = []
        try:
            files = os.listdir(sub)
        except OSError:
            continue
        for fn in files:
            if fn.endswith(".lbp"):
                try:
                    d = image.load_descriptor("%s/%s" % (sub, fn))
                    if d is not None:
                        tpls.append(d)
                except Exception:
                    pass
        if tpls:
            db[uid] = tpls
    gc.collect()
    print("[DB] Loaded users:", list(db.keys()))
    return db


def clear_user(db, uid):
    sub = "%s/s%d" % (DB_DIR, uid)
    if dir_exists(sub):
        for fn in os.listdir(sub):
            try:
                os.remove("%s/%s" % (sub, fn))
            except OSError:
                pass
    if uid in db:
        del db[uid]
    sync_fs()
    gc.collect()


def largest_face(rects):
    best = None
    best_area = 0
    for r in rects:
        if r[2] < MIN_FACE_SIZE or r[3] < MIN_FACE_SIZE:
            continue
        area = r[2] * r[3]
        if area > best_area:
            best_area = area
            best = r
    return best


def extract_face_lbp(gray_img, rect):
    x, y, w, h = rect
    px = int(w * 0.10)
    py = int(h * 0.10)
    core = (x + px, y + py, max(16, w - 2 * px), max(16, h - 2 * py))
    patch = gray_img.copy(roi=core, x_scale=64.0 / core[2], y_scale=64.0 / core[3])
    patch.histeq()
    desc = patch.find_lbp((0, 0, patch.width(), patch.height()))
    del patch
    return desc


def match_face(desc, db):
    if not db:
        return 0, 65535
    best_uid = 0
    best_score = 65535
    for uid, tpls in db.items():
        dists = [image.match_descriptor(desc, t) for t in tpls]
        dists.sort()
        top = dists[:2] if len(dists) >= 2 else dists
        score = sum(top) // len(top)
        if score < best_score:
            best_score = score
            best_uid = uid
    if best_score <= MATCH_THRESHOLD:
        return best_uid, min(65535, best_score)
    return 0, min(65535, best_score)


def to_gray_reuse(color_img, gray_buf):
    try:
        return color_img.to_grayscale(copy=gray_buf)
    except TypeError:
        return color_img.to_grayscale(copy=True)


def send_meta(link, frame_id, mode, status, uid, step, db_cnt, fps, dist, face_rect):
    if face_rect:
        bx = min(79, max(0, face_rect[0] >> 1))
        by = min(59, max(0, face_rect[1] >> 1))
        bw = min(80 - bx, max(1, face_rect[2] >> 1))
        bh = min(60 - by, max(1, face_rect[3] >> 1))
    else:
        bx = by = bw = bh = 0
    fps_x10 = min(255, max(0, int(fps * 10)))
    payload = struct.pack(
        "<HBBBBBBHBBBBH",
        frame_id & 0xFFFF,
        mode,
        status,
        uid,
        step,
        min(255, db_cnt),
        fps_x10,
        min(65535, dist),
        bx,
        by,
        bw,
        bh,
        0,
    )
    link.send(KIND_VISION_META, payload)


def send_row(link, frame_id, row_idx, rgb332_buf, row_pkt_buf):
    flags = 0x01 | (0x02 if row_idx == 59 else 0x00)
    struct.pack_into("<HBB", row_pkt_buf, 0, frame_id & 0xFFFF, row_idx, flags)
    off = row_idx * 80
    for i in range(80):
        row_pkt_buf[4 + i] = rgb332_buf[off + i]
    link.send(KIND_VISION_ROW, row_pkt_buf)


def enroll_user(cam, gray_buf, cascade, db, uid, leds, link, rgb332_buf, row_pkt_buf):
    led_r, led_g, led_b = leds
    sub = "%s/s%d" % (DB_DIR, uid)
    ensure_dir(DB_DIR)
    ensure_dir(sub)
    clear_user(db, uid)

    print("[ENROLL] User s%d start..." % uid)
    collected = []
    step = 1
    frame_id = 0
    row_cursor = 0
    last_shot = now_ms()

    while step <= TEMPLATES_PER_USER:
        led_r.on()
        img = cam.snapshot()
        extract_rgb332_80x60(img, rgb332_buf, cam.little_endian)
        gray = to_gray_reuse(img, gray_buf)
        face = largest_face(detect_faces(gray, cascade))

        if face and diff_ms(now_ms(), last_shot) >= 900:
            desc = extract_face_lbp(gray, face)
            path = "%s/%d.lbp" % (sub, step)
            image.save_descriptor(desc, path)
            collected.append(desc)

            led_r.off()
            led_b.on()
            delay_ms(150)
            led_b.off()

            print("[ENROLL] Saved %s (%d/%d)" % (path, step, TEMPLATES_PER_USER))
            send_meta(link, frame_id, MODE_ENROLL, STATUS_ENROLL_STEP, uid, step, len(db), 15.0, 0, face)
            step += 1
            last_shot = now_ms()
        else:
            send_meta(link, frame_id, MODE_ENROLL, STATUS_ENROLL_STEP, uid, step - 1, len(db), 15.0, 0, face)

        for _ in range(ROWS_PER_CYCLE):
            send_row(link, frame_id, row_cursor, rgb332_buf, row_pkt_buf)
            row_cursor += 1
            if row_cursor >= 60:
                row_cursor = 0
                frame_id = (frame_id + 1) & 0xFFFF

        if face:
            img.draw_rectangle(face, color=(0, 180, 255))
        img.draw_string(
            4,
            4,
            "ENROLL s%d [%d/%d]" % (uid, min(step, TEMPLATES_PER_USER), TEMPLATES_PER_USER),
            color=(255, 220, 0),
        )

    led_r.off()
    db[uid] = collected
    sync_fs()
    gc.collect()
    for _ in range(2):
        led_g.on()
        delay_ms(140)
        led_g.off()
        delay_ms(140)
    send_meta(link, frame_id, MODE_RECOG, STATUS_ENROLL_DONE, uid, TEMPLATES_PER_USER, len(db), 15.0, 0, None)
    print("[ENROLL] User s%d complete!" % uid)


def main():
    cam = Ov7725ColorCam()
    cascade = load_face_cascade()
    leds = (make_led("LED_RED", 1), make_led("LED_GREEN", 2), make_led("LED_BLUE", 3))
    led_r, led_g, led_b = leds
    link = GienahLink(make_uart(UART_BAUD))

    gray_buf = image.Image(160, 120, image.GRAYSCALE)
    tx_rgb332 = bytearray(4800)
    work_rgb332 = bytearray(4800)
    row_pkt_buf = bytearray(84)

    print("[BOOT] OpenMV4 H7 (%s) | RGB565_LE=%s" % (cam.api, cam.little_endian))
    db = load_database()

    if not db and AUTO_ENROLL_IF_EMPTY:
        delay_ms(1800)
        enroll_user(cam, gray_buf, cascade, db, 1, leds, link, tx_rgb332, row_pkt_buf)

    mode = MODE_RECOG
    votes = []
    tx_frame_id = 1
    row_cursor = 0
    has_locked_frame = False
    last_meta_ms = now_ms()
    clock = time.clock()

    while True:
        pkt = link.poll_cmd()
        if pkt is not None:
            kind, payload = pkt
            if kind == KIND_VISION_CMD and len(payload) >= 4:
                cmd, arg, cmd_seq = struct.unpack_from("<BBH", payload, 0)
                res = 0
                if cmd == 1:
                    mode = MODE_IDLE
                    votes = []
                elif cmd == 2:
                    mode = MODE_DETECT
                    votes = []
                elif cmd == 3:
                    mode = MODE_RECOG
                    votes = []
                elif cmd == 4 and 1 <= arg <= 32:
                    link.send(KIND_VISION_ACK, struct.pack("<HBB", cmd_seq, 0, MODE_ENROLL))
                    enroll_user(cam, gray_buf, cascade, db, arg, leds, link, tx_rgb332, row_pkt_buf)
                    mode = MODE_RECOG
                    votes = []
                    continue
                elif cmd == 5 and 1 <= arg <= 32:
                    clear_user(db, arg)
                    votes = []
                elif cmd == 6:
                    row_cursor = 0
                    has_locked_frame = False
                else:
                    res = 1
                link.send(KIND_VISION_ACK, struct.pack("<HBB", cmd_seq, res, mode))

        if mode == MODE_IDLE:
            led_g.off()
            if diff_ms(now_ms(), last_meta_ms) >= 500:
                send_meta(link, tx_frame_id, MODE_IDLE, STATUS_NO_FACE, 0, 0, len(db), 0.0, 0, None)
                last_meta_ms = now_ms()
            delay_ms(40)
            continue

        clock.tick()
        img = cam.snapshot()
        if not has_locked_frame:
            extract_rgb332_80x60(img, tx_rgb332, cam.little_endian)
            has_locked_frame = True

        gray = to_gray_reuse(img, gray_buf)
        face = largest_face(detect_faces(gray, cascade))

        status = STATUS_NO_FACE
        confirmed_uid = 0
        dist = 0

        if face is None:
            if votes:
                votes.pop(0)
            led_g.off()
        elif mode == MODE_DETECT:
            status = STATUS_DETECTED
        else:
            desc = extract_face_lbp(gray, face)
            raw_uid, dist = match_face(desc, db)
            del desc
            votes.append(raw_uid)
            if len(votes) > VOTE_WINDOW:
                votes.pop(0)
            if raw_uid > 0 and votes.count(raw_uid) >= VOTE_PASS:
                confirmed_uid = raw_uid
                status = STATUS_MATCH
                led_g.on()
            else:
                status = STATUS_STRANGER
                led_g.off()

        now = now_ms()
        if diff_ms(now, last_meta_ms) >= 100 or status == STATUS_MATCH:
            send_meta(link, tx_frame_id, mode, status, confirmed_uid, 0, len(db), clock.fps(), dist, face)
            last_meta_ms = now

        for _ in range(ROWS_PER_CYCLE):
            send_row(link, tx_frame_id, row_cursor, tx_rgb332, row_pkt_buf)
            row_cursor += 1
            if row_cursor >= 60:
                row_cursor = 0
                tx_frame_id = (tx_frame_id + 1) & 0xFFFF
                extract_rgb332_80x60(img, work_rgb332, cam.little_endian)
                tx_rgb332[:] = work_rgb332
                break

        if face:
            box_color = (0, 255, 140) if status == STATUS_MATCH else (255, 80, 80)
            img.draw_rectangle(face, color=box_color)
            tag = ("s%d %d" % (confirmed_uid, dist)) if status == STATUS_MATCH else ("UNK %d" % dist)
            img.draw_string(face[0], max(0, face[1] - 11), tag, color=box_color)
        img.draw_string(3, 3, "%.1fFPS" % clock.fps(), color=(255, 255, 255))


main()
