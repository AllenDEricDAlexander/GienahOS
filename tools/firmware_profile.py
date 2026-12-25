"""Resolve fixed-capacity MCU profiles to board features before invoking Cargo."""

from __future__ import annotations

import re
import tomllib
from dataclasses import asdict, dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ESP = "esp8266-nodemcu"
SDK = "esp8266-onboard-wifi"
ARM = "stm32-bluepill"
BOARDS = (ESP, SDK, ARM)
SCHEMA = {
    "board": {"name"},
    "bootloader": {"enabled", "rollback"},
    "kernel": {"max_tasks", "max_timers", "time_slice_ticks", "tick_hz", "heap_bytes"},
    "os": {"filesystem", "watchdog", "demo"},
    "drivers": {"enabled"},
    "services": {"enabled"},
}
PROFILES = {p.stem: p for p in sorted((ROOT / "firmware").glob("*/profiles/*.toml"))}


@dataclass(frozen=True)
class Plan:
    board: str
    profile: str
    qemu: bool
    boot: str
    rollback: bool
    runtime: str
    filesystem: str
    watchdog: bool
    services: tuple[str, ...]
    drivers: tuple[str, ...]
    features: tuple[str, ...]
    max_tasks: int
    max_timers: int
    time_slice_ticks: int
    heap_bytes: int
    task_slots_needed: int
    task_stacks: dict[str, int]
    heap_min_bytes: int

    def limits(self):
        return {
            f"GIENAH_{key.upper()}": str(getattr(self, key))
            for key in ("max_tasks", "max_timers", "time_slice_ticks", "heap_bytes")
        }

    def manifest(self):
        return asdict(self)


def named_set(section, allowed):
    values = section.get("enabled", [])
    if not isinstance(values, list) or any(
        not isinstance(v, str) or v not in allowed for v in values
    ):
        raise ValueError(f"Expected an array from {sorted(allowed)}, got {values!r}")
    if len(values) != len(set(values)):
        raise ValueError(f"Duplicate selection in {values!r}")
    return set(values)


