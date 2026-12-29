#!/usr/bin/env python3
"""Assemble a Cortex-M3 bootloader, independently linked applications and metadata.

The output is a flat flash image. A represented application's native vector table
is at its slot base. A compact CRC-32 trailer sits in the last 32 bytes of the
slot, leaving the application's normal Reset handler and sections unchanged.
"""

import argparse
import pathlib
import struct
import sys
import zlib

ROOT = pathlib.Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

TRAILER_BYTES = 32
PAGE_BYTES = 1024
LAYOUTS = {
    "qemu": {
        "base": 0x00000000,
        "size": 0x40000,
        "loader_size": 0x4000,
        "slot_a": (0x00004000, 0x1C000),
        "slot_b": (0x00020000, 0x1C000),
        "ram_end": 0x2000F800,
        "metadata": 0x0003F800,
        "page_bytes": PAGE_BYTES,
    },
    "stm32f103c8": {
        "base": 0x08000000,
        "size": 0x10000,
        "loader_size": 0x3000,
        "slot_a": (0x08003000, 0xC800),
        "slot_b": None,
        "ram_end": 0x20005000,
        "metadata": 0x0800F800,
        "page_bytes": PAGE_BYTES,
    },
    "stm32f103ze": {
        "base": 0x08000000,
        "size": 0x80000,
        "loader_size": 0x4000,
        "slot_a": (0x08004000, 0x7B000),
        "slot_b": None,
        "ram_end": 0x20010000,
        "metadata": 0x0807F000,
        "page_bytes": 2048,
    },
    "qemu-ze-single": {
        "base": 0x00000000,
        "size": 0x40000,
        "loader_size": 0x4000,
        "slot_a": (0x00004000, 0x3B800),
        "slot_b": None,
        "ram_end": 0x2000F800,
        "metadata": 0x0003F800,
        "page_bytes": PAGE_BYTES,
    },
}


def read_elf_image(path, base, size, ram_end):
    """Use PT_LOAD physical addresses (including the ROM init image for .data)."""
    raw = pathlib.Path(path).read_bytes()
    if len(raw) < 52:
        raise ValueError(f"Truncated ELF: {path}")
    (
        ident,
        e_type,
        machine,
        _,
        entry,
        phoff,
        shoff,
        _,
        _,
        phentsize,
        phnum,
        shentsize,
        shnum,
        _,
    ) = struct.unpack_from(
        "<16sHHIIIIIHHHHHH",
        raw,
    )
    if ident[:6] != b"\x7fELF\x01\x01" or e_type != 2 or machine != 40:
        raise ValueError(f"Expected a little-endian executable ARM ELF: {path}")
    if phentsize != 32 or phoff + phentsize * phnum > len(raw):
        raise ValueError(f"Invalid ELF program header table: {path}")

    if shnum and (shentsize != 40 or shoff + shentsize * shnum > len(raw)):
        raise ValueError(f"Invalid ELF section header table: {path}")
    allocated_sections = []
    for index in range(shnum):
        _, typ, flags, _, offset, section_size, *_ = struct.unpack_from(
            "<IIIIIIIIII",
            raw,
            shoff + index * shentsize,
        )
        if section_size and typ != 8 and flags & 2:
            allocated_sections.append((offset, offset + section_size))

    ranges = []
    for index in range(phnum):
        typ, offset, vaddr, paddr, filesz, memsz, flags, _ = struct.unpack_from(
            "<IIIIIIII",
            raw,
            phoff + index * phentsize,
        )
        if typ != 1:
            continue
        # ELF linkers can add a read-only PT_LOAD containing only the headers,
        # e.g. for an image linked at 0x4000. Those bytes are not MCU firmware.
        if (
            paddr < base
            and offset == 0
            and flags == 4
            and memsz == filesz
            and shnum
            and not any(start < filesz for start, _ in allocated_sections)
        ):
            continue
        if memsz and not (
            (base <= vaddr and vaddr + memsz <= base + size)
            or (0x20000000 <= vaddr and vaddr + memsz <= ram_end)
        ):
            raise ValueError(f"ELF virtual segment outside application Flash/RAM: {path}")
        if filesz == 0:
            continue
        end = paddr + filesz
        if (
            not base <= paddr < base + size
            or end > base + size
            or offset + filesz > len(raw)
            or memsz < filesz
        ):
            raise ValueError(
                f"ELF load segment outside flash range {base:#x}..{base + size:#x}: {path}"
            )
        ranges.append((paddr, end, offset))

    if not ranges:
        raise ValueError(f"No flash load segments: {path}")
    ranges.sort()
    last_end = base
    for address, end, _ in ranges:
        if address < last_end:
            raise ValueError(f"Overlapping flash load segments: {path}")
        last_end = end
    if ranges[0][0] != base:
        raise ValueError(f"Expected vector table at {base:#x}: {path}")

    image = bytearray(b"\xff" * (last_end - base))
    for address, end, offset in ranges:
        image[address - base : end - base] = raw[offset : offset + end - address]

    if len(image) < 8:
        raise ValueError(f"No complete vector table: {path}")
    stack, reset = struct.unpack_from("<II", image)
    if (
        not 0x20000000 < stack <= ram_end
        or stack & 7
        or reset & 1 == 0
        or not base + 8 <= reset & ~1 < last_end
        or reset != entry
    ):
        raise ValueError(f"Invalid vector table or reset entry {reset:#x}: {path}")
    return bytes(image)


