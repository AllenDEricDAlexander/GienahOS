#!/usr/bin/env python3
"""Cross-build physical profiles and verify artifacts. No hardware access."""

from __future__ import annotations

import json
import os
import subprocess
import sys

from firmware_profile import ARM, ESP, SDK, load

from firmware import OUTPUT, ROOT, build, verify

ESP_PROFILES = ["core", "device-only", "shell-ota", "web-only", "mqtt-only", "headless", "full"]
MATRIX = {
    ESP: [*ESP_PROFILES, "files", "diagnostics"],
    SDK: ESP_PROFILES,
    ARM: ["core", "diagnostics"],
}


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def boot_check(flavor, installed, candidate, valid):
    process = subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "-q",
            "-p",
            "gienah-bootloader",
            "--example",
            "verify_esp8266",
            "--",
            flavor,
            installed,
            candidate,
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    text = process.stdout + process.stderr
    if valid:
        require(process.returncode == 0, text)
    else:
        require(process.returncode != 0 and "Footer" in text, text)


def main():
    rows = []
    update = {}
    for board, profiles in MATRIX.items():
        for profile in profiles:
            plan = load(profile, board)
            image = build(plan)
            verify(plan, image)
            body = image.read_bytes()
            if board in (ESP, SDK):
                require(os.fsencode(ROOT) + b"/" not in body, "Absolute project path in Flash")
                require(
                    os.fsencode(os.path.expanduser("~/.rustup")) + b"/" not in body,
                    "Local toolchain path in Flash",
                )
            meta = json.loads((image.parent / "manifest.json").read_text())
            markers = (
                ("shell", b"GienahOS Shell Commands", plan.shell),
                ("gienah-node", b"[IoT] Flash config ready", plan.iot),
                ("http-server", b"/api/login", plan.web),
                ("mqtt-client", b"iot/devices/esp8266-001/commands", plan.mqtt),
                ("ota", b"REBOOT_PENDING", plan.ota),
            )
            for component, marker, enabled in markers:
                require(
                    (marker in body) == enabled,
                    f"Component marker mismatch in {board} {profile}: {component}",
                )
            if board == ARM:
                require(len(body) <= 65536, "Image exceeds STM32F103C8 flash")
                require(meta["static_ram_bytes"] <= 20480 - 2048, "Insufficient space for MSP")
            elif plan.boot == "eboot":
                require(body[0] == body[0x1000] == 0xE9, "Missing eboot/application headers")
                require(len(body) <= 960 * 1024, "Image exceeds OTA slot")
                if plan.ota:
                    if profile == "full":
                        update[board] = image.parent / "update.bin"
                    require(
                        (image.parent / "update.bin").read_bytes() == body,
                        "Mismatch in eboot OTA artifact",
                    )
                boot_check("sdk" if board == SDK else "baremetal", image, image, True)
            elif board == ESP:
                require(
                    body[0] == 0xE9 and body[-16:-12] not in (b"GNBE", b"GNSE"),
                    "Expected direct ROM image",
                )
            rows.append(
                dict(
                    board=board,
                    profile=profile,
                    app=plan.app,
                    services=plan.services,
                    boot=plan.boot,
                    image_bytes=len(body),
                    static_ram_bytes=meta["static_ram_bytes"],
                    sha256=meta["files"][image.name]["sha256"],
                )
            )
    boot_check("sdk", update[SDK], update[ESP], False)
    boot_check("baremetal", update[ESP], update[SDK], False)
    # Run the real download state machine against these complete packages,
    # with fragmented HTTP and a simulated NOR. No network or radio is used.
    subprocess.run(
        [
            "cargo",
            "test",
            "--locked",
            "-p",
            "gienah-service",
            "--features",
            "ota",
            "--test",
            "ota_stream",
            "--",
            "--nocapture",
        ],
        cwd=ROOT,
        check=True,
        env={
            **os.environ,
            "GIENAH_TEST_GNBE": str(update[ESP]),
            "GIENAH_TEST_GNSE": str(update[SDK]),
        },
    )
    path = OUTPUT / "verified-hardware.json"
    path.write_text(json.dumps(rows, indent=2) + "\n")
    print("Board                 Profile        Boot          Image/B  Static RAM/B")
    for row in rows:
        print(
            "{board:21} {profile:14} {boot:13} {image_bytes:8} {static_ram_bytes:12}".format(**row)
        )
    print(f"[images] PASS {len(rows)} builds, both wrong-platform updates refused")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, AssertionError, subprocess.CalledProcessError) as e:
        sys.exit(f"[images] FAILED: {e}")
