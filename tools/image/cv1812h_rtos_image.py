#!/usr/bin/env python3
"""Package a RISC-V 64-bit GienahOS ELF64 into a Sophgo CV1812H BLCP_2ND binary (cvirtos.bin).

Sophgo FSBL loads `BLCP_2ND` (`cvirtos.bin`) from `fip.bin` into DDR3L at
`BLCP_2ND_RUNADDR` (default `0x8FE0_0000`, the top 2 MiB of Huashan Pi's 256 MiB
DDR3L `0x8000_0000..0x9000_0000`) and releases C906L reset directly at offset 0.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

EM_RISCV = 243
ET_EXEC = 2
PT_LOAD = 1
ELF64_HEADER_BYTES = 64
ELF64_PHENT_BYTES = 56
ELF64_SHENT_BYTES = 64

BLCP_2ND_DEFAULT_BASE = 0x8FE0_0000
BLCP_2ND_MAX_BYTES = 2 * 1024 * 1024
QEMU_VIRT_BASE = 0x8000_0000


def extract_blcp_2nd_binary(
    elf_path: Path,
    base_addr: int = BLCP_2ND_DEFAULT_BASE,
    max_bytes: int = BLCP_2ND_MAX_BYTES,
) -> bytes:
    """Extract a flat BLCP_2ND binary from a little-endian RISC-V ELF64 executable."""
    path = Path(elf_path)
    if base_addr < 0 or max_bytes <= 0:
        raise ValueError(f"Invalid BLCP_2ND window base=0x{base_addr:x} max_bytes={max_bytes}")
    raw = path.read_bytes()
    if len(raw) < ELF64_HEADER_BYTES:
        raise ValueError(f"Truncated ELF64 header ({len(raw)} bytes): {path}")

    (
        ident,
        e_type,
        e_machine,
        _e_version,
        e_entry,
        e_phoff,
        e_shoff,
        _e_flags,
        _e_ehsize,
        e_phentsize,
        e_phnum,
        e_shentsize,
        e_shnum,
        _e_shstrndx,
    ) = struct.unpack_from("<16sHHIQQQIHHHHHH", raw, 0)

    if ident[:6] != b"\x7fELF\x02\x01":
        raise ValueError(f"Expected little-endian ELF64 image: {path}")
    if e_type != ET_EXEC:
        raise ValueError(f"Expected static executable ELF64 (ET_EXEC={ET_EXEC}), got {e_type}: {path}")
    if e_machine != EM_RISCV:
        raise ValueError(
            f"Expected RISC-V ELF64 (e_machine={EM_RISCV}), got e_machine={e_machine}: {path}"
        )
    if e_phentsize != ELF64_PHENT_BYTES:
        raise ValueError(
            f"Expected ELF64 e_phentsize={ELF64_PHENT_BYTES}, got {e_phentsize}: {path}"
        )
    if e_phnum == 0 or e_phoff + e_phentsize * e_phnum > len(raw):
        raise ValueError(f"Invalid or truncated ELF64 program header table: {path}")
    if e_shnum and (e_shentsize != ELF64_SHENT_BYTES or e_shoff + e_shentsize * e_shnum > len(raw)):
        raise ValueError(f"Invalid or truncated ELF64 section header table: {path}")
    if e_entry != base_addr:
        raise ValueError(
            f"ELF64 entry point 0x{e_entry:x} must match BLCP_2ND base 0x{base_addr:x}: {path}"
        )

    window_end = base_addr + max_bytes
    segments: list[tuple[int, int, int, int, int]] = []
    for index in range(e_phnum):
        (
            p_type,
            _p_flags,
            p_offset,
            _p_vaddr,
            p_paddr,
            p_filesz,
            p_memsz,
            _p_align,
        ) = struct.unpack_from("<IIQQQQQQ", raw, e_phoff + index * e_phentsize)
        if p_type != PT_LOAD:
            continue
        if p_filesz == 0 and p_memsz == 0:
            continue
        if p_memsz < p_filesz:
            raise ValueError(
                f"ELF64 PT_LOAD[{index}] p_memsz (0x{p_memsz:x}) < p_filesz (0x{p_filesz:x}): {path}"
            )
        if p_filesz > 0 and p_offset + p_filesz > len(raw):
            raise ValueError(
                f"Truncated ELF64 PT_LOAD[{index}] data at offset 0x{p_offset:x}+0x{p_filesz:x}: {path}"
            )
        mem_end = p_paddr + p_memsz
        if p_paddr < base_addr or p_paddr >= window_end or mem_end > window_end:
            raise ValueError(
                f"ELF64 PT_LOAD[{index}] 0x{p_paddr:x}..0x{mem_end:x} outside BLCP_2ND window "
                f"0x{base_addr:x}..0x{window_end:x}: {path}"
            )
        segments.append((p_paddr, mem_end, p_paddr + p_filesz, p_offset, p_filesz))

    if not segments:
        raise ValueError(f"No non-empty PT_LOAD segments in ELF64: {path}")

    segments.sort(key=lambda seg: (seg[0], seg[1]))
    prev_mem_end = base_addr
    max_file_end = base_addr
    for paddr, mem_end, file_end, _offset, filesz in segments:
        if paddr < prev_mem_end:
            raise ValueError(
                f"Overlapping ELF64 PT_LOAD segments at 0x{paddr:x} < 0x{prev_mem_end:x}: {path}"
            )
        prev_mem_end = mem_end
        if filesz > 0 and file_end > max_file_end:
            max_file_end = file_end

    out_len = max_file_end - base_addr
    if out_len <= 0:
        raise ValueError(f"Empty BLCP_2ND load payload (0 initialized bytes): {path}")

    image = bytearray(out_len)
    for paddr, _mem_end, _file_end, offset, filesz in segments:
        if filesz > 0:
            dst = paddr - base_addr
            image[dst : dst + filesz] = raw[offset : offset + filesz]

    return bytes(image)


def fip_metadata(binary: bytes, base_addr: int = BLCP_2ND_DEFAULT_BASE) -> dict:
    """Build deterministic manifest metadata and Sophgo fiptool arguments for cvirtos.bin."""
    return {
        "chip": "CV1812H-C906L",
        "blcp_2nd_runaddr": f"0x{base_addr:08x}",
        "blcp_2nd_bytes": len(binary),
        "blcp_2nd_sha256": hashlib.sha256(binary).hexdigest(),
        "fiptool_args": [
            f"--BLCP_2ND_RUNADDR=0x{base_addr:016x}",
            "--BLCP_2ND=cvirtos.bin",
        ],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf", type=Path, help="Input RISC-V 64-bit firmware.elf")
    parser.add_argument("output", type=Path, help="Output cvirtos.bin path")
    parser.add_argument(
        "--base-addr",
        type=lambda s: int(s, 0),
        default=BLCP_2ND_DEFAULT_BASE,
        help=f"Expected BLCP_2ND_RUNADDR (default: 0x{BLCP_2ND_DEFAULT_BASE:08x})",
    )
    parser.add_argument(
        "--max-bytes",
        type=lambda s: int(s, 0),
        default=BLCP_2ND_MAX_BYTES,
        help=f"Maximum BLCP_2ND memory footprint in bytes (default: {BLCP_2ND_MAX_BYTES})",
    )
    parser.add_argument("--json-meta", type=Path, help="Optional JSON metadata output path")
    args = parser.parse_args()

    payload = extract_blcp_2nd_binary(args.elf, args.base_addr, args.max_bytes)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(payload)
    meta = fip_metadata(payload, args.base_addr)
    if args.json_meta:
        args.json_meta.parent.mkdir(parents=True, exist_ok=True)
        args.json_meta.write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
    print(
        f"[cv1812h_rtos_image] Wrote {args.output} ({len(payload)} B @ 0x{args.base_addr:08x}, "
        f"sha256={meta['blcp_2nd_sha256'][:16]}...)"
    )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError) as error:
        raise SystemExit(f"[cv1812h_rtos_image] ERROR: {error}") from error
