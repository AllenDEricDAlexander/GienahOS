# GienahOS

GienahOS 是面向单核 MCU 的 Rust `no_std` 实时操作系统。应用、驱动和可选服务在构建时静态链接到同一份固件。原生内核按优先级抢占调度，任务共用地址空间。项目不要求 UEFI、MMU、用户态进程或运行时动态装载器，也不承诺 FreeRTOS 的 API 或 ABI 兼容。

目前支持 ESP8266、STM32F103C8 BluePill 和 [STM32F103ZET6 核心板 V1.3、普中 F103-Z400](embedded/boards/stm32/f103-core/README.md)。ZET6 版支持 3.5 寸 TFT 动画、SPI Flash 持久化文件和 1 MiB 外部 SRAM。Z400 的 `panel` 固件上电后逐行显示启动信息，播放 3 秒流光动画，再进入随环境光切换深浅主题的触屏面板。可查看六轴和双温度、调节 5×5 点阵与八路灯效、设置时钟与闹钟。四个实体键可以切换 DS0 灯效、启动和静音 SOS。

[STM32 + ESP8266 双机版](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md) 通过 USART3 连接两块板。STM32 负责实时采集、TFT 与点阵，ESP8266 负责 Wi-Fi、本地 Web 和 MQTT。Server 保存传感器历史、通信事件和控制回执。Wi-Fi 或 Server 中断时，STM32 在当前串口会话中保留最近 120 条采样。恢复后优先上报实时值，再逐条补传。执行 `make qemu-paired` 可以在本机体验完整链路。

## 先运行一块板

[亚博 YB-BST01 平衡车](embedded/firmware/balance/README.md)使用独立的 `balance` 固件。车端负责姿态和轮速闭环，Mac 遥控器通过蓝牙串口收发驾驶目标、参数和遥测。无需超声波。0327 CONT 自动平衡版采用 M1 右、M2 左。电池冷启动后从控制首帧进入闭环，可能立即满功率出力，无需蓝牙。自动模式跌倒停转后，扶正也可能重新出力。首次试车先备份，仅 USB 供电时核对轮组，电池测试时两轮接地并做好防倒限位。可以先在 Mac 选择「本地演示」体验操作。

在仓库根目录执行。主机工具使用 macOS 或 Linux、Python 3.11+、GNU Make、rustup 和 stable Rust。Cortex-M3 需要 `thumbv7m-none-eabi`。ESP8266 需要带 LX106 后端和 `rust-src` 的 `esp` 工具链、Xtensa LX106 GNU 工具及 Arduino ESP8266 3.x 平台。构建脚本搜索 `~/Library/Arduino15` 和 `~/.arduino15`。QEMU 测试需要 `qemu-system-xtensa` 和 `qemu-system-arm`，主机桥接测试需要支持 ASan 和 UBSan 的 C 编译器，页面 JavaScript 测试使用 Node.js。

```sh
make profiles
make plan PROFILE=full
make test-profile PROFILE=core
make test-profile BOARD=stm32-bluepill PROFILE=core
make test-profile BOARD=stm32f103-core PROFILE=diagnostics
make test-profile PROFILE=panel
make test-profile PROFILE=device-only
make test-profile PROFILE=web-only
make qemu PROFILE=lab
```

`test-profile` 构建镜像并自动断言串口输出，`qemu` 进入交互模式。默认目标为 `esp8266-nodemcu`，默认配置为 `core`。先试 `help`、`sys`、`ps`、`free` 和 `dev`。只看双槽方案时使用 `python3 tools/build/firmware.py plan --profile dual-slot --qemu`，硬件构建会拒绝仿真专用布局。

## 代码如何分工

仓库按四个顶层支柱分层组织：

