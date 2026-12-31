#!/usr/bin/env python3
"""Exercise the actual board ELFs and Cortex-M3 factory image via UART.

The CPUs, timers, IRQs and scheduler are real emulation. Device peers such
as the OLED, AT modem, MQTT broker, OTA source and NOR windows are fixtures.
"""

from __future__ import annotations

import argparse
import os
import re
import select
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.build.firmware import OUTPUT, build, qemu_command, run_balance_test, startup_file, verify
from tools.build.firmware_profile import ARM, ESP, HUASHAN_PI, RISCV64, STM32_CORE, YB_BST01, load

MATRIX = {
    "xtensa": (
        ESP,
        (
            "core",
            "diagnostics",
            "files",
            "device-only",
            "shell-ota",
            "web-only",
            "mqtt-only",
            "headless",
            "full",
            "lab",
            "xtensa-trial",
        ),
    ),
    "arm": (ARM, ("core", "diagnostics", "dual-slot")),
    "stm32-core": (STM32_CORE, ("core", "diagnostics", "files", "panel", "panel-boot")),
    "balance": (YB_BST01, ("balance",)),
    "riscv64": (HUASHAN_PI, ("core", "diagnostics")),
}


def check(condition, message):
    if not condition:
        raise AssertionError(message)


class Session:
    def __init__(self, plan, image, log_path=None):
        self.log_path = log_path or image.with_name("qemu.log")
        self.proc = None
        self.plan = plan
        self.image = image
        self.count = 0
        self.output = []

    def command_line(self):
        return qemu_command(self.plan, self.image)

    def __enter__(self):
        self.proc = subprocess.Popen(
            self.command_line(),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
        )
        return self

    def __exit__(self, *_):
        p = self.proc
        if p.poll() is None:
            p.terminate()
            try:
                p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        self.log_path.write_text("".join(self.output), encoding="utf-8")
        p.stdin.close()
        p.stdout.close()

    def read(self, timeout=8, until=b"gienah> "):
        p = self.proc
        deadline = time.monotonic() + timeout
        data = bytearray()
        while time.monotonic() < deadline:
            left = max(0, deadline - time.monotonic())
            if not select.select([p.stdout], [], [], left)[0]:
                break
            chunk = os.read(p.stdout.fileno(), 4096)
            if not chunk:
                break
            data.extend(chunk)
            if any(m in data for m in (until, b"PANIC", b"FAULT", b"HardFault")):
                break
            if len(data) > 128 * 1024:
                break
        text = data.decode(errors="replace").replace("\r", "")
        self.output.append(text)
        print(text, end="", flush=True)
        check(until in data, f"Missing {until!r}: {text[-700:]!r}")
        check(not re.search(r"PANIC|FAULT|HardFault|Stack overflow|\[FAIL\]", text), text)
        return text

    def cmd(self, command, *tokens, absent=()):
        for byte in (command + "\n").encode("ascii"):
            self.proc.stdin.write(bytes([byte]))
            time.sleep(0.004)  # respect the small 16550 / PL011 FIFOs
        response = self.read()
        check("GienahOS v" not in response, f"Unexpected reboot during {command}")
        for token in tokens:
            check(token in response, f"{command} missing {token!r} in {response!r}")
        for token in absent:
            check(token not in response, f"{command} unexpectedly contained {token!r}")
        self.count += 1
        return response

    def until(self, command, pattern, timeout=6):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            response = self.cmd(command)
            if re.search(pattern, response):
                return response
            time.sleep(0.09)
        raise AssertionError(f"{command} never matched {pattern}")

    def clock(self):
        text = self.cmd("uptime", "Context switches:")
        m = re.search(r"\((\d+) ticks\).*Context switches: (\d+)", text)
        check(m, text)
        return tuple(map(int, m.groups()))


def exercise_files(s, persistent):
    medium = "Flash" if persistent else "Ram"
    s.cmd("fs info", medium, "dirty=false")
    s.cmd("fs write /state Gienah", f"Wrote 6 B ({medium})")
    if persistent:
        s.cmd("fs info", "sequence=Some(1)")
        s.cmd("fs write /state Gienah", "Wrote 6 B")
        s.cmd("fs info", "sequence=Some(1)")
    s.cmd("fs cat /state", "\nGienah\n")
    s.cmd("fs write /state up", "Wrote 2 B")
    s.cmd("fs append /state dated", "Wrote 5 B")
    s.cmd("fs ls", "/state 7 B")
    s.cmd("fs write /../config invalid", "BadPath")
    s.cmd("fs unmount", "Unmounted")
    s.cmd("fs info", "FS unmounted")
    s.cmd("fs cat /state", "NotMounted")
    s.cmd("fs mount", "Mounted " + medium)
    if persistent:
        s.cmd("fs cat /state", "\nupdated\n")
        s.cmd("fs rm /state", "Removed /state")
        s.cmd("fs unmount", "Unmounted")
        s.cmd("fs mount", "Mounted Flash")
    s.cmd("fs cat /state", "NotFound")


