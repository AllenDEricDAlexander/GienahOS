"""Boundary checks for the lossless, test-only TFT serial stream."""

import struct
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.verify.qemu.panel_capture import (
    HEIGHT,
    PIXELS,
    WIDTH,
    IncompleteCapture,
    decode_capture,
    png_bytes,
)


def frame(number):
    marker = struct.pack("<I", number)
    rows = b"".join(
        struct.pack("<4H", y, 4, 4 * WIDTH, 0xF800) for y in range(0, HEIGHT, 4)
    )
    return (
        b"GTF1" + marker + struct.pack("<HH", WIDTH, HEIGHT) + rows + b"END!" + marker
    )


class CaptureTests(unittest.TestCase):
    def test_select_whole_requested_frame(self):
        pixels = decode_capture(frame(1) + frame(2), 2)
        self.assertEqual(pixels, b"\x00\xf8" * PIXELS)
        png = png_bytes(pixels)
        self.assertEqual(struct.unpack_from(">II", png, 16), (480, 320))

    def test_partial_or_invalid_tile_data_is_not_a_screenshot(self):
        for length in (0, 7, 13, 16, -1):
            with self.assertRaises(IncompleteCapture):
                decode_capture(frame(1)[:length], 1)
        for offset, value in [
            (8, 479),
            (12, 1),
            (14, 5),
            (16, 0),
            (16, 4 * WIDTH + 1),
            (-4, 2),
        ]:
            with self.subTest(offset=offset, value=value):
                corrupt = bytearray(frame(1))
                struct.pack_into("<H", corrupt, offset, value)
                with self.assertRaises(ValueError):
                    decode_capture(corrupt, 1)


if __name__ == "__main__":
    unittest.main()