```text
GienahOS/
├── rtos/                        # MCU 实时操作系统内核与基础层
│   ├── bootloader/              # common、stm32、esp8266 二级引导与镜像校验
│   ├── kernel/                  # 抢占调度、上下文切换、同步原语与堆分配器
│   ├── hal/                     # core 抽象接口及 stm32f1、esp8266 芯片实现
│   ├── os/                      # core 运行时服务与 facade 板级兼容入口
│   ├── drivers/                 # 显示、网络、传感器、电机与 storage/fat 驱动
│   ├── services/                # TFT 显示、灯效、HTTP、MQTT、panel-link、Shell、OTA
│   └── sim/                     # 仅测试使用的虚拟外设与协议对端
├── embedded/                    # 板级支持包、业务应用与固件选配
│   ├── apps/                    # panel、balance、node 三个独立产品应用
│   ├── firmware/                # core、panel、balance、iot-node 配置与启动编排
│   ├── boards/                  # esp8266/{nodemcu,onboard-wifi}、stm32/{bluepill,f103-core,yb-bst01}
│   └── examples/telemetry/      # 队列与定时器遥测示例
├── server/                      # 主机侧配套控制端与管理后台
│   ├── iot/                     # backend (Rust/Axum/MQTT/SQLite) 与 frontend (React/Vite)
│   └── balance/macos/           # 平衡车 macOS Swift 蓝牙遥控器
└── tools/                       # 构建、打包、烧录与自动化验证工具链
    ├── build/                   # 配置解析、固件构建与 Xtensa 发布工作区
    ├── image/                   # STM32 / ESP8266 引导镜像与升级包打包
    ├── flash/                   # ESP8266 / STM32 串口烧录、在线升级与实板自检
    └── verify/                  # unit 主机单测、qemu 系统回归、balance 闭环与对拍验证
```

| 位置 | 职责 |
| --- | --- |
| [rtos/bootloader/](rtos/bootloader/README.md) | 镜像校验、引导记录、选槽与试启动（`common`、`stm32`、`esp8266`）。各平台独立链接 |
| [rtos/kernel/](rtos/kernel/src/lib.rs) | CPU 上下文、中断、抢占调度、任务、[定向通知](rtos/kernel/src/scheduler/notification.rs)、队列、信号量、互斥锁、堆分配器 |
| [rtos/hal/](rtos/hal/core/src/lib.rs) | 硬件接口（`core`）及 `stm32f1`、`esp8266` 寄存器、时钟、引脚、总线和 Flash 实现 |
| [rtos/os/core/](rtos/os/core/src/lib.rs) | [周期任务](rtos/os/core/src/periodic.rs)、设备注册、资源占用、I/O、内存观测、定时器、事件组、存储、文件、空闲等待与看门狗 |
| [rtos/os/facade/](rtos/os/facade/src/lib.rs) | 板级兼容入口，保留 `gienah_os::device`、`drivers` 和按功能启用的 `shell`、`iot` 导入 |
| [rtos/drivers/](rtos/drivers/lib.rs) | SSD1306、XPT2046、MPU6050（含 DMP）、TB6612、W25Q128、[FAT](rtos/drivers/storage/fat/Cargo.toml)、串口 AT Wi-Fi、BLE、ESP-AT 多连接网络驱动 |
| [rtos/services/](rtos/services/lib.rs) | 按需启用的 [TFT 显示](rtos/services/interaction/tft-display/mod.rs)、灯效、[HTTP 服务器](rtos/services/net/http-server/runtime.rs)、[MQTT 客户端](rtos/services/net/mqtt-client/runtime.rs)、[双机链路](rtos/services/net/panel-link/mod.rs)、Wi-Fi 扫描、Shell、OTA |
| [rtos/sim/](rtos/sim/mod.rs) | 仅测试使用的虚拟外设和协议对端 |
| [embedded/apps/panel/](embedded/apps/panel/src/lib.rs) | Gienah Panel 面板应用。管理按键与触控、NEC 遥控、点阵、灯组、声光提醒、RTC、六轴和光敏采样 |
| [embedded/apps/balance/](embedded/apps/balance/src/lib.rs) | Gienah Balance 平衡车应用。姿态估计、角度 PD、速度 PI、安全状态机和[蓝牙协议](embedded/firmware/balance/PROTOCOL.md) |
| [embedded/apps/node/](embedded/apps/node/src/lib.rs) | Gienah Node 端侧应用。管理设备状态、配网、按键和显示、Web 控制台、MQTT 指令与遥测、升级策略 |
| [embedded/firmware/](embedded/firmware/) | 选择板卡配置、一个应用及所需服务。[IoT 固件](embedded/firmware/iot-node/Cargo.toml)负责选配，[启动代码](embedded/firmware/iot-node/src/runtime.rs)编排 RTOS 任务或 SDK 轮询 |
| [embedded/boards/](embedded/boards/) | 板卡入口、驱动实例、引脚保留、复位向量、看门狗及[引导确认](embedded/boards/boot_check.rs) |
| [embedded/examples/telemetry/](embedded/examples/telemetry/mod.rs) | 可选的队列与定时器遥测示例（由 `diagnostics` 配置启用） |
| [server/iot/](server/iot/backend/README.md)、[server/balance/macos/](server/balance/macos/Package.swift) | 双机管理后台（`iot/backend` + `iot/frontend`）与平衡车 macOS 蓝牙遥控器 |
| [tools/](tools/build/firmware.py) | 固件构建（`build`）、镜像打包（`image`）、烧录工具（`flash`）及单元/QEMU/平衡车验证套件（`verify`） |

