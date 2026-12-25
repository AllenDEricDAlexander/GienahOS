#!/usr/bin/env python3
"""
End-to-End Automated QEMU Hardware-Emulation Verification for GienahOS.

Boots real bare-metal firmware binaries inside:
  1. `qemu-system-xtensa -M lx60-nommu -cpu lx106` (Tensilica Xtensa LX106 / ESP8266 core!)
  2. `qemu-system-arm    -M lm3s6965evb`           (ARM Cortex-M3 core!)

Feeds live interactive UART Shell commands over stdio while hardware timer interrupts
(`CCOMPARE0` INT6 / `SysTick`) and software context switches (`INT7` / `PendSV`) preempt tasks,
verifying multitasking, heap, onboard GPIO/PWM/ADC/I2C, and runtime peripheral hot-plug/unplug!
"""

import os
import select
import subprocess
import sys
import time

SHELL_SCRIPT = [
    ("ps", ["IDLE", "led_blinky", "worker_rx", "sensor_tx", "os_shell"]),
    ("free", ["Heap: used="]),
    ("dev", ["gpio0", "pwm0", "adc0", "i2c0", "disp0", "ONLINE"]),
    ("i2c scan", ["0x3C", "0x76"]),
    ("gpio mode 4 out", ["OutputPushPull"]),
    ("gpio set 4 1", ["GPIO 4 <= 1"]),
    ("gpio get 4", ["GPIO 4 == 1"]),
    ("pwm set 2 1000 650", ["65.0% duty"]),
    ("pwm get 2", ["65.0% (650/1000)"]),
    ("adc 0", ["mV"]),
    ("disp text 1 HelloQEMU", ["Display row 1 <= \"HelloQEMU\""]),
    ("wifi connect LabNet pass123", ["192.168.4.2"]),
    ("ble adv GienahNode", ["BLE advertising started as 'GienahNode'"]),
    ("plug oled off", ["disp0=OFFLINE"]),
    ("disp text 1 ShouldGracefullyDegrade", ["not mounted or offline"]),
    ("plug oled on", ["disp0=ONLINE"]),
    ("uptime", ["Context switches:"]),
    ("stats", ["Workload:"]),
]

XTENSA_IOT_SCRIPT = [
    ("iot status", ["IoT Console [esp8266-001 | 2.0.0-gienah]", "192.168.9.35", "HomeLab-2.4G"]),
    ("iot led SOS", ["IoT LED mode => SOS"]),
    ("sim-iot web-flow", ["login=200 pwd=200 mqtt_cfg=200 dash=200(", "B gzip)"]),
    ("sim-iot mqtt-ops", ["connects=1", "visits=2", "status=", "diag=1", "ack=4", "scan=1", "ota_prog="]),
    ("iot selftest", ["SELF_TEST [PASS]: WiFi=OK,MQTT=OK"]),
    ("iot status", ["visits=1 pwd_changed=true", "connected=true broker='192.168.9.10:1883'", "LED=BREATHE", "OTA=APPLIED(100%)", "APs=3"]),
]


def read_until(proc, marker: str, timeout_s: float) -> str:
    buf = bytearray()
    deadline = time.monotonic() + timeout_s
    fd = proc.stdout.fileno()
    while time.monotonic() < deadline:
        rem = max(0.02, deadline - time.monotonic())
        r, _, _ = select.select([fd], [], [], min(0.1, rem))
        if r:
            chunk = os.read(fd, 4096)
            if not chunk:
                break
            buf.extend(chunk)
            text = buf.decode("utf-8", errors="replace")
            if marker in text:
                return text
    return buf.decode("utf-8", errors="replace")


def run_qemu_session(label: str, cmd: list[str], extra_script: list[tuple[str, list[str]]] | None = None) -> None:
    print(f"\n{'=' * 72}\n[QEMU E2E] Starting {label}: {' '.join(cmd)}\n{'=' * 72}")
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    script = list(SHELL_SCRIPT) + (list(extra_script) if extra_script else [])
    try:
        banner = read_until(proc, "gienah> ", timeout_s=6.0)
        print(banner, end="")
        if "GienahOS v0.3.0" not in banner or "gienah> " not in banner:
            raise RuntimeError(f"[{label}] Failed to reach GienahOS shell prompt!")

        # Wait ~0.35s so hardware timer ticks advance and producer/consumer tasks exchange packets!
        time.sleep(0.35)

        for line, expected_tokens in script:
            assert proc.stdin is not None
            # Feed bytes gently so 16-byte simulated 16550/PL011 RX FIFOs never overflow
            for ch in (line + "\n").encode("utf-8"):
                proc.stdin.write(bytes([ch]))
                proc.stdin.flush()
                time.sleep(0.004)

            resp = read_until(proc, "gienah> ", timeout_s=8.0)
            print(resp, end="")
            for tok in expected_tokens:
                if tok not in resp:
                    raise AssertionError(
                        f"[{label}] Command '{line}' missing expected '{tok}' in:\n{resp}"
                    )

        print(f"\n[QEMU E2E] PASS: {label} verified all {len(script)} RTOS & hot-plug IO checks!")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            proc.kill()


def main() -> None:
    xtensa_elf = "boards/esp8266-nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266"
    arm_elf = "target/thumbv7m-none-eabi/release/gienah-board-stm32f103"

    targets = sys.argv[1:] or ["xtensa", "arm"]
    if "xtensa" in targets:
        run_qemu_session(
            "ESP8266 / Xtensa LX106",
            [
                "qemu-system-xtensa",
                "-M",
                "lx60-nommu",
                "-cpu",
                "lx106",
                "-nographic",
                "-monitor",
                "none",
                "-kernel",
                xtensa_elf,
            ],
            extra_script=XTENSA_IOT_SCRIPT,
        )
    if "arm" in targets:
        run_qemu_session(
            "STM32 / ARM Cortex-M3",
            [
                "qemu-system-arm",
                "-M",
                "lm3s6965evb",
                "-cpu",
                "cortex-m3",
                "-nographic",
                "-monitor",
                "none",
                "-kernel",
                arm_elf,
            ],
        )


if __name__ == "__main__":
    main()
