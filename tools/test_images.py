#!/usr/bin/env python3
"""Cross-build physical profiles and verify artifacts. No hardware access."""

from __future__ import annotations

import json
import os
import struct
import subprocess
import sys

from firmware_profile import ARM, ESP, SDK, STM32, STM32_CORE, load
from stm32_boot_image import LAYOUTS, read_serial_update

from firmware import OUTPUT, ROOT, build, verify

ESP_PROFILES = ["core", "device-only", "shell-ota", "web-only", "mqtt-only", "headless", "full"]
MATRIX = {
    ESP: [*ESP_PROFILES, "files", "diagnostics"],
    SDK: ESP_PROFILES,
    ARM: ["core", "diagnostics"],
    STM32_CORE: ["core", "diagnostics", "files", "panel", "panel-boot"],
}


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def check_stm32(plan, meta, body):
    layout = LAYOUTS[STM32[plan.board]]
    stack_budget = 4096 if plan.board == STM32_CORE else 2048
    require(len(body) <= layout["size"], f"Image exceeds {plan.board} Flash")
    require(
        meta["static_ram_bytes"] + stack_budget <= layout["ram_end"] - 0x20000000,
        "Insufficient space for MSP",
    )
    app = 0
    if plan.boot == "stm32-loader":
        app = layout["loader_size"]
        journal = layout["metadata"] - layout["base"]
        require(len(body) == layout["size"], "Incomplete factory Flash")
        require(body[journal : journal + 4] == b"GNBJ", "Missing Flash journal")
        require(body[journal - 32 : journal - 28] == b"GNBI", "Missing slot trailer")
    for offset in {0, app}:
        msp, reset = struct.unpack_from("<II", body, offset)
        require(msp == layout["ram_end"], "Incorrect STM32 initial MSP")
        require(
            reset & 1 and offset < (reset & ~1) - layout["base"] < len(body),
            "Incorrect Thumb reset vector",
        )
    if plan.board == STM32_CORE:
        require(b"STM32F103ZET6" in body and b"LM3S" not in body, "Wrong board or simulated BSP")
        logo = (ROOT / "service/interaction/tft-display/assets/gienah.rle").read_bytes()
        require(logo in body[app:], "Missing TFT banner in the hardware application")
        require(len(logo) % 3 == 0 and sum(logo[::3]) == 480 * 256, "Malformed logo runs")
        # Verify IRQ 37 is linked into the *application* interrupt table and
        # does not resolve to the weak default IRQ handler (WWDG).
        (rx_isr,) = struct.unpack_from("<I", body, app + (16 + 37) * 4)
        (default_isr,) = struct.unpack_from("<I", body, app + 16 * 4)
        require(
            rx_isr != default_isr
            and rx_isr & 1
            and app < (rx_isr & ~1) - layout["base"] < len(body),
            "Missing USART1 ISR",
        )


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
                ("gienah-panel", b"Gienah Panel | KEY0", plan.panel),
                ("http-server", b"/api/login", plan.web),
                ("mqtt-client", b"iot/devices/esp8266-001/commands", plan.mqtt),
                ("ota", b"REBOOT_PENDING", plan.ota),
            )
            for component, marker, enabled in markers:
                require(
                    (marker in body) == enabled,
                    f"Component marker mismatch in {board} {profile}: {component}",
                )
            if board in STM32:
                check_stm32(plan, meta, body)
                if board == STM32_CORE and plan.boot == "stm32-loader":
                    header, payload = read_serial_update((image.parent / "update.bin").read_bytes())
                    layout = LAYOUTS["stm32f103ze"]
                    offset = layout["loader_size"]
                    trailer = layout["metadata"] - layout["base"]
                    require(body[offset:offset + len(payload)] == payload, "ZE update payload mismatch")
                    require(body[trailer - len(header):trailer] == header, "ZE update trailer mismatch")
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
