# GienahOS

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust MSRV](https://img.shields.io/badge/Rust-1.80%2B%20(no__std)-orange.svg)](clippy.toml)
[![Architectures](https://img.shields.io/badge/Targets-ARM%20Cortex--M3%20%7C%20Xtensa%20LX106%20%7C%20RISC--V%20RV64GC-teal.svg)](Cargo.toml)
[![Verification](https://img.shields.io/badge/Verification-Host%20%2B%20QEMU%20%2B%20Hardware-success.svg)](Makefile)

[English](README.md) | 简体中文

面向单核微控制器与异构多核（AMP）实时核的纯 Rust `no_std` 抢占式实时操作系统与全栈嵌入式固件平台。

GienahOS 在构建期将内核、硬件抽象层（HAL）、设备驱动、按需选配的运行时服务以及至多一个业务应用静态链接为单一确定性固件镜像。各任务共享物理地址空间，由 1000 Hz 优先级抢占调度器统一管理，支持同优先级时间片轮转与优先级继承互斥锁。项目不要求 MMU、UEFI、用户态进程或运行时动态装载器，也不承诺 FreeRTOS 的 API 或 ABI 兼容。

除核心 RTOS 外，仓库还内置双架构 MCU 二级引导器（`STM32F1` 与 `ESP8266`）、面向**算能 CV1812H（华山派）**的 `RV64GC` M 态异构双核（`AMP`）实时核适配（`C906L` 运行 GienahOS、`C906` 运行 Linux）、三套完整垂直产品应用（**Gienah Panel**、**Gienah Node** 与 **Gienah Balance**）、主机侧配套控制端（Rust/Axum/MQTT/SQLite + React 物联网后台与 macOS SwiftUI 蓝牙遥控器），以及无需实板即可执行的 QEMU 全链路回归测试套件。

## 功能特性

- **确定性抢占式 RTOS 内核**：支持 1000 Hz 系统节拍、优先级抢占、同级时间片轮转、优先级继承互斥锁、有界 FIFO 队列、计数信号量、事件组、ISR 安全的 32 位定向任务通知、保持相位的周期任务，以及由 Idle 统一汇总喂养的硬件看门狗。
- **声明式固件选配与构建前预算门禁**：通过 TOML 配置文件声明板卡、引导器、业务应用、驱动与服务。调用 Cargo 前，配置解析器自动校验服务依赖、GPIO/总线冲突、任务槽上限（4–32）、软件定时器容量（1–32）以及 16 字节对齐的堆与动态栈余量。
- **三架构 MCU 与 AMP 异构实时栈**：原生支持 **ARM Cortex-M3**（`STM32F103C8` BluePill / YB-BST01、`STM32F103ZET6` 核心板 V1.3 / 普中 F103-Z400）、**Xtensa LX106**（`ESP8266` 原生裸机内核与 Espressif NONOS SDK 托管双模式）以及 **RISC-V RV64GC**（算能 `CV1812H` 华山派 `XuanTie C906L @ 700 MHz` M 态 AMP 实时核，通过 8 字节 `rtos_cmdqu` 硬件邮箱与 `C906 @ 1.0 GHz` Linux 核通信），配备 CRC 校验 MCU 引导器、`GNUP` 串口分页恢复、`GNBE`/`GNSE` 无线升级容器与免变砖 `fip.bin`（`BLCP_2ND`）打包工具。
- **三套开箱即用的完整产品应用**：
  - **Gienah Panel**（`STM32F103ZET6`）：3.5 寸 480×320 RGB565 TFT 实时监测面板，支持随环境光自动切换深浅主题、XPT2046 触控、MPU6050 六轴卡尔曼滤波与六面校准、5×5 WS2812 点阵、八路灯效、NEC 红外、RTC 闹钟、SPI NOR 文件/循环日志、24C02 偏好存储及 SDIO FAT16/32 TF 卡读写。
  - **Gienah Node**（`ESP8266`）：支持热点配网、带会话鉴权的嵌入式 HTTP 控制台、MQTT 遥测与指令处理、串口 Shell、分片 OTA 暂存，以及通过 USART3 联动的 `STM32 + ESP8266` 双板网关模式（断网期间在 STM32 SRAM 缓存最近 120 条采样，恢复后优先上报实时值再自动逐条补传）。
  - **Gienah Balance**（`YB-BST01 STM32F103C8`）：200 Hz 姿态角度 PD + 轮速位移 PI 双轮自平衡控制（含 `SmoothLoop` 抗抖控制律与原厂 `0327` 对拍兼容实现）、MPU6050 100 Hz DMP 四元数解码、TB6612FNG 电机驱动、可恢复故障状态机及 macOS 经典蓝牙 SPP 遥控器。
- **免实板全栈仿真验证**：在主机单测与 ASan/UBSan C 桥接测试基础上，通过 Cortex-M3、Xtensa 与 64 位 RISC-V（`virt`）指令级 QEMU 验证忙循环抢占、优先级继承、看门狗回滚、AMP 核间邮箱通信、OTA 分片下载、双机 UART 断联补传以及真实浏览器端到端验收。

## 项目状态

> [!IMPORTANT]
> **当前状态：Beta（持续演进的工程与研究平台）。** RTOS 核心、MCU 引导器、QEMU 回归套件以及已适配的 `STM32F103` / `ESP8266` 板级配置均已通过仿真与实板交叉核验；`CV1812H`（`RV64GC` AMP）实时核移植已通过 `qemu-system-riscv64` 及 `BLCP_2ND` / `fip.bin` 打包校验套件验证。内部 crate 接口与 TOML 配置字段在次版本迭代中仍可能调整。

> [!CAUTION]
> **安全边界与机械动力安全提醒：**
> 1. **网络与固件信任边界**：当前引导器与 OTA 仅校验数据完整性（CRC-32/MD5/SHA-256），未实现非对称固件签名、安全启动（Secure Boot）或 TLS 加密传输；嵌入式 HTTP/MQTT 节点仅限部署在隔离或可信局域网内（详见 [SECURITY.md](SECURITY.md)）。
> 2. **平衡车动力安全（`balance` 固件）**：`stm32-yb-bst01` 在 3S 电池冷启动后，从首帧有效 DMP 姿态起即进入闭环出力，**无需蓝牙连接即可能满功率驱动车轮**；跌倒停转后扶正也可能自动恢复出力。首次试车务必先仅用 USB 供电核对轮组方向，接动力电池时确保两轮着地并做好防倒限位；拿起或检修小车前必须先切断物理电源开关。

## 目录

- [快速开始](#快速开始)
- [环境要求](#环境要求)
- [安装与工具链准备](#安装与工具链准备)
- [配置说明](#配置说明)
- [使用方法](#使用方法)
- [架构与目录结构](#架构与目录结构)
- [专题文档与协议](#专题文档与协议)
- [测试与验证](#测试与验证)
- [构建、打包与烧录](#构建打包与烧录)
- [兼容性与运行边界](#兼容性与运行边界)
- [安全](#安全)
- [常见问题与排障](#常见问题与排障)
- [路线图](#路线图)
- [贡献指南](#贡献指南)
- [维护者](#维护者)
- [许可证](#许可证)

## 快速开始

以下最短路径**无需任何物理开发板**，仅需 macOS 或 Linux、标准 `rustup`、Python 3.11+ 与 `qemu-system-arm` 即可完成构建规划、主机单测与 QEMU 实时内核验证。

### 1. 查看内置配置与构建计划

```bash
git clone https://github.com/AllenDEricDAlexander/GienahOS.git
cd GienahOS
make profiles
make plan BOARD=stm32-bluepill PROFILE=core
```

`make plan BOARD=stm32-bluepill PROFILE=core` 预期输出：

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

### 2. 运行主机单元测试与依赖图门禁

```bash
make test
```

该命令在宿主机上完整校验 RTOS 调度与同步原语、FAT 与小文件卷、引导元数据日志、HTTP/MQTT/双机链路协议、嵌入式前端页面资源以及生产固件的单应用依赖图约束。

### 3. 在 QEMU 中启动并验证固件

执行 Cortex-M3 自动化串口断言测试（需安装 `qemu-system-arm`）：

```bash
make test-profile BOARD=stm32-bluepill PROFILE=core
make test-profile BOARD=stm32f103-core PROFILE=panel
```

执行 64 位 RISC-V（`RV64GC` M 态与 `rtos_cmdqu` 模拟 AMP 核间邮箱）自动化断言测试（需安装 `qemu-system-riscv64`）：

```bash
python3 tools/verify/qemu/test_qemu.py riscv64
```

若已配置 ESP8266 Xtensa 工具链与 `qemu-system-xtensa`，可进入交互式 RTOS Shell，或一键拉起 `STM32 + ESP8266 + IoT Server` 双机全栈仿真：

```bash
# 进入交互式 Xtensa RTOS Shell（可依次尝试 help、sys、ps、free、dev、rt-test）
make qemu PROFILE=lab

# 启动双 MCU + Axum/MQTT/React 完整链路（终端会打印本地访问 URL 与临时账号，Ctrl+C 退出）
make qemu-paired
```

## 环境要求

请按实际开发与验证范围安装对应依赖：

| 依赖工具 | 最低版本 | 推荐版本 | 适用范围与说明 |
| --- | --- | --- | --- |
| 宿主机操作系统 | macOS 14 / Linux | macOS 14+ / Ubuntu 24.04 | 构建运行 `Gienah Balance.app` 遥控器需 macOS 14+ 与 Xcode/命令行工具 |
| Rust (`rustup`) | `1.80.0` (MSRV) | 最新 `stable` | [`rust-toolchain.toml`](rust-toolchain.toml) 自动启用 `stable`、`thumbv7m-none-eabi` 与 `riscv64gc-unknown-none-elf` |
| Python | `3.11` | `3.12+` | 使用标准库 `tomllib` 执行配置规划、镜像打包与自动化验证脚本 |
| GNU Make | `3.81` | `4.x` | 仓库根目录统一构建与测试入口 |
| C 编译器 | Clang 15 / GCC 12 | 系统 Clang / GCC | 主机 SDK C 桥接测试要求支持 ASan 与 UBSan |
| QEMU | `8.0` | `9.x` | `qemu-system-arm`（STM32）、`qemu-system-xtensa`（ESP8266）与 `qemu-system-riscv64`（CV1812H） |
| Rust `esp` 工具链 | `1.80.0.0` | `1.80.0.0` + `rust-src` | 仅 `esp8266-*` 构建需要（带 LX106 后端的 `+esp` 工具链） |
| Arduino ESP8266 平台 | `3.x` | `3.1.x` | 提供 `xtensa-lx106-elf-gcc`、NONOS SDK 及 `eboot.elf` |
| Node.js 与 npm | `20.x` | `22 LTS` | 用于嵌入式页面 JS 单测及 `server/iot/frontend` 构建 |
| `uv`（可选） | `0.4+` | 最新版 | 用于 `make test-paired-ui`（Playwright 浏览器验收）及 STM32 串口脚本 |

## 安装与工具链准备

### 1. 基础工作区、ARM Cortex-M3 与 RISC-V RV64GC 环境

```bash
git clone https://github.com/AllenDEricDAlexander/GienahOS.git
cd GienahOS
rustup target add thumbv7m-none-eabi riscv64gc-unknown-none-elf
```

### 2. 可选：QEMU 仿真与 IoT 前端依赖

```bash
# macOS (Homebrew)
brew install qemu node python uv

# 安装 IoT 管理后台前端依赖（用于 web-build、qemu-paired 与浏览器验收）
cd server/iot/frontend && npm ci && cd ../../..
```

### 3. 可选：ESP8266 Xtensa 交叉编译环境

编译 ESP8266 固件需准备：

1. 带 LX106 后端与 `rust-src` 的 Rust `esp`（`1.80.0.0`）工具链（若存在 `~/export-esp.sh` 会自动加载，也可通过 `rustup` `+esp` 调用）。
2. 安装在 `~/Library/Arduino15`（macOS）或 `~/.arduino15`（Linux）下的 Arduino ESP8266 `3.x` 平台包，构建脚本会自动从中检索 `xtensa-lx106-elf-gcc` 与 `eboot`。

验证工具链是否就绪：

```bash
make plan BOARD=esp8266-nodemcu PROFILE=full
make test-profile PROFILE=core
```

## 配置说明

### 支持的板卡（`BOARD`）

未显式指定时，默认配置 `PROFILE=core`，默认目标板卡为 `esp8266-nodemcu`（或由配置 TOML 指定）。

| 板卡标识 | 架构与运行方式 | 存储、外设与引导路径 |
| --- | --- | --- |
| `esp8266-nodemcu` | 原生 Xtensa LX106 抢占式内核 | 4 MiB Flash；常规联网配置自动挂载外接 ESP-AT（GPIO14 TX / GPIO12 RX，38400 波特）；默认 ROM → `eboot` → 应用 |
| `esp8266-onboard-wifi` | Espressif NONOS SDK 回调驱动 Rust 服务 | 使用板载 2.4 GHz Wi-Fi、C 桥接与 lwIP2；SDK 接管调度与看门狗，采用 `eboot`；仅支持硬件构建与主机桥接测试 |
| `stm32-bluepill` | 原生 ARM Cortex-M3 抢占式内核 | `STM32F103C8`（64 KiB Flash、20 KiB SRAM）；支持独立二级引导器；当前 BSP 无网络后端与外部 NOR |
| [`stm32-yb-bst01`](embedded/boards/stm32/yb-bst01/src/bsp.rs) | ARM Cortex-M3（`STM32F103C8`，72 MHz） | 亚博 YB-BST01 v3.0 平衡车底板：MPU6050 DMP、双路编码器（TIM3/TIM4）、TB6612FNG、USART3 蓝牙串口；直启 |
| [`stm32f103-core`](embedded/boards/stm32/f103-core/README.md) | ARM Cortex-M3（`STM32F103ZET6`，72 MHz） | 512 KiB 片内 Flash、64 KiB 片内 SRAM、1 MiB FSMC 外部 SRAM、W25Q128/GD25Q128、24C02、480×320 TFT、XPT2046、SDIO TF、USART1/USART3 |
| [`cv1812h-huashan-pi`](docs/huashan-pi-amp.md) | RISC-V RV64GC M 态 AMP 实时核（`XuanTie C906L @ 700 MHz`） | 算能 CV1812H 华山派：DDR3L 顶部 2 MiB 保留区（`0x8FE0_0000`）、`CLINT`（25 MHz）、`PLIC`、独立 `UART1`（115200 8N1）、`WDT1`、`DW_apb_gpio`、8 通道 `rtos_cmdqu` 硬件邮箱（IRQ 61），与 `C906 @ 1.0 GHz` Linux 异构协同；FSBL `fip.bin`（`BLCP_2ND`）引导 |

### 内置固件配置（`PROFILE`）

执行 `make profiles` 可列出全部内置配置：

| 内置配置 | 选入应用与服务 | 支持范围 |
| --- | --- | --- |
| [`core`](embedded/firmware/core/profiles/core.toml) | Shell、硬件看门狗、默认引导路径（`app = null`） | 两种 ESP8266、`stm32-bluepill`、`stm32f103-core`、`cv1812h-huashan-pi` |
| [`diagnostics`](embedded/firmware/core/profiles/diagnostics.toml) | Shell、队列/定时器演示任务、可选 SSD1306 OLED、RAM 文件卷，直启 | `esp8266-nodemcu`、`stm32-bluepill`、`stm32f103-core`、`cv1812h-huashan-pi` |
| [`huashan-amp`](embedded/firmware/core/profiles/huashan-amp.toml) | `C906L` M 态 AMP 实时 Shell、队列/定时器遥测任务、RAM 文件卷、`WDT1` 看门狗与 `rtos_cmdqu` 核间邮箱（`mbox` 命令集） | `cv1812h-huashan-pi`（华山派 `BLCP_2ND` 实板镜像与 `qemu-system-riscv64`） |
| [`files`](embedded/firmware/core/profiles/files.toml) | Shell、双扇区 Flash 小文件卷、12 KiB 内核堆、3 tick 时间片 | `esp8266-nodemcu`、`stm32f103-core` |
| [`panel`](embedded/firmware/panel/profiles/panel.toml) | `gienah-panel`：触屏监测、四键、声光报警、点阵、八路灯、RTC、NEC 红外、六轴、光敏、Shell、NOR 文件与日志、24C02 偏好、TF 卡，直启 | `stm32f103-core`（普中 F103-Z400 四键板） |
| [`panel-boot`](embedded/firmware/panel/profiles/panel-boot.toml) | 同一 `gienah-panel` 应用，增加单槽 `stm32-loader` 二级引导、`GNUP` 串口升级与中断恢复 | `stm32f103-core`（普中 F103-Z400） |
| [`panel-paired`](embedded/firmware/panel/profiles/panel-paired.toml) | 双板面板：独立 USART3 `panel-link`、通信状态页、采样与远程调光（实板保留单槽引导） | `stm32f103-core`（普中 F103-Z400） |
| [`node-gateway`](embedded/firmware/iot-node/profiles/node-gateway.toml) | 双板网关：独占 UART0 `panel-link`、本地 Web、MQTT、OTA，关闭串口 Shell | 实板：`esp8266-onboard-wifi`；QEMU：LX106 + OpenCores 以太网 |
| [`balance`](embedded/firmware/balance/profiles/balance.toml) | `gienah-balance`：200 Hz 平衡闭环、蓝牙串口控制与遥测、看门狗，配合 [Mac 遥控器](server/balance/macos/) | `stm32-yb-bst01` 实板与 Cortex-M3 QEMU 闭环回放 |
| [`device-only`](embedded/firmware/iot-node/profiles/device-only.toml) | `gienah-node`：本地设备控制、Wi-Fi 扫描、灯效与 Shell（无 Web 和 MQTT） | 两种 ESP8266 |
| [`shell-ota`](embedded/firmware/iot-node/profiles/shell-ota.toml) | `gienah-node`：设备控制 + Shell + OTA，通过串口命令发起升级（无 Web 和 MQTT） | 两种 ESP8266 |
| [`web-only`](embedded/firmware/iot-node/profiles/web-only.toml)、[`mqtt-only`](embedded/firmware/iot-node/profiles/mqtt-only.toml) | `gienah-node`：Shell 搭配 HTTP Web 控制台或 MQTT 客户端之一 | 两种 ESP8266 |
| [`headless`](embedded/firmware/iot-node/profiles/headless.toml) | `gienah-node`：Web 配网与 MQTT，串口仅输出运行日志 | 两种 ESP8266 |
| [`full`](embedded/firmware/iot-node/profiles/full.toml) | `gienah-node`：Web、MQTT、OTA、Shell 与 SSD1306 OLED 完整功能 | 两种 ESP8266 |
| [`lab`](embedded/firmware/iot-node/profiles/lab.toml) | `gienah-node` 完整配置，10 个任务槽，支持虚拟外设注入与压力联调 | `esp8266-nodemcu`（主要用于 QEMU 联调） |
| [`dual-slot`](embedded/firmware/core/profiles/dual-slot.toml)、[`xtensa-trial`](embedded/firmware/core/profiles/xtensa-trial.toml) | 独立加载器、A/B 双固件槽、试启动与看门狗回退 | 仅用于 QEMU 仿真（分别对应 BluePill 与 LX106） |

### 自定义固件 TOML 配置

复制任意 `.toml` 文件即可定制内核容量、驱动与服务组合：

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

规划、仿真验证并构建自定义固件：

```bash
make plan PROFILE=./my-node.toml
make test-profile PROFILE=./my-node.toml
make firmware PROFILE=./my-node.toml
```

**选配与资源校验规则**（[`tools/build/firmware_profile.py`](tools/build/firmware_profile.py)）：

- **单应用约束**：`[app].name` 至多选择一个业务应用（`gienah-node`、`gienah-panel` 或 `gienah-balance`）；系统配置省略该段（`app: null`）。构建器拒绝多应用列表，也禁止将 `demo = true` 遥测示例与业务应用混编。
- **`gienah-node` 可选服务**（应用自动引入 `led-effect` 与 `wifi-scan`）：
  - `shell`：注册 `iot` 串口配置、配网与自检命令。
  - `http-server`：生成前端资源并监听 `80` 端口，提供管理后台与配网入口（未启用时自动跳过前端资源打包）。
  - `mqtt-client`：连接 MQTT Broker，订阅控制指令并上报遥测。
  - `panel-link`：板间 UART 帧封装、会话代数校验与链路诊断。
  - `ota`：暂存升级镜像（需同时启用 `shell` 或 `mqtt-client` 以触发升级）。
- **容量与引脚冲突门禁**：任务槽范围为 `4..=32`，软件定时器为 `1..=32`，系统节拍固定 `1000 Hz`；堆大小按 16 字节对齐，自动计入动态任务栈、分配元数据及至少 `1/8` 空闲余量。存在引脚冲突（如同时启用共用 `GPIO12`/`GPIO14` 的 HSPI 与外接 ESP-AT）时直接报错拦截。查看仿真专用双槽布局请执行 `python3 tools/build/firmware.py plan --profile dual-slot --qemu`。

### IoT 管理后台环境变量

`server/iot/backend`（`gienah-iot-server`）集成 HTTP API/静态控制台、嵌入式 MQTT 3.1.1 Broker 与 SQLite WAL 存储：

| 环境变量 | 必填 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `GIENAH_HTTP_ADDR` | 否 | `0.0.0.0:8080` | HTTP 管理页面、REST API 与 SSE 监听地址 |
| `GIENAH_MQTT_ADDR` | 否 | `0.0.0.0:1883` | 内置 MQTT 3.1.1 Broker TCP 监听地址 |
| `GIENAH_ADMIN_USER` | 否 | `admin` | 初始管理员用户名 |
| `GIENAH_DEFAULT_PASSWORD` | 否 | `123456` | 初始引导密码（首次登录强制要求改密；非本机测试环境请务必覆盖） |
| `GIENAH_AUTH_STORE` | 否 | `./data/auth.json` | 认证凭证与会话摘要持久化路径（设为空字符串 `""` 时仅驻留内存） |
| `GIENAH_PANEL_STORE` | 否 | `./data/panel.sqlite` | 双板遥测、分钟聚合、通信事件与命令的 SQLite 数据库路径（`""` 为内存库） |
| `GIENAH_FRONTEND_DIST` | 否 | `../frontend/dist` | React 前端构建产物静态目录路径 |

```bash
export GIENAH_DEFAULT_PASSWORD="<请替换为高强度初始密码>"
make server-iot-build
make server-iot-run
```

## 使用方法

### 1. 运行时交互式 Shell 与系统诊断

通过 `make qemu PROFILE=...` 或实板串口终端（STM32 `USART1` 为 `115200 8N1`，ESP8266 可用 `make monitor-esp8266`）可执行以下诊断与控制命令：

| 命令分组 | 常用命令 | 功能说明 |
| --- | --- | --- |
| 内核与内存 | `ps`、`free`、`sys`、`uptime` | 查看任务基础/继承优先级、栈水位、最大空闲堆块、分配失败计数与动态栈回收状态 |
| 实时性指标 | `sys periodic`、`sys timers`、`sys watchdog` | 查看周期任务完成数/跳过数/最大启动延迟与耗时、定时器合并周期与派发延迟、各看门狗心跳年龄与预算 |
| 设备与总线 | `dev`、`dev scan`、`dev detach disp0`、`gpio`、`pwm`、`adc`、`i2c scan` | 探测或卸载设备（旧句柄自动失效），按板级引脚与总线保留关系操作外设 |
| ZET6 板级自检 | `board keys`、`board led1 on`、`board lcd`、`board eeprom 0`、`board sram` | 检查四键、LED、TFT 动画/状态页（`board lcd logo` / `monitor`）、24C02 与 1 MiB 外部 SRAM（`board sram check`） |
| Gienah Panel | `panel status`、`panel next/prev/sos/off`、`stats`、`io`、`rtc`、`vision` | 切换 DS0 灯效与循环 SOS 声光报警，控制点阵与八路灯（`io mode chase`、`io page vision`）、OpenMV4 H7 视觉调度（`vision recog/detect/idle/enroll/clear`）及本地时钟/每日闹钟 |
| 面板传感器 | `sensors`、`sensors raw`、`sensors cal`、`sensors zero/six/save`、`sensors auto/dark/light` | 对比原始与卡尔曼滤波数据、静止校零、六面采集标定并写入 24C02、切换环境光深浅主题 |
| 存储与 TF 卡 | `parts`、`fs info/ls/write/cat/rm/sync`、`board log`、`tf info/ls/read/log` | 管理双扇区 Flash 小文件卷、64 KiB NOR 循环日志及 SDIO FAT16/32 根目录 `8.3` 短文件名读写 |
| IoT 与引导器 | `iot status`、`iot wifi <ssid> <pwd>`、`iot mqtt <ip> [port]`、`iot selftest`、`boot` | 串口配网（回显遮蔽密码，串口线仍为明文）、节点自检、查看引导槽位与试启动状态 |
| AMP 核间邮箱（`CV1812H`） | `mbox status`、`mbox send`、`mbox poll`、`mbox sim-linux` | 查看 `C906B`↔`C906L` 8 通道 `rtos_cmdqu` 邮箱统计、收发 8 字节 `cmdqu_t` 消息，或在 QEMU 中注入模拟 Linux 请求 |
| QEMU 仿真注入 | `rt-test`、`plug oled off/on`、`sim-iot web-flow`、`sim-iot mqtt-ops`、`button down/up` | 执行抢占与多锁优先级继承自测，驱动虚拟外设插拔、HTTP/MQTT 联调与按键长短按注入 |

### 2. STM32F103ZET6 与普中 F103-Z400（`Gienah Panel`）

```bash
# 在 QEMU 中注入按键电平、光照与传感器数据并自动校验状态机
make test-profile PROFILE=panel

# 构建直启固件或带二级引导串口升级的固件
make firmware BOARD=stm32f103-core PROFILE=panel
make firmware BOARD=stm32f103-core PROFILE=panel-boot
```

- 将 `target/firmware/stm32f103-core/panel/hardware/direct/factory.hex` 写入开发板（或将 `factory.bin` 烧录至 `0x08000000`），通过板载 `USB_TTL`（核对 `RX ↔ PA9`、`TX ↔ PA10` 跳帽）以 **115200 8N1** 打开串口。
- 上电后 3.5 寸 TFT 先逐行显示硬件自检结果，播放 3 秒 72 MHz 欧泊流光与星尘动画，随后进入随光照自动切换深浅配色的实时状态页（底部可切换「监测」「外设控制」「时间」）。
- 实体按键：**KEY0** / **KEY1** 正反向循环慢闪、快闪、双闪、常亮；**KEY2** 启动/退出三短三长三短 SOS 声光联动；**KEY_UP** 关灯静音或消除当日闹钟提醒。
- 上电静置约 3 秒自动完成陀螺仪校零；首次上板可通过 `sensors six` 与 `sensors save` 将六面校准参数持久化至 24C02。点阵接线、`PA1` 电位器/电容键 `J8` 跳帽及存储分区详见 [STM32F103ZET6 核心板与上板指南](embedded/boards/stm32/f103-core/README.md)。

### 3. STM32 + ESP8266 双板联动与 IoT 后台

双机方案通过 `USART3`（STM32）与 `UART0`（ESP8266）互联：STM32 负责硬实时采集、TFT 与点阵交互，ESP8266 负责 Wi-Fi、本地 Web 与 MQTT 传输；还可通过 `USART2`（`PA2/PA3`，`230400 8N1`）接入可选的 **OpenMV4 Cam H7（`OV7725`）** 视觉协处理器（[`openmv/main.py`](embedded/boards/stm32/f103-core/openmv/main.py)），在 3.5 寸 TFT `摄像头` 页、ESP8266 局域网网页与 IoT Server 控制台同步呈现 `80×60 RGB332` 彩色画面与人脸识别结果，并支持三端双向模式/录入调度与本地蜂鸣器短鸣联动。当 Wi-Fi 或 Server 中断时，STM32 在当前串口会话中保留最近 **120 条采样**，网络恢复后优先上报实时读数，再逐条异步补传并精确对齐采集时间戳。

```bash
# 本机一键体验双 MCU + IoT Server + Web 控制台完整链路（不访问实板）
make qemu-paired

# 按面板时钟模拟断网 83 秒，验证恢复后的实时优先上报、历史补传与去重
python3 -B tools/verify/qemu/test_paired_system.py --outage-seconds 83

# 构建双机各自的实板硬件镜像
make firmware PROFILE=panel-paired
make firmware PROFILE=node-gateway
```

详细接线、环境准备与接口语义参见 [双板接线、工具与验收](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md) 与 [Gienah Server 双板控制与诊断说明](server/iot/backend/README.md)。

### 4. 亚博 YB-BST01 双轮平衡车与 macOS 遥控器（`Gienah Balance`）

```bash
# 在 Cortex-M3 QEMU 中运行 0327 控制回放与 200 Hz 闭环仿真模型
make test-profile PROFILE=balance

# 构建并以「本地演示」模式打开 macOS SwiftUI 蓝牙遥控器（需 macOS 14+）
make server-balance-build
open 'target/Gienah Balance.app' --args --demo

# 构建实车固件（需本机准备亚博 0327 参考资料以生成 MPU6050 DMP 程序）
make firmware PROFILE=balance
```

实车上电前请严格阅读 [Gienah Balance 平衡车手册](embedded/firmware/balance/README.md)，按步骤在仅接 Burn USB 的锁定状态下核对 `M1`（右轮）与 `M2`（左轮）编码器极性及台架点动报告。

### 5. 算能 CV1812H 华山派 AMP 异构双核（`C906L` RTOS + Linux）

在华山派第二颗 64 位 RISC-V 核心 `XuanTie C906L @ 700 MHz`（`BLCP_2ND` 位于 `0x8FE0_0000..0x9000_0000`，独占 40 针排针 `UART1 @ 0x0415_0000` `115200 8N1`、`WDT1` 及 `0x0190_0000` 8 通道 `rtos_cmdqu` 硬件邮箱）上运行 GienahOS，与主核 `C906 @ 1.0 GHz` 上的官方 Sophgo/华山派 Linux 异构协同：

```bash
# 查看 AMP 构建计划并在 qemu-system-riscv64 中执行自动化回归断言
make plan BOARD=cv1812h-huashan-pi PROFILE=huashan-amp
python3 tools/verify/qemu/test_qemu.py riscv64

# 启动交互式 RV64GC QEMU Shell 或构建实板 BLCP_2ND (cvirtos.bin) 镜像
make qemu-huashan PROFILE=huashan-amp
make build-huashan PROFILE=huashan-amp

# 预览或重新打包 TF 卡 fip.bin（上卡前务必将 FAT32 分区原 fip.bin 备份为 fip.bin.bak！）
make pack-huashan-fip PROFILE=huashan-amp
```

双核物理地址划分、8 字节 `cmdqu_t` 核间协议、Mode A/B `fip.bin` 打包命令及 5 秒 SD 卡改名回退流程详见 [算能 CV1812H（华山派）AMP 架构与部署指南](docs/huashan-pi-amp.md)。

### 6. 按模块快速编译与单元测试

`rtos/services` 不依赖具体业务应用，`embedded/apps` 也不依赖底层固件板级包，可直接在宿主机按特性快速检查：

```bash
cargo check -p gienah-service --no-default-features --features http-server
cargo test -p gienah-node --features web
cargo test -p gienah-node --features shell,web,mqtt,ota
```

## 架构与目录结构

```mermaid
flowchart TB
    subgraph Host["主机控制端与工程工具链"]
        IoTServer["server/iot<br/>Axum + 内置 MQTT Broker + SQLite + React"]
        MacRemote["server/balance/macos<br/>SwiftUI 经典蓝牙 SPP 遥控器"]
        Tools["tools/<br/>配置规划、镜像打包、串口烧录与 QEMU 验证套件"]
    end

    subgraph Embedded["embedded/ — 板级与产品固件层"]
        Firmware["embedded/firmware<br/>TOML 固件配置与启动任务编排"]
        Apps["embedded/apps<br/>gienah-panel | gienah-node | gienah-balance"]
        Boards["embedded/boards<br/>stm32/{bluepill,f103-core,yb-bst01} | esp8266/{nodemcu,onboard-wifi} | riscv64/huashan-pi"]
    end

    subgraph RTOS["rtos/ — MCU 与 AMP 实时操作系统核心层 (no_std)"]
        Services["rtos/services<br/>shell, tft-display, led-effect, http-server, mqtt-client, panel-link, ota"]
        OS["rtos/os<br/>周期任务、12 槽设备与资源锁、软件定时器、小文件卷、看门狗"]
        Drivers["rtos/drivers<br/>MPU6050+DMP, SSD1306, XPT2046, TB6612, W25Q128, FAT, ESP-AT, BLE"]
        Kernel["rtos/kernel<br/>1000 Hz 抢占调度器、32 位定向通知、互斥锁/队列/信号量、堆分配器"]
        HAL["rtos/hal & rtos/bootloader<br/>stm32f1、esp8266 与 cv1812h HAL、CRC 二级引导器、UART/OTA/FIP 容器"]
    end

    IoTServer <-->|"HTTP / MQTT"| Apps
    MacRemote <-->|"Bluetooth SPP"| Apps
    Tools -->|"规划、构建与回归"| Firmware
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

### 顶层目录分工

```text
GienahOS/
├── rtos/                        # MCU 实时操作系统内核与基础层 (no_std)
│   ├── bootloader/              # common、stm32、esp8266 二级引导与镜像校验
│   ├── kernel/                  # 抢占调度、上下文切换、同步原语与堆分配器
│   ├── hal/                     # core 抽象接口及 stm32f1、esp8266、cv1812h 芯片寄存器实现
│   ├── os/                      # core 运行时服务与 facade 板级兼容入口
│   ├── drivers/                 # 显示、输入、电机、网络、传感器、串口与 storage/fat 驱动
│   ├── services/                # 按需启用的 TFT 显示、灯效、HTTP、MQTT、panel-link、Shell、OTA
│   └── sim/                     # 仅测试使用的虚拟外设与协议对端
├── embedded/                    # 板级支持包、业务应用与固件选配层
│   ├── apps/                    # panel、node、balance 三个独立产品应用
│   ├── firmware/                # core、panel、iot-node、balance 配置与启动编排
│   ├── boards/                  # esp8266/*、stm32/{bluepill,f103-core,yb-bst01} 与 riscv64/huashan-pi
│   └── examples/telemetry/      # 可选的队列与定时器遥测示例（diagnostics 配置启用）
├── server/                      # 主机侧配套控制端与管理后台
│   ├── iot/                     # backend (Rust/Axum/MQTT/SQLite) 与 frontend (React/Vite)
│   └── balance/macos/           # 平衡车 macOS SwiftUI 蓝牙遥控器
└── tools/                       # 构建、打包、烧录与自动化验证工具链
    ├── build/                   # 配置解析、固件构建与独立 Xtensa 发布工作区
    ├── image/                   # STM32 / ESP8266 / CV1812H BLCP_2ND 镜像与升级容器打包
    ├── flash/                   # 串口烧录、GNUP 在线升级、CV1812H FIP 暂存打包与实板自检
    └── verify/                  # unit 主机单测、qemu 系统回归、balance 闭环与对拍验证
```

| 模块路径 | 核心职责 |
| --- | --- |
| [`rtos/bootloader/`](rtos/bootloader/README.md) | 镜像完整性校验、双页引导元数据日志、选槽与试启动确认（`common`、`stm32`、`esp8266` 各平台独立链接） |
| [`rtos/kernel/`](rtos/kernel/src/lib.rs) | CPU 上下文切换、中断临界区、抢占调度、[32 位定向通知](rtos/kernel/src/scheduler/notification.rs)、有界队列、信号量、优先级继承互斥锁与堆分配器 |
| [`rtos/hal/`](rtos/hal/core/src/lib.rs) | 平台无关硬件抽象（`core`）及 `stm32f1`、`esp8266`、[`cv1812h`](rtos/hal/cv1812h/src/lib.rs) 时钟、引脚、串口、定时器、Flash 与 AMP 核间邮箱实现 |
| [`rtos/os/core/`](rtos/os/core/src/lib.rs) | [保持相位的周期任务](rtos/os/core/src/periodic.rs)、12 槽设备表、引脚/IRQ/I²C 资源保留表、协作式 I/O 超时、软件定时器、事件组、小文件卷与看门狗汇总 |
| [`rtos/os/facade/`](rtos/os/facade/src/lib.rs) | 板级兼容入口，导出 `gienah_os::device`、`drivers` 以及按特性启用的 `shell`、`iot` 接口 |
| [`rtos/drivers/`](rtos/drivers/lib.rs) | SSD1306、XPT2046、MPU6050（含 DMP）、TB6612FNG、W25Q128、[FAT](rtos/drivers/storage/fat/Cargo.toml)、串口 AT Wi-Fi、BLE 与 ESP-AT 多连接驱动 |
| [`rtos/services/`](rtos/services/lib.rs) | 按需启用的 [TFT 显示](rtos/services/interaction/tft-display/mod.rs)、灯效、[HTTP 服务器](rtos/services/net/http-server/runtime.rs)、[MQTT 客户端](rtos/services/net/mqtt-client/runtime.rs)、[双机串口链路](rtos/services/net/panel-link/mod.rs)、Wi-Fi 扫描、Shell 与 OTA |
| [`embedded/apps/`](embedded/apps/) | 独立 `no_std` 业务产品包：[`panel`](embedded/apps/panel/src/lib.rs)、[`node`](embedded/apps/node/src/lib.rs) 与 [`balance`](embedded/apps/balance/src/lib.rs) |
| [`embedded/firmware/`](embedded/firmware/) 与 [`boards/`](embedded/boards/) | TOML 选配清单、RTOS 任务或 SDK 轮询启动编排、引脚保留、复位向量、硬件看门狗及[引导确认](embedded/boards/boot_check.rs) |
| [`server/`](server/iot/backend/README.md) 与 [`tools/`](tools/build/firmware.py) | 双板管理后台（前后端）、macOS 平衡车遥控器、固件规划编译器、镜像打包、烧录工具与自动化验收套件 |

## 专题文档与协议

深入实现细节、硬件接线与通信协议请参阅各模块专题文档：

- **RTOS 编程与排障指南**：[GienahOS RTOS 使用指南](rtos/os/README.md) — 任务间通信选型、ISR 唤醒模式、周期相位与跳过统计、Shell 延迟排查。
- **引导器与 Flash 分区布局**：[MCU 引导器与串口升级说明](rtos/bootloader/README.md) 及 [Xtensa QEMU 加载器说明](rtos/bootloader/esp8266/README.md)。
- **STM32F103ZET6 核心板与普中 F103-Z400**：[上板接线、面板存储与实测指南](embedded/boards/stm32/f103-core/README.md)。
- **STM32 + ESP8266 双板联动系统**：[双板接线、工具与验收手册](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md)。
- **双轮平衡车控制与协议**：[Gienah Balance 固件与硬件校准指南](embedded/firmware/balance/README.md) 及 [蓝牙串口通信协议](embedded/firmware/balance/PROTOCOL.md)。
- **算能 CV1812H（华山派）AMP 异构双核移植**：[华山派 RV64GC AMP 架构、`rtos_cmdqu` 核间邮箱与免变砖 `fip.bin` 部署指南](docs/huashan-pi-amp.md)。
- **嵌入式页面与主机后台接口**：[Gienah Node 嵌入式前端资源说明](embedded/apps/node/assets/README.md) 及 [Gienah Server 双板控制与诊断文档](server/iot/backend/README.md)。

## 测试与验证

```bash
make test                # 主机 Rust 单测、特性矩阵、前端 JS 单测、C 桥接 ASan/UBSan 与 Python 依赖图检查
make test-runtime        # 逐配置构建镜像，在 Cortex-M3 与 Xtensa QEMU 中驱动串口与虚拟客户端断言
make test-bootloader     # 双架构独立引导器试启动、看门狗回滚、损坏镜像与逐字节中断日志恢复测试
make test-qemu           # 运行时与引导器 QEMU 完整回归（test-runtime + test-bootloader）
make test-images         # 硬件镜像格式校验与两种完整 OTA 升级包的模拟 TCP 分片下载核验（无烧录）
make test-panel-link     # 双板 UART 协议分片、坏帧 CRC、丢包、单向断线及重启恢复测试
make test-paired         # 双产品镜像 + 虚拟 UART + 真实 TCP/MQTT + HTTP + SQLite + TFT 显存像素校验
make test-paired-ui      # 在 test-paired 基础上执行真实 Chromium 浏览器端到端验收（需 uv 与本机 Chrome）
make server-iot-test     # IoT 后台回环 MQTT/HTTP/SQLite/会话鉴权/分钟聚合测试
make server-balance-test # macOS 平衡车遥控器 Swift 协议与状态机单测（仅 macOS）
make check               # 发布前完整主机、QEMU 与硬件镜像打包回归门禁
make test-stress         # 扩展压力测试：三平台各 100 轮 rt-test、100 轮 NOR 重挂载与 ≥90 秒虚拟时间 IoT 联合负载
```

**仿真覆盖与实板边界**：

- QEMU 直接执行编译出的 ARM（`lm3s6965evb / cortex-m3`）、Xtensa（`lx60-nommu / lx106`）与 64 位 RISC-V（`virt / rv64`）CPU 指令、时钟中断、抢占上下文切换，并将 `ps` 实际任务与栈水位逐项对照 `manifest.json`。
- 虚拟外设、AT 对端、Broker 与 Flash 窗口属于确定性测试替身（测试日志分别保存在 `target/firmware/stress/`、`target/paired-qemu/`、`target/bootloader-test/`）。
- 真实 2.4 GHz 射频、串口电气时序、掉电 Flash 擦写、传感器机械噪声、TB6612 逻辑电平余量及 TFT 实际观感仍须在实物开发板上独立验收。

## 构建、打包与烧录

### 构建固件产物

```bash
make firmware BOARD=esp8266-nodemcu PROFILE=full
make firmware BOARD=esp8266-onboard-wifi PROFILE=headless
make firmware BOARD=stm32-bluepill PROFILE=core
make firmware BOARD=stm32f103-core PROFILE=diagnostics
make firmware BOARD=stm32f103-core PROFILE=panel
make firmware PROFILE=balance
make build-huashan PROFILE=huashan-amp
```

构建产物统一输出至 `target/firmware/<板卡>/<配置>/<hardware 或 qemu>/<引导方式>/`：

- `manifest.json`：记录选入的应用、服务、驱动、各任务栈容量、内核参数、ELF 段尺寸、文件长度及 SHA-256 摘要（注：动态任务栈已计入内核堆预算，评估总内存时请勿与静态 RAM 重复相加）。
- `factory.bin` / `factory.hex` / `cvirtos.bin`：`hardware/` 目录下用于首次整片烧录或 `BLCP_2ND` 注入的完整镜像。
- `update.bin`：启用 `eboot` OTA 或 `stm32-loader` 时生成的升级包容器。

> [!WARNING]
> **严禁将 `qemu/` 目录下的仿真镜像烧入物理开发板。** 仿真镜像链接了虚拟内存布局与测试钩子；实板烧录请务必使用 `target/firmware/<板卡>/<配置>/hardware/...` 下的产物。

### STM32 烧录与串口升级

- **首次上板烧录（`panel`、`diagnostics`、`core`、`panel-boot`）**：通过 SWD 或 ISP 写入 `factory.hex`（自带地址），或将同目录 `factory.bin` 烧录至起始地址 `0x08000000` 并开启回读校验。
- **串口在线升级（`panel-boot` / `panel-paired`）**：关闭串口监视器，启动宿主机升级脚本后再按开发板 RESET 键，引导器会在 `USART1`（`115200 8N1`）开启 1.5 秒 `GNUP` 握手窗口：

```bash
uv run tools/flash/stm32_serial_update.py \
    target/firmware/stm32f103-core/panel-boot/hardware/stm32-loader/update.bin \
    --port /dev/cu.usbserial-XXXX
```

### ESP8266 探测与烧录

烧录命令会覆盖目标 ESP8266 的引导区与应用区，执行前请先核对 4 MiB Flash 容量与实际串口设备名：

```bash
make probe-esp8266
make flash BOARD=esp8266-onboard-wifi PROFILE=full PORT=/dev/cu.usbserial-XXXX
make monitor-esp8266 PORT=/dev/cu.usbserial-XXXX
```

基于 `PROFILE` 的配置构建会在缓存目录创建独立的 [Xtensa Cargo 工作区](tools/build/xtensa_release.py)，保留 v3 锁文件并归一化固件内源码路径以保证 `factory.bin` 哈希可复现，且**绝不读取 `.env` 或注入本机网络凭据**。旧兼容入口 `make image-esp8266-wifi` 及 `make flash-esp8266-wifi` 会读取本地 `.env` 编入默认 Wi-Fi 凭据，请勿对外分发该类镜像。

### 华山派（`CV1812H`）TF 卡 `fip.bin` 打包与零变砖回退

华山派通过 TF 卡 `FAT32` 引导分区上的 `fip.bin` 将 `cvirtos.bin`（`BLCP_2ND`）装载至 `0x8FE0_0000`，无需擦写板载闪存。替换前请务必在 `FAT32` 分区将原厂 `fip.bin` 备份为 `fip.bin.bak`，出现异常只需将 SD 卡插回电脑改名即可在 5 秒内恢复：

```bash
# Mode A：调用算能 SDK fiptool.py 原子生成新 fip.bin（不修改原始 BASE_FIP）
make pack-huashan-fip PROFILE=huashan-amp \
    FIPTOOL=/path/to/cvi_mmf_sdk/fsbl/plat/cv181x/fiptool.py \
    BASE_FIP=/path/to/orig_fip.bin

# Mode B：本机无算能 SDK 时导出 cvirtos.bin、元数据与标准部署指令包
make pack-huashan-fip PROFILE=huashan-amp STAGE_DIR=target/huashan-stage
```

U-Boot 校验命令与双串口联调细节请参阅 [华山派 AMP 部署指南](docs/huashan-pi-amp.md)。

## 兼容性与运行边界

| 板卡目标 | 运行时模型 | 实板引导与升级方式 | QEMU 仿真模型 | 当前状态 |
| --- | --- | --- | --- | --- |
| `esp8266-nodemcu` | 原生抢占式 RTOS (`no_std`) | ROM → `eboot`（`GNBE` 960 KiB OTA）或直启 | `lx60-nommu` (`lx106`) | 稳定维护 |
| `esp8266-onboard-wifi` | NONOS SDK 回调托管 | ROM → `eboot`（`GNSE` 960 KiB OTA） | 主机 C 桥接测试（双机网关在 QEMU 使用 LX106 对端） | 稳定维护 |
| `stm32-bluepill` (`F103C8`) | 原生抢占式 RTOS (`no_std`) | 12 KiB 引导器 + 50 KiB 单应用槽 + 2×1 KiB 元数据页 | `lm3s6965evb` (`cortex-m3`) | 稳定维护 |
| `stm32f103-core` (`F103ZET6`) | 原生抢占式 RTOS (`no_std`) | 直启，或 16 KiB 引导器 + 492 KiB 单槽 + 2×2 KiB 元数据页（`GNUP` 串口升级） | `lm3s6965evb` / `stm32vldiscovery` | 实板已验收 |
| `stm32-yb-bst01` (`F103C8`) | 原生抢占式 RTOS (`no_std`) | `0x08000000` 直启 | `lm3s6965evb` 200 Hz 闭环模型 | 实板已验收 |
| `cv1812h-huashan-pi` (`C906L`) | 原生抢占式 RTOS (`no_std`，`RV64GC` M 态 AMP) | 算能 FSBL `fip.bin` → `BLCP_2ND` @ `0x8FE0_0000`（TF 卡 `FAT32`） | `virt` (`rv64`) + 8 通道模拟核间邮箱 | QEMU 与 FIP 已验证 |

关键运行边界说明：

- **单槽实板升级与断电边界**：硬件 ESP8266 的 OTA 暂存区为 `0x100000..0x1effff`（960 KiB），`eboot` 采用原地覆盖复制，搬运期间若断电无第二备份槽自动回滚；物理 STM32 二级引导同样采用单应用槽（`dual-slot` A/B 自动回滚仅用于 QEMU 仿真；STM32 `GNUP` 串口升级若中途断电，重启后会安全停留在串口恢复模式等待重传，不会触碰外部 NOR 与 EEPROM）。
- **小文件卷与存储边界**：内置 `os/core/fs` 文件卷面向小块设备状态持久化，在两个独立 4 KiB NOR 扇区间原子交替提交（ZET6 支持 16 个文件 × 232 B；其余配置为 4 个文件 × 96 B；单层 ASCII 文件名 ≤ 16 B，最多同时打开 4 个句柄），不提供通用 POSIX 目录树或大文件存储。
- **热点配网回退机制**：带 Web 的 ESP8266 在无配网记录时开放 `ESP8266-IoT-Setup`（默认 `http://192.168.4.1/login`），提交配网后先持久化配置并在 HTTP 响应结束后发起连接；若关联失败或 20 秒内未获取地址，自动恢复配置热点。

## 安全

请**不要**在公开 GitHub Issue 中披露安全漏洞。关于信任模型、部署安全注意事项以及私密漏洞报告渠道，请参阅 [SECURITY.md](SECURITY.md)。

## 常见问题与排障

### 1. 构建 ESP8266 时提示找不到 `xtensa-lx106-elf-gcc` 或 `eboot.elf`

确认已安装带 `rust-src` 的 Rust `esp` 工具链（`~/export-esp.sh` 或 `rustup` `+esp`），且 Arduino ESP8266 `3.x` 平台已安装在 `~/Library/Arduino15/packages/esp8266`（macOS）或 `~/.arduino15/packages/esp8266`（Linux）目录下。

### 2. 执行 `make plan` 报引脚冲突或 `heap_bytes` 不足

`firmware_profile.py` 会在编译前拦截不安全选配：例如同时启用共用 `GPIO12`/`GPIO14` 的 `HSPI` 与外接 `ESP-AT`，或 `kernel.heap_bytes` 低于动态任务栈所需的 `heap_min_bytes`。请按报错提示调整 `heap_bytes`（16 字节整数倍）或精简冲突驱动/服务后重新运行 `make plan PROFILE=<配置文件>`。

### 3. 周期任务 `skipped` 计数持续增长或触发看门狗复位

打开串口 Shell 依次执行 `ps`、`free`、`sys periodic`、`sys timers` 与 `sys watchdog`：

- 在 `sys watchdog` 中对比各客户端的 `age_ticks` 与 `budget_ticks`（首个超时的心跳源会锁存至硬件复位）。
- 在 `sys periodic` 中区分 `max_start_delay_ticks`（高优先级任务占用或关中断过长导致启动推迟）与 `max_elapsed_ticks`（执行与阻塞总耗时）。详见 [RTOS 使用指南](rtos/os/README.md)。

### 4. STM32 `panel-boot` 串口升级中途断线或断电

擦写开始后旧应用校验尾部已被置为无效，复位后 `stm32-loader` 会无限期停留在 `USART1`（`115200 8N1`）`GNUP` 等待状态。重新执行 `stm32_serial_update.py` 并按一次 RESET 即可完整重传恢复，外部 SPI NOR 文件与 24C02 校准记录不受影响。

### 5. 平衡车仅接 Micro-USB 时电机保持锁定不出力

这是预期的硬件安全联锁：`stm32-yb-bst01` 冷启动仅在检测到 `VM` 处于 3S 动力电池电压窗口（`10.2–13.35 V`）时才自动闭环接管；仅 USB 供电（`VM ≈ 3.3–3.5 V`）会锁定 `0.0%` PWM，便于在桌面安全手转车轮核对编码器极性。

## 路线图

- [x] 支持 ARM Cortex-M3、Xtensa LX106 与 64 位 RISC-V（`RV64GC` M 态）的 1000 Hz 纯 Rust `no_std` 抢占式内核
- [x] 带引脚冲突、任务槽与堆预算静态校验的 TOML 固件配置编译器
- [x] 单/双槽 CRC 二级引导器、`GNUP` 串口分页恢复与 `GNBE`/`GNSE` OTA 容器
- [x] 三套垂直产品固件（`Gienah Panel`、`Gienah Node`、`Gienah Balance`）及 `STM32 + ESP8266` 断网补传链路
- [x] 算能 `CV1812H`（华山派 `C906L`）AMP 异构实时核移植、`rtos_cmdqu` 硬件邮箱通信与 `BLCP_2ND` `fip.bin` 打包工具链
- [x] 覆盖运行时、引导故障注入、压力重挂载与真实浏览器联调的 QEMU 自动化套件
- [ ] `rtos/bootloader` 非对称密码学固件签名校验（Ed25519/ECDSA）与硬件防回滚计数
- [ ] MQTT 设备接入双向认证、TLS 加密传输与生产环境网关部署加固
- [ ] 基于 `stm32f103-core` 外部 SPI NOR Flash 的实板双槽 A/B 自动回滚
- [ ] 扩展 Cortex-M4F 与独立单核 RISC-V（`RV32IMAC`）MCU 硬件抽象层适配

## 贡献指南

欢迎提交 Issue 与 Pull Request！参与开发前请先阅读 [CONTRIBUTING.md](CONTRIBUTING.md)，了解四层架构单向依赖约束、MSRV（`1.80.0`）兼容要求、Conventional Commits 提交规范以及提交前必跑的 `make test` / `make test-qemu` 验证清单。

## 维护者

- [@AllenDEricDAlexander](https://github.com/AllenDEricDAlexander) — 系统架构、RTOS 内核、嵌入式固件与自动化验证工具链

## 许可证

本项目基于 [MIT License](LICENSE) 开源（`SPDX-License-Identifier: MIT`）。
