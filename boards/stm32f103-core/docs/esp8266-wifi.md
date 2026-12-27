# GienahOS 双机方案 · STM32 面板与 ESP8266 网关

**采用全双工异步串口，115200、8N1、3.3 V，双端运行 GienahOS。** STM32 对传感器、执行器和本地交互负责，ESP8266 管理 Wi-Fi、TCP/IP、Web 和 MQTT。两端分别编译、分别烧录，各自都能独立启动。板间只传测量值、状态、控制请求、执行结果和诊断记录，不传屏幕像素或整页 HTML。

[面板配置](../../../firmware/panel/profiles/panel-paired.toml) · [网关配置](../../../firmware/iot-node/profiles/node-gateway.toml) · [整链测试](../../../tools/test_paired_system.py) · [Server 接口与保留策略](../../../server/backend/README.md)

## 先在本机跑通

在仓库根目录执行。按 [开发环境](../../../README.md#先运行一块板) 准备两种交叉工具链和 QEMU。运行浏览器验收还需要 Node.js、npm、uv、Python Playwright 和本机 Chrome。所有子进程在本机运行，测试使用随机端口、临时账号与临时 SQLite 库，不读取现有 Server 数据。

```sh
(cd server/frontend && npm ci)
make test-panel-link
make test-paired-ui

# 两套硬件镜像独立生成，不访问 USB
make firmware PROFILE=panel-paired
make firmware PROFILE=node-gateway
```

- `make test-panel-link` 运行 [独立串口故障矩阵](../../../tools/test_panel_link_qemu.py)，把两台 QEMU 发出的帧拆分、破坏、延迟或丢弃。结果位于 `target/panel-link-qemu/`。
- `make test-paired` 运行两个产品应用、真实 HTTP 和 MQTT 服务、SQLite 存储以及面板抓屏。上面的 `make test-paired-ui` 包含同一套检查，还会用浏览器从登录开始操作网关与 Server。如已安装 Playwright 自带的 Chromium，可运行 `GIENAH_TEST_BROWSER= make test-paired-ui`。结果位于 `target/paired-qemu/`。
- `make qemu-paired` 启动可交互的双机和临时 Server。按终端显示的两个回环地址打开页面，用该次生成的账号登录。可分别从两处调光、对照采样与回执。Ctrl+C 停止并清理临时数据库。仅对已构建且源码未变的版本，可用 `python3 tools/paired_qemu.py --reuse`。
- 在 `results.json` 查看每项结果、设备标识、最终状态、日志、任务栈和看门狗。在 `wire.jsonl` 查找原始 COBS 帧、序号、会话和故障注入。`tft-*.png` 来自固件绘制的完整 480×320 帧。`browser/` 保存桌面、390 和 320 像素视口截图，以及按命令筛选的 CSV。
- [离线交互原型与日志查看器](dual-console.html) 的控件使用模拟数据。进入通信日志的 QEMU 文件回放可导入两种测试产生的 `wire.jsonl`，按方向、序号及异常筛选。该文件不进固件或 Server 发布包。

## 1. 一台设备，两个独立固件

```text
STM32F103ZET6                        ESP8266                         Server
Gienah Panel                         Gienah Node                     Rust / React
采集 · 点阵 · 时钟 · SOS              本地 Web · 联网 · MQTT           历史 · 告警 · 控制
        │                                   │                            │
  面板动作和快照  ←── UART 业务帧 ──→  网关状态与命令映射  ←── MQTT ──→  Broker / API
        │                                   │                            │
  480×320 TFT                         局域网浏览器                   SSE → 管理前端
```

- **STM32** 沿用 [gienah-panel](../../../app/gienah-panel/src/)，走原生抢占式 RTOS。只有它能更改面板状态，远程控制复用本地动作和范围校验。手动设亮度会解除旋钮联动，SOS 与本地消警逻辑始终优先。断网后触摸、按键、时钟、闹钟和灯效继续运行。
- **ESP8266** 实板选 [esp8266-onboard-wifi](../../esp8266-onboard-wifi/src/lib.rs)，用 GienahOS 的 SDK 托管运行方式，保留 NONOS SDK、lwIP 和 [C 桥接](../../esp8266-onboard-wifi/csrc/sdk_bridge.c)。`net0` 在 ESP8266 端。由它持有凭据、获取 IP、提供本地网页、维护唯一 MQTT 会话。面板缺席时仍能配网并看故障。
- **Server** 沿用 [Rust 后端](../../../server/backend/src/)和 [React 前端](../../../server/frontend/src/)，用一个稳定的 `deviceId` 表示这一对设备。用两个启动 ID 与会话号区分每次连接，独立记录网关状态、面板采样时间和命令结果。网关在线不代表面板在线。
- **应用边界** 每个镜像只选择一个产品 App。双方共享可选的 `gienah-service/panel-link`，产品数据的采集和执行留在 App。无需刷 ESP-AT，也不需要 STM32 再跑一次 MQTT、托管网页或保存 Wi-Fi 密码。

STM32 在业务层拥有联网能力。比如读取光照、通过网络上报、接收远程调光都走同一个面板接口。此版没有向 STM32 暴露通用 TCP 套接字。如果后续应用必须自行连接任意 TCP 主机，可加独立的 socket 通道，处理连接号、收发额度、部分写入、断线回收，再用它实现 STM32 端的 [NetStack](../../../hal/gienah-hal/src/net.rs)。这项能力与当前业务帧分开验收。

## 2. 为什么选 UART

| 总线 | 对这对板子的影响 | 结论 |
| --- | --- | --- |
| UART | 两根交叉信号线加共地。两端都能主动发送，适合短距离、一对一、异步控制 | ESP8266 用硬件 UART0，STM32 可选 USART3 或定时器与 DMA。各版共用分帧、校验和重试 |
| SPI | 需要时钟、片选及双向数据线。ESP 作从机还需协调数据就绪及主机读取时机，现有扩展接口有复用冲突 | 将来持续传输大量数据再评估 |
| I²C | 需要上拉，通常由主机发起读取，ESP8266 侧为软件实现。面板已有 EEPROM 和六轴传感器使用 I²C | 现有传感器总线保持独立 |
| CAN | STM32 有 CAN 控制器，ESP8266EX 无原生 CAN 控制器。需要额外控制器、收发器和总线布线 | 留给长线、多节点或强干扰场景 |

芯片依据见 [STM32F103ZE](https://www.st.com/en/microcontrollers-microprocessors/stm32f103ze.html)、[ESP8266EX 外设表](https://documentation.espressif.com/0a-ESP8266ex_datasheet_en.pdf#page=7)和 [ESP8266EX 接口说明](https://documentation.espressif.com/0a-ESP8266ex_datasheet_en.pdf#page=20)。

**带宽。** 115200 8N1 每方向理论上限 11,520 B/s。常规每 500 ms 一次 PING 与 SAMPLE，约每秒一次状态交换。按最大 3 条回传事件计算，面板发出的两个 74 B 采样加一个 111 B 诊断帧，合计约 259 B/s，占单向带宽约 2.25%。握手、调光和响应另计。突发时的中断延迟和接收峰值由实板验收。

## 3. 接线和一根 USB 线的联调顺序

按普中 F103-Z400 和引出 GPIO13、GPIO15 的 ESP8266 NodeMCU 设计。以芯片 GPIO 号为准，接线前确认开发板型号、排针和跳帽。仅引出普通 RXD/TXD 的 ESP-01 类模块需要另做串口映射与下载隔离。

### 按板上空闲资源选一组线

三版都是 3.3 V、115200、8N1，ESP8266 使用同一份 `node-gateway`。**先断开两板电源和 USB，在 STM32 单独升级后按实际固件接线**。两根信号线交叉收发，另接 GND 到 GND。不要把 ESP 的 GPIO 接到 RS232 端子、DB9 或 5 V。引脚名以实板丝印为准。

| STM32 固件 | STM32 TX → ESP D7 / GPIO13 | STM32 RX ← ESP D8 / GPIO15 | 对其他功能的影响 |
| --- | --- | --- | --- |
| [panel-paired](../../../firmware/panel/profiles/panel-paired.toml) | PB10 | PB11 | 占用 USART3。断电取下 P10 两只跳帽，只接中间一排 PB10T、PB11R。即便改从长排针接相同的 PB10、PB11，仍须隔离 P10 |
| [panel-paired-pf](../../../firmware/panel/profiles/panel-paired-pf.toml) | PF6 | PF7 | 保留 USART2、USART3、SDIO。PF6 和 PF7 在手册版 P1 上相邻两行，分别靠 PF5 和 PF8。外扩 MP3 接口需空置 |
| [panel-paired-pg](../../../firmware/panel/profiles/panel-paired-pg.toml) | PG14 | PG15 | 同样保留两路串口和 SDIO。手册版 P2 上这两针在同一排，需确认没有并口 OLED、摄像头等扩展占用 |

从 USART3 版迁移时，先拔掉连接 P10 的两根信号线，再按实板标记把 P10 恢复到 RS232 侧。不要带着 ESP 跳线恢复跳帽。保留串口表示资源可供独立业务使用，固件不自动开启 RS232 转发。

### 板上复用关系

依据普中《STM32F1xx 开发攻略》标准库版 V2.1 第 2、5、226–227、427、663 页及 HAL 库版 MP3 实验。不同修订版按芯片引脚名和原理图核对。手册版长排针是 P1、P2，P9 用于切换 CAN 和 USB。

| 接口 | 共用资源 | 实际约束 |
| --- | --- | --- |
| USART1 / USB_TTL | PA9、PA10 | 单独用于 Shell 和引导恢复 |
| COMM / P6 | USART2，PA2、PA3 | 选择蓝色 DB9 的 RS232 或 RS485。启用时不要在同脚做 PWM 或 ADC |
| P10 | USART3，PB10、PB11 | 选择第二路 RS232 或无线串口模块 |
| P9 | PA11、PA12 | CAN 和 USB Slave 二选一，USB_TTL 下载口独立 |
| TF 卡槽 | PC8–PC12、PD2 | 单线 SDIO 也会配置 PC9–PC11 上拉。PC11 连到卡的 DAT3，避免与要求启动低电平的 GPIO15 共线 |
| 以太网模块插座 | [ENC28J60 的 SPI 接口](https://www.microchip.com/en-us/product/ENC28J60) | 不装模块也不会多出一路硬件 UART。换用 ESP8266 HSPI 需要两端另做同步收发与片选控制 |

### 定时器版本的验证

[硬件实现](../../../hal/stm32f1-hal/src/panel_uart/timer.rs) 在 72 MHz 时用 TIM8 更新事件触发 DMA2 通道 1 采样 GPIO，TIM6 更新事件触发通道 3 写 BSRR。每位 625 个时钟，每 156 个时钟采样一次。SDIO 继续使用 DMA2 通道 4，点阵使用 DMA1 通道 5。时钟降级或缺少相关硬件时，面板保留本地功能，通信离线。原版使用 [USART3 独立中断](../../../hal/stm32f1-hal/src/panel_uart/hardware.rs)。[板级引脚预留](../src/bsp.rs) · [ST 复用表](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf#page=35)

```sh
# 选定一个面板配置。PG 版将下面的名称改为 panel-paired-pg
PROFILE=panel-paired-pf
cargo test --locked -p gienah-stm32f1-hal --features high,panel-timer panel_uart
python3 -B tools/test_paired_system.py --panel-profile "$PROFILE" --output "target/paired-qemu/$PROFILE"
python3 -B tools/firmware.py build --profile "$PROFILE"
```

双机 QEMU 用 PL011 验证协议和界面，主机测试验证收发波形。二者均不能验证实板 GPIO 时序。实板核对启动日志里的 `Timer UART` 引脚名，观察 TFT 和 Web 的握手、收发和错误计数。在已备份的 TF 卡上运行 `tf info`、`tf ls` 等读操作，确认心跳、命令回执和采样持续，溢出、格式与 CRC 错误不增长。再单独验证两路外部串口设备。

- ESP8266 ROM 下载仍用 GPIO1、GPIO3。应用初始化后切换 UART0 至 GPIO13、GPIO15，独占业务串口，停用同一串口的 Shell。常规诊断进入 RAM 日志，禁止把文本混到协议中。UART1 只有发送能力，GPIO2 还与 LED 共用。GPIO15 在复位采样时必须保持低，所选 STM32 RX 配置为无上拉高阻输入。自制板若要加隔离电路，先检查 GPIO5 与原 I²C 时钟的冲突。[乐鑫 UART 交换电路](https://documentation.espressif.com/esp8266_hardware_design_guidelines_en.pdf#page=16) · [启动电平](https://docs.espressif.com/projects/esptool/en/latest/esp8266/advanced-topics/boot-mode-selection.html) · [NodeMCU 引脚](https://github.com/esp8266/Arduino/blob/master/variants/nodemcu/pins_arduino.h)
- [ESP 接收中断](../../esp8266-onboard-wifi/csrc/panel_uart.c) 与 FIFO 搬运函数驻留 IRAM。1 KiB 接收环承接突发数据，SDK 每次回调先处理板间通信，再推进 HTTP 和 MQTT。发送只在 FIFO 可容纳整帧时进行。硬件错误、溢出及恢复会计数，遇到丢字节时重新寻找分帧边界。

**一个 USB 数据通道就能分两次刷写。两板同时运行仍需要同时得到稳定供电。**

1. 准备实板验收时，先断开两板信号线。用唯一 USB 线接 ESP8266，核对型号及容量、备份现有固件与配置，再刷网关镜像。通过 Wi-Fi 验证本地 Web，未接面板应显示“面板未连接”。
2. 断电，将同一根线换到 STM32 的 USB_TTL，备份并单独烧录面板镜像。离线检查屏幕、按键和本地日志。若已有二级引导，使用与现有布局相符的升级包，保留校准和存储区。
3. 两板断电后接 TX、RX、GND。USB 留给 STM32 查看 Shell，ESP8266 用板卡允许的独立稳压电源，日志从本地 Web 查看。若只有一路电源，需先确认供电口、稳压余量和防倒灌措施。不要并接两个电源输出，不把 5 V 接到 3.3 V 信号脚，不让上电的一端通过 UART 给另一端反向供电。[乐鑫供电说明](https://www.espressif.com/en/products/socs/esp8266ex/resources/)
4. 联调分别覆盖面板先启动、网关先启动、两端同启、单独复位和断网。运行点阵、刷屏和读写 Flash 时，监测 UART 溢出、帧错和看门狗。验证网页和面板能独立诊断，电脑不作为两板之间的中继。

## 4. 串口协议 v1

[帧编解码](../../../service/net/panel-link/mod.rs)和[会话状态机](../../../service/net/panel-link/session.rs)均为无动态分配的 Rust 模块。对消息体做 COBS 编码，以零字节分帧。CRC-16/CCITT-FALSE 覆盖编码前的头和载荷，初值 0xFFFF，多项式 0x1021。所有多字节字段使用小端序。

```text
COBS(version:u8 | kind:u8 | src_boot:u32 | dst_boot:u32 |
     seq:u16 | length:u16 | payload:0..96 | crc16:u16) + 0x00
```

最长 114 B，接收方从字节流增量解码，过长、长度不符或 CRC 错误的帧不执行。正常业务帧除 HELLO 外均在载荷末尾附 4 B 会话号，计入 length。仿真端可用额外零字节隔离启动日志，连续零字节不产生空业务帧。

| 类别 | 方向及载荷 | 行为 |
| --- | --- | --- |
| 0x01 HELLO | ESP → STM，能力位和最低新会话号，目标启动 ID 为 0 | 网关发现面板，单独收到此帧不能判定在线 |
| 0x02 HELLO_ACK | STM → ESP，双方支持的能力位和新会话号 | 回显请求序号，等待确认。单向通路不能保活 |
| 0x04 PING | ESP → STM，会话号 | 首次确认会话，之后每 500 ms 轮询 |
| 0x03 SAMPLE | STM → ESP，52 B 状态加会话号 | 只接收与本次 PING 对应的采样。2 秒未收到有效心跳或回包则标记离线、停止控制、重新握手 |
| 0x10 SET_BRIGHTNESS | ESP → STM，1 B 目标百分比加会话号 | 只允许 0–100，调用面板的[强类型亮度设置](../../../app/gienah-panel/src/peripherals/commands.rs)，不执行远程 Shell 文本 |
| 0x20 GATEWAY_STATUS | ESP → STM，14 B 状态加会话号 | Wi-Fi 或仿真网络、MQTT、RSSI、最近 RTT、累计重试和超时。变化时或每秒发送，失联或超 3 秒未更新显示未知 |
| 0x21 LINK_STATS | STM → ESP，32 B 计数与最多 3 条 19 B 事件，末尾附会话号 | 回显状态请求序号。每条事件保留原会话、事件序号、面板 tick、命令序号、类型和值 |
| 0x11 RESULT | STM → ESP，状态、亮度、会话号 | 0 已应用，1 参数错误，2 忙，5 同序号内容冲突。值 255 表示未知。3 离线和 4 超时由网关本地判定 |

基础协议测试的 HELLO 可使用空载荷，对应的 HELLO_ACK 只含会话号。两端配对产品会协商诊断能力。STM32 使用芯片 UID 和备份域计数生成启动 ID。网关发出的会话号下限使面板失去备份电源、复用旧启动 ID 后仍须建立更高的新会话。只接受与当前网关启动关联的面板日志，跨会话补报时保留原始会话号。

**命令可靠性。** 一次只允许一条未完成控制。350 ms 未获回执且请求仍有效时，沿用原序号重发，最多重试两次。接近过期的命令可能没有重试机会，已发出的请求仍可在原 1,050 ms 回执窗口内确认。相同请求只执行一次、重复返回缓存结果。对端重启、重连或序号用尽后重新建立会话，旧启动 ID、旧会话、迟到回执不得更改当前状态。上层用 `commandId` 关联设备、两个启动 ID、会话号与命令序号。跨会话禁止自动重发未确认操作。CRC 用于误码检测，不提供身份认证。

**状态语义。** 收到“已应用”表示面板软件已接受设置，后续快照用于核对。该信号不能证明实际灯珠通电或亮度达到某个物理值。超时后若亮度读回与目标一致，显示“当前值一致，原回执缺失”，保留原始超时记录。

**采样布局。** 偏移 0–3 为点阵亮度、相对光照、看门狗状态、任务数。4、8、12 是 32 位 tick、已用堆和总堆。16、20 是 MCU 和 MPU6050 芯片温度，单位 0.01 °C。24–47 依次为三轴加速度 mg 和三轴角速度 mdps，均为有符号 32 位。48–51 是灯效模式、八灯位图、蜂鸣器、旋钮联动。缺失光照为 255，缺失温度和轴值为 i32 最小值。显示缺失时保留空值，不当作零。两个温度都不代表环境温度。

## 5. 三端实际功能

| 入口 | 监测与操作 | 异常处理 |
| --- | --- | --- |
| [STM32 TFT](../../../service/interaction/tft-display/monitor/) | 顶栏显示 UART、网络和 MQTT。监测页保留双温、六轴、相对光照、按键、资源和看门狗。通信页显示心跳、RTT、收发、错误、重试及近期事件 | 断网保留本地操作。触摸底栏或长按 KEY0、KEY1 约 600 ms 切页，短按释放切灯效，SOS 与消警优先。USART1 可用 `link status`、`link events` 和 `io page communication` |
| [ESP8266 本地 Web](../../../app/gienah-node/assets/panel.html) | 查看三节点链路、各自资源和计数，调光并追踪最近命令。网关设置保留配网、MQTT、板载 LED 和密码管理 | Server 断开时仍可在同一局域网调光。UART 不可用时锁止调光，显示末次采样。刷新串行排队，后台、配网或升级时抑制额外查询 |
| [Server 控制台](../../../server/frontend/src/panel/) | 选择设备，查看拓扑、实时采样、分钟历史、链路诊断和告警。命令记录可跳转到按命令 ID 筛选的事件，支持来源、方向、等级、类型与 CSV 导出 | 数据过期时停止下发。按会话、缺测和断采拆分趋势。历史 Server 命令单独显示，现场重新调光不改写过去的回执 |

本地 Web 和 Server 都要登录并首次修改默认密码。网关接入已有 Wi-Fi 配置时优先使用已保存记录。空配置或连接失败时，通过 `ESP8266-IoT-Setup` 配网热点进入网关页面，默认地址为 `192.168.4.1`，如网段冲突可能使用 `192.168.5.1`。以实际 DHCP 网关地址为准。首次凭据见 [设备配置常量](../../../app/gienah-node/src/config.rs)。配对版正常联网后关闭配网热点转发，不为通用路由功能保留 NAPT 表。现有非配对固件不受此选项影响。

Server 默认监听 HTTP 8080 和 MQTT 1883，可用 [环境变量](../../../server/backend/src/config.rs) 配置。先 `make server-build`，再 `make server-run`。实板网关的 MQTT 配置填写 Server 的局域网 IPv4 和 Broker 端口。每对板需唯一设备 ID，默认 `esp8266-001`，可在编译网关时设置 `GIENAH_DEVICE_ID`，限 1–23 个英文字母、数字、下划线或短横线。配对构建不注入本机 Wi-Fi 凭据。

**部署边界。** 现有 HTTP 和 MQTT 运行在受信任的局域网。HTTP 接口校验会话与 CSRF，配对控制拒绝经外部 MQTT 直接写入命令。设备启动号、会话号和 CRC 只能处理误码、错投和迟到数据。Broker 未对每台设备启用独立身份认证和 TLS，请勿把监听端口直接暴露到公网。

## 6. 通信与记录

### 本地 Web

| 接口 | 用途 |
| --- | --- |
| `GET /api/panel`、`GET /api/link` | 当前面板状态、最近命令、两端计数与数据年龄 |
| `POST /api/panel/brightness` | 表单 `value=57`，0–100 的整数。页面同时提交 `gatewayBoot`、`panelBoot` 与 `session`。成功受理返回 HTTP 202 与命令 ID |
| `GET /api/panel/commands/{id}` | 查询网关命令状态、来源、序号与实际回执 |
| `GET /api/link/events`、`GET /api/link/events/command/{id}` | 网关最近的全部事件或指定命令事件。每页最多 3 条，下一页在路径后追加 `/{nextBefore}` |

面板保留最近 4 条事件，通信页展示最近 3 条。网关保留 32 条结构化事件、8 条命令记录以及独立的短期拒绝记录。关联的命令 ID 与通信事件一起保存，独立于命令记录的淘汰。未上送事件被覆盖或面板事件序号有缺口时，丢失数量计入 `logDrops`。设备重启清空这些 RAM 记录。网关日志只保存类型、方向、来源、时序与计数等必要信息，不保存密码、Cookie 或完整控制报文。

### MQTT 和 Server

网关使用 `iot/devices/{deviceId}/` 下的 `status`、`panel/telemetry`、`link/metrics` 和 `link/events`。通常每 1 秒上报面板，每 2 秒上报链路计数，状态或亮度变化可提前上报。面板控制请求通过 `commands` 传递，按 `ack` 关联，拒绝 retained 控制。网关同时最多有一条调光在途，拒绝过期、冲突或不属于当前板对的命令。

```text
用户 → POST /api/devices/{deviceId}/panel/brightness  {"value":57}
Server → SQLite 记录 PENDING → MQTT → 网关 → UART SET → STM32
STM32 → UART RESULT → 网关 → MQTT ACK → Server 更新记录 → SSE 通知页面
STM32 → 后续 SAMPLE → 两套页面的当前读数
```

两套页面都提交操作时的板对身份。Server JSON 用 `expectedIdentity` 对象携带 `gatewayBoot`、`panelBoot` 和 `session`，本地 Web 使用同名表单字段。API 在锁内核对身份，换板或重连后旧请求返回 409，不产生串口控制帧。兼容调用可以只提供 `value`，含义是操作请求到达时的当前面板。

Server 会分别判断网关是否连接、UART 是否正常和最近采样是否有效。超过 4 秒的面板数据禁用远程控制。命令在网关的有效期是 5 秒，Server 等待回执超过 6 秒或对应会话中断会记为 `UNKNOWN`，不自动补发。面板本地操作和网关本地 Web 操作可改变当前采样，Server 历史命令只记录从 Server 发出的请求。

[Server 数据与 API](../../../server/backend/README.md) 记录了按设备查询、SSE 类型和 SQLite 保留策略。原始遥测默认保留 24 小时，分钟聚合 30 天，通信事件 7 天，命令 30 天，另有全库行数限制。分钟统计按 UTC 分钟与两个启动 ID、会话隔离，提供有效样本数、均值、极值、断采数与看门狗异常计数。

## 7. 验收边界

- [双机环境](../../../tools/paired_qemu.py) 让 Cortex-M3 与 LX106 分别运行自己的 GienahOS 产品镜像。Cortex-M3 使用 LM3S 的 PL011 UART0 作为 Shell、UART1 作为板间通信、UART2 输出测试用图像。无 Flash 写入的 [QEMU loader](https://www.qemu.org/docs/master/system/generic-loader.html) 为仿真备份域提供启动号。屏幕使用实际 Rust 绘图与 [RGB565 解码](../../../tools/panel_capture.py)，抓屏不占用业务 UART。
- LX106 使用 [XTFPGA 的 OpenCores 以太网](https://github.com/qemu/qemu/blob/master/hw/xtensa/xtfpga.c) 和 [smoltcp 适配](../../esp8266-nodemcu/src/openeth.rs)，虚拟网关经真实 TCP 访问本机 MQTT。Web 转发只绑定 127.0.0.1。仿真不提供射频读数，UI 明确显示有线网络。生产 ESP8266 换用 NONOS SDK、lwIP 和板载 Wi-Fi。
- 故障覆盖坏 CRC、单次与连续丢回执、双向和单向断线、重启及启动 ID 复用、Server 重启、离线调光、回执丢失但读数变化、日志过滤与导出。只验证演算及采样链路，传感器由仿真外设提供。另用主机 SDK 模型测试接收溢出、复位、配网和 TCP 背压。
- 实板 STM32 使用单槽引导，应用起点 `0x08004000`，工厂镜像起点 `0x08000000`。仿真 LM3S 只有 256 KiB Flash，配对的 QEMU 镜像直启。ESP8266 实板使用 4 MiB 布局和 eboot。实板只使用各自 `hardware` 目录的产物，按 `manifest.json` 核对板卡和 SHA-256。更换板卡前核对容量与原有分区。
- 上板时应分别核对 GPIO15 复位电平、两端接收峰值及错误计数、点阵刷新和 Flash 操作期间的串口表现、真实 Wi-Fi 重连、SDK 最小空闲堆与回调栈余量。再核对 TFT 触摸、LED 实际亮度、同时供电和断电恢复。QEMU 测试不替代这些检查。
