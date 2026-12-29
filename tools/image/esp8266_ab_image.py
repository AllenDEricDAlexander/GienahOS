#!/usr/bin/env python3
"""Create two LX106 QEMU boot slots, each containing a native NodeMCU RTOS ELF.

The physical ESP8266 eboot image format is unrelated to this model-specific
container. QEMU exposes large RAM-backed slot addresses and does not use the
physical chip's SPI Flash cache mapping.
"""

import argparse
import pathlib
import shlex
import struct
import sys
import zlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.image.esp8266_elf2bin import find_tool, get_entry_point, get_section_info
from tools.image.stm32_boot_image import journal_record

SLOT_BASES = {"a": 0x61000000, "b": 0x61200000}
SLOT_CAPACITY = 2 * 1024 * 1024
FACTORY_SEED = 0x62100000
JOURNAL_PAGE_BYTES = 4096
PAYLOAD_HEADER_BYTES = 64
IMAGE_HEADER_BYTES = 32
SEGMENTS = (
    (".text", 0x40100000, 32 * 1024),
    (".data", 0x3FFE8000, 80 * 1024),
    (".irom0.text", 0x40210000, 960 * 1024),
)


def pack_slot(elf, slot, toolchain_bin, version):
    readelf = find_tool(toolchain_bin, "xtensa-lx106-elf-readelf")
    objdump = find_tool(toolchain_bin, "xtensa-lx106-elf-objdump")
    objcopy = find_tool(toolchain_bin, "xtensa-lx106-elf-objcopy")
    reset_section = get_section_info(objdump, objcopy, str(elf), ".ResetVector.text")
    if reset_section is None or reset_section[0] != 0x50000000:
        raise ValueError(f"Only a QEMU NodeMCU ELF is supported: {elf}")

    entry = get_entry_point(readelf, str(elf))
    payload = bytearray(PAYLOAD_HEADER_BYTES)
    struct.pack_into("<4sIII", payload, 0, b"GXLX", 1, entry, len(SEGMENTS))
    for index, (section, address, maximum) in enumerate(SEGMENTS):
        info = get_section_info(objdump, objcopy, str(elf), section)
        if info is None:
            raise ValueError(f"Required QEMU application section {section} missing: {elf}")
        linked, data = info
        if linked != address or not data or len(data) > maximum or len(data) & 3:
            raise ValueError(f"Invalid {section} linked region: {elf}")
        if index == 0 and not address <= entry < address + len(data):
            raise ValueError(f"Application entry outside IRAM: {elf}")
        struct.pack_into("<III", payload, 16 + 12 * index, address, len(payload), len(data))
        payload.extend(data)

    if len(payload) + IMAGE_HEADER_BYTES > SLOT_CAPACITY:
        raise ValueError(f"Application exceeds QEMU slot capacity: {elf}")
    checksum = zlib.crc32(payload)
    header = struct.pack(
        "<4sIIIIII",
        b"GNBI",
        1,
        SLOT_BASES[slot],
        len(payload),
        checksum,
        version,
        0,
    )
    output = header + struct.pack("<I", zlib.crc32(header)) + payload
    print(f"slot {slot.upper()} @ {SLOT_BASES[slot]:#010x}: {len(output)} B, CRC32 {checksum:08X}")
    return bytes(output), checksum


def build_slots(output_dir, slot_a, slot_b, toolchain_bin, trial_b=False, version_a=1, version_b=2):
    output_dir = pathlib.Path(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    if trial_b and slot_b is None:
        raise ValueError("A trial requires an image in slot B")

    a_data, active_crc = pack_slot(slot_a, "a", toolchain_bin, version_a)
    a_path = output_dir / "slot-a.bin"
    a_path.write_bytes(a_data)
    b_path = None
    trial_crc = None
    if slot_b:
        b_data, trial_crc = pack_slot(slot_b, "b", toolchain_bin, version_b)
        b_path = output_dir / "slot-b.bin"
        b_path.write_bytes(b_data)

    seed = bytearray(b"\xff" * (2 * JOURNAL_PAGE_BYTES))
    seed[:IMAGE_HEADER_BYTES] = journal_record(active_crc, trial_crc if trial_b else None)
    seed_path = output_dir / "factory-journal.bin"
    seed_path.write_bytes(seed)
    return a_path, b_path, seed_path


def qemu_command(loader, files, qmp=None):
    a_path, b_path, seed_path = files
    command = [
        "qemu-system-xtensa",
        "-M",
        "lx60-nommu",
        "-cpu",
        "lx106",
        "-nographic",
        "-monitor",
        "none",
        "-kernel",
        str(loader),
    ]
    for path, address in (
        (a_path, SLOT_BASES["a"]),
        (b_path, SLOT_BASES["b"]),
        (seed_path, FACTORY_SEED),
    ):
        if path:
            command += ["-device", f"loader,file={path},addr={address:#x},force-raw=on"]
    if qmp is not None:
        command += ["-qmp", f"unix:{qmp},server=on,wait=off"]
    return command


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--loader", required=True, type=pathlib.Path)
    parser.add_argument("--slot-a", required=True, type=pathlib.Path)
    parser.add_argument("--slot-b", type=pathlib.Path)
    parser.add_argument("--trial-b", action="store_true")
    parser.add_argument("--toolchain-bin", default="")
    parser.add_argument("--output-dir", required=True, type=pathlib.Path)
    args = parser.parse_args()
    try:
        files = build_slots(
            args.output_dir,
            args.slot_a,
            args.slot_b,
            args.toolchain_bin,
            args.trial_b,
        )
    except (OSError, ValueError, RuntimeError) as error:
        raise SystemExit(f"[esp8266_ab_image] ERROR: {error}") from error
    print(shlex.join(qemu_command(args.loader, files)))


if __name__ == "__main__":
    main()
