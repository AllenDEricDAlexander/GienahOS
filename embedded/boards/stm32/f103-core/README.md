# STM32F103ZET6 核心板 V1.3 与普中 F103-Z400

两块板都使用 **STM32F103ZET6**、512 KiB 内部 Flash、64 KiB 内部 SRAM 和 Cortex-M3，和 `stm32-bluepill` 分开构建。请先核对芯片顶标、丝印及按键接法。V1.3 原理图的 KEY0 与 BOOT0 共线，普中 F103-Z400 使用四个独立按键，KEY0 极性也不同。

## 普中 F103-Z400 四键声光面板

与 ESP8266 联动时选择 [panel-paired 和 node-gateway](docs/esp8266-wifi.md)。USART1 继续用于 Shell 和引导恢复，新增 USART3 用于板间通信，配对版 TFT 可查看 UART、网络及 MQTT 状态，按住 KEY0 或 KEY1 约 600 ms 可翻页。以下 `panel` 与 `panel-boot` 是独立使用的配置。

带 KEY0、KEY1、KEY2、KEY_UP 和 PB8 有源蜂鸣器的板子使用 [panel 配置](../../../firmware/panel/profiles/panel.toml)。首次使用 Rust 交叉编译时先执行 `rustup target add thumbv7m-none-eabi`。

```sh
make test-profile PROFILE=panel
make firmware BOARD=stm32f103-core PROFILE=panel
```

将 `target/firmware/stm32f103-core/panel/hardware/direct/factory.hex` 写入并校验，或将同目录的 `factory.bin` 写到 `0x08000000`。使用板载 USB_TTL 时，核对 RX ↔ PA9、TX ↔ PA10 两个跳帽。串口为 **115200、8N1、无流控**。启动日志中有 `Puzhong F103-Z400` 和 `Gienah Panel`。启动默认 DS0 慢闪、蜂鸣器静音，点阵显示彩色菱形。点阵灯效、闹钟和主题可以用 `io config save` 保存。DS0 模式和遥控学习记录只在本次运行中有效。

| 短按 | 引脚与有效电平 | 操作 |
| --- | --- | --- |
| KEY0 | PE4 低 | 慢闪 → 快闪 → 双闪 → 常亮 → 慢闪 |
| KEY1 | PE3 低 | 按相反方向切换 |
| KEY2 | PE2 低 | 进入循环 SOS，再按一次恢复之前的普通灯效 |
| KEY_UP | PA0 高 | 关掉 DS0 并静音，再按恢复普通灯效。每日闹钟响起时先消除本次提醒 |

慢闪每 500 ms 翻转，快闪每 200 ms 翻转，双闪每秒亮两次、每次 100 ms。SOS 为三短、三长、三短，短亮 150 ms，长亮 450 ms，整组连同停顿为 4.75 秒。DS0 由 PB5 低电平点亮，蜂鸣器由 PB8 高电平经 Q2 驱动。两路电平在同一次 GPIOB BSRR 写入中切换。普通灯效始终静音。KEY0、KEY1 也可退出 SOS 并切换模式。

按键和蜂鸣器电路见《普中 STM32F1xx 开发攻略 V2.1（标准库版）》印刷页 149、155。这里控制的是板载 DS0，独立的 PE5 指示灯仍可用 `board led1 on`、`board led1 off` 控制。四键、PB5、PE5、PB8 均由板级代码保留，通用 GPIO 命令不能接管。

| 串口命令 | 作用 |
| --- | --- |
| `panel`、`panel status` | 当前模式、LED 与蜂鸣器输出、消抖后按键位图、各键次数和输出翻转计数 |
| `panel slow`、`panel fast`、`panel double`、`panel on` | 直接选择普通灯效 |
| `panel next`、`panel prev` | 同 KEY0、KEY1 |
| `panel sos`、`panel off` | 启动循环声光报警、关灯静音 |
| `stats`、`board keys` | 前者同时显示面板、屏幕和传感器状态，后者显示四键状态，PA0 在串口中写作 `WK_UP` |
| `sensors`、`sensors status` | 查询光敏原始值、相对亮度、主题、运动数据、芯片温度及采样计数 |
| `sensors raw` | 同一组样本的原始值（`raw_mg`、`raw_mdps`）和处理结果（`accel_mg`、`gyro_mdps`），单位已换算 |
| `sensors cal` | 校准阶段、已采面数、当前朝向、连续稳定样本数、三轴零偏和正负端点 |
| `sensors zero`、`sensors six`、`sensors cancel` | 重新静止校零、启动六面采集、取消正在进行的采集 |
| `sensors save` | 将整组有效参数写入板载 24C02 并回读校验 |
| `sensors auto`、`sensors dark`、`sensors light` | 自动模式、强制深色、强制浅色。重启时使用已保存的偏好，未保存时默认自动 |
| `board lcd logo`、`board lcd monitor` | 常驻播放原 Logo 或返回实时状态页 |

### 面板存储

`panel` 与 `panel-boot` 使用相同的数据布局。首次使用请核对 SPI NOR 的末尾 72 KiB 和 24C02 的分区。启动时只探测和读取，不格式化介质。NOR 未识别或无可恢复的文件快照时，`fs info` 报告未挂载，不会改用 RAM。空白扇区可直接挂载，第一次写入才创建快照。

| 介质与范围（含两端） | 用途 | 写入时机 |
| --- | --- | --- |
| NOR `0x000000–0xFEDFFF` | 保留，驱动禁止擦写 | 无 |
| NOR `0xFEE000–0xFFDFFF` | 64 KiB 循环日志，16 个扇区，每条占 128 B | `board log add` 或 `board log snapshot` |
| NOR `0xFFE000–0xFFFFFF` | 两个 4 KiB 扇区交替保存文件快照 | Shell 写入、追加、删除自动同步，OS 调用者显式 `sync()` |
| 24C02 `0x00–0x3F` | 主题、点阵灯效与亮度、运行状态、行序、八路灯策略及每日闹钟 | `io config save` |
| 24C02 `0x40–0x7F` | 触摸四点校准 | 成功校准或 `io touch save` |
| 24C02 `0x80–0xBF` | MPU6050 六面校准及零偏 | `sensors save` |
| 24C02 `0xC0–0xFF` | 保留原数据 | 无 |

**文件与日志**　先用 `parts`、`fs info`、`fs ls` 查看介质和已有文件。以下示例使用一个未占用的文件名。写入会替换同名文件，追加超限会保留原内容。

```text
fs write /note panel
fs append /note -ready
fs cat /note
board log add storage-ready
board log snapshot
board log tail 2
```

等命令返回后按 RESET，再执行 `fs cat /note` 应读到 `panel-ready`。用 `fs rm /note` 删除。文件名最多 16 个 ASCII 字节，可用字母、数字、点、短横线和下划线。单层目录最多 16 个文件，每个 232 字节，可同时打开 4 个句柄。重复写入相同内容不产生新快照。用 `fs info` 查看已提交的序号和 `dirty`。写失败后内存中的修改可能尚未持久化，检查介质后执行 `fs sync` 重试，确认 `dirty=false` 再复位。