def exercise_devices(s, esp, oled, devices=""):
    reserved = 4 if esp else 23
    free = 13 if esp else 4
    pwm = 15 if esp else 2
    zet6 = s.plan.board == STM32_CORE
    riscv = s.plan.board in RISCV64
    s.cmd("i2c scan", "0x3C", "0x50" if zet6 else "0x76")
    s.cmd(f"gpio set {reserved} 1", "resource busy")
    s.cmd(f"gpio mode {free} out", "OutputPushPull")
    s.cmd(f"gpio set {free} 1", f"GPIO {free} <= 1")
    s.cmd(f"gpio get {free}", f"GPIO {free} == 1")
    s.cmd(f"pwm set {pwm} 1000 650", "65.0% duty")
    s.cmd(f"pwm get {pwm}", "65.0% (650/1000)")
    s.cmd(f"gpio set {pwm} 1", "resource busy")
    if zet6:
        s.cmd(f"adc {pwm}", "resource busy")
        s.cmd("pwm set 3 2000 125", "resource busy")
        s.cmd("pwm set 3 1000 125", "12.5% duty")
        s.cmd("pwm set 2 1 500", "resource busy")
        s.cmd("pwm get 2", "1000 Hz", "65.0% (650/1000)")
        s.cmd("pwm get 3", "1000 Hz", "12.5% (125/1000)")
        s.cmd("pwm off 3", "disabled")
        s.cmd("pwm set 2 1 500", "1 Hz, 50.0% duty")
        s.cmd("pwm set 2 1000 500", "1000 Hz, 50.0% duty")
        s.cmd("pwm get 2", "1000 Hz", "50.0% (500/1000)")
    s.cmd(f"pwm off {pwm}", "disabled")
    s.cmd(f"gpio set {pwm} 1", f"GPIO {pwm} <= 1")
    if zet6:
        s.cmd("adc 1", "12-bit", "1650 mV")
        s.cmd(f"adc {pwm}", "mV")
        s.cmd(f"pwm set {pwm} 1000000 500", "unsupported")
        s.cmd(f"pwm get {pwm}", "OFF")
        s.cmd(f"gpio set {pwm} 0", f"GPIO {pwm} <= 0")
    else:
        s.cmd("adc 0", "mV")
        if not riscv or "wifi0" in devices:
            s.cmd("wifi connect LabNet pass123", "192.168.4.2", "*******", absent=("pass123",))
        if not riscv or "ble0" in devices:
            s.cmd("ble adv GienahNode", "BLE advertising started as 'GienahNode'")
    if oled:
        s.cmd("disp text 1 HelloQEMU", 'Display row 1 <= "HelloQEMU"')
        s.cmd("plug oled off", "disp0=OFFLINE")
        s.cmd("disp text 1 absent", "not mounted or offline")
        s.cmd("plug oled on", "disp0=ONLINE")
        s.cmd("dev detach disp0", "Detached disp0")
        s.cmd("dev detach disp0", "not mounted or offline", absent=("Detached disp0",))
        s.cmd("dev", "uart0", absent=("disp0",))


