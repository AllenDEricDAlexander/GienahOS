#!/usr/bin/env python3
"""Cargo runner for directly linked physical STM32 applications only."""

import os
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.build.firmware_profile import STM32, STM32_PACKAGES
from tools.image.stm32_boot_image import LAYOUTS, read_elf_image


def direct_chip(elf: Path) -> str:
    for board, package in STM32_PACKAGES.items():
        if elf.name == package:
            platform = STM32[board]
            layout = LAYOUTS[platform]
            # Neither the LM3S ELF nor a slot application starts at 0x08000000.
            data = read_elf_image(elf, layout["base"], layout["size"], layout["ram_end"])
            if struct.unpack_from("<I", data)[0] == layout["ram_end"]:
                return platform.upper()
    raise ValueError("Unknown STM32 application or initial stack pointer")


if __name__ == "__main__":
    try:
        chip = direct_chip(Path(sys.argv[1]))
    except (ValueError, OSError, IndexError) as exc:
        sys.exit(f"{exc}\nUse make qemu for simulation or hardware/factory.bin for a loader build.")
    try:
        os.execvp("probe-rs", ["probe-rs", "run", "--chip", chip, *sys.argv[1:]])
    except FileNotFoundError:
        sys.exit(
            "Install probe-rs for cargo run, or program hardware/factory.bin with your programmer."
        )
