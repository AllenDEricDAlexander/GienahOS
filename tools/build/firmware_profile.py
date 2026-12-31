"""Resolve fixed-capacity MCU profiles to board features before invoking Cargo."""

from __future__ import annotations

import re
import tomllib
from dataclasses import asdict, dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ESP = "esp8266-nodemcu"
SDK = "esp8266-onboard-wifi"
ARM = "stm32-bluepill"
STM32_CORE = "stm32f103-core"
YB_BST01 = "stm32-yb-bst01"
HUASHAN_PI = "cv1812h-huashan-pi"
BOARD_RELPATHS = {
    ESP: Path("embedded/boards/esp8266/nodemcu"),
    SDK: Path("embedded/boards/esp8266/onboard-wifi"),
    ARM: Path("embedded/boards/stm32/bluepill"),
    STM32_CORE: Path("embedded/boards/stm32/f103-core"),
    YB_BST01: Path("embedded/boards/stm32/yb-bst01"),
    HUASHAN_PI: Path("embedded/boards/riscv64/huashan-pi"),
}
BOARD_DIRS = {k: ROOT / v for k, v in BOARD_RELPATHS.items()}


def board_dir(board: str) -> Path:
    return BOARD_DIRS[board]
STM32 = {ARM: "stm32f103c8", STM32_CORE: "stm32f103ze", YB_BST01: "stm32f103c8"}
STM32_PACKAGES = {
    ARM: "gienah-board-stm32f103",
    STM32_CORE: "gienah-board-stm32f103-core",
    YB_BST01: "gienah-board-stm32-yb-bst01",
}
RISCV64 = {HUASHAN_PI: "cv1812h"}
RISCV64_PACKAGES = {HUASHAN_PI: "gienah-board-huashan-pi"}
BOARDS = (ESP, SDK, *STM32, *RISCV64)
GIENAH_NODE = "gienah-node"
GIENAH_PANEL = "gienah-panel"
GIENAH_BALANCE = "gienah-balance"
PANEL_SERVICES = {"shell", "led-effect", "tft-display"}
IOT_BASE_SERVICES = {"led-effect", "wifi-scan"}
IOT_SERVICES = IOT_BASE_SERVICES | {"http-server", "mqtt-client", "ota"}
SERVICES = IOT_SERVICES | {"shell", "tft-display", "panel-link"}
LEGACY_SERVICES = {"web": "http-server", "mqtt": "mqtt-client"}
SCHEMA = {
    "board": {"name"},
    "bootloader": {"enabled", "rollback", "qemu_enabled"},
    "kernel": {"max_tasks", "max_timers", "time_slice_ticks", "tick_hz", "heap_bytes", "qemu_heap_bytes"},
    "os": {"filesystem", "watchdog", "demo"},
    "drivers": {"enabled"},
    "app": {"name"},
    "services": {"enabled"},
}
PROFILES = {p.stem: p for p in sorted((ROOT / "embedded/firmware").glob("*/profiles/*.toml"))}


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
    app: str | None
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

    @property
    def iot(self):
        return self.app == GIENAH_NODE

    @property
    def panel(self):
        return self.app == GIENAH_PANEL

    @property
    def balance(self):
        return self.app == GIENAH_BALANCE

    @property
    def web(self):
        return "http-server" in self.services

    @property
    def mqtt(self):
        return "mqtt-client" in self.services

    @property
    def shell(self):
        return "shell" in self.services

    @property
    def ota(self):
        return "ota" in self.services

    @property
    def paired(self):
        return "panel-link" in self.services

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