def exercise_panel(s):
    def frames():
        text = s.cmd("board lcd", "TFT 480x320 RGB565", "fx=on")
        match = re.search(r"frames=(\d+)", text)
        check(match, text)
        return int(match[1])

    def press(name, mask, mode, count):
        # Only change the input level. The actual scanner debounces it and
        # the RTOS output task applies the new mode, even while a key is held.
        s.cmd(f"board {name} down", f"Simulated {name} down")
        s.until("panel status", rf"mode={mode} .*pressed=0x{mask:x} events={count}\b")
        s.cmd("board keys", "KEY1(PE3)=", "KEY2(PE2)=", "=down")
        s.cmd(f"board {name} up", f"Simulated {name} up")
        s.until("panel status", rf"mode={mode} .*pressed=0x0 events={count}\b")

    s.until("sensors", r"mode=auto theme=light .*raw=1200 .*mpu=online address=0x68")
    s.cmd("sensors", "accel_mg=500,-250,1000", "gyro_mdps=10000,-5000,2500", "temp_centi_c=3753")
    s.cmd("panel", "mode=SLOW", "beep=off", "events=0")
    press("key0", 1, "FAST", 1)
    press("key0", 1, "DOUBLE", 2)
    press("key1", 2, "FAST", 3)
    s.cmd("panel status", "beep_edges=0")
    s.until("board lcd", "view=monitor theme=light", timeout=10)
    press("key2", 4, "SOS", 4)
    before = frames()
    s.until("panel status", "mode=SOS led=on beep=on")
    s.until("panel status", "mode=SOS led=off beep=off")
    check(frames() > before, "Status display stalled during SOS")
    press("wk_up", 8, "OFF", 5)
    s.cmd("panel", "mode=OFF led=off beep=off")
    press("wk_up", 8, "FAST", 6)
    s.cmd("panel", "beep=off", "key0=2 key1=1 key2=1 key_up=2")
    s.cmd("panel slow", "mode=SLOW")
    # Exercise physical-level changes through the same ADC filter and I2C
    # driver as the real panel. The dead band must preserve the active theme.
    s.cmd("board light 4096", "Usage:")
    s.cmd("board light 3500", "Simulated light 3500")
    s.until("board lcd", "view=monitor theme=dark")
    s.cmd("board light 2200", "Simulated light 2200")
    s.until("sensors", "theme=dark light=online raw=2200")
    s.cmd("board mpu off", "Simulated mpu off")
    s.until("sensors", "mpu=offline address=none accel_mg=none gyro_mdps=none")
    s.cmd("board eeprom 0", "24C02[0]=0xFF")
    s.cmd("board light off", "Simulated light off")
    s.until("sensors", "theme=dark light=offline raw=none")
    s.cmd("sensors light", "mode=manual theme=light")
    s.until("board lcd", "view=monitor theme=light")
    s.cmd("board mpu on", "Simulated mpu on")
    s.cmd("board light 3200", "Simulated light 3200")
    s.until("sensors", r"mode=manual theme=light .*raw=3200 .*mpu=online")
    s.cmd("sensors auto", "mode=auto")
    s.until("board lcd", "view=monitor theme=dark")
    s.cmd("board light 1200", "Simulated light 1200")
    s.until("board lcd", "view=monitor theme=light")
    s.cmd("board lcd logo", "view=logo")
    s.cmd("board lcd monitor", "view=monitor")
    s.cmd("sensors invalid", "Usage:")

    def settled_motion(expected):
        # The real filter must settle after a step between static poses.
        # Verify the reported physical values, not just calibration flags.
        deadline = time.monotonic() + 6
        while time.monotonic() < deadline:
            response = s.cmd("sensors", "mpu=online")
            accel = re.search(r"\baccel_mg=(-?\d+),(-?\d+),(-?\d+)", response)
            gyro = re.search(r"\bgyro_mdps=(-?\d+),(-?\d+),(-?\d+)", response)
            check(accel and gyro, response)
            values = tuple(map(int, accel.groups()))
            if all(abs(a - b) <= 30 for a, b in zip(values, expected)) and all(
                abs(v) <= 150 for v in map(int, gyro.groups())
            ):
                return
            time.sleep(0.09)
        raise AssertionError(f"Corrected motion did not settle to {expected}")

    s.cmd("board mpu z+", "Simulated mpu z+")
    s.cmd("sensors zero", "zero started")
    s.until("sensors cal", r"\bgyro=ready\b", timeout=6)
    s.cmd("sensors six", "six started")
    s.until("sensors cal", r"\bfaces=1/6\b", timeout=6)
    for count, pose in enumerate(("y-", "x+", "y+", "x-", "z-"), start=2):
        s.cmd(f"board mpu {pose}", f"Simulated mpu {pose}")
        s.until("sensors cal", rf"\bfaces={count}/6\b", timeout=6)
    s.until("sensors cal", r"\baccel=ready\b", timeout=6)
    settled_motion((0, 0, -1000))
    s.cmd("board mpu x+", "Simulated mpu x+")
    settled_motion((1000, 0, 0))
    s.cmd("board mpu y-", "Simulated mpu y-")
    settled_motion((0, -1000, 0))
    s.cmd("sensors save", "store=saved")
    s.cmd("io config", "store=empty")
    exercise_panel_io(s)
    # Touch saved 48, and the final manual change to 58 is still pending.
    s.cmd("io config", "store=modified", "brightness=58")
    s.cmd("sensors dark", "theme=dark")
    s.cmd("io brightness 63", "brightness=63")
    s.cmd("io config save", "store=saved", "theme=dark", "brightness=63")
    s.cmd("io config defaults", "store=defaults-ram", "theme=auto")
    s.cmd("io config load", "store=loaded", "theme=dark", "brightness=63")
    s.cmd("board eeprom 0", "24C02[0]=0x50")
    s.cmd("board eeprom 64", "24C02[64]=0x54")
    s.cmd("board eeprom 128", "24C02[128]=0x4D")
    if s.plan.filesystem == "flash":
        s.cmd("parts", "log=0xffc000+8192")
        s.cmd("board log", "Log entries=0")
        s.cmd("board log add panel ready", "Logged #1")
        s.cmd("board log add test", "Logged #2")
        s.cmd("board log tail 1", "#2 test", absent=("panel ready",))
        s.cmd("board log", "#1 panel ready", "#2 test", "entries=2")
        s.cmd("board log snapshot", "Logged #3")
        s.cmd("board log tail 1", "#3 tick=", "imu_centi_c=", "heap=", "tasks=")
    if s.plan.watchdog:
        s.cmd("sys", "Watchdog enabled=true clients=5", "expired=false")
        s.cmd("sys watchdog", "panel_keys age_ticks=", "os_shell age_ticks=",
              "budget_ticks=1000", "Watchdog clients=5 expired=false")
    timings = s.cmd("sys periodic", "skipped=", "max_start_delay_ticks=", "max_elapsed_ticks=")
    for name in ("panel_keys", "panel_signal", "panel_sense", "panel_io"):
        check(re.search(rf"^{name} runs=[1-9]\d* ", timings, re.MULTILINE), timings)



