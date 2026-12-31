#!/usr/bin/env python3
"""Package or stage GienahOS `cvirtos.bin` (`BLCP_2ND`) into Sophgo CV1812H `fip.bin`.

Supports two safe workflows for Huashan Pi (CV1812H, C906B Linux + C906L AMP RTOS):
  - Mode A (`--fiptool`, `--base-fip`, `--out`): validates `cvirtos.bin <= 2 MiB` and
    invokes Sophgo `fiptool.py genfip` atomically to produce a new `fip.bin` without
    mutating `--base-fip`.
  - Mode B (`--print-commands` and/or `--stage-dir`): stages `cvirtos.bin` + metadata
    and emits exact Sophgo SDK `fiptool.py genfip` and U-Boot TF-card deployment steps
    without touching any host SDK files.
"""

from __future__ import annotations

import argparse
import json
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.image.cv1812h_rtos_image import (
    BLCP_2ND_DEFAULT_BASE,
    BLCP_2ND_MAX_BYTES,
    fip_metadata,
)


def validate_cvirtos(cvirtos_path: Path, runaddr: int = BLCP_2ND_DEFAULT_BASE) -> tuple[bytes, dict]:
    path = Path(cvirtos_path)
    if not path.is_file():
        raise ValueError(f"cvirtos.bin not found: {path}")
    if runaddr <= 0 or runaddr % 4 != 0 or runaddr > 0xFFFF_FFFF:
        raise ValueError(f"Invalid BLCP_2ND_RUNADDR 0x{runaddr:x} (must be 4-byte aligned 32-bit physical DDR address)")
    payload = path.read_bytes()
    if len(payload) == 0:
        raise ValueError(f"cvirtos.bin is empty: {path}")
    if len(payload) > BLCP_2ND_MAX_BYTES:
        raise ValueError(
            f"cvirtos.bin ({len(payload)} B) exceeds 2 MiB BLCP_2ND limit ({BLCP_2ND_MAX_BYTES} B): {path}"
        )
    return payload, fip_metadata(payload, runaddr)


def fiptool_command(
    fiptool: Path | str,
    base_fip: Path | str,
    out_fip: Path | str,
    cvirtos: Path | str,
    runaddr: int = BLCP_2ND_DEFAULT_BASE,
    python_exe: str = sys.executable,
) -> list[str]:
    return [
        python_exe,
        str(fiptool),
        "genfip",
        str(out_fip),
        f"--OLD_FIP={base_fip}",
        f"--BLCP_2ND_RUNADDR=0x{runaddr:016x}",
        f"--BLCP_2ND={cvirtos}",
    ]


def render_deployment_instructions(cvirtos_path: Path, meta: dict, runaddr: int) -> str:
    quoted_cvirtos = shlex.quote(str(cvirtos_path))
    cmd_preview = (
        "python3 /path/to/cvi_mmf_sdk/fsbl/plat/cv181x/fiptool.py genfip \\\n"
        "  fip.bin \\\n"
        "  --OLD_FIP=/path/to/orig_fip.bin \\\n"
        f"  --BLCP_2ND_RUNADDR=0x{runaddr:016x} \\\n"
        f"  --BLCP_2ND={quoted_cvirtos}"
    )
    return (
        f"[CV1812H Huashan Pi BLCP_2ND Deployment]\n"
        f"  Chip             : {meta['chip']}\n"
        f"  Image            : {cvirtos_path} ({meta['blcp_2nd_bytes']} B / {BLCP_2ND_MAX_BYTES} B max)\n"
        f"  SHA-256          : {meta['blcp_2nd_sha256']}\n"
        f"  BLCP_2ND_RUNADDR : 0x{runaddr:08x}\n\n"
        f"1. Inject cvirtos.bin into Sophgo fip.bin (Mode A or SDK fiptool.py):\n"
        f"{cmd_preview}\n\n"
        f"2. TF-Card Deployment with One-Step Rollback:\n"
        f"  - Mount the Huashan Pi TF card FAT32 boot partition.\n"
        f"  - Back up existing fip.bin -> fip.bin.bak (restore fip.bin.bak to roll back).\n"
        f"  - Copy the newly generated fip.bin (and optionally cvirtos.bin) to the boot partition, sync, and eject.\n\n"
        f"3. U-Boot TF-Card Verification & Boot Check (115200 8N1):\n"
        f"  - Cold boot with updated fip.bin: FSBL loads BLCP_2ND to 0x{runaddr:08x} and releases C906L reset.\n"
        f"  - Or inspect from U-Boot prompt:\n"
        f"      fatls mmc 0:1\n"
        f"      fatload mmc 0:1 0x{runaddr:08x} cvirtos.bin\n"
        f"      md.l 0x{runaddr:08x} 8\n"
    )