新格式 GNF2 读取旧 GNF1 的 4 个 96 字节文件，首次修改并同步时写入另一扇区。CRC32 和最后写入的提交标志用于识别有效快照。旧固件不识别 GNF2，降级前请备份文件。日志与文件独立，每条最多 114 字节文本，按新到旧读取，最多容纳 512 条，写满后按扇区淘汰最早的 32 条。`board log` 默认查看最近 8 条，`snapshot` 记录 tick、模式、相对光照、六轴温度、堆和任务数。日志按需扫描，适合低频事件。QEMU 只模拟两个日志扇区和两个文件扇区，重启仿真进程会清空模拟介质。

**偏好设置**　运行 `sensors dark`、`io brightness 60` 后执行 `io config save`。启动时自动加载，`io config status` 查看当前值和保存状态，`io config load` 放弃未保存修改。`io config defaults` 只重置运行时偏好，再执行 `io config save` 才会持久化。三种 EEPROM 记录分别使用两个 32 字节槽和回读校验。相同配置不重复写入，不覆盖未知格式。PA1 接线模式、即时按键和响铃状态不保存。

**TF 卡**　实板使用单线 SDIO（PC8 数据、PC12 时钟、PD2 命令，PC9–PC11 保留）和 DMA2 通道 4。按命令探测，需已有 MBR 第一分区和 FAT16 或 FAT32，仅访问根目录 8.3 短文件名。暂不识别 exFAT、GPT、FAT12 或无分区表的裸卷。卡上 FAT 没有掉电事务保护，请在命令完成后再取卡。

```text
tf info
tf ls
tf create PIC.RGB
tf append PIC.RGB 0 00f8e0071f00
tf read PIC.RGB 0 6
tf stat PIC.RGB
tf log panel-ready
```

`tf ls 16` 从第 17 项继续。`tf log` 追加一行到 `PANEL.LOG`。二进制写入要求偏移量等于当前长度，每次最多 40 字节，读取最多 128 字节。可用[串口工具](../../../../tools/flash/panel_tf.py)传送小图片、下载日志。上传会校验回读内容，已存在的文件不会被截断。续传时加 `--resume` 检查已有前缀。大文件建议用读卡器。图片按原始字节保存，不自动解码或显示。

```sh
uv run tools/flash/panel_tf.py --port /dev/cu.usbserial-140 put icon.bmp ICON.BMP
uv run tools/flash/panel_tf.py --port /dev/cu.usbserial-140 get PANEL.LOG panel.log
```

### 启动与实时状态页

以下界面由固件的 RGB565 绘制代码重放实板读数生成。两种主题使用同一组采样，便于对照。外设控制页使用示例灯效和实测遥控码。

| 浅色模式 | 深色模式 |
| --- | --- |
| ![光照充足时的浅色状态页](docs/monitor-light.png) | ![遮挡 LS1 后的深色状态页](docs/monitor-dark.png) |

正常上电时，终端逐行显示时钟、复位原因、内存、串口、存储、TFT、按键、传感器和看门狗。绿色 `[ OK ]` 表示该项可用，黄色 `[ -- ]` 表示未就绪。约 2 秒后，系统用 3 秒播放欧泊流光和星尘动画，进度到 100% 后进入状态页。按键与声光任务在此期间正常响应。

