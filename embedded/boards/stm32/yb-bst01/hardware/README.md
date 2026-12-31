# YB-BST01 双轮自平衡小车硬件工程指南（`VER:3.0` ECAD + MCAD）

本目录包含亚博智能 STM32 双轮自平衡小车（**`YB-BST01 VER:3.0`**）的完整机电一体化硬件工程源码、制造交付物与静态验证资产，覆盖 **原生 KiCad `10.0.8` 原理图与双层 PCB（`kicad/`）** 以及 **`text-to-cad` / `build123d` 参数化三维机械装配、激光切割 DXF、ISO A3 工程制图与 Blender 影棚渲染（`cad/`）**。

所有电气与结构子系统均严格锁定至单一冻结机电契约 [`SPEC.md`](SPEC.md)：
- **板框与铜柱锁定**：主板外廓 **`95.0 × 75.0 × 1.6 mm`** 与 **`4 × Ø3.2 mm` M3 铜柱安装孔（孔距 `88.0 × 68.0 mm`，相对板中心 `(±44.0, ±34.0) mm`）** 在 ECAD 与 MCAD 第一层亚克力甲板之间保持 100% 坐标与孔位对齐。
- **右手三维刚体等距映射（`SPEC.md` §1，`F.Cu` 顶面朝 `+Z` 向上）**：KiCad 画布中心 `(100.0, 100.0) mm`（`+X_kicad` 向右、`+Y_kicad` 向下）经绕 `+Z` 轴 `180°` 刚体变换映射至右手三维整车坐标系（`(-Y) × (+Z) = -X`）：
  - **`X_mcad = 100.0 - X_kicad`**，**`Y_mcad = Y_kicad - 100.0`**
  - **`-X_mcad`**：车体物理**右侧（右舷 Starboard，右轮 `M1` / `TIM3` / `PWMB`、`U4 TB6612FNG` 及串联 `M1/M2` 电机座一侧，对应 `+X_kicad`）**
  - **`+X_mcad`**：车体物理**左侧（左舷 Port，左轮 `M2` / `TIM4` / `PWMA`、`U5 MPU6050` 及 `J0/U0` Micro-USB 烧录电路一侧，对应 `-X_kicad`）**
  - **`-Y_mcad`**：车头正前方（前置 `J3` 插座位于 `Y = -34.50 mm`，`HC-SR04` 超声波模块基准 `HCSR04_Y = -37.20 mm` 朝 `-Y` 发射）；**`+Y_mcad`**：车尾方向（`J1` DC-005、`J2` 电池座、`S1` 电源开关、`J4` 蓝牙插座）

---

## 目录

