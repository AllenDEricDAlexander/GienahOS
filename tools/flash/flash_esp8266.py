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
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

ROOT_DIR = str(ROOT)
DEFAULT_DOTENV = os.path.join(ROOT_DIR, ".env")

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


def parse_dotenv(dotenv_path: str) -> dict:
    vals = {}
    if not dotenv_path or not os.path.isfile(dotenv_path):
        return vals
    with open(dotenv_path, "r", encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip()
            if len(v) >= 2 and ((v[0] == '"' and v[-1] == '"') or (v[0] == "'" and v[-1] == "'")):
                v = v[1:-1]
            vals[k] = v
    return vals


def detect_host_lan_ip() -> str:
    for iface in ("en0", "en1"):
        try:
            ip = subprocess.check_output(
                ["ipconfig", "getifaddr", iface], text=True, stderr=subprocess.DEVNULL
            ).strip()
            if ip and not ip.startswith("127."):
                return ip
        except Exception:
            pass
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            s.connect(("223.5.5.5", 53))
            ip = s.getsockname()[0]
            if ip and not ip.startswith("127."):
                return ip
    except Exception:
        pass
    return ""


def tcp_reachable(host: str, port: int, timeout: float = 0.2) -> bool:
    try:
        with socket.create_connection((host, port), timeout=timeout):
            return True
    except OSError:
        return False


def resolve_dotenv_provisioning(dotenv_path: str, server_ip_override: str = ""):
    dotenv = parse_dotenv(dotenv_path)
    wifi_ssid = (
        dotenv.get("WIFI-NAME")
        or dotenv.get("WIFI_NAME")
        or dotenv.get("WIFI_SSID")
        or ""
    )
    wifi_pwd = (
        dotenv.get("WIFI-PWD")
        or dotenv.get("WIFI_PWD")
        or dotenv.get("WIFI_PASS")
        or ""
    )
    raw_server = (
        server_ip_override
        or dotenv.get("SERVER-IP")
        or dotenv.get("SERVER_IP")
        or dotenv.get("MQTT-HOST")
        or dotenv.get("MQTT_HOST")
        or ""
    ).strip()
    port_str = (
        dotenv.get("SERVER-PORT")
        or dotenv.get("SERVER_PORT")
        or dotenv.get("MQTT-PORT")
        or dotenv.get("MQTT_PORT")
        or "1883"
    ).strip()
    try:
        mqtt_port = int(port_str)
    except ValueError:
        mqtt_port = 1883

    host_ip = detect_host_lan_ip()
    if raw_server.lower() == "auto":
        server_ip = host_ip
        if server_ip:
            print(f"[GienahOS Provision] Auto-detected host LAN IP: {server_ip}")
    elif not raw_server and host_ip and tcp_reachable("127.0.0.1", mqtt_port):
        server_ip = host_ip
        print(
            f"[GienahOS Provision] Local port {mqtt_port} is listening; auto-selected host LAN IP {server_ip}"
        )
    else:
        server_ip = raw_server
        if (
            server_ip
            and host_ip
            and server_ip != host_ip
            and tcp_reachable("127.0.0.1", mqtt_port)
            and not tcp_reachable(server_ip, mqtt_port)
        ):
            print(
                f"[GienahOS Provision] Notice: '{server_ip}:{mqtt_port}' in .env is unreachable while this "
                f"Mac is listening on {host_ip}:{mqtt_port} -> using current host IP {host_ip} "
                "(tip: set `SERVER-IP=auto` in .env to always track dynamic IP)."
            )
            server_ip = host_ip

    return wifi_ssid, wifi_pwd, server_ip, mqtt_port


def run_serial_provisioning(
    port: str,
    tool_env: dict,
    wifi_ssid: str,
    wifi_pwd: str,
    server_ip: str,
    mqtt_port: int,
    wait_boot: bool = False,
) -> bool:
    if not wifi_ssid and not server_ip:
        return True
    code = r"""
import serial, sys, time

port, ssid, pwd, host, mport, wait_boot = sys.argv[1:7]
s = serial.Serial()
s.port = port
s.baudrate = 115200
s.timeout = 0.15
s.dtr = False
s.rts = False
s.open()

def read_until_prompt(deadline_sec):
    t0 = time.time()
    buf = bytearray()
    while time.time() - t0 < deadline_sec:
        chunk = s.read(512)
        if chunk:
            buf.extend(chunk)
            if b"gienah>" in buf:
                break
    return buf.decode("utf-8", errors="replace")

if wait_boot == "1":
    time.sleep(0.9)
_ = read_until_prompt(2.0)
s.write(b"\r\n")
s.flush()
prompt_out = read_until_prompt(1.5)
if "gienah>" not in prompt_out:
    s.close()
    sys.exit(2)

if ssid:
    cmd = f"iot wifi {ssid} {pwd}\r\n"
    s.write(cmd.encode("utf-8"))
    s.flush()
    resp = read_until_prompt(2.5)
    for line in resp.splitlines():
        if "IoT Wi-Fi" in line or "Usage:" in line or "busy" in line:
            print(f"[GienahOS Provision] {line.strip()}")

if host:
    cmd = f"iot mqtt {host} {mport}\r\n"
    s.write(cmd.encode("utf-8"))
    s.flush()
    resp = read_until_prompt(2.0)
    for line in resp.splitlines():
        if "IoT MQTT" in line or "Invalid" in line or "Failed" in line or "disabled" in line:
            print(f"[GienahOS Provision] {line.strip()}")

s.close()
"""
    rc = subprocess.call(
        [
            sys.executable,
            "-c",
            code,
            port,
            wifi_ssid,
            wifi_pwd,
            server_ip,
            str(mqtt_port),
            "1" if wait_boot else "0",
        ],
        env=tool_env,
    )
    if rc == 2:
        print(
            "[GienahOS Provision] Skipped UART .env sync (current firmware profile has no interactive `gienah>` shell)."
        )
        return False
    return rc == 0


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
    if not args.no_provision and os.path.isfile(args.env_file):
        ssid, pwd, srv_ip, mport = resolve_dotenv_provisioning(args.env_file, args.server_ip)
        if ssid or srv_ip:
            run_serial_provisioning(port, env, ssid, pwd, srv_ip, mport, wait_boot=True)
    if args.monitor:
        return launch_monitor(port, args.monitor_baud, env)
    return 0


def cmd_provision(args) -> int:
    _, env, _ = resolve_esptool()
    port = select_port(args.port)
    release_lingering_miniterm(port)
    ssid, pwd, srv_ip, mport = resolve_dotenv_provisioning(args.env_file, args.server_ip)
    if not ssid and not srv_ip:
        raise RuntimeError(
            f"No WIFI-NAME or SERVER-IP found in {args.env_file} (or pass --server-ip <ip|auto>)."
        )
    ok = run_serial_provisioning(port, env, ssid, pwd, srv_ip, mport, wait_boot=False)
    return 0 if ok else 1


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
    p_flash.add_argument("--env-file", default=DEFAULT_DOTENV, help="Path to .env for post-flash UART sync")
    p_flash.add_argument("--server-ip", default="", help="Override SERVER-IP (or 'auto' for host LAN IP)")
    p_flash.add_argument("--no-provision", action="store_true", help="Skip post-flash .env UART provisioning")
    p_flash.add_argument("--monitor", action="store_true", help="Attach 115200 serial monitor after flash")
    p_flash.add_argument("--monitor-baud", type=int, default=115200)

    p_prov = sub.add_parser("provision", help="Sync WIFI-NAME / WIFI-PWD / SERVER-IP from .env to board Flash via UART")
    p_prov.add_argument("--port", default="auto", help="Serial port or 'auto' (default)")
    p_prov.add_argument("--env-file", default=DEFAULT_DOTENV, help="Path to .env file")
    p_prov.add_argument("--server-ip", default="", help="Override SERVER-IP (or 'auto' for host LAN IP)")

    p_mon = sub.add_parser("monitor", help="Open interactive 115200 UART Shell monitor")
    p_mon.add_argument("--port", default="auto", help="Serial port or 'auto' (default)")
    p_mon.add_argument("--baud", type=int, default=115200)

    args = parser.parse_args()
    try:
        if args.subcmd == "probe":
            return cmd_probe()
        if args.subcmd == "flash":
            return cmd_flash(args)
        if args.subcmd == "provision":
            return cmd_provision(args)
        if args.subcmd == "monitor":
            return cmd_monitor(args)
    except RuntimeError as err:
        print(f"[GienahOS Flasher] ERROR: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