### Gienah Panel

[周期任务接口](rtos/os/core/src/periodic.rs)用静态栈创建独立的可抢占任务，按绝对时刻唤醒。执行超时会跳过错过的周期，避免连续补跑占满 CPU。F103 是单核，多个任务靠优先级抢占实现并发。

在 [panel 配置](embedded/firmware/panel/profiles/panel.toml)中，[按键扫描和声光输出](embedded/apps/panel/src/tasks.rs)各自每 5 ms 执行一次，优先级高于采样、显示和 Shell。[传感器任务](embedded/apps/panel/src/sensing.rs)每 50 ms 读一次光敏与六轴数据。[外设任务](embedded/apps/panel/src/peripherals.rs)每 10 ms 处理触摸、遥控、时钟与灯效，WS2812 由 TIM1 和 DMA 异步发送。`tft-display` 服务管理[启动终端、动画和实时状态页](rtos/services/interaction/tft-display/monitor/mod.rs)，只读取快照、分批更新画面。按键与声光任务不等待屏幕总线。这些任务都使用同一套 OS 周期接口。

### Gienah Node

[应用入口](embedded/apps/node/src/lib.rs)和[应用清单](embedded/apps/node/Cargo.toml)对应同一个 `no_std` crate。`embedded/apps/` 下的每个子目录代表一个完整产品，一份固件最多链接一个业务应用。当前产品的各模块共用同一份设备状态和 [A/B 配置](embedded/apps/node/src/config.rs)。

| 模块 | 源码 |
| --- | --- |
| 本地控制 | [配网](embedded/apps/node/src/provisioning.rs)、[按键与显示](embedded/apps/node/src/interaction.rs)、[Shell 命令](embedded/apps/node/src/shell.rs)、[升级协调](embedded/apps/node/src/update.rs) |
| Web 控制台 | [HTTP 适配器](embedded/apps/node/src/web/runtime.rs)、[路由](embedded/apps/node/src/web/routes.rs)、[会话鉴权](embedded/apps/node/src/web/auth.rs)、[页面源码](embedded/apps/node/assets/README.md) |
| MQTT | [主题](embedded/apps/node/src/mqtt/topics.rs)、[指令](embedded/apps/node/src/mqtt/commands.rs)、[遥测](embedded/apps/node/src/mqtt/telemetry.rs)、[会话策略](embedded/apps/node/src/mqtt/runtime.rs) |

访问 `/login` 时，通用 `HttpServer` 负责连接和请求解析，Gienah Node 的 `RequestHandler` 决定页面和登录规则。MQTT 客户端通过 `Application` 回调交给节点处理命令。其他产品可以复用这些服务，自行实现处理器。服务不依赖应用，应用不依赖固件。

以下命令分别检查通用 HTTP 服务、测试 Gienah Node 的 Web 配置和完整配置。

```sh
cargo check -p gienah-service --no-default-features --features http-server
cargo test -p gienah-node --features web
cargo test -p gienah-node --features shell,web,mqtt,ota
```

## 选择固件

| 板卡 | 运行方式 | 网络和引导 |
| --- | --- | --- |
| `esp8266-nodemcu` | 原生 Xtensa LX106 抢占内核 | 常规网络配置自动加入外接 ESP-AT，GPIO14 TX、GPIO12 RX、38400 波特。4 MiB Flash，默认 ROM → eboot → 应用 |
| `esp8266-onboard-wifi` | Espressif NONOS SDK 回调驱动 Rust 服务 | 使用板载 2.4 GHz、C 桥接与 lwIP2。SDK 管理调度与看门狗，使用 eboot。此目标仅做硬件构建和主机桥接测试 |
| `stm32-bluepill` | 原生 Cortex-M3 抢占内核 | STM32F103C8，64 KiB Flash、20 KiB SRAM。可启用独立二级引导。当前 BSP 没有网络后端和外部 NOR |
| [`stm32-yb-bst01`](embedded/boards/stm32/yb-bst01/src/bsp.rs) | STM32F103C8，72 MHz | 亚博 v3.0，MPU6050、双编码器、TB6612、蓝牙串口，直启 |
| [`stm32f103-core`](embedded/boards/stm32/f103-core/README.md) | STM32F103ZET6，Cortex-M3，72 MHz | 512 KiB 片内 Flash、64 KiB 片内 SRAM。USART1 中断接收、ADC、TIM2 PWM、24C02、W25Q128/GD25Q128、FSMC 外部 SRAM、TFT 和面板 SDIO。无网络后端 |

