"""Unit tests for CV1812H C906L BLCP_2ND ELF64 extraction and fip.bin staging/packaging."""

from __future__ import annotations

import hashlib
import json
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.flash import pack_cv1812h_fip
from tools.image.cv1812h_rtos_image import (
    BLCP_2ND_DEFAULT_BASE,
    BLCP_2ND_MAX_BYTES,
    EM_RISCV,
    ET_EXEC,
    PT_LOAD,
    QEMU_VIRT_BASE,
    extract_blcp_2nd_binary,
    fip_metadata,
)

PT_GNU_STACK = 0x6474_E551
PT_RISCV_ATTRIBUTES = 0x7000_0003


def make_elf64(
    segments: list[tuple[int, int, int, int, bytes, int]],
    *,
    ident: bytes = b"\x7fELF\x02\x01\x01" + b"\x00" * 9,
    e_type: int = ET_EXEC,
    e_machine: int = EM_RISCV,
    e_entry: int = BLCP_2ND_DEFAULT_BASE,
    e_phentsize: int = 56,
) -> bytes:
    """Assemble a synthetic little-endian ELF64 image from (type, flags, vaddr, paddr, data, memsz)."""
    phnum = len(segments)
    phoff = 64
    cursor = phoff + e_phentsize * phnum
    phdrs = bytearray()
    payloads = bytearray()
    for p_type, p_flags, p_vaddr, p_paddr, data, p_memsz in segments:
        p_filesz = len(data)
        p_offset = cursor if p_filesz > 0 else 0
        if e_phentsize == 56:
            phdrs.extend(
                struct.pack(
                    "<IIQQQQQQ",
                    p_type,
                    p_flags,
                    p_offset,
                    p_vaddr,
                    p_paddr,
                    p_filesz,
                    p_memsz,
                    8,
                )
            )
        else:
            phdrs.extend(b"\x00" * e_phentsize)
        payloads.extend(data)
        cursor += p_filesz

    header = struct.pack(
        "<16sHHIQQQIHHHHHH",
        ident,
        e_type,
        e_machine,
        1,
        e_entry,
        phoff,
        0,
        0x0005,
        64,
        e_phentsize,
        phnum,
        0,
        0,
        0,
    )
    return header + bytes(phdrs) + bytes(payloads)


