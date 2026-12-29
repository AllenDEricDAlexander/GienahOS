# Gienah Balance · 亚博 STM32 双轮平衡车

适配 YB-BST01 v3.0（2019-06-22 后）和 STM32F103C8T6 核心板。车端独立维持姿态，Mac 发送前进、转向目标并读取遥测。没有安装 HC-SR04 也可以运行。固件不触发超声波，也不执行跟随或避障。

## 0327 CONT 原地动平衡

**保留换线后能用亚博 0327 平衡的接法。按行驶方向看，M1 接右轮，M2 接左轮。** 本版使用方向位 0x08。此前 0x4B 的点动记录对应换线前的装配，不能直接套用。旧右轮在某次正转时净计数几乎为零，换线后官方版能平衡。仅凭这些结果无法断定编码器损坏或所有工况都正常。

**电池冷启动后从控制任务的第一帧有效姿态开始控制，轮子可能立即满功率转动。** 启动无需蓝牙、遥控器或超声波，也不等待静态校准进度。保留亚博原厂的前后 ±50°、侧向 ±10° 输出边界。即使车尾着地也可能立即出力，能否站起取决于实际支点、摩擦和电机扭矩。

1. 烧录回读通过后，先只接 Burn USB 验证串口标志 `0327 CONT`、IMU 和 TIM1 自检。USB 单独供电保持锁定。
2. 首次带电测试前，断电拔掉 USB，在平整地面装好防倒、防窜限位，留出车轮小范围滚动空间。两轮着地、车身接近直立、左右水平。让手和线缆远离轮胎，人守在物理开关旁。不要架空接动力。
3. 电池开机后直接观察。PC13 绿灯常亮表示正在运行闭环，每秒三闪表示已停转、扶正可能自动恢复，两闪表示故障锁定。手动模式的静态校准期间慢闪，正常锁定后熄灭。
4. 若越纠越偏、持续加速、剧烈抖动或撞限位，立即断电。停车前先防倒。**断开蓝牙不会关掉平衡，也不会取消扶正恢复。要拿起或检修小车，先断动力。**

### 启动顺序

- [实板驱动](../../boards/stm32/yb-bst01/src/bsp.rs)先关闭 PWM，再完成 MPU6050 自检、DMP 上传和首包检查。串口启动日志输出完毕后取一包新的姿态交给调度器。电池冷启动首拍直接运行角度 PD，无需蓝牙、静止计时或回中许可。直立零点仍为 0°，不会把车尾着地时的角度当作零点。
- 参照原厂前台读取姿态、SysTick 驱动电机的分工，优先级 14 的采集任务独占 I²C，优先级 15 的平衡任务每 5 ms 消费最新姿态。只在[交接数据](../../boards/stm32/yb-bst01/src/imu_feed.rs)时短暂互斥。采集任务在每次读到 100 Hz DMP 包后先休眠 7 ms（让出总线、减少电机开关干扰并由 Idle 喂看门狗），随后在包到达窗口内紧凑轮询 FIFO，将姿态捕获延迟压低至 0.2 ms 以内，与原厂前台 `while(1)` 循环一致。采集前记录 RTOS tick 和 DWT 周期数，任一达到 40 ms 即判为断流。FIFO 积压两包及以上时依次排空并取最新完整 32 字节包；单次 I²C 干扰或异常包会执行总线恢复与 FIFO 复位，连续 16 次不可恢复才锁定传感器。采集阶段允许高优先级控制抢占一次，单笔传输的总上限为 5.5 ms。
- 冷启动首拍检查 VM 10.2–13.35 V，上电复位（`PORRST`）与无异常标志的硬件按键复位（`PINRST`）均可直接自动平衡。仅 USB 供电（VM 约 3.3–3.5 V）、看门狗复位、软件复位和低功耗复位不会自动启动。急停、解除使能优先于同拍的启动和扶正恢复。
- [静态校准进度](../../apps/balance/src/calibration.rs)用于诊断和手动启用。DMP 校正零偏，直立零点沿用 0°。静态诊断需至少 1.5 秒稳定数据，DMP 自动校准路径最短 9 秒。电池闭环运行时进度可低于 100%。
- 遥控器可稍后连接。松开摇杆和按键，等零心跳同步完成后再驾驶。失联清除驾驶目标并继续平衡。

