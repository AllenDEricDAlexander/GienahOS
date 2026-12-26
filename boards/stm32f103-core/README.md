# STM32F103ZET6 核心板 V1.3

按原理图第 1 页 U1 的 **STM32F103ZET6** 和第 4 页 PCB 丝印选板。请核对实物芯片顶标。此目标使用 512 KiB 内部 Flash、64 KiB 内部 SRAM 和 Cortex-M3，和 `stm32-bluepill` 分开构建。

## 首次上板

1. 在仓库根目录运行 `make firmware BOARD=stm32f103-core PROFILE=diagnostics`。首次使用 Rust 交叉编译时先执行 `rustup target add thumbv7m-none-eabi`。
2. 用 SWD 连接 JP6。1 脚为板上 3.3 V 电源网，按探针说明接参考电压，2 脚 SWDIO（PA13），3 脚 SWCLK（PA14），4 脚 GND。先确认供电方式，避免把两个供电输出并联。
3. 先备份原程序和需要保留的数据。在编程器中选择 STM32F103ZE，从构建目录 `target/firmware/stm32f103-core/diagnostics/hardware/direct/` 打开 `factory.hex`，写入并校验。HEX 自带地址，改用同目录 `factory.bin` 时起始地址为 **`0x08000000`**。两者任选其一。
4. 将 JP3 的 **1–2、3–4** 两对分别短接，对应板载 CH340C 的 TXD ↔ PA10 和 RXD ↔ PA9。连接丝印 **USB_TTL** 的接口，串口设为 **115200、8N1、无流控**，关闭终端自动 DTR/RTS。另一只 USB_DEVICE 接到 PA11/PA12，不提供此 Shell。
5. 保持 BOOT0 为低，松开 KEY0，按 RESET。KEY0 与 BOOT0 共线，按住复位可能进入片内下载程序。CH340C 的 DTR/RTS 接到了自动下载电路，如果打开终端后一直复位，先检查控制线。

只刷 `hardware` 目录中的完整镜像。带引导器时 `firmware.elf` 只有应用槽，不能替代完整镜像。`make flash` 是 ESP8266 入口。`cargo run` 的 [runner](../../tools/run_stm32.py) 只接受芯片、初始栈和起始地址匹配的直启应用，调用时会使用 probe-rs 访问硬件。

### 板载 CH340C 串口下载

板载 USB_TTL 也能烧录。插好 JP3 的两对串口跳帽，关闭其他串口程序。图纸标明 BOOT0、BOOT1 默认下拉，KEY0 连接 BOOT0，无需改成其他跳帽位置。JP3 上标有电源和 GND 的三排不能短接。

