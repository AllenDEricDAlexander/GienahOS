#!/usr/bin/env python3
"""Optional test of unmodified hardware factory.bin with a memory-sized
stm32vldiscovery model. See boards/stm32f103-core/README.md for the two size
changes required to QEMU. The normal test-profile path uses stock LM3S.
"""

import argparse
import tempfile
from pathlib import Path

from firmware_profile import STM32_CORE, load
from stm32_boot_image import LAYOUTS
from test_qemu import Session, check

from firmware import OUTPUT, build, digest, verify


class NativeSession(Session):
    def __init__(self, exe, plan, image, log):
        super().__init__(plan, image, log)
        self.exe = exe

    def command_line(self):
        return [
            self.exe,
            "-M",
            "stm32vldiscovery",
            "-display",
            "none",
            "-monitor",
            "none",
            "-serial",
            "stdio",
            "-no-reboot",
            "-kernel",
            str(self.image),
        ]

    def paste(self, line, expected):
        # No delay between bytes. Exercise USART1's actual IRQ vector and ring.
        self.proc.stdin.write((line + "\r\n").encode("ascii"))
        text = self.read()
        check(expected in text and "GienahOS v" not in text, text)
        return text


def exercise(exe, profile, reuse):
    plan = load(profile, STM32_CORE)
    image = (
        OUTPUT / plan.board / plan.profile / "hardware" / plan.boot / "factory.bin"
        if reuse
        else build(plan)
    )
    verify(plan, image)
    original = digest(image)
    with NativeSession(exe, plan, image, image.with_name("native-qemu.log")) as s:
        banner = s.read()
        check("STM32F103ZET6" in banner and "USART1 PA9" in banner, banner)
        check(("BOOT CONFIRMED A" in banner) == (plan.boot == "stm32-loader"), banner)
        # The model provides USART and SPI registers but no RCC, NOR, or I2C pins.
        for marker in ("HSI fallback", "SPI NOR offline", "24C02 offline", "TFT offline"):
            check(marker in banner, banner)
        start = s.clock()
        s.paste("help", "Show available commands")
        s.paste("gpio mode 68 out", "resource busy")
        s.paste("pwm set 0 1000 500", "resource busy")
        s.paste("board eeprom 255", "read failed")
        s.paste("board lcd", "TFT offline")
        s.paste("adc 1", "timed out")
        s.paste("gpio get 102", "unsupported")
        s.paste("board", "KEY0(PE4)")
        text = s.paste("gpio set 2 1 " + "x" * 140, "command discarded")
        check("GPIO 2 <=" not in text, text)
        # If the RX interrupt outruns the consumer, never execute the suffix.
        text = s.paste("x" * 256 + "board eeprom 0", "command discarded")
        check("24C02" not in text, text)
        s.cmd("dev", "uart0", "stm32-gpio", absent=("qemu-", "flash0"))
        s.cmd("parts", "NOR unavailable")
        if plan.boot == "stm32-loader":
            s.cmd("boot", "active=A", "trial=false")
        if plan.filesystem == "flash":
            s.cmd("fs info", "FS unmounted", absent=("FS Ram",))
            s.cmd("fs write /state lost", "NotMounted", absent=("Wrote",))
        if plan.filesystem == "ram":
            s.cmd("fs info", "FS Ram")
        if "demo" in plan.features or plan.panel:
            s.paste("board sram", "Unsupported")
            if plan.panel:
                s.cmd("stats", "mode=SLOW", "beep=off", "TFT offline")
                s.cmd("sensors", "light=offline", "mpu=offline", "accel_mg=none")
                s.cmd("panel double", "mode=DOUBLE")
                s.until("panel status", r"mode=DOUBLE .*beep=off .*led_edges=[3-9]\d*")
            else:
                s.until("stats", r"heartbeats=[1-9]\d*s, packets=[1-9]\d*, led_toggles=[1-9]")
        if plan.paired:
            routes = {"usart3": (26, 27), "gpio-uart-pf": (86, 87), "gpio-uart-pg": (110, 111)}
            check(len(routes.keys() & set(plan.drivers)) == 1, "ambiguous panel link")
            for route, pair in routes.items():
                for pin in pair:
                    expected = "reserved" if route in plan.drivers else "unsupported"
                    s.cmd(f"gpio get {pin}", expected)
            s.cmd("tf info", "TF probe failed: Unsupported")
            s.cmd("link status", "uart=offline", "wifi=unknown")
        clients = 6 if plan.paired else 5 if plan.panel else 1
        s.until("sys", rf"Watchdog enabled=true clients={clients} feeds=[1-9]\d* expired=false")
        # The optional animation task must not start without the panel.
        s.cmd("ps", *(t for t in plan.task_stacks if t != "tft_anim"), absent=("tft_anim",))
        s.cmd("free", "failed=0")
        end = s.clock()
        check(all(a > b for a, b in zip(end, start)), "Ticks or context switches stopped")

    if plan.boot == "stm32-loader":
        # Fault injection uses only a disposable copy. Exercise the physical
        # loader's CRC checks at 0x08004000 and journal at 0x0807f000.
        with tempfile.TemporaryDirectory() as temp:
            broken = Path(temp) / "corrupt.bin"
            copy = bytearray(image.read_bytes())
            copy[LAYOUTS["stm32f103ze"]["loader_size"] + 0x100] ^= 1
            broken.write_bytes(copy)
            with NativeSession(exe, plan, broken, image.with_name("native-qemu-crc.log")) as s:
                text = s.read(until=b"BOOT RECOVERY NO_VALID_IMAGE")
                check("BOOT CONFIRMED" not in text and "GienahOS v" not in text, text)
                s.proc.stdin.write(b"GNUP")
                s.read(until=b"BOOT UPDATE READY GNS1")
                s.proc.stdin.write(bytes(32))
                rejected = s.read(until=b"BOOT UPDATE HEADER")
                check(b"\x15" in rejected.encode(), rejected)
    check(digest(image) == original, "Hardware artifact changed during test")
    print(f"[STM32 QEMU] PASS {profile} hardware factory.bin SHA-256 {original}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--qemu", required=True, help="stm32vldiscovery with 512 KiB Flash/64 KiB SRAM"
    )
    parser.add_argument("--reuse", action="store_true", help="Test existing hardware artifacts")
    args = parser.parse_args()
    for name in ("diagnostics", "core", "files", "panel", "panel-boot", "panel-paired",
                 "panel-paired-pf", "panel-paired-pg"):
        exercise(args.qemu, name, args.reuse)