| 内置配置 | 选入内容 | 支持范围 |
| --- | --- | --- |
| [core](embedded/firmware/core/profiles/core.toml) | Shell、看门狗、默认引导路径 | 两种 ESP8266、BluePill、ZET6 核心板 |
| [diagnostics](embedded/firmware/core/profiles/diagnostics.toml) | Shell、演示任务、可选外接 OLED、RAM 文件，直启 | 原生 ESP8266、BluePill、ZET6 核心板 |
| [balance](embedded/firmware/balance/profiles/balance.toml) | 200 Hz 平衡任务、蓝牙控制、看门狗，配合 [Mac 遥控器](server/balance/macos/) | `stm32-yb-bst01` 实板和 Cortex-M3 QEMU 闭环测试 |
| [panel](embedded/firmware/panel/profiles/panel.toml) | Gienah Panel、触屏监测、四键、声光、点阵、八路灯、RTC、NEC、六轴、光敏、PA1 输入、Shell、Flash 文件和日志、EEPROM 偏好、TF 卡，直启 | `stm32f103-core` 的普中 F103-Z400 四键接线 |
| [panel-boot](embedded/firmware/panel/profiles/panel-boot.toml) | 同一面板应用，增加单槽引导、串口升级和中断恢复 | 普中 F103-Z400 |
| [panel-paired](embedded/firmware/panel/profiles/panel-paired.toml) | 双板面板，独立 USART3、通信页、采样和调光，实板保留单槽引导 | 普中 F103-Z400 |
| [node-gateway](embedded/firmware/iot-node/profiles/node-gateway.toml) | 双板网关，独占 UART0、本地 Web、MQTT、OTA，无串口 Shell | 实板为 NodeMCU 板载 Wi-Fi，QEMU 为 LX106 + OpenCores 以太网 |
| [files](embedded/firmware/core/profiles/files.toml) | Shell、双扇区 Flash 文件、12 KiB 内核堆、3 tick 时间片 | 原生 ESP8266、`stm32f103-core` |
| [device-only](embedded/firmware/iot-node/profiles/device-only.toml) | 设备控制、扫描、灯效与 Shell，无 Web 和 MQTT | 两种 ESP8266 |
| [shell-ota](embedded/firmware/iot-node/profiles/shell-ota.toml) | 设备控制加 Shell、OTA，通过串口命令发起升级，无 Web 和 MQTT | 两种 ESP8266 |
| [web-only](embedded/firmware/iot-node/profiles/web-only.toml)、[mqtt-only](embedded/firmware/iot-node/profiles/mqtt-only.toml) | 同一个 Gienah Node，选择 Shell 加 Web 或 MQTT | 两种 ESP8266 |
| [headless](embedded/firmware/iot-node/profiles/headless.toml) | Web 配网与 MQTT，串口仅输出日志 | 两种 ESP8266 |
| [full](embedded/firmware/iot-node/profiles/full.toml) | Web、MQTT、OTA、Shell、OLED | 两种 ESP8266 |
| [lab](embedded/firmware/iot-node/profiles/lab.toml) | Gienah Node 完整配置，10 个任务槽，独立运行压力测试 | 原生 ESP8266，主要用于 QEMU 联调 |
| [dual-slot](embedded/firmware/core/profiles/dual-slot.toml)、[xtensa-trial](embedded/firmware/core/profiles/xtensa-trial.toml) | 独立加载器、A/B 固件、试启动与回退 | 分别仅用于 BluePill、LX106 的 QEMU 配置 |

复制任一个 TOML 即可自定义。下面的配置运行 Gienah Node，启用外置 AT 网络、Web、MQTT 和 Shell。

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

```sh
make plan PROFILE=./my-node.toml
make test-profile PROFILE=./my-node.toml
make firmware PROFILE=./my-node.toml
```

`[app].name` 是单个应用名。系统专用的 `core` 配置省略这一段，清单中的 `app` 为 `null`。ESP8266 联网产品选 `gienah-node`，Z400 四键控制选 `gienah-panel`，后者带 `shell`、`led-effect` 和 `tft-display`，不启用网络和 OTA。构建工具拒绝多应用列表，也禁止将遥测示例与业务应用混编。遥测示例由 `diagnostics` 单独运行。

Gienah Node 自动引入 `led-effect` 和 `wifi-scan`。其余服务按配置启用。