本板上实测可用的下载参数为 **57600、8E1**。使用 pyserial 的逻辑值，依次置 `dtr=True`、`rts=True`，等待约 200 ms，清空接收缓冲，再置 `dtr=False` 并保持 `rts=True`，等待约 120 ms 后发送同步字节 `0x7F`。确认响应 `0x79`、设备 ID `0x0414` 和容量 512 KiB 后再下载。使用 [ST 串口协议](https://www.st.com/resource/en/application_note/an3155-usart-protocol-used-in-the-stm32-bootloader-stmicroelectronics.pdf)，保留旧程序时先备份受影响的完整页，按 2 KiB 页擦写和回读校验。下载结束后复位并释放 DTR/RTS，切回 **115200、8N1**。使用串口自动下载时无需一直按住 KEY0。

## 3.5 寸 TFT 开机画面

![GienahOS 开机图标和字标](../../service/interaction/tft-display/assets/gienah.svg)

接入兼容的 320×480、16 位 8080 并口屏后，三个硬件配置都会自动探测屏幕，横屏显示 GienahOS、芯片型号、当前主频和固件版本。屏幕缺失或寄存器回读失败时打印 `TFT offline`，继续启动 Shell。可选的 `disp0` 仍然指外接 SSD1306，未接 OLED 时它离线不影响 TFT。

72 MHz 下默认启用[欧泊流光与星尘](../../service/interaction/tft-display/effects.rs)。彩光沿字形移动，68 颗粒子在背景中升起、闪烁和淡出。图标和底部信息保持静止。低优先级任务 `tft_anim` 以 25 帧/秒为目标，分批更新字标与粒子区域，每批结束后释放 FSMC，允许 `board sram` 在两批之间访问外部 SRAM。硬件固件为该任务预留 2 KiB 静态栈。未接屏时不启动动画任务，回退到 8 MHz 时显示静态画面。

实测使用普中 3.5 寸 TFT。断电后按引脚定义核对接口及供电。核心板原理图中的 JP5 为 32 针，其他版本的插座针数和排列可能不同。数据总线 D0–D15 与外部 SRAM 共用，PG12 接 NE4，PG0 接 A10，PD4 接 RD，PD5 接 WR，PB0 为背光控制信号，复位与 NRST 共用。[FSMC 并口连接参考](https://www.st.com/resource/en/application_note/an2790-tft-lcd-interfacing-with-the-highdensity-stm32f10xxx-fsmc-stmicroelectronics.pdf)

| 串口命令 | 功能 |
| --- | --- |
| `board lcd` | 查看背光、扫描方向、特效状态和已完成的动画帧数。连续查询时 `fx=on` 对应的 `frames` 应递增 |
| `board lcd fx off`、`board lcd fx on` | 恢复静态画面、重新开启动画。设置在本次运行期间有效 |
| `board lcd mirror`、`board lcd flip` | 分别切换镜像和 180° 旋转，立即重绘 |
| `board lcd reset` | 恢复默认方向并重新探测和绘制，仅复位 LCD 控制器 |
| `board lcd off`、`board lcd on` | 切换 PB0 背光信号，关闭时暂停刷新，开启时沿用原特效设置。实际亮灭取决于模块接线 |

方向调整保存在 RAM，重启恢复默认值。实测模块的型号寄存器返回零，[驱动](../../hal/stm32f1-hal/src/tft.rs) 会检查原生窗口、扫描方向、像素格式和显示状态。该模块需要反色并交换红蓝通道，其他屏即使尺寸相同也可能需要不同的初始化序列。

图标使用 [SVG 源文件](../../service/interaction/tft-display/assets/gienah.svg) 和随代码提交的 RGB565 游程数据。[绘制代码](../../service/interaction/tft-display/banner.rs) 直接写入屏幕显存，无需 300 KiB 整屏缓冲区。正常编译不依赖图形工具。修改 SVG 后，在仓库根目录执行以下命令。若移动了字标或图标，还需同步调整动画区域和粒子位置。主机测试会检查 256 个相位的局部更新、循环接缝和静态画面恢复。

```sh
npm install --prefix target/tft-art --no-save --ignore-scripts @resvg/resvg-js@2.6.2
NODE_PATH="$PWD/target/tft-art/node_modules" node service/interaction/tft-display/assets/pack.cjs
python3 tools/test_stm32_tft.py
```

## 验收

正常启动会看到 `STM32F103ZET6 ALIENTEK Core Board V1.3`、`Clock=HSE/PLL HCLK=72000000 PCLK1=36000000 PCLK2=72000000` 和 `gienah>`。LED0 每 500 ms 翻转一次。未接 SSD1306 时 `disp0` 离线是预期行为。

| 串口命令 | 检查项 |
| --- | --- |
| `sys`、`uptime`、`ps`、`free` | 诊断版有 5 个基础任务，启动动画后共 6 个。tick、切换次数和 `feeds` 递增，堆分配 `failed=0` |
| `adc 4` | 读 PA4。每行的 `raw` 和毫伏来自同一次 12 位转换，毫伏值按 `raw × 3300 / 4095` 向下取整。浮空输入只适合检查命令链路 |
| `pwm set 2 1000 500`、`pwm get 2`、`pwm off 2` | 先确认 PA2 没有其他输出驱动。输出期间 `adc 2` 会报告忙，关闭后可重新采样。用示波器或逻辑分析仪核对 PA2 波形 |
| `stats` | `heartbeats`、`packets`、`led_toggles` 持续增长 |
| `board led1 on`、`board led1 off` | PE5 的 LED1 分别点亮、熄灭。PB5 的 LED0 心跳不受影响 |
| `board` 或 `board keys` | 运行中按住 KEY0 或 KEY_UP 再回车，PE4 或 PA0 应从 `up` 变为 `down`。松开后重读 |
| `i2c scan`、`board eeprom 0` | PB6/PB7 的 24C02 在 `0x50` 应答。命令读取一个字节，地址范围 0–255，不写 EEPROM |
| `parts` | 识别到 W25Q128（`EF4018`）或 GD25Q128（`C84018`）时显示 16777216 字节、4096 字节扇区、`config=off ota=off` |
| `fs info`、`fs write /state ok`、`fs cat /state` | 诊断版只用 RAM，重启后数据丢弃 |
| `board sram` | 仅诊断版，按需对 U2 IS61LV51216（FSMC NE3，`0x68000000`）抽查 21 个半字。会临时写入并恢复样本，覆盖 19 根地址线及首尾位置。驱动保持 TFT 的 NE4 片选无效。抽检时请勿并发操作共享总线。启动、任务和堆不使用外部 SRAM |

外部 8 MHz 晶振或 PLL 启动超时会报告 `HSI fallback` 并使用 8 MHz 内部时钟。此时仍可用相同串口参数排查 X1、负载电容及供电。外部存储探测失败会输出 `offline` 或 `no ACK`，不阻止进入 Shell。

### 看门狗与复位原因

启用 `watchdog` 的实板镜像会在启动时核对预分频和重载寄存器。正常日志为 `IWDG nominal=8000ms PR=5 RLR=2499 verified`。按 40 kHz 低速内部时钟计算，超时为 `(2499 + 1) × 128 / 40000 = 8` 秒，实际时间随片内振荡器变化。[STM32F103ZE 数据手册，第 63 页](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf#page=63)

遇到 `IWDG configuration unverified` 时，固件会继续调度和喂狗，但无法确认超时长度。用 `sys` 可检查软件监控状态。验证硬件复位需要让已注册的心跳超期并保持客户端存活，等喂狗次数停止增长，随后应自动启动并打印 `reset=IWDG`。期间保持 BOOT0 为低，避免重新打开串口或操作 RESET。普通诊断镜像没有主动触发故障的 Shell 命令。

### 可选的串口自动检查

烧录 `diagnostics` 后，先关闭其他串口终端。将示例端口替换为 CH340C 的实际设备名，再在仓库根目录运行[检查脚本](../../tools/check_stm32_core.py)。使用 `uv` 会自动准备 pyserial 3.5，已安装该依赖时也可直接用 Python 3.9 及以上版本运行。

```sh
uv run tools/check_stm32_core.py --port /dev/cu.usbserial-123
```

看到提示后松开两个按键，在 30 秒内按一次 RESET。脚本等待目标板的启动信息，随后只发查询命令，两次采样核对 tick、任务切换、喂狗及演示计数，检查任务、堆、RAM 卷、按键初始状态和两颗存储芯片。脚本不会烧录、切换输出、写文件或执行 SRAM 测试。串口驱动打开时可能短暂改变 DTR/RTS。返回 `[PASS]` 后仍需目视检查 LED、操作按键，并按需检查 ADC、PWM、SRAM 和看门狗复位。

## 实板验证

实际烧录的是 `diagnostics`。已验证串口启动、72 MHz 时钟、GD25Q128 识别、24C02 读取，以及下列外设。DAC 激励、全片 SRAM 写入、显存逐像素回读和心跳故障注入使用从片内 SRAM 运行的临时测试程序。启动固件不自动执行这些测试。

| 项目 | 观测结果 |
| --- | --- |
| ADC1 | PA1–PA7 连续 700 次读数均与同一次采样的标称毫伏值匹配，期间有 12 次遥测输出。PA4、PA5 使用片内 DAC 无缓冲回环，704 次采样中各档均值与输入码最多相差 3 个码，未做外部电压校准 |
| TIM2 | PA2 实测 50 Hz、1 kHz、10 kHz 和 0% 至 100% 多档占空比。1 Hz 切到 1 kHz、50% 时首个下降沿约 503 µs。读取 GPIO 输入电平，用同源 DWT 计时，未用示波器校准 |
| 外部 SRAM | NE3 覆盖 1 MiB、524,288 个半字，逐块写入、验证两个字节通道并恢复，零错误。Shell 的 `board sram` 只做 21 点抽检 |
| 独立看门狗 | 停止心跳后，喂狗计数停止增长，约 8.05 秒后自动重启，串口报告 `reset=IWDG` |
| TFT | 静态画面 480×320 共 153,600 个像素逐个比对通过。动态画面连续读回 256 帧及回绕后的两帧，逐帧显存校验值与主机渲染一致。穿插 SRAM 抽检后画面保持，关闭特效后恢复静态画面 |

`core`、`files` 的引导和外部 NOR 文件写入由构建、主机测试及仿真覆盖。本次未在实板上擦写外部 NOR 或写入 EEPROM，也未进行物理断电试验。

## 目标配置和连线

| PROFILE | 复位路径 | 用途 |
| --- | --- | --- |
| `diagnostics` | 直启，应用位于 `0x08000000` | 首刷、LED 心跳、遥测任务、RAM 文件、按需 SRAM 检查及可选外接 OLED |
| `core` | 16 KiB 引导器 → 单槽应用 `0x08004000` | 引导先打印 `BOOT CONFIRMED A`。LED0 常亮，用 `boot` 查看状态 |
| `files` | 同 `core` | 仅此配置允许在已识别的 16 MiB SPI NOR 的 `0xFFE000`、`0xFFF000` 两扇区交替写入小文件。测试前确认末尾 8 KiB 可用。未识别外部芯片或文件卷损坏时保持未挂载 |

`core` 和 `files` 的完整 512 KiB 镜像位于 `target/firmware/stm32f103-core/<配置>/hardware/stm32-loader/`，含引导器、应用和两页 2 KiB 引导记录。两种配置均从 `0x08000000` 烧录。详见[引导分区](../../bootloader/README.md#stm32f103zet6-physical-layout)。本板不提供网络、OTA 或实板双槽回滚。

- GPIO 编号为端口序号乘 16 加引脚号（A=0，G=6）。例如确认 PE2 空闲后依次执行 `gpio mode 66 out`、`gpio set 66 1`、`gpio get 66`、`gpio set 66 0`。专用连线及已占用引脚由[板级代码](src/bsp.rs)保护。
- TIM2 使用 PA1–PA3，通道 1–3 共用周期。仅接受定时器时钟可整除且计数分辨率至少 1000 的频率。单通道变频会立即装载新周期，同频调整占空比在自然更新时生效。多路输出时先关闭其他通道再改频率。通道 0 留给 WK_UP。
- ADC1 使用 PA1–PA7。测量前确认 JP1 的 VREF 参考端接法及实际参考电压，`adc 1` 读取 PA1，毫伏值按 3.3 V 估算。正在输出 PWM 的引脚禁止采样。PB0/PB1 留给 LCD 和触摸接口。
- SPI2 的 PB12/PB13/PB14/PB15 依次为 CS、SCK、MISO、MOSI。U3 在原理图上是 W25Q128，本次实板返回了 [GD25Q128 系列的识别码](https://download.gigadevice.com/Datasheet/DS-01121-GD25Q128H-Rev1.2.pdf#page=19) `C84018`。固件按完整 JEDEC ID 选择型号，未知型号只报告 ID 并保持离线。I²C 软件总线共用 PB6 SCL、PB7 SDA。TF 卡 SDIO、USB_DEVICE、触摸和摄像头没有应用驱动。首次上板不需外接模块。

## QEMU

```sh
make test-profile BOARD=stm32f103-core PROFILE=diagnostics
python3 tools/test_qemu.py stm32-core
python3 tools/test_qemu_stress.py stm32-core stm32-files
make qemu BOARD=stm32f103-core PROFILE=diagnostics
```

常规回归使用原版 QEMU 的 `lm3s6965evb`，运行 Cortex-M3 指令、SysTick、异常和任务切换，串口为 PL011。引脚检查、PWM 参数计算及 SPI NOR 驱动与实板共用，电平、ADC、I²C 应答、SPI 对端均为模拟数据。`core` 模拟 W25Q128，`diagnostics` 和 `files` 模拟实测的 GD25Q128。可用 `board key0 down`、`board key0 up`、`board wk_up down`、`board wk_up up` 注入按键。FSMC 测试返回 `Unsupported`。

### 可选的硬件镜像回归

[测试脚本](../../tools/test_stm32_core_qemu.py) 在扩容的 `stm32vldiscovery` 上直接运行上述三个硬件 BIN。该机型默认只有 128 KiB Flash 和 8 KiB SRAM，需在独立的 QEMU 源码目录中把 `include/hw/arm/stm32f100_soc.h` 的 `FLASH_SIZE` 和 `SRAM_SIZE` 分别改成 `(512 * 1024)`、`(64 * 1024)`，保持其余设备实现不变。以 [QEMU 11.2.0](https://download.qemu.org/qemu-11.2.0.tar.xz) 为例，准备好编译器、GLib、pkg-config 和 Ninja 后，在该源码目录运行以下命令。生成的本地可执行文件无需替换系统 QEMU。

```sh
mkdir -p build-ze
cd build-ze
../configure --target-list=arm-softmmu --disable-docs
ninja qemu-system-arm
```

回到 GienahOS 根目录运行 `python3 tools/test_stm32_core_qemu.py --qemu /path/to/build-ze/qemu-system-arm`，可加 `--reuse` 测试已构建的硬件镜像。它检查真实向量、USART1 中断接收、连续输入、引导校验与损坏副本拒绝，以及外设缺失时的降级。该模型是固定 24 MHz 的 STM32F100，未模拟 RCC，固件会进入 HSI 回退，仿真时间不代表实际秒数。该模型没有 TFT 和 IWDG，预期会看到屏幕离线及看门狗配置未核实的提示。它只检查外设缺失时能否继续启动。

硬件依据包括用户提供的核心板 V1.3 原理图、[ST 数据手册 DS5792](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf)、[参考手册 RM0008](https://www.st.com/resource/en/reference_manual/rm0008-stm32f103xx-advanced-armbased-32bit-mcus-stmicroelectronics.pdf) 和 [FSMC 应用说明 AN2784](https://www.st.com/resource/en/application_note/an2784-using-the-highdensity-stm32f10xxx-fsmc-peripheral-to-drive-external-memories-stmicroelectronics.pdf)。