def intel_hex(base: int, image: bytes) -> bytes:
    """Address the entire factory image, including erased bytes and metadata."""
    if not image or base < 0 or base % 16 or base + len(image) > 1 << 32:
        raise ValueError("Expected a non-empty image at a 16-byte aligned 32-bit base")

    def record(kind, address, payload):
        body = struct.pack(">BHB", len(payload), address, kind) + payload
        return f":{body.hex().upper()}{-sum(body) & 0xFF:02X}\r\n"

    lines = []
    for offset in range(0, len(image), 16):
        address = base + offset
        if offset == 0 or address & 0xFFFF == 0:
            lines.append(record(4, 0, struct.pack(">H", address >> 16)))
        lines.append(record(0, address & 0xFFFF, image[offset : offset + 16]))
    lines.append(record(1, 0, b""))
    return "".join(lines).encode("ascii")


def image_trailer(base, image, version):
    if len(image) < 8:
        raise ValueError("Image is too small")
    checksum = zlib.crc32(image)
    header = struct.pack("<4sIIIIII", b"GNBI", 1, base, len(image), checksum, version, 0)
    return header + struct.pack("<I", zlib.crc32(header))


def build_serial_update(slot_a, version=1):
    """Compact ZE serial container: the checked trailer followed by its payload."""
    layout = LAYOUTS["stm32f103ze"]
    base, size = layout["slot_a"]
    payload = read_elf_image(slot_a, base, size - TRAILER_BYTES, layout["ram_end"])
    return image_trailer(base, payload, version) + payload


def read_serial_update(body):
    """Validate the entire package and vector table before opening a serial port."""
    layout = LAYOUTS["stm32f103ze"]
    base, capacity = layout["slot_a"]
    if len(body) < TRAILER_BYTES + 8:
        raise ValueError("Truncated serial update")
    header, payload = body[:TRAILER_BYTES], body[TRAILER_BYTES:]
    magic, fmt, address, length, checksum, _, reserved, header_crc = struct.unpack(
        "<4sIIIIIII", header
    )
    if (
        magic != b"GNBI"
        or fmt != 1
        or reserved != 0
        or address != base
        or not 8 <= length <= capacity - TRAILER_BYTES
        or length != len(payload)
        or header_crc != zlib.crc32(header[:-4])
        or checksum != zlib.crc32(payload)
    ):
        raise ValueError("Invalid ZE serial update header, size or checksum")
    stack, reset = struct.unpack_from("<II", payload)
    if (
        not 0x20000000 < stack <= layout["ram_end"]
        or stack & 7
        or not reset & 1
        or not base + 8 <= reset & ~1 < base + length
    ):
        raise ValueError("Invalid ZE serial update vector table")
    return header, payload


