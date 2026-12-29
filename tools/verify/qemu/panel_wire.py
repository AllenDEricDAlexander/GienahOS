"""Host-side reference codec shared by the fault harness and full paired QEMU run."""

from __future__ import annotations

import struct
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

ARM_SIDE = "stm32"
ESP_SIDE = "esp8266"
PEER = {ARM_SIDE: ESP_SIDE, ESP_SIDE: ARM_SIDE}
HELLO, HELLO_ACK, SAMPLE, PING = 1, 2, 3, 4
SET, RESULT = 0x10, 0x11
HISTORY_READ, HISTORY_REPLY = 0x22, 0x23
BOOT, COMMAND, QUERY, STATS, COMMAND_RESULT = range(0xF0, 0xF5)
NORMAL_KINDS = {HELLO, HELLO_ACK, SAMPLE, PING, SET, RESULT}
DEBUG_KINDS = {BOOT, COMMAND, QUERY, STATS, COMMAND_RESULT}
KIND_NAMES = {
    HELLO: "HELLO",
    HELLO_ACK: "HELLO_ACK",
    SAMPLE: "SAMPLE",
    PING: "PING",
    SET: "SET",
    RESULT: "RESULT",
    BOOT: "BOOT",
    COMMAND: "COMMAND",
    QUERY: "QUERY",
    STATS: "STATS",
    0x20: "GATEWAY_STATUS",
    0x21: "LINK_STATS",
    HISTORY_READ: "HISTORY_READ",
    HISTORY_REPLY: "HISTORY_REPLY",
    0x30: "VISION_META",
    0x31: "VISION_ROW",
    0x32: "VISION_CMD",
    0x33: "VISION_ACK",
    COMMAND_RESULT: "COMMAND_RESULT",
}
HEADER = struct.Struct("<BBIIHH")
STAT_PACKET = struct.Struct("<BIIIIIIII")
SAMPLE_PACKET = struct.Struct("<BBBBIII8i4B")
RESULT_NAMES = ("APPLIED", "INVALID", "BUSY", "OFFLINE", "TIMEOUT", "CONFLICT")
SESSION_PAYLOAD_BYTES = {
    HELLO_ACK: 4,
    PING: 4,
    SAMPLE: SAMPLE_PACKET.size + 4,
    SET: 5,
    RESULT: 6,
}
MARKER = b"LINK_READY\x00"
MAX_FRAME = HEADER.size + 96 + 4  # CRC, COBS code, delimiter
BOOT_IDS = {ARM_SIDE: 0x10300001, ESP_SIDE: 0x82660001}


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def crc16(data):
    """CRC-16/CCITT-FALSE, independently implemented for the test peer."""
    crc = 0xFFFF
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ (0x1021 if crc & 0x8000 else 0)) & 0xFFFF
    return crc


def cobs_encode(raw):
    out = bytearray([0])
    code_at = 0
    code = 1
    for byte in raw:
        if byte == 0 or code == 0xFF:
            out[code_at] = code
            code_at = len(out)
            out.append(0)
            code = 1
            if byte == 0:
                continue
        out.append(byte)
        code += 1
    out[code_at] = code
    return bytes(out)


def cobs_decode(encoded):
    result = bytearray()
    at = 0
    while at < len(encoded):
        code = encoded[at]
        end = at + code
        if code == 0 or end > len(encoded):
            raise ValueError("invalid COBS block")
        body = encoded[at + 1 : end]
        if 0 in body:
            raise ValueError("zero byte in COBS block")
        result.extend(body)
        if code != 0xFF and end < len(encoded):
            result.append(0)
        at = end
    return bytes(result)


@dataclass(frozen=True)
class Frame:
    kind: int
    src_boot: int
    dst_boot: int
    seq: int
    payload: bytes = b""

    def encode(self):
        if len(self.payload) > 96:
            raise ValueError("payload exceeds 96 bytes")
        raw = (
            HEADER.pack(
                1, self.kind, self.src_boot, self.dst_boot, self.seq, len(self.payload)
            )
            + self.payload
        )
        return cobs_encode(raw + struct.pack("<H", crc16(raw))) + b"\0"

    @classmethod
    def decode(cls, wire):
        if not wire.endswith(b"\0") or len(wire) > MAX_FRAME:
            raise ValueError("invalid frame length")
        raw = cobs_decode(wire[:-1])
        if len(raw) < HEADER.size + 2:
            raise ValueError("short raw frame")
        if crc16(raw[:-2]) != struct.unpack_from("<H", raw, len(raw) - 2)[0]:
            raise ValueError("bad CRC")
        version, kind, src, dst, seq, length = HEADER.unpack_from(raw)
        if version != 1 or length > 96 or len(raw) != HEADER.size + length + 2:
            raise ValueError("invalid header")
        return cls(kind, src, dst, seq, raw[HEADER.size : -2])

    def fields(self):
        result = {
            "kind": KIND_NAMES.get(self.kind, self.kind),
            "kind_number": self.kind,
            "src_boot": self.src_boot,
            "dst_boot": self.dst_boot,
            "seq": self.seq,
            "payload": self.payload.hex(),
        }
        if self.session is not None:
            result["session"] = self.session
        return result

    @property
    def session(self):
        if (
            self.kind in SESSION_PAYLOAD_BYTES
            or self.kind in (0x20, 0x21, HISTORY_READ, HISTORY_REPLY)
        ) and len(self.payload) >= 4:
            return struct.unpack("<I", self.payload[-4:])[0]
        return None


def corrupt_crc(wire):
    raw = bytearray(cobs_decode(wire[:-1]))
    raw[-1] ^= 0x80  # alter only one CRC byte; re-encode a valid COBS frame
    return cobs_encode(raw) + b"\0"


def codec_self_check():
    check(crc16(b"123456789") == 0x29B1, "CRC reference vector failed")
    for data in (b"", b"abc", b"a\0b\0", bytes(range(256))):
        check(cobs_decode(cobs_encode(data)) == data, "COBS round trip failed")
    frame = Frame(SET, 0x82660001, 0x10300001, 9, b"\0" + struct.pack("<I", 1))
    check(Frame.decode(frame.encode()) == frame, "wire round trip failed")
    try:
        Frame.decode(corrupt_crc(frame.encode()))
    except ValueError as err:
        check(str(err) == "bad CRC", "CRC injection also changed framing")
    else:
        raise AssertionError("corrupt CRC passed test codec")