### 原地平衡与过零

电池冷启动后，车端持续运行每 5 ms 一次的角度 PD 和每 40 ms 一次的速度 PI。实测姿态过零和角速度过零都不会退出平衡。静止在目标位置时两路 PWM 可以为 0，下一拍依然重新计算。角度为 0°、角速度为 −40°/s、轮速和位移项为零时，亚博 0327 和本版两路都输出 −137‰。

正常平衡只保留原厂速度和位移反馈。HOLD 版额外的位置积分已移除。静止零目标不重置原厂位移项。松开驾驶目标或行驶中断连时，清除未完成的遥控位移。机械零点偏差会改变停车位置，编码器打滑或单侧缺计数也会影响位置保持。调参时用已知的直立角度修正零点。

### 纯 DMP 同步抗抖闭环与速度插值

针对原厂 0327 在满电 3S、40 ms 速度阶跃及单侧编码器正转缺脉冲下的抖动问题，实板默认运行 [SmoothLoop](../../apps/balance/src/smooth.rs) 抗抖控制律（默认参数：角度 P `165.0`、D `0.215`、速度 P `6.20`、位移 I `0.085`、零点 `0°`）：

- **纯 DMP 机身坐标系严格同步**：角度与角速度统一取自 DMP 100 Hz 四元数与 `SEND_CAL_GYRO` 输出（复用 MPU6050 硬件 42 Hz DLPF，不混用未旋转芯片坐标寄存器，也不叠加额外软件滤波滞后或过零死区跳变），保持高直立刚度并在大倾角时按 `+2.8%/°`（上限 `10°`）平滑增强抗推力。
- **速度环 8 拍线性插值与单轮缺脉冲对称补偿**：将每 40 ms 更新一次的速度/位移 PI 输出按 8 个 5 ms 子拍线性插值平滑施加，彻底消除 25 Hz 阶跃扭矩冲击；直行平衡时若检测到单侧编码器正转缺计数（另一侧正常），自动按有效侧对称重构双轮脉冲和，消除正反向阻尼 1:2 不对称与虚假位移漂移。同时按 `11.35 V / VM`（限幅 `±10%`）对 3S 电池电压做环路增益归一化。
- **开机陀螺零偏自检兼容实车公差**：[mpu6050_dmp_bias.rs](../../../rtos/drivers/sensors/mpu6050_dmp_bias.rs) 将静态重力模长下限放宽至 `0.886 g`（`1815 / 2048`），兼容实车 MPU6050 未校准 Z 轴零偏（`gravity2 ≈ 3.41M..3.61M`），确保冷启动即可写入陀螺仪零偏（`gyro=true`），同时继续拦截 `<= 1800` 的未稳定或冲击异常样本。

### 与原厂不同的边界处理

- 本车没有超声波，固定距离补偿为零。原厂的 TIM1 计数若一直为零，距离逻辑会把它当近障碍，每个速度周期叠加 −300 的位移请求。测试单独保存了这一工况，不用它作为零目标的基准。
- 自检在常规量程配置回读后、打开采样 FIFO 前留 20 ms 稳定时间，仍采集完整的 50 ms 窗口。倾斜静止时只有陀螺偏置可以写入。启动串口中的 `DMP stage`、`reason`、`FIFO`、`failAG` 分别表示自检阶段、原因、两次采样字节数和两组失败轴掩码，编码见 [dmp.rs](../../boards/stm32/yb-bst01/src/dmp.rs)。若有重力模长越界，`gravity2` 输出模长平方最小值和最大值，`bad`、`first`、`last` 给出异常样本数及首末索引，索引从 0 开始。两组失败掩码为零也可能是尚未进入激励阶段。`DMP bias=false | gyro=true` 表示只写了陀螺零偏。两项均为 false 时使用 DMP 自动校准。
- RAM 保留约 480 ms 的停机前姿态和轮速。Mac 0.3.3 能在停机期间读取。恢复运行、复位、关机或清故障会结束回放。若摔倒和恢复发生在相邻两次遥测之间，可能收不到该段历史，但旧的驾驶许可仍会失效。