| 服务名 | 节点内的功能 |
| --- | --- |
| `shell` | 注册 `iot` 命令，支持串口配置和自检 |
| `http-server` | 构建页面并监听 80 端口，提供管理站点和配网入口 |
| `mqtt-client` | 连接已配置的 Broker，订阅命令和发布状态 |
| `panel-link` | 可选板间 UART 帧、会话及诊断。两个产品应用分别持有面板端和网关端 |
| `ota` | 暂存升级镜像，需同时启用 Shell 或 MQTT 来发起升级 |

例如 `mqtt-only` 和 `full` 都运行同一应用。前者仅选择 `shell`、`mqtt-client`，构建时跳过 Web 资源生成。用 `make plan PROFILE=mqtt-only` 查看最终的 `app` 和 `services`。

旧版仅含 `[services]` 的配置仍可通过 `web`、`mqtt` 或 `ota` 选中 Gienah Node。新配置应显式写出 `[app]` 并使用表中的服务名。旧板级 Cargo 开关 `web`、`mqtt`、`ota` 保留。原有 Flash 配置记录布局保持不变。

[配置解析器](tools/build/firmware_profile.py) 在调用 Cargo 前检查板卡、服务依赖、引脚冲突、任务槽和堆预算。任务槽上限为 4～32，软件定时器上限为 1～32，tick 固定 1000 Hz。堆对齐到 16 字节，估算时为动态任务栈预留分配开销和至少八分之一空闲容量。最终镜像还要通过链接脚本的 Flash 与 RAM 容量检查。HSPI 和外接 ESP-AT 共用 GPIO12、GPIO14，不能同时启用。

## 构建与烧录

```sh
make firmware BOARD=esp8266-nodemcu PROFILE=full
make firmware BOARD=esp8266-onboard-wifi PROFILE=headless
make firmware BOARD=stm32-bluepill PROFILE=core
make test-profile PROFILE=balance  # QEMU 运行 0327 控制回放与闭环模型
make firmware PROFILE=balance      # 本地亚博 0327 资料提供 MPU6050 DMP 程序
make firmware BOARD=stm32f103-core PROFILE=diagnostics
make firmware BOARD=stm32f103-core PROFILE=panel
```

产物位于 `target/firmware/<板卡>/<配置>/<hardware 或 qemu>/<引导方式>/`。每个目录有 `manifest.json`，记录应用、服务、驱动、任务栈、内核容量、ELF 段尺寸、文件长度和 SHA-256。动态任务栈已计入内核堆，不要重复加到静态 RAM 上。用于烧录的硬件产物是 `hardware` 下的 `factory.bin`，启用 eboot OTA 后另有 `update.bin`。**禁止把 QEMU 镜像烧入实板。**

### STM32F103 核心板

普中 F103-Z400 四键板选 `PROFILE=panel`，V1.3 核心板首次上板选 `BOARD=stm32f103-core PROFILE=diagnostics`。把对应的 `target/firmware/stm32f103-core/<配置>/hardware/direct/factory.hex` 写入并校验。HEX 自带地址，使用同目录的 `factory.bin` 时起始地址为 `0x08000000`。旧的 `make build-stm32` 和 `make qemu-stm32` 固定选择 BluePill。

四键板上 **KEY0** 正向循环慢闪、快闪、双闪、常亮，**KEY1** 反向切换。**KEY2** 开关 SOS，灯和蜂鸣器同步发出三短、三长、三短。**KEY_UP** 关灯静音，再按恢复上次普通灯效。用 `stats` 同时查看模式、按键次数、声光切换次数和动画帧数。