def resolve(data, board, name, qemu=False):
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,63}", name):
        raise ValueError("Profile file name must be a simple identifier")
    for key, section in data.items():
        if key not in SCHEMA or not isinstance(section, dict):
            raise ValueError(f"Unknown or invalid section {key!r}")
        extra = section.keys() - SCHEMA[key]
        if extra:
            raise ValueError(f"Unknown keys in [{key}]: {sorted(extra)}")
    declared = data.get("board", {}).get("name")
    if declared is not None and declared not in BOARDS:
        raise ValueError(f"Unsupported board {declared!r}")
    if board and declared and board != declared:
        raise ValueError(f"{name} targets {declared}, not {board}")
    board = board or declared or ESP
    if board not in BOARDS:
        raise ValueError(f"Unsupported board {board!r}")
    native, sdk, arm = board == ESP, board == SDK, board == ARM
    if sdk and qemu:
        raise ValueError("QEMU LX106 does not emulate the NONOS Wi-Fi SDK. Use esp8266-nodemcu.")

    def flag(section, key, default):
        value = data.get(section, {}).get(key, default)
        if type(value) is not bool:
            raise ValueError(f"{section}.{key} must be a boolean")
        return value

    def limit(key, default, low, high):
        value = data.get("kernel", {}).get(key, default)
        if type(value) is not int or not low <= value <= high:
            raise ValueError(f"kernel.{key} must be an integer in {low}..{high}")
        return value

    services = named_set(data.get("services", {}), {"shell", "web", "mqtt", "ota"})
    drivers = named_set(data.get("drivers", {}), {"ssd1306", "esp-at", "hspi"})
    net = bool(services & {"mqtt", "web", "ota"})
    secondary = flag("bootloader", "enabled", True)
    rollback = flag("bootloader", "rollback", False)
    demo = flag("os", "demo", False)
    watchdog = flag("os", "watchdog", True)
    files = data.get("os", {}).get("filesystem", "off")
    if files not in ("off", "ram", "flash"):
        raise ValueError("os.filesystem must be off, ram or flash")
    if not services and not demo:
        raise ValueError("Select an application service or demo workload")
    if demo and ("shell" not in services or sdk):
        raise ValueError("The RTOS demo requires shell and a native scheduler")
    if sdk and not secondary:
        raise ValueError("The SDK image requires eboot")
    if sdk and not watchdog:
        raise ValueError("The vendor SDK owns its watchdog")
    if arm and (net or files == "flash"):
        raise ValueError("This BluePill BSP has no network backend or external NOR")
    if not native and drivers & {"esp-at", "hspi"}:
        raise ValueError("This board does not route ESP-AT or HSPI")
    if native and net:
        drivers.add("esp-at")
    if native and "esp-at" in drivers and "hspi" in drivers:
        raise ValueError("ESP-AT and HSPI both reserve GPIO12 and GPIO14")
    if native and qemu and ("hspi" in drivers or ("esp-at" in drivers and not net)):
        raise ValueError("The virtual AT modem requires IoT services. HSPI is physical-only.")
    if rollback and not (qemu and secondary):
        raise ValueError("Dual-slot rollback requires a QEMU bootloader")
    if rollback and "ota" in services:
        raise ValueError("The emulated second-stage slots cannot consume eboot OTA packages")
    if "ota" in services and not secondary:
        raise ValueError("OTA requires an eboot image, direct ROM boot cannot apply it")
    if "ota" in services and not services & {"shell", "mqtt"}:
        raise ValueError("OTA needs a command source (shell or mqtt)")
    if "mqtt" in services and not sdk and not services & {"shell", "web"}:
        raise ValueError("Select shell or web to configure the MQTT broker")

    features = set(services)
    if drivers & {"ssd1306"}:
        features.add("ext-oled")
    if "hspi" in drivers:
        features.add("onboard-hspi")
    if "esp-at" in drivers:
        features.add("ext-at-net")
    if demo:
        features.add("demo")
    if watchdog and not sdk:
        features.add("watchdog")
    if files != "off":
        features.add("fs" if files == "ram" else "flash-fs")
    if (arm and secondary) or rollback:
        features.add("bootloader")
    if qemu:
        features.add("qemu")

    # Match the board stack declarations. Dynamic stacks already live in
    # the kernel heap. The idle stack and trial-check stack are static.
    task_stacks = {}
    if not sdk:
        task_stacks["IDLE"] = 1024
        if "shell" in services:
            task_stacks["os_shell"] = 2304 if arm else 3328
        if demo:
            task_stacks.update(worker_rx=1152 if arm else 1408, sensor_tx=768)
            if not net:
                task_stacks["led_blinky"] = 768
        if net:
            task_stacks.update(iot_led_fx=1280, iot_btn_rst=2048)
            if "web" in services:
                task_stacks["iot_http"] = 3808
            name_net = "iot_mqtt" if "mqtt" in services else "iot_net"
            task_stacks[name_net] = (
                4608 if "ota" in services else 3072 if "mqtt" in services else 2304
            )
    needed = len(task_stacks) + int(rollback)
    dynamic = [size for task, size in task_stacks.items() if task != "IDLE"]
    reserved = sum(dynamic) + 64 * len(dynamic)
    max_tasks = limit("max_tasks", 12, 4, 32)
    max_timers = limit("max_timers", 4, 1, 32)
    period = limit("time_slice_ticks", 5, 1, 1000)
    limit("tick_hz", 1000, 1000, 1000)
    heap = limit("heap_bytes", 1024 if sdk else 6144 if arm else 20480, 1024, 65536)
    if heap % 16:
        raise ValueError("heap_bytes must be 16-byte aligned")
    if needed > max_tasks:
        raise ValueError(f"{needed} task slots needed, max_tasks={max_tasks}")
    # Leave at least one eighth free after all task creation. Round the
    # smallest acceptable heap up to the same 16-byte alignment as the allocator.
    minimum = max(1024, ((reserved * 8 + 7 * 16 - 1) // (7 * 16)) * 16)
    if heap < minimum:
        raise ValueError(f"Stack and allocator budget requires >= {minimum} heap bytes, got {heap}")
    if arm:
        boot = "stm32-loader" if secondary else "direct"
    elif qemu:
        boot = "xtensa-loader" if rollback else "qemu-elf"
    else:
        boot = "eboot" if secondary else "direct"
    return Plan(
        board,
        name,
        qemu,
        boot,
        rollback,
        "sdk" if sdk else "rtos",
        files,
        watchdog,
        tuple(sorted(services)),
        tuple(sorted(drivers)),
        tuple(sorted(features)),
        max_tasks,
        max_timers,
        period,
        heap,
        needed,
        task_stacks,
        minimum,
    )


def load(profile, board=None, qemu=False):
    path = PROFILES.get(profile, Path(profile))
    if not path.is_file() or path.suffix != ".toml":
        raise ValueError(f"Unknown profile {profile!r}. Available: {', '.join(PROFILES)}")
    with path.open("rb") as stream:
        return resolve(tomllib.load(stream), board, path.stem, qemu)
