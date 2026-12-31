"""Configuration errors must fail before compilation or access to hardware."""

import json
import struct
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.build import firmware, xtensa_release
from tools.build.firmware_profile import (
    ARM,
    BOARD_DIRS,
    BOARD_RELPATHS,
    ESP,
    GIENAH_BALANCE,
    GIENAH_NODE,
    GIENAH_PANEL,
    HUASHAN_PI,
    PROFILES,
    RISCV64,
    RISCV64_PACKAGES,
    SDK,
    STM32_CORE,
    YB_BST01,
    load,
    resolve,
)
from tools.image import cv1812h_rtos_image


class Profiles(unittest.TestCase):
    def test_balance_reserves_real_car_peripherals(self):
        plan = load("balance")
        self.assertEqual((plan.board, plan.app, plan.boot), (YB_BST01, GIENAH_BALANCE, "direct"))
        self.assertEqual(plan.task_stacks, {"IDLE": 1024, "balance": 4096, "balance_imu": 2048})
        self.assertEqual(plan.features, ("watchdog",))
        self.assertEqual(firmware.expected_artifacts(plan), {"firmware.elf", "factory.hex", "factory.bin"})
        self.assertTrue({"mpu6050", "tb6612fng", "usart3", "pc13-status"} <= set(plan.drivers))
        for profile, board, qemu in [
            ("balance", ARM, False), ("core", YB_BST01, False),
            ("balance", ARM, True), ("core", YB_BST01, True),
        ]:
            with self.assertRaises(ValueError):
                load(profile, board, qemu)
        data = tomllib.loads(PROFILES["balance"].read_text())
        for extra in (
            {"os": {"watchdog": False}},
            {"os": {"demo": True}},
            {"bootloader": {"enabled": True}},
            {"bootloader": {"enabled": True, "qemu_enabled": False}},
            {"bootloader": {"enabled": False, "qemu_enabled": True}},
            {"services": {"enabled": ["shell"]}},
            {"drivers": {"enabled": ["ssd1306"]}},
        ):
            for qemu in (False, True):
                with self.subTest(extra=extra, qemu=qemu), self.assertRaises(ValueError):
                    resolve({**data, **extra}, YB_BST01, "unsafe", qemu)

    def test_balance_qemu_preserves_app_and_replaces_only_board_io(self):
        physical = load("balance")
        simulated = load("balance", qemu=True)
        self.assertTrue(simulated.balance)
        self.assertEqual((simulated.board, simulated.app), (physical.board, physical.app))
        self.assertEqual(simulated.boot, "direct")
        self.assertEqual(simulated.features, ("qemu", "watchdog"))
        self.assertEqual(simulated.drivers, ("pl011-uart0", "sim-balance-plant"))
        self.assertFalse(simulated.services)
        self.assertEqual({**simulated.task_stacks, "balance_imu": 2048}, physical.task_stacks)
        self.assertEqual(simulated.limits(), physical.limits())
        self.assertEqual(firmware.startup_file(simulated), "firmware.elf")
        self.assertEqual(firmware.expected_artifacts(simulated), {"firmware.elf"})
        self.assertEqual(
            firmware.qemu_command(simulated, "firmware.elf"),
            ["qemu-system-arm", "-M", "lm3s6965evb", "-cpu", "cortex-m3",
             "-display", "none", "-monitor", "none", "-serial", "stdio", "-kernel", "firmware.elf"],
        )
        with self.assertRaises(ValueError):
            firmware.qemu_command(physical, "factory.bin")

    def test_balance_cli_dispatches_dedicated_replay_after_build(self):
        plan = load("balance", qemu=True)
        image = Path("target/firmware/stm32-yb-bst01/balance/qemu/direct/firmware.elf")
        with (
            patch.object(sys, "argv", ["firmware.py", "test", "--profile", "balance"]),
            patch.object(firmware, "build", return_value=image) as build,
            patch.object(firmware, "verify") as verify,
            patch.object(firmware, "run_balance_test") as replay,
        ):
            firmware.main()
            build.assert_called_once_with(plan, None)
            verify.assert_called_once_with(plan, image)
            replay.assert_called_once_with(plan, image)
        with patch.object(firmware, "verify") as verify, patch.object(firmware.subprocess, "run") as run:
            firmware.run_balance_test(plan, image)
            verify.assert_called_once_with(plan, image)
            run.assert_called_once_with(
                [sys.executable, firmware.ROOT / "tools/verify/balance/test_balance_qemu.py", "--image", image.resolve()],
                cwd=firmware.ROOT,
                check=True,
            )
        with self.assertRaises(ValueError):
            firmware.run_balance_test(load("balance"), image)
        with self.assertRaises(ValueError):
            firmware.run_balance_test(load("core", ARM, True), image)

    def test_balance_artifacts_cannot_mix_simulated_and_physical_elfs(self):
        def elf_at(base, stack):
            # Minimal ARM ELF with a Thumb reset vector and a single PT_LOAD.
            reset = base + 9
            payload = struct.pack("<II", stack, reset) + bytes(56)
            header = struct.pack(
                "<16sHHIIIIIHHHHHH", b"\x7fELF\x01\x01\x01", 2, 40, 1, reset,
                52, 0, 0, 52, 32, 1, 0, 0, 0,
            )
            program = struct.pack("<IIIIIIII", 1, 84, base, base, 64, 64, 5, 4)
            return header + program + payload, payload

        physical = load("balance")
        simulated = load("balance", qemu=True)
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            hardware_dir = root / "hardware"
            qemu_dir = root / "qemu"
            hardware_dir.mkdir()
            qemu_dir.mkdir()
            hardware_elf = hardware_dir / "firmware.elf"
            hardware_image = hardware_dir / "factory.bin"
            hardware_hex = hardware_dir / "factory.hex"
            qemu_image = qemu_dir / "firmware.elf"
            hardware_code, payload = elf_at(0x08000000, 0x20005000)
            qemu_code, _ = elf_at(0, 0x20010000)
            hardware_elf.write_bytes(hardware_code)
            hardware_image.write_bytes(payload)
            hardware_hex.write_bytes(firmware.stm32_boot_image.intel_hex(0x08000000, payload))
            qemu_image.write_bytes(qemu_code)

            def manifest(plan, image, extra=()):
                files = {
                    name: {
                        "bytes": (image.parent / name).stat().st_size,
                        "sha256": firmware.digest(image.parent / name),
                    }
                    for name in firmware.expected_artifacts(plan) | set(extra)
                }
                (image.parent / "manifest.json").write_text(
                    json.dumps(dict(plan.manifest(), image=image.name, files=files))
                )

            manifest(physical, hardware_image)
            manifest(simulated, qemu_image)
            firmware.verify(physical, hardware_image)
            firmware.verify(simulated, qemu_image)
            with self.assertRaisesRegex(ValueError, "do not match"):
                firmware.verify(simulated, hardware_image)
            with self.assertRaisesRegex(ValueError, "do not match"):
                firmware.verify(physical, qemu_image)

            # Even a matching manifest and hash cannot disguise the wrong link layout.
            qemu_image.write_bytes(hardware_code)
            manifest(simulated, qemu_image)
            with self.assertRaises(ValueError):
                firmware.verify(simulated, qemu_image)
            hardware_elf.write_bytes(qemu_code)
            manifest(physical, hardware_image)
            with self.assertRaises(ValueError):
                firmware.verify(physical, hardware_image)

            # The QEMU ELF uses all of the emulated SRAM, not a physical 20 KiB layout.
            qemu_image.write_bytes(elf_at(0, 0x20005000)[0])
            manifest(simulated, qemu_image)
            with self.assertRaisesRegex(ValueError, "initial MSP"):
                firmware.verify(simulated, qemu_image)

            qemu_image.write_bytes(qemu_code)
            (qemu_dir / "factory.bin").write_bytes(payload)
            manifest(simulated, qemu_image)
            with self.assertRaisesRegex(ValueError, "Unexpected hardware or loader artifact"):
                firmware.verify(simulated, qemu_image)
            manifest(simulated, qemu_image, ("factory.bin",))
            with self.assertRaisesRegex(ValueError, "Incomplete or unexpected"):
                firmware.verify(simulated, qemu_image)

    def test_zet6_is_independent_of_bluepill_and_esp(self):
        for qemu in (False, True):
            for name in ("core", "diagnostics", "files"):
                plan = load(name, STM32_CORE, qemu)
                self.assertEqual(plan.runtime, "rtos")
                self.assertEqual(plan.boot, "direct" if name == "diagnostics" else "stm32-loader")
                self.assertEqual(plan.task_stacks["os_shell"], 2304)
                self.assertEqual("qemu" in plan.features, qemu)
                self.assertEqual("flash-fs" in plan.features, name == "files")
                self.assertEqual("bootloader" in plan.features, name != "diagnostics")
                self.assertTrue({"24c02", "w25q128", "gd25q128"} <= set(plan.drivers))
                self.assertEqual("tft-dcs" in plan.drivers, not qemu)
                self.assertEqual("tft-display" in plan.services, not qemu)
                self.assertEqual("tft-display" in plan.features, not qemu)
                self.assertEqual(plan.task_stacks.get("tft_anim"), None if qemu else 2048)
                self.assertIsNone(plan.app)
                self.assertEqual(
                    firmware.startup_file(plan),
                    "firmware.elf" if qemu and name == "diagnostics" else "factory.bin",
                )
                if qemu:
                    self.assertEqual(firmware.qemu_command(plan, "image")[0], "qemu-system-arm")
                else:
                    with self.assertRaises(ValueError):
                        firmware.qemu_command(plan, "image")
            for name in ("device-only", "full", "dual-slot", "xtensa-trial"):
                with self.assertRaises(ValueError):
                    load(name, STM32_CORE, qemu)
        self.assertEqual(load("files").board, ESP)
        for board in (ARM, SDK):
            with self.assertRaises(ValueError):
                load("files", board)
        with self.assertRaises(ValueError):
            resolve(
                {"services": {"enabled": ["shell"]}, "bootloader": {"rollback": True}},
                STM32_CORE,
                "invalid",
                qemu=True,
            )

    def test_valid_matrix(self):
        for name in PROFILES:
            plan = load(name, qemu=True)
            self.assertLessEqual(plan.task_slots_needed, plan.max_tasks)
            self.assertLessEqual(plan.heap_min_bytes, plan.heap_bytes)
        for board in (ESP, ARM):
            diagnostics = load("diagnostics", board)
            self.assertLessEqual(diagnostics.heap_min_bytes, diagnostics.heap_bytes)
        self.assertEqual(load("core", SDK).runtime, "sdk")
        self.assertEqual(load("core", SDK).task_slots_needed, 0)
        self.assertEqual(load("core", ARM).boot, "stm32-loader")
        self.assertEqual(load("core", ESP).boot, "eboot")
        self.assertEqual(load("diagnostics", ESP).boot, "direct")

    def test_idle_and_trial_use_no_task_heap(self):
        for profile in ("diagnostics", "core", "files"):
            physical = load(profile, STM32_CORE)
            simulated = load(profile, STM32_CORE, qemu=True)
            self.assertEqual(physical.heap_min_bytes, simulated.heap_min_bytes)
            self.assertEqual(physical.task_slots_needed, simulated.task_slots_needed + 1)
        for profile, board in (("xtensa-trial", ESP), ("dual-slot", ARM)):
            p = load(profile, board, qemu=True)
            self.assertEqual(p.task_slots_needed, len(p.task_stacks) + 1)
            self.assertEqual(p.task_stacks["IDLE"], 1024)
            self.assertNotIn("boot_check", p.task_stacks)
        self.assertEqual(load("core", SDK).task_stacks, {})
        self.assertEqual(load("diagnostics", ARM).task_stacks["worker_rx"], 1152)
        self.assertEqual(load("diagnostics", ESP).task_stacks["worker_rx"], 1408)

    def test_minimum_is_exact_aligned_heap_requirement(self):
        for profile in PROFILES:
            plan = load(profile, qemu=True)
            static = {"IDLE", "tft_anim", "panel_keys", "panel_signal", "panel_sense", "panel_io", "balance"}
            budget = sum(size + 64 for task, size in plan.task_stacks.items() if task not in static)
            self.assertEqual(plan.heap_min_bytes % 16, 0)
            self.assertGreaterEqual(plan.heap_min_bytes * 7, budget * 8)
            if budget:
                self.assertLess((plan.heap_min_bytes - 16) * 7, budget * 8)
            else:
                self.assertEqual(plan.heap_min_bytes, 1024)

    def test_isolated_features(self):
        for board in (ESP, SDK):
            device = load("device-only", board)
            web = load("web-only", board)
            mqtt = load("mqtt-only", board)
            core = load("core", board)
            self.assertEqual(device.app, GIENAH_NODE)
            self.assertEqual(device.services, ("led-effect", "shell", "wifi-scan"))
            self.assertIn("iot-base", device.features)
            self.assertTrue(set(device.features).isdisjoint({"web", "mqtt", "ota"}))
            self.assertNotIn("mqtt", web.features)
            self.assertNotIn("web", mqtt.features)
            self.assertTrue(
                set(core.features).isdisjoint(
                    {"iot", "iot-base", "ota", "mqtt", "web", "ext-at-net"}
                )
            )
            self.assertIsNone(core.app)
            self.assertEqual(core.services, ("shell",))
            self.assertEqual(web.app, GIENAH_NODE)
            self.assertEqual(mqtt.app, GIENAH_NODE)
            self.assertEqual("ext-at-net" in web.features, board == ESP)
            self.assertEqual("ext-at-net" in device.features, board == ESP)
            self.assertNotIn("qemu", web.features)
            self.assertNotIn("qemu", mqtt.features)
            full = load("full", board)
            self.assertEqual(full.app, GIENAH_NODE)
            self.assertEqual(
                full.services,
                ("http-server", "led-effect", "mqtt-client", "ota", "shell", "wifi-scan"),
            )
        device_qemu = load("device-only", ESP, True)
        self.assertEqual(
            device_qemu.task_stacks,
            {
                "IDLE": 1024,
                "os_shell": 3328,
                "iot_led_fx": 1280,
                "iot_btn_rst": 2048,
                "iot_net": 2304,
            },
        )
        self.assertEqual(device_qemu.heap_min_bytes, 10544)

    def test_explicit_workload_services(self):
        def plan(services):
            return resolve(
                {"app": {"name": GIENAH_NODE}, "services": {"enabled": services}},
                ESP,
                "custom",
            )

        selected = ["shell", "ota", "http-server", "mqtt-client"]
        automatic = plan(selected)
        explicit = plan(selected + ["led-effect", "wifi-scan"])
        self.assertEqual(automatic, explicit)
        self.assertTrue(automatic.iot and automatic.web and automatic.mqtt)
        self.assertTrue(automatic.shell and automatic.ota)
        self.assertEqual(
            set(automatic.features), {"shell", "web", "mqtt", "ota", "ext-at-net", "watchdog"}
        )
        with self.assertRaisesRegex(ValueError, "command source"):
            plan(["http-server", "ota"])
        with self.assertRaisesRegex(ValueError, "configure the MQTT broker"):
            plan(["mqtt-client"])
        for services in (["web"], ["mqtt"], ["shell", "led-effect", "led-effect"]):
            with self.subTest(services=services), self.assertRaises(ValueError):
                plan(services)
        for service in ("http-server", "mqtt-client", "led-effect", "wifi-scan"):
            for others in (["shell"], ["shell", "ota"], ["shell", "web"]):
                with self.subTest(services=[service] + others), self.assertRaisesRegex(
                    ValueError, r"require \[app\]"
                ):
                    resolve({"services": {"enabled": [service] + others}}, ESP, "custom")

    def test_single_app_selection(self):
        for app in (
            {},
            {"name": ""},
            {"name": "device-control"},
            {"name": "web-console"},
            {"name": "mqtt-agent"},
            {"name": "telemetry"},
            {"name": 1},
            {"name": [GIENAH_NODE, "telemetry"]},
            {"name": [GIENAH_NODE]},
            {"name": GIENAH_NODE, "other": "telemetry"},
            [GIENAH_NODE],
            GIENAH_NODE,
        ):
            with self.subTest(app=app), self.assertRaises(ValueError):
                resolve({"app": app, "services": {"enabled": ["shell"]}}, ESP, "invalid")
        for apps in ([], ["gienah-node"], ["gienah-node", "telemetry"]):
            with self.subTest(apps=apps), self.assertRaises(ValueError):
                resolve(
                    {"apps": {"enabled": apps}, "services": {"enabled": ["shell"]}}, ESP, "invalid"
                )
        for profile in PROFILES:
            data = tomllib.loads(PROFILES[profile].read_text())
            self.assertNotIn("apps", data)
            if "app" in data:
                expected = {"panel": GIENAH_PANEL, "balance": GIENAH_BALANCE, "iot-node": GIENAH_NODE}[
                    PROFILES[profile].parent.parent.name
                ]
                self.assertEqual(data["app"], {"name": expected})

    def test_paired_profiles_isolate_console_and_gateway_transports(self):
        for qemu in (True, False):
            p = load("panel-paired", qemu=qemu)
            self.assertEqual(p.boot, "direct" if qemu else "stm32-loader")
            self.assertTrue(p.panel and p.paired and p.shell and not p.iot)
            self.assertEqual(p.task_slots_needed, 8)
            self.assertEqual(p.task_stacks["panel_link"], 3072)
            self.assertEqual(p.heap_bytes, 11264 if qemu else 16384)
            self.assertGreaterEqual(p.heap_bytes, p.heap_min_bytes)
            self.assertIn("pl011-uart1" if qemu else "usart3", p.drivers)
            n = load("node-gateway", qemu=qemu)
            self.assertEqual(n.board, ESP if qemu else SDK)
            self.assertTrue(n.iot and n.paired and n.web and n.mqtt and n.ota)
            self.assertFalse(n.shell or "ext-at-net" in n.features)
            self.assertIn("qemu-openeth" if qemu else "uart0-swap", n.drivers)
            self.assertEqual(n.task_slots_needed, 2 if qemu else 0)
        with self.assertRaisesRegex(ValueError, "onboard Wi-Fi"):
            load("node-gateway", ESP)
        data = tomllib.loads(PROFILES["node-gateway"].read_text())
        data["services"]["enabled"].append("shell")
        with self.assertRaisesRegex(ValueError, "reserves"):
            resolve(data, SDK, "invalid")

    def test_panel_is_a_single_offline_application_with_static_workers(self):
        for qemu in (False, True):
            p = load("panel", qemu=qemu)
            self.assertEqual(p.board, STM32_CORE)
            self.assertEqual(p.app, GIENAH_PANEL)
            self.assertEqual(p.boot, "direct")
            self.assertTrue(p.panel and not p.iot)
            self.assertEqual(p.filesystem, "flash")
            self.assertIn("flash-fs", p.features)
            for driver in ("sdio", "fat", "fsmc-sram"):
                self.assertEqual(driver in p.drivers, not qemu)
            self.assertEqual(set(p.services), {"shell", "led-effect", "tft-display"})
            self.assertNotIn("demo", p.features)
            self.assertEqual(p.task_slots_needed, 7)
            self.assertTrue({
                "mpu6050", "adc3-light", "xpt2046", "ws2812", "z400-led-bar", "rtc",
                "adc1-pot", "adc1-temperature", "pa1-touch", "nec-ir",
            }.issubset(p.drivers))
            self.assertEqual(
                p.task_stacks,
                {
                    "IDLE": 1024,
                    "os_shell": 5120,
                    "panel_keys": 768,
                    "panel_signal": 768,
                    "panel_sense": 2048,
                    "panel_io": 3072,
                    "tft_anim": 4096,
                },
            )
            self.assertEqual(p.heap_min_bytes, 5936)
        base = {"app": {"name": GIENAH_PANEL}}
        for board in (ARM, ESP, SDK):
            with self.assertRaises(ValueError):
                resolve(base, board, "wrong-board")
        for extra in (
            {"os": {"demo": True}},
            {"kernel": {"max_tasks": 5}},
            {"services": {"enabled": ["wifi-scan"]}},
            {"services": {"enabled": ["mqtt-client"]}},
            {"services": {"enabled": ["ota"]}},
        ):
            with self.assertRaises(ValueError):
                resolve({**base, **extra}, STM32_CORE, "invalid-panel")

    def test_optional_panel_boot_preserves_product_and_storage(self):
        for qemu in (False, True):
            direct = load("panel", STM32_CORE, qemu)
            loader = load("panel-boot", STM32_CORE, qemu)
            self.assertEqual(loader.app, direct.app)
            self.assertEqual(loader.filesystem, direct.filesystem)
            self.assertEqual(loader.services, direct.services)
            self.assertEqual(loader.task_stacks, direct.task_stacks)
            self.assertEqual(loader.boot, "stm32-loader")
            self.assertFalse(loader.rollback)
            self.assertIn("bootloader", loader.features)
            self.assertEqual("qemu-single" in loader.features, qemu)
            self.assertEqual("update.bin" in firmware.expected_artifacts(loader), not qemu)
            self.assertEqual("update.bin" in firmware.expected_artifacts(direct), False)

    def test_demo_is_an_exclusive_workload(self):
        for selection in (
            {"app": {"name": GIENAH_NODE}, "services": {"enabled": ["shell"]}},
            {"services": {"enabled": ["shell", "web"]}},
        ):
            with self.assertRaisesRegex(ValueError, "cannot be combined"):
                resolve({**selection, "os": {"demo": True}}, ESP, "invalid")
        lab = load("lab", ESP, True)
        self.assertEqual(lab.app, GIENAH_NODE)
        self.assertNotIn("demo", lab.features)
        self.assertEqual(
            set(lab.task_stacks),
            {"IDLE", "os_shell", "iot_led_fx", "iot_btn_rst", "iot_http", "iot_mqtt"},
        )
        diagnostics = load("diagnostics", ESP, True)
        self.assertIsNone(diagnostics.app)
        self.assertIn("demo", diagnostics.features)
        self.assertIn("led_blinky", diagnostics.task_stacks)

    def test_legacy_services_resolve_to_same_workloads(self):
        for board in (ESP, SDK):
            for services, app, resolved_services in (
                (["shell"], None, ["shell"]),
                (["shell", "web"], GIENAH_NODE, ["shell", "http-server"]),
                (["shell", "mqtt"], GIENAH_NODE, ["shell", "mqtt-client"]),
                (["shell", "ota"], GIENAH_NODE, ["shell", "ota"]),
                (["web", "mqtt"], GIENAH_NODE, ["http-server", "mqtt-client"]),
                (["shell", "web", "mqtt", "ota"], GIENAH_NODE,
                 ["shell", "http-server", "mqtt-client", "ota"]),
            ):
                legacy = resolve({"services": {"enabled": services}}, board, "legacy")
                data = {"services": {"enabled": resolved_services}}
                if app is not None:
                    data["app"] = {"name": app}
                canonical = resolve(data, board, "legacy")
                self.assertEqual(legacy, canonical)

    def test_reject_incompatible_hardware_and_update_paths(self):
        for profile, board, qemu in [
            ("full", ARM, False),
            ("device-only", ARM, False),
            ("core", SDK, True),
            ("dual-slot", ARM, False),
            ("files", ARM, False),
            ("lab", SDK, False),
        ]:
            with self.subTest(profile=profile, board=board), self.assertRaises(ValueError):
                load(profile, board, qemu)
        base = {"services": {"enabled": ["shell", "ota"]}}
        for override in [
            {"bootloader": {"enabled": False}},
            {"bootloader": {"rollback": True}},
            {"drivers": {"enabled": ["hspi"]}},
            {"drivers": {"enabled": ["ssd1306", "ssd1306"]}},
            {"kernel": {"tick_hz": 50}},
            {"kernel": {"max_tasks": True}},
            {"kernel": {"heap_bytes": 5000}},
            {"kernel": {"heap_bytes": 1024}},
            {"kernel": {"max_tasks": 4}},
            {"os": {"filesystem": True}},
            {"bootloader": {"rollback": "yes"}},
            {"services": {"enabled": ["web", "fake"]}},
            {"services": {"enabled": ["shell", "web", "web"]}},
            {"unknown": {}},
            {"os": {"fs": True}},
            {"kernel": {"time_slice_ticks": 0}},
            {"kernel": {"max_timers": 33}},
        ]:
            with self.subTest(override=override), self.assertRaises(ValueError):
                resolve({**base, **override}, ESP, "invalid")

    def test_custom_limits_feed_build_script(self):
        plan = resolve(
            {
                "services": {"enabled": ["shell"]},
                "kernel": {
                    "heap_bytes": 8192,
                    "max_timers": 1,
                    "max_tasks": 5,
                    "time_slice_ticks": 2,
                },
                "drivers": {"enabled": ["hspi"]},
            },
            ESP,
            "spi",
        )
        self.assertIn("onboard-hspi", plan.features)
        self.assertEqual(
            plan.limits(),
            {
                "GIENAH_MAX_TASKS": "5",
                "GIENAH_MAX_TIMERS": "1",
                "GIENAH_TIME_SLICE_TICKS": "2",
                "GIENAH_HEAP_BYTES": "8192",
            },
        )
        self.assertNotIn("qemu", plan.features)

    def test_trial_manifest_cannot_omit_slot_or_handoff_data(self):
        plan = load("xtensa-trial", ESP, True)
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            files = {}
            for name in firmware.expected_artifacts(plan):
                blob = root / name
                blob.write_bytes(b"data")
                files[name] = {"bytes": 4, "sha256": firmware.digest(blob)}
            image = root / firmware.startup_file(plan)
            for missing in ("slot-a.bin", "slot-b.bin", "factory-journal.bin"):
                incomplete = dict(files)
                del incomplete[missing]
                (root / "manifest.json").write_text(
                    json.dumps(dict(plan.manifest(), image=image.name, files=incomplete))
                )
                with self.assertRaisesRegex(ValueError, "Incomplete"):
                    firmware.verify(plan, image)

    def test_esp_release_workspace_preserves_board_build_settings(self):
        for target in (ESP, SDK):
            board = BOARD_DIRS[target]
            with (
                tempfile.TemporaryDirectory() as folder,
                patch.object(xtensa_release.subprocess, "run") as run,
            ):
                cache = Path(folder)
                workspace = cache / "xtensa-src"
                original = tomllib.loads((board / "Cargo.toml").read_text())
                for _ in range(2):
                    xtensa_release.build_release(board, ["cargo", "+esp", "build"], {}, cache)
                self.assertEqual(run.call_count, 2)
                self.assertEqual(run.call_args.kwargs["cwd"], workspace)
                self.assertEqual(
                    (workspace / "Cargo.lock").read_bytes(), (board / "Cargo.lock").read_bytes()
                )
                member = workspace / BOARD_RELPATHS[target]
                self.assertEqual((member / "src").resolve(), (board / "src").resolve())
                self.assertEqual((workspace / "rtos").resolve(), (firmware.ROOT / "rtos").resolve())
                self.assertEqual(
                    (workspace / "embedded/apps").resolve(),
                    (firmware.ROOT / "embedded/apps").resolve(),
                )
                self.assertEqual(
                    (workspace / "embedded/boards/boot_check.rs").resolve(),
                    (firmware.ROOT / "embedded/boards/boot_check.rs").resolve(),
                )
                self.assertEqual(
                    tomllib.loads((workspace / "Cargo.toml").read_text())["profile"],
                    original.pop("profile"),
                )
                self.assertEqual(tomllib.loads((member / "Cargo.toml").read_text()), original)
                self.assertFalse((workspace / ".env").exists())

    def test_manifest_rejects_tamper_and_wrong_board(self):
        plan = load("core", ESP, True)
        with tempfile.TemporaryDirectory() as path:
            root = Path(path)
            elf = root / "firmware.elf"
            elf.write_bytes(b"test only")
            files = {elf.name: {"bytes": 9, "sha256": firmware.digest(elf)}}
            (root / "manifest.json").write_text(
                json.dumps(dict(plan.manifest(), image=elf.name, files=files))
            )
            firmware.verify(plan, elf)
            with self.assertRaises(ValueError):
                firmware.verify(load("core", ARM, True), elf)
            elf.write_bytes(b"different")
            with self.assertRaises(ValueError):
                firmware.verify(plan, elf)

    def test_manifest_requires_app_and_resolved_services(self):
        for profile in ("core", "device-only"):
            plan = load(profile, ESP, True)
            with tempfile.TemporaryDirectory() as path:
                root = Path(path)
                elf = root / "firmware.elf"
                elf.write_bytes(b"test only")
                files = {elf.name: {"bytes": 9, "sha256": firmware.digest(elf)}}
                manifest = json.loads(json.dumps(dict(plan.manifest(), image=elf.name, files=files)))
                self.assertIn("app", manifest)
                self.assertEqual(manifest["app"], plan.app)
                self.assertNotIn("apps", manifest)
                descriptor = root / "manifest.json"
                descriptor.write_text(json.dumps(manifest))
                firmware.verify(plan, elf)
                wrong_app = GIENAH_NODE if plan.app is None else None
                old_manifest = dict(manifest, apps=[GIENAH_NODE] if plan.iot else [])
                missing_app = {k: v for k, v in manifest.items() if k != "app"}
                for tampered in (
                    old_manifest,
                    missing_app,
                    dict(missing_app, apps=old_manifest["apps"]),
                    dict(manifest, app=wrong_app),
                    dict(manifest, app=[]),
                    dict(manifest, app=[GIENAH_NODE]),
                    dict(manifest, services=[]),
                    {k: v for k, v in manifest.items() if k != "services"},
                ):
                    descriptor.write_text(json.dumps(tampered))
                    with self.subTest(profile=profile, app=tampered.get("app")), self.assertRaisesRegex(
                        ValueError, "do not match"
                    ):
                        firmware.verify(plan, elf)

    def test_huashan_pi_amp_profiles_64bit_stacks_and_iot_rejection(self):
        self.assertEqual(RISCV64[HUASHAN_PI], "cv1812h")
        self.assertEqual(RISCV64_PACKAGES[HUASHAN_PI], "gienah-board-huashan-pi")
        self.assertEqual(
            BOARD_RELPATHS[HUASHAN_PI], Path("embedded/boards/riscv64/huashan-pi")
        )

        core_hw = load("core", HUASHAN_PI, qemu=False)
        self.assertEqual(core_hw.boot, "fip-blcp2nd")
        self.assertEqual(core_hw.runtime, "rtos")
        self.assertEqual(core_hw.heap_bytes, 32768)
        self.assertEqual(core_hw.task_stacks, {"IDLE": 2048, "os_shell": 4608})
        self.assertEqual(
            core_hw.drivers,
            ("c906-clint", "cvi-mailbox", "dw-apb-gpio", "dw-apb-uart", "dw-apb-wdt1"),
        )
        self.assertEqual(core_hw.features, ("shell", "watchdog"))
        self.assertEqual(
            firmware.expected_artifacts(core_hw),
            {"firmware.elf", "factory.bin", "cvirtos.bin"},
        )
        self.assertEqual(firmware.startup_file(core_hw), "factory.bin")
        with self.assertRaises(ValueError):
            firmware.qemu_command(core_hw, "factory.bin")

        core_qemu = load("core", HUASHAN_PI, qemu=True)
        self.assertEqual(core_qemu.boot, "qemu-elf")
        self.assertEqual(core_qemu.heap_bytes, 32768)
        self.assertEqual(core_qemu.task_stacks, {"IDLE": 2048, "os_shell": 4608})
        self.assertEqual(
            core_qemu.drivers, ("ns16550", "qemu-virt-clint", "sim-cvi-mailbox")
        )
        self.assertEqual(core_qemu.features, ("qemu", "shell", "watchdog"))
        self.assertEqual(firmware.expected_artifacts(core_qemu), {"firmware.elf"})
        self.assertEqual(firmware.startup_file(core_qemu), "firmware.elf")
        self.assertEqual(
            firmware.qemu_command(core_qemu, "firmware.elf"),
            [
                "qemu-system-riscv64",
                "-M",
                "virt",
                "-cpu",
                "rv64",
                "-smp",
                "1",
                "-bios",
                "none",
                "-nographic",
                "-monitor",
                "none",
                "-kernel",
                "firmware.elf",
            ],
        )

        diag_hw = load("diagnostics", HUASHAN_PI, qemu=False)
        diag_qemu = load("diagnostics", HUASHAN_PI, qemu=True)
        self.assertEqual(diag_hw.boot, "direct")
        self.assertEqual(diag_qemu.boot, "qemu-elf")
        expected_diag_stacks = {
            "IDLE": 2048,
            "os_shell": 4608,
            "worker_rx": 2560,
            "sensor_tx": 1536,
            "led_blinky": 1536,
        }
        self.assertEqual(diag_hw.task_stacks, expected_diag_stacks)
        self.assertEqual(diag_qemu.task_stacks, expected_diag_stacks)
        self.assertEqual(diag_hw.heap_min_bytes, 12000)
        self.assertLessEqual(diag_hw.heap_min_bytes, diag_hw.heap_bytes)

        for iot_profile in (
            "device-only",
            "shell-ota",
            "web-only",
            "mqtt-only",
            "headless",
            "full",
            "node-gateway",
        ):
            for qemu in (False, True):
                with self.subTest(profile=iot_profile, qemu=qemu), self.assertRaisesRegex(
                    ValueError, "AMP RTOS on C906L"
                ):
                    load(iot_profile, HUASHAN_PI, qemu)

        for unsupported in (
            "lab",
            "files",
            "panel",
            "panel-boot",
            "panel-paired",
            "balance",
            "dual-slot",
        ):
            for qemu in (False, True):
                with self.subTest(profile=unsupported, qemu=qemu), self.assertRaises(ValueError):
                    load(unsupported, HUASHAN_PI, qemu)

    def test_huashan_pi_verify_elf64_map_and_flash_cli(self):
        def rv64_elf_at(base: int):
            code = b"\x13\x00\x00\x00" * 8  # 32 B .text
            rodata = b"HUASHAN\x00" * 2  # 16 B .rodata
            data = b"\x01" * 24  # 24 B .data
            bss_len = 64
            payload = code + rodata + data
            shstr = b"\x00.shstrtab\x00.text\x00.rodata\x00.data\x00.bss\x00"
            phoff = 64
            data_off = phoff + 56
            shstr_off = data_off + len(payload)
            shoff = (shstr_off + len(shstr) + 7) & ~7
            pad = b"\x00" * (shoff - (shstr_off + len(shstr)))

            def shdr(name_idx, sh_type, flags, addr, offset, size):
                return struct.pack(
                    "<IIQQQQIIQQ",
                    name_idx,
                    sh_type,
                    flags,
                    addr,
                    offset,
                    size,
                    0,
                    0,
                    8,
                    0,
                )

            sections = b"".join(
                [
                    shdr(0, 0, 0, 0, 0, 0),
                    shdr(shstr.index(b".text\x00"), 1, 0x6, base, data_off, len(code)),
                    shdr(
                        shstr.index(b".rodata\x00"),
                        1,
                        0x2,
                        base + len(code),
                        data_off + len(code),
                        len(rodata),
                    ),
                    shdr(
                        shstr.index(b".data\x00"),
                        1,
                        0x3,
                        base + len(code) + len(rodata),
                        data_off + len(code) + len(rodata),
                        len(data),
                    ),
                    shdr(
                        shstr.index(b".bss\x00"),
                        8,
                        0x3,
                        base + len(payload),
                        data_off + len(payload),
                        bss_len,
                    ),
                    shdr(shstr.index(b".shstrtab\x00"), 3, 0, 0, shstr_off, len(shstr)),
                ]
            )
            phdr = struct.pack(
                "<IIQQQQQQ",
                1,
                7,
                data_off,
                base,
                base,
                len(payload),
                len(payload) + bss_len,
                8,
            )
            header = struct.pack(
                "<16sHHIQQQIHHHHHH",
                b"\x7fELF\x02\x01\x01" + b"\x00" * 9,
                2,
                cv1812h_rtos_image.EM_RISCV,
                1,
                base,
                phoff,
                shoff,
                0x5,
                64,
                56,
                1,
                64,
                6,
                5,
            )
            return header + phdr + payload + shstr + pad + sections, payload

        physical = load("core", HUASHAN_PI, qemu=False)
        simulated = load("core", HUASHAN_PI, qemu=True)
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            hw_dir = root / "hw"
            qemu_dir = root / "qemu"
            hw_dir.mkdir()
            qemu_dir.mkdir()

            hw_elf_bytes, hw_payload = rv64_elf_at(cv1812h_rtos_image.BLCP_2ND_DEFAULT_BASE)
            qemu_elf_bytes, _ = rv64_elf_at(cv1812h_rtos_image.QEMU_VIRT_BASE)

            (hw_dir / "firmware.elf").write_bytes(hw_elf_bytes)
            (hw_dir / "factory.bin").write_bytes(hw_payload)
            (hw_dir / "cvirtos.bin").write_bytes(hw_payload)
            (qemu_dir / "firmware.elf").write_bytes(qemu_elf_bytes)

            self.assertEqual(
                firmware.elf_map(hw_dir / "firmware.elf"),
                {
                    "sections": {".text": 32, ".rodata": 16, ".data": 24, ".bss": 64},
                    "static_ram_bytes": 88,
                },
            )

            def write_manifest(plan, image):
                files = {
                    name: {
                        "bytes": (image.parent / name).stat().st_size,
                        "sha256": firmware.digest(image.parent / name),
                    }
                    for name in firmware.expected_artifacts(plan)
                }
                (image.parent / "manifest.json").write_text(
                    json.dumps(dict(plan.manifest(), image=image.name, files=files))
                )

            hw_image = hw_dir / "factory.bin"
            qemu_image = qemu_dir / "firmware.elf"
            write_manifest(physical, hw_image)
            write_manifest(simulated, qemu_image)
            firmware.verify(physical, hw_image)
            firmware.verify(simulated, qemu_image)

            # Swapping QEMU ELF into hardware directory or vice versa must fail verify()
            (qemu_dir / "firmware.elf").write_bytes(hw_elf_bytes)
            write_manifest(simulated, qemu_image)
            with self.assertRaises(ValueError):
                firmware.verify(simulated, qemu_image)

            (qemu_dir / "firmware.elf").write_bytes(qemu_elf_bytes)
            (qemu_dir / "cvirtos.bin").write_bytes(hw_payload)
            write_manifest(simulated, qemu_image)
            with self.assertRaisesRegex(ValueError, "Unexpected hardware artifact"):
                firmware.verify(simulated, qemu_image)
            (qemu_dir / "cvirtos.bin").unlink()

            # Tampering cvirtos.bin even with updated manifest hash fails ELF cross-check
            (hw_dir / "cvirtos.bin").write_bytes(b"\x00" * len(hw_payload))
            write_manifest(physical, hw_image)
            with self.assertRaisesRegex(ValueError, "BLCP_2ND image does not match"):
                firmware.verify(physical, hw_image)

        out_factory = Path("target/firmware/cv1812h-huashan-pi/core/hardware/fip-blcp2nd/factory.bin")
        with (
            patch.object(
                sys,
                "argv",
                ["firmware.py", "flash", "--board", HUASHAN_PI, "--profile", "core"],
            ),
            patch.object(firmware, "build", return_value=out_factory) as build_mock,
            patch.object(firmware, "verify") as verify_mock,
            patch.object(firmware.subprocess, "run") as run_mock,
        ):
            firmware.main()
            build_mock.assert_called_once_with(physical, None)
            verify_mock.assert_called_once_with(physical, out_factory)
            run_mock.assert_called_once_with(
                [
                    sys.executable,
                    firmware.ROOT / "tools/flash/pack_cv1812h_fip.py",
                    "--cvirtos",
                    out_factory.parent / "cvirtos.bin",
                    "--print-commands",
                ],
                check=True,
            )


if __name__ == "__main__":
    unittest.main()