def pack_fip(
    cvirtos_path: Path,
    fiptool_path: Path,
    base_fip_path: Path,
    out_fip_path: Path,
    runaddr: int = BLCP_2ND_DEFAULT_BASE,
) -> dict:
    _payload, meta = validate_cvirtos(cvirtos_path, runaddr)
    fiptool = Path(fiptool_path)
    base_fip = Path(base_fip_path)
    out_fip = Path(out_fip_path)
    if not fiptool.is_file():
        raise ValueError(f"Sophgo fiptool.py not found: {fiptool}")
    if not base_fip.is_file() or base_fip.stat().st_size == 0:
        raise ValueError(f"Base fip.bin not found or empty: {base_fip}")
    if out_fip.resolve() == base_fip.resolve():
        raise ValueError(f"--out ({out_fip}) must not overwrite --base-fip in place")

    out_fip.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out_fip.parent, prefix=".fip-pack-") as temp_dir:
        staged_out = Path(temp_dir) / out_fip.name
        cmd = fiptool_command(
            fiptool=fiptool.resolve(),
            base_fip=base_fip.resolve(),
            out_fip=staged_out,
            cvirtos=Path(cvirtos_path).resolve(),
            runaddr=runaddr,
        )
        subprocess.run(cmd, check=True)
        if not staged_out.is_file() or staged_out.stat().st_size == 0:
            raise RuntimeError(f"fiptool.py succeeded without producing non-empty output: {staged_out}")
        staged_out.replace(out_fip)
    return meta


def stage_bundle(
    cvirtos_path: Path,
    stage_dir: Path | None = None,
    runaddr: int = BLCP_2ND_DEFAULT_BASE,
) -> tuple[dict, str]:
    _payload, meta = validate_cvirtos(cvirtos_path, runaddr)
    target_cvirtos = Path(cvirtos_path)
    if stage_dir is not None:
        dest_dir = Path(stage_dir)
        dest_dir.mkdir(parents=True, exist_ok=True)
        staged_bin = dest_dir / "cvirtos.bin"
        if Path(cvirtos_path).resolve() != staged_bin.resolve():
            shutil.copyfile(cvirtos_path, staged_bin)
        target_cvirtos = staged_bin
        (dest_dir / "fip-metadata.json").write_text(
            json.dumps(meta, indent=2) + "\n", encoding="utf-8"
        )
        instructions = render_deployment_instructions(target_cvirtos, meta, runaddr)
        (dest_dir / "DEPLOY_HUASHAN_PI.txt").write_text(instructions, encoding="utf-8")
        return meta, instructions
    return meta, render_deployment_instructions(target_cvirtos, meta, runaddr)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cvirtos", required=True, type=Path, help="Path to built cvirtos.bin")
    parser.add_argument(
        "--runaddr",
        type=lambda s: int(s, 0),
        default=BLCP_2ND_DEFAULT_BASE,
        help=f"C906L BLCP_2ND_RUNADDR (default: 0x{BLCP_2ND_DEFAULT_BASE:08x})",
    )
    parser.add_argument("--fiptool", type=Path, help="Path to Sophgo fsbl/plat/cv181x/fiptool.py")
    parser.add_argument("--base-fip", type=Path, help="Path to base Sophgo fip.bin")
    parser.add_argument("--out", type=Path, help="Output path for updated fip.bin")
    parser.add_argument(
        "--stage-dir",
        type=Path,
        help="Stage cvirtos.bin, fip-metadata.json and deployment instructions into directory",
    )
    parser.add_argument(
        "--print-commands",
        action="store_true",
        help="Print Sophgo fiptool.py genfip and U-Boot TF-card instructions without modifying files",
    )
    args = parser.parse_args(argv)

    mode_a_flags = (args.fiptool is not None, args.base_fip is not None, args.out is not None)
    if any(mode_a_flags) and not all(mode_a_flags):
        raise ValueError("Mode A requires --fiptool, --base-fip and --out together")
    if not all(mode_a_flags) and not (args.print_commands or args.stage_dir is not None):
        raise ValueError(
            "Specify Mode A (--fiptool, --base-fip, --out) or Mode B (--print-commands / --stage-dir)"
        )

    if args.stage_dir is not None or args.print_commands:
        _meta, instructions = stage_bundle(args.cvirtos, args.stage_dir, args.runaddr)
        print(instructions, end="")

    if all(mode_a_flags):
        meta = pack_fip(args.cvirtos, args.fiptool, args.base_fip, args.out, args.runaddr)
        print(
            f"[pack_cv1812h_fip] Packed {args.out} ({args.out.stat().st_size} B) with "
            f"BLCP_2ND={args.cvirtos} ({meta['blcp_2nd_bytes']} B @ 0x{args.runaddr:08x})"
        )
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"[pack_cv1812h_fip] ERROR: {error}") from error