1. [工程结构与交付产物](#1-工程结构与交付产物)
2. [环境与工具链前置条件](#2-环境与工具链前置条件)
3. [快速验证（30 秒健康检查）](#3-快速验证30-秒健康检查)
4. [ECAD 指南（`kicad/`：原理图、PCB、Gerber 与设计评审）](#4-ecad-指南kicad原理图pcbgerber-与设计评审)
5. [MCAD 指南（`cad/`：三维装配、零干涉校验、DXF/A3 工程图与渲染）](#5-mcad-指南cad三维装配零干涉校验dxfa3-工程图与渲染)
6. [实车游标卡尺复核对照表（实证参数 vs 摄影测量标称尺寸）](#6-实车游标卡尺复核对照表实证参数-vs-摄影测量标称尺寸)
7. [常见问题排查与参数改版工作流](#7-常见问题排查与参数改版工作流)

---

## 1. 工程结构与交付产物

```text
embedded/boards/stm32/yb-bst01/hardware/
├── SPEC.md                                 # 冻结机电统一坐标系、Z 轴层叠高度与 59 器件契约
├── README.md                               # 本工程检视、复现与游标卡尺复核指南
├── kicad/                                  # [ECAD] 原生 KiCad 10.0.8 主控载板工程
│   ├── yb-bst01.kicad_pro                  # KiCad 10 工程配置与设计规则（最小线宽/间距 0.20 mm）
│   ├── yb-bst01.kicad_sch                  # A1 单页 5 功能区原理图（59 个电气器件，0 ERC 违规）
│   ├── yb-bst01.kicad_pcb                  # 95×75×1.6 mm 双层 FR-4 PCB（63 封装，1262 线段，104 过孔，0 DRC 违规）
│   ├── yb-bst01.kicad_sym                  # 自包含工程符号库（零外部符号库依赖）
│   ├── footprints.pretty/                  # 自包含工程封装库（24 个 .kicad_mod，绑定 KiCad 10 3D 模型）
│   ├── tools/
│   │   ├── yb_bst01_data.py                # 59 器件 BOM、引脚网络映射（262 引脚）与坐标单一事实源
│   │   ├── build_yb_bst01_kicad.py         # 确定性生成原理图、封装、双层走线与 GND 覆铜填充脚本
│   │   └── verify_kicad.py                 # XML 网表 100% 等价校验 + PDF/BOM/Gerber/POS/STEP/PNG 导出套件
│   ├── bom/
│   │   ├── yb-bst01-schematic.pdf          # 矢量原理图 PDF
│   │   └── yb-bst01-bom.csv                # 完整物料清单 CSV（100% MPN / 封装覆盖）
│   ├── fab/
│   │   ├── yb-bst01-pos.csv                # SMT 贴片坐标文件
│   │   └── gerbers/                        # 22 个 Gerber X2 图层 + Excellon 钻孔 (.drl) + .gbrjob 制板包
│   ├── STEP/yb-bst01-pcba.step             # 含全部三维器件实体的 PCBA STEP 模型（6.72 MB）
│   ├── renders/                            # kicad-cli 1920×1440 光线追踪渲染图（pcb_top / pcb_bottom / pcb_iso.png）
│   ├── analysis/                           # kicad-happy 6 大静态分析器缓存（manifest.json + 2026-12-31_1149/*.json）
│   └── docs/DESIGN_REVIEW.md               # 硬件设计评审报告（电源树、引脚核对、热分析、EMC 与可制造性结论）
└── cad/                                    # [MCAD] text-to-cad / build123d 参数化机械工程
    ├── src/
    │   ├── specs.py                        # 机械尺寸、孔位坐标与层叠高程参数定义
    │   ├── gb37_motor.py                   # GB37-520 1:30 偏心轴减速电机 + 尾部 11 线霍尔码盘模型
    │   ├── motor_bracket.py                # 2.0 mm 钢制折弯电机 L 型支架模型
    │   ├── wheel_assembly.py               # Ø67×27 mm 十辐橡胶轮 + 12 mm 黄铜六角联轴器模型
    │   ├── acrylic_deck.py                 # 126×78×4 mm 通用透明 PMMA 亚克力甲板（3 层同版）与 2D 切割轮廓
    │   ├── modules_3d.py                   # 60 零件 1:1 3D 主板 PCBA、前置 HC-SR04 超声波与 3S 18650 电池盒模型
    │   └── yb_bst01_assembly.py            # 118 零件整车总装配体（外廓 195.0 × 89.05 × 133.0 mm，0 干涉）
    ├── STEP/                               # 整车总成 (yb_bst01_car.step) 及 8 个独立子部件 ISO 10303 AP242 STEP
    ├── GLB/yb_bst01_car.glb                # 带材质/透明亚克力通道的整车 Web/Blender GLB 模型
    ├── STL/                                # 亚克力甲板 (acrylic_deck.stl) 与电机支架 (motor_bracket.stl) 网格
    ├── DXF/acrylic_deck.dxf                # 激光切割直出 DXF（毫米单位，18×Ø3.2 mm M3 孔 + 4×腰型穿线槽）
    ├── drawings/                           # 4 张 ISO A3 工程制图生成脚本（*_drawing.py）
    ├── PDF/                                # 4 张 ISO A3 三视图+轴测尺寸标注工程图 PDF
    ├── snapshots/                          # 7 张正交/轴测模型与 DXF 检视快照 PNG
    └── renders/                            # Blender Cycles 1920×1080 影棚级渲染脚本与成图（hero_iso / hero_front.png）
```

---

## 2. 环境与工具链前置条件

在 GienahOS 仓库根目录下执行所有命令前，请确认以下本地工具可用：

| 工具 / 运行时 | 最低/验证版本 | 默认路径与用途 |
|---------------|---------------|----------------|
| **KiCad CLI & GUI** | `10.0.8`（稳定版格式，非 `10.99` Nightly） | `/opt/homebrew/bin/kicad-cli`、`/Applications/KiCad/KiCad.app`（ERC/DRC、Gerber/STEP/光线追踪导出与交互检视） |
| **Python 3** | `3.10+` | 系统或虚拟环境 `python3`（运行 `kicad/tools/*.py` 与 `.agents/skills/kicad/scripts/*.py`） |
| **`text-to-cad` CLI (`cad`)** | 内置虚拟环境版（含 `build123d`、`OCCT`、`ezdxf`、`bpy`） | `.agents/text-to-cad/.venv/bin/cad`（构建 B-rep 实体、零干涉体积检测、导出 STEP/DXF/PDF 及调用 Blender 渲染） |

验证工具链版本：

```bash
/opt/homebrew/bin/kicad-cli --version
.agents/text-to-cad/.venv/bin/cad doctor
```

---

## 3. 快速验证（30 秒健康检查）

在仓库根目录执行以下只读校验命令，可在不改动任何工程文件的前提下验证 **原理图 ERC、PCB DRC + 原理图一致性、以及 118 零件整车三维装配零干涉**：

```bash
# 1. KiCad 原理图全严重度 ERC 校验（预期：Found 0 violations，退出码 0）
/opt/homebrew/bin/kicad-cli sch erc \
  --format json --severity-all --exit-code-violations \
  -o /tmp/yb-bst01-erc.json \
  embedded/boards/stm32/yb-bst01/hardware/kicad/yb-bst01.kicad_sch

# 2. KiCad PCB DRC + 原理图网表一致性校验（预期：0 violations / 0 unconnected / 0 parity issues，退出码 0）
/opt/homebrew/bin/kicad-cli pcb drc \
  --format json --schematic-parity --severity-all --exit-code-violations \
  -o /tmp/yb-bst01-drc.json \
  embedded/boards/stm32/yb-bst01/hardware/kicad/yb-bst01.kicad_pcb

# 3. 整车 118 零件 STEP 装配体几何检视与体积零干涉检查（预期：no two parts share volume，退出码 0）
.agents/text-to-cad/.venv/bin/cad step inspect \
  embedded/boards/stm32/yb-bst01/hardware/cad/STEP/yb_bst01_car.step
.agents/text-to-cad/.venv/bin/cad step interference \
  embedded/boards/stm32/yb-bst01/hardware/cad/STEP/yb_bst01_car.step --json
```

---

## 4. ECAD 指南（`kicad/`：原理图、PCB、Gerber 与设计评审）

### 4.1 交互式检视与交付件查阅

- **交互式打开工程**：使用 KiCad `10.0.8` 打开 [`kicad/yb-bst01.kicad_pro`](kicad/yb-bst01.kicad_pro)。工程通过本地 [`fp-lib-table`](kicad/fp-lib-table) 与 [`sym-lib-table`](kicad/sym-lib-table) 绑定自包含符号库 `yb-bst01.kicad_sym` 与封装目录 `footprints.pretty/`，无需安装第三方外部库。
- **直接审阅导出件**：
  - 原理图 PDF：[`kicad/bom/yb-bst01-schematic.pdf`](kicad/bom/yb-bst01-schematic.pdf)
  - BOM 物料表（59 器件 / 37 种独立物料）：[`kicad/bom/yb-bst01-bom.csv`](kicad/bom/yb-bst01-bom.csv)
  - PCB 顶/底/轴测渲染图：[`kicad/renders/pcb_top.png`](kicad/renders/pcb_top.png)、[`kicad/renders/pcb_bottom.png`](kicad/renders/pcb_bottom.png)、[`kicad/renders/pcb_iso.png`](kicad/renders/pcb_iso.png)
  - 深度硬件设计评审报告：[`kicad/docs/DESIGN_REVIEW.md`](kicad/docs/DESIGN_REVIEW.md)

### 4.2 确定性重建原理图、PCB 与全套制板/3D 文件

如需修改 [`kicad/tools/yb_bst01_data.py`](kicad/tools/yb_bst01_data.py) 或 [`kicad/tools/build_yb_bst01_kicad.py`](kicad/tools/build_yb_bst01_kicad.py) 后全量重建并导出制造包：

```bash
# 1. 重新生成 .kicad_sym / .kicad_sch / footprints.pretty / .kicad_pcb 并调用 kicad-cli 重填正反面 GND 覆铜
python3 embedded/boards/stm32/yb-bst01/hardware/kicad/tools/build_yb_bst01_kicad.py

# 2. 执行 59 器件 / 262 引脚 XML 网表 100% 等价校验，并重导出 PDF、BOM、22 个 Gerber+Drill、POS、PCBA STEP 与渲染图
python3 embedded/boards/stm32/yb-bst01/hardware/kicad/tools/verify_kicad.py
```

### 4.3 运行 6 大静态分析器与查看设计评审结论

复现 [`kicad/docs/DESIGN_REVIEW.md`](kicad/docs/DESIGN_REVIEW.md) 所引用的全部 6 项 `kicad-happy` 分析缓存（输出至 `kicad/analysis/<run_id>/`）：

```bash
python3 .agents/skills/kicad/scripts/analyze_schematic.py \
  embedded/boards/stm32/yb-bst01/hardware/kicad/yb-bst01.kicad_sch \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

RUN_ID=$(python3 -c "import json; print(json.load(open('embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/manifest.json'))['current'])")

python3 .agents/skills/kicad/scripts/analyze_pcb.py \
  embedded/boards/stm32/yb-bst01/hardware/kicad/yb-bst01.kicad_pcb \
  --full --proximity \
  --schematic "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/schematic.json" \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

python3 .agents/skills/kicad/scripts/cross_analysis.py \
  --schematic "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/schematic.json" \
  --pcb "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/pcb.json" \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

python3 .agents/skills/emc/scripts/analyze_emc.py \
  --schematic "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/schematic.json" \
  --pcb "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/pcb.json" \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

python3 .agents/skills/kicad/scripts/analyze_thermal.py \
  -s "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/schematic.json" \
  -p "embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/${RUN_ID}/pcb.json" \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

python3 .agents/skills/kicad/scripts/analyze_gerbers.py \
  embedded/boards/stm32/yb-bst01/hardware/kicad/fab/gerbers/ \
  --analysis-dir embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/

python3 .agents/skills/kicad/scripts/summarize_findings.py \
  embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/ --json
```

**关键硬件评审结论摘要（详见 [`kicad/docs/DESIGN_REVIEW.md`](kicad/docs/DESIGN_REVIEW.md)）：**

- **制板就绪度**：标准双层板工艺（`95.0 × 75.0 × 1.6 mm`，`1 oz` 铜厚，最小线宽 `0.25 mm`，最小过孔 `0.30/0.65 mm`，`F.Cu` `56.1%` / `B.Cu` `74.2%` `GND` 覆铜，`0` DFM 违规），可直接提交常规双层 PCB 打样。
- **原厂 `VER:3.0` 忠实还原特性与开发注意事项**：
  1. **`5V` 外设与 STM32 非 `FT` 引脚接口**：左轮编码器 `M2A/M2B`（`PB6/PB7`）、陀螺仪 `I2C1`（`PB8/PB9`）、蓝牙 `USART3`（`PB10/PB11`）及烧录串口 `USART1`（`PA9/PA10`）均接入 STM32 **`FT`（5V 容忍）** 引脚；但超声波 `HC-SR04` 的 `5V` 推挽 `ECHO`（直连 `PB1`）、右轮 `5V` 霍尔编码器 `M1A/M1B`（接 `PA6/PA7`）以及红外 `HS0038B`（经 `R8=1kΩ` 接 `PA4`）接入的是非 `FT` `3.3V` 引脚（忠实还原亚博 `VER:3.0` 原图）。若自行改版 `VER:3.1`，建议在 `ECHO → PB1` 增加 `2.2 kΩ / 3.3 kΩ` 分压电阻。
  2. **`TB6612FNG` 逻辑电源 `VCC` 裕量**：原图将 `U4` 的 `VCC (Pin 2)` 与 `STBY (Pin 13)` 接至 `5V`（`VIH_min = 0.7 × 5V = 3.50V`），由 `3.3V` STM32 GPIO 驱动时常温实测工作正常，但极限温区下较手册规格低 `0.20 V`；后续改版可将 `U4` 逻辑 `VCC/STBY` 改接 `3.3V`（芯片支持 `2.7–5.5 V`）。
  3. **`U1 (LM78M05)` 线性压降散热**：满电 `12.6 V` 降压至 `5.0 V` 时，整板典型工作电流 `115–145 mA` 对应 `U1` 功耗约 `0.87–1.10 W`（结温约 `70–82 °C`）；使用 `3S` 电池供电时，`J7` 扩展排针外接持续 `5V` 负载建议控制在 **`≤ 100 mA`**，避免触发 `78M05` 过热保护。
  4. **串口下载固件配置**：`D5 (SS14)` 隔离 `CH340G_TX` 与 `PA10`，固件初始化 `USART1_RX (PA10)` 时必须开启内部上拉（`GPIO_Mode_IPU`）。

---

## 5. MCAD 指南（`cad/`：三维装配、零干涉校验、DXF/A3 工程图与渲染）

> **注意**：`cad/src/*.py`、`cad/drawings/*.py` 与 `cad/renders/render_studio.py` 内部采用相对 `cad/` 根目录的导出路径（如 `@step("../STEP/...")`、`@dxf("../DXF/...")`、`@eng_drawing(out="../PDF/...")`），因此在重跑构建脚本时请先 `cd embedded/boards/stm32/yb-bst01/hardware/cad`。

### 5.1 构建全部 10 个参数化 `@model` 并执行内存态零干涉校验

```bash
cd embedded/boards/stm32/yb-bst01/hardware/cad
CAD_BIN="$(git rev-parse --show-toplevel)/.agents/text-to-cad/.venv/bin/cad"

# 确保本地 CAD 几何引擎服务处于运行状态
"$CAD_BIN" server status || "$CAD_BIN" server start

# 编译全部 6 个参数化模块（共 10 个 @model 目标），自动刷新 STEP/、STL/、GLB/ 与 DXF/
"$CAD_BIN" run \
  src/gb37_motor.py \
  src/motor_bracket.py \
  src/wheel_assembly.py \
  src/acrylic_deck.py \
  src/modules_3d.py \
  src/yb_bst01_assembly.py

# 使用上方输出的 yb_bst01_car 模型 <ID> 执行零件树检视与 B-rep 精确零干涉验证
# （也可直接针对落盘文件执行：$CAD_BIN step interference STEP/yb_bst01_car.step --json）
"$CAD_BIN" step inspect STEP/yb_bst01_car.step
"$CAD_BIN" step interference STEP/yb_bst01_car.step --json
```

预期总装配体指标：**`118` 个独立实体零件**（其中 `yb_bst01_pcba_3d` 为与 `yb-bst01.kicad_pcb` 严格按 `X_mcad = 100.0 - X_kicad`、`Y_mcad = Y_kicad - 100.0` 1:1 对齐的 `60` 零件三维 PCBA 总成），总包络尺寸 **`195.00 (X) × 89.05 (Y) × 133.00 (Z) mm`**，`0` 对体积重叠干涉（`no two parts share volume`）。

### 5.2 检视三层通用亚克力激光切割 DXF

三层甲板采用完全相同的通用开孔板型（[`cad/DXF/acrylic_deck.dxf`](cad/DXF/acrylic_deck.dxf)，板厚 `4.0 mm` 透明浇铸 PMMA 亚克力，一次排版切割 `3` 件即可组装整车）：

```bash
cd embedded/boards/stm32/yb-bst01/hardware/cad
"$(git rev-parse --show-toplevel)/.agents/text-to-cad/.venv/bin/cad" dxf dfm DXF/acrylic_deck.dxf
```

- **外廓尺寸**：`126.0 × 78.0 mm`，四角 `R3.5 mm` 圆角（`$INSUNITS = 4` 毫米单位）。
- **孔槽数量**：`18 × Ø3.2 mm` M3 通孔（四角外层铜柱 `4` 孔 + 内圈 PCB 铜柱 `4` 孔 + 左右电机支架 `8` 孔 + 中央电池盒 `2` 孔）+ `4 × 18.0 × 4.5 mm` 半圆头腰型穿线/魔术贴绑带槽。

### 5.3 重新生成 ISO A3 工程制图 PDF 与 Blender 1080p 影棚渲染图

```bash
cd embedded/boards/stm32/yb-bst01/hardware/cad
CAD_BIN="$(git rev-parse --show-toplevel)/.agents/text-to-cad/.venv/bin/cad"

# 重新生成 4 张 ISO A3 工程制图 PDF（输出至 cad/PDF/*.pdf）
"$CAD_BIN" run \
  drawings/yb_bst01_assembly_drawing.py \
  drawings/acrylic_deck_drawing.py \
  drawings/motor_bracket_drawing.py \
  drawings/gb37_motor_drawing.py

# 重新渲染 1920×1080 Blender Cycles 影棚级整车效果图（输出至 cad/renders/hero_iso.png 与 hero_front.png）
"$CAD_BIN" run renders/render_studio.py
```

---

## 6. 实车游标卡尺复核对照表（实证参数 vs 摄影测量标称尺寸）

为便于在投板打样或亚克力激光切割前使用游标卡尺对实车进行终检，下表严格区分 **A 类（原厂数据手册 / 官方原理图 100% 实证项）** 与 **B 类（依据单反实拍图及已知基准件比例标定的标称底盘尺寸）**：

### 6.1 A 类 — 数据手册与官方原理图实证参数（Datasheet / Schematic Verified）

| 子系统 / 特征 | 锁定工程值 | 实证依据（原厂技术资料） | 代码单一事实源 |
|---------------|------------|--------------------------|----------------|
| **主控板完整电路与 59 器件网表** | `59` 器件 / `262` 引脚连接、`LM321+TL431` 欠压保护、`R10=10K/R11=3.3K` 电池采样（`12.6V→3.126V`）、`CH340G` 烧录电路 | `8.平衡小车原理图/STM32 3.0(YB-BST01)（20190622后）.pdf` | [`kicad/tools/yb_bst01_data.py`](kicad/tools/yb_bst01_data.py) |
| **`STM32F103C8T6` 核心板模块 (`U6`)** | 模块尺寸 `22.8 × 53.3 mm`，`2×20` 排针间距 `2.54 mm`、行距 `15.24 mm`（`600 mil`） | `1.STM32/STM32 C8T6.pdf` p.1、`stm32f103中文资料.pdf` | [`kicad/tools/yb_bst01_data.py`](kicad/tools/yb_bst01_data.py)、[`cad/src/modules_3d.py`](cad/src/modules_3d.py) |
| **`GB37-520` 减速电机与霍尔码盘 (`M1/M2`)** | 齿轮箱 `Ø37.0 × 22.0 mm`；安装孔 `6×M3 @ Ø31.0 mm BCD`（深 `≤3.5 mm`）；**输出轴向下偏心 `7.0 mm`**；止口 `Ø12.0 × 6.0 mm`；D 轴 `Ø6.0 × 21.0 mm`（扁位 `5.5 × 12.0 mm`）；520 电机筒 `Ø33.0 × 23.0 mm`；1:30 减速比 × 11 线双相霍尔（`780` 脉冲/圈）；`PH-6P` 线序 `1=M+, 2=M-, 3=GND, 4=5V, 5=B, 6=A` | `6.GB37电机/GB37 带测速码盘.pdf` pp.1–3 | [`cad/src/specs.py`](cad/src/specs.py)、[`cad/src/gb37_motor.py`](cad/src/gb37_motor.py) |
| **`TB6612FNG` 电机驱动模块 (`U4`)** | `2×8` `P2.54 mm`（行距 `15.24 mm`），`VM ≤ 15V`、`IOUT = 1.2A` 均值 / `3.2A` 峰值，板载 `10µF + 2×0.1µF` 退耦 | `4.TB6612FNG/TB6612FNG.pdf`、`TB6612FNG驱动模块.pdf` p.6 | [`kicad/tools/yb_bst01_data.py`](kicad/tools/yb_bst01_data.py) |
| **`MPU6050` 陀螺仪模块 (`U5`) & 蓝牙 (`J4`) & 超声波 (`J3`)** | `GY-521` `1×8` 接口（板载 `3.3V` LDO 与 `I2C` 上拉）；蓝牙模块 `35.7 × 15.2 mm`（`3.3V` UART）；`HC-SR04` `45.0 × 20.0 × 1.6 mm`（双 `Ø16 mm` 探头中心距 `26.0 mm`，插接于 `J3_SOCKET_Y = -34.50 mm`、模块基准 `HCSR04_Y = -37.20 mm`） | `2.MPU6050/MPU6050.pdf`、`3.蓝牙模块/蓝牙模块.pdf`、`7.超声波模块/超声波测距模块_HC-SR04_ 用户手册.pdf` | [`cad/src/specs.py`](cad/src/specs.py)、[`cad/src/modules_3d.py`](cad/src/modules_3d.py) |

### 6.2 B 类 — 单反摄影测量标称底盘尺寸（DSLR Photogrammetric Nominal — 建议卡尺复核）

| 待复核结构件 | 当前建模标称值 (`mm`) | 卡尺实测复核要点 | 参数修改位置（改后重跑构建脚本即可同步） |
|--------------|-----------------------|------------------|------------------------------------------|
| **主板 PCB 外廓与四角 M3 安装孔** | 板宽 **`95.0`** × 板深 **`75.0`** × 厚 **`1.6`**（圆角 `R3.0`）；四角 `Ø3.2` M3 孔中心距 **`88.0 × 68.0`**（距板边 `3.5 mm`） | 测量实物黑板长宽及四角铜柱螺孔中心距；若与实物原厂底板互换安装，需确保 `88.0 × 68.0 mm` 孔距一致 | [`SPEC.md`](SPEC.md)、[`kicad/tools/build_yb_bst01_kicad.py`](kicad/tools/build_yb_bst01_kicad.py) (`BOARD_W/H`)、[`kicad/tools/yb_bst01_data.py`](kicad/tools/yb_bst01_data.py) (`MOUNTING_HOLES`)、[`cad/src/specs.py`](cad/src/specs.py) (`PCB_W/D`, `PCB_HOLES`) |
| **三层通用透明亚克力甲板** | **`126.0 (X) × 78.0 (Y) × 4.0 (Z)`**（圆角 `R3.5`）；外角铜柱孔距 **`116.0 × 68.0`**；支架孔 `X = ±45, ±55`、`Y = ±12`；电池盒孔 `(±20, 0)`；穿线槽 `18.0 × 4.5 @ (±38, ±22)` | 测量亚克力板实际厚度（常见公差 `3.8–4.0 mm`）、外廓长宽、外角四根长铜柱孔距及电机支架腰孔/圆孔跨距 | [`cad/src/specs.py`](cad/src/specs.py) (`DECK_W/D/T`, `CORNER_HOLES`, `BRACKET_HOLES`, `WIRE_SLOTS`) |
| **电机 L 型钢支架 (`2×`)** | 板厚 **`2.0`**，宽 **`40.0 (Y)`** × 立面高 **`40.0 (Z)`** × 顶翼宽 **`36.0 (X)`**，外侧安装面位于 `X = ±63.0` | 测量折弯钢板厚度（`1.8–2.0 mm`）、顶面两排 M3 安装孔间距（当前 `10.0 × 24.0 mm`）及立面中心止口孔径（`Ø13.0 mm`） | [`cad/src/specs.py`](cad/src/specs.py) (`BRACKET_*`)、[`cad/src/motor_bracket.py`](cad/src/motor_bracket.py) |
| **各级 M3 黄铜六角铜柱高度** | 主板铜柱 **`9.0`**（`4×`）；一二层间铜柱 **`35.0`**（`4×`，给 `HC-SR04` 留 `4.4 mm` 顶隙）；二三层间铜柱 **`25.0`**（`4×`，给电池盒留 `3.7 mm` 顶隙）；整车总高 **`133.0`** | 测量三段六角铜柱柱身长度（不含外螺纹端头），确认前置 `HC-SR04` 与二层板、3S 电池盒与三层板之间无刮擦 | [`cad/src/specs.py`](cad/src/specs.py) (`STANDOFF_PCB_L`, `STANDOFF_TIER1_L`, `STANDOFF_TIER2_L`, `DECK1/2/3_Z`) |
| **车轮与黄铜六角联轴器 (`2×`)** | 车轮外径 **`Ø67.0`** × 宽 **`27.0`**，轮距 **`168.0`**（外跨总宽 **`195.0`**，轮轴高 `Z = 33.5`）；六角联轴器对边 **`12.0`** × 长 **`18.0`** | 测量橡胶胎外径（`Ø65–68 mm`）及六角联轴器总长（决定左右轮距 `TRACK_W`） | [`cad/src/specs.py`](cad/src/specs.py) (`WHEEL_OD/W`, `TRACK_W`, `COUPLER_AF/L`) |
| **`3S 18650` 电池盒总成** | **`59.5 (X) × 77.5 (Y) × 21.3 (Z)`**（装填 `3 × Ø18.0 × 65.0 mm` 18650 电芯） | 测量成品 3 节 18650 串联电池盒外形与底部沉头螺孔间距（当前 `40.0 mm` 即 `±20.0 mm`） | [`cad/src/specs.py`](cad/src/specs.py) (`BATTERY_BOX_*`, `BATTERY_HOLES`) |

---

## 7. 常见问题排查与参数改版工作流

1. **`cad run` 提示引擎连接失败或构建超时**
   - 执行 `.agents/text-to-cad/.venv/bin/cad server status` 检查后台几何守护进程；若未启动或状态异常，执行 `.agents/text-to-cad/.venv/bin/cad server stop && .agents/text-to-cad/.venv/bin/cad server start` 重启本地 `3245` 端口引擎服务后再运行脚本。
2. **在 `cad/` 外执行 `cad run cad/src/...` 导致导出路径偏移**
   - `@step("../STEP/...")` 与 `@eng_drawing(out="../PDF/...")` 均以脚本所在子目录（`cad/src/` 或 `cad/drawings/`）解析相对路径，或以当前工作目录解析命令行资源；请统一 `cd embedded/boards/stm32/yb-bst01/hardware/cad` 后执行 `cad run`。
3. **手工在 KiCad GUI 微调走线后 `analyze_pcb.py` 覆铜比例未更新**
   - 在 KiCad PCB 编辑器中按快捷键 **`B`**（`Edit → Fill All Zones`）重新填充 `F.Cu` / `B.Cu` `GND` 覆铜并保存，随后重跑 `kicad-cli pcb drc --schematic-parity` 与 `analyze_pcb.py --full`。
4. **macOS 下运行 `kicad-cli` 终端打印 `Fontconfig warning` 告警**
   - 该输出为 Homebrew `fontconfig` 配置文件对扩展字体族别名的无害提示，不影响原理图 ERC、PCB DRC、PDF/STEP/Gerber 导出结果或进程退出码（`exit_code = 0`）。
