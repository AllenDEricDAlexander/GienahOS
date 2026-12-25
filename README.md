# GienahOS

GienahOS 是面向单核 MCU 的 Rust `no_std` 实时操作系统。应用、驱动和可选服务在构建时静态链接到同一份固件。原生内核按优先级抢占调度，任务共用地址空间。项目不要求 UEFI、MMU、用户态进程或运行时动态装载器，也不承诺 FreeRTOS 的 API 或 ABI 兼容。

## 先运行一块板

在仓库根目录执行。主机工具使用 macOS 或 Linux、Python 3.11+、GNU Make、rustup 和 stable Rust。Cortex-M3 需要 `thumbv7m-none-eabi`。ESP8266 需要带 LX106 后端和 `rust-src` 的 `esp` 工具链、Xtensa LX106 GNU 工具及 Arduino ESP8266 3.x 平台。构建脚本搜索 `~/Library/Arduino15` 和 `~/.arduino15`。QEMU 测试需要 `qemu-system-xtensa` 和 `qemu-system-arm`，主机桥接测试需要支持 ASan 和 UBSan 的 C 编译器，页面 JavaScript 测试使用 Node.js。

```sh
make profiles
make plan PROFILE=full
make test-profile PROFILE=core
make test-profile BOARD=stm32-bluepill PROFILE=core
make test-profile PROFILE=web-only
make qemu PROFILE=lab
```

`test-profile` 构建镜像并自动断言串口输出，`qemu` 进入交互模式。默认目标为 `esp8266-nodemcu`，默认配置为 `core`。先试 `help`、`sys`、`ps`、`free` 和 `dev`。只看双槽方案时使用 `python3 tools/firmware.py plan --profile dual-slot --qemu`，硬件构建会拒绝仿真专用布局。

## 代码如何分工

| 位置 | 职责 |
| --- | --- |
| [bootloader/](bootloader/README.md) | 镜像校验、引导记录、选槽与试启动。各平台独立链接 |
| [kernel/](kernel/src/lib.rs) | CPU 上下文、中断、抢占调度、任务、队列、信号量、互斥锁、堆分配器 |
| [hal/](hal/gienah-hal/src/lib.rs) | 硬件接口及各芯片寄存器、时钟、引脚、总线和 Flash 实现 |
| [os/core/](os/core/src/lib.rs) | 设备注册、资源占用、I/O、内存观测、定时器、事件组、存储、文件、空闲等待与看门狗 |
| [drivers/](drivers/lib.rs) | SSD1306、串口 AT Wi-Fi、BLE、ESP-AT 多连接网络驱动 |
| [service/](service/lib.rs) | 可复用的 [MQTT 客户端](service/net/mqtt-client/runtime.rs)、[HTTP 服务器](service/net/http-server/runtime.rs)、Wi-Fi 扫描、Shell、OTA、灯效 |
| [firmware/iot-node/](firmware/iot-node/src/lib.rs) | 产品策略、Web 路由与[页面源码](firmware/iot-node/assets/README.md)、MQTT 主题与命令、配网、配置持久化、任务装配 |
| [os/](os/src/lib.rs) | 板级兼容入口，保留 `gienah_os::device`、`drivers`、`shell` 和可选的 `iot` 导入 |
| [boards/](boards/) | 板卡入口、驱动实例、引脚保留、复位向量、看门狗及启动顺序 |
| [examples/telemetry/](examples/telemetry/mod.rs)、[sim/](sim/mod.rs) | 可选的队列与定时器示例，以及仅测试使用的虚拟外设和协议对端 |

从库开发时直接依赖 `gienah-os-core`，不会引入产品代码。外设实现放在 `drivers`，BSP 把具体实例挂到设备表。网络服务只接触传输接口、回调和固定缓冲区。产品通过 [HTTP 适配器](firmware/iot-node/src/http_runtime.rs) 和 [MQTT 适配器](firmware/iot-node/src/mqtt_runtime.rs) 绑定业务，演示任务单独选配。增加另一款产品时，在 `firmware/<产品名>/` 放入口策略和配置，不需要再建一套 `apps/`。