def exercise_panel_io(s):
    """Run electrical input simulations through the actual peripheral task."""
    def tap(x, y):
        s.cmd(f"board touch {x} {y}", "Simulated touch")
        time.sleep(0.09)
        s.cmd("board touch up", "Simulated touch up")
        time.sleep(0.06)

    s.cmd("io", "page=overview", "mode=pattern", "matrix_error=None", "mcu_centi_c=",
          "pa1=pot", "ir=true", "touch=default", absent=("mcu_centi_c=--",))
    s.cmd("board touch 480 320", "Usage:")
    s.cmd("board touch rail 480", "Usage:")
    s.cmd("board pot 4096", "Usage:")
    s.cmd("board ir 123", "Usage:")
    s.cmd("io brightness 101", "Usage:")
    s.cmd("board lcd logo", "view=logo")
    tap(220, 300)
    s.cmd("io", "page=overview", "taps=0")
    s.cmd("board lcd monitor", "view=monitor")
    # A stuck vertical channel must never become a tap at an invented height.
    # A brief contact does nothing. A hold can only select a navigation column.
    time.sleep(0.15)
    s.cmd("board touch rail 240", "Simulated touch rail")
    time.sleep(0.1)
    s.cmd("board touch up", "Simulated touch up")
    time.sleep(0.08)
    s.cmd("io", "page=overview", "taps=0", "nav_holds=0")
    for count, (x, page) in enumerate(((240, "lights"), (397, "clock"), (85, "overview")), 1):
        s.cmd(f"board touch rail {x}", "Simulated touch rail")
        s.until("io", f"nav_holds={count}")
        s.cmd("io", f"page={page}", "limited=true", f"nav_holds={count}", "taps=0")
        s.cmd("board touch up", "Simulated touch up")
        time.sleep(0.12)
    s.cmd("io", "mode=pattern", "brightness=58", "cal=None")
    tap(220, 300)
    s.until("io", "page=lights")
    s.cmd("io", "limited=false", "taps=1")
    tap(430, 82)
    s.cmd("io", "mode=chase", "taps=2")
    tap(210, 155)
    s.cmd("io", "brightness=48")
    # Fixed brightness is persisted asynchronously, even without config save.
    s.until("io", "brightness_store=saved error=None", timeout=6)
    s.cmd("board eeprom 0", "24C02[0]=0x50")
    tap(411, 117)
    s.cmd("io", "running=false")
    tap(411, 117)
    s.cmd("io", "running=true")
    tap(412, 195)
    s.cmd("sensors", "mode=manual theme=dark")
    tap(206, 195)
    s.until("sensors", "mode=auto theme=light")
    s.cmd("board pot 1024", "Simulated pot")
    tap(390, 250)
    s.until("io", r"brightness=25 .*knob=true")
    s.cmd("io bar level", "policy=Level")
    s.until("io", "bar=0x03")
    s.cmd("board pot 4095", "Simulated pot")
    s.until("io", "brightness=100")
    s.until("io", "bar=0xFF")
    s.cmd("io bar 0x5a", "policy=Fixed")
    s.until("io", "bar=0x5A")
    s.cmd("io bar follow", "policy=Follow")
    s.cmd("io pa1 touch", "pa1=touch")
    for command in ("pwm set 1 1000 500", "adc 1", "gpio mode 1 out"):
        s.cmd(command, "resource busy")
    s.cmd("board cap down", "Simulated cap down")
    s.until("io", r"cap=true .*cap_events=1")
    s.cmd("io", "page=clock", "cap_events=1")
    s.cmd("board cap up", "Simulated cap up")
    s.until("io", "cap=false")
    s.cmd("io pa1 off", "pa1=off")
    s.cmd("pwm set 1 1000 500", "50.0% duty")
    s.cmd("io pa1 touch", "Busy")
    s.cmd("pwm off 1", "disabled")
    s.cmd("io pa1 pot", "pa1=pot")
    s.cmd("board ir 43", "Simulated ir 43")
    s.until("io", "page=overview")
    s.cmd("io ir learn prev", "learning=Some(Prev)")
    s.cmd("board ir 99", "Simulated ir 99")
    s.until("io", "learning=None")
    s.cmd("io", "page=overview")
    s.cmd("board ir 99", "Simulated ir 99")
    s.until("io", "page=clock")
    s.cmd("io ir reset", "learning=None")
    s.cmd("rtc set 2025-02-29 01:23:45", "rtc error=InvalidChannel")
    s.cmd("rtc set 2028-02-28 23:59:58", "source=SOFTWARE")
    s.cmd("rtc alarm 00:00", "enabled=on")
    s.until("io", "alarm_ringing=true")
    s.cmd("rtc", "time=2028-02-29 00:00")
    s.until("panel", "led=on beep=on")
    tap(120, 235)  # first tap dismisses an alert without changing the alarm
    s.until("io", "alarm_ringing=false")
    s.cmd("rtc", "enabled=on")
    tap(120, 235)
    tap(170, 181)
    tap(430, 181)
    s.cmd("rtc", "alarm=01:01:00 enabled=off")
    s.cmd("rtc alarm clear", "alarm=unset")
    tap(240, 66)
    s.cmd("io", "page=edit")
    s.cmd("board touch rail 390", "Simulated touch rail")
    time.sleep(0.55)
    s.cmd("board touch up", "Simulated touch up")
    time.sleep(0.08)
    s.cmd("io", "page=edit", "nav_holds=3")
    tap(123, 117)  # 2029, February clamps to 28
    tap(123, 209)  # hour +1
    tap(357, 251)
    s.cmd("rtc", "2029-02-28 01:00")
    tap(240, 66)
    tap(203, 117)
    tap(123, 251)
    s.cmd("rtc", "2029-02-28 01:00")
    # Recalibration exercises the other pair of EEPROM slots. The saved
    # six-axis record must remain valid and its first byte must be unchanged.
    tap(378, 232)
    s.until("io", r"cal=Some\(0\)")
    s.cmd("board touch rail 230", "Simulated touch rail")
    time.sleep(0.55)
    s.cmd("board touch up", "Simulated touch up")
    time.sleep(0.08)
    s.cmd("io", "page=clock", "cal=Some(0)", "nav_holds=3")
    for i, (x, y) in enumerate(((30, 30), (450, 30), (450, 290), (30, 290))):
        tap(x, y)
        if i < 3:
            s.until("io", rf"cal=Some\({i+1}\)")
    s.until("io", "touch=eeprom")
    s.cmd("board eeprom 64", "24C02[64]=0x54")
    s.cmd("board eeprom 128", "24C02[128]=0x4D")
    s.cmd("sensors cal", "accel=ready")
    tap(72, 300)
    s.cmd("io", "page=overview")
    s.cmd("io mode pattern", "mode=pattern")
    s.cmd("io brightness 58", "brightness=58")


