#!/usr/bin/env python3
"""Package a GienahOS bare-metal ESP8266 ELF as an eboot or direct ROM image.

The bare-metal linker uses IROM at 0x40210000 (physical flash offset 0x10000).
The Arduino eboot loader expects an application header at 0x1000. Both addresses
are preserved by placing the application RAM segments first, followed by a
skipped IROM segment containing any necessary flash alignment padding.
"""

import argparse
import glob
import os
import struct
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

FLASH_MODE = {"qio": 0, "qout": 1, "dio": 2, "dout": 3}
FLASH_FREQ = {"40m": 0, "26m": 1, "20m": 2, "80m": 15}
FLASH_SIZE = {"512K": 0, "256K": 1, "1M": 2, "2M": 3, "4M": 4, "8M": 8, "16M": 9}
APP_OFFSET = 0x1000
ACTIVE_CAPACITY = 1024 * 1024
OTA_CAPACITY = 960 * 1024
IROM_BASE = 0x40200000
IROM_LINK_ADDRESS = 0x40210000
CONTAINER_MAGIC = b"GNBE"
SDK_CONTAINER_MAGIC = b"GNSE"
CONTAINER_VERSION = 1
CONTAINER_FOOTER_SIZE = 16


def find_tool(tool_dir: str, name: str) -> str:
    if tool_dir:
        candidate = os.path.join(tool_dir, name)
        if os.path.isfile(candidate):
            return candidate
    return name


def get_entry_point(readelf: str, elf_path: str) -> int:
    out = subprocess.check_output([readelf, "-h", elf_path], text=True)
    for line in out.splitlines():
        if "Entry point address:" in line:
            return int(line.strip().split()[-1], 16)
    raise RuntimeError(f"Failed to parse entry point from {elf_path}")


