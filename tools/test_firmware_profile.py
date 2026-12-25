"""Configuration errors must fail before compilation or access to hardware."""

import json
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

import xtensa_release
from firmware_profile import ARM, ESP, PROFILES, SDK, load, resolve

import firmware


class Profiles(unittest.TestCase):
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
            budget = sum(size + 64 for task, size in plan.task_stacks.items() if task != "IDLE")
            self.assertEqual(plan.heap_min_bytes % 16, 0)
            self.assertGreaterEqual(plan.heap_min_bytes * 7, budget * 8)
            self.assertLess((plan.heap_min_bytes - 16) * 7, budget * 8)

    def test_isolated_features(self):
        for board in (ESP, SDK):
            web = load("web-only", board)
            mqtt = load("mqtt-only", board)
            core = load("core", board)
            self.assertNotIn("mqtt", web.features)
            self.assertNotIn("web", mqtt.features)
            self.assertTrue(
                set(core.features).isdisjoint({"iot", "ota", "mqtt", "web", "ext-at-net"})
            )
            self.assertEqual("ext-at-net" in web.features, board == ESP)
            self.assertNotIn("qemu", web.features)
            self.assertNotIn("qemu", mqtt.features)
            self.assertEqual(load("full", board).services, ("mqtt", "ota", "shell", "web"))

    def test_reject_incompatible_hardware_and_update_paths(self):
        for profile, board, qemu in [
            ("full", ARM, False),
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
            board = firmware.ROOT / "boards" / target
            with (
                tempfile.TemporaryDirectory() as folder,
                patch("xtensa_release.subprocess.run") as run,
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
                member = workspace / "boards" / target
                self.assertEqual((member / "src").resolve(), (board / "src").resolve())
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


if __name__ == "__main__":
    unittest.main()