def exercise_core_board(s, banner, devices, demo):
    check("STM32F103ZET6" in banner and "QEMU lm3s6965evb" in banner, banner)
    gd = demo or s.plan.panel or s.plan.filesystem == "flash"
    model, jedec = ("GD25Q128", "C84018") if gd else ("W25Q128", "EF4018")
    check("24C02 ACK at 0x50" in banner and f"{model} JEDEC={jedec}" in banner, banner)
    check(model in devices, devices)
    check("flash0" in devices and "wifi0" not in devices and "ble0" not in devices, devices)
    parts = s.cmd("parts", "NOR 16777216B sector=4096B", "config=off ota=off")
    check(("files=0xffe000,0xfff000" in parts) == (s.plan.filesystem == "flash"), parts)
    s.cmd(
        "board",
        "LED0(PB5)=" + ("panel" if s.plan.panel else "blink" if demo else "on"),
        "LED1(PE5)=off",
        "KEY0(PE4)=up",
        "WK_UP(PA0)=up",
    )
    s.cmd("board led1 on", "LED1(PE5)=on")
    if s.plan.panel:
        exercise_panel(s)
        for pin in (8, 24, 25, *range(32, 40), 66, 67, 88):  # panel, IR, matrix and bar
            s.cmd(f"gpio mode {pin} out", "resource busy")
    else:
        s.cmd("board key0 down", "KEY0(PE4)=down", "WK_UP(PA0)=up")
        s.cmd("board wk_up down", "KEY0(PE4)=down", "WK_UP(PA0)=down")
        s.cmd("board key0 up", "KEY0(PE4)=up", "WK_UP(PA0)=down")
        s.cmd("board wk_up up", "WK_UP(PA0)=up")
        if "tft-display" in s.plan.services:
            s.cmd("board lcd", "TFT 480x320 RGB565", "fx=on")
        else:
            s.cmd("board lcd", "TFT unavailable in QEMU")
    s.cmd("board led1 off", "LED1(PE5)=off")
    s.cmd("board eeprom 255", "24C02[255]=0xFF")
    s.cmd("board eeprom 256", "Usage:")
    if demo or s.plan.panel:
        s.cmd("board sram", "Unsupported", absent=("PASS",))
    # PA0 is also ADC1_IN0/TIM2_CH1. Neither path can reconfigure the key.
    for command in ("pwm set 0 1000 500", "pwm off 0", "adc 0", "adc 8", "adc 9"):
        s.cmd(command, "resource busy")
    for pin in (0, 9, 10, 21, 22, 23, 28, 29, 30, 31, 68, 69):
        s.cmd(f"gpio mode {pin} out", "resource busy")
    # PA11/12 USB, PA13/14 debug, BOOT1, SDIO, LSE, SRAM, LCD and out-of-range.
    for pin in (11, 12, 13, 14, 18, 40, 46, 47, 48, 50, 71, 80, 106, 108, 112):
        s.cmd(f"gpio set {pin} 1", "invalid or reserved")
    for pin in ((86, 102) if s.plan.panel else (66, 86, 102)):  # PF6, PG6, optional PE2
        s.cmd(f"gpio mode {pin} out", "OutputPushPull")
        s.cmd(f"gpio tog {pin}", "toggled => 1")
        s.cmd(f"gpio get {pin}", f"GPIO {pin} == 1")


