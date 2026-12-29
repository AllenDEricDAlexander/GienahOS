#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyserial==3.5"]
# ///
"""Upgrade an installed Gienah STM32F103ZE bootloader via USART1 (115200 8N1)."""

import argparse
import struct
import sys
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.image.stm32_boot_image import LAYOUTS, read_serial_update

WAIT = b"BOOT UPDATE WAIT\r\n"
READY = b"BOOT UPDATE READY GNS1\r\n"
DONE = b"BOOT UPDATE OK\r\n"
ACK = b"\x06"
NAK = b"\x15"
PAGE_BYTES = LAYOUTS["stm32f103ze"]["page_bytes"]


def frame(index, block):
    body = struct.pack("<I", index) + block
    return body + struct.pack("<I", zlib.crc32(body))


def wait_marker(port, marker, timeout):
    deadline = time.monotonic() + timeout
    tail = bytearray()
    while time.monotonic() < deadline:
        tail.extend(port.read(1))
        if tail.endswith(marker):
            return
        if len(tail) >= len(marker):
            del tail[:-len(marker)]
    raise TimeoutError(f"No {marker.decode().strip()} from loader")


def send(port, data):
    if port.write(data) != len(data):
        raise OSError("Short serial write")
    port.flush()


def expect_ack(port, operation, timeout=4.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        response = port.read(1)
        if response == ACK:
            return
        if response == NAK:
            detail = port.readline().decode("ascii", "replace").strip()
            raise ValueError(f"Loader rejected {operation}: {detail}")
        if response:
            raise ValueError(f"Unexpected response {response!r} during {operation}")
    raise TimeoutError(f"Loader did not acknowledge {operation}")


def transfer(port, package, wait=30.0, progress=print):
    header, payload = read_serial_update(package)
    progress("Reset the board with BOOT0 low. Waiting for the Gienah loader.")
    wait_marker(port, WAIT, wait)
    send(port, b"GNUP")
    wait_marker(port, READY, 3.0)
    send(port, header)
    expect_ack(port, "image header")
    for index, offset in enumerate(range(0, len(payload), PAGE_BYTES)):
        block = payload[offset : offset + PAGE_BYTES]
        send(port, frame(index, block))
        expect_ack(port, f"application page {index}")
        if index % 16 == 15 or offset + len(block) == len(payload):
            progress(f"Programmed {offset + len(block)} / {len(payload)} bytes")
    expect_ack(port, "image validation and journal commit", timeout=12.0)
    wait_marker(port, DONE, 3.0)
    progress("Serial update verified and committed by the loader. Rebooting.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path, help="update.bin from a physical ZE loader build")
    parser.add_argument("--port", help="Board USB-TTL serial port")
    parser.add_argument("--check", action="store_true", help="Validate the package without connecting")
    parser.add_argument("--wait", type=float, default=30.0, help="Seconds to wait for a board reset")
    args = parser.parse_args()
    try:
        package = args.image.read_bytes()
        _, payload = read_serial_update(package)
        print(f"ZE application image: {len(payload)} bytes, CRC32={zlib.crc32(payload):08X}")
        if args.check:
            return
        if not args.port or not 0 < args.wait <= 600:
            parser.error("Specify --port and a --wait between 0 and 600 seconds")
        try:
            import serial
        except ImportError:
            parser.error("Use uv run or install pyserial 3.5")
        with serial.Serial(baudrate=115200, timeout=0.1, write_timeout=4.0) as port:
            port.dtr = False
            port.rts = False
            port.port = args.port
            port.open()
            port.reset_input_buffer()
            transfer(port, package, wait=args.wait)
    except (OSError, ValueError) as error:
        raise SystemExit(
            f"[stm32_serial_update] {error}. Reset the board and retry the complete package if interrupted."
        ) from error


if __name__ == "__main__":
    main()
