#!/usr/bin/env python3
"""Decode an actual paired-QEMU TFT frame from its dedicated UART2 file.

Start the guest with a third serial backend (-serial file:PATH). Select a live
monitor page, record the current UART2 file offset, and issue `board lcd capture`
on the ordinary UART0 console. Pass the returned ID and offset to wait_capture.
"""

from __future__ import annotations

import argparse
import binascii
import struct
import sys
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

WIDTH = 480
HEIGHT = 320
PIXELS = WIDTH * HEIGHT
MAX_WIRE_BYTES = PIXELS * 4 + HEIGHT * 4 + 20
PAIR = struct.Struct("<HH")


class IncompleteCapture(ValueError):
    """The capture has not reached its end record yet."""


def decode_capture(data: bytes, capture_id: int) -> bytes:
    """Return a coherent 480x320 raw RGB565 image with strict row validation."""
    marker = b"GTF1" + struct.pack("<I", capture_id)
    start = data.find(marker)
    if start < 0:
        raise IncompleteCapture("missing capture header")
    pos = start + len(marker)
    rgb565 = bytearray()

    def pair() -> tuple[int, int]:
        nonlocal pos
        if pos + PAIR.size > len(data):
            raise IncompleteCapture("truncated capture pair")
        result = PAIR.unpack_from(data, pos)
        pos += PAIR.size
        return result

    if pair() != (WIDTH, HEIGHT):
        raise ValueError("unexpected TFT dimensions")
    y = 0
    while y < HEIGHT:
        tile_y, rows = pair()
        if tile_y != y or not 1 <= rows <= min(4, HEIGHT - y):
            raise ValueError("invalid or non-sequential TFT tile")
        remaining = WIDTH * rows
        while remaining:
            count, pixel = pair()
            if not 1 <= count <= remaining:
                raise ValueError("invalid RGB565 run length")
            rgb565.extend(struct.pack("<H", pixel) * count)
            remaining -= count
        y += rows

    end = b"END!" + struct.pack("<I", capture_id)
    if pos + len(end) > len(data):
        raise IncompleteCapture("missing capture end")
    if data[pos : pos + len(end)] != end:
        raise ValueError("invalid TFT capture end or capture ID")
    if len(rgb565) != PIXELS * 2:
        raise ValueError("incomplete TFT pixel grid")
    return bytes(rgb565)


def png_bytes(raw: bytes) -> bytes:
    """Encode losslessly reconstructed RGB565 pixels as an ordinary RGB PNG."""
    if len(raw) != PIXELS * 2:
        raise ValueError("incorrect RGB565 image size")
    scanlines = bytearray()
    for i, (value,) in enumerate(struct.iter_unpack("<H", raw)):
        if i % WIDTH == 0:
            scanlines.append(0)  # PNG filter None
        scanlines.extend(
            (
                ((value >> 11) & 31) * 255 // 31,
                ((value >> 5) & 63) * 255 // 63,
                (value & 31) * 255 // 31,
            )
        )

    def chunk(kind: bytes, payload: bytes) -> bytes:
        crc = binascii.crc32(kind + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", crc)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(scanlines, 9))
        + chunk(b"IEND", b"")
    )


def wait_capture(
    path: Path | str,
    capture_id: int,
    output: Path | str,
    *,
    offset: int = 0,
    timeout: float = 8.0,
) -> Path:
    """Wait for a complete capture from the local QEMU file and write its PNG."""
    path, output = Path(path), Path(output)
    if offset < 0 or timeout <= 0 or not 1 <= capture_id <= 0xFFFFFFFF:
        raise ValueError("invalid capture arguments")
    deadline = time.monotonic() + timeout
    last_size = -1
    while time.monotonic() < deadline:
        try:
            size = path.stat().st_size
        except FileNotFoundError:
            size = 0
        if size > offset and size != last_size:
            last_size = size
            with path.open("rb") as source:
                source.seek(offset)
                data = source.read(MAX_WIRE_BYTES + 1)
            if len(data) > MAX_WIRE_BYTES:
                raise ValueError("capture stream exceeds the maximum frame size")
            try:
                pixels = decode_capture(data, capture_id)
            except IncompleteCapture:
                pass
            else:
                output.parent.mkdir(parents=True, exist_ok=True)
                output.write_bytes(png_bytes(pixels))
                return output
        time.sleep(0.04)
    raise TimeoutError(f"TFT capture {capture_id} did not complete in {timeout:.1f}s")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uart2", type=Path)
    parser.add_argument("capture_id", type=int)
    parser.add_argument("output", type=Path)
    parser.add_argument("--offset", type=int, default=0)
    parser.add_argument("--timeout", type=float, default=8.0)
    args = parser.parse_args()
    print(
        wait_capture(
            args.uart2,
            args.capture_id,
            args.output,
            offset=args.offset,
            timeout=args.timeout,
        )
    )