def exercise_network(s, web, mqtt, ota):
    s.cmd("iot status", "Gienah Node [", "192.168.9.35", "HomeLab-2.4G", "connected=false broker=")
    s.cmd("iot scan", "scan scheduled")
    s.until("iot status", r"APs=3\b")
    s.cmd("sim-iot counts", f"listen80={int(web)}", "MQTT connects=0")
    s.cmd("iot led SOS", "IoT LED mode => SOS")
    if not mqtt:
        s.cmd("iot mqtt 192.168.9.10 1883", "MQTT disabled")
    if web:
        s.cmd(
            "sim-iot web-flow",
            "login=200 pwd=200",
            f"mqtt_cfg={200 if mqtt else 409}",
            "dash=200(",
            "B gzip)",
        )
        s.cmd("iot status", "visits=1 pwd_changed=true")
    if mqtt:
        if not web:
            # Changing station configuration must not start an HTTP listener.
            s.cmd("iot wifi LabNet pass1234", "Wi-Fi association", "********", absent=("pass1234",))
            s.cmd("iot mqtt 192.168.9.10 1883", "broker saved")
        s.until("iot status", r"connected=true broker='192.168.9.10:1883'")
        s.cmd("sim-iot counts", f"listen80={int(web)}", "MQTT connects=1")
        response = s.cmd(
            "sim-iot mqtt-ops",
            "connects=1",
            f"visits={2 if web else 1}",
            "diag=1",
            f"ack={4 if ota else 3}",
            "scan=1",
        )
        check(re.search(r"ota_prog=[1-9]\d*" if ota else r"ota_prog=0\b", response), response)
        s.cmd("iot selftest", "SELF_TEST [PASS]: WiFi=OK,MQTT=OK")
        s.cmd(
            "iot status",
            "LED=BREATHE",
            "APs=3",
            "OTA=REBOOT_PENDING(100%)" if ota else "OTA=DISABLED",
            absent=("OTA=APPLIED",),
        )
    else:
        s.cmd("sim-iot counts", f"listen80={int(web)}", "MQTT connects=0")
        s.cmd("iot status", "connected=false broker=':1883'")
        if web:
            # Use the original authenticated session for AP recovery and retry.
            s.cmd("sim-iot wifi-bad", "Wi-Fi configuration status=200", absent=("bad-pass",))
            s.until("iot status", r"Wi-Fi +: connected=false ip=0.0.0.0")
            s.until("sim-iot counts", r"listen80=[2-9]")
            s.cmd("sim-iot wifi-good", "Wi-Fi configuration status=200", absent=("valid-pass",))
            s.until("iot status", r"connected=true ip=192.168.9.35 ssid='Test LAN'")
            s.until("sim-iot counts", r"listen80=[3-9]")
            exercise_button(s)
        else:
            s.cmd("iot wifi LabNet pass1234", "Wi-Fi association", "********", absent=("pass1234",))
            s.until("iot status", r"connected=true ip=192.168.9.35")
            if ota:
                s.cmd("iot ota http://192.168.9.10:8080/fw.bin 128", "OTA scheduled")
                s.until("iot status", r"OTA=REBOOT_PENDING\(100%\)")
                s.until("sys", "Reset=Simulated reboot requested")
            s.cmd("sim-iot counts", "listen80=0", "MQTT connects=0")


def advance_guest(s, ticks):
    start = s.clock()[0]
    deadline = time.monotonic() + 6
    while s.clock()[0] - start < ticks:
        check(time.monotonic() < deadline, "Guest clock did not advance")