class Cv1812hRtosImageTests(unittest.TestCase):
    def test_valid_rv64_elf64_segments_gaps_and_trailing_nobits_bss(self):
        base = BLCP_2ND_DEFAULT_BASE
        text = b"\x13\x05\x00\x00" * 16  # 64 B @ +0x00
        rodata = b"CV1812H-C906L-AMP\x00\x00\x00\x00\x00\x00\x00"  # 24 B @ +0x48 (8 B gap)
        data = struct.pack("<QQ", 0x1122334455667788, 0x99AABBCCDDEEFF00)  # 16 B @ +0x80 (32 B gap)
        attr_blob = b"A\x15\x00\x00\x00riscv\x00\x01\x0b\x00\x00\x00\x05rv64i2p1\x00"

        elf_bytes = make_elf64(
            [
                # Deliberately out-of-order PT_LOADs + non-PT_LOAD headers to verify sorting & filtering
                (PT_GNU_STACK, 6, 0, 0, b"", 0),
                (PT_LOAD, 4, base + 0x48, base + 0x48, rodata, len(rodata)),
                (PT_LOAD, 5, base, base, text, len(text)),
                # .data followed by merged .bss (filesz=16, memsz=16 + 4096)
                (PT_LOAD, 6, base + 0x80, base + 0x80, data, len(data) + 4096),
                # Additional standalone NOBITS .bss segment (filesz=0, memsz=2048)
                (PT_LOAD, 6, base + 0x1100, base + 0x1100, b"", 2048),
                (PT_RISCV_ATTRIBUTES, 4, 0, 0, attr_blob, len(attr_blob)),
            ],
            e_entry=base,
        )

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            elf_path = root / "firmware.elf"
            elf_path.write_bytes(elf_bytes)

            image = extract_blcp_2nd_binary(elf_path)
            expected = text + (b"\x00" * 8) + rodata + (b"\x00" * 32) + data
            self.assertEqual(len(image), 0x80 + len(data))
            self.assertEqual(image, expected)

            meta = fip_metadata(image)
            self.assertEqual(
                meta,
                {
                    "chip": "CV1812H-C906L",
                    "blcp_2nd_runaddr": "0x8fe00000",
                    "blcp_2nd_bytes": len(expected),
                    "blcp_2nd_sha256": hashlib.sha256(expected).hexdigest(),
                    "fiptool_args": [
                        "--BLCP_2ND_RUNADDR=0x000000008fe00000",
                        "--BLCP_2ND=cvirtos.bin",
                    ],
                },
            )

            # Also verify CLI entrypoint & QEMU_VIRT_BASE support
            qemu_elf = root / "qemu.elf"
            qemu_elf.write_bytes(
                make_elf64(
                    [(PT_LOAD, 5, QEMU_VIRT_BASE, QEMU_VIRT_BASE, text, len(text))],
                    e_entry=QEMU_VIRT_BASE,
                )
            )
            self.assertEqual(extract_blcp_2nd_binary(qemu_elf, QEMU_VIRT_BASE), text)

            cli_out = root / "cvirtos.bin"
            cli_meta = root / "meta.json"
            subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "tools/image/cv1812h_rtos_image.py"),
                    str(elf_path),
                    str(cli_out),
                    "--json-meta",
                    str(cli_meta),
                ],
                check=True,
            )
            self.assertEqual(cli_out.read_bytes(), expected)
            self.assertEqual(json.loads(cli_meta.read_text(encoding="utf-8")), meta)

    def test_rejects_elf32_wrong_machine_and_truncated_files(self):
        base = BLCP_2ND_DEFAULT_BASE
        seg = [(PT_LOAD, 5, base, base, b"\x13\x00\x00\x00" * 4, 16)]

        bad_cases = [
            ("truncated_header", b"\x7fELF\x02\x01" + b"\x00" * 20),
            ("elf32_class", make_elf64(seg, ident=b"\x7fELF\x01\x01\x01" + b"\x00" * 9)),
            ("big_endian", make_elf64(seg, ident=b"\x7fELF\x02\x02\x01" + b"\x00" * 9)),
            ("et_dyn", make_elf64(seg, e_type=3)),
            ("em_x86_64", make_elf64(seg, e_machine=62)),
            ("em_arm", make_elf64(seg, e_machine=40)),
            ("bad_phentsize", make_elf64(seg, e_phentsize=32)),
            ("no_phdrs", make_elf64([])),
        ]
        valid = make_elf64(seg)
        bad_cases.append(("truncated_phdr_table", valid[:80]))
        bad_cases.append(("truncated_segment_data", valid[:-4]))

        with tempfile.TemporaryDirectory() as tmp:
            elf_path = Path(tmp) / "bad.elf"
            for label, payload in bad_cases:
                with self.subTest(case=label):
                    elf_path.write_bytes(payload)
                    with self.assertRaises(ValueError):
                        extract_blcp_2nd_binary(elf_path)

    def test_rejects_entry_mismatch_and_empty_output(self):
        base = BLCP_2ND_DEFAULT_BASE
        code = b"\x13\x00\x00\x00" * 4
        with tempfile.TemporaryDirectory() as tmp:
            elf_path = Path(tmp) / "entry.elf"
            for wrong_entry in (base + 4, base - 4, QEMU_VIRT_BASE, 0):
                elf_path.write_bytes(
                    make_elf64([(PT_LOAD, 5, base, base, code, len(code))], e_entry=wrong_entry)
                )
                with self.subTest(entry=hex(wrong_entry)), self.assertRaisesRegex(
                    ValueError, "entry point"
                ):
                    extract_blcp_2nd_binary(elf_path)

            # Empty PT_LOAD only -> rejected
            elf_path.write_bytes(make_elf64([(PT_LOAD, 5, base, base, b"", 0)]))
            with self.assertRaisesRegex(ValueError, "No non-empty PT_LOAD"):
                extract_blcp_2nd_binary(elf_path)

            # NOBITS-only PT_LOAD (0 initialized bytes) -> rejected
            elf_path.write_bytes(make_elf64([(PT_LOAD, 6, base, base, b"", 256)]))
            with self.assertRaisesRegex(ValueError, "Empty BLCP_2ND"):
                extract_blcp_2nd_binary(elf_path)

    def test_rejects_out_of_window_pt_load_and_bss_overflow(self):
        base = BLCP_2ND_DEFAULT_BASE
        limit = BLCP_2ND_MAX_BYTES
        code = b"\x13\x00\x00\x00" * 4

        with tempfile.TemporaryDirectory() as tmp:
            elf_path = Path(tmp) / "window.elf"

            # Exactly filling the 2 MiB DDR window (code + .bss == 2 MiB) is valid
            elf_path.write_bytes(
                make_elf64(
                    [
                        (PT_LOAD, 5, base, base, code, len(code)),
                        (PT_LOAD, 6, base + 0x100, base + 0x100, b"", limit - 0x100),
                    ]
                )
            )
            self.assertEqual(extract_blcp_2nd_binary(elf_path), code)

            # Overflowing 2 MiB by 1 byte in .bss MUST fail even though filesz is tiny
            for label, segments in (
                (
                    "below_base",
                    [
                        (PT_LOAD, 4, base - 0x1000, base - 0x1000, code, len(code)),
                        (PT_LOAD, 5, base, base, code, len(code)),
                    ],
                ),
                (
                    "at_window_end",
                    [
                        (PT_LOAD, 5, base, base, code, len(code)),
                        (PT_LOAD, 6, base + limit, base + limit, code, len(code)),
                    ],
                ),
                (
                    "bss_overflow_by_1",
                    [
                        (PT_LOAD, 5, base, base, code, len(code)),
                        (PT_LOAD, 6, base + 0x100, base + 0x100, b"\xaa" * 16, limit - 0x100 + 1),
                    ],
                ),
                (
                    "memsz_less_than_filesz",
                    [(PT_LOAD, 5, base, base, code, len(code) - 1)],
                ),
            ):
                with self.subTest(case=label):
                    elf_path.write_bytes(make_elf64(segments))
                    with self.assertRaises(ValueError):
                        extract_blcp_2nd_binary(elf_path)

    def test_rejects_overlapping_pt_load_segments(self):
        base = BLCP_2ND_DEFAULT_BASE
        code = b"\x13\x00\x00\x00" * 8  # 32 B
        with tempfile.TemporaryDirectory() as tmp:
            elf_path = Path(tmp) / "overlap.elf"
            # Direct file-backed overlap
            elf_path.write_bytes(
                make_elf64(
                    [
                        (PT_LOAD, 5, base, base, code, 32),
                        (PT_LOAD, 4, base + 31, base + 31, code, 32),
                    ]
                )
            )
            with self.assertRaisesRegex(ValueError, "Overlapping"):
                extract_blcp_2nd_binary(elf_path)

            # Overlap between first segment's NOBITS tail (memsz=128) and next segment at +64
            elf_path.write_bytes(
                make_elf64(
                    [
                        (PT_LOAD, 6, base, base, code, 128),
                        (PT_LOAD, 4, base + 64, base + 64, code, 32),
                    ]
                )
            )
            with self.assertRaisesRegex(ValueError, "Overlapping"):
                extract_blcp_2nd_binary(elf_path)

    def test_pack_cv1812h_fip_stage_dir_and_mock_fiptool(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cvirtos = root / "cvirtos.bin"
            payload = b"GIENAH-CV1812H-C906L-PAYLOAD" * 16
            cvirtos.write_bytes(payload)

            # Mode B: --stage-dir without modifying any host SDK files
            stage_dir = root / "staged"
            proc = subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "tools/flash/pack_cv1812h_fip.py"),
                    "--cvirtos",
                    str(cvirtos),
                    "--stage-dir",
                    str(stage_dir),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertEqual((stage_dir / "cvirtos.bin").read_bytes(), payload)
            staged_meta = json.loads((stage_dir / "fip-metadata.json").read_text(encoding="utf-8"))
            self.assertEqual(staged_meta, fip_metadata(payload))
            instructions = (stage_dir / "DEPLOY_HUASHAN_PI.txt").read_text(encoding="utf-8")
            self.assertIn("fiptool.py genfip", instructions)
            self.assertIn("--BLCP_2ND_RUNADDR=0x000000008fe00000", instructions)
            self.assertIn("fatload mmc 0:1 0x8fe00000 cvirtos.bin", instructions)
            self.assertIn("fiptool.py genfip", proc.stdout)

            # Mode A: invoke mock Sophgo fiptool.py
            base_fip = root / "orig_fip.bin"
            base_bytes = b"SOPHGO-BASE-FIP-HEADER"
            base_fip.write_bytes(base_bytes)
            out_fip = root / "out" / "fip.bin"
            argv_log = root / "fiptool_argv.json"
            mock_fiptool = root / "mock_fiptool.py"
            mock_fiptool.write_text(
                "import json, pathlib, sys\n"
                f"pathlib.Path({str(argv_log)!r}).write_text(json.dumps(sys.argv[1:]))\n"
                "assert sys.argv[1] == 'genfip'\n"
                "out = pathlib.Path(sys.argv[2])\n"
                "opts = dict(arg.split('=', 1) for arg in sys.argv[3:])\n"
                "old_bytes = pathlib.Path(opts['--OLD_FIP']).read_bytes()\n"
                "rtos_bytes = pathlib.Path(opts['--BLCP_2ND']).read_bytes()\n"
                "out.write_bytes(old_bytes + b'|' + opts['--BLCP_2ND_RUNADDR'].encode() + b'|' + rtos_bytes)\n",
                encoding="utf-8",
            )

            subprocess.run(
                [
                    sys.executable,
                    str(ROOT / "tools/flash/pack_cv1812h_fip.py"),
                    "--cvirtos",
                    str(cvirtos),
                    "--fiptool",
                    str(mock_fiptool),
                    "--base-fip",
                    str(base_fip),
                    "--out",
                    str(out_fip),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertEqual(base_fip.read_bytes(), base_bytes)
            self.assertEqual(
                out_fip.read_bytes(),
                base_bytes + b"|0x000000008fe00000|" + payload,
            )
            recorded_argv = json.loads(argv_log.read_text(encoding="utf-8"))
            self.assertEqual(recorded_argv[0], "genfip")
            self.assertIn(f"--OLD_FIP={base_fip.resolve()}", recorded_argv)
            self.assertIn("--BLCP_2ND_RUNADDR=0x000000008fe00000", recorded_argv)
            self.assertIn(f"--BLCP_2ND={cvirtos.resolve()}", recorded_argv)

            # Reject in-place overwrite of --base-fip
            with self.assertRaisesRegex(ValueError, "overwrite"):
                pack_cv1812h_fip.pack_fip(cvirtos, mock_fiptool, base_fip, base_fip)

            # Reject > 2 MiB cvirtos.bin before invoking fiptool.py
            oversized = root / "oversized.bin"
            oversized.write_bytes(b"\x00" * (BLCP_2ND_MAX_BYTES + 1))
            with self.assertRaisesRegex(ValueError, "exceeds 2 MiB"):
                pack_cv1812h_fip.pack_fip(oversized, mock_fiptool, base_fip, root / "never.bin")
            self.assertFalse((root / "never.bin").exists())

            # Reject partial Mode A flags or missing mode selection
            with self.assertRaises(ValueError):
                pack_cv1812h_fip.main(["--cvirtos", str(cvirtos)])
            with self.assertRaises(ValueError):
                pack_cv1812h_fip.main(["--cvirtos", str(cvirtos), "--fiptool", str(mock_fiptool)])


if __name__ == "__main__":
    unittest.main()
