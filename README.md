# GienahOS

**GienahOS** 是一个面向嵌入式设备、采用 **五层微内核 + 热插拔外设架构**、用 **100% 纯 Rust (`no_std`)** 从零实现的类 **FreeRTOS** 实时操作系统，原生支持 **ESP8266EX (Xtensa LX106)** 与 **STM32F103 (ARM Cortex-M3)**。

---

## 核心特性

1. **纯粹微内核 (`gienah-kernel`)**
   - `O(1)` 优先级位图抢占 + 同优先级时间片轮转调度、任务挂起/恢复、`delay_until` 零漂移周期延时、`0xA5` 栈水位线与 Canary 溢出保护。
   - 核心 IPC：`Queue<T, N>`、`BinarySemaphore` / `CountingSemaphore`、**带优先级继承的 `Mutex<T>`**。
   - `heap_4` 相邻空闲块合并动态分配器（适配 Rust `GlobalAlloc`，支持 `Vec`/`Box`/`Arc`）。

2. **完备板载 IO 与总线抽象 (`gienah-hal` / `esp8266-hal` / `gienah-stm32f1-hal`)**
   - **GPIO Bank**：运行时引脚模式切换（浮空输入/上拉输入/推挽输出/硬件开漏输出）、读写与翻转，内置芯片关键引脚保护（自动拦截 ESP8266 SPI Flash `GPIO6..11` 与 STM32 SWD `PA13..14`）。
   - **PWM 控制器**：统一千分比占空比（`0..=1000` 对应 `0.0%..100.0%`，零软浮点开销）与频率调节；ESP8266 基于硬件 Sigma-Delta 发生器，STM32F103 基于硬件 `TIM2` 四通道 PWM。
   - **ADC 模拟采集**：ESP8266 10-bit SAR ADC（原生 `TOUT` 与 NodeMCU `A0` 分压双通道 mV 换算），STM32F103 12-bit `ADC1`（10 通道）。
   - **通用 I2C / SPI 总线**：跨芯片硬件开漏 `SoftI2c`（带时钟延展与 7-bit 热插拔地址扫描）+ `SoftSpi` + ESP8266 硬件 `HSPI`。

3. **热插拔外设框架与内置扩展驱动 (`gienah-os::device` & `gienah-os::drivers`)**
   - **自适应插拔生命周期 (`UNMOUNTED` / `OFFLINE` / `ONLINE`)**：无论板子是裸板，还是外接了 OLED 屏幕、Wi-Fi 模块或蓝牙模块，**同一份固件二进制无需重编即可自适应运行**：
     - 硬件未挂载或未插线时，`probe_all()` 自动标记为 `UNMOUNTED` / `OFFLINE`，上层业务调用优雅返回 `Err(HalError::NotAttached)`，绝不卡死或崩溃；
     - 运行中途插上外设后，在串口终端执行 `dev scan` 即可热探测上线（运行中拔掉 I2C 屏幕也会在收到 `NACK` 时自动降级回 `OFFLINE`）。
   - **内置通用扩展驱动**：
     - `Ssd1306SharedI2c`：零帧缓冲（0 字节显存占用）`128x64` I2C OLED 屏幕驱动（内置 5x7 ASCII 字库，与传感器安全复用 `i2c0` 总线）。
     - `AtWifiDriver<S>`：通用串口 `AT` Wi-Fi 协处理器模块驱动。
     - `AtBleDriver<S>`：通用串口 `AT` 蓝牙/BLE 透传模块驱动（兼容 HM-10 / JDY-31 / HC-08 等）。

---

## 交互式串口 Shell 命令速查 (`115200 8N1`)

| 命令 | 说明与示例 |
| --- | --- |
| `help` / `ps` / `free` / `uptime` | 查看系统命令、任务栈水位线表、RTOS 堆内存统计、运行时间与上下文切换数 |
| `dev` / `dev scan` / `dev detach <X>` | 查看所有板载与扩展外设槽位状态（`ONLINE`/`OFFLINE`/`UNMOUNTED`），或热插拔重扫 |
| `gpio mode <pin> <in\|up\|out\|od>` | 动态配置引脚模式，如 `gpio mode 4 out` |
| `gpio set <pin> <0\|1>` / `tog` / `get` | 控制或读取引脚电平，如 `gpio set 4 1`、`gpio tog 2`、`gpio get 5` |
| `pwm set <ch> <freq> <duty_0_1000>` | 输出 PWM（千分比占空比），如 `pwm set 4 1000 500`（1kHz 50.0%）、`pwm off 4` |
| `adc [ch]` | 读取模拟通道原始值与毫伏电压，如 `adc 1` |
| `i2c scan` | 扫描 `0x08..0x77` I2C 总线上的所有外挂屏幕与传感器地址 |
| `disp clear` / `disp text <row> <msg>` | 控制已接入的显示屏，如 `disp text 1 HelloGienah` |
| `wifi status` / `connect <ssid> <pwd>` | 查看或连接外扩 Wi-Fi 模块 |
| `ble status` / `adv <name>` / `send ..` | 配置外扩蓝牙 BLE 广播名或发送透传数据 |

---

## 编译、测试与烧录

```bash
# 1. 运行微内核 + OS 热插拔外设 + Shell 全套主机单元测试
make test

# 2. 编译 ESP8266 固件 (IRAM + 960KB Flash XIP) 并生成单文件可烧录 .bin
make image-esp8266

# 3. 烧录至 ESP8266 开发板
make flash-esp8266 PORT=/dev/cu.usbserial-0001

# 4. 编译 STM32F103 BluePill 固件
make build-stm32

# 5. 使用 QEMU 全系统硬件仿真自动回归测试（同时实机运行 Xtensa LX106 与 ARM Cortex-M3 固件！）
make test-qemu

# 6. 进入交互式 QEMU 串口终端（Ctrl-A X 退出 QEMU；内部支持 `plug oled|wifi|ble on|off` 模拟热插拔）
make qemu-esp8266   # 启动 qemu-system-xtensa -M lx60-nommu -cpu lx106
make qemu-stm32     # 启动 qemu-system-arm    -M lm3s6965evb -cpu cortex-m3
```
