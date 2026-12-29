#!/usr/bin/env python3
"""Test the production ESP8266 Wi-Fi C bridge with the host SDK model."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


def run_bridge_harness() -> None:
    source = (ROOT / "embedded/boards/esp8266/onboard-wifi/csrc/sdk_bridge.c").read_text()
    start = source.index("typedef struct {", source.index("4. Wi-Fi Station, SoftAP"))
    end = source.rfind(
        "/* ============================================================================",
        start,
        source.index("5. Bounded raw lwIP TCP multiplexer", start),
    )
    assert end > start
    with tempfile.TemporaryDirectory(prefix="gienah-sdk-wifi-test-") as tmp:
        directory = Path(tmp)
        (directory / "sdk_wifi_section.inc").write_text(source[start:end])
        exe = directory / "sdk-wifi-test"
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
                str(ROOT / "tools/verify/unit/harnesses/sdk_wifi_bridge_harness.c"),
                "-o",
                str(exe),
            ],
            check=True,
        )
        subprocess.run([str(exe)], check=True)


class SdkWifiBridgeTests(unittest.TestCase):
    def test_credentials_station_portal_and_scan(self) -> None:
        run_bridge_harness()


if __name__ == "__main__":
    unittest.main()
