"""Test host serial pacing without accessing any physical port."""

import struct
import sys
import unittest
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.flash.stm32_serial_update import ACK, DONE, NAK, PAGE_BYTES, READY, WAIT, frame, transfer
from tools.image.stm32_boot_image import LAYOUTS, image_trailer


class SerialTranscript:
    def __init__(self, expected, replies):
        self.expected = expected
        self.replies = replies
        self.inbox = bytearray(b"Gienah bootloader\r\n" + WAIT)
        self.writes = 0

    def read(self, count):
        result = bytes(self.inbox[:count])
        del self.inbox[:count]
        return result

    def readline(self):
        end = self.inbox.index(b"\n") + 1
        return self.read(end)

    def write(self, data):
        if self.inbox:
            raise AssertionError("Host wrote before consuming acknowledgement")
        if data != self.expected[self.writes]:
            raise AssertionError("Unexpected protocol frame")
        self.inbox.extend(self.replies[self.writes])
        self.writes += 1
        return len(data)

    def flush(self):
        pass


class Stm32SerialTests(unittest.TestCase):
    def setUp(self):
        layout = LAYOUTS["stm32f103ze"]
        base = layout["slot_a"][0]
        self.payload = struct.pack("<II", layout["ram_end"], base + 9) + b"\x11" * PAGE_BYTES
        self.header = image_trailer(base, self.payload, 1)
        self.package = self.header + self.payload
        self.expected = [
            b"GNUP", self.header, frame(0, self.payload[:PAGE_BYTES]),
            frame(1, self.payload[PAGE_BYTES:]),
        ]

    def test_frame_encoding_independently(self):
        block = bytes([0x50, 0x60, 0x70])
        body = struct.pack("<I", 5) + block
        self.assertEqual(frame(5, block), body + struct.pack("<I", zlib.crc32(body)))

    def test_update_waits_for_header_each_page_and_final_commit(self):
        port = SerialTranscript(self.expected, [READY, ACK, ACK, ACK + ACK + DONE])
        messages = []
        transfer(port, self.package, progress=messages.append)
        self.assertEqual(port.writes, len(self.expected))
        self.assertTrue(messages[-1].endswith("Rebooting."))

    def test_device_rejection_stops_immediately(self):
        port = SerialTranscript(self.expected, [READY, ACK, NAK + b"BOOT UPDATE FRAME\r\n"])
        with self.assertRaisesRegex(ValueError, "application page 0"):
            transfer(port, self.package, progress=lambda _: None)
        self.assertEqual(port.writes, 3)

    def test_uncommitted_image_does_not_report_success(self):
        port = SerialTranscript(self.expected, [READY, ACK, ACK, ACK + NAK + b"BOOT UPDATE STORAGE\r\n"])
        messages = []
        with self.assertRaisesRegex(ValueError, "journal commit"):
            transfer(port, self.package, progress=messages.append)
        self.assertFalse(any("Rebooting" in line for line in messages))


if __name__ == "__main__":
    unittest.main()
