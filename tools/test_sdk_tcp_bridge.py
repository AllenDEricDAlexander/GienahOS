#!/usr/bin/env python3
"""Compile the production raw lwIP adapter against a small host callback harness."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def run_bridge_harness() -> None:
    bridge = (ROOT / "boards/esp8266-onboard-wifi/csrc/sdk_bridge.c").read_text()
    start = bridge.index("#define MAX_SOCKETS", bridge.index("5. Bounded raw lwIP TCP multiplexer"))
    end = bridge.rfind(
        "/* ============================================================================",
        start,
        bridge.index("6. Flash,", start),
    )
    assert end > start
    with tempfile.TemporaryDirectory(prefix="gienah-sdk-tcp-test-") as tmp:
        directory = Path(tmp)
        (directory / "sdk_socket_section.inc").write_text(bridge[start:end])
        exe = directory / "sdk-tcp-test"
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
                str(ROOT / "tools/tests/sdk_tcp_bridge_harness.c"),
                "-o",
                str(exe),
            ],
            check=True,
        )
        subprocess.run([str(exe)], check=True)


class SdkRawTcpBridgeTests(unittest.TestCase):
    def test_callback_ownership_and_backpressure(self) -> None:
        run_bridge_harness()


if __name__ == "__main__":
    unittest.main()
