"""Check the production Cargo dependency graph without dev-feature unification."""

import subprocess
import sys
import tomllib
import unittest
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[3]
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from tools.build.firmware_profile import (
    BOARD_DIRS,
    BOARDS,
    ESP,
    GIENAH_NODE,
    PROFILES,
    RISCV64,
    ROOT,
    SDK,
    SERVICES,
    STM32,
    STM32_CORE,
    YB_BST01,
    load,
)

# Project crates are discovered by their location so a second app cannot
# enter a production graph unnoticed, even as a transitive dependency.
APP_PACKAGES = {
    tomllib.loads(path.read_text())["package"]["name"]
    for path in (ROOT / "embedded/apps").rglob("Cargo.toml")
}


def graph(manifest, features=()):
    command = [
        "cargo",
        "tree",
        "--locked",
        "--manifest-path",
        str(manifest),
        "--no-default-features",
        "--edges",
        "normal",
        "--prefix",
        "none",
        "--no-dedupe",
        "--format",
        "{p}|{f}",
    ]
    if features:
        command += ["--features", ",".join(features)]
    result = subprocess.run(command, cwd=ROOT, check=True, text=True, stdout=subprocess.PIPE)
    return {
        package.split()[0]: set(flags.split(",")) - {""}
        for package, flags in (line.split("|", 1) for line in result.stdout.splitlines())
    }


class Composition(unittest.TestCase):
    def test_optional_components_follow_the_plan(self):
        for board in BOARDS:
            if board == YB_BST01:
                for qemu in (False, True):
                    with self.subTest(board=board, profile="balance", qemu=qemu):
                        self.check_plan(load("balance", board, qemu))
                continue
            if board in RISCV64:
                profiles = ["core", "diagnostics"]
                if "huashan-amp" in PROFILES:
                    profiles.append("huashan-amp")
            else:
                profiles = ["core"] if board == SDK else ["core", "diagnostics"]
                if board not in STM32:
                    profiles += ["device-only", "shell-ota", "web-only", "mqtt-only", "headless", "full"]
                if board == ESP:
                    profiles.append("lab")
                if board == STM32_CORE:
                    profiles += ["files", "panel", "panel-boot", "panel-paired"]
                if board == SDK:
                    profiles.append("node-gateway")
            for profile in profiles:
                with self.subTest(board=board, profile=profile):
                    self.check_plan(load(profile, board))

    def check_plan(self, plan):
        packages = graph(BOARD_DIRS[plan.board] / "Cargo.toml", plan.features)
        expected = {plan.app} if plan.app is not None else set()
        self.assertEqual(packages.keys() & APP_PACKAGES, expected)
        self.assertEqual("gienah-iot-node" in packages, plan.iot)
        self.assertEqual("gienah-fat" in packages, plan.panel)
        self.assertEqual("embedded-sdmmc" in packages, plan.panel)
        self.assertEqual(
            "large-files" in packages["gienah-os-core"],
            plan.board == STM32_CORE and plan.filesystem == "flash",
        )
        self.assertEqual(packages.get("gienah-service", set()) & SERVICES, set(plan.services))
        if plan.board == YB_BST01:
            self.assertNotIn("gienah-bootloader-stm32", packages)
            self.assertFalse({"demo", "shell", "fs", "iot"} & packages["gienah-os"])
            self.assertEqual("qemu" in packages["gienah-os"], plan.qemu)
            self.assertEqual("qemu" in packages["gienah-stm32f1-hal"], plan.qemu)
        if plan.board == STM32_CORE:
            self.assertIn("high", packages["gienah-stm32f1-hal"])
            if plan.panel:
                self.assertIn("tft-monitor", packages["gienah-service"])
                self.assertNotIn("demo", packages["gienah-os"])
                self.assertFalse(
                    {"http-server", "mqtt-client", "wifi-scan", "ota"} & packages["gienah-service"]
                )
            if plan.boot == "stm32-loader":
                self.assertIn("stm32f103ze", packages["gienah-bootloader-stm32"])
        if plan.iot:
            self.assertNotIn("demo", packages["gienah-os"])
            flags = packages[GIENAH_NODE]
            self.assertEqual("sdk-hosted" in flags, plan.board == SDK)
            self.assertEqual("ota" in flags, plan.ota)
            self.assertEqual("web" in flags, plan.web)
            self.assertEqual("mqtt" in flags, plan.mqtt)
            self.assertEqual("shell" in flags, plan.shell)

    def test_standalone_services_and_core_do_not_pull_in_products(self):
        for feature in SERVICES:
            with self.subTest(feature=feature):
                packages = graph(ROOT / "rtos/services/Cargo.toml", [feature])
                self.assertEqual(packages["gienah-service"] & SERVICES, {feature})
                self.assertTrue(packages.keys().isdisjoint({"gienah-iot-node", *APP_PACKAGES}))
        self.assertEqual(graph(ROOT / "rtos/services/Cargo.toml", ["json"]), {"gienah-service": {"json"}})
        self.assertNotIn("gienah-service", graph(ROOT / "rtos/os/facade/Cargo.toml"))


if __name__ == "__main__":
    unittest.main()
