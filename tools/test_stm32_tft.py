"""Run the production banner compositor on the host without an ARM target."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class TftTests(unittest.TestCase):
    def test_banner(self):
        with tempfile.TemporaryDirectory(prefix="gienah-tft-") as directory:
            exe = Path(directory) / "banner"
            subprocess.run(
                [
                    os.environ.get("RUSTC", "rustc"),
                    "--edition=2021",
                    "--test",
                    "-C",
                    "opt-level=1",
                    "-C",
                    "overflow-checks=yes",
                    "tools/tests/stm32_tft.rs",
                    "-o",
                    str(exe),
                ],
                cwd=ROOT,
                check=True,
            )
            subprocess.run([str(exe)], check=True)


if __name__ == "__main__":
    unittest.main()