def get_section_info(objdump: str, objcopy: str, elf_path: str, section: str):
    proc = subprocess.run(
        [objdump, "-h", "-j", section, elf_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if proc.returncode != 0:
        return None
    for line in proc.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 5 and parts[1] == section:
            size = int(parts[2], 16)
            vma = int(parts[3], 16)
            if size == 0:
                return None
            fd, tmp = tempfile.mkstemp(suffix=".bin")
            os.close(fd)
            try:
                subprocess.check_call(
                    [objcopy, "-O", "binary", f"--only-section={section}", elf_path, tmp]
                )
                with open(tmp, "rb") as f:
                    data = f.read()
            finally:
                if os.path.exists(tmp):
                    os.remove(tmp)
            # Pad segment to 4-byte boundary as required by ESP8266 ROM loader
            if len(data) % 4 != 0:
                data += b"\x00" * (4 - (len(data) % 4))
            return (vma, data)
    return None


def build_rom_image(
    entry: int, segments, flash_mode: str, flash_freq: str, flash_size: str
) -> bytes:
    size_freq = (FLASH_SIZE[flash_size] << 4) | FLASH_FREQ[flash_freq]
    buf = bytearray(
        struct.pack("<BBBBI", 0xE9, len(segments), FLASH_MODE[flash_mode], size_freq, entry)
    )
    checksum = 0xEF
    for addr, data in segments:
        buf.extend(struct.pack("<II", addr, len(data)))
        buf.extend(data)
        for b in data:
            checksum ^= b
    # ESP8266 ROM image pads to (16n - 1) bytes, then appends 1-byte XOR checksum -> 16n bytes
    while (len(buf) + 1) % 16 != 0:
        buf.append(0x00)
    buf.append(checksum)
    return bytes(buf)


def validate_segments(entry: int, segments):
    if not segments or len(segments) > 16:
        raise RuntimeError("Invalid ESP8266 segment count")
    if not any(addr <= entry < addr + len(data) for addr, data in segments):
        raise RuntimeError("ELF entry point is outside its loaded RAM segments")
    for addr, data in segments:
        if addr & 3 or not data or len(data) & 3:
            raise RuntimeError("Unaligned or empty ESP8266 RAM segment")


def build_direct_image(entry, ram_segments, irom, flash_mode, flash_freq, flash_size):
    validate_segments(entry, ram_segments)
    image = bytearray(build_rom_image(entry, ram_segments, flash_mode, flash_freq, flash_size))
    if irom is not None:
        addr, data = irom
        if addr != IROM_LINK_ADDRESS:
            raise RuntimeError(f"Unexpected IROM address 0x{addr:X}")
        irom_offset = addr - IROM_BASE
        if len(image) > irom_offset:
            raise RuntimeError(f"RAM image ({len(image)} B) overlaps IROM at 0x{irom_offset:X}")
        image.extend(b"\xff" * (irom_offset - len(image)))
        image.extend(data)
    return bytes(image)


def build_eboot_image(
    eboot_entry,
    eboot_segments,
    app_entry,
    app_ram_segments,
    irom,
    flash_mode,
    flash_freq,
    flash_size,
):
    validate_segments(eboot_entry, eboot_segments)
    validate_segments(app_entry, app_ram_segments)
    if not 0x4010F000 <= eboot_entry < 0x40110000:
        raise RuntimeError(f"Unsupported Arduino eboot entry point 0x{eboot_entry:X}")
    if (
        not 1 <= len(app_ram_segments) <= 2
        or app_ram_segments[0][0] != 0x40100000
        or len(app_ram_segments[0][1]) > 0x8000
        or not 0x40100000 <= app_entry < 0x40100000 + len(app_ram_segments[0][1])
    ):
        raise RuntimeError("Unsupported GienahOS bare-metal IRAM layout")
    if len(app_ram_segments) == 2:
        address, data = app_ram_segments[1]
        if address != 0x3FFE8000 or address + len(data) > 0x3FFFC000:
            raise RuntimeError("Unsupported GienahOS bare-metal DRAM layout")
    if irom is None:
        raise RuntimeError("GienahOS eboot image requires its linked Flash XIP segment")

    boot = build_rom_image(
        eboot_entry,
        eboot_segments,
        flash_mode,
        flash_freq,
        flash_size,
    )
    if len(boot) > APP_OFFSET:
        raise RuntimeError("eboot image exceeds its 4 KiB bootloader sector")

    app_segments = list(app_ram_segments)
    if irom is not None:
        addr, data = irom
        if addr != IROM_LINK_ADDRESS:
            raise RuntimeError(f"Unexpected bare-metal IROM address 0x{addr:X}")
        # eboot skips mapped IROM records when copying the RAM segments. The
        # IROM payload still needs to begin at its exact flash-mapped address.
        ram_end = APP_OFFSET + 8 + sum(8 + len(raw) for _, raw in app_ram_segments)
        segment_data_offset = ram_end + 8
        padding = addr - IROM_BASE - segment_data_offset
        if padding < 0 or padding & 3:
            raise RuntimeError("Application RAM segments overlap aligned Flash XIP payload")
        app_segments.append((IROM_BASE + segment_data_offset, b"\xff" * padding + data))

    app = build_rom_image(app_entry, app_segments, flash_mode, flash_freq, flash_size)
    return boot + b"\xff" * (APP_OFFSET - len(boot)) + app


def parse_rom_image(image: bytes, image_offset: int):
    """Validate an E9 image and return its entry, segment offsets and end."""
    if image_offset + 8 > len(image):
        raise RuntimeError("Truncated ESP8266 image header")
    magic, count, _, _, entry = struct.unpack_from("<BBBBI", image, image_offset)
    if magic != 0xE9 or not 1 <= count <= 16:
        raise RuntimeError(f"Invalid ESP8266 E9 image at flash offset 0x{image_offset:X}")

    position = image_offset + 8
    checksum = 0xEF
    segments = []
    for _ in range(count):
        if position + 8 > len(image):
            raise RuntimeError("Truncated ESP8266 segment header")
        address, size = struct.unpack_from("<II", image, position)
        position += 8
        if not size or size & 3 or address & 3 or position + size > len(image):
            raise RuntimeError("Invalid ESP8266 segment size or address")
        segments.append((address, position, size))
        for byte in image[position : position + size]:
            checksum ^= byte
        position += size

    image_end = image_offset + ((position - image_offset + 16) & ~15)
    if image_end > len(image) or image[image_end - 1] != checksum:
        raise RuntimeError("ESP8266 image checksum mismatch")
    return entry, segments, image_end


def verify_eboot_image(image, app_entry, app_ram_segments, irom):
    """Check both headers, loaded segments and the exact IROM bytes in the result."""
    _, _, boot_end = parse_rom_image(image, 0)
    if boot_end > APP_OFFSET:
        raise RuntimeError("eboot overlaps the application header")
    entry, segments, _ = parse_rom_image(image, APP_OFFSET)
    if entry != app_entry:
        raise RuntimeError("Application entry mismatch")
    if len(segments) != len(app_ram_segments) + (irom is not None):
        raise RuntimeError("Application segment count mismatch")
    for (address, offset, size), (expected, raw) in zip(segments, app_ram_segments):
        if address != expected or size != len(raw) or image[offset : offset + size] != raw:
            raise RuntimeError("Application RAM segment mismatch")
    if irom is not None:
        address, offset, size = segments[-1]
        expected, raw = irom
        irom_offset = expected - IROM_BASE
        if address != IROM_BASE + offset or not offset <= irom_offset < offset + size:
            raise RuntimeError("Flash XIP segment is not mapped at its linked address")
        if image[irom_offset : irom_offset + len(raw)] != raw:
            raise RuntimeError("Flash XIP contents do not match linked ELF")


def add_container_footer(image, sdk=False):
    magic = SDK_CONTAINER_MAGIC if sdk else CONTAINER_MAGIC
    return image + struct.pack(
        "<4sIII",
        magic,
        CONTAINER_VERSION,
        len(image),
        zlib.crc32(image),
    )


def verify_container_footer(image, sdk=False):
    if len(image) < APP_OFFSET + 16 + CONTAINER_FOOTER_SIZE or len(image) & 15:
        raise RuntimeError("Truncated GienahOS eboot container")
    body_size = len(image) - CONTAINER_FOOTER_SIZE
    magic, version, recorded_size, checksum = struct.unpack_from("<4sIII", image, body_size)
    expected = SDK_CONTAINER_MAGIC if sdk else CONTAINER_MAGIC
    if (
        magic != expected
        or version != CONTAINER_VERSION
        or recorded_size != body_size
        or checksum != zlib.crc32(image[:body_size])
    ):
        raise RuntimeError("GienahOS eboot container footer/CRC mismatch")


def resolve_eboot_elf(requested):
    if requested:
        if not os.path.isfile(requested):
            raise RuntimeError(f"Arduino eboot.elf does not exist: {requested}")
        return requested
    candidates = []
    for root in ("~/Library/Arduino15", "~/.arduino15"):
        candidates.extend(
            glob.glob(
                os.path.expanduser(
                    root + "/packages/esp8266/hardware/esp8266/*/bootloaders/eboot/eboot.elf"
                )
            )
        )
    if not candidates:
        raise RuntimeError(
            "Arduino eboot.elf not found. Pass --eboot-elf or use explicit --mode direct"
        )
    return sorted(candidates)[-1]


def main():
    parser = argparse.ArgumentParser(description="Convert ESP8266 ELF to flashable .bin image")
    parser.add_argument("elf", help="Input Xtensa ESP8266 ELF file")
    parser.add_argument("output", help="Output .bin image file")
    parser.add_argument(
        "--toolchain-bin", default="", help="Directory containing xtensa-lx106-elf-*"
    )
    parser.add_argument("--flash-mode", default="dio", choices=FLASH_MODE.keys())
    parser.add_argument("--flash-freq", default="40m", choices=FLASH_FREQ.keys())
    parser.add_argument("--flash-size", default="4M", choices=FLASH_SIZE.keys())
    parser.add_argument(
        "--mode",
        default="factory",
        choices=("factory", "ota", "direct"),
        help="factory: eboot + app; ota: same image bounded to staging; direct: ROM-only boot",
    )
    parser.add_argument("--eboot-elf", help="Arduino eboot ELF (auto-discovered if omitted)")
    args = parser.parse_args()

    readelf = find_tool(args.toolchain_bin, "xtensa-lx106-elf-readelf")
    objdump = find_tool(args.toolchain_bin, "xtensa-lx106-elf-objdump")
    objcopy = find_tool(args.toolchain_bin, "xtensa-lx106-elf-objcopy")

    if get_section_info(objdump, objcopy, args.elf, ".ResetVector.text") is not None:
        raise RuntimeError("QEMU-only reset-vector ELF cannot be packaged for physical flash")

    entry = get_entry_point(readelf, args.elf)
    ram_segments = []
    for sec in (".text", ".data"):
        info = get_section_info(objdump, objcopy, args.elf, sec)
        if info is not None:
            ram_segments.append(info)

    irom = get_section_info(objdump, objcopy, args.elf, ".irom0.text")
    if args.mode == "direct":
        rom_img = build_direct_image(
            entry,
            ram_segments,
            irom,
            args.flash_mode,
            args.flash_freq,
            args.flash_size,
        )
        parse_rom_image(rom_img, 0)
    else:
        if args.flash_size != "4M":
            raise RuntimeError("Current eboot/OTA layout requires a 4 MiB flash device")
        eboot = resolve_eboot_elf(args.eboot_elf)
        boot_entry = get_entry_point(readelf, eboot)
        boot_segments = []
        for section in (".text", ".rodata"):
            info = get_section_info(objdump, objcopy, eboot, section)
            if info is not None:
                boot_segments.append(info)
        rom_img = build_eboot_image(
            boot_entry,
            boot_segments,
            entry,
            ram_segments,
            irom,
            args.flash_mode,
            args.flash_freq,
            args.flash_size,
        )
        verify_eboot_image(rom_img, entry, ram_segments, irom)
        rom_img = add_container_footer(rom_img)
        verify_container_footer(rom_img)
        print(f"[esp8266_elf2bin] eboot: {eboot}, app header at flash 0x{APP_OFFSET:X}")

    limit = OTA_CAPACITY if args.mode == "ota" else ACTIVE_CAPACITY
    if len(rom_img) > limit:
        raise RuntimeError(f"{args.mode} image too large ({len(rom_img)} B > {limit} B)")

    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "wb") as f:
        f.write(rom_img)

    seg_summary = ", ".join(f"0x{addr:08X} ({len(data)} B)" for addr, data in ram_segments)
    print(f"[esp8266_elf2bin] Entry: 0x{entry:08X} | Segments: {seg_summary}")
    if irom is not None:
        print(f"[esp8266_elf2bin] IROM : 0x{irom[0]:08X} ({len(irom[1])} B @ flash 0x10000)")
    print(f"[esp8266_elf2bin] Wrote {args.mode} image ({len(rom_img)} B) -> {args.output}")


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"[esp8266_elf2bin] ERROR: {error}") from error