def exercise_button(s):
    # LED changes must not disturb the pull-up on GPIO0. Cross the hold
    # threshold once with the button released and once with it pressed.
    s.cmd("iot led FAST_BLINK", "FAST_BLINK")
    s.cmd("button", "FLASH=up stored_wifi=true")
    s.until("uptime", r"Uptime: (?:[6-9]|[1-9]\d+)\.", timeout=22)
    s.cmd("button", "FLASH=up stored_wifi=true")
    s.cmd("button down", "FLASH=down stored_wifi=true")
    # At least one 50 ms sample must observe a short press and the release.
    advance_guest(s, 100)
    s.cmd("button up", "FLASH=up stored_wifi=true")
    advance_guest(s, 100)
    s.cmd("button down", "FLASH=down stored_wifi=true")
    s.until("button", r"FLASH=down stored_wifi=false", timeout=24)
    s.cmd("sys", "Reset=Power-On")
    s.cmd("button up", "FLASH=up stored_wifi=false")
    s.until("sys", r"Reset=Simulated reboot requested")
    merged = "".join(s.output)
    check(
        merged.count("Cleared stored Wi-Fi credentials") == 1, "Expected a single long-press reset"
    )


def test_plan(plan, image):
    check(not plan.balance, "Use the dedicated balance UART replay test")
    verify(plan, image)
    esp = plan.board == ESP
    demo = "demo" in plan.features
    web, mqtt, ota = plan.web, plan.mqtt, plan.ota
    network = plan.iot
    label = f"{plan.board}/{plan.profile}"
    print(f"[QEMU] Running {label}", flush=True)
    with Session(plan, image) as s:
        if not plan.shell:
            check(web, "A headless test requires a web listener")
            banner = s.read(until=b"[sim] GET /login status=200 complete=true")
            check(banner.count("GienahOS v") == 1 and "gienah>" not in banner, banner)
            check("Setup AP 'ESP8266-IoT-Setup' IP=192.168.4.1" in banner, banner)
            print(f"\n[QEMU E2E] PASS: {label} | complete login page with no shell")
            return 0
        banner = s.read()
        check("GienahOS v" in banner, banner)
        if plan.boot in ("stm32-loader", "xtensa-loader"):
            check("BOOT CONFIRMED A" in banner, banner)
            s.cmd("boot", "active=A", "trial=false")
        identity = f"web={str(web).lower()} mqtt={str(mqtt).lower()} ota={str(ota).lower()}"
        menu = s.cmd("help", "Show available commands", "sys", "parts")
        if plan.panel:
            check("rt-test" not in menu, "panel has no spare capacity for RTOS stress workers")
        s.cmd("sys", "Runtime=rtos", identity, f"fs={str(plan.filesystem != 'off').lower()}")
        s.cmd(
            "sys",
            f"Limits tasks={plan.max_tasks} tick_hz=1000 slice={plan.time_slice_ticks}",
            f"/{plan.max_timers} wait=",
        )
        start = s.clock()
        tasks = s.cmd("ps", "IDLE", "os_shell")
        if plan.panel:
            # Long synchronous UART replies must not preempt a frame. Buttons
            # and SOS timing must still preempt both of those workers.
            priorities = {
                name: int(priority)
                for name, priority in re.findall(
                    r"^\d+\s+(\w+)\s+\w+\s+(\d+)/", tasks, re.MULTILINE
                )
            }
            order = ("panel_keys", "panel_signal", "panel_sense", "panel_io", "tft_anim", "os_shell")
            check(all(name in priorities for name in order), tasks)
            keys, signal, sense, io, screen, shell = (priorities[name] for name in order)
            check(keys > signal > sense == io > screen > shell, tasks)
        for name, enabled in (
            ("sensor_tx", demo),
            ("worker_rx", demo),
            ("led_blinky", demo and not network),
            ("panel_keys", plan.panel),
            ("panel_signal", plan.panel),
            ("panel_sense", plan.panel),
            ("panel_io", plan.panel),
            ("tft_anim", "tft-display" in plan.services),
            ("iot_led_fx", network),
            ("iot_btn_rst", network),
            ("iot_mqtt", mqtt),
            ("iot_net", network and not mqtt),
            ("iot_http", web),
        ):
            check((name in tasks) == enabled, f"unexpected task set for {name}: {tasks}")
        devices = s.cmd("dev", "gpio0", "pwm0", "adc0", "i2c0", "uart0", absent=("UNMOUNTED",))
        check(("disp0" in devices) == ("ssd1306" in plan.drivers), devices)
        check(("net0" in devices) == network, devices)
        if esp:
            s.cmd("parts", "sector=4096", "ota=0x100000+983040")
        elif plan.board == STM32_CORE:
            exercise_core_board(s, banner, devices, demo)
        else:
            s.cmd("parts", "NOR unavailable")
        if plan.board in RISCV64:
            s.cmd("mbox status", absent=("Unknown command", "Usage:"))
            mbox_reply = s.cmd(
                "mbox sim-linux 1 2 305419896",
                absent=("Unknown command", "Usage:"),
            )
            mbox_status = s.cmd("mbox status", absent=("Unknown command", "Usage:"))
            check(
                re.search(r"1234_?5678|305419896", mbox_reply + mbox_status, re.IGNORECASE),
                f"Expected AMP mailbox param 0x12345678 / 305419896 in {mbox_reply!r} / {mbox_status!r}",
            )
        if demo:
            exercise_devices(s, esp, "ssd1306" in plan.drivers, devices)
            s.until("stats", r"heartbeats=[1-9]\d*s, packets=[1-9]\d*, led_toggles=[1-9]")
        elif plan.panel:
            s.cmd("stats", "mode=SLOW", "beep=off", "fx=on", "frames=")
        else:
            s.cmd("stats", "Unknown command")
        if plan.profile == "core":
            for command in ("rt-test", "rt-test late-worker"):
                s.cmd(command, "RT PASS", "mutex=10 flags=2 reaped=5 idle=ok heap=restored",
                      "notify=irq timeout=ok")
            s.cmd("sys timers", "registered=0 active=0 dispatching=0 callbacks=2 missed=0")
            s.cmd("sys periodic", "Periodic tasks=0")
            s.cmd("sys watchdog", "os_shell age_ticks=", "budget_ticks=10000",
                  "Watchdog clients=1 expired=false")
            s.cmd("sys invalid", "Usage: sys [timers|periodic|watchdog]")
        if network:
            exercise_network(s, web, mqtt, ota)
            timings = s.cmd("sys periodic", "iot_led_fx runs=", "iot_btn_rst runs=")
            check(("iot_http runs=" in timings) == web, timings)
            check("iot_mqtt runs=" not in timings and "iot_net runs=" not in timings, timings)
        else:
            s.cmd("iot status", "Unknown command")
        if plan.filesystem != "off":
            exercise_files(s, plan.filesystem == "flash")
        else:
            s.cmd("fs info", "Unknown command")
        s.cmd("gpio set 13 1 " + "x" * 140, "command discarded", absent=("GPIO 13 <=",))
        s.cmd("free", f"/ {plan.heap_bytes} B", "stacks: static=", "failed=0")
        if plan.watchdog:
            s.until("sys", r"Watchdog enabled=true clients=[1-9]\d* feeds=[1-9]\d* expired=false")
        else:
            s.cmd("sys", "Watchdog enabled=false")
        end = s.clock()
        check(all(after > before for before, after in zip(start, end)), "Scheduler stalled")
        task_rows = s.cmd("ps")
        margins = re.findall(
            r"\b(\w+)\s+(?:Ready|Running|Blocked|Suspend|Term)\s+\d+/\s*\d+\s+\d+\s+(\d+)/(\d+) B",
            task_rows,
        )
        check(
            len(margins) == plan.task_slots_needed - int(plan.rollback), f"Task count: {task_rows}"
        )
        actual_stacks = {name: int(size) for name, _, size in margins}
        check(
            actual_stacks == plan.task_stacks,
            f"Stack allocation differs from build plan: {actual_stacks} vs {plan.task_stacks}",
        )
        check(all(int(free) >= 128 for _, free, _ in margins), f"Low task stack: {margins}")
    print(
        f"[QEMU E2E] PASS: {label} | {s.count} commands | minimum free stack {min(int(n) for _, n, _ in margins)} B"
    )
    return s.count


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "targets",
        nargs="*",
        help="xtensa, arm (BluePill), stm32-core, balance, riscv64 or all by default",
    )
    parser.add_argument(
        "--reuse", action="store_true", help="Verify and run previous profile builds"
    )
    args = parser.parse_args()
    if args.targets:
        targets = args.targets
    else:
        targets = [
            target
            for target in MATRIX
            if target != "riscv64" or shutil.which("qemu-system-riscv64") is not None
        ]
        if "riscv64" not in targets:
            print("[QEMU] SKIP riscv64: qemu-system-riscv64 not found in PATH", flush=True)
    if any(target not in MATRIX for target in targets):
        parser.error("Expected targets: " + ", ".join(MATRIX))
    total = count = 0
    for target in targets:
        board, profiles = MATRIX[target]
        for name in profiles:
            plan = load(name, board, True)
            if args.reuse:
                folder = OUTPUT / plan.board / plan.profile / "qemu" / plan.boot
                image = folder / startup_file(plan)
            else:
                image = build(plan)
            if plan.balance:
                run_balance_test(plan, image)
            else:
                total += test_plan(plan, image)
            count += 1
    print(f"[QEMU] PASS {count} firmware combinations, {total} shell transactions")


if __name__ == "__main__":
    try:
        main()
    except (
        AssertionError,
        OSError,
        ValueError,
        RuntimeError,
        subprocess.CalledProcessError,
    ) as exc:
        sys.exit(f"[QEMU] FAILED: {exc}")
