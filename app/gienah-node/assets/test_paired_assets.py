"""The paired console is one self-contained, opt-in Flash asset."""

import json
import re
import shutil
import subprocess
import unittest
import zlib

from generate import generate
from test_generate import ASSET_DIR, Page, unpack_generated


def dashboard(features):
    blobs = unpack_generated(generate(ASSET_DIR, features))
    wire = blobs["UI_HEAD_GZ"] + blobs["UI_DASHBOARD_BODY_GZ"]
    packet = zlib.decompressobj(16 + zlib.MAX_WBITS)
    page = packet.decompress(wire)
    if not packet.eof or packet.unused_data:
        raise ValueError("expected a single complete gzip member")
    return page


class PairedConsole(unittest.TestCase):
    def test_standalone_web_does_not_include_gateway_code(self):
        simple = dashboard({"mqtt", "ota"})
        for marker in (
            b"panelConsole",
            b"/api/panel",
            b"/api/link",
            b"gatewaySettings",
        ):
            self.assertNotIn(marker, simple)

    @unittest.skipUnless(shutil.which("node"), "optional host JavaScript runtime")
    def test_http_uart_mqtt_status_and_background_refresh(self):
        page = Page(dashboard({"mqtt", "ota", "panel-link"}))
        result = subprocess.run(
            ["node", str(ASSET_DIR / "test_paired_status.js")],
            input=json.dumps({"ids": page.ids, "scripts": page.scripts}),
            text=True,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_paired_page_is_complete_with_or_without_ota(self):
        for features in ({"mqtt", "panel-link"}, {"mqtt", "ota", "panel-link"}):
            with self.subTest(features=features):
                document = dashboard(features)
                self.assertNotIn(b"PANEL_FRAGMENT", document)
                self.assertNotIn(b"@if ", document)
                page = Page(document)
                self.assertEqual(len(page.ids), len(set(page.ids)))
                self.assertTrue(
                    {
                        "panelConsole",
                        "panelBrightness",
                        "panelTrace",
                        "panelLogText",
                        "gatewaySettings",
                        "mqttForm",
                        "wifiForm",
                    }
                    <= set(page.ids)
                )
                self.assertEqual(len(page.scripts), 2)
                panel, base = page.scripts
                references = {
                    "panel" + name for name in re.findall(r"\bel\('([^']+)'\)", panel)
                }
                self.assertTrue(references <= set(page.ids), references - set(page.ids))
                self.assertIn("/api/panel/brightness", panel)
                self.assertIn("/api/link/events", panel)
                self.assertNotIn("setInterval(load", base)
                if shutil.which("node"):
                    subprocess.run(
                        ["node", "--check"],
                        input=panel + "\n" + base,
                        text=True,
                        check=True,
                    )


if __name__ == "__main__":
    unittest.main()