## 和官方 C 的对应

对照亚博资料包中 1.平衡小车源码/STM32平衡车 的 User 目录。运行时只有 Rust 版控制器，参考 C 仅在 Mac 上编译用于核对。

| 官方入口 | GienahOS 实现 | 关键行为 |
| --- | --- | --- |
| MPU6050_Init、run_self_test | [配置和上传](../../boards/stm32/yb-bst01/src/dmp.rs)、[偏置](../../../rtos/drivers/sensors/mpu6050_dmp_bias.rs) | 按官方方向矩阵、特性和速率生成 3062 字节 DMP 程序，分段写入并回读。设备偏置只来自本机本次启动 |
| dmp_read_fifo、MPU6050_Pose | [DmpPacket::decode](../../apps/balance/src/stock.rs) | 100 Hz、32 字节大端 FIFO，Q30 四元数和芯片坐标下的 gyro[0]。保留 57.3 系数和浮点计算顺序 |
| SysTick_Handler、GetMotorPulse | [5 ms 周期任务](../../boards/stm32/yb-bst01/src/bsp.rs)、[轮速输入](../../boards/stm32/yb-bst01/src/motor.rs) | 每拍对 TIM3、TIM4 的连续计数做 16 位回绕差分。TIM3 保持，TIM4 取反 |
| AngleControl、MotorOutput、SpeedControl | [stock::Loop::step](../../apps/balance/src/stock.rs) | 每 5 ms 先给出角度 PD 加上一轮速度输出及差速，随后每 8 拍更新速度 PI，从第 9 拍起生效 |
| SetMotorVoltageAndDirection | [电机引脚](../../boards/stm32/yb-bst01/src/motor_output.rs) | 左轮 CH3 加转向，右轮 CH4 减转向。PWM1、PSC=0（72 kHz）、ARR=999，比较值 1000 以上等效满占空比 |
| CarStateOut | [Mac 命令适配及保护](../../apps/balance/src/direct.rs) | 前进和右转满量程分别对应 +800 和 +300，按摇杆连续缩放。无超声波，距离补偿固定为零 |

角度误差为 Roll 减直立零点。上电参数为角度 P 191.3、D 0.210（每个陀螺原始计数），速度 P 7.00、位移 I 0.100、零点 0°。官方 ResetPID 的 8.00 和 0.400 属于另一组手动复位值。角度环不叠加软件积分或额外滤波。调参仅在锁定时通过指令 12 进行。

每 40 ms 先累加双轮计数之和，再用 0.7 旧值与 0.3 新值更新滤波速度。位移累加滤波速度和蓝牙目标，按 C 的截断规则限幅 ±3000。换向前先清掉旧 PWM。正常闭环零占空比沿用原厂方向电平 PB12、PB15 高，两路 CCR 为零。锁定、故障或急停时四个方向脚和 PWM 全低。PA2/3、PB12..15 的输出速度配置与原厂相同。

## 先在 Mac 上试操作

在仓库根目录执行。Mac 应用使用 SwiftUI、IOBluetooth 和系统串口，要求 macOS 14 或更高版本、Xcode 或相应命令行工具。

```sh
./server/balance/macos/build.sh
open 'target/Gienah Balance.app' --args --demo
```