## 选择固件

| 板卡 | 运行方式 | 网络和引导 |
| --- | --- | --- |
| `esp8266-nodemcu` | 原生 Xtensa LX106 抢占内核 | 网络配置自动加入外接 ESP-AT，GPIO14 TX、GPIO12 RX、38400 波特。4 MiB Flash，默认 ROM → eboot → 应用 |
| `esp8266-onboard-wifi` | Espressif NONOS SDK 回调驱动 Rust 服务 | 使用板载 2.4 GHz、C 桥接与 lwIP2。SDK 管理调度与看门狗，使用 eboot。此目标仅做硬件构建和主机桥接测试 |
| `stm32-bluepill` | 原生 Cortex-M3 抢占内核 | STM32F103C8，64 KiB Flash、20 KiB SRAM。可启用独立二级引导。当前 BSP 没有网络后端和外部 NOR |

| 内置配置 | 选入内容 | 支持范围 |
| --- | --- | --- |
| [core](firmware/core/profiles/core.toml) | Shell、看门狗、默认引导路径 | 三种板卡 |
| [diagnostics](firmware/core/profiles/diagnostics.toml) | Shell、演示任务、OLED、RAM 文件，直启 | 两种原生板卡 |
| [files](firmware/core/profiles/files.toml) | Shell、双扇区 Flash 文件、12 KiB 内核堆、3 tick 时间片 | 原生 ESP8266 |
| [web-only](firmware/iot-node/profiles/web-only.toml)、[mqtt-only](firmware/iot-node/profiles/mqtt-only.toml) | Shell 加独立 Web 或 MQTT | 两种 ESP8266 |
| [headless](firmware/iot-node/profiles/headless.toml) | Web 配网与 MQTT，串口仅输出日志 | 两种 ESP8266 |
| [full](firmware/iot-node/profiles/full.toml) | Web、MQTT、OTA、Shell、OLED | 两种 ESP8266 |
| [lab](firmware/iot-node/profiles/lab.toml) | full 加演示任务 | 原生 ESP8266，主要用于 QEMU 联调 |
| [dual-slot](firmware/core/profiles/dual-slot.toml)、[xtensa-trial](firmware/core/profiles/xtensa-trial.toml) | 独立加载器、A/B 固件、试启动与回退 | 分别仅用于 ARM、Xtensa QEMU |

复制任一个 TOML 即可自定义。下面的配置选择外置 AT 网络上的 Web、MQTT 和 Shell。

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