def journal_record(active_crc, trial_crc=None, sequence=0):
    record = bytearray(TRAILER_BYTES)
    record[:4] = b"GNBJ"
    struct.pack_into("<I", record, 4, sequence)
    record[8] = 0  # Confirmed slot A
    record[9] = 0xFF if trial_crc is None else 1
    record[10] = 0  # Trial not yet attempted
    record[11] = 1  # Format version
    struct.pack_into("<I", record, 12, active_crc)
    if trial_crc is not None:
        struct.pack_into("<I", record, 16, trial_crc)
    struct.pack_into("<I", record, 28, zlib.crc32(record[:28]))
    return bytes(record)


def place_slot(output, flash_origin, elf, layout, ram_end, version):
    base, size = layout
    app = read_elf_image(elf, base, size - TRAILER_BYTES, ram_end)
    start = base - flash_origin
    output[start : start + len(app)] = app
    output[start + size - TRAILER_BYTES : start + size] = image_trailer(base, app, version)
    print(
        f"  slot at {base:#010x}: {len(app)} B / {size - TRAILER_BYTES} B, CRC32 {zlib.crc32(app):08X}"
    )
    return zlib.crc32(app)


def build_image(platform, loader, slot_a, slot_b=None, trial_b=False, version_a=1, version_b=2):
    layout = LAYOUTS[platform]
    base = layout["base"]
    if slot_b and layout["slot_b"] is None:
        raise ValueError(f"Physical {platform.upper()} layout has only one application slot")
    if trial_b and slot_b is None:
        raise ValueError("Trial requires an installed slot B image")

    output = bytearray(b"\xff" * layout["size"])
    boot = read_elf_image(loader, base, layout["loader_size"], layout["ram_end"])
    # The C8 and ZE loaders start at the same Flash address. Detect an
    # accidentally reused C8 loader by its vector table's initial MSP.
    if not platform.startswith("qemu") and struct.unpack_from("<I", boot)[0] != layout["ram_end"]:
        ram_kib = (layout["ram_end"] - 0x20000000) // 1024
        raise ValueError(f"{platform.upper()} loader must use the {ram_kib} KiB SRAM layout")
    output[: len(boot)] = boot
    print(f"  bootloader: {len(boot)} B / {layout['loader_size']} B")
    active_crc = place_slot(output, base, slot_a, layout["slot_a"], layout["ram_end"], version_a)
    trial_crc = None
    if slot_b:
        trial_crc = place_slot(output, base, slot_b, layout["slot_b"], layout["ram_end"], version_b)
    metadata = layout["metadata"] - base
    output[metadata : metadata + TRAILER_BYTES] = journal_record(
        active_crc,
        trial_crc if trial_b else None,
    )
    return bytes(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--platform", required=True, choices=LAYOUTS)
    parser.add_argument("--loader", required=True)
    parser.add_argument("--slot-a", required=True)
    parser.add_argument("--slot-b")
    parser.add_argument("--trial-b", action="store_true")
    parser.add_argument("--slot-a-version", type=int, default=1)
    parser.add_argument("--slot-b-version", type=int, default=2)
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    if not all(
        0 <= version <= 0xFFFFFFFF for version in (args.slot_a_version, args.slot_b_version)
    ):
        parser.error("slot version must be an unsigned 32-bit integer")
    image = build_image(
        args.platform,
        args.loader,
        args.slot_a,
        args.slot_b,
        args.trial_b,
        args.slot_a_version,
        args.slot_b_version,
    )
    output = pathlib.Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(image)
    print(f"Wrote {args.platform} boot image: {output} ({len(image)} B)")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as error:
        raise SystemExit(f"[stm32_boot_image] ERROR: {error}") from error