普通打开应用会进入实车模式。点击刷新，核对设备名与「经典蓝牙 SPP」，再点「连接」。只发现一个已配对的 HC-06 或 BT04-A 时会预选设备，仍需手动连接。「本地演示」只在 Mac 内产生模拟数据。它可用于练习操作、查看按钮状态和倾角曲线，无法标定真实 PID。

| 操作 | 结果 |
| --- | --- |
| 启动平衡 | 仅供手动模式使用。电池冷启动直接接管，不需要按启动 |
| W/S、↑/↓ | 前进、后退。上限滑块默认 35%，只限制驾驶目标，平衡纠偏仍有独立输出余量 |
| A/D、←/→ | 左转、右转。可同时按前进键转弯 |
| 拖动摇杆 | 支持连续前后与转向。松手回中 |
| 空格、回中 | 清零驾驶目标，保持姿态控制。制动和纠偏可能带来位移 |
| 窗口失焦 | 清零驾驶目标。无线断连不保证指令送达 |
| 解除使能 | 停止主动平衡，先扶住车身 |
| 急停、⇧⌘. | 请求立即关断驱动并锁定故障，车会失去支撑。无线指令可能丢失，实际危险时使用车上电源开关 |
| 标定与调参 | 锁定时修改增益、直立零点及方向位，Mac 分开保存直立版、旧起身版和演示预设。「载入草稿」后仍要手动点「写入配置」，以车端回读为准。草稿与车端不一致时禁用点动和启用。车端设置保存在 RAM，重启恢复默认 |

### 在锁定状态下检查轮组反馈

只接底板 Burn USB，断开动力电池，固定车身并让两轮离地。确认「实车」显示「已锁定」，再依次轻转两轮。遇到明显阻力就停止。每行的「编码器」是最近 40 ms 的带符号计数，手转时会变化，停下后应回到零。右侧「PWM」是控制器报告的目标占空比，锁定时应保持 0.0%。它不测量引脚波形。若锁定时出现非零百分比，先断电排查。

从行驶方向判断左右，按实际响应的 M1、M2 编号核对「M1 安装在左侧」。轮胎顶部朝车头移动时，对应编码器计数应为正。仅修改计数方向时用「编码器反向」，不要根据手转测试修改「电机反向」。修改后的草稿需手动写入配置，控制器重启后需重新核对。

### 观察点动

需先在双轮接地且有限位时通过「解除使能」取消自动接管，确认手动锁定且车身有支撑，再将双轮架空。不要在架空时重新接通动力。在「标定与调参 → 台架点动」选「观察点动」。确认车身直立、双轮都悬空、导线和手离开轮胎，再单独选择 M1 或 M2 的正向或反向。保持 Mac 窗口在前台。失焦会请求关断，车端超过 150 ms 没有新心跳也会停止。异常时直接使用物理开关断电。两次观察开始时间至少间隔 6 秒，任何档位都不自动重试。

观察结束后看本次点动报告。原始编码器计数未应用方向配置，常规遥测的编码器反馈已应用方向配置。在本版默认方向下，正向观察的电机引脚目标为 +240‰。M1 预期原始计数为正，M2 为负，按方向位换算后均应为正。A、B 两路都有边沿仍可能无法正确识别方向，需同时看相序、状态覆盖和两路净计数。

## 硬件对应

依据亚博资料中的 v3.0 原理图、`STM32平衡车/User` 主工程和 190622 蓝牙遥控说明。以插座编号作为调试基准。旧程序的左右名称与接线编号可能混淆，实际左右位置由装配决定。

