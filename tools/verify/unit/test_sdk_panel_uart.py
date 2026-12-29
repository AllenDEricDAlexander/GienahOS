#!/usr/bin/env python3
"""Compile and exercise the SDK panel UART adapter against a host FIFO model."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


class SdkPanelUartTests(unittest.TestCase):
    def test_uart_irq_framing_and_backpressure(self) -> None:
        with tempfile.TemporaryDirectory(prefix="gienah-sdk-panel-uart-test-") as tmp:
            directory = Path(tmp)
            # The harness supplies the UART MMIO and platform shim before
            # including the production C file. Keep it independent of a local
            # ESP8266 toolchain or installed Arduino SDK.
            for header in (
                "c_types.h",
                "eagle_soc.h",
                "ets_sys.h",
                "osapi.h",
                "uart_register.h",
                "user_interface.h",
            ):
                (directory / header).touch()
            exe = directory / "sdk-panel-uart-test"
            subprocess.run(
                [
                    os.environ.get("CC", "cc"),
                    "-std=c99",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "-fsanitize=address,undefined",
                    "-g",
                    "-I",
                    str(directory),
                    "-I",
                    str(ROOT / "embedded/boards/esp8266/onboard-wifi/csrc"),
                    str(ROOT / "tools/verify/unit/harnesses/sdk_panel_uart_harness.c"),
                    "-o",
                    str(exe),
                ],
                check=True,
            )
            subprocess.run([str(exe)], check=True)


if __name__ == "__main__":
    unittest.main()
