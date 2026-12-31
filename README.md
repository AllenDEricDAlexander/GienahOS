# GienahOS

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust MSRV](https://img.shields.io/badge/Rust-1.80%2B%20(no__std)-orange.svg)](clippy.toml)
[![Architectures](https://img.shields.io/badge/Targets-ARM%20Cortex--M3%20%7C%20Xtensa%20LX106%20%7C%20RISC--V%20RV64GC-teal.svg)](Cargo.toml)
[![Verification](https://img.shields.io/badge/Verification-Host%20%2B%20QEMU%20%2B%20Hardware-success.svg)](Makefile)

English | [简体中文](README.zh-CN.md)

A pure-Rust `no_std` preemptive RTOS and full-stack firmware platform for single-core MCUs and AMP real-time cores.

GienahOS statically links the kernel, hardware abstraction layer (HAL), device drivers, optional runtime services, and at most one product application into a single deterministic firmware image at build time. Tasks run in a shared physical address space under a 1000 Hz priority-based preemptive scheduler with round-robin time slicing and priority-inheritance mutexes. By design, GienahOS does **not** require an MMU, UEFI, user-space processes, or runtime dynamic loaders, and it does **not** claim FreeRTOS API or ABI compatibility.

Beyond the core RTOS, the repository includes dual-architecture MCU bootloaders (`STM32F1` and `ESP8266`), an asymmetric dual-core (`AMP`) `RV64GC` M-mode port for **Sophgo CV1812H (Huashan Pi)** (`C906L` RTOS alongside Linux on `C906`), three complete embedded applications (**Gienah Panel**, **Gienah Node**, and **Gienah Balance**), companion host applications (an Axum/MQTT/SQLite + React IoT management console and a macOS SwiftUI Bluetooth remote), and hardware-free QEMU system regression suites.

## Features

- **Deterministic Preemptive RTOS Kernel**: 1000 Hz tick scheduler, priority preemption, equal-priority time slicing, priority-inheritance mutexes, bounded FIFO queues, counting semaphores, event groups, 32-bit ISR-safe direct task notifications, phase-preserving periodic tasks, and Idle-aggregated hardware watchdog monitoring.
- **Declarative Firmware Profiles & Pre-Build Budget Checks**: TOML profiles select board targets, bootloaders, apps, drivers, and services. Before invoking Cargo, the profile planner validates service dependencies, GPIO/bus conflicts, task-slot counts (4–32), software timer limits (1–32), and 16-byte-aligned heap/stack budgets.
- **Tri-Architecture MCU & AMP Real-Time Stack**: Supports **ARM Cortex-M3** (`STM32F103C8` BluePill / YB-BST01, `STM32F103ZET6` V1.3 / Puzhong F103-Z400), **Xtensa LX106** (`ESP8266` bare-metal RTOS and Espressif NONOS SDK hosted modes), and **RISC-V RV64GC** (`Sophgo CV1812H` Huashan Pi `XuanTie C906L @ 700 MHz` M-mode AMP RTOS core with 8-byte `rtos_cmdqu` hardware mailbox IPC to Linux on `C906 @ 1.0 GHz`), paired with CRC-verified MCU bootloaders, `GNUP` UART recovery, `GNBE`/`GNSE` OTA containers, and zero-brick `fip.bin` (`BLCP_2ND`) packaging.
- **Three Integrated Product Applications**:
  - **Gienah Panel** (`STM32F103ZET6`): 480×320 RGB565 TFT status UI with ambient-light dark/light auto-switching, XPT2046 touch, MPU6050 6-axis Kalman filtering and 6-face calibration, 5×5 WS2812 matrix, 8-channel LEDs, NEC IR, RTC alarms, SPI NOR file/log storage, 24C02 EEPROM preferences, and SDIO FAT16/32 support.
  - **Gienah Node** (`ESP8266`): Wi-Fi AP provisioning, embedded HTTP console with session auth, MQTT telemetry/command client, serial shell, chunked OTA staging, and USART3 dual-MCU gateway pairing (`STM32 + ESP8266`) with 120-sample SRAM offline backfill.
  - **Gienah Balance** (`YB-BST01 STM32F103C8`): 200 Hz attitude PD + wheel-velocity PI self-balancing controller (`SmoothLoop` anti-jitter control law and stock `0327` compatibility), 100 Hz MPU6050 DMP quaternion decoding, TB6612FNG PWM motor control, recoverable fault state machine, and macOS Bluetooth SPP remote control.
- **Hardware-Free Full-Stack Simulation**: Instruction-level Cortex-M3, Xtensa, and 64-bit RISC-V (`virt`) QEMU tests verify task preemption, priority inheritance, watchdog rollback, AMP mailbox IPC, OTA stream chunking, paired STM32↔ESP8266 UART link outages, and end-to-end browser flows against the real Rust/SQLite IoT backend.

## Project Status

> [!IMPORTANT]
> **Status: Beta (Active Engineering & Research Platform).** The RTOS kernel, MCU bootloaders, QEMU regression suites, and supported `STM32F103` / `ESP8266` board profiles are validated on both simulation and physical boards; the `CV1812H` (`RV64GC` AMP) port is verified in `qemu-system-riscv64` and `BLCP_2ND` / `fip.bin` packaging suites. Internal crate APIs and TOML profile schemas may evolve between minor releases.

> [!CAUTION]
> **Security & Kinetic Safety Notice:**
> 1. **Network & Image Trust**: Bootloaders and OTA paths check accidental corruption (CRC-32/MD5/SHA-256) without cryptographic signatures, Secure Boot, or TLS. Operate embedded HTTP/MQTT nodes only on isolated or trusted networks (see [SECURITY.md](SECURITY.md)).
> 2. **Self-Balancing Robot (`balance` profile)**: On 3S battery cold-boot, `stm32-yb-bst01` engages active closed-loop motor torque immediately upon the first valid DMP attitude frame **without waiting for Bluetooth**. Verify wheel wiring on USB-only power first, install physical tip-over stops before battery tests, and always switch off battery power before picking up the chassis.

## Table of Contents

- [Quick Start](#quick-start)
- [Prerequisites](#prerequisites)
- [Installation](#installation)
- [Configuration](#configuration)
- [Usage](#usage)
- [Architecture & Project Structure](#architecture--project-structure)
- [Documentation & Protocols](#documentation--protocols)
- [Testing & Verification](#testing--verification)
- [Build, Packaging & Flashing](#build-packaging--flashing)
- [Compatibility & Operational Boundaries](#compatibility--operational-boundaries)
- [Security](#security)
- [Troubleshooting](#troubleshooting)
- [Roadmap](#roadmap)
- [Contributing](#contributing)
- [Maintainers](#maintainers)
- [License](#license)

## Quick Start

The fastest path requires **no physical MCU hardware** and runs directly on macOS or Linux using standard `rustup`, Python 3.11+, and `qemu-system-arm`.

### 1. Inspect Built-in Firmware Profiles & Build Plan

```bash
git clone https://github.com/AllenDEricDAlexander/GienahOS.git
cd GienahOS
make profiles
make plan BOARD=stm32-bluepill PROFILE=core
```

Expected output from `make plan BOARD=stm32-bluepill PROFILE=core`:

```json
{
  "board": "stm32-bluepill",
  "profile": "core",
  "qemu": false,
  "boot": "stm32-loader",
  "rollback": false,
  "runtime": "rtos",
  "filesystem": "off",
  "watchdog": true,
  "app": null,
  "services": [
    "shell"
  ],
  "drivers": [],
  "features": [
    "bootloader",
    "shell",
    "watchdog"
  ],
  "max_tasks": 6,
  "max_timers": 2,
  "time_slice_ticks": 5,
  "heap_bytes": 6144,
  "task_slots_needed": 2,
  "task_stacks": {
    "IDLE": 1024,
    "os_shell": 2304
  },
  "heap_min_bytes": 2720
}
```

### 2. Run Host Unit & Composition Checks

```bash
make test
```

This validates the RTOS kernel, synchronization primitives, FAT and micro-file volumes, bootloader journals, HTTP/MQTT/panel-link services, embedded web assets, and production Cargo dependency graphs on your host machine.

### 3. Boot & Verify GienahOS in QEMU

Run automated UART assertion tests on Cortex-M3 (`qemu-system-arm` required):

```bash
make test-profile BOARD=stm32-bluepill PROFILE=core
make test-profile BOARD=stm32f103-core PROFILE=panel
```

Run automated 64-bit RISC-V (`RV64GC` M-mode & simulated `rtos_cmdqu` AMP mailbox) assertions (`qemu-system-riscv64` required):

```bash
python3 tools/verify/qemu/test_qemu.py riscv64
```

If you also have the ESP8266 Xtensa toolchain and `qemu-system-xtensa` installed, launch an interactive RTOS shell or full dual-board (`STM32 + ESP8266 + IoT Server`) live simulation:

```bash
# Interactive Xtensa RTOS shell (try: help, sys, ps, free, dev, rt-test)
make qemu PROFILE=lab

# Full paired STM32 + ESP8266 + Axum/MQTT/React live stack (prints local URL & temp credentials)
make qemu-paired
```

## Prerequisites

Install only the tools required for your target workflow:

| Dependency | Minimum | Recommended | Required For / Notes |
| --- | --- | --- | --- |
| Host OS | macOS 14 / Linux | macOS 14+ / Ubuntu 24.04 | macOS 14+ & Xcode/CLT required for `Gienah Balance.app` |
| Rust (`rustup`) | `1.80.0` (MSRV) | Latest `stable` | [`rust-toolchain.toml`](rust-toolchain.toml) auto-selects `stable` + `thumbv7m-none-eabi` + `riscv64gc-unknown-none-elf` |
| Python | `3.11` | `3.12+` | Uses standard `tomllib` for profile planning, packaging, and test runners |
| GNU Make | `3.81` | `4.x` | Root build and verification entrypoints |
| C Compiler | Clang 15 / GCC 12 | System Clang / GCC | Must support ASan & UBSan for host SDK C-bridge unit tests |
| QEMU | `8.0` | `9.x` | `qemu-system-arm` (STM32), `qemu-system-xtensa` (ESP8266), and `qemu-system-riscv64` (CV1812H) |
| Rust `esp` Toolchain | `1.80.0.0` | `1.80.0.0` + `rust-src` | Required only for `esp8266-*` builds (`+esp` with LX106 backend) |
| Arduino ESP8266 Core | `3.x` | `3.1.x` | Provides `xtensa-lx106-elf-gcc`, NONOS SDK, and `eboot.elf` |
| Node.js & npm | `20.x` | `22 LTS` | Embedded web asset JS tests and `server/iot/frontend` |
| `uv` (Optional) | `0.4+` | Latest | Used for `make test-paired-ui` (Playwright) and STM32 serial utilities |

## Installation

### 1. Core Workspace, ARM Cortex-M3 & RISC-V RV64GC Setup

```bash
git clone https://github.com/AllenDEricDAlexander/GienahOS.git
cd GienahOS
rustup target add thumbv7m-none-eabi riscv64gc-unknown-none-elf
```

### 2. Optional QEMU & Web Console Dependencies

```bash
# macOS (Homebrew)
brew install qemu node python uv

# Install IoT frontend dependencies (needed for web-build, qemu-paired, and UI tests)
cd server/iot/frontend && npm ci && cd ../../..
```

### 3. Optional ESP8266 Xtensa Toolchain Setup

ESP8266 firmware targets require:

1. The Rust `esp` (`1.80.0.0`) Xtensa toolchain with `rust-src` (sourced automatically if `~/export-esp.sh` exists, or registered as `+esp` in `rustup`).
2. The Arduino ESP8266 `3.x` package installed in `~/Library/Arduino15` (macOS) or `~/.arduino15` (Linux), where the build scripts locate `xtensa-lx106-elf-gcc` and `eboot`.

Verify discovery by building a hardware plan or running a profile check:

```bash
make plan BOARD=esp8266-nodemcu PROFILE=full
make test-profile PROFILE=core
```

## Configuration

### Supported Boards

`PROFILE` defaults to `core`, and `BOARD` defaults to `esp8266-nodemcu` unless specified by the profile TOML or command line.

| Board ID | Architecture & Runtime | Memory, Peripherals & Boot Path |
| --- | --- | --- |
| `esp8266-nodemcu` | Xtensa LX106 preemptive RTOS kernel | 4 MiB Flash. Network profiles attach external ESP-AT on GPIO14 TX / GPIO12 RX (38400 baud). Default: ROM → `eboot` → App |
| `esp8266-onboard-wifi` | Espressif NONOS SDK callback-driven Rust services | Uses onboard 2.4 GHz Wi-Fi, C bridge, and lwIP2. SDK owns scheduling & watchdog; uses `eboot`. Hardware build & host bridge tests only |
| `stm32-bluepill` | ARM Cortex-M3 preemptive RTOS kernel | `STM32F103C8` (64 KiB Flash, 20 KiB SRAM). Optional standalone second-stage bootloader; no network backend or external NOR |
| [`stm32-yb-bst01`](embedded/boards/stm32/yb-bst01/src/bsp.rs) | ARM Cortex-M3 (`STM32F103C8`, 72 MHz) | Yahboom YB-BST01 v3.0 chassis: MPU6050 DMP, dual encoders (TIM3/TIM4), TB6612FNG PWM, USART3 Bluetooth SPP. Direct boot |
| [`stm32f103-core`](embedded/boards/stm32/f103-core/README.md) | ARM Cortex-M3 (`STM32F103ZET6`, 72 MHz) | 512 KiB Flash, 64 KiB SRAM, 1 MiB FSMC SRAM, W25Q128/GD25Q128 NOR, 24C02 EEPROM, 480×320 TFT, XPT2046, SDIO TF, USART1/USART3 |
| [`cv1812h-huashan-pi`](docs/huashan-pi-amp.md) | RISC-V RV64GC M-mode AMP RTOS (`XuanTie C906L @ 700 MHz`) | Sophgo CV1812H Huashan Pi: top 2 MiB DDR3L (`0x8FE0_0000`), `CLINT` (25 MHz), `PLIC`, dedicated `UART1` (115200 8N1), `WDT1`, `DW_apb_gpio`, 8-ch `rtos_cmdqu` Mailbox (IRQ 61) alongside Linux on `C906 @ 1.0 GHz`. Boot: FSBL `fip.bin` (`BLCP_2ND`) |

### Built-in Firmware Profiles

Run `make profiles` to list all built-in profiles:

| Profile | Included Application & Services | Supported Targets |
| --- | --- | --- |
| [`core`](embedded/firmware/core/profiles/core.toml) | Shell, hardware watchdog, default boot path (`app = null`) | Both ESP8266 targets, `stm32-bluepill`, `stm32f103-core`, `cv1812h-huashan-pi` |
| [`diagnostics`](embedded/firmware/core/profiles/diagnostics.toml) | Shell, telemetry demo tasks, optional SSD1306 OLED, RAM file volume, direct boot | `esp8266-nodemcu`, `stm32-bluepill`, `stm32f103-core`, `cv1812h-huashan-pi` |
| [`huashan-amp`](embedded/firmware/core/profiles/huashan-amp.toml) | `C906L` M-mode AMP RTOS shell, telemetry demo tasks, RAM micro-FS, `WDT1` watchdog & `rtos_cmdqu` mailbox (`mbox` commands) | `cv1812h-huashan-pi` (Huashan Pi `BLCP_2ND` & `qemu-system-riscv64`) |
| [`files`](embedded/firmware/core/profiles/files.toml) | Shell, dual-sector Flash micro-file volume, 12 KiB kernel heap, 3-tick time slice | `esp8266-nodemcu`, `stm32f103-core` |
| [`panel`](embedded/firmware/panel/profiles/panel.toml) | `gienah-panel`: 3.5" TFT monitor, 4 keys, SOS buzzer/LED, 5×5 matrix, 8-ch LEDs, RTC, NEC IR, MPU6050, ambient light, Flash files/log, 24C02, TF card (direct boot) | `stm32f103-core` (Puzhong F103-Z400) |
| [`panel-boot`](embedded/firmware/panel/profiles/panel-boot.toml) | Same `gienah-panel` app + single-slot `stm32-loader` and `GNUP` UART serial upgrade/recovery | `stm32f103-core` (Puzhong F103-Z400) |
| [`panel-paired`](embedded/firmware/panel/profiles/panel-paired.toml) | Paired `gienah-panel` with dedicated USART3 `panel-link`, link status TFT page, sampling & remote dimming (`stm32-loader` on hardware) | `stm32f103-core` (Puzhong F103-Z400) |
| [`node-gateway`](embedded/firmware/iot-node/profiles/node-gateway.toml) | Paired `gienah-node` gateway: exclusive UART0 `panel-link`, local Web, MQTT, OTA (no serial shell) | Hardware: `esp8266-onboard-wifi`; QEMU: LX106 + OpenCores Ethernet |
| [`balance`](embedded/firmware/balance/profiles/balance.toml) | `gienah-balance`: 200 Hz control loop, Bluetooth SPP drive/telemetry, watchdog, paired with [macOS remote](server/balance/macos/) | `stm32-yb-bst01` hardware & Cortex-M3 QEMU closed-loop replay |
| [`device-only`](embedded/firmware/iot-node/profiles/device-only.toml) | `gienah-node`: local device control, Wi-Fi scan, LED effects, and Shell (no Web/MQTT) | Both ESP8266 targets |
| [`shell-ota`](embedded/firmware/iot-node/profiles/shell-ota.toml) | `gienah-node`: device control + Shell + OTA triggered via serial commands (no Web/MQTT) | Both ESP8266 targets |
| [`web-only`](embedded/firmware/iot-node/profiles/web-only.toml), [`mqtt-only`](embedded/firmware/iot-node/profiles/mqtt-only.toml) | `gienah-node`: Shell + either HTTP Web console or MQTT client | Both ESP8266 targets |
| [`headless`](embedded/firmware/iot-node/profiles/headless.toml) | `gienah-node`: Web provisioning + MQTT client; UART outputs logs only | Both ESP8266 targets |
| [`full`](embedded/firmware/iot-node/profiles/full.toml) | `gienah-node`: Web, MQTT, OTA, Shell, and SSD1306 OLED | Both ESP8266 targets |
| [`lab`](embedded/firmware/iot-node/profiles/lab.toml) | Full `gienah-node` with 10 task slots and virtual peripheral injection for stress testing | `esp8266-nodemcu` (primarily QEMU integration) |
| [`dual-slot`](embedded/firmware/core/profiles/dual-slot.toml), [`xtensa-trial`](embedded/firmware/core/profiles/xtensa-trial.toml) | Standalone bootloader, A/B firmware slots, trial boot, and watchdog rollback | QEMU-only (`stm32-bluepill` and `esp8266-nodemcu` respectively) |

### Custom Firmware Profiles

Copy any `.toml` profile to customize kernel capacities, drivers, and services:

```toml
[board]
name = "esp8266-nodemcu"

[bootloader]
enabled = true
rollback = false

[kernel]
max_tasks = 8
max_timers = 4
heap_bytes = 20480
time_slice_ticks = 5

[os]
filesystem = "off"
watchdog = true
demo = false

[drivers]
enabled = ["ssd1306"]

[app]
name = "gienah-node"

[services]
enabled = ["shell", "http-server", "mqtt-client"]
```

Validate, test in QEMU, and build hardware artifacts from your custom profile:

```bash
make plan PROFILE=./my-node.toml
make test-profile PROFILE=./my-node.toml
make firmware PROFILE=./my-node.toml
```

**Profile Composition Rules** ([`tools/build/firmware_profile.py`](tools/build/firmware_profile.py)):

- **Single Application**: `[app].name` selects at most one product application (`gienah-node`, `gienah-panel`, or `gienah-balance`). System profiles omit `[app]` (`app: null`). Multi-app lists and mixing `demo = true` with a product app are rejected.
- **Selectable Services for `gienah-node`** (`led-effect` and `wifi-scan` are pulled in automatically):
  - `shell`: Registers `iot` serial configuration and self-test commands.
  - `http-server`: Builds embedded web assets and serves the management & provisioning portal on port `80`.
  - `mqtt-client`: Connects to the configured MQTT broker for telemetry publishing and command subscriptions.
  - `panel-link`: Inter-board UART framing, session tracking, and diagnostics between paired STM32 and ESP8266 boards.
  - `ota`: Stages firmware update containers (requires `shell` or `mqtt-client` to trigger upgrades).
- **Resource & Pin Guards**: `max_tasks` must be `4..=32`, `max_timers` must be `1..=32`, tick rate is fixed at `1000 Hz`, and `heap_bytes` is 16-byte aligned with automatic headroom enforcement (dynamic task stacks + allocator overhead + ≥12.5% free reserve). Conflicting peripherals (such as HSPI and external ESP-AT sharing `GPIO12`/`GPIO14`) fail at plan time. To inspect simulation-only A/B layouts, pass `--qemu`: `python3 tools/build/firmware.py plan --profile dual-slot --qemu`.

### IoT Server Environment Variables

`server/iot/backend` (`gienah-iot-server`) combines an HTTP API/static console server with an embedded MQTT 3.1.1 broker and SQLite persistence:

| Environment Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `GIENAH_HTTP_ADDR` | No | `0.0.0.0:8080` | HTTP console, REST API, and SSE bind address |
| `GIENAH_MQTT_ADDR` | No | `0.0.0.0:1883` | Embedded MQTT 3.1.1 broker TCP bind address |
| `GIENAH_ADMIN_USER` | No | `admin` | Initial administrator username |
| `GIENAH_DEFAULT_PASSWORD` | No | `123456` | Bootstrap password (first login forces a password change; override outside local testing) |
| `GIENAH_AUTH_STORE` | No | `./data/auth.json` | Session & credential store path (set to `""` for in-memory only) |
| `GIENAH_PANEL_STORE` | No | `./data/panel.sqlite` | SQLite WAL database for paired telemetry, minute rollups, events, and commands (`""` for in-memory) |
| `GIENAH_FRONTEND_DIST` | No | `../frontend/dist` | Path to compiled React console static bundle |

```bash
export GIENAH_DEFAULT_PASSWORD="<replace-with-strong-bootstrap-secret>"
make server-iot-build
make server-iot-run
```

## Usage

### 1. Interactive RTOS Shell & Diagnostics

Connect via `make qemu PROFILE=...` or a physical UART terminal (`115200 8N1` on STM32 `USART1`, or `make monitor-esp8266` on ESP8266):

| Command Group | Key Commands | Purpose |
| --- | --- | --- |
| Kernel & Memory | `ps`, `free`, `sys`, `uptime` | Inspect base/effective task priorities, stack high-water marks, largest free heap block, allocation failures, and task recycling |
| Real-Time Metrics | `sys periodic`, `sys timers`, `sys watchdog` | View periodic run/skip counts & max latency, timer coalescing/dispatch delay, and per-client watchdog heartbeat age vs. budget |
| Device & Bus I/O | `dev`, `dev scan`, `dev detach disp0`, `gpio`, `pwm`, `adc`, `i2c scan` | Probe/detach devices (stale handles are invalidated) and exercise pins/buses respecting board reservation locks |
| ZET6 Core Board | `board keys`, `board led1 on`, `board lcd`, `board eeprom 0`, `board sram` | Verify buttons, status LEDs, TFT scan/logo modes (`board lcd logo` / `monitor`), 24C02 EEPROM, and 1 MiB FSMC SRAM (`board sram check`) |
| Gienah Panel | `panel status`, `panel next/prev/sos/off`, `stats`, `io`, `rtc`, `vision` | Control DS0 LED modes & SOS buzzer, WS2812 matrix/8-ch LEDs (`io mode chase`, `io page vision`), OpenMV4 H7 vision scheduling (`vision recog/detect/idle/enroll/clear`), and local RTC clock/daily alarm |
| Panel Sensors | `sensors`, `sensors raw`, `sensors cal`, `sensors zero/six/save`, `sensors auto/dark/light` | Compare raw vs. Kalman-filtered IMU frames, run gyro zeroing or 6-face calibration, persist to 24C02, and toggle ambient-light themes |
| Storage & TF Card | `parts`, `fs info/ls/write/cat/rm/sync`, `board log`, `tf info/ls/read/log` | Manage dual-sector NOR micro-files, 64 KiB circular NOR event logs, and SDIO FAT16/32 root 8.3 files |
| IoT & Bootloader | `iot status`, `iot wifi <ssid> <pwd>`, `iot mqtt <ip> [port]`, `iot selftest`, `boot` | Provision Wi-Fi/MQTT over UART (password echo masked), run node self-tests, and inspect bootloader slot/trial state |
| AMP Mailbox (`CV1812H`) | `mbox status`, `mbox send`, `mbox poll`, `mbox sim-linux` | Inspect `C906B`↔`C906L` 8-channel `rtos_cmdqu` mailbox counters, send/poll 8-byte `cmdqu_t` packets, or inject simulated Linux requests in QEMU |
| QEMU Simulation | `rt-test`, `plug oled off/on`, `sim-iot web-flow`, `sim-iot mqtt-ops`, `button down/up` | Execute real-time preemption/priority-inheritance self-tests and inject virtual peripheral/network/button events |

### 2. STM32F103ZET6 & Puzhong F103-Z400 (`Gienah Panel`)

```bash
# Run automated QEMU button/sensor/TFT verification
make test-profile PROFILE=panel

# Build physical direct-boot or serial-upgradable firmware
make firmware BOARD=stm32f103-core PROFILE=panel
make firmware BOARD=stm32f103-core PROFILE=panel-boot
```

- Program `target/firmware/stm32f103-core/panel/hardware/direct/factory.hex` (or `factory.bin` at `0x08000000`) and open `USART1` (`PA9/PA10`) at **115200 8N1**.
- On boot, the 3.5" TFT prints hardware self-checks, plays a 3-second opal/stardust animation at 72 MHz, and enters the live monitor (auto-switching dark/light themes via `PF8` ambient light sensor).
- Hardware buttons: **KEY0**/**KEY1** cycle DS0 patterns (`slow` ↔ `fast` ↔ `double` ↔ `solid`), **KEY2** toggles synchronized LED + buzzer SOS, and **KEY_UP** mutes/restores output or dismisses an active RTC alarm.
- Keep the board stationary for ~3 seconds after power-on for automatic gyroscope zeroing; run `sensors six` followed by `sensors save` for persistent 6-face calibration. Full wiring, J8 jumper rules (`PA1`), and storage maps are in the [STM32F103 Core Board Guide](embedded/boards/stm32/f103-core/README.md).

### 3. STM32 + ESP8266 Paired System & IoT Console

Connect `STM32F103ZET6` (`USART3`) and `ESP8266` (`UART0`) to combine hard real-time sensing/TFT UI on STM32 with Wi-Fi, HTTP, and MQTT transport on ESP8266. An optional **OpenMV4 Cam H7 (`OV7725`)** coprocessor ([`openmv/main.py`](embedded/boards/stm32/f103-core/openmv/main.py)) attaches on STM32 `USART2` (`PA2/PA3`, `230400 8N1`) to stream `80×60 RGB332` color thumbnails and Haar+LBP face recognition across the 3.5" TFT `CAM` page, ESP8266 local Web canvas, and IoT Server console. During Wi-Fi or server outages, STM32 buffers up to **120 recent samples** in SRAM and backfills them automatically once connectivity resumes without delaying live telemetry.

```bash
# Run the complete two-MCU + IoT Server + Web Console stack locally in QEMU
make qemu-paired

# Simulate an 83-second network outage and verify automatic backfill & deduplication
python3 -B tools/verify/qemu/test_paired_system.py --outage-seconds 83

# Build the two paired hardware images
make firmware PROFILE=panel-paired
make firmware PROFILE=node-gateway
```

See the [STM32 + ESP8266 Paired Wiring & Acceptance Guide](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md) and [Gienah IoT Server API Documentation](server/iot/backend/README.md).

### 4. YB-BST01 Self-Balancing Robot & macOS Remote (`Gienah Balance`)

```bash
# Verify 200 Hz closed-loop control & stock 0327 replay in Cortex-M3 QEMU
make test-profile PROFILE=balance

# Build & launch the macOS SwiftUI Bluetooth remote in local demo mode (macOS 14+)
make server-balance-build
open 'target/Gienah Balance.app' --args --demo

# Build hardware firmware (requires local Yahboom 0327 reference DMP image setup)
make firmware PROFILE=balance
```

Before powering motors on a physical chassis, follow every bench check, wheel polarity verification (`M1` right, `M2` left), and safety procedure in the [Gienah Balance Firmware Guide](embedded/firmware/balance/README.md).

### 5. Sophgo CV1812H Huashan Pi AMP (`C906L` RTOS + Linux)

Run GienahOS on Huashan Pi's secondary 64-bit RISC-V `XuanTie C906L @ 700 MHz` core (`BLCP_2ND` at `0x8FE0_0000..0x9000_0000`, dedicated `UART1 @ 0x0415_0000` at `115200 8N1`, `WDT1`, and 8-channel `rtos_cmdqu` hardware mailbox at `0x0190_0000`) alongside official Sophgo/Huashan Pi Linux on Core 0 (`C906 @ 1.0 GHz`):

```bash
# Inspect AMP build plan and run automated RV64GC QEMU assertions
make plan BOARD=cv1812h-huashan-pi PROFILE=huashan-amp
python3 tools/verify/qemu/test_qemu.py riscv64

# Launch interactive RV64GC QEMU shell or build physical BLCP_2ND (cvirtos.bin)
make qemu-huashan PROFILE=huashan-amp
make build-huashan PROFILE=huashan-amp

# Preview or repack Sophgo TF-card fip.bin (always back up fip.bin -> fip.bin.bak on FAT32!)
make pack-huashan-fip PROFILE=huashan-amp
```

Full dual-core memory partitioning, 8-byte `cmdqu_t` wire protocol, Mode A/B `fip.bin` packaging, and 5-second SD-card rollback steps are documented in the [Sophgo CV1812H (Huashan Pi) AMP Guide](docs/huashan-pi-amp.md).

### 6. Selective Crate Development

Services do not depend on applications, and applications do not depend on board crates—allowing fast host-native iteration:

```bash
cargo check -p gienah-service --no-default-features --features http-server
cargo test -p gienah-node --features web
cargo test -p gienah-node --features shell,web,mqtt,ota
```

## Architecture & Project Structure

```mermaid
flowchart TB
    subgraph Host["Host Companions & Tooling"]
        IoTServer["server/iot<br/>Axum + MQTT Broker + SQLite + React"]
        MacRemote["server/balance/macos<br/>SwiftUI Bluetooth SPP Remote"]
        Tools["tools/<br/>Profile Planner, Image Packer, Flash & QEMU Suites"]
    end

    subgraph Embedded["embedded/ — Product Firmware Layer"]
        Firmware["embedded/firmware<br/>TOML Profiles & Startup Orchestration"]
        Apps["embedded/apps<br/>gienah-panel | gienah-node | gienah-balance"]
        Boards["embedded/boards<br/>stm32/{bluepill,f103-core,yb-bst01} | esp8266/{nodemcu,onboard-wifi} | riscv64/huashan-pi"]
    end

    subgraph RTOS["rtos/ — Core MCU & AMP Operating System (no_std)"]
        Services["rtos/services<br/>shell, tft-display, led-effect, http-server, mqtt-client, panel-link, ota"]
        OS["rtos/os<br/>periodic tasks, 12-slot device/resource table, timers, micro-FS, watchdog"]
        Drivers["rtos/drivers<br/>MPU6050+DMP, SSD1306, XPT2046, TB6612, W25Q128, FAT, ESP-AT, BLE"]
        Kernel["rtos/kernel<br/>1000 Hz Preemptive Scheduler, Notifications, Mutex/Queue/Sem, Heap"]
        HAL["rtos/hal & rtos/bootloader<br/>stm32f1, esp8266 & cv1812h HALs, CRC Bootloaders, UART/OTA/FIP Containers"]
    end

    IoTServer <-->|"HTTP / MQTT"| Apps
    MacRemote <-->|"Bluetooth SPP"| Apps
    Tools -->|"Plans, Builds & Verifies"| Firmware
    Firmware --> Apps
    Firmware --> Boards
    Apps --> Services
    Apps --> OS
    Boards --> Drivers
    Boards --> HAL
    Services --> OS
    Services --> Drivers
    OS --> Kernel
    Drivers --> HAL
    Kernel --> HAL
```

### Directory Layout

```text
GienahOS/
├── rtos/                        # Pure-Rust no_std MCU RTOS kernel & foundational crates
│   ├── bootloader/              # common, stm32 & esp8266 second-stage loaders and image verifiers
│   ├── kernel/                  # Preemptive scheduler, context switching, sync primitives & heap
│   ├── hal/                     # Hardware traits (core) and stm32f1 / esp8266 / cv1812h register HALs
│   ├── os/                      # Runtime services (core) and board-compatibility facade
│   ├── drivers/                 # Display, input, motor, network, sensor, serial & storage/fat drivers
│   ├── services/                # Optional TFT UI, LED effects, HTTP, MQTT, panel-link, Shell & OTA
│   └── sim/                     # Test-only virtual peripherals and protocol peers
├── embedded/                    # Board support packages, product applications & firmware profiles
│   ├── apps/                    # Independent product crates: panel, node, balance
│   ├── firmware/                # TOML profiles and runtime task/SDK startup orchestration
│   ├── boards/                  # esp8266/*, stm32/{bluepill,f103-core,yb-bst01} & riscv64/huashan-pi
│   └── examples/telemetry/      # Optional queue & timer telemetry demo (diagnostics profile)
├── server/                      # Companion host control backends and desktop clients
│   ├── iot/                     # backend (Rust/Axum/MQTT/SQLite) & frontend (React/TypeScript/Vite)
│   └── balance/macos/           # macOS SwiftUI Bluetooth remote controller for Gienah Balance
└── tools/                       # Build orchestration, binary packaging, flashing & verification
    ├── build/                   # TOML profile resolver, firmware builder & isolated Xtensa workspace
    ├── image/                   # STM32 / ESP8266 / CV1812H BLCP_2ND binary & OTA packers
    ├── flash/                   # Serial flashing, GNUP UART upgrade, CV1812H FIP staging & board probes
    └── verify/                  # Host unit/composition checks, QEMU regressions & balance closed-loop suites
```

| Path | Responsibility |
| --- | --- |
| [`rtos/bootloader/`](rtos/bootloader/README.md) | Image checksums, boot metadata journals, slot selection, trial confirmation, and independently linked `stm32` / `esp8266` loaders |
| [`rtos/kernel/`](rtos/kernel/src/lib.rs) | CPU context switching, ISR critical sections, preemptive scheduler, [32-bit task notifications](rtos/kernel/src/scheduler/notification.rs), queues, semaphores, priority-inheritance mutexes, and heap allocator |
| [`rtos/hal/`](rtos/hal/core/src/lib.rs) | Platform-neutral HAL traits (`core`) plus `stm32f1`, `esp8266`, and [`cv1812h`](rtos/hal/cv1812h/src/lib.rs) clock, GPIO, UART, timer, Flash, and AMP mailbox implementations |
| [`rtos/os/core/`](rtos/os/core/src/lib.rs) | [Phase-preserving periodic tasks](rtos/os/core/src/periodic.rs), 12-slot device table, pin/IRQ/bus resource locks, cooperative I/O timeouts, timers, event groups, micro-file volumes, and watchdog aggregation |
| [`rtos/os/facade/`](rtos/os/facade/src/lib.rs) | Board-facing compatibility crate exposing `gienah_os::device`, `drivers`, and feature-gated `shell` / `iot` exports |
| [`rtos/drivers/`](rtos/drivers/lib.rs) | SSD1306, XPT2046, MPU6050 (raw + DMP), TB6612FNG, W25Q128, [FAT](rtos/drivers/storage/fat/Cargo.toml), UART AT Wi-Fi, BLE, and multi-link ESP-AT network drivers |
| [`rtos/services/`](rtos/services/lib.rs) | Feature-gated [TFT display](rtos/services/interaction/tft-display/mod.rs), LED effects, [HTTP server](rtos/services/net/http-server/runtime.rs), [MQTT client](rtos/services/net/mqtt-client/runtime.rs), [paired UART link](rtos/services/net/panel-link/mod.rs), Wi-Fi scan, Shell, and OTA |
| [`embedded/apps/`](embedded/apps/) | Self-contained `no_std` product crates: [`panel`](embedded/apps/panel/src/lib.rs), [`node`](embedded/apps/node/src/lib.rs), and [`balance`](embedded/apps/balance/src/lib.rs) |
| [`embedded/firmware/`](embedded/firmware/) & [`boards/`](embedded/boards/) | Profile definitions, startup orchestration, pin reservations, reset vectors, hardware watchdogs, and [boot confirmation](embedded/boards/boot_check.rs) |
| [`server/`](server/iot/backend/README.md) & [`tools/`](tools/build/firmware.py) | Paired IoT backend/frontend, macOS balance remote, profile compiler, binary image packers, flash utilities, and automated verification harnesses |

## Documentation & Protocols

Detailed subsystem specifications and hardware manuals live alongside their modules:

- **RTOS Programming & Diagnostics**: [GienahOS RTOS Guide](rtos/os/README.md) — IPC selection matrix, ISR handoff patterns, periodic phase/skip math, and shell latency troubleshooting.
- **Bootloaders & Flash Memory Maps**: [MCU Bootloaders & Serial Upgrade](rtos/bootloader/README.md) and [Xtensa QEMU Loader](rtos/bootloader/esp8266/README.md).
- **STM32F103ZET6 & Puzhong F103-Z400**: [Core Board & Gienah Panel Hardware Guide](embedded/boards/stm32/f103-core/README.md) — pinouts, NOR/EEPROM/TF storage maps, MPU6050 calibration, and hardware test results.
- **STM32 + ESP8266 Paired Architecture**: [Dual-Board Wiring, Tooling & Acceptance](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md).
- **Self-Balancing Robot**: [Gienah Balance Hardware & Control Loop Guide](embedded/firmware/balance/README.md) and [Bluetooth SPP Wire Protocol](embedded/firmware/balance/PROTOCOL.md).
- **Sophgo CV1812H (Huashan Pi) AMP Port**: [Huashan Pi RV64GC AMP Architecture, `rtos_cmdqu` Mailbox & Zero-Brick `fip.bin` Guide](docs/huashan-pi-amp.md).
- **Embedded & Cloud Web Consoles**: [Gienah Node Embedded Web Assets](embedded/apps/node/assets/README.md) and [Gienah IoT Server REST/MQTT/SQLite Manual](server/iot/backend/README.md).

## Testing & Verification

```bash
make test              # Host Rust unit tests, feature matrix, JS assets, C-bridge ASan/UBSan & Python unit/composition checks
make test-runtime      # Build profiles and run automated Cortex-M3 & Xtensa QEMU runtime assertions
make test-bootloader   # Dual-architecture bootloader trial, rollback, corruption & byte-interrupted journal tests
make test-qemu         # Combined test-runtime + test-bootloader
make test-images       # Hardware binary container verification + simulated chunked TCP OTA stream checks (no flashing)
make test-panel-link   # Paired UART framing, fragmentation, bad CRC, packet drop, one-way disconnect & reboot tests
make test-paired       # Full STM32 + ESP8266 + TCP/MQTT + HTTP + SQLite + TFT framebuffer verification
make test-paired-ui    # Same paired stack + headless Chromium Playwright UI acceptance (requires uv & Chrome)
make server-iot-test   # IoT backend loopback MQTT/HTTP/SQLite/auth/rollup integration suite
make server-balance-test # macOS SwiftUI balance controller & protocol unit tests (macOS only)
make check             # Full pre-release regression gate (test + test-qemu + test-images)
make test-stress       # Extended soak: 100x rt-test per MCU, 100x NOR remount cycles & >=90s virtual IoT load
```

**Simulation vs. Physical Hardware Coverage**:

- QEMU executes real compiled ARM (`lm3s6965evb / cortex-m3`), Xtensa (`lx60-nommu / lx106`), and 64-bit RISC-V (`virt / rv64`) instructions, timer interrupts, priority preemption, context switching, and stack high-water audits against `manifest.json`.
- Virtual peripherals, AT peers, Broker endpoints, and Flash windows are deterministic test doubles (`target/firmware/stress/`, `target/paired-qemu/`, `target/bootloader-test/`).
- Real 2.4 GHz RF behavior, UART electrical timing, brown-out Flash writes, physical sensor noise, motor H-bridge logic levels, and TFT optical appearance must still be signed off on physical hardware.

## Build, Packaging & Flashing

### Build Firmware Artifacts

```bash
make firmware BOARD=esp8266-nodemcu PROFILE=full
make firmware BOARD=esp8266-onboard-wifi PROFILE=headless
make firmware BOARD=stm32-bluepill PROFILE=core
make firmware BOARD=stm32f103-core PROFILE=diagnostics
make firmware BOARD=stm32f103-core PROFILE=panel
make firmware PROFILE=balance
make build-huashan PROFILE=huashan-amp
```

Outputs are written to `target/firmware/<board>/<profile>/<hardware|qemu>/<boot>/`:

- `manifest.json`: Records selected app, services, drivers, task stacks, kernel capacities, ELF section sizes, byte lengths, and SHA-256 digests (note: dynamic task stacks are allocated from the kernel heap—do not double-count them on top of static RAM).
- `factory.bin` / `factory.hex` / `cvirtos.bin`: Complete initial programming or `BLCP_2ND` image under `hardware/`.
- `update.bin`: Compact upgrade container generated for `eboot` OTA or `stm32-loader` serial upgrades.

> [!WARNING]
> **Never flash an image from a `qemu/` directory onto a physical board.** QEMU builds link simulation memory maps and virtual peripheral hooks. Always flash artifacts from `target/firmware/<board>/<profile>/hardware/...`.

### Flashing STM32 Boards

- **Initial Programming (`panel`, `diagnostics`, `core`, `panel-boot`)**: Write `factory.hex` (self-addressed) or `factory.bin` at base address `0x08000000` via SWD/ISP and verify readback.
- **In-Field Serial Upgrade (`panel-boot` / `panel-paired` with `stm32-loader`)**: Close any active serial monitor, start the host updater, and press RESET on the board to catch the 1.5-second `115200 8N1` `GNUP` bootloader window on `USART1`:

```bash
uv run tools/flash/stm32_serial_update.py \
    target/firmware/stm32f103-core/panel-boot/hardware/stm32-loader/update.bin \
    --port /dev/cu.usbserial-XXXX
```

### Flashing ESP8266 Boards

Flashing overwrites the target ESP8266 boot and application sectors. Confirm 4 MiB Flash size and serial port first:

```bash
make probe-esp8266
make flash BOARD=esp8266-onboard-wifi PROFILE=full PORT=/dev/cu.usbserial-XXXX
make monitor-esp8266 PORT=/dev/cu.usbserial-XXXX
```

Profile builds compile inside an isolated Xtensa Cargo workspace ([`tools/build/xtensa_release.py`](tools/build/xtensa_release.py)) that preserves the v3 lockfile, normalizes embedded source paths for reproducible `factory.bin` hashes, and **never reads `.env`**. Legacy targets (`make image-esp8266-wifi`, `make flash-esp8266-wifi`) embed local `.env` Wi-Fi credentials and must never be distributed.

### Packaging Huashan Pi (`CV1812H`) TF-Card `fip.bin`

Huashan Pi boots `cvirtos.bin` (`BLCP_2ND` at `0x8FE0_0000`) from `fip.bin` on the TF card's `FAT32` boot partition—no onboard Flash erasure is required. Always back up stock `fip.bin` to `fip.bin.bak` on the TF card before copying a new image so rollback is a 5-second SD-card rename:

```bash
# Mode A: repack fip.bin atomically using Sophgo SDK fiptool.py without mutating BASE_FIP
make pack-huashan-fip PROFILE=huashan-amp \
    FIPTOOL=/path/to/cvi_mmf_sdk/fsbl/plat/cv181x/fiptool.py \
    BASE_FIP=/path/to/orig_fip.bin

# Mode B: stage cvirtos.bin + metadata + deployment commands without local Sophgo SDK
make pack-huashan-fip PROFILE=huashan-amp STAGE_DIR=target/huashan-stage
```

See the [Huashan Pi AMP Deployment Guide](docs/huashan-pi-amp.md) for full U-Boot verification and rollback details.

## Compatibility & Operational Boundaries

| Board Target | Runtime Model | Physical Bootloader / Upgrade | QEMU Target | Status |
| --- | --- | --- | --- | --- |
| `esp8266-nodemcu` | Preemptive RTOS (`no_std`) | ROM → `eboot` (`GNBE` 960 KiB OTA) or Direct | `lx60-nommu` (`lx106`) | Stable |
| `esp8266-onboard-wifi` | NONOS SDK hosted callbacks | ROM → `eboot` (`GNSE` 960 KiB OTA) | Host C-bridge tests (`node-gateway` uses LX106 QEMU peer) | Stable |
| `stm32-bluepill` (`F103C8`) | Preemptive RTOS (`no_std`) | 12 KiB loader + 50 KiB single slot + 2×1 KiB journal | `lm3s6965evb` (`cortex-m3`) | Stable |
| `stm32f103-core` (`F103ZET6`) | Preemptive RTOS (`no_std`) | Direct or 16 KiB loader + 492 KiB single slot + 2×2 KiB journal (`GNUP` UART) | `lm3s6965evb` / `stm32vldiscovery` models | Hardware Verified |
| `stm32-yb-bst01` (`F103C8`) | Preemptive RTOS (`no_std`) | Direct boot (`0x08000000`) | `lm3s6965evb` closed-loop model | Hardware Verified |
| `cv1812h-huashan-pi` (`C906L`) | Preemptive RTOS (`no_std`, `RV64GC` M-mode AMP) | Sophgo FSBL `fip.bin` → `BLCP_2ND` @ `0x8FE0_0000` (`FAT32` TF card) | `virt` (`rv64`) + simulated 8-ch mailbox | QEMU & FIP Verified |

Key architectural boundaries to keep in mind:

- **Single-Slot Hardware Upgrades**: Physical ESP8266 `eboot` OTA (`0x100000..0x1effff`, 960 KiB staging) overwrites the active application in place; power loss during `eboot` copy has no second application slot to fall back to. Physical STM32 loaders also use single-slot layouts (`dual-slot` A/B rollback is simulation-only; interrupted STM32 `GNUP` serial upgrades remain safely in bootloader UART recovery until re-sent).
- **Micro-File Volumes vs. POSIX**: Built-in `os/core/fs` Flash volumes target compact device state using two alternating 4 KiB NOR sectors (16 files × 232 B on `stm32f103-core`; 4 files × 96 B elsewhere; flat ASCII names ≤ 16 B, max 4 open handles). They are not general-purpose POSIX directory trees.
- **Wi-Fi Provisioning Fallback**: Unconfigured web-enabled ESP8266 nodes broadcast `ESP8266-IoT-Setup` (`http://192.168.4.1/login`). Credentials are saved before attempting STA connection; if association or DHCP fails within 20 seconds, the setup AP automatically re-opens.

## Security

Do **not** disclose security vulnerabilities in public GitHub Issues. Review our trust model, deployment boundaries, and private disclosure process in [SECURITY.md](SECURITY.md).

## Troubleshooting

### 1. ESP8266 Build Cannot Find `xtensa-lx106-elf-gcc` or `eboot.elf`

Ensure the Rust `esp` toolchain (`~/export-esp.sh` or `rustup` `+esp`) is installed and that the Arduino ESP8266 `3.x` board package exists under `~/Library/Arduino15/packages/esp8266` (macOS) or `~/.arduino15/packages/esp8266` (Linux).

### 2. `make plan` Fails with Pin Conflict or Heap Budget Error

`firmware_profile.py` blocks unsafe combinations before compilation—for example, enabling both `HSPI` and external `ESP-AT` (which share `GPIO12`/`GPIO14`), or setting `kernel.heap_bytes` below the calculated `heap_min_bytes`. Increase `heap_bytes` (16-byte multiple) or disable conflicting drivers/services, then re-run `make plan PROFILE=<your-profile>`.

### 3. Periodic Tasks Report `skipped > 0` or Watchdog Resets Occur

Open the serial shell and run `ps`, `free`, `sys periodic`, `sys timers`, and `sys watchdog`:

- Compare each watchdog client's `age_ticks` against `budget_ticks` (the first expired client latches until hardware reset).
- Check `max_start_delay_ticks` (preemption delay by higher-priority tasks or long critical sections) vs. `max_elapsed_ticks` in `sys periodic`. See [GienahOS RTOS Guide](rtos/os/README.md) for tuning guidance.

### 4. STM32 `panel-boot` Serial Upgrade Interrupted Mid-Transfer

If power or USB disconnects after Flash page erasure starts, the application trailer remains invalidated and `stm32-loader` stays indefinitely in `GNUP` serial recovery mode (`115200 8N1` on `USART1`). Simply re-run `stm32_serial_update.py` and press RESET. External NOR files and 24C02 EEPROM calibration data are untouched.

### 5. Balance Robot Stays Locked When Powered via Micro-USB

This is an intentional safety interlock: `stm32-yb-bst01` only auto-engages closed-loop motor output on cold boot when `VM` measures within the 3S battery window (`10.2–13.35 V`). On USB-only power (`VM ≈ 3.3–3.5 V`), PWM stays locked at `0.0%` so you can safely verify wheel encoder polarity on the bench.

## Roadmap

- [x] Preemptive 1000 Hz `no_std` kernel for ARM Cortex-M3, Xtensa LX106, and 64-bit RISC-V (`RV64GC` M-mode)
- [x] Declarative TOML firmware profile planner with pin, slot, and heap budget verification
- [x] Single/dual-slot CRC bootloaders, `GNUP` UART recovery, and `GNBE`/`GNSE` OTA containers
- [x] Vertical firmware apps (`Gienah Panel`, `Gienah Node`, `Gienah Balance`) + paired `STM32 + ESP8266` offline backfill
- [x] Sophgo `CV1812H` (Huashan Pi `C906L`) AMP port with `rtos_cmdqu` hardware mailbox IPC and `BLCP_2ND` `fip.bin` packaging
- [x] Full-stack QEMU runtime, bootloader fault-injection, stress, and browser-driven paired regression suites
- [ ] Asymmetric cryptographic firmware signing (Ed25519/ECDSA) and anti-rollback counters in `rtos/bootloader`
- [ ] Authenticated/TLS transport options for MQTT device sessions and IoT Server deployment
- [ ] Physical dual-slot A/B rollback backed by external SPI NOR Flash on `stm32f103-core`
- [ ] Additional Cortex-M4F and standalone RISC-V (`RV32IMAC`) MCU HAL ports

## Contributing

Issues and Pull Requests are welcome! Before submitting changes, please read [CONTRIBUTING.md](CONTRIBUTING.md) for layering rules, MSRV (`1.80.0`) guidelines, Conventional Commit scopes, and required `make test` / `make test-qemu` verification steps.

## Maintainers

- [@AllenDEricDAlexander](https://github.com/AllenDEricDAlexander) — System architecture, RTOS kernel, embedded firmware, and verification tooling

## License

This project is licensed under the [MIT License](LICENSE) (`SPDX-License-Identifier: MIT`).
