#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = ["pyserial==3.5"]
# ///
"""Transfer binary files between the host and a running Z400 panel's TF card."""

import argparse
import re
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

PROMPT = b"gienah> "


def filename(name):
    if not re.fullmatch(r"[a-zA-Z0-9_-]{1,8}(?:\.[a-zA-Z0-9_-]{1,3})?", name):
        raise ValueError("Choose an ASCII 8.3 filename using letters, digits, '-' or '_'")
    return name.upper()


def request(port, line):
    wire = (line + "\r\n").encode("ascii")
    if port.write(wire) != len(wire):
        raise OSError("Short serial write")
    end = time.monotonic() + 8
    reply = bytearray()
    while time.monotonic() < end and len(reply) < 8192:
        reply.extend(port.read_until(PROMPT, 8192 - len(reply)))
        if reply.endswith(PROMPT):
            text = reply[:-len(PROMPT)].decode("ascii", "replace").replace("\r", "").strip()
            if "[STM32 PANIC]" in text or (line and "GienahOS v" in text):
                raise OSError("Panel restarted during transfer")
            return text.removeprefix(line + "\n").strip()
    raise TimeoutError("No shell prompt. Check the port and the panel firmware.")


def connect(port):
    # Opening the board's CH340 can reset the MCU. A blank line is also
    # sufficient to get a prompt on adapters that leave the MCU running.
    request(port, "")
    if "mode=" not in request(port, "panel status"):
        raise ValueError("Unrecognized panel")
    reply = request(port, "tf info")
    if "TF FAT16/32 ready" not in reply:
        raise ValueError(reply)


def size(query, name):
    reply = query(f"tf stat {name}")
    match = re.fullmatch(re.escape(name) + r" (\d+) bytes", reply)
    if not match:
        raise ValueError(reply)
    return int(match[1])


def chunks(query, name, length):
    for offset in range(0, length, 128):
        count = min(128, length - offset)
        reply = query(f"tf read {name} {offset} {count}")
        match = re.fullmatch(rf"TF data offset={offset} bytes={count} hex=([a-fA-F0-9]+)", reply)
        if not match or len(match[1]) != count * 2:
            raise ValueError(f"Invalid block at {offset}: {reply}")
        yield bytes.fromhex(match[1])


def compare(query, name, stream, length):
    stream.seek(0)
    for block in chunks(query, name, length):
        if stream.read(len(block)) != block:
            raise ValueError("Card contents differ from the local file")


def upload(query, local, remote, resume):
    name = filename(remote)
    with local.open("rb") as source:
        length = source.seek(0, 2)
        if length > 0xFFFFFFFF:
            raise ValueError("File exceeds FAT size limit")
        source.seek(0)
        offset = 0
        if resume:
            offset = size(query, name)
            if offset > length:
                raise ValueError("Card file is longer than the local file")
            compare(query, name, source, offset)
        else:
            reply = query(f"tf create {name}")
            if reply != f"TF created {name} bytes=0":
                raise ValueError(reply)
        while offset < length:
            block = source.read(min(40, length - offset))
            if not block:
                raise OSError("Local file truncated")
            reply = query(f"tf append {name} {offset} {block.hex()}")
            offset += len(block)
            if reply != f"TF appended {name} bytes={offset}":
                raise ValueError(reply)
        if size(query, name) != length:
            raise ValueError("Unexpected final length")
        compare(query, name, source, length)
        return length


def download(query, remote, local):
    name = filename(remote)
    length = size(query, name)
    with local.open("xb") as dest:
        try:
            for block in chunks(query, name, length):
                dest.write(block)
            if size(query, name) != length:
                raise ValueError("Card file changed during download")
            dest.flush()
        except BaseException:
            dest.close()
            local.unlink(missing_ok=True)
            raise
    return length


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", required=True)
    sub = parser.add_subparsers(dest="operation", required=True)
    put = sub.add_parser("put")
    put.add_argument("local", type=Path)
    put.add_argument("remote")
    put.add_argument("--resume", action="store_true")
    get = sub.add_parser("get")
    get.add_argument("remote")
    get.add_argument("local", type=Path)
    args = parser.parse_args()
    try:
        import serial

        filename(args.remote)
        with serial.Serial(baudrate=115200, timeout=0.1, write_timeout=2) as port:
            port.port = args.port
            port.dtr = port.rts = False
            port.open()
            connect(port)

            def query(line):
                return request(port, line)

            if args.operation == "put":
                length = upload(query, args.local, args.remote, args.resume)
            else:
                length = download(query, args.remote, args.local)
            print(f"{args.operation} {args.remote} OK ({length} bytes)")
    except (OSError, ValueError, ImportError) as exc:
        parser.exit(1, f"TF transfer failed: {exc}\n")


if __name__ == "__main__":
    main()