[面板存储](embedded/boards/stm32/f103-core/README.md#面板存储)将小文件和循环日志放在 SPI NOR 上，主题、点阵和闹钟用 `io config save` 保存到 24C02。实板可用 `tf info` 检查 FAT16/32 卡。需要串口更新时选 [panel-boot](embedded/boards/stm32/f103-core/README.md#panel-引导和串口升级)。

接上兼容的 3.5 寸 TFT，`panel` 在 72 MHz 下先显示启动检查结果，接着播放 3 秒欧泊流光与星尘动画。状态页显示 DS0、DS1、蜂鸣器、四个按键和次数、三轴加速度、三轴角速度、MPU6050 与 MCU 各自的芯片温度、光照、日期时间、内存、Flash 和看门狗状态。光线暗时自动进入深色模式，亮时切回浅色。

底部切换「监测」「外设控制」「时间」。[按板上丝印接好 9 根信号线](embedded/boards/stm32/f103-core/README.md#点阵与八路灯接线)后，点阵和八路 LED 会同步显示灯效；不接线也能在屏幕预览。点「校时」可直接设置日期和时间。电位器与独立电容按键共用 PA1，换用电容键前须先按[跳帽说明](embedded/boards/stm32/f103-core/README.md#电位器触摸键与红外)切换 J8。

上电后将板子静放约 3 秒，陀螺仪会自动校零。加速度和角速度各轴独立做卡尔曼滤波。首次使用可通过 `sensors six` 完成[六面校准](embedded/boards/stm32/f103-core/README.md#mpu6050-校准)，检查结果后执行 `sensors save` 保存到本板的 24C02。

通过板载 **USB_TTL** 以 **115200、8N1** 打开串口。`sensors` 查看读数，`sensors dark` 和 `sensors light` 手动切换，`sensors auto` 恢复自动。`board lcd logo` 可常驻播放原动画，`board lcd monitor` 返回状态页。无屏时仍可使用按键和串口。接线与实测见[上板指南](embedded/boards/stm32/f103-core/README.md)。

### ESP8266

以下烧录命令会覆盖所选 ESP8266 的应用和引导区。先核对 4 MiB Flash、板卡、串口及分区占用，按实际设备替换端口。

```sh
make probe-esp8266
make flash BOARD=esp8266-onboard-wifi PROFILE=full PORT=/dev/cu.usbserial-XXXX
make monitor-esp8266 PORT=/dev/cu.usbserial-XXXX
```

ESP8266 的配置构建在缓存目录创建独立的 [Xtensa Cargo 工作区](tools/build/xtensa_release.py)，保留板级 v3 锁文件和发布参数，并统一固件里的源码路径。比较可烧录镜像时请固定源文件、编译器和 SDK 版本，比较 `factory.bin` 的哈希。调试 ELF 包含调试记录，单独校验。

上面的配置构建不读取 `.env`，也不注入本机网络凭据。旧入口 `make image-esp8266` 和 `make qemu-esp8266` 仍可用。旧的 `make image-esp8266-wifi` 和对应的旧烧录目标会读本地环境与 `.env` 并将默认网络设置编进镜像，请勿分发这类镜像。

## 启动、配网与更新边界

- ESP8266 复位后首先运行片上 ROM。带 eboot 的裸机镜像把应用头放在 `0x1000`，保留 XIP 映射。裸机与 SDK 的升级包分别有 `GNBE`、`GNSE` 标识，验证平台、长度、地址范围、现有引导扇区与 CRC。直启镜像禁用 eboot OTA。
- 硬件 ESP8266 的 OTA 暂存区为 `0x100000..0x1effff`，容量 960 KiB。下载进行长度、写入回读和可选 MD5 检查。状态 `REBOOT_PENDING` 表示等待引导程序处理。eboot 原地复制可能因断电损坏应用，当前硬件路径没有双槽自动回滚。
- 启用二级引导时，STM32F103C8 的引导器、单应用槽和两页元数据分别占 12、50、2 KiB，STM32F103ZET6 则为 16、492、4 KiB。应用槽均含 32 字节校验尾部。双槽只在 QEMU 中测试。详见 [引导与分区](rtos/bootloader/README.md) 和 [Xtensa QEMU 加载器](rtos/bootloader/esp8266/README.md)。
- 带 Web 的设备在无网络配置时开放 `ESP8266-IoT-Setup`，连接后访问串口报告的 AP 地址（默认 `http://192.168.4.1/login`）。[初始设置](embedded/apps/node/src/config.rs) 面向隔离测试网络，首次登录需改管理员密码。配网页面会先保存配置，响应结束后再发起连接。申请失败或 20 秒未获地址时恢复配置热点。仅 MQTT 的配置用 Shell 设置 Wi-Fi 和 Broker。
- 管理页面走 HTTP，MQTT 使用普通 TCP，设备出厂设置及主题前缀是示例值。CRC、MD5 和清单哈希仅检查数据完整性。当前未实现固件签名、安全启动、TLS 或每台设备独立的出厂身份，部署到非受信网络前还需要补齐这些保护。

## 运行时接口

[RTOS 使用指南](rtos/os/README.md) 介绍任务间通信的选择、周期与超时的计算方式，以及如何定位任务延迟和看门狗超时。

| 命令或 API | 用途 |
| --- | --- |
| `ps`、`free`、`sys`、`uptime` | 基础与继承优先级、栈水位、最大空闲块、分配失败、任务回收、定时器、空闲等待、看门狗状态 |
| `sys periodic` | 各周期任务完成次数、跳过的周期数、最大启动延迟和最大单次耗时 |
| `sys timers` | 软件定时器注册数、活跃数、回调次数、合并的周期数和最大延迟 |
| `sys watchdog` | 心跳来源、距上次心跳的时间、各自的超时阈值和首次超时记录 |
| `dev`、`dev scan`、`dev detach disp0` | 设备实例、在线状态、探测和卸载。过期句柄不能访问新设备 |
| `gpio mode`、`gpio set`、`pwm set`、`pwm off`、`adc`、`i2c scan` | 按板级引脚和总线保留关系访问外设 |
| `board keys`、`board led1 on`、`board lcd`、`board eeprom 0`、`board sram` | ZET6 的按键、LED、TFT、EEPROM 和外部 SRAM 检查。`panel` 用 `board sram check` 检查独立分配的缓冲区 |
| `panel status`、`panel next`、`panel prev`、`panel sos`、`panel off` | Z400 的模式、灯光和蜂鸣器控制。`panel sos` 会循环发声，使用 `panel off` 关灯静音 |
| `io`、`io help`、`io page lights`、`io mode chase`、`io bar level` | Z400 状态、触控、灯效、电位器和红外控制 |
| `rtc`、`rtc set 2026-12-26 18:30:00`、`rtc alarm 07:30`、`rtc alarm off` | 查询或设置本地时间，启用或关闭每日闹钟 |
| `sensors raw`、`sensors cal`、`sensors zero`、`sensors six`、`sensors cancel`、`sensors save` | Z400 同帧数据对比、校准状态、静止校零、六面采集、取消采集、保存标定值 |
| `disp text 1 Hello`、`wifi status`、`ble status` | 使用已挂载的显示和无线外设 |
| `parts`、`fs info`、`fs write /state hello`、`fs cat /state`、`fs ls`、`fs rm /state` | 查看分区与可选小文件卷。还支持 `sync`、`mount`、`unmount` |
| `iot status`、`iot wifi <ssid> <password>`、`iot mqtt <IPv4> [port]`、`iot scan`、`iot selftest` | 配置与诊断 IoT 服务。Shell 会遮蔽密码回显，串口链路仍传输明文 |
| `boot`、`boot trial`、`boot reboot` | 查看加载器状态。试启动及重启命令仅在相应 QEMU 镜像中提供 |
| `plug oled off`、`plug oled on`、`sim-iot web-flow`、`sim-iot mqtt-ops` | 在 `lab` 中驱动虚拟设备、HTTP 和 MQTT 测试 |

[设备表](rtos/os/core/src/device/mod.rs) 在 MCU 上提供 12 个槽。每个设备有独立锁，[资源表](rtos/os/core/src/resource.rs) 管理引脚、IRQ、定时器、设备与 I²C 地址的共享或独占使用。[I/O 请求](rtos/os/core/src/io.rs) 的超时用于等待设备锁，驱动自行负责传输超时，取消是协作式的。重置本机网络设置无法保证擦除外接模块自己的非易失存储。

[文件卷](rtos/os/core/src/fs/mod.rs) 适用于小块设备状态。ZET6 的 Flash 文件卷支持 16 个文件，每个最多 232 字节。其余配置保留 4 个文件、每个 96 字节。均为单层目录，文件名最多 16 个 ASCII 字节，同时最多 4 个打开句柄。RAM 卷卸载后丢弃数据。Flash 卷在两个独立扇区间交替提交，遇到未知格式会拒绝覆盖。ZET6 的 `files`、`panel` 和 `panel-boot` 使用 W25Q128/GD25Q128 末尾的 `0xffe000` 和 `0xfff000`。原生 ESP8266 使用 `0x1f0000` 和 `0x1f1000`，配置使用另外两个扇区 `0x3f9000` 和 `0x3fa000`，末尾 `0x3fb000..0x3fffff` 留给射频校准及 SDK。小文件卷不提供 POSIX 文件系统、通用目录树或大文件存储。

## 双板联调

先按 [双板接线、工具与验收](embedded/boards/stm32/f103-core/docs/esp8266-wifi.md) 准备两种 QEMU、Rust、Node.js 和 Python。交互预览及浏览器验收需要先在 `server/iot/frontend` 执行 `npm ci`。以下命令均不访问实板。

```sh
make test-panel-link        # 两个协议测试镜像，分片、坏帧、丢包、单向断线及重启
make test-paired            # 两个产品镜像、虚拟 UART、真实 TCP/MQTT、HTTP、SQLite 和 TFT 像素
make test-paired-ui         # 加上两套页面的实际浏览器验收，需要 uv 和本机 Chrome
python3 -B tools/verify/qemu/test_paired_system.py --outage-seconds 83  # 按面板时钟断网，检查补传和丢包重试
make qemu-paired            # 临时双机和 Server，打印回环 URL 及临时账号，Ctrl+C 退出
make firmware PROFILE=panel-paired
make firmware PROFILE=node-gateway
```

`target/paired-qemu/` 保存 `results.json`、`wire.jsonl`、TFT 抓屏和可选浏览器截图。两套独立硬件镜像分别位于 `target/firmware/stm32f103-core/panel-paired/hardware/stm32-loader/` 与 `target/firmware/esp8266-onboard-wifi/node-gateway/hardware/eboot/`。QEMU 使用有线网络和仿真外设。真实射频、电气连接和显示效果须单独上板验证。

## 回归与验收

```sh
make test             # Rust、配置与镜像工具、Web 页面、C 桥接
make test-runtime     # 逐配置构建，启动 QEMU，驱动串口及虚拟客户端
make test-bootloader  # 两架构独立引导器及故障注入
make test-qemu        # 运行时和引导器
make test-images      # 硬件镜像校验与两种完整升级包的模拟分片下载，无烧录
make check            # 上述主机、QEMU 和硬件构建回归
make test-stress      # 另跑持续负载、反复创建和回收、文件重挂载
```

原生 QEMU 执行编译出的 CPU 指令、时钟中断、抢占与上下文切换。Xtensa 使用 `lx60-nommu / lx106`，ARM 使用 `lm3s6965evb / cortex-m3`。在 `core` 的串口运行 `rt-test`，可检查忙循环抢占、多锁优先级继承、多任务事件唤醒、定时器中断定向通知、等待超时和退出后的堆回收。LX106 还会模拟连续 6 个节拍无法响应定时中断，检查恢复后系统时钟是否追上。测试会将 `ps` 的实际任务与栈容量逐项对照构建清单。

`make test-profile PROFILE=panel` 在 QEMU 中注入四个按钮的电平，检查消抖、SOS 联动、显示任务、GPIO 占用保护、光照迟滞、六轴采样和传感器重连，也覆盖触屏校准、时钟跨日、PA1 模式互斥、NEC 按键映射与灯效控制。仿真不能判断实物按键接线、蜂鸣器音量和屏幕实际颜色。

`web-only` 在 QEMU 中还会跨过 5 秒按键阈值，检查 LED 翻转与短按不会清空配网，长按仅清除一次并在松开后请求重启。命令 `button down`、`button up` 只在仿真中注入 FLASH 键电平。

`make test-stress` 在原生 ESP8266、BluePill 和 ZET6 上各执行 100 次仿真 `rt-test`，在原生 ESP8266 和 ZET6 上各做 100 轮 Flash 卷写入与重挂载，并运行至少 90 秒虚拟时间的 IoT 联合负载。压力测试与日常回归分开，日志和汇总位于 `target/firmware/stress/`。可在已有镜像上运行 `python3 tools/verify/qemu/test_qemu_stress.py --reuse lab`。

**ZET6 实板验收**涵盖 72 MHz 启动、USART1、PA1–PA7 采样、PA2 PWM、1 MiB 外部 SRAM 读写与恢复、面板 Flash 文件、EEPROM 偏好、串口升级中断恢复、独立看门狗复位和 480×320 TFT 显存回读。[实测条件与结果](embedded/boards/stm32/f103-core/README.md#实板验证)区分了常规固件、临时测试程序和仿真覆盖的项目。

虚拟外设、AT 对端、无线信号、Broker、下载源和 Flash 窗口是测试替身。双槽引导日志保留在仿真复位可保持的内存中。ARM 使用仿真看门狗复位，LX106 失败场景由 QMP 外部复位触发。外接 ESP-AT 使用轮询式软件串口，没有硬件接收 FIFO。突发接收超过缓冲区会返回错误。ESP8266 的射频、串口时序、掉电写入、看门狗及 OTA 复制重启仍需针对实物验证。每个 QEMU 配置保留 `qemu.log`，引导日志位于 `target/bootloader-test/`、`target/esp-bootloader-test/`。[OTA 测试](rtos/services/tests/ota_stream.rs) 还会将构建出的两种完整更新包经模拟 TCP 分片写入模拟 NOR，逐字节核对内容，检查截断、停滞、摘要不符和回读错误。硬件构建汇总在 `target/firmware/verified-hardware.json`。