- 顶栏显示相对光照、主题控制方式和本地日期、时间。RTC 未同步时改为显示运行时长。太阳为浅色，月亮为深色。
- 外设区实心圆代表灯亮或蜂鸣器输出开启，空心圆代表关闭。按键按下时高亮，短按也会保留约 220 ms。下方是本次启动以来的次数。SOS 用红色显示。
- 六轴区显示 MPU6050 的 X、Y、Z 三轴加速度（g）与角速度（°/s）以及芯片温度（°C）。加速度和角速度使用[校准与滤波](#mpu6050-校准)后的读数。陀螺仪显示旋转速度，不能直接当作姿态角度。离线时显示 `--`，任务约每秒尝试重新连接。
- 资源区的静态 RAM 包含已预留的内核堆、静态任务栈和全局数据。堆内存单列堆内已分配量，两者有重叠，不应相加。堆占用达到 80% 后变为琥珀色，达到 90% 后变红。Flash 显示应用镜像大小和片内容量。底栏的 NOR 是已识别的外部 Flash 容量。容量按 KiB、MiB 换算。
- 其余底栏数据来自看门狗、调度器的任务槽和当前时钟。启动时识别的外设和动态采样的外设分开显示。

**光敏 LS1** 经 PF8 接 ADC3_IN6，光越强原始值越低。这里与 `adc 6` 的 PA6 / ADC1 不同。用四次 12 位采样的移动平均值计算相对亮度，范围为 0–100%，没有做 lux 标定。平均值持续 300 ms ≥ 2600 则切深色，持续 300 ms ≤ 1800 则切浅色，中间保留当前主题。光敏失联也保留当前主题。手动选择主题时照常采样。此功能改变配色，背光由 `board lcd on/off` 单独控制。

**MPU6050** 与 24C02 共用 PB6/SCL、PB7/SDA，7 位地址 `0x68`。采用轮询，无需使用 PA15 中断线。[驱动](../../../../rtos/drivers/sensors/mpu6050.rs)先读 `WHO_AM_I`，再设置 ±2 g、±2000 °/s 量程与 50 Hz 芯片采样率。唤醒后释放总线，至少等待 100 ms 再采样，每次连续读取 14 字节。应用每秒读约 20 组，显示数值的刷新间隔约 160 ms。串口中 `accel_mg` 为千分之一 g，`gyro_mdps` 为千分之一度每秒，`temp_centi_c` 为百分之一摄氏度。接线参考《普中 STM32F1xx 开发攻略 V2.1（标准库版）》印刷页 321–324、610 和 [MPU6050 寄存器表](https://invensense.tdk.com/wp-content/uploads/2015/02/MPU-6000-Register-Map.pdf)。

### 触屏与时钟

| 外设控制 | 本地时钟与闹钟 | 屏上校时 |
| --- | --- | --- |
| ![点阵、八路灯、旋钮和红外](docs/panel-lights.png) | ![RTC 时间与闹钟](docs/panel-clock.png) | ![编辑本地时间](docs/panel-clock-edit.png) |

底部导航切换「监测」「外设控制」「时间」。XPT2046 通过 PF9/MOSI、PB2/MISO、PB1/SCK、PF11/CS、PF10/PENIRQ 连接，PB2 始终作为输入。屏幕默认使用实测横屏坐标，镜像、翻转诊断期间会暂停触控，`board lcd reset` 恢复默认扫描方向。

**触摸异常时如何操作**

这块横屏的原始 Y 对应画面左右，原始 X 对应上下。若 X 和两个压力通道同时接近满量程，固件会拒绝异常坐标。出现「触摸异常 按0.4s切换」时，按住底部标签中心至少 0.4 秒，松开后再按下一个。此时仅按左右位置识别「监测」「外设控制」「时间」三列。避开分隔线，每次按住最多切换一次。时间编辑、校准和响铃期间禁用这种翻页方式。下次识别到正常二维点击时，顶栏自动恢复光照显示。

串口执行 `io` 可以区分触摸采样和页面操作。下列计数从本次启动开始累计。

| 字段 | 含义 |
| --- | --- |
| `touch=eeprom` | 已加载触屏标定，仍需检查实时采样 |
| `touch_xy`、`noise` | 有效的二维样本数、未通过检查的样本数 |
| `x_rail`、`last_rail` | 检出 X 轴和压力异常的样本数，以及最近一次的原始 `[X, Y, Z1, Z2]` |
| `taps`、`point` | 通过消抖的二维按压次数和最后一次映射结果。落在按钮外也会计数 |
| `limited`、`nav_holds` | 顶栏是否提示触摸受限、通过单轴长按识别的导航次数 |

如果按不同高度时 `x_rail` 持续增长，重新校准无法补回缺失的位置。保留原校准，先检查触摸层的连接。J8 只选择 AD1 和独立触摸键，不控制 TFT 触摸。驱动在启动时先完成两次转换以启用笔检测，参见 [XPT2046 手册的控制字和 PENIRQ 说明](https://files.waveshare.com/upload/9/98/XPT2046-EN.pdf#page=24)。

- **校准**　在「时间」页点「触摸校准」，依次轻按左上、右上、右下、左下的十字中心，换点时抬起。也可用 `io touch cal` 启动、`io touch cancel` 退出。单点超时 45 秒或几何校验失败会保留原映射。成功后分次写入 24C02 的 `0x40–0x7F`，使用独立的双槽、校验和提交标记，避开六轴区。用 `io` 查看 `touch=eeprom`、原始坐标、像素和次数。若显示 `touch=ram`，本次仍可用，检查 EEPROM 后可执行 `io touch save` 重试。
- **校时**　点时钟卡片进入编辑页，分别调整年月日和时分秒，点「保存」才会改动时钟。也可按本地时间执行 `rtc set 2026-12-26 18:30:00`。使用 `rtc` 查看时间源和时间。保留已选 RTC 时钟源和计数器，首次配置优先 LSE，起振超时可回退 LSI。软件时钟 `SOFTWARE` 随当前系统运行，复位后需重新校时。掉电续时还取决于 VBAT、后备电池与振荡器状态。
- **闹钟**　在「时间」页用加减按钮选择时、分并开启，或用 `rtc alarm 07:30`、`rtc alarm 07:30:15`。到时 DS0 和蜂鸣器发出成对短脉冲，点阵显示橙色，八路灯同步闪烁。轻点屏幕、按 KEY_UP 或执行 `rtc silence` 可消除本次提醒，20 秒后自动停止。`rtc alarm off` 关闭每日提醒。闹钟由面板任务运行时检查，不会唤醒断电的主机。
- **双温度**　六轴区为 MPU6050 温度。底栏 MCU 为 ADC1_IN16 读取的 STM32 芯片温度，用内部参考电压通道 17 估算 VDDA，采用典型斜率 4.3 mV/°C 和 25 °C 时 1.43 V 的参考值。[STM32F103ZE 数据手册表 64](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf#page=113) 给出了参数范围。适合看变化趋势，两处均不能代替环境温度计。`io` 的 `mcu_centi_c` 单位为 0.01 °C。

### 点阵与八路灯接线

先关闭板上供电并拔掉 USB。下面是此固件选用的 9 根母对母杜邦线，适用于普中 F103-Z400 扩展排针。以板上丝印为准。保留 CN5 下方两针之间的供电跳帽，**只接上方 DAT 信号针**。

| 模块 | 接到 MCU 排针 |
| --- | --- |
| CN5 DAT，5×5 WS2812 | P2 的 PA8 |
| J10 D1、D2 | P1 的 PC0、PC1 |
| J10 D3、D4 | P1 的 PC2、PC3 |
| J10 D5、D6 | P1 的 PC4、PC5 |
| J10 D7、D8 | P2 的 PC6、PC7 |

J10 低电平点亮，开漏输出。点阵按行从左到右，TIM1_CH1 输出，TIM1 更新请求驱动 DMA1 通道 5，GRB 顺序。[RM0008 的 DMA1 映射表](https://www.st.com/resource/en/reference_manual/cd00171190.pdf#page=281)列出了对应关系。实物每路最大值限制到 24/255，屏幕亮度百分比以这个上限为满量程。屏上预览表示软件发出的图案，无法检测灯是否插好。

| 操作 | 作用 |
| --- | --- |
| `io`、`io help` | 查询页面、灯效、亮度、PA1、红外和触摸读数，查看命令帮助 |
| `io page overview`、`io page lights`、`io page clock` | 切换三页 |
| `io mode off`、`on`、`chase`、`breathe`、`pattern` | 关闭、常亮、流水、呼吸、彩色菱形。也可在「外设控制」页点选 |
| `io brightness 60`、`io pause`、`io run` | 调节点阵亮度、暂停或继续灯效。手动调节亮度会取消旋钮联动 |
| `io bar follow`、`io bar chase`、`io bar level`、`io bar 0x55` | 八路灯跟随、单独流水、显示电位器电平、固定位图。最低位对应 D1 |
| `io layout rows`、`io layout snake` | 行序及蛇形接线选项，本板用行序 |

KEY2 的 SOS 优先于普通灯效，点阵红闪、八路灯跟随 DS0 和蜂鸣器，退出报警后恢复原图案。DS0 和 PE5 上的 DS1 另有控制逻辑，`board led1` 操作 DS1，和 J10 的 LED1 分开。

### 电位器、触摸键与红外

- **电位器**　默认使用 J8 的 ADC–RAD。旋转 AD1，在「外设控制」查看百分比，点「旋钮联动」或执行 `io knob on` 控制点阵亮度。屏幕背光仍由 `board lcd on/off` 控制。
- **独立触摸键**　与电位器共用 PA1。切换前执行 `io pa1 off`，断电，仅把 J8 的 ADC–RAD 跳帽移至 P_T–ADC。重新供电后执行 `io pa1 touch`，手指离开触摸区约一秒，等待基线建立。用指腹轻触 KEY0 右侧印着「触摸按键」的 PCB 区域翻页。每次松开约 0.2 秒后再触摸。此模式下屏幕隐藏旋钮联动开关。TIM5_CH2 测量充电时间，串口 `cycles` 给出原始计数和基线。此模式占用 PA1，ADC1 外部通道 1 与 TIM2 对应 PWM 通道会报告忙。恢复时先关闭该模式，断电还原 ADC–RAD，再上电。固件重启默认只采样电位器。
- **红外**　IR1 由 PB9、EXTI9_5 和 TIM4 接收标准、扩展 NEC 帧及重复码。`ir=true` 表示接收驱动已启动，`frames` 增长表示实际解码成功。地址 0 的默认命令 `43/44` 翻页、`40` 暂停或继续、`46/09` 加亮、`15/07` 减亮、`45/47` 静音关灯。命令为十六进制。若遥控器键码不同，可执行 `io ir learn next` 再按一次目标键，后续按该键就会翻页。可学习 `next`、`prev`、`play`、`up`、`down`、`mute`，`io ir reset` 清除临时映射。

### MPU6050 校准

1. 上电后静放板子。屏幕显示 `GYRO ZERO` 时正在等待静止窗口。连续 60 个稳定样本约需 3 秒，`sensors cal` 报告 `gyro=ready` 后即可使用。首次没有保存值时，启动校零要求各轴角速度绝对值不超过 5 °/s。有保存值时，会先应用它，再检查相对偏差。若温漂或更换传感器造成启动校零一直等待，确保板子静止后运行 `sensors zero`。手动校零放宽到 ±20 °/s，匀速绕重力轴旋转时可能把真实运动当作零偏。
2. 运行 `sensors six`。屏幕朝上、朝下、四条边分别朝下，顺序不限。每个姿态尽量与水平或竖直方向对齐，用绝缘支撑托稳约 3 秒，避开按键、屏幕和线缆。每面需要连续 40 个稳定样本。看屏幕的 `CAL n/6` 或用 `sensors cal` 查询。重复姿态不增加计数，移动会清掉当前稳定窗口。若端点跨度或横向分量不合理，需重采对应姿态。采集时 `mask` 从低位到高位依次对应 X+、X−、Y+、Y−、Z+、Z−。
3. `faces=6/6`、`accel=ready` 表示新参数已在 RAM 生效，屏幕恢复 `MPU6050 OK`。将板子放回水平面，用 `sensors raw` 对比同一时刻的两组数据。静止时三轴加速度合成值应接近 1 g，各轴角速度接近 0。转动时应仍能看到角速度变化。完成前可用 `sensors cancel` 放弃本轮采集，原有效参数继续使用。
4. 确认后执行 `sensors save`，收到 `store=saved` 表示写后回读一致。只在手动保存时使用板载 24C02 的 `0x80–0xBF`，两个 32 字节槽通过序号、CRC32 和最后写入的提交标记切换。避免覆盖其他用途的数据，写入失败时 RAM 参数仍生效。重启后 `store=accel` 表示加速度参数匹配已保存值，陀螺仪已重新校零。无需每次开机都写 EEPROM。

[校准算法](../../../apps/panel/src/sensing/motion.rs)用每轴正负向均值的中点计算零偏，用半差计算每 g 的响应，先减去零偏再按响应缩放。可参考 [ADI AN-1057 双点校准](https://www.analog.com/en/resources/app-notes/an-1057.html)。[软件滤波](../../../apps/panel/src/sensing/kalman.rs)在校准之后执行，使用六个独立的标量卡尔曼滤波器。静止时平滑噪声，变化较大时提高对新观测的权重。采样中断、长时间缺样或校准完成后重新建立滤波状态。没有将每帧加速度强制归一到 1 g，运动时仍可测量线性加速度。温度保留 MPU6050 芯片读数。

### 任务和显示服务

单核由 [OS 周期任务接口](../../../../rtos/os/core/src/periodic.rs)执行抢占调度。周期以绝对 tick 对齐，超期跳过已错过的时刻。按键、声光、传感器和外设任务各自向看门狗报告心跳。`sys` 正常显示 `clients=5`、`expired=false`。有屏时 `ps` 包含以下六项和空闲任务 `IDLE`。

| 任务 | 优先级 | 栈 | 职责 |
| --- | ---: | ---: | --- |
| `panel_keys` | 6 | 768 B | 每 5 ms 采样，单键稳定 25 ms 才生效，长按只触发一次，开机按住需先释放 |
| `panel_signal` | 5 | 768 B | 每 5 ms 根据当前模式与时间更新两个输出，报警过程中不阻塞等待 |
| `panel_sense` | 4 | 2048 B | 每 50 ms 独立采集六轴和光照，管理主题与恢复 |
| `panel_io` | 4 | 3072 B | 每 10 ms 处理输入和提醒，点阵每 50 ms 更新，独立采样电位器、MCU 温度和 RTC |
| `tft_anim` | 3 | 4096 B | 每 40 ms 检查画面，状态页只更新变化区域。屏幕未就绪时跳过此任务 |
| `os_shell` | 2 | 5120 B | 处理串口命令，接收由 USART1 中断缓冲 |

[应用层](../../../apps/panel/src/lib.rs)管理消抖、模式和静音优先规则，[显示服务](../../../../rtos/services/interaction/tft-display/mod.rs)管理图案、特效、背光和显示总线访问。[板级适配](src/bsp/hardware.rs)负责物理引脚和总线。灯效任务不持有屏幕锁。启用 `panel` 后不会启动遥测示例或第二个 DS0 闪烁任务。按键和声光功能不依赖 Wi-Fi、HTTP、MQTT 或屏幕在线。

## V1.3 核心板首次上板

1. 在仓库根目录运行 `make firmware BOARD=stm32f103-core PROFILE=diagnostics`。首次使用 Rust 交叉编译时先执行 `rustup target add thumbv7m-none-eabi`。
2. 用 SWD 连接 JP6。1 脚为板上 3.3 V 电源网，按探针说明接参考电压，2 脚 SWDIO（PA13），3 脚 SWCLK（PA14），4 脚 GND。先确认供电方式，避免把两个供电输出并联。
3. 先备份原程序和需要保留的数据。在编程器中选择 STM32F103ZE，从构建目录 `target/firmware/stm32f103-core/diagnostics/hardware/direct/` 打开 `factory.hex`，写入并校验。HEX 自带地址，改用同目录 `factory.bin` 时起始地址为 **`0x08000000`**。两者任选其一。
4. 将 JP3 的 **1–2、3–4** 两对分别短接，对应板载 CH340C 的 TXD ↔ PA10 和 RXD ↔ PA9。连接丝印 **USB_TTL** 的接口，串口设为 **115200、8N1、无流控**，关闭终端自动 DTR/RTS。另一只 USB_DEVICE 接到 PA11/PA12，不提供此 Shell。
5. 保持 BOOT0 为低，松开 KEY0，按 RESET。KEY0 与 BOOT0 共线，按住复位可能进入片内下载程序。CH340C 的 DTR/RTS 接到了自动下载电路，如果打开终端后一直复位，先检查控制线。

只刷 `hardware` 目录中的完整镜像。带引导器时 `firmware.elf` 只有应用槽，不能替代完整镜像。`make flash` 是 ESP8266 入口。`cargo run` 的 [runner](../../../../tools/flash/run_stm32.py) 只接受芯片、初始栈和起始地址匹配的直启应用，调用时会使用 probe-rs 访问硬件。

### 板载 CH340C 串口下载

板载 USB_TTL 也能烧录。插好 JP3 的两对串口跳帽，关闭其他串口程序。图纸标明 BOOT0、BOOT1 默认下拉，KEY0 连接 BOOT0，无需改成其他跳帽位置。JP3 上标有电源和 GND 的三排不能短接。

本板上实测可用的下载参数为 **57600、8E1**。使用 pyserial 的逻辑值，依次置 `dtr=True`、`rts=True`，等待约 200 ms，清空接收缓冲，再置 `dtr=False` 并保持 `rts=True`，等待约 120 ms 后发送同步字节 `0x7F`。确认响应 `0x79`、设备 ID `0x0414` 和容量 512 KiB 后再下载。使用 [ST 串口协议](https://www.st.com/resource/en/application_note/an3155-usart-protocol-used-in-the-stm32-bootloader-stmicroelectronics.pdf)，保留旧程序时先备份受影响的完整页，按 2 KiB 页擦写和回读校验。下载结束后复位并释放 DTR/RTS，切回 **115200、8N1**。使用串口自动下载时无需一直按住 KEY0。

## 3.5 寸 TFT 开机画面

![GienahOS 开机图标和字标](../../../../rtos/services/interaction/tft-display/assets/gienah.svg)

接入兼容的 320×480、16 位 8080 并口屏后，五个硬件配置都会自动探测屏幕。`panel` 启动后切到状态页，其他配置常驻 Logo、芯片型号、主频和版本。屏幕缺失或寄存器回读失败时打印 `TFT offline`，继续启动 Shell。可选的 `disp0` 仍然指外接 SSD1306，未接 OLED 时它离线不影响 TFT。

72 MHz 下默认启用[欧泊流光与星尘](../../../../rtos/services/interaction/tft-display/effects.rs)。彩光沿字形移动，68 颗粒子在背景中升起、闪烁和淡出。图标和底部信息保持静止。`tft_anim` 以 25 帧/秒为目标，分批更新字标与粒子区域，每批结束后释放 FSMC，允许外部 SRAM 分配和访问。`panel` 给显示任务分配 4 KiB 静态栈，并在外部 SRAM 可用时申请 7,680 B 局部 RGB565 绘图缓冲，将每次绘制面积扩大到原来的两倍。原有 3,840 B 内部像素缓冲用于分块传输，并作为外部 SRAM 不可用时的绘图后备。其他配置仅使用 2 KiB 显示任务栈。未接屏时不启动动画任务，回退到 8 MHz 时显示静态画面。

实测使用普中 3.5 寸 TFT。断电后按引脚定义核对接口及供电。核心板原理图中的 JP5 为 32 针，其他版本的插座针数和排列可能不同。数据总线 D0–D15 与外部 SRAM 共用，PG12 接 NE4，PG0 接 A10，PD4 接 RD，PD5 接 WR，PB0 为背光控制信号，复位与 NRST 共用。[FSMC 并口连接参考](https://www.st.com/resource/en/application_note/an2790-tft-lcd-interfacing-with-the-highdensity-stm32f10xxx-fsmc-stmicroelectronics.pdf)

| 串口命令 | 功能 |
| --- | --- |
| `board lcd` | 查看背光、方向、特效、帧数、当前页面及主题。状态页的帧数只在实际重绘时增加 |
| `board lcd fx off`、`board lcd fx on` | 暂停或开启 Logo 特效。状态页的数据更新始终独立运行 |
| `board lcd mirror`、`board lcd flip` | 分别切换镜像和 180° 旋转，立即重绘 |
| `board lcd reset` | 恢复默认方向并重新探测和绘制，仅复位 LCD 控制器 |
| `board lcd off`、`board lcd on` | 切换 PB0 背光信号，关闭时暂停刷新，开启时沿用原特效设置。实际亮灭取决于模块接线 |

方向调整保存在 RAM，重启恢复默认值。实测模块的型号寄存器返回零，[驱动](../../../../rtos/hal/stm32f1/src/tft.rs) 会检查原生窗口、扫描方向、像素格式和显示状态。该模块需要反色并交换红蓝通道，其他屏即使尺寸相同也可能需要不同的初始化序列。

图标使用 [SVG 源文件](../../../../rtos/services/interaction/tft-display/assets/gienah.svg) 和随代码提交的 RGB565 游程数据。[绘制代码](../../../../rtos/services/interaction/tft-display/banner.rs) 直接写入屏幕显存，无需 300 KiB 整屏缓冲区。正常编译不依赖图形工具。修改 SVG 后，在仓库根目录执行以下命令。若移动了字标或图标，还需同步调整动画区域和粒子位置。主机测试会检查 256 个相位的局部更新、循环接缝和静态画面恢复。

```sh
npm install --prefix target/tft-art --no-save --ignore-scripts @resvg/resvg-js@2.6.2
NODE_PATH="$PWD/target/tft-art/node_modules" node rtos/services/interaction/tft-display/assets/pack.cjs
python3 tools/verify/unit/test_stm32_tft.py
```

状态页使用 [IBM Plex Mono](https://github.com/google/fonts/tree/main/ofl/ibmplexmono) 和 [Noto Sans SC](https://github.com/google/fonts/tree/main/ofl/notosanssc) 的 4 位抗锯齿字形。字形数据和两份 OFL 许可位于 [assets](../../../../rtos/services/interaction/tft-display/assets)。正常构建不下载字体。需要增补汉字时，在 [pack_font.py](../../../../rtos/services/interaction/tft-display/assets/pack_font.py) 的 `LABELS` 中加入字符，把脚本指定版本的 `IBMPlexMono-Medium.ttf` 和 `NotoSansSC[wght].ttf` 放在同一目录，执行以下命令。

```sh
uv run rtos/services/interaction/tft-display/assets/pack_font.py /path/to/fonts
cargo test --locked -p gienah-service --features tft-monitor --lib tft::monitor
```

### 外部 SRAM 应用内存

`panel` 实板启动时，对 FSMC NE3（`0x68000000`）进行 21 个半字的地址线和数据位抽检，成功后清零 1 MiB SRAM，并注册为 OS 应用内存池。分配元数据留在片内 SRAM，最多同时管理 16 个分配。内存不足、外设未就绪或总线忙时返回错误。任务堆栈、原有内核堆及静态变量继续使用片内 SRAM。

| 串口命令 | 检查项 |
| --- | --- |
| `board sram` | 查看总容量、已用、空闲、最大连续空闲块、分配数、峰值和失败次数，容量均以字节表示 |
| `board sram check` | 申请独立的 128 B 临时缓冲，写入两组互补数据并回读比对，随后自动释放该缓冲 |
| `board lcd` | `buffer=external` 代表已申请外部绘图缓冲，`buffer=internal` 代表使用片内绘图缓冲 |

应用和服务可通过 [OS 外部内存接口](../../../../rtos/os/core/src/memory/external.rs)申请字节或半字缓冲。例如在返回 `Result<(), HalError>` 的函数中使用以下方法。

```rust
use gienah_os::memory::external::EXTERNAL_RAM;

let mut buffer = EXTERNAL_RAM.allocate_bytes(4096)?;
buffer.with_bytes(|bytes| bytes[..4].copy_from_slice(b"test"))?;
```

分配内容初始化为零，字节分配按半字向上取整，缓冲句柄离开作用域时释放。访问闭包由驱动独占总线，在闭包返回后才允许切换到 TFT NE4。闭包内仅执行短暂内存访问，不等待其他共享总线事务。外部 SRAM 是易失性存储，重启时重新初始化。QEMU 保留片内绘图模式并提示外部 SRAM 未模拟。

## 诊断版验收

选择 `diagnostics` 时，正常启动会看到 `STM32F103ZET6 ALIENTEK Core Board V1.3`、`Clock=HSE/PLL HCLK=72000000 PCLK1=36000000 PCLK2=72000000` 和 `gienah>`。LED0 每 500 ms 翻转一次。未接 SSD1306 时 `disp0` 离线是预期行为。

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
| `board sram` | `diagnostics` 按需对外部 SRAM（FSMC NE3，`0x68000000`）抽查 21 个半字。会临时写入并恢复样本，覆盖 19 根地址线及首尾位置。驱动保持 TFT 的 NE4 片选无效。抽检和显示服务通过同一把锁交替使用总线。该配置的启动、任务和堆均使用片内 SRAM |

外部 8 MHz 晶振或 PLL 启动超时会报告 `HSI fallback` 并使用 8 MHz 内部时钟。此时仍可用相同串口参数排查 X1、负载电容及供电。外部存储探测失败会输出 `offline` 或 `no ACK`，不阻止进入 Shell。

### 看门狗与复位原因

启用 `watchdog` 的实板镜像会在启动时核对预分频和重载寄存器。正常日志为 `IWDG nominal=8000ms PR=5 RLR=2499 verified`。按 40 kHz 低速内部时钟计算，超时为 `(2499 + 1) × 128 / 40000 = 8` 秒，实际时间随片内振荡器变化。[STM32F103ZE 数据手册，第 63 页](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf#page=63)

遇到 `IWDG configuration unverified` 时，固件会继续调度和喂狗，但无法确认超时长度。用 `sys` 可检查软件监控状态。验证硬件复位需要让已注册的心跳超期并保持客户端存活，等喂狗次数停止增长，随后应自动启动并打印 `reset=IWDG`。期间保持 BOOT0 为低，避免重新打开串口或操作 RESET。普通诊断镜像没有主动触发故障的 Shell 命令。

### 可选的串口自动检查

烧录 `diagnostics` 或 `panel` 后，先关闭其他串口终端。将示例端口替换为 CH340C 的实际设备名，再在仓库根目录运行[检查脚本](../../../../tools/flash/check_stm32_core.py)。使用 `uv` 会自动准备 pyserial 3.5，已安装该依赖时也可直接用 Python 3.9 及以上版本运行。

```sh
uv run tools/flash/check_stm32_core.py --port /dev/cu.usbserial-123
```

看到提示后松开所有按键，在 30 秒内按一次 RESET。脚本等待目标板的启动信息，随后只发查询命令，两次采样核对 tick、任务切换、喂狗和 LED 翻转，检查任务、堆、文件卷（诊断版 RAM，面板版 Flash）、按键初始状态和两颗存储芯片。诊断版额外核对心跳和消息，面板版检查默认慢闪、蜂鸣器静音、外设任务、两路传感器计数，并在接屏时等待状态页和检查帧计数。脚本不会烧录、切换输出、写文件或执行 SRAM 测试。串口驱动打开时可能短暂改变 DTR/RTS。返回 `[PASS]` 后仍需目视检查 LED、操作按键，并按需检查 ADC、PWM、SRAM 和看门狗复位。

## 实板验证

### Z400 存储与串口恢复

在普中 F103-Z400 上通过 USB_TTL 回读 512 KiB 内部 Flash 和 256 B EEPROM，确认原程序与校准记录后再测试。板上没有插入 TF 卡。以下复位均使用硬件复位线或软件复位，未切断整板供电。

| 项目 | 验收结果 |
| --- | --- |
| GD25Q128 | 实板交替擦写两个 4 KiB 扇区。文件和独立日志经卸载重挂、复位、串口升级后仍可读。相同内容重写不增加快照序号。文件写满 232 B 后追加返回 `NoSpace`，重挂后 232 B 完整 |
| 24C02 | 保存深色主题与 63% 亮度，复位后自动加载。恢复自动主题与 58% 亮度并保存。升级前后对照 `0x40–0xFF`，触摸、六轴和保留区字节一致 |
| SRAM 与 TFT | `board sram` 报告总量 1,048,576 B、绘图分配 7,680 B。实时监测页刷新期间，20 次临时分配、读写和释放均通过，帧计数从 142 增至 160 |
| 引导与恢复 | 应用第一页收到写入确认后立即复位，出现 `BOOT RECOVERY NO_VALID_IMAGE`。通过 USART1 重传完整应用，启动后确认 A 槽。随后第二次正常串口升级成功。实板单槽只支持重传恢复 |
| TF 卡 | 无卡时 `tf info` 返回 `BusNack`，面板和 Shell 继续运行。主机 FAT16/32 块设备覆盖二进制文件、日志、重新挂载和错误路径。带卡的电气时序和物理读写仍需验证 |

### Z400 触控、灯组与时钟

以下为 2026-12-26 在同一块普中 F103-Z400 上分轮记录的结果。固件大小和校验值以最后烧录的镜像为准。

| 检查项 | 实测结果 |
| --- | --- |
| 烧录与资源 | 触控修复版 BIN 214,088 B，静态 RAM 40,064 B。105 个 2 KiB 页逐页写入、回读，再比对前 256 KiB。带屏时 7/8 任务槽，5 路看门狗心跳，堆分配失败 0 次 |
| TFT 初次标定 | 四角依次为 `(733,3592)`、`(885,586)`、`(3581,660)`、`(3488,3615)`。第五个中心点只用于交叉检查，映射约为 `(233,163)`。当时底部导航、灯效和旋钮联动点击均生效 |
| 触控故障复测 | 后续出现间歇性单轴异常。独立 SRAM 探针绕过显示服务和消抖，在右下区域采到 172 组有效按压期间的读数，原始 X 中位数 4092，Y 中位数约 646，Z1 和 Z2 中位数分别为 4063 和 4087。延长采样、保持驱动和切换参考模式均未消除异常。刷写前后触屏和六轴记录逐字节一致 |
| 触控修复后 | 首次启动记录 5 次二维按压，滤掉 3 组单轴异常样本。断电重连后再次记录 7 次二维按压，`x_rail=0`、`nav_holds=0`。三页导航、流水、关闭、呼吸均命中预期区域。单轴长按保护另用实测数据重放及 QEMU 故障注入验证 |
| WS2812 与 J10 | 单点红色在左上，第二个绿点在右侧，第六个蓝点在第二行左端，验证按行排布。确认 LED1、奇偶灯组与青色菱形图案。DMA 传输完成，八路开漏输出低有效 |
| PA1 与内部温度 | 调节 AD1 时本轮观察到 14%–86%，旋钮联动改变点阵亮度。J8 接 P_T 后，连续 3 次触摸只记录 3 次翻页，按住不重复。此时查询 `adc 1` 返回资源忙，内部温度和参考电压仍可采样 |
| 红外 | 配套按键测试记录 48 帧，含重复帧。识别地址 0 的 `44`、`43` 和 `40`，实际翻页、暂停、恢复 |
| RTC 与闹钟 | 32.768 kHz LSE，分频计数实测范围 0–32767。临时闹钟触发两次短响后关闭。断开主电源超过 10 秒，重连后在再次校时前读到连续的本地时间；未做长期计时精度或电池寿命测定 |
| 校准与恢复 | 断电后重新载入触摸和六轴记录，两份 CRC32 均匹配，六轴区域全部 64 字节与升级前一致。静置样本 Z 轴从 0.852 g 校正到 1.000 g。外部 SRAM 抽检 21 个半字且已恢复 |

本版修正了实板上两处仅靠仿真难以发现的问题。RTC 退出配置后须等待写入完成再恢复 DBP 写保护，否则写时间和分频器会超时。[RM0008 的 RTC 写入步骤](https://www.st.com/resource/en/reference_manual/cd00171190.pdf#page=485)说明了该同步过程。独立触摸键的充电时间在按住时会向基线两侧摆动，驱动按偏离程度检测，连续 15 次回到空闲区后才重新允许触发。

### 六面校准与滤波

四键板的校准版固件为 168,928 字节，静态 RAM 为 33,440 字节。经 USB_TTL 逐页写入、回读并和构建产物比对。该板在 ±2、±4、±8、±16 g 四档量程下，平放时原始合加速度都约为 0.852 g。下表为本次实板的六面采集结果，参数由这块板自行测得，其他板卡应单独校准。

| 轴 | 正向均值 mg | 负向均值 mg | 零偏 mg | 灵敏度 mg/g |
| --- | ---: | ---: | ---: | ---: |
| X | 1018 | −977 | +20.5 | 997.5 |
| Y | 974 | −1012 | −19.0 | 993.0 |
| Z | 851 | −1160 | −154.5 | 1005.5 |

正反面数据表明 Z 轴偏差主要来自零偏，灵敏度只比标称值高约 0.55%。[MPU6050 规格书第 13 页](https://invensense.tdk.com/wp-content/uploads/2015/02/MPU-6000-Datasheet.pdf#page=13)列出的 Z 轴初始零偏典型值为 ±80 mg。仅凭本板的六面结果无法判断偏移的具体物理成因。

板载 24C02 的校准区写入前已确认空白，保存后独立回读校验 CRC32。复位后六个端点全部恢复，陀螺仪再次自动校零。屏幕朝上静置 37 秒，共记录 294 组同帧串口快照。平均合加速度从 0.854 g 校正到 1.002 g，三轴角速度均值分别为 −0.003、−0.013、+0.004 °/s。相较原始读数，各轴加速度标准差下降 56%–78%，角速度标准差下降 74%–80%。结果来自同一块板的静态实测，未使用精密转台验证动态精度。

### 实时监测版（校准前）

校准前的四键板 `panel` 镜像为 160,112 字节，静态 RAM 为 33,160 字节。USB_TTL 回读与 BIN 一致。串口首次看到 `boot`、`splash`、`monitor` 的时间分别为 196、2,220、5,376 tick。动画计时为 3,000 ms，串口采样还包含首次整页绘制与查询间隔。

MPU6050 的 `WHO_AM_I` 为 `0x68`。59.5 秒内收到 1,190 组运动样本。实物遮挡和移开 LS1 时，原始值范围为 1,574–3,214，相对光照为 22%–62%，深浅主题均成功自动切换。倾斜时观测到单轴角速度绝对值最高约 67°/s。这些数据仅记录当时的实验条件，未作传感器校准。

并发读取 ADC1、ADC3、MPU6050、24C02 和 NE3 抽检均正常。显示可切到原 Logo、暂停和恢复特效、回到监测页。四路看门狗心跳正常。额外的寄存器仿真覆盖 MPU6050 缺失或身份错误、ADC3 校准或转换超时、TFT 缺失或回读错误。

### 四键面板（早期常驻 Logo 版）

此前的常驻 Logo 版在普中 F103-Z400 上通过 USB_TTL 写入，固件回读与构建产物一致。按键验收时，实板记录 KEY0、KEY1、KEY2、KEY_UP 分别触发 2、1、2、1 次。按键成功切换灯效，蜂鸣器跟随 SOS，KEY_UP 可关灯静音。该轮 45.4 秒内动画完成 1,130 帧。

在此基础上提高了面板动画相对串口的优先级。当时的固件每秒连续查询约 16 次 `stats`，慢闪时 6.02 秒完成 151 帧，SOS 时 3.99 秒完成 100 帧，均约 25 帧/秒。九声 SOS 的 LED 与蜂鸣器各记录 18 次同步翻转。另做 42 轮 SRAM 抽检、按键查询和 ADC 读数，普通模式下蜂鸣器翻转次数为零。三路看门狗心跳正常，堆分配失败为零。

帧率根据固件完成帧计数与主机采样时长估算。翻转计数来自应用下发的输出状态，实际灯光和声音由现场观察确认。未用示波器测量输出脉宽或相位。连续的长串口回复可能跨越多个绘制周期。

### 诊断与外设

诊断版验证了串口、72 MHz 时钟、GD25Q128 识别、24C02 读取，以及下列外设。DAC 激励、全片 SRAM 写入、显存逐像素回读和心跳故障注入使用从片内 SRAM 运行的临时测试程序。启动固件不自动执行这些测试。

| 项目 | 观测结果 |
| --- | --- |
| ADC1 | PA1–PA7 连续 700 次读数均与同一次采样的标称毫伏值匹配，期间有 12 次遥测输出。PA4、PA5 使用片内 DAC 无缓冲回环，704 次采样中各档均值与输入码最多相差 3 个码，未做外部电压校准 |
| TIM2 | PA2 实测 50 Hz、1 kHz、10 kHz 和 0% 至 100% 多档占空比。1 Hz 切到 1 kHz、50% 时首个下降沿约 503 µs。读取 GPIO 输入电平，用同源 DWT 计时，未用示波器校准 |
| 外部 SRAM | NE3 覆盖 1 MiB、524,288 个半字，逐块写入、验证两个字节通道并恢复，零错误。Shell 的 `board sram` 只做 21 点抽检 |
| 独立看门狗 | 停止心跳后，喂狗计数停止增长，约 8.05 秒后自动重启，串口报告 `reset=IWDG` |
| TFT | 静态画面 480×320 共 153,600 个像素逐个比对通过。动态画面连续读回 256 帧及回绕后的两帧，逐帧显存校验值与主机渲染一致。穿插 SRAM 抽检后画面保持，关闭特效后恢复静态画面 |

`core`、`files` 的引导和外部 NOR 文件写入由构建、主机测试及仿真覆盖。该轮诊断未在实板上擦写外部 NOR 或写入 EEPROM，也未进行物理断电试验。

## 目标配置和连线

| PROFILE | 复位路径 | 用途 |
| --- | --- | --- |
| `panel` | 直启，应用位于 `0x08000000` | 普中四键、声光、触屏、六轴、自动主题、RTC、点阵、八路灯、红外、PA1 输入、Flash 文件和日志、外部 SRAM、EEPROM 配置、TF 卡 |
| `panel-boot` | 16 KiB 引导器 → 单槽应用 `0x08004000` | 同一面板应用，支持串口升级和恢复 |
| `diagnostics` | 直启，应用位于 `0x08000000` | 首刷、LED 心跳、遥测任务、RAM 文件、按需 SRAM 检查及可选外接 OLED |
| `core` | 16 KiB 引导器 → 单槽应用 `0x08004000` | 引导先打印 `BOOT CONFIRMED A`。LED0 常亮，用 `boot` 查看状态 |
| `files` | 同 `core` | 与两个面板配置共用已识别的 16 MiB SPI NOR 的 `0xFFE000`、`0xFFF000` 两扇区交替写入小文件。测试前确认末尾 8 KiB 可用。未识别外部芯片或文件卷损坏时保持未挂载 |

`core`、`files` 和 `panel-boot` 的完整 512 KiB 镜像位于 `target/firmware/stm32f103-core/<配置>/hardware/stm32-loader/`，含引导器、应用和两页 2 KiB 引导记录。三种配置均从 `0x08000000` 烧录。详见[引导分区](../../../../rtos/bootloader/README.md#stm32f103zet6-physical-layout)。本板不提供网络、OTA 或实板双槽回滚。

- GPIO 编号为端口序号乘 16 加引脚号（A=0，G=6）。例如确认 PF6 空闲后依次执行 `gpio mode 86 out`、`gpio set 86 1`、`gpio get 86`、`gpio set 86 0`。`panel` 保留 PE2、PE3、PB8 供 KEY2、KEY1 和蜂鸣器使用。专用连线及已占用引脚由[板级代码](src/bsp.rs)保护。
- TIM2 使用 PA1–PA3，通道 1–3 共用周期。仅接受定时器时钟可整除且计数分辨率至少 1000 的频率。单通道变频会立即装载新周期，同频调整占空比在自然更新时生效。多路输出时先关闭其他通道再改频率。通道 0 留给 WK_UP。
- ADC1 使用 PA1–PA7。测量前确认 JP1 的 VREF 参考端接法及实际参考电压，`adc 1` 读取 PA1，毫伏值按 3.3 V 估算。正在输出 PWM 的引脚禁止采样。PB0/PB1 留给 LCD 和触摸接口。
- SPI2 的 PB12/PB13/PB14/PB15 依次为 CS、SCK、MISO、MOSI。U3 在原理图上是 W25Q128，本次实板返回了 [GD25Q128 系列的识别码](https://download.gigadevice.com/Datasheet/DS-01121-GD25Q128H-Rev1.2.pdf#page=19) `C84018`。固件按完整 JEDEC ID 选择型号，未知型号只报告 ID 并保持离线。I²C 软件总线共用 PB6 SCL、PB7 SDA。面板版使用 SDIO 和触屏，未提供 USB_DEVICE 和摄像头应用驱动。首次上板不需外接模块。

## Panel 引导和串口升级

可通过 `panel-boot` 选择带 16 KiB 二级引导器的面板固件。面板功能和外部存储配置与 `panel` 一致。

```sh
make firmware BOARD=stm32f103-core PROFILE=panel-boot
```

首次安装需把该配置生成的 `factory.hex` 或 `factory.bin` 写入内部 Flash（起始地址 `0x08000000`）。应用位于 `0x08004000`，独立引导记录位于片内 Flash 最后 4 KiB。之后升级应用可以沿用原有 USB-TTL 串口和 115200、8N1 设置，无需重复写入引导器。

```sh
uv run tools/flash/stm32_serial_update.py \
  target/firmware/stm32f103-core/panel-boot/hardware/stm32-loader/update.bin \
  --port /dev/cu.usbserial-140
```

先关闭已有串口监视器，选择实际串口。脚本提示等待时保持 BOOT0 低电平，按复位键即可。引导器每次启动提供约 1.5 秒握手窗口，收到 `GNUP` 后逐页校验并写入 2 KiB 数据。整片应用 CRC 和引导记录提交成功后自动复位。升级过程只写内部 Flash 的应用槽和引导记录，外部 NOR 文件及 EEPROM 校准保留。

传输中断可能使当前单槽应用失效。引导器校验失败后会停留在串口恢复，重新运行同一升级命令发送完整的 `update.bin` 即可重试。CRC32 用于检测意外损坏，实板没有 A/B 自动回滚或固件签名验证。完整格式见[引导器说明](../../../../rtos/bootloader/README.md#ze-panel-serial-upgrade-and-recovery)。

## QEMU

```sh
make test-profile BOARD=stm32f103-core PROFILE=diagnostics
make test-profile PROFILE=panel
python3 tools/verify/qemu/test_qemu.py stm32-core
python3 tools/verify/qemu/test_qemu_stress.py stm32-core stm32-files stm32-panel
make qemu BOARD=stm32f103-core PROFILE=diagnostics
```

常规回归使用原版 QEMU 的 `lm3s6965evb`，运行 Cortex-M3 指令、SysTick、异常和任务切换，串口为 PL011。引脚检查、PWM 参数计算及 SPI NOR 驱动与实板共用，电平、ADC、I²C 应答、SPI 对端均为模拟数据。`core` 模拟 W25Q128，`diagnostics`、`files`、`panel` 和 `panel-boot` 模拟实测的 GD25Q128。可用 `board key0 down`、`board key0 up`、`board wk_up down`、`board wk_up up` 注入按键。`panel` 还接受 `board key1 down`、`board key1 up`、`board key2 down`、`board key2 up`。只注入原始按键电平，消抖和模式切换由实际应用执行。可用 `board light 3500`、`board light 1200`、`board light off` 模拟暗、亮及光敏离线。`board mpu off`、`board mpu on` 验证离线和重新识别。用 `board mpu z+` 等命令模拟带偏置的六个静止面（`x+`、`x-`、`y+`、`y-`、`z+`、`z-`），可完成静止校零、六面采集、滤波和校准区写入回读。模拟 EEPROM 的数据只在当前仿真进程内保留。还可用 `board touch 240 300` 和 `board touch up` 注入按下和抬起，用 `board pot 1024`、`board cap down`、`board cap up`、`board ir 43` 测试旋钮、独立电容键和已解码的遥控帧。日期、闰年、提醒、校时和校准逻辑均由实际应用执行。模拟 TFT 检查绘制区域和刷新帧数。实板不支持按键注入。仿真里的 `board sram` 返回 `Unsupported`。

在 `panel` 仿真里，`board touch rail 240` 可模拟只剩水平方向可用的按压，参数取屏幕横坐标 0–479。等待半秒后执行 `board touch up` 和 `io`，应进入外设控制页，`nav_holds` 增加一次，`taps` 不变。

### 可选的硬件镜像回归

[测试脚本](../../../../tools/verify/qemu/test_stm32_core_qemu.py) 在扩容的 `stm32vldiscovery` 上直接运行上述五个硬件 BIN。该机型默认只有 128 KiB Flash 和 8 KiB SRAM，需在独立的 QEMU 源码目录中把 `include/hw/arm/stm32f100_soc.h` 的 `FLASH_SIZE` 和 `SRAM_SIZE` 分别改成 `(512 * 1024)`、`(64 * 1024)`，保持其余设备实现不变。以 [QEMU 11.2.0](https://download.qemu.org/qemu-11.2.0.tar.xz) 为例，准备好编译器、GLib、pkg-config 和 Ninja 后，在该源码目录运行以下命令。生成的本地可执行文件无需替换系统 QEMU。

```sh
mkdir -p build-ze
cd build-ze
../configure --target-list=arm-softmmu --disable-docs
ninja qemu-system-arm
```

回到 GienahOS 根目录运行 `python3 tools/verify/qemu/test_stm32_core_qemu.py --qemu /path/to/build-ze/qemu-system-arm`，可加 `--reuse` 测试已构建的硬件镜像。它检查真实向量、USART1 中断接收、连续输入、引导校验与损坏副本拒绝，以及外设缺失时的降级。该模型是固定 24 MHz 的 STM32F100，未模拟 RCC，固件会进入 HSI 回退，仿真时间不代表实际秒数。该模型没有 TFT 和 IWDG，预期会看到屏幕离线及看门狗配置未核实的提示。在 `panel` 上还会检查缺屏时按键和声光任务仍在、切换到双闪后 LED 计数继续增长。

硬件依据包括用户提供的核心板 V1.3 原理图、[ST 数据手册 DS5792](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf)、[参考手册 RM0008](https://www.st.com/resource/en/reference_manual/rm0008-stm32f103xx-advanced-armbased-32bit-mcus-stmicroelectronics.pdf) 和 [FSMC 应用说明 AN2784](https://www.st.com/resource/en/application_note/an2784-using-the-highdensity-stm32f10xxx-fsmc-peripheral-to-drive-external-memories-stmicroelectronics.pdf)。