| 模块 | 连接 | 用法 |
| --- | --- | --- |
| J0，底板 Burn Micro-USB | CH340G → USART1 PA9 TX / PA10 RX | ROM ISP 烧录和 115200 8N1 启动诊断。核心板上的另一个 Micro-USB 不走这条通路 |
| J4，蓝牙排针 | USART3 PB10 TX / PB11 RX | 模块串口 9600 8N1。Mac 查找已配对的经典蓝牙 SPP，或选择系统创建的外发串口 |
| MPU6050 | 重映射 I²C1，PB8 SCL / PB9 SDA，地址 0x68 | 400 kHz，读取 DMP FIFO。模块 INT 线不必另接 |
| M1，桥 B | PA3 TIM2_CH4，PB12 BIN2 / PB13 BIN1，PA6/PA7 TIM3 | 本车在右。正向点动 PB12 高、PB13 低，编码器保持定时器符号 |
| M2，桥 A | PA2 TIM2_CH3，PB14 AIN1 / PB15 AIN2，PB6/PB7 TIM4 | 本车在左。正向点动 PB15 高、PB14 低，编码器取反 |
| 电压检测 | PA0 ADC1_IN0，10 kΩ / 3.3 kΩ | 按 3.3 V 参考换算，电池端估算值为 ADC × 13300 / 4095 mV，首次要用表实测 |
| 核心板绿灯 | PC13，低电平点亮 | 手动校准、闭环运行和故障提示 |
| J3，HC-SR04 | PB0 TRIG / PB1 ECHO | 接口留空，不采样，TIM1 改作电机输出超时保护 |