def resolve_workloads(data):
    if "app" in data:
        app = data["app"].get("name")
        if app not in (GIENAH_NODE, GIENAH_PANEL, GIENAH_BALANCE):
            raise ValueError(f"Unsupported app.name {app!r}")
        services = named_set(data.get("services", {}), SERVICES)
    else:
        # Released profiles selected IoT through the old web/mqtt/ota names.
        services = named_set(data.get("services", {}), SERVICES | LEGACY_SERVICES.keys())
        if services & ((IOT_SERVICES - {"ota"}) | {"panel-link"}):
            raise ValueError("IoT services require [app] name = 'gienah-node'")
        app = GIENAH_NODE if services & (LEGACY_SERVICES.keys() | {"ota"}) else None
        services = {LEGACY_SERVICES.get(service, service) for service in services}
    if app == GIENAH_NODE:
        services.update(IOT_BASE_SERVICES)
    elif app == GIENAH_PANEL:
        if services - PANEL_SERVICES - {"panel-link"}:
            raise ValueError("Gienah Panel does not support network or OTA services")
        services.update(PANEL_SERVICES)
    if "ota" in services and not services & {"shell", "mqtt-client"}:
        raise ValueError("OTA needs a command source (shell or mqtt-client)")
    return app, services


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
    app, services = resolve_workloads(data)
    paired = "panel-link" in services
    # The same gateway profile uses the SDK radio on hardware and the
    # native LX106 with a TCP/IP stack on the QEMU Ethernet controller.
    gateway = paired and app == GIENAH_NODE
    board = board or declared or (SDK if gateway and not qemu else ESP)
    if board not in BOARDS:
        raise ValueError(f"Unsupported board {board!r}")
    native, sdk, arm, riscv = board == ESP, board == SDK, board in STM32, board in RISCV64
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

    drivers = named_set(data.get("drivers", {}), {"ssd1306", "esp-at", "hspi"})
    net = app == GIENAH_NODE
    panel = app == GIENAH_PANEL
    balance = app == GIENAH_BALANCE
    if riscv and net:
        raise ValueError(f"{board} runs AMP RTOS on C906L; network services run on the Linux core")
    if balance != (board == YB_BST01):
        raise ValueError("Gienah Balance and the YB-BST01 board must be selected together")
    if panel and board != STM32_CORE:
        raise ValueError("Gienah Panel requires the STM32F103ZET6 four-key board")
    web = "http-server" in services
    mqtt = "mqtt-client" in services
    shell = "shell" in services
    ota = "ota" in services
    if gateway:
        if board != (ESP if qemu else SDK):
            raise ValueError("panel-link gateway requires onboard Wi-Fi or LX106 QEMU")
        if shell or drivers & {"esp-at", "hspi"}:
            raise ValueError("panel-link gateway reserves the UART and swapped pins")
        if not (web and mqtt):
            raise ValueError("panel-link gateway requires http-server and mqtt-client")
        drivers.update(("qemu-openeth", "ns16550") if qemu else ("uart0-swap", "onboard-wifi"))
    physical_loader = flag("bootloader", "enabled", True)
    simulated_loader = flag("bootloader", "qemu_enabled", physical_loader)
    secondary = simulated_loader if qemu else physical_loader
    rollback = flag("bootloader", "rollback", False)
    demo = flag("os", "demo", False)
    watchdog = flag("os", "watchdog", True)
    files = data.get("os", {}).get("filesystem", "off")
    if files not in ("off", "ram", "flash"):
        raise ValueError("os.filesystem must be off, ram or flash")
    if balance:
        if services or drivers or physical_loader or simulated_loader or not watchdog or files != "off":
            raise ValueError("YB-BST01 requires direct boot, watchdog and exclusive peripherals")
        if qemu:
            drivers.update(("pl011-uart0", "sim-balance-plant"))
        else:
            drivers.update(("mpu6050", "tb6612fng", "tim3-encoder", "tim4-encoder", "usart3", "adc1-vm", "pc13-status"))
    if not services and not demo and not balance:
        raise ValueError("Select an application, shell or demo workload")
    if demo and app is not None:
        raise ValueError("The RTOS demo cannot be combined with an application")
    if demo and (not shell or sdk):
        raise ValueError("The RTOS demo requires shell and a native scheduler")
    if sdk and not secondary:
        raise ValueError("The SDK image requires eboot")
    if sdk and not watchdog:
        raise ValueError("The vendor SDK owns its watchdog")
    if arm and net:
        raise ValueError(f"{board} has no network backend for Gienah Node")
    if files == "flash" and board not in (ESP, STM32_CORE):
        raise ValueError(f"{board} has no file storage partition")
    if "tft-display" in services and board != STM32_CORE:
        raise ValueError("tft-display requires the 480x320 board adapter")
    if board == HUASHAN_PI:
        drivers.update(
            ("ns16550", "qemu-virt-clint", "sim-cvi-mailbox")
            if qemu
            else ("dw-apb-uart", "c906-clint", "cvi-mailbox", "dw-apb-wdt1", "dw-apb-gpio")
        )
    if board == STM32_CORE:
        drivers.update(("24c02", "w25q128", "gd25q128"))
        if panel:
            if paired:
                drivers.add("pl011-uart1" if qemu else "usart3")
            drivers.update((
                "z400-keys", "active-buzzer", "mpu6050", "adc3-light", "xpt2046",
                "ws2812", "z400-led-bar", "rtc", "adc1-pot", "adc1-temperature",
                "pa1-touch", "nec-ir",
            ))
        if not qemu:
            if panel:
                drivers.update(("sdio", "fat", "fsmc-sram"))
            drivers.add("tft-dcs")
            services.add("tft-display")
    if not native and drivers & {"esp-at", "hspi"}:
        raise ValueError("This board does not route ESP-AT or HSPI")
    if native and net and not gateway:
        drivers.add("esp-at")
    if native and "esp-at" in drivers and "hspi" in drivers:
        raise ValueError("ESP-AT and HSPI both reserve GPIO12 and GPIO14")
    if native and qemu and ("hspi" in drivers or ("esp-at" in drivers and not net)):
        raise ValueError("The virtual AT modem requires IoT services. HSPI is physical-only.")
    if rollback and not (qemu and secondary and board in (ARM, ESP)):
        raise ValueError("Dual-slot rollback requires the BluePill or LX106 QEMU bootloader")
    if rollback and ota:
        raise ValueError("The emulated second-stage slots cannot consume eboot OTA packages")
    if ota and not secondary:
        raise ValueError("OTA requires an eboot image, direct ROM boot cannot apply it")
    if mqtt and not sdk and not (shell or web):
        raise ValueError("Select shell or web to configure the MQTT broker")

    features = {
        feature
        for feature, enabled in (
            ("shell", shell),
            ("panel", panel),
            ("panel-link", paired),
            ("tft-display", "tft-display" in services),
            ("web", web),
            ("mqtt", mqtt),
            ("ota", ota),
        )
        if enabled
    }
    if net and not (web or mqtt or ota):
        features.add("iot-base")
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
        if panel and secondary:
            features.add("qemu-single")

    # Match the board stack declarations. Dynamic stacks already live in
    # the kernel heap. Idle, trial check and the panel workers use static stacks.
    task_stacks = {}
    if not sdk:
        task_stacks["IDLE"] = 2048 if riscv else 1024
        if balance:
            task_stacks["balance"] = 4096
            if not qemu:
                task_stacks["balance_imu"] = 2048
        if shell:
            task_stacks["os_shell"] = 5120 if panel else 4608 if riscv else 2304 if arm else 3328
        if demo:
            if riscv:
                task_stacks.update(worker_rx=2560, sensor_tx=1536, led_blinky=1536)
            else:
                task_stacks.update(worker_rx=1152 if arm else 1408, sensor_tx=768, led_blinky=768)
        if panel:
            task_stacks.update(panel_keys=768, panel_signal=768, panel_sense=2048, panel_io=3072)
            if paired:
                task_stacks["panel_link"] = 3072
        if "tft-display" in services:
            # Worst case: a detected TFT at 72 MHz starts the animation task.
            task_stacks["tft_anim"] = 4096 if panel else 2048
        if gateway:
            task_stacks["node_gateway"] = 12288
        elif net:
            task_stacks.update(iot_led_fx=1280, iot_btn_rst=2048)
            if web:
                task_stacks["iot_http"] = 3808
            name_net = "iot_mqtt" if mqtt else "iot_net"
            task_stacks[name_net] = (
                4608 if ota else 3072 if mqtt else 2304
            )
    needed = len(task_stacks) + int(rollback)
    static = {"IDLE", "tft_anim", "panel_keys", "panel_signal", "panel_sense", "panel_io", "balance", "balance_imu"}
    dynamic = [size for task, size in task_stacks.items() if task not in static]
    reserved = sum(dynamic) + 64 * len(dynamic)
    max_tasks = limit("max_tasks", 12, 4, 32)
    max_timers = limit("max_timers", 4, 1, 32)
    period = limit("time_slice_ticks", 5, 1, 1000)
    limit("tick_hz", 1000, 1000, 1000)
    default_heap = {
        SDK: 1024,
        ARM: 6144,
        STM32_CORE: 16384,
        ESP: 20480,
        YB_BST01: 2048,
        HUASHAN_PI: 32768,
    }
    heap = limit("heap_bytes", default_heap[board], 1024, 65536)
    if qemu:
        heap = limit("qemu_heap_bytes", heap, 1024, 65536)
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
    elif riscv:
        boot = "qemu-elf" if qemu else ("fip-blcp2nd" if secondary else "direct")
    elif qemu:
        boot = "xtensa-loader" if rollback else "qemu-elf"
    else:
        boot = "eboot" if secondary else "direct"
    return Plan(
        board=board,
        profile=name,
        qemu=qemu,
        boot=boot,
        rollback=rollback,
        runtime="sdk" if sdk else "rtos",
        filesystem=files,
        watchdog=watchdog,
        app=app,
        services=tuple(sorted(services)),
        drivers=tuple(sorted(drivers)),
        features=tuple(sorted(features)),
        max_tasks=max_tasks,
        max_timers=max_timers,
        time_slice_ticks=period,
        heap_bytes=heap,
        task_slots_needed=needed,
        task_stacks=task_stacks,
        heap_min_bytes=minimum,
    )


def load(profile, board=None, qemu=False):
    path = PROFILES.get(profile, Path(profile))
    if not path.is_file() or path.suffix != ".toml":
        raise ValueError(f"Unknown profile {profile!r}. Available: {', '.join(PROFILES)}")
    with path.open("rb") as stream:
        return resolve(tomllib.load(stream), board, path.stem, qemu)
