#!/usr/bin/env python3
"""
Zero-dependency ELF -> ESP8266 Bootable Flash Image (.bin) converter for GienahOS.

Generates:
  1. `<out>` (flashable at 0x00000: ESP8266 0xE9 ROM header + IRAM `.text` + DRAM `.data`)
  2. If `.irom0.text` is non-empty, merges it at offset 0x10000 so a single `0x00000` write flashes all code.
"""

import argparse
import os
import struct
import subprocess
import sys
import tempfile

FLASH_MODE = {"qio": 0, "qout": 1, "dio": 2, "dout": 3}
FLASH_FREQ = {"40m": 0, "26m": 1, "20m": 2, "80m": 15}
FLASH_SIZE = {"512K": 0, "256K": 1, "1M": 2, "2M": 3, "4M": 4, "8M": 8, "16M": 9}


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


def build_rom_image(entry: int, segments, flash_mode: str, flash_freq: str, flash_size: str) -> bytes:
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


def main():
    parser = argparse.ArgumentParser(description="Convert ESP8266 ELF to flashable .bin image")
    parser.add_argument("elf", help="Input Xtensa ESP8266 ELF file")
    parser.add_argument("output", help="Output .bin image file")
    parser.add_argument("--toolchain-bin", default="", help="Directory containing xtensa-lx106-elf-*")
    parser.add_argument("--flash-mode", default="dio", choices=FLASH_MODE.keys())
    parser.add_argument("--flash-freq", default="40m", choices=FLASH_FREQ.keys())
    parser.add_argument("--flash-size", default="4M", choices=FLASH_SIZE.keys())
    args = parser.parse_args()

    readelf = find_tool(args.toolchain_bin, "xtensa-lx106-elf-readelf")
    objdump = find_tool(args.toolchain_bin, "xtensa-lx106-elf-objdump")
    objcopy = find_tool(args.toolchain_bin, "xtensa-lx106-elf-objcopy")

    entry = get_entry_point(readelf, args.elf)
    ram_segments = []
    for sec in (".text", ".data"):
        info = get_section_info(objdump, objcopy, args.elf, sec)
        if info is not None:
            ram_segments.append(info)

    if not ram_segments:
        raise RuntimeError("No loadable RAM segments (.text / .data) found in ELF")

    rom_img = bytearray(
        build_rom_image(entry, ram_segments, args.flash_mode, args.flash_freq, args.flash_size)
    )

    irom = get_section_info(objdump, objcopy, args.elf, ".irom0.text")
    if irom is not None:
        _, irom_data = irom
        if len(rom_img) > 0x10000:
            raise RuntimeError(f"Boot ROM image ({len(rom_img)} B) overlaps 0x10000 IROM offset")
        rom_img.extend(b"\xFF" * (0x10000 - len(rom_img)))
        rom_img.extend(irom_data)

    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "wb") as f:
        f.write(rom_img)

    seg_summary = ", ".join(f"0x{addr:08X} ({len(data)} B)" for addr, data in ram_segments)
    print(f"[esp8266_elf2bin] Entry: 0x{entry:08X} | Segments: {seg_summary}")
    if irom is not None:
        print(f"[esp8266_elf2bin] IROM : 0x{irom[0]:08X} ({len(irom[1])} B @ flash 0x10000)")
    print(f"[esp8266_elf2bin] Wrote {len(rom_img)} bytes -> {args.output}")


if __name__ == "__main__":
    main()
