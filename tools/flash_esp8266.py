#!/usr/bin/env python3
"""
Zero-Install ESP8266 NodeMCU Hardware Flasher & 115200 UART Shell Monitor for GienahOS.

Automatically discovers:
  1. `esptool.py` & `pyserial` (from PATH or local `~/Library/Arduino15/packages/esp8266/.../tools/`)
  2. Connected NodeMCU USB-Serial ports (`/dev/cu.SLAB_USBtoUART*`, `/dev/cu.wchusbserial*`, `/dev/cu.usbserial*`, etc.)

Safely flashes `0x00000` (`DIO`, `40MHz`, `4MB`) WITHOUT touching ESP8266 RF calibration & saved Wi-Fi
sectors (`0x3FB000 .. 0x3FFFFF`) or A/B persistent `DeviceConfig` sectors (`0x3F9000 .. 0x3FAFFF`)!
"""

import argparse
import glob
import os
import shutil
import subprocess
import sys

IGNORED_PORT_SUBSTRINGS = (
    "Bluetooth",
    "debug-console",
    "wlan-debug",
    "Beats",
    "AirPods",
    "iPhone",
    "iPad",
)


def discover_arduino_esp8266_tools():
    home = os.path.expanduser("~")
    patterns = [
        os.path.join(home, "Library/Arduino15/packages/esp8266/hardware/esp8266/*/tools"),
        os.path.join(home, ".arduino15/packages/esp8266/hardware/esp8266/*/tools"),
    ]
    for pat in patterns:
        matches = sorted(glob.glob(pat), reverse=True)
        for tools_dir in matches:
            esptool_py = os.path.join(tools_dir, "esptool", "esptool.py")
            pyserial_dir = os.path.join(tools_dir, "pyserial")
            if os.path.isfile(esptool_py) and os.path.isdir(pyserial_dir):
                return esptool_py, pyserial_dir
    return None, None


def build_tool_env(pyserial_dir):
    env = os.environ.copy()
    if pyserial_dir:
        prev = env.get("PYTHONPATH", "")
        env["PYTHONPATH"] = f"{pyserial_dir}:{prev}" if prev else pyserial_dir
    return env


def resolve_esptool():
    for bin_name in ("esptool.py", "esptool"):
        found = shutil.which(bin_name)
        if found:
            return [found], os.environ.copy(), None
    esptool_py, pyserial_dir = discover_arduino_esp8266_tools()
    if esptool_py:
        return [sys.executable, esptool_py], build_tool_env(pyserial_dir), pyserial_dir
    raise RuntimeError(
        "Could not find `esptool.py` in PATH or `~/Library/Arduino15/packages/esp8266`. "
        "Install with `brew install esptool` or `pip install esptool pyserial`."
    )


def detect_usb_serial_ports():
    candidates = []
    for pat in ("/dev/cu.*", "/dev/ttyUSB*", "/dev/ttyACM*"):
        for path in sorted(glob.glob(pat)):
            base = os.path.basename(path)
            if any(ign.lower() in base.lower() for ign in IGNORED_PORT_SUBSTRINGS):
                continue
            candidates.append(path)
    # Prioritize classic ESP8266 NodeMCU USB-UART bridge chips (CP210x / CH340 / FTDI)
    def score(p):
        b = os.path.basename(p).lower()
        if "slab_usbtouart" in b or "wchusbserial" in b or "usbserial" in b:
            return 0
        if "usbmodem" in b or "ttyusb" in b:
            return 1
        return 2

    return sorted(candidates, key=score)


def select_port(requested: str) -> str:
    if requested and requested != "auto":
        if not os.path.exists(requested):
            ports = detect_usb_serial_ports()
            hint = f" Detected USB ports: {ports}" if ports else " No USB-UART board detected on `/dev/cu.*`."
            raise RuntimeError(f"Serial port '{requested}' does not exist.{hint}")
        return requested

    ports = detect_usb_serial_ports()
    if not ports:
        raise RuntimeError(
            "No ESP8266 USB-Serial port detected!\n"
            "  1. Plug your NodeMCU ESP8266 into Mac using a data-capable Micro-USB/USB-C cable.\n"
            "  2. Run `make probe-esp8266` to verify `/dev/cu.SLAB_USBtoUART` or `/dev/cu.wchusbserial*` appears.\n"
            "  3. Run `make flash-monitor-esp8266` (or `make flash-esp8266 PORT=/dev/cu.xxx`)."
        )
    return ports[0]