[services]
enabled = ["shell", "web", "mqtt"]
```

```sh
make plan PROFILE=./my-node.toml
make test-profile PROFILE=./my-node.toml
make firmware PROFILE=./my-node.toml
```

[配置解析器](tools/firmware_profile.py) 在调用 Cargo 前检查板卡、服务依赖、引脚冲突、任务槽和堆预算。任务槽上限为 4～32，软件定时器上限为 1～32，tick 固定 1000 Hz。堆对齐到 16 字节，估算时为动态任务栈预留分配开销和至少八分之一空闲容量。最终镜像还要通过链接脚本的 Flash 与 RAM 容量检查。HSPI 和外接 ESP-AT 共用 GPIO12、GPIO14，不能同时启用。

## 构建与烧录

```sh
make firmware BOARD=esp8266-nodemcu PROFILE=full
make firmware BOARD=esp8266-onboard-wifi PROFILE=headless
make firmware BOARD=stm32-bluepill PROFILE=core
```

产物位于 `target/firmware/<板卡>/<配置>/<hardware 或 qemu>/<引导方式>/`。每个目录有 `manifest.json`，记录服务与驱动、任务栈、内核容量、ELF 段尺寸、文件长度和 SHA-256。动态任务栈已计入内核堆，不要重复加到静态 RAM 上。用于烧录的硬件产物是 `hardware` 下的 `factory.bin`，启用 eboot OTA 后另有 `update.bin`。**禁止把 QEMU 镜像烧入实板。**

以下烧录命令会覆盖所选 ESP8266 的应用和引导区。先核对 4 MiB Flash、板卡、串口及分区占用，按实际设备替换端口。STM32 需用匹配的编程器将完整硬件镜像写到 `0x08000000`。

```sh
make probe-esp8266
make flash BOARD=esp8266-onboard-wifi PROFILE=full PORT=/dev/cu.usbserial-XXXX
make monitor-esp8266 PORT=/dev/cu.usbserial-XXXX
```

ESP8266 的配置构建在缓存目录创建独立的 [Xtensa Cargo 工作区](tools/xtensa_release.py)，保留板级 v3 锁文件和发布参数，并统一固件里的源码路径。比较可烧录镜像时请固定源文件、编译器和 SDK 版本，比较 `factory.bin` 的哈希。调试 ELF 包含调试记录，单独校验。

上面的配置构建不读取 `.env`，也不注入本机网络凭据。旧入口 `make image-esp8266`、`make build-stm32`、`make qemu-esp8266`、`make qemu-stm32` 仍可用。旧的 `make image-esp8266-wifi` 和对应的旧烧录目标会读本地环境与 `.env` 并将默认网络设置编进镜像，请勿分发这类镜像。

## 启动、配网与更新边界

- ESP8266 复位后首先运行片上 ROM。带 eboot 的裸机镜像把应用头放在 `0x1000`，保留 XIP 映射。裸机与 SDK 的升级包分别有 `GNBE`、`GNSE` 标识，验证平台、长度、地址范围、现有引导扇区与 CRC。直启镜像禁用 eboot OTA。
- 硬件 ESP8266 的 OTA 暂存区为 `0x100000..0x1effff`，容量 960 KiB。下载进行长度、写入回读和可选 MD5 检查。状态 `REBOOT_PENDING` 表示等待引导程序处理。eboot 原地复制可能因断电损坏应用，当前硬件路径没有双槽自动回滚。
- STM32F103C8 的硬件布局给引导器 12 KiB、应用 50 KiB（含 32 字节尾部）、两页元数据共 2 KiB。双槽只在 QEMU 的扩大布局中测试。详见 [引导与分区](bootloader/README.md) 和 [Xtensa QEMU 加载器](bootloader/esp8266/README.md)。
- 带 Web 的设备在无网络配置时开放 `ESP8266-IoT-Setup`，连接后访问串口报告的 AP 地址（默认 `http://192.168.4.1/login`）。[初始设置](firmware/iot-node/src/config.rs) 面向隔离测试网络，首次登录需改管理员密码。配网页面会先保存配置，响应结束后再发起连接。申请失败或 20 秒未获地址时恢复配置热点。仅 MQTT 的配置用 Shell 设置 Wi-Fi 和 Broker。
- 管理页面走 HTTP，MQTT 使用普通 TCP，设备出厂设置及主题前缀是示例值。CRC、MD5 和清单哈希仅检查数据完整性。当前未实现固件签名、安全启动、TLS 或每台设备独立的出厂身份，部署到非受信网络前还需要补齐这些保护。

## 运行时接口