**硬件边界**　原理图的 TB6612FNG 模块 STBY 接 5 V，软件只能控制 PWM 与方向，无法切断电池。方向输入互补且 PWM 低时为短路制动。芯片手册的控制表未列出双低方向与低 PWM 的组合，不能假定锁定后电机必然处于高阻。图上 VCC 也接 5 V，若实板直接如此供电，按芯片高电平下限 0.7 × VCC 计算为 3.5 V，3.3 V 控制信号没有保证的高电平余量。先核实红色模块实际逻辑电源和输入波形。若有不识别、方向不稳定或驱动发热，停止试车并排查电平、线序与负载，别用更大 PWM 补偿。详见 [东芝 TB6612FNG 工作模式与电气特性](https://toshiba.semicon-storage.com/info/TB6612FNG_datasheet_en_20141001.pdf?did=10660&prodName=TB6612FNG#page=4)。

## 蓝牙模块方向

**先拔 USB，断开电池和充电器。** 本板 J4 直接插接蓝牙模块时，以底板丝印逐针核对。底板已经把 STM32 的发送脚接到模块接收端，把接收脚接到模块发送端。丝印相同的两个信号应直接对齐。

| 底板 J4 | 蓝牙模块 | 所接电路 |
| --- | --- | --- |
| RXD | RXD | PB10，STM32 发送 |
| TXD | TXD | PB11，STM32 接收 |
| GND | GND | 地 |
| 5V | VCC | 仅限允许 5 V 供电的载板，本车载板标有 3.6–6 V |

若模块另有 EN 和 STATE，均留在四针座外。若 5V 对着 RXD 或 TXD，停止供电并纠正方向。灯亮、能配对都不足以确认接线正确。安装后应能收到校验通过、序号连续的遥测和零目标心跳回执。

## 接车和备份顺序

1. 断开电池与充电器，固定电池和红黑线，确认旋转的轮胎碰不到线。核实核心板丝印、两组 6 针电机与编码器插头、陀螺仪固定及蓝牙方向。查清电池规格、极性和实际电压后再接入动力电源。
2. 只接底板印有 **Burn** 的 Micro-USB 数据线。ROM 串口路径使用 BOOT0=1、BOOT1=0，再复位。首次识别和读备份期间保持动力电源断开。也可用 SWD。烧录串口用 STM32 ROM 协议（8E1），与程序启动后的诊断格式不同。[ST AN2606](https://www.st.com/resource/en/application_note/an2606-introduction-to-system-memory-boot-mode-stmicroelectronics.pdf#page=120)
3. 在编程器核对芯片、Flash 容量及读保护。按实测容量从 `0x08000000` 连续读完整片，64 KiB 读 `0x10000` 字节，128 KiB 读 `0x20000` 字节。本车的容量寄存器报告 128 KiB，固件仍按 64 KiB 链接。分两次独立读取并存到不同文件，核对长度与 SHA-256 完全相同，保留原件和校验值在构建目录外。若启用读保护、板型不符或读取不一致，先停下。**解除读保护会引发主 Flash 整片擦除。** [ST PM0075](https://www.st.com/resource/en/programming_manual/pm0075-stm32f10xxx-flash-memory-programming-stmicroelectronics.pdf#page=17)
4. 备份确认后才进入写入阶段。使用下方 `balance` 路径中的 `factory.hex`（已带地址），或用 `factory.bin` 写至 `0x08000000`。只选其中一个。回读校验通过后，将 BOOT0 恢复为 0 再复位。需要恢复时用同一编程器把完整原备份写回原地址并校验。
5. 初次复位仍保持动力电源断开。从 Burn 串口核对单次启动、PLL/DWT、`TIM1 12ms cutoff self-test=true` 和 `Initial IMU online=true`。正常启动要在 BOOT0=0 下确认，下载器跳转只验证临时启动。CH340 的 DTR 通过电容接复位脚，开关串口可能导致复位。仅 USB 供电时可看诊断。本车断开电池后，VM 仍可测得约 3.3–3.5 V。该值不代表电池电压，固件禁止启用和点动。断开 USB 后再单独进行电池供电测试。

## 蓝牙与台架验收

1. 在 macOS 蓝牙设置查找模块。原厂资料列出 HC-06 和 BT04-A，出厂配对码常为 `1234`。本车实测为 `BT04-A`。完成系统配对，允许应用访问蓝牙，在「实车」页点刷新，选 `BT04-A · 经典蓝牙 SPP`，再点「连接」。本机同名 `/dev/cu.BT04-A` 备用串口可以打开，但实测没有数据。只在受控场地与可信主机配对。应用使用[经典蓝牙 RFCOMM](https://developer.apple.com/documentation/iobluetooth/iobluetoothdevice)。若实际模块只有 BLE GATT，需另核对其服务和特征。不能把 Burn 调试串口当作驾驶串口。
2. 遥测速率 10 Hz。校准进度达到 100% 表示本次稳定窗口合格。自动校准时若仍有漂移，进度可能暂时停在 83%。机械平衡零点默认沿用官方 0°。
3. 只接 Burn USB 时可手动转轮查看编码器。台架点动前按上文流程取消自动接管。动平衡时让双轮在限位内接地滚动。
4. 短时间内若报告 IMU 或时序故障，保留启动日志和故障码。采集层对偶发 I²C 总线忙、单包异常或 FIFO 多包积压会自动恢复并重置 FIFO；若连续 16 次无法读出有效四元数或超过 40 ms 无新姿态包，才会锁住传感器，需断电排查接线并重新初始化。清故障不会自动驱动。

## 控制保护

- 前后倾角绝对误差大于 50° 或侧倾绝对值大于 10° 会立即清零电机输出。手动模式保持故障锁定。自动模式与亚博 0327 原厂一致：越界期间输出为零、撤销遥控驾驶许可并进入模式 5（每秒三闪）；**一旦车身重新回到前后 ±50° 且侧倾 ±10° 以内，下一拍立即按零驾驶目标恢复闭环出力**，无需等待 ±2° 窄窗口，也不会因机械重心不在 0° 而卡在待扶正状态。
- 自动平衡时，蓝牙驾驶心跳中断 300 ms 或串口报告接收错误会取消遥控驾驶目标，保留本地平衡。串口错误当拍即生效，恢复驾驶需要新的零目标握手。急停和解除使能仍有优先权。手动或点动期间发生串口接收错误会停机。手动启用要求回中、直立稳定和 VM 10.2–13.35 V。Mac 主动断开时若有未确认急停或解除使能，最多等待回执 650 ms。未确认时仍视为可能出力。
- 急停、解除使能、掉电、传感器连续不可恢复错误或任务时序超限会立即停机并取消自动恢复。自动模式下对电机换向瞬态压降与回馈尖峰做了消抖：VM 低于 6.5 V、高于 13.35 V 或连续 100 ms（20 拍）低于 10.2 V 时关断。
- 电机任务在输出前和执行尾部检查 4 ms 预算。TIM1 的独立 12 ms 截止中断负责停止未刷新过的非零输出。自检失败禁止驱动，看门狗复位后锁定。软件无法切断电池，实际试车仍需物理开关和限位。

## 构建、复测与产物

在仓库根目录操作。主机需 Python 3.11+、C 编译器、Rust 的 thumbv7m-none-eabi 目标以及 qemu-system-arm。默认从 ~/Downloads/亚博智能 STM32平衡小车20210913/1.平衡小车源码/STM32平衡车 读取本机提供的原厂代码。其他路径通过 GIENAH_BALANCE_VENDOR_ROOT 指定该工程根目录。

    make plan PROFILE=balance
    make test-profile PROFILE=balance
    python3 -B tools/verify/balance/test_balance_qemu.py --image target/firmware/stm32-yb-bst01/balance/qemu/direct/firmware.elf --require-vendor --report target/balance-qemu.json
    python3 -B tools/verify/balance/direct0327_swift.py
    python3 -B -m unittest discover -s tools/verify/balance -p 'test_balance_oracle.py'
    cargo test --locked -p gienah-balance
    cargo test --locked -p gienah-drivers --test yb_bst01_dmp
    make firmware PROFILE=balance
    swift test --package-path server/balance/macos --scratch-path target/balance-mac-swift
    ./server/balance/macos/build.sh

[参考程序](../../../tools/verify/balance/balance_oracle.py)在主机上编译原厂函数。[QEMU 测试](../../../tools/verify/balance/test_balance_qemu.py)在 lm3s6965evb 的 Cortex-M3 上运行 GienahOS 控制任务，注入虚拟 FIFO、轮速、电压和蓝牙数据，并将闭环模型的位移和倾角反馈给下一拍。[开机回放](../../../tools/verify/balance/balance_startup_trace.py)使用 360 帧 USB 实车遥测，补齐开头并插值。电池用例取 120 帧快闪实测的中位倾角 −31.46°，合成 FIFO 并在冷启动时对照原厂 C 的第一拍，另用两条模拟回正轨迹核对连续 96 拍。输入回正轨迹只能验证控制输出，不能证明实际起身。[原地平衡测试](../../../tools/verify/balance/balance_hold.py)覆盖过零、持续小幅出力、静止偏差、空闲断连及故障回放。近直立闭环测试不发送蓝牙指令，空闲连接场景只发零心跳。报告默认保存在 QEMU 镜像旁的 qemu-report.json。没有本地亚博工程时可用固定的 C 结果摘要做回归。严格验收请使用 --require-vendor。模型无法验证实物接线、引脚电平、芯片时延、摩擦或重心。

额外离线测试使用 Python 3.11+、Unicorn 2 和 pyelftools。以下命令只读本地工程及构建产物，不访问实车。

```sh
qemu_elf=target/firmware/stm32-yb-bst01/balance/qemu/direct/firmware.elf
uv run --with unicorn --with pyelftools python -B tools/verify/balance/balance_factory.py --image "$qemu_elf" --report target/balance-factory.json
uv run --with unicorn --with pyelftools python -B tools/verify/balance/balance_continuous.py --image "$qemu_elf" --verify --report target/balance-continuous.json
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_continuous.py --expect continuous --report target/stm32-continuous.json
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_boot.py --bias-outlier --battery-raw 1090 --milliseconds 300
python3 -B tools/verify/balance/balance_dynamics.py --image "$qemu_elf" --report target/balance-dynamics.json
python3 -B tools/verify/balance/balance_dynamics.py --image "$qemu_elf" --release-sweep --report target/balance-release.json
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_pins.py
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_boot.py --milliseconds 1000
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_boot.py --milliseconds 300 --drop-after-ms 100
uv run --with unicorn --with pyelftools python -B tools/verify/balance/stm32_balance_loop.py --report target/stm32-loop.json
```

[原厂 ARM 执行器](../../../tools/verify/balance/keil0327.py)校验 AXF 与 HEX 的 Flash 字节完全相同，执行原厂初始化、姿态函数与中断。正常闭环对照固定超声波回波计数为 20，使距离项为零。另列无回波、无轮速、保护和扶正差异。低层寄存器测试及整机仿真执行硬件 ELF，先比对 ELF 与 BIN，再从复位向量启动，使用模拟 MPU、计数器、UART 和异常入栈。模拟时钟不能证明实际中断延迟或电气时序。

[连续平衡对照](../../../tools/verify/balance/balance_continuous.py)让原厂与 QEMU 各自在同一动力学模型中运行，再把原厂整段 FIFO 和编码器输入逐拍交给 QEMU。验证包括过零受力、外力反向、强扰动制动、低抓地力、60 秒 28 次扰动以及超出原厂姿态边界。虚拟传感器另加 5、10、15、20 ms 观测滞后，仍按时交付 FIFO。它与完全收不到新包触发的 20 ms 断流保护不同。对原厂达到预设收敛条件的工况，候选版也要收敛，且同输入回放的每一拍 PWM 都要相同。[实板镜像测试](../../../tools/verify/balance/stm32_balance_continuous.py)检查带有虚拟外设的 STM32 指令执行和真实寄存器写入路径，覆盖过零、释放、饱和纠偏、串口帧错误、欠压及卡轮。

动力学报告会记录每个工况，包括失稳、保护关断及未测定的参数。原地偏置测试分别保留未修正时与原厂逐拍的结果、通过协议写入已知零点后的结果。后者不代表固件能自行识别任意机械偏差。车尾和车头的大倾角模型假设车身自由悬摆，未模拟车架与地面的碰撞，无法证明能从着地位置自行起身。

实板构建首次自动调用 [DMP 准备工具](../../../tools/build/prepare_balance_dmp.py)，核对本地源文件和官方 HEX，从虚拟 MPU 内存生成已配置映像，不会访问车。缓存位于 target/yb-dmp，也可通过 GIENAH_YB_DMP 传入已校验的同版映像。实板产物在 target/firmware/stm32-yb-bst01/balance/hardware/direct/，包括 factory.hex、factory.bin、firmware.elf 和 manifest.json。**只烧录 hardware 下的 HEX 或 BIN。** QEMU 的虚拟板镜像从地址 0 开始，不能用于 STM32。Mac 应用在 target/Gienah Balance.app，本机临时签名。

## 只读留存停机记录

[Mac 采集器](../../../tools/verify/balance/balance_monitor.swift)独立于遥控器。它不发送驾驶命令或心跳。实车采集需要明确指定 `--live`、已配对的经典蓝牙设备、时长和新的输出目录。不要与遥控器同时占用设备。断开采集不会关掉车端平衡。发生危险时先切断电源。

```sh
swiftc -parse-as-library server/balance/macos/Sources/Balance/{Wire,Link}.swift tools/verify/balance/balance_monitor.swift -o target/balance_monitor
python3 -B tools/verify/balance/test_balance_monitor.py
target/balance_monitor --replay /path/to/raw.bin --out target/balance-replay
```

实时采集示例为 `target/balance_monitor --live --device BT04-A --seconds 60 --out target/balance-live`。保存原始字节、普通遥测、模式及停机样本。故障记录的相对时间按 20 ms 倒序排列，缺失的历史不会插值。只读连接没有遥控权限，也不能恢复断电前未接收到的样本。