def cmd_probe() -> int:
    esptool_cmd, env, pyserial_dir = resolve_esptool()
    ver = subprocess.check_output(esptool_cmd + ["version"], env=env, text=True).strip().splitlines()[0]
    ports = detect_usb_serial_ports()
    print(f"[GienahOS Flasher] esptool  : {ver} ({' '.join(esptool_cmd)})")
    print(f"[GienahOS Flasher] pyserial : {pyserial_dir or 'system python environment'}")
    if ports:
        print(f"[GienahOS Flasher] USB ports: {', '.join(ports)} (auto-selected: {ports[0]})")
    else:
        print("[GienahOS Flasher] USB ports: <none plugged in currently — plug in NodeMCU when ready>")
    return 0


def launch_monitor(port: str, baud: int, env: dict) -> int:
    print(f"\n[GienahOS Monitor] Opening {port} @ {baud} 8N1 (press Ctrl+] to exit)...\n")
    return subprocess.call(
        [sys.executable, "-m", "serial.tools.miniterm", port, str(baud), "--dtr", "0", "--rts", "0", "--raw"],
        env=env,
    )


def release_lingering_miniterm(port: str) -> None:
    """Automatically release any previous `serial.tools.miniterm` holding `port` before flashing."""
    try:
        out = subprocess.check_output(["pgrep", "-fl", "serial.tools.miniterm"], text=True)
    except Exception:
        return
    base = os.path.basename(port)
    for line in out.splitlines():
        if port in line or base in line:
            parts = line.strip().split(None, 1)
            if parts and parts[0].isdigit():
                pid = int(parts[0])
                print(f"[GienahOS Flasher] Releasing open serial monitor (PID {pid}) on {port}...")
                try:
                    os.kill(pid, 15)
                except OSError:
                    pass


def cmd_flash(args) -> int:
    if not os.path.isfile(args.binary):
        raise RuntimeError(f"Firmware binary not found: {args.binary} (run `make image-esp8266` first)")
    esptool_cmd, env, _ = resolve_esptool()
    port = select_port(args.port)
    release_lingering_miniterm(port)
    size_kb = os.path.getsize(args.binary) / 1024.0
    print(
        f"[GienahOS Flasher] Flashing {args.binary} ({size_kb:.1f} KiB) -> {port} @ {args.baud} baud "
        "(preserving 0x3F9000 DeviceConfig & 0x3FB000 RF_CAL)..."
    )
    flash_cmd = esptool_cmd + [
        "--chip",
        "esp8266",
        "--port",
        port,
        "--baud",
        str(args.baud),
        "--before",
        "default_reset",
        "--after",
        "hard_reset",
        "write_flash",
        "-fm",
        args.flash_mode,
        "-ff",
        args.flash_freq,
        "-fs",
        args.flash_size,
        "0x00000",
        args.binary,
    ]
    rc = subprocess.call(flash_cmd, env=env)
    if rc != 0:
        return rc
    print(f"[GienahOS Flasher] SUCCESS! Firmware booted on {port}.")
    if args.monitor:
        return launch_monitor(port, args.monitor_baud, env)
    return 0


def cmd_monitor(args) -> int:
    _, env, _ = resolve_esptool()
    port = select_port(args.port)
    return launch_monitor(port, args.baud, env)


def main() -> int:
    parser = argparse.ArgumentParser(description="GienahOS ESP8266 Auto-Detecting Flasher & Monitor")
    sub = parser.add_subparsers(dest="subcmd", required=True)

    sub.add_parser("probe", help="Verify local esptool/pyserial & list connected USB serial ports")

    p_flash = sub.add_parser("flash", help="Flash GienahOS .bin image to ESP8266")
    p_flash.add_argument("binary", help="Path to gienah-board-esp8266.bin")
    p_flash.add_argument("--port", default="auto", help="Serial port or 'auto' (default)")
    p_flash.add_argument("--baud", type=int, default=460800)
    p_flash.add_argument("--flash-mode", default="dio", choices=("qio", "qout", "dio", "dout"))
    p_flash.add_argument("--flash-freq", default="40m", choices=("40m", "26m", "20m", "80m"))
    p_flash.add_argument("--flash-size", default="4MB")
    p_flash.add_argument("--monitor", action="store_true", help="Attach 115200 serial monitor after flash")
    p_flash.add_argument("--monitor-baud", type=int, default=115200)

    p_mon = sub.add_parser("monitor", help="Open interactive 115200 UART Shell monitor")
    p_mon.add_argument("--port", default="auto", help="Serial port or 'auto' (default)")
    p_mon.add_argument("--baud", type=int, default=115200)

    args = parser.parse_args()
    try:
        if args.subcmd == "probe":
            return cmd_probe()
        if args.subcmd == "flash":
            return cmd_flash(args)
        if args.subcmd == "monitor":
            return cmd_monitor(args)
    except RuntimeError as err:
        print(f"[GienahOS Flasher] ERROR: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