| 命令或 API | 用途 |
| --- | --- |
| `ps`、`free`、`sys`、`uptime` | 基础与继承优先级、栈水位、最大空闲块、分配失败、任务回收、定时器、空闲等待、看门狗状态 |
| `dev`、`dev scan`、`dev detach disp0` | 设备实例、在线状态、探测和卸载。过期句柄不能访问新设备 |
| `gpio mode`、`gpio set`、`pwm set`、`pwm off`、`adc`、`i2c scan` | 按板级引脚和总线保留关系访问外设 |
| `disp text 1 Hello`、`wifi status`、`ble status` | 使用已挂载的显示和无线外设 |
| `parts`、`fs info`、`fs write /state hello`、`fs cat /state`、`fs ls`、`fs rm /state` | 查看分区与可选小文件卷。还支持 `sync`、`mount`、`unmount` |
| `iot status`、`iot wifi <ssid> <password>`、`iot mqtt <IPv4> [port]`、`iot scan`、`iot selftest` | 配置与诊断 IoT 服务。Shell 会遮蔽密码回显，串口链路仍传输明文 |
| `boot`、`boot trial`、`boot reboot` | 查看加载器状态。试启动及重启命令仅在相应 QEMU 镜像中提供 |
| `plug oled off`、`plug oled on`、`sim-iot web-flow`、`sim-iot mqtt-ops` | 在 `lab` 中驱动虚拟设备、HTTP 和 MQTT 测试 |

[设备表](os/core/src/device/mod.rs) 在 MCU 上提供 12 个槽。每个设备有独立锁，[资源表](os/core/src/resource.rs) 管理引脚、IRQ、定时器、设备与 I²C 地址的共享或独占使用。[I/O 请求](os/core/src/io.rs) 的超时用于等待设备锁，驱动自行负责传输超时，取消是协作式的。重置本机网络设置无法保证擦除外接模块自己的非易失存储。

[文件卷](os/core/src/fs/mod.rs) 适用于小块设备状态。单层目录最多 4 个文件，每个 96 字节，文件名最多 16 个 ASCII 字节，同时最多 4 个打开句柄。RAM 卷卸载后丢弃数据。Flash 卷在 `0x1f0000` 和 `0x1f1000` 两个独立扇区间交替提交，遇到未知格式会拒绝覆盖。配置使用另外两个扇区 `0x3f9000` 和 `0x3fa000`，末尾 `0x3fb000..0x3fffff` 留给射频校准及 SDK。小文件卷不提供 POSIX 文件系统、通用目录树或大文件存储。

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

原生 QEMU 执行编译出的 CPU 指令、时钟中断、抢占与上下文切换。Xtensa 使用 `lx60-nommu / lx106`，ARM 使用 `lm3s6965evb / cortex-m3`。在 `core` 的串口运行 `rt-test`，可检查忙循环抢占、多锁优先级继承、多任务事件唤醒和退出后的堆回收。测试还会将 `ps` 的实际任务与栈容量逐项对照构建清单。

`web-only` 在 QEMU 中还会跨过 5 秒按键阈值，检查 LED 翻转与短按不会清空配网，长按仅清除一次并在松开后请求重启。命令 `button down`、`button up` 只在仿真中注入 FLASH 键电平。

`make test-stress` 在两架构上各执行 100 次 `rt-test`，反复写入与重挂载 Flash 卷 100 轮，并运行至少 90 秒虚拟时间的 IoT 联合负载。压力测试与日常回归分开，日志和汇总位于 `target/firmware/stress/`。可在已有镜像上运行 `python3 tools/test_qemu_stress.py --reuse lab`。

虚拟外设、AT 对端、无线信号、Broker、下载源和 Flash 窗口是测试替身。双槽引导日志保留在仿真复位可保持的内存中。ARM 使用仿真看门狗复位，LX106 失败场景由 QMP 外部复位触发。外接 ESP-AT 使用轮询式软件串口，没有硬件接收 FIFO。突发接收超过缓冲区会返回错误。实板仍需验证上电、射频与串口时序、实际掉电写入、看门狗及 OTA 复制重启。每个 QEMU 配置保留 `qemu.log`，引导日志位于 `target/bootloader-test/`、`target/esp-bootloader-test/`。[OTA 测试](service/tests/ota_stream.rs) 还会将构建出的两种完整更新包经模拟 TCP 分片写入模拟 NOR，逐字节核对内容，检查截断、停滞、摘要不符和回读错误。硬件构建汇总在 `target/firmware/verified-hardware.json`。
