# GienahOS YB-BST01 (`VER:3.0`) Hardware Design Review

- **Project:** `yb-bst01.kicad_pro` — Two-Wheel Self-Balancing Car Mainboard (`VER:3.0`, KiCad `10.0` / `kicad-cli 10.0.8`, single `A1` root schematic sheet, 2-layer `95.0 × 75.0 × 1.6 mm` FR-4 PCB)
- **Date:** `2026-12-31`
- **Analysis Cache Run ID:** `2026-12-31_1149` (`embedded/boards/stm32/yb-bst01/hardware/kicad/analysis/2026-12-31_1149/`)
- **Analyzers Executed:**
  1. `analyze_schematic.py` (`schematic.json`, schema `1.4.0`)
  2. `analyze_pcb.py --full --proximity --schematic .../schematic.json` (`pcb.json`, schema `1.4.0`)
  3. `cross_analysis.py` (`cross_analysis.json`, schema `1.4.0`)
  4. `analyze_emc.py` (`emc.json`, schema `1.4.0`)
  5. `analyze_thermal.py` (`thermal.json`, schema `1.4.0`)
  6. `analyze_gerbers.py` (`gerber.json`, schema `1.4.0`)
  7. `summarize_findings.py --json` (`findings_summary.json`, `180` total findings across `56` rule groups)
  8. Native KiCad `10.0.8` first-line gates: `kicad-cli sch erc --severity-all --exit-code-violations` (`0` violations) and `kicad-cli pcb drc --schematic-parity --severity-all --exit-code-violations` (`0` violations, `0` unconnected items, `0` parity issues)
- **Applicable Analyses Not Run:**
  - **SPICE subcircuit simulation (`simulate_subcircuits.py`)** — skipped (`ngspice`, `ltspice`, and `xyce` are not installed on this workstation; subcircuit equations were verified analytically).
  - **Live distributor lifecycle & temperature audit (`--lifecycle` / `lifecycle_audit.py`)** — skipped (`LC-007`: offline review environment without distributor API keys).
  - **Automated datasheet cache sync (`datasheets/extracted/` & `deep_review.json`)** — skipped (`DS-002`: no `datasheets/` extraction cache directory; pin-level and electrical checks were performed manually against the local Yahboom manufacturer archive PDFs where present, and explicitly tagged `Raw-file verified` or `Inference-only` where standalone discrete PDFs were absent).
  - **Previous Review Delta (`diff_analysis.py`)** — not applicable (initial baseline review run `2026-12-31_1149`; no prior review reports or prior cached runs exist).

---

## Overview

The `YB-BST01 VER:3.0` mainboard is a `95.0 × 75.0 × 1.6 mm` 2-layer FR-4 carrier and power-management PCB for the Yahboom STM32 two-wheel self-balancing robot, locked mechanically to the frozen mechatronic contract (`SPEC.md`) via four `Ø3.2 mm` M3 standoff holes (`H1..H4`) on an `88.0 × 68.0 mm` pitch (`(±44.0, ±34.0) mm` from board center `(100.0, 100.0) mm`). It integrates an `STM32F103C8T6` BluePill 40-pin module socket (`U6`) flanked by `1×20` expansion pin headers (`J5`, `J6`), a `TB6612FNG` 16-pin dual DC H-bridge module socket (`U4`) driving right (`M1`) and left (`M2`) `12 V` `GB37-520` geared motors with `5 V` quadrature Hall encoders, a `GY-521 MPU6050` 6-axis IMU socket (`U5`), a front `HC-SR04` ultrasonic socket (`J3`), a `38 kHz` `HS0038B` IR receiver (`U3`), a rear Bluetooth UART socket (`J4`), and an onboard `CH340G` Micro-USB UART/ISP bridge (`U0`, `J0`). Power enters from a `3S` (`11.1–12.6 V`) `18650` Li-ion pack (`J1` `DC-005` / `J2` `JST-XH`) through `D0` (`SS34`) + `Q1` (`SI2306`) low-side reverse-polarity protection and DPDT latching switch `S1` onto `VM`, steps down via `U1` (`LM78M05` / `CJ78M05`), `F1` (`0.5 A` PPTC), and `Q2` (`SI2306`) high-side UVLO switch (controlled by `U2 LM321` + `Q3 TL431`) to `5V` (shared with `J0` `USB_VBUS` via `F0` `0.5 A` PPTC), and regulates down to `3.3V` via `U7` (`AMS1117-3.3`).

---

## Critical Findings

**`0` CRITICAL fabrication, ERC, DRC, or schematic-to-PCB netlist blockers were found.** All **WARNING** items below are either (a) original Yahboom `YB-BST01 VER:3.0` circuit traits faithfully preserved from `STM32 3.0(YB-BST01)（20190622后）.pdf` or (b) non-blocking 2-layer layout/DFM observations.

| Severity | Issue | Evidence Basis | Section |
|----------|-------|----------------|---------|
| **WARNING** | **`5V` CMOS `HC-SR04` `ECHO` (`J3.2`) directly drives non-`FT` `3.3V` STM32 pin `PB1` (`U6.34`) without series current limiting or level shifting** (`VIN = 5.0 V > VDD + 0.3 V = 3.6 V` abs max; faithful to Yahboom `VER:3.0` reference schematic) | **Datasheet-verified** (`stm32f103中文资料.pdf` Table 5 p. 21, Tables 7–8 p. 31; `超声波测距模块_HC-SR04_ 用户手册.pdf` p. 2) | [EMC & Cross-Domain Analysis](#emc--cross-domain-analysis) |
| **WARNING** | **`5V`-powered Right Hall Encoder (`M1.5/M1.6` → `M1B/M1A`) and `HS0038B` IR (`U3.1` via `R8 = 1 kΩ`) feed non-`FT` `3.3V` ADC pins `PA6/PA7` and `PA4`**, whereas Left Encoder (`M2A/M2B` on `PB6/PB7`) uses `FT` `5V`-tolerant pins (faithful to Yahboom `VER:3.0`) | **Datasheet-verified** (`stm32f103中文资料.pdf` Table 5 pp. 21, 24, Table 8 Note 3 p. 31; `GB37 带测速码盘.pdf` pp. 1, 3) | [EMC & Cross-Domain Analysis](#emc--cross-domain-analysis) |
| **WARNING** | **`TB6612FNG` module (`U4`) logic `VCC` (`pin 2`) and `STBY` (`pin 13`) are powered from `5V` while driven by `3.3V` STM32 GPIOs**, creating a `200 mV` worst-case `VIH(min)` margin shortfall (`0.7 × 5.0 V = 3.50 V > 3.30 V`, though `TB6612FNG` supports `VCC = 2.7–5.5 V`; faithful to Yahboom `VER:3.0`) | **Datasheet-verified** (`TB6612FNG.pdf` pp. 3, 5; `TB6612FNG驱动模块.pdf` p. 6) | [Signal Analysis Review](#signal-analysis-review) |
| **WARNING** | **High-side NMOS UVLO switch `Q2` (`SI2306`) and direct `USB_VBUS` polyfuse `F0` lack reverse-blocking / diode-OR isolation**: `J0` USB `5V` back-feeds `U1.VOUT` through `Q2`'s body diode (`S=5V → D=5V_FUSED → F1`), and simultaneous battery + USB operation ties `USB_VBUS` to `U1`'s regulated `5V` rail (faithful to Yahboom `VER:3.0`) | **Raw-file verified** (`STM32 3.0(YB-BST01)（20190622后）.pdf` blocks `1A–2A`, `1B`; `yb-bst01.kicad_sch`) | [Power Tree](#power-tree) |
| **WARNING** | **`U1` (`LM78M05` TO-252-2) linear drop `(12.6 V − 5.0 V) × I_5V` thermal dissipation (`0.80–1.10 W` typical active; up to `3.80 W` at `F1` `0.5 A` hold limit) with `4` GND thermal vias (`TV-001`) and no dedicated ceramic cap directly on `5V_REG` (`DC-002`)** | **Analyzer-derived** (`pcb.json` `TV-001`, `emc.json` `DC-002`) + **Inference-only** (`TO-252` `Rθ_JA`) | [Power & Thermal Analysis](#power--thermal-analysis) |
| **WARNING** | **2-layer PCB & DFM minor items**: `USB_DM` transitions `F.Cu → B.Cu → F.Cu` via `2` vias without an adjacent `<2 mm` `GND` return stitching via (`DP-003`/`RP-001`); front IR receiver `U3` sits `0.57 mm` from front board edge by optical alignment intent (`PM-002`); `Y1`/`C9` courtyards touch by `0.029 mm²` (`PM-001`); `J0` lacks dedicated USB ESD TVS (`UC-001`/`UC-002`); `0` SMT fiducials on `F.Cu` (`FD-001`) | **Analyzer-derived** + **Raw-file verified** (`pcb.json`, `emc.json`, `schematic.json`) | [PCB Layout Analysis](#pcb-layout-analysis) |

---

## Component Summary

### Inventory & Statistics (`Raw-file verified` + `Analyzer-derived`)

| Category | Count | Reference Designators | Notes |
|----------|------:|-----------------------|-------|
| ICs & Plug-in Core/Sensor/Driver Modules (`U`) | 8 | `U0..U7` | `U0` (`CH340G`), `U1` (`LM78M05`), `U2` (`LM321`), `U3` (`HS0038B`), `U4` (`TB6612FNG` module socket), `U5` (`GY-521 MPU6050` socket), `U6` (`STM32F103C8T6` BluePill socket), `U7` (`AMS1117-3.3`) |
| MOSFETs & Programmable Shunt Reference (`Q`) | 3 | `Q1..Q3` | `Q1`, `Q2` (`SI2306` SOT-23 NMOS); `Q3` (`TL431DBZ` SOT-23 `2.5 V` shunt reference) |
| Power/Signal Diodes (`D`) | 3 | `D0, D3, D5` | `D0` (`SS34` SMA), `D3` (`M7` SMA), `D5` (`SS14` SMA) |
| Indicator LEDs (`D`) | 3 | `D1, D2, D4` | `D1` (`VM` Red 0603), `D2` (`5V` Red 0603), `D4` (`UART TX` Yellow 0603) |
| Resettable PPTC Polyfuses (`F`) | 2 | `F0..F1` | `MF-NSMF050` (`500 mA` hold, 1206) |
| Mechanical Power Switch (`S`) | 1 | `S1` | `9×9 mm` 6-pin THT latching DPDT push switch |
| Quartz Crystal (`Y`) | 1 | `Y1` | `12.000 MHz` HC-49S THT crystal for `U0 CH340G` |
| External & Expansion Connectors (`J`, `M`) | 10 | `J0..J7, M1..M2` | `J0` (Micro-USB), `J1` (`DC-005`), `J2` (`JST-XH-2P`), `J3` (`HC-SR04` `1×4`), `J4` (`BT` `1×4`), `J5/J6` (`1×20` expansion), `J7` (`2×4` `5V/GND`), `M1/M2` (`JST-PH-6P` motors) |
| Resistors (`R`) | 12 | `R0..R11` | `8× 10K`, `1× 1M`, `1× 3.9K`, `1× 3.3K`, `1× 1K` (all 0603 1%) |
| Capacitors (`C`) | 16 | `C1..C16` | `3× 330µF/16V`, `2× 470µF/10V` (`6.3×7.7 mm` SMD electrolytic), `1× 1µF`, `8× 100nF`, `2× 30pF` (0603 MLCC); note original schematic has no `C0` |
| **Total Electrical Components** | **59** | **`59` RefDes (`37` unique MPNs)** | **`0` DNP parts, `262` total electrical pins** |
| Board-Only Mechanical Mounting Holes (`H`) | 4 | `H1..H4` | `4× Ø3.2 mm` NPTH M3 mounting holes (`Ø6.0 mm` courtyard clearance) at `(56, 66)`, `(144, 66)`, `(56, 134)`, `(144, 134) mm` |
| **Total PCB Footprints** | **63** | **`44` SMD + `15` THT + `4` NPTH** | **100% front-side (`F.Cu`) placement (`0` back-side parts)** |

- **Schematic & Netlist Stats:** `1` root sheet (`A1`), `77` total nets (`64` named nets + `13` explicit single-pin `no_connect` nets), `259` wire segments, `13` `no_connect` flags, `10` power/flag symbols (`5× PWR_FLAG` + `5` rail ports).
- **Sourcing Audit (`Analyzer-derived`, neutral):** `59 / 59` electrical components (`100.0%` across all `37` deduplicated BOM lines) specify complete manufacturer names, MPNs, and catalog part attributes (`SS-003` info pass; `missing_mpn: []`).

---

## Power Tree

> **Schematic Ground-Truth Clarification (`Raw-file verified` against `STM32 3.0(YB-BST01)（20190622后）.pdf` & `yb-bst01.kicad_sch`):**
> - **`D0` (`SS34`, `40 V / 3 A` SMA Schottky)** is wired as a reverse-polarity clamp across the `3S` battery input (`pin 2 Anode = BATT_NEG`, `pin 1 Cathode = BATT_POS`), paired with **`Q1` (`SI2306` SOT-23 NMOS)** in the **low-side battery return** (`pin 3 Drain = BATT_NEG`, `pin 2 Source = GND`, `pin 1 Gate = Q1_G` pulled to `VM` via `R0 = 10 kΩ`).
> - **`F0` (`MF-NSMF050`, `0.5 A` 1206 PPTC)** protects **`J0` Micro-USB `USB_VBUS` (`pin 1`) → `5V` (`pin 2`)** directly (no series Schottky diode on `USB_VBUS`), while **`F1` (`MF-NSMF050`, `0.5 A` 1206 PPTC)** sits in series between **`U1` (`LM78M05`) `5V_REG`** and **`Q2` (`SI2306`) `5V_FUSED` → `5V`**.

```text
[J1 DC-005 5.5x2.1mm] ──┬── BATT_POS (3S Li-ion: 11.1V nom / 12.6V full / 9.0V cutoff)
[J2 JST-XH 2P Pack  ] ──┤     │
                        │   [D0 SS34] (Reverse clamp: A=BATT_NEG, K=BATT_POS)
                        │     │
                        │   [S1 SW_9x9x9 DPDT] (Pins 2,5 -> Pins 3,4; dual contacts in parallel)
                        │     │
                        │     ▼
                        │    VM ═══════╦══ [C1 330µF/16V] + [R1 10kΩ → D1 Red LED]
                        │              ╠══ [U4 TB6612FNG Pin 1 (VM)] ──► M1 (BO2/BO1) & M2 (AO1/AO2) 12V GB37-520 Motors
                        │              ╠══ [R10 10kΩ / R11 3.3kΩ + C16 100nF] ──► PA0 (U6.25 Battery Voltage ADC: 3.126V @ 12.6V)
                        │              ╠══ [D3 M7] ──► UVLO_VM (+ [C4 330µF/16V]) ──► [R5 10kΩ / R6 3.9kΩ + C6 100nF] ──► UVLO_INP (U2.1 IN+)
                        │              ╠══ [R3 10kΩ + Q3 TL431DBZ (2.495V) + C5 100nF] ──► UVLO_VREF (U2.3 IN-)
                        │              ╠══ [U2 LM321 (VCC=VM, V-=GND)] + [R7 10kΩ pull-up to VM] + [R4 1MΩ hyst] ──► ON (Q2 Gate)
                        │              ╚══ [U1 LM78M05 (TO-252-2)] (vref_source: fixed_suffix, Vout = 5.0V)
                        │                    │ 5V_REG
                        │                  [F1 MF-NSMF050 0.5A PPTC]
                        │                    │ 5V_FUSED
                        │                  [Q2 SI2306 NMOS] (D=5V_FUSED, S=5V, G=ON; active when VM ≳ 9.3–9.6V)
                        │                    │
[J0 Micro-USB VBUS] ────┼──► [F0 0.5A PPTC] ─┴──► 5V ═══════╦══ [C2 330µF/16V] + [C13 470µF/10V] + [C3 100nF] + [R2 10kΩ → D2 Red LED]
                        │                                   ╠══ [U0 CH340G VCC (Pin 16)] (+ [C7 1µF, C8 100nF]; Pin 4 V3 -> [C9 100nF])
                        │                                   ╠══ [U4 TB6612FNG VCC (Pin 2) & STBY (Pin 13)]
                        │                                   ╠══ [U5 GY-521 MPU6050 VCC (Pin 1)] (feeds module's onboard 3.3V LDO)
                        │                                   ╠══ [U3 HS0038B IR VCC (Pin 3)], [J3 HC-SR04 VCC (Pin 4)], [J4 BT VCC (Pin 1)]
                        │                                   ╠══ [M1.4 & M2.4 Hall Encoder VCC (5V)], [J7 2x4 Aux 5V/GND Header]
                        │                                   ╚══ [U7 AMS1117-3.3 (SOT-223-3)] (vref_source: fixed_suffix, Vout = 3.3V)
                        │                                         │
                        │                                         ▼
                        │                                       3.3V ══╦══ [C14 470µF/10V] + [C15 100nF]
                        │                                              ╚══ [U6 STM32F103C8T6 BluePill Pins 20, 38] + [J5.1, J6.3]
                        │
                        └── BATT_NEG ──► [Q1 SI2306 Low-Side NMOS] (D=BATT_NEG, S=GND, G=Q1_G via R0=10kΩ to VM) ──► GND
```

- **UVLO Trip-Point Verification (`Raw-file verified` + `Inference-only` for `M7` `Vf` & `TL431` `Vref`):**
  - `Q3` (`TL431`) clamps `UVLO_VREF = 2.495 V` (`~2.50 V`) at `U2.3 (IN-)`, biased at `I_K = (12.6 − 2.5) / 10 kΩ = 1.01 mA` (`0.65 mA` at `9.0 V`, safely above `TL431` `I_min = 0.4–1.0 mA` typ; note at `9.0 V` `I_K = 0.65 mA` sits near the `1.0 mA` worst-case spec limit of standard `TL431` grades, though typical `TL431DBZ` regulates cleanly above `0.4 mA`).
  - Neglecting `R4 = 1 MΩ` (`ON ≈ 0 V` prior to turn-on, pulling `UVLO_INP` down slightly via `1 MΩ || 3.9 kΩ = 3.885 kΩ`), rising turn-on requires `V(UVLO_VM) = 2.495 × (10 kΩ + 3.885 kΩ) / 3.885 kΩ = 8.92 V`. Adding `D3` (`M7`) light-load forward drop (`0.35–0.60 V` at `0.64 mA`, annotated on Yahboom's PDF as `"VM经M7二极管过后压降约0.3--0.4v"`), **rising turn-on occurs at `V_VM(on) ≈ 9.27–9.52 V` (`~3.09–3.17 V/cell`)**.
  - Once `ON` switches high (`≈ V_VM` via `R7 = 10 kΩ`), `R4 = 1 MΩ` injects `~6.8 µA` positive feedback into the `10 kΩ || 3.9 kΩ = 2.806 kΩ` node (`ΔV_INP ≈ 19 mV`, or **`ΔV_VM ≈ 68–90 mV` hysteresis**), placing **falling UVLO cutoff at `V_VM(off) ≈ 9.18–9.43 V` (`~3.06–3.14 V/cell`)**, aided by `C4 = 330 µF` + `D3` peak-hold filtering so brief motor-start battery sag spikes do not chatter `5V` logic reset.
- **High-Side NMOS `Q2` Topology Caveat (`Raw-file verified`):**
  - When `ON ≈ V_VM` (`9.3–12.6 V`) and `Q2` Source is `5.0 V`, `V_GS(Q2) = V_VM − 5.0 V = 4.3–7.6 V >> V_th`, turning `Q2` (`SI2306`, logic-level `R_DS(on) <= 38 mΩ` @ `V_GS = 2.5 V`) fully on.
  - However, `Q2`'s intrinsic body diode points from **Source (`pin 2 = 5V`) to Drain (`pin 3 = 5V_FUSED`)**. When `S1` is OFF (`VM = 0 V`) and `J0` Micro-USB supplies `5V` through `F0`, `Q2`'s body diode conducts backward into `F1 → 5V_REG → U1.VOUT` (`~4.3 V`), and if both `J0` USB and `3S` battery are active simultaneously, `USB_VBUS` and `U1`'s `5V` regulator share the `5V` rail without blocking diodes. Avoid connecting high-load `J7` accessories during simultaneous USB + `3S` battery operation.

---

## Analyzer Verification

### 1. Raw Schematic & PCB Component Count (`Raw-file verified`)

- **Raw `.kicad_sch` S-expression inspection:** `69` placed `(symbol (lib_id ...))` blocks total = **`59` electrical components** (`U0..U7`, `Q1..Q3`, `D0..D5`, `F0..F1`, `S1`, `Y1`, `J0..J7`, `M1..M2`, `R0..R11`, `C1..C16`) + **`10` `#PWR/#FLG` power-port/flag symbols** (`5× yb-bst01:PWR_FLAG`, `1× PWR_GND`, `1× PWR_BATT_POS`, `1× PWR_BATT_NEG`, `1× PWR_VM`, `1× PWR_5V`). Matches `schematic.json` `statistics.total_components = 59` (**`59 / 59` exact match**).
- **Raw `.kicad_pcb` S-expression inspection:** `63` placed `(footprint ...)` blocks = **`59` electrical footprints** + **`4` mechanical NPTH M3 mounting holes (`H1..H4`)**. Matches `pcb.json` `statistics.footprint_count = 63` and `gerber.json` `component_analysis.total_unique = 63` (**`63 / 63` exact match**).

### 2. Schematic ↔ PCB Pin-Net Parity (`Raw-file verified`)

Every single electrical pin across all `59` components (`262` pins total) was cross-checked programmatically between `schematic.json` (`nets[*].pins`) and `pcb.json` (`footprints[*].pad_nets`) and independently verified by `kicad-cli pcb drc --schematic-parity`:

- **Pin-Net Parity Result:** **`262 / 262` electrical pins matched (`100.0%`), `0` mismatches, `0` unrouted nets, `0` DRC schematic-parity errors.**

### 3. All-Component Pinout & Datasheet Cross-Verification (`59` Electrical RefDes + `H1..H4`)

Per the Evidence Basis Rules (`references/report-generation.md`), **"Verified (datasheet)"** is reserved strictly for parts cross-checked directly against local manufacturer PDFs in `~/Downloads/亚博智能 STM32平衡小车20210913/3.硬件资料/`. Parts whose standalone manufacturer PDF was not in the local archive are verified against Yahboom's official `STM32 3.0(YB-BST01)（20190622后）.pdf` schematic + raw KiCad physical pad coordinates and marked **"Unverified (no local IC PDF — raw schematic + JEDEC convention checked)"**.

| Ref | Value / MPN | Pins | Local PDF / Evidence Cited | Verification Status | Sch=PCB Match |
|-----|-------------|-----:|----------------------------|---------------------|---------------|
| `U0` | `CH340G` (`SOIC-16`) | 16 | `STM32 3.0(YB-BST01)（20190622后）.pdf` block `1C` (`1=GND, 2=TXD, 3=RXD, 4=V3, 5=UD+, 6=UD-, 7=XI, 8=XO, 13=DTR#, 16=VCC`; `9..12,14,15=NC`); no standalone WCH PDF on disk | Unverified (raw schematic + WCH SOIC-16 pinout convention checked; high confidence) | 16/16 Match |
| `U1` | `LM78M05` / `CJ78M05` (`TO-252-2`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=VIN[VM], 2=GND[tab], 3=VOUT[5V_REG]`) + `TO-252-2.kicad_mod` physical pad coords; no standalone 78M05 PDF on disk | Unverified (raw schematic + standard DPAK 78M05 `1=IN,2=GND,3=OUT` convention checked; high confidence) | 3/3 Match |
| `U2` | `LM321` (`SOT-23-5`) | 5 | `STM32 3.0(YB-BST01)...pdf` block `3A` (`1=IN+, 2=V-, 3=IN-, 4=OUT, 5=VCC`) + `SOT-23-5.kicad_mod`; no standalone TI LM321 PDF on disk | Unverified (raw schematic + standard TI DBV `1=+IN,2=V-,3=-IN,4=OUT,5=V+` convention checked; high confidence) | 5/5 Match |
| `U3` | `HS0038B` (`MOLD-3Pin`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `3A` (`1=DATA[IR_RAW], 2=GND, 3=VCC[5V]`); no standalone Vishay PDF on disk | Unverified (raw schematic + standard `HS0038B` `1=OUT,2=GND,3=VCC` convention checked; high confidence) | 3/3 Match |
| `U4` | `TB6612FNG_Module` (`2×8` socket) | 16 | `4.TB6612FNG/TB6612FNG.pdf` p. 2 (SSOP-24 pin table) + `TB6612FNG驱动模块.pdf` p. 6 Fig. 4 (`JP1/JP2` 16-pin breakout schematic) + `YB-BST01` PDF `2D` | **Verified (datasheet)** | 16/16 Match |
| `U5` | `MPU6050_GY521` (`1×8` socket) | 8 | `2.MPU6050/MPU6050.pdf` pp. 1, 3–4 (QFN-24 + GY-521 header `1=VCC, 2=GND, 3=SCL, 4=SDA, 5=XDA, 6=XCL, 7=AD0, 8=INT`) + `YB-BST01` PDF `1D` | **Verified (datasheet)** | 8/8 Match |
| `U6` | `STM32F103C8T6_BluePill` (`2×20` socket) | 40 | `1.STM32/STM32 C8T6.pdf` p. 1 + `stm32f103中文资料.pdf` Table 5 pp. 20–25 + `MPU6050.pdf` Fig. 5 p. 4 + `YB-BST01` PDF `3C–3D` (`1..40` DIP CCW) | **Verified (datasheet)** | 40/40 Match |
| `U7` | `AMS1117-3.3` (`SOT-223-3_TabPin2`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `4A` (`1=GND, 2=OUT 3.3V [pin+tab], 3=IN [5V]`) + `SOT-223-3_TabPin2.kicad_mod`; no standalone AMS1117 PDF on disk | Unverified (raw schematic + universal 1117 SOT-223 `1=GND,2/Tab=VOUT,3=VIN` convention checked; high confidence) | 3/3 Match |
| `Q1` | `SI2306` (`SOT-23`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=G[Q1_G], 2=S[GND], 3=D[BATT_NEG]`) + `SOT-23.kicad_mod` | Unverified (raw schematic + standard SOT-23 MOSFET `1=G,2=S,3=D` convention checked; see Ambiguity Audit) | 3/3 Match |
| `Q2` | `SI2306` (`SOT-23`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `2A` (`1=G[ON], 2=S[5V], 3=D[5V_FUSED]`) + `SOT-23.kicad_mod` | Unverified (raw schematic + standard SOT-23 MOSFET `1=G,2=S,3=D` convention checked; see Ambiguity Audit) | 3/3 Match |
| `Q3` | `TL431DBZ` (`SOT-23`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `3A` (`1=UVLO_VREF, 2=UVLO_VREF, 3=GND`) + `SOT-23.kicad_mod` | Unverified (pads `1` & `2` shorted to `UVLO_VREF`, `3=GND`; invariant across `TL431` vs `TL431R` — see Ambiguity Audit) | 3/3 Match |
| `D0` | `SS34` (`D_SMA`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=K[BATT_POS], 2=A[BATT_NEG]`) | Unverified (raw schematic + KiCad SMA polarity `1=K, 2=A` checked) | 2/2 Match |
| `D1` | `LED_Red` (`0603`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=K[GND], 2=A[D1_A]`) | Unverified (raw schematic + 0603 LED `1=K, 2=A` checked) | 2/2 Match |
| `D2` | `LED_Red` (`0603`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `2A` (`1=K[GND], 2=A[D2_A]`) | Unverified (raw schematic + 0603 LED `1=K, 2=A` checked) | 2/2 Match |
| `D3` | `M7` (`D_SMA`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `3A` (`1=K[UVLO_VM], 2=A[VM]`) | Unverified (raw schematic + SMA polarity `1=K, 2=A` checked) | 2/2 Match |
| `D4` | `LED_Yellow` (`0603`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1B` (`1=K[CH340_TX], 2=A[D4_A]`) | Unverified (raw schematic + 0603 LED `1=K, 2=A` checked) | 2/2 Match |
| `D5` | `SS14` (`D_SMA`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1C` (`1=K[CH340_TX], 2=A[PA10]`) | Unverified (raw schematic + SMA polarity `1=K, 2=A` checked) | 2/2 Match |
| `F0..F1` | `MF-NSMF050` (`1206` ×2) | 2 ea | `STM32 3.0(YB-BST01)...pdf` blocks `1B` (`F0: USB_VBUS↔5V`) & `2A` (`F1: 5V_REG↔5V_FUSED`) | Skipped (symmetric 2-pin non-polarized PPTC) | 4/4 Match |
| `S1` | `SW_9x9x9_DPDT` (`6P THT`) | 6 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`2,5=BATT_POS; 3,4=VM; 1,6=NC`) | Unverified (raw schematic + `9×9 mm` latching DPDT pitch/pinout checked) | 6/6 Match |
| `Y1` | `12MHz` (`HC-49S THT`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1C` (`1=XTAL_XO, 2=XTAL_XI`) | Skipped (symmetric 2-pin passive quartz crystal) | 2/2 Match |
| `J0` | `USB_B_Micro` (`105017-0001`) | 6 | `STM32 3.0(YB-BST01)...pdf` block `1B` (`1=VBUS, 2=D-, 3=D+, 4=ID[NC], 5=GND, 6=SHIELD[GND]`) | Unverified (raw schematic + USB 2.0 Micro-B standard pin order `1..5` checked) | 6/6 Match |
| `J1` | `DC-005_12.6V` (`BarrelJack`) | 3 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=BATT_POS[center], 2=BATT_NEG[sleeve], 3=BATT_NEG[shunt]`) | Unverified (raw schematic + standard center-positive `DC-005` checked) | 3/3 Match |
| `J2` | `CDS-2P` (`JST-XH-2P`) | 2 | `STM32 3.0(YB-BST01)...pdf` block `1A` (`1=POW[BATT_POS], 2=GND[BATT_NEG]`) | Unverified (raw schematic checked — verify physical battery harness polarity before plug-in!) | 2/2 Match |
| `J3` | `HC-SR04` (`1×4` socket) | 4 | `7.超声波模块/超声波测距模块_HC-SR04_ 用户手册.pdf` p. 2 + `YB-BST01` PDF `3B` (`1=GND, 2=ECHO, 3=TRIG, 4=5V`) | **Verified (datasheet)** | 4/4 Match |
| `J4` | `BT_UART` (`1×4` socket) | 4 | `3.蓝牙模块/蓝牙模块.pdf` pp. 1–2 (`VCC, GND, TXD→MCU_RX, RXD←MCU_TX`) + `YB-BST01` PDF `2B` (`1=5V, 2=GND, 3=BT_TX[PB11], 4=BT_RX[PB10]`) | **Verified (datasheet)** | 4/4 Match |
| `J5` | `CONN_01x20` (`Left 1×20`) | 20 | `STM32 3.0(YB-BST01)...pdf` block `2C–2D` (`J5.20..1` mirrors `U6.1..20`) | **Verified (datasheet)** (official schematic PDF) | 20/20 Match |
| `J6` | `CONN_01x20` (`Right 1×20`) | 20 | `STM32 3.0(YB-BST01)...pdf` block `3C–3D` (`J6.1..20` mirrors `U6.40..21`) | **Verified (datasheet)** (official schematic PDF) | 20/20 Match |
| `J7` | `CONN_02x04` (`2×4` header) | 8 | `STM32 3.0(YB-BST01)...pdf` block `3B` (`odd 1,3,5,7=5V; even 2,4,6,8=GND`) | **Verified (datasheet)** (official schematic PDF) | 8/8 Match |
| `M1` | `MOTOR_R_6P` (`JST-PH-6P`) | 6 | `6.GB37电机/GB37 带测速码盘.pdf` p. 3 (`1=M+, 2=M-, 3=GND, 4=5V, 5=ENC_B, 6=ENC_A`) + `YB-BST01` PDF `4C` (`BO2, BO1, GND, 5V, M1B, M1A`) | **Verified (datasheet)** | 6/6 Match |
| `M2` | `MOTOR_L_6P` (`JST-PH-6P`) | 6 | `6.GB37电机/GB37 带测速码盘.pdf` p. 3 (`1=M+, 2=M-, 3=GND, 4=5V, 5=ENC_B, 6=ENC_A`) + `YB-BST01` PDF `4C` (`AO1, AO2, GND, 5V, M2B, M2A`) | **Verified (datasheet)** | 6/6 Match |
| `R0..R11` | `10K`×8, `1M`, `3.9K`, `1K`, `3.3K` (`0603`) | 2 ea | All 12 values and net connections cross-checked 1-by-1 against `STM32 3.0(YB-BST01)...pdf` | Skipped (symmetric 2-pin passives; values 100% raw-schematic verified) | 24/24 Match |
| `C1, C2, C4, C13, C14` | `330µF/16V`×3, `470µF/10V`×2 (`6.3×7.7`) | 2 ea | Polarity verified: `Pin 1 (+)` on `VM`/`5V`/`UVLO_VM`/`3.3V`, `Pin 2 (-)` on `GND` per `YB-BST01` PDF | **Raw-file verified** (polarized SMD electrolytic anode/cathode orientation confirmed) | 10/10 Match |
| `C3, C5..C12, C15, C16` | `1µF`×1, `100nF`×8, `30pF`×2 (`0603`) | 2 ea | All 11 MLCC values and nets cross-checked against `STM32 3.0(YB-BST01)...pdf` | Skipped (symmetric 2-pin non-polarized MLCCs; values 100% raw-schematic verified) | 22/22 Match |
| `H1..H4` | `MountingHole_3.2mm_M3` (`NPTH`) | 0/1 | `SPEC.md` §1 `(±44.0, ±34.0) mm` (`88.0 × 68.0 mm` pitch) | Skipped (board-only mechanical NPTH standoffs) | Board-only |

### 4. SOT-23 / Power-Package Pinout Ambiguity & Physical Pad-Coordinate Audit (`Raw-file verified`)

| Ref | `lib_id` | Footprint (`footprints.pretty/`) | Specified MPN | Physical Pad Coordinates (`x, y` mm) & Net Mapping | Pinout Plausibility & Variant Risk Assessment |
|-----|----------|----------------------------------|---------------|----------------------------------------------------|-----------------------------------------------|
| `Q3` | `yb-bst01:TL431` | `SOT-23` (JEDEC TO-236AB) | `TL431DBZR` | `Pad 1 (-0.9375, -0.95) = UVLO_VREF`<br>`Pad 2 (-0.9375, +0.95) = UVLO_VREF`<br>`Pad 3 (+0.9375, 0.0) = GND` | **SAFE ACROSS `TL431` AND `TL431R` (`Raw-file verified`)**: Industry SOT-23 `TL431` parts split between standard TI `TL431DBZR` (`1=K, 2=REF, 3=A`) and mirror/"R-pinout" `TL431R`/`CJ431` (`1=REF, 2=K, 3=A`, as drawn on Yahboom's PDF `3A`). Because this circuit operates `Q3` as a `2.495 V` shunt diode (`REF` shorted directly to `K`), **both Pad 1 and Pad 2 are tied to `UVLO_VREF` and Pad 3 to `GND`**, making both `TL431DBZR` and `CJ431`/`TL431R` 100% drop-in compatible. **Caution:** Do **not** substitute `TL432` (`1=K, 2=A, 3=REF`), which swaps Anode onto Pad 2. |
| `Q1`, `Q2` | `yb-bst01:NMOS` | `SOT-23` (JEDEC TO-236AB) | `SI2306DDS-T1-GE3` | `Pad 1 (-0.9375, -0.95) = Gate` (`Q1_G` / `ON`)<br>`Pad 2 (-0.9375, +0.95) = Source` (`GND` / `5V`)<br>`Pad 3 (+0.9375, 0.0) = Drain` (`BATT_NEG` / `5V_FUSED`) | **Matches dominant convention (`1=G, 2=S, 3=D`)**: Vishay `SI2306DDS` and common Asian second-sources (`CJ2306`, `AO3400A`) uniformly follow JEDEC SOT-23 MOSFET `1=G, 2=S, 3=D`. |
| `U1` | `yb-bst01:LM78M05` | `TO-252-2` (DPAK) | `LM78M05CDT-TR` | `Pad 1 (-5.04, -2.28) = VM` (`VIN`)<br>`Pad 2 (+1.26, 0.0 tab) = GND`<br>`Pad 3 (-5.04, +2.28) = 5V_REG` (`VOUT`) | **Matches standard `78M05` DPAK (`1=IN, 2/Tab=GND, 3=OUT`)**: Verified against `STM32 3.0(YB-BST01)...pdf` `1A` (`CJ78M05` / `LM78M05CDT`). Do not confuse with `LM1117` DPAK (`1=GND, 2=OUT, 3=IN`). |
| `U7` | `yb-bst01:AMS1117-3.3` | `SOT-223-3_TabPin2` | `AMS1117-3.3` | `Pad 1 (-3.15, -2.3) = GND`<br>`Pad 2 (-3.15, 0.0) & (+3.15, 0.0 tab) = 3.3V`<br>`Pad 3 (-3.15, +2.3) = 5V` (`VIN`) | **Matches universal `1117` SOT-223 (`1=GND, 2/Tab=VOUT, 3=VIN`)**: Both pin 2 and heatsink tab are bound to `3.3V`. |
| `U2` | `yb-bst01:LM321` | `SOT-23-5` (MO-178AA) | `LM321MFX/NOPB` | `1=UVLO_INP (IN+)`, `2=GND (V-)`, `3=UVLO_VREF (IN-)`, `4=ON (OUT)`, `5=VM (V+)` | **Matches TI `LM321` standard `+ - V- OUT V+` (`1=+IN, 2=V-, 3=-IN, 4=OUT, 5=V+`)**: Caution during sourcing — do not substitute "Pin-1 OUT" op-amps (`MCP6001` / `LMV321IDCK` variants with different pin orders) without checking `1=IN+, 3=IN-, 4=OUT`. |

### 5. Connector Pinout Quick-Reference Tables (`Raw-file verified` + `Datasheet-verified`)

#### Primary Power, USB, Sensor & Motor Connectors (`J0, J1, J2, J3, J4, J7, M1, M2`)

| Connector | Footprint & Location | Pin 1 | Pin 2 | Pin 3 | Pin 4 | Pin 5 | Pin 6 / 7 / 8 |
|-----------|----------------------|-------|-------|-------|-------|-------|---------------|
| **`J0`** (`USB_B_Micro`) | Molex `105017-0001` `(55.6, 118.0)` (`-X_kicad` / `+X_mcad` Port rear) | `USB_VBUS` (`→ F0 → 5V`) | `USB_DM` (`U0.6`) | `USB_DP` (`U0.5`) | `NC` (`ID`) | `GND` | `6 (SHIELD) = GND` |
| **`J1`** (`DC-005_12.6V`) | Horizontal `5.5×2.1 mm` barrel `(129.0, 123.3)` rear `+Y` | `BATT_POS` (center `+`) | `BATT_NEG` (sleeve `-`) | `BATT_NEG` (shunt) | — | — | — |
| **`J2`** (`CDS-2P`) | Horizontal `JST-XH-2P` `(116.0, 127.5)` rear `+Y` | `BATT_POS` (`POW`) | `BATT_NEG` (`GND`) | — | — | — | — |
| **`J3`** (`HC-SR04`) | `1×4P` `2.54 mm` female socket `(96.19, 65.5)` front `-Y` center (`Y_mcad = -34.50`) | `GND` | `ECHO` (`U6.34 PB1`) | `TRIG` (`U6.33 PB0`) | `5V` (`VCC`) | — | — |
| **`J4`** (`BT_UART`) | `1×4P` `2.54 mm` female socket `(96.19, 133.5)` rear `+Y` center (`Y_mcad = +33.50`) | `5V` (`VCC`) | `GND` | `BT_TX` (`→ U6.36 PB11 / USART3_RX`) | `BT_RX` (`← U6.35 PB10 / USART3_TX`) | — | — |
| **`J7`** (`CONN_02x04`) | `2×4P` `2.54 mm` male header `(63.5, 68.5)` front-Port (`-X_kicad` / `+X_mcad`) | `5V` | `GND` | `5V` | `GND` | `5V` | `6=GND, 7=5V, 8=GND` |
| **`M1`** (`MOTOR_R_6P`) | Vertical `JST-PH-6P` `2.0 mm` `(143.0, 81.0)` (`+X_kicad` / `-X_mcad` Starboard) | `M1_P` (`U4.6 BO2`) | `M1_N` (`U4.7 BO1`) | `GND` (Enc `-`) | `5V` (Enc `+5V`) | `M1B` (`U6.32 PA7 / TIM3_CH2`) | `6 = M1A` (`U6.31 PA6 / TIM3_CH1`) |
| **`M2`** (`MOTOR_L_6P`) | Vertical `JST-PH-6P` `2.0 mm` `(143.0, 103.0)` (`+X_kicad` / `-X_mcad` Starboard) | `M2_P` (`U4.4 AO1`) | `M2_N` (`U4.5 AO2`) | `GND` (Enc `-`) | `5V` (Enc `+5V`) | `M2B` (`U6.15 PB7 / TIM4_CH2`) | `6 = M2A` (`U6.14 PB6 / TIM4_CH1`) |

> **Motor Polarity Note (`Datasheet-verified` against `STM32 3.0(YB-BST01)...pdf` block `4C` & `GB37 带测速码盘.pdf` p. 3):** Right motor `M1` maps `Pin 1 (M+) → BO2 (U4.6)` and `Pin 2 (M-) → BO1 (U4.7)` (inverted relative to Left motor `M2`, which maps `Pin 1 (M+) → AO1 (U4.4)` and `Pin 2 (M-) → AO2 (U4.5)`) because `M1` and `M2` are mounted coaxially back-to-back along `±X`, compensating mechanical counter-rotation in hardware.

#### BluePill Core Socket `U6` (`2×20`) & Flanking Expansion Headers `J5` / `J6` (`1×20` Mirror Mapping)

`J5` (rotated `180°` at `X = 89.84 mm`) physically aligns `J5.20..1` row-for-row beside `U6.1..20`, while `J6` (at `X = 110.16 mm`) physically aligns `J6.1..20` row-for-row beside `U6.40..21`:

| Left Row (`Top→Bottom`) | `J5` Pin | `U6` Pin | STM32 Pin | Board Net / Function | Right Row (`Top→Bottom`) | `U6` Pin | `J6` Pin | STM32 Pin | Board Net / Function |
|-------------------------|---------:|---------:|-----------|----------------------|--------------------------|---------:|---------:|-----------|----------------------|
| Row 1 (`Y=75.87`) | `J5.20` | `U6.1` | `PB12` (`FT`) | `BIN2` (`U4.11`) | Row 1 (`Y=75.87`) | `U6.40` | `J6.1` | `GND` | `GND` |
| Row 2 | `J5.19` | `U6.2` | `PB13` (`FT`) | `BIN1` (`U4.12`) | Row 2 | `U6.39` | `J6.2` | `GND` | `GND` |
| Row 3 | `J5.18` | `U6.3` | `PB14` (`FT`) | `AIN1` (`U4.14`) | Row 3 | `U6.38` | `J6.3` | `3V3` | `3.3V` |
| Row 4 | `J5.17` | `U6.4` | `PB15` (`FT`) | `AIN2` (`U4.15`) | Row 4 | `U6.37` | `J6.4` | `NRST` | `RES` (`C10` DTR reset) |
| Row 5 | `J5.16` | `U6.5` | `PA8` (`FT`) | `PA8` (expansion) | Row 5 | `U6.36` | `J6.5` | `PB11` (`FT`) | `BT_TX` (`J4.3`, `USART3_RX`) |
| Row 6 | `J5.15` | `U6.6` | `PA9` (`FT`) | `PA9` (`U0.3 RXD`, `USART1_TX`) | Row 6 | `U6.35` | `J6.6` | `PB10` (`FT`) | `BT_RX` (`J4.4`, `USART3_TX`) |
| Row 7 | `J5.14` | `U6.7` | `PA10` (`FT`) | `PA10` (`D5.2`, `USART1_RX`) | Row 7 | `U6.34` | `J6.7` | `PB1` (non-FT) | `ECHO` (`J3.2 HC-SR04`) |
| Row 8 | `J5.13` | `U6.8` | `PA11` (`FT`) | `PA11` (expansion) | Row 8 | `U6.33` | `J6.8` | `PB0` (non-FT) | `TRIG` (`J3.3 HC-SR04`) |
| Row 9 | `J5.12` | `U6.9` | `PA12` (`FT`) | `PA12` (expansion) | Row 9 | `U6.32` | `J6.9` | `PA7` (non-FT) | `M1B` (`M1.5`, `TIM3_CH2`) |
| Row 10 | `J5.11` | `U6.10` | `PA15` (`FT`) | `PA15` (expansion) | Row 10 | `U6.31` | `J6.10` | `PA6` (non-FT) | `M1A` (`M1.6`, `TIM3_CH1`) |
| Row 11 | `J5.10` | `U6.11` | `PB3` (`FT`) | `PB3` (expansion) | Row 11 | `U6.30` | `J6.11` | `PA5` (non-FT) | `PA5` (expansion) |
| Row 12 | `J5.9` | `U6.12` | `PB4` (`FT`) | `PB4` (expansion) | Row 12 | `U6.29` | `J6.12` | `PA4` (non-FT) | `PA4` (`R8.1 ← U3 IR`) |
| Row 13 | `J5.8` | `U6.13` | `PB5` (non-FT) | `PB5` (expansion) | Row 13 | `U6.28` | `J6.13` | `PA3` (non-FT) | `PWMB` (`U4.10`, `TIM2_CH4`) |
| Row 14 | `J5.7` | `U6.14` | `PB6` (`FT`) | `M2A` (`M2.6`, `TIM4_CH1`) | Row 14 | `U6.27` | `J6.14` | `PA2` (non-FT) | `PWMA` (`U4.16`, `TIM2_CH3`) |
| Row 15 | `J5.6` | `U6.15` | `PB7` (`FT`) | `M2B` (`M2.5`, `TIM4_CH2`) | Row 15 | `U6.26` | `J6.15` | `PA1` (non-FT) | `PA1` (expansion) |
| Row 16 | `J5.5` | `U6.16` | `PB8` (`FT`) | `SCL` (`U5.3`, `I2C1_SCL` remap) | Row 16 | `U6.25` | `J6.16` | `PA0` (non-FT) | `PA0` (`R10/R11/C16` `VM` ADC) |
| Row 17 | `J5.4` | `U6.17` | `PB9` (`FT`) | `SDA` (`U5.4`, `I2C1_SDA` remap) | Row 17 | `U6.24` | `J6.17` | `PC15` (non-FT) | `PC15` (expansion) |
| Row 18 | `J5.3` | `U6.18` | `5V_BP` | `U6_5V` (isolated to `J5.3` only) | Row 18 | `U6.23` | `J6.18` | `PC14` (non-FT) | `PC14` (expansion) |
| Row 19 | `J5.2` | `U6.19` | `GND` | `GND` | Row 19 | `U6.22` | `J6.19` | `PC13` (non-FT) | `PC13` (expansion) |
| Row 20 (`Y=124.13`) | `J5.1` | `U6.20` | `3V3` | `3.3V` | Row 20 (`Y=124.13`) | `U6.21` | `J6.20` | `VBAT` | `VBAT` (`J6.20` only) |

> **Positive Architecture Detail (`Raw-file verified`):** Notice `U6.18 (5V_BP)` is intentionally routed **only** to `J5.3` (`U6_5V`) and **not** tied to the carrier `5V` rail, while carrier `3.3V` (`U7 AMS1117-3.3`) feeds `U6.20` and `U6.38` directly — preventing regulator contention with the BluePill's tiny onboard `RT9193-33` LDO!

---

## Signal Analysis Review

1. **Battery Voltage ADC Divider & Anti-Aliasing Filter (`R10 / R11 / C16` → `PA0`, `Datasheet-verified` + `Raw-file verified`):**
   - `R10 = 10 kΩ` (`VM → PA0`) and `R11 = 3.3 kΩ` (`PA0 → GND`) give ratio `3.3 / (10.0 + 3.3) = 0.248120` (`schematic.json` `VD-DET: 0.24812`).
   - At `3S` full charge (`12.60 V`), `V_PA0 = 12.60 × 0.248120 = 3.1263 V` (matching the annotation `"12.6v(R11/R10+R11)=3.126v"` printed on Yahboom's schematic `4B`), leaving `174 mV` headroom below `V_REF+ = 3.30 V` (`ADC` code `≈ 3880 / 4095`) and safe against `PA0` `VIN_max = 3.6 V` up to `VM = 14.51 V`.
   - `C16 = 100 nF` across `R11` forms a low-pass anti-aliasing filter with `R_eq = 10 kΩ || 3.3 kΩ = 2.481 kΩ`, yielding `f_c = 1 / (2π × 2481 Ω × 100 nF) = 641.5 Hz`, which attenuates `10–20 kHz` `TB6612FNG` PWM ripple (`> 24 dB` at `10 kHz`) and provides low-impedance charge reservoir for `STM32` `ADC1_IN0` sampling capacitor (`C_ADC ≈ 8 pF`).
2. **USB-UART & ISP Reset Circuit (`U0 CH340G` + `Y1 12 MHz` + `D5/D4/R9/C10`, `Raw-file verified` + `Inference-only`):**
   - **Crystal Load Capacitance (`XL-DET`):** `Y1 = 12.000 MHz` with `C11 = 30 pF` (`XTAL_XO`) and `C12 = 30 pF` (`XTAL_XI`, `C0G` dielectric). Assuming `C_stray ≈ 3 pF`, `C_L = (30 × 30)/(30 + 30) + 3 = 18.0 pF`, matching standard `18–20 pF` `HC-49S` `12 MHz` crystals and `CH340G`'s `15–30 pF` oscillator spec.
   - **Internal `3.3V` Decoupling (`U0.4 V3`):** Because `U0.16 (VCC)` runs at `5.0 V`, `U0.4 (V3)` is properly decoupled to `GND` via `C9 = 100 nF` (required for `CH340G` USB 3.3 V PHY transceiver operation when `VCC = 5 V`).
   - **UART `TXD` Schottky Diode Isolation (`D5 SS14`):** `U0.2 (TXD)` connects to `D5` cathode (`pin 1`) with `D5` anode (`pin 2`) on `PA10` (`USART1_RX`, `FT`). When `U0` drives LOW (`0 V`), `D5` forward-conducts (`Vf ≈ 0.25–0.32 V` at `< 0.1 mA`), pulling `PA10` below `STM32` `VIL_max` (`0.35 × 3.3 V = 1.15 V`); when `U0` is HIGH (`5 V`) or USB is unplugged, `D5` blocks `5 V` back-powering into `PA10`. **Firmware note:** STM32 firmware **must** configure `PA10` with internal pull-up enabled (`GPIO_Mode_IPU`, `~40 kΩ` to `3.3 V`) so `PA10` returns cleanly to `3.3 V` when `D5` turns off.
   - **ISP Reset (`C10 = 100 nF`):** `U0.13 (DTR#)` AC-couples to `RES` (`U6.37 NRST`) via `C10 = 100 nF` (`τ ≈ 40 kΩ × 200 nF ≈ 8 ms` negative reset pulse when `DTR#` asserts low). Note `U0.14 (RTS#)` is `NC` — entering STM32 ROM UART ISP requires setting the `BOOT0 = 1` jumper on the `U6` BluePill module prior to triggering `DTR#` reset (or programming via the BluePill's 4-pin `SWD` header).
3. **IR Receiver (`U3 HS0038B` + `R8 = 1 kΩ` → `PA4`, `Raw-file verified`):**
   - `U3` demodulates `38 kHz` NEC IR frames onto `IR_RAW` through `R8 = 1 kΩ` protection resistor into `U6.29 (PA4)`.
4. **Dual Brushed DC Motor H-Bridge (`U4 TB6612FNG` Module, `Datasheet-verified`):**
   - Per `TB6612FNG.pdf` (pp. 2–5) and `TB6612FNG驱动模块.pdf` (p. 6), `U4` drives `M2` (Left, Channel A: `PWMA = PA2 / TIM2_CH3`, `AIN1 = PB14`, `AIN2 = PB15` → `AO1/AO2`) and `M1` (Right, Channel B: `PWMB = PA3 / TIM2_CH4`, `BIN1 = PB13`, `BIN2 = PB12` → `BO2/BO1`).
   - All control inputs integrate `200 kΩ` internal pull-downs (`TB6612FNG.pdf` p. 2), ensuring motors default safely to `OFF / Stop` while STM32 GPIOs are Hi-Z during reset.
   - **`VIH` Margin Warning (`Datasheet-verified`):** `U4.2 (VCC)` and `U4.13 (STBY)` are tied to `5V`. Per `TB6612FNG.pdf` p. 5, `VIH(min) = 0.7 × VCC = 3.50 V` at `VCC = 5.0 V`, whereas STM32 `3.3 V` outputs swing to `~3.30 V` (`-0.20 V` worst-case margin). While typical room-temperature switching (`~2.5 V`) works on all commercial Yahboom units, tying `U4.2` & `U4.13` to `3.3V` in a future `VER:3.1` spin is fully within `TB6612FNG`'s `VCC = 2.7–5.5 V` operating range (p. 3) and restores `+0.99 V` worst-case noise margin (`VIH(min) = 2.31 V`).
5. **6-Axis MEMS IMU (`U5 MPU6050` GY-521 on `PB8/PB9`, `Datasheet-verified`):**
   - Uses STM32 `I2C1` alternate-function remap (`AFIO_MAPR_I2C1_REMAP = 1`: `PB8 = SCL`, `PB9 = SDA`, both `FT` 5V-tolerant per `stm32f103中文资料.pdf` p. 24).
   - Per `2.MPU6050/MPU6050.pdf` (pp. 3–4, Fig. 4), the plug-in `GY-521` module steps `U5.1 (5V)` down to `3.3 V` via its onboard LDO, ties `AD0` low (`I2C` address `0x68`), and provides onboard `SCL/SDA` pull-up resistors (`10 kΩ` in Fig. 4 / `4.7 kΩ` on common GY-521 boards) to `3.3 V`.
6. **Indicator LED Current Audit (`LA-AUD`, `Raw-file verified`):**
   - `D1` (`VM` Red LED via `R1 = 10 kΩ`): `I_D1 = (12.6 − 1.9) / 10 kΩ = 1.07 mA` (full) to `0.71 mA` (`9.0 V`) — crisp modern 0603 red visibility with low battery drain.
   - `D2` (`5V` Red LED via `R2 = 10 kΩ`): `I_D2 = (5.0 − 1.9) / 10 kΩ = 0.31 mA` — low-glare power indicator.
   - `D4` (`CH340_TX` Yellow LED via `R9 = 10 kΩ` from `5V`): `I_D4 = (5.0 − 2.0) / 10 kΩ = 0.30 mA` when `TXD` pulses low — negligible loading on `U0.2`.
7. **Decoupling Summary (`DC-DET`, `Raw-file verified`):**

| Rail | Capacitor Inventory | Total Capacitance | Assessment |
|------|---------------------|------------------:|------------|
| `VM` (`11.1–12.6 V`) | `C1` (`330 µF / 16 V` electrolytic) + `U4` onboard `10 µF / 20 V + 100 nF` | `330.0 µF` (carrier) / `340.1 µF` (system) | Adequate bulk storage; `16 V` rating on `12.6 V` rail gives `21%` voltage margin (suggest `25 V` electrolytic in future revisions for `50%` derating). |
| `UVLO_VM` | `C4` (`330 µF / 16 V` electrolytic) | `330.0 µF` | Long RC hold-up (`τ = 330 µF × 13.9 kΩ = 4.59 s`) prevents false UVLO trips on transient motor current spikes. |
| `5V` | `C2` (`330 µF / 16 V`), `C13` (`470 µF / 10 V`), `C7` (`1 µF`), `C3` (`100 nF`), `C8` (`100 nF`) | `801.2 µF` | Heavy low-frequency bulk damping + local HF bypass at `U0` (`C7/C8`); add a `100 nF` cap directly at `U1.3 (5V_REG)` in future revisions. |
| `3.3V` | `C14` (`470 µF / 10 V`), `C15` (`100 nF`) + `U6` BluePill onboard `4× 100 nF + 10 µF` | `470.1 µF` (carrier) | Electrolytic ESR (`~0.16–0.3 Ω` on `EEE-FK1A471P`) satisfies `AMS1117-3.3` output ESR stability window (`0.1–22 Ω`). |
| `U0_V3` / `UVLO` / `PA0` | `C9` (`100 nF` on `U0_V3`), `C5` (`100 nF` on `UVLO_VREF`, `f_c = 159.2 Hz` with `R3`), `C6` (`100 nF` on `UVLO_INP`), `C16` (`100 nF` on `PA0`) | `4 × 100 nF` | Clean reference, comparator, and ADC noise filtering. |

---

## Power & Thermal Analysis

### Quantitative Linear Regulator & Motor Bridge Thermal Audit

`analyze_thermal.py` (`thermal.json`, score `82/100`) flagged **`TS-001` (`U7 AMS1117-3.3 Tj = 127 °C > 125 °C`)** using a worst-case heuristic `1.0 A` full-rated load (`(5.0 − 3.3) × 1.0 A = 1.70 W`), while **skipping `U1 LM78M05`** (`reason: "below_min_pdiss"`) because passive fuse `F1` and switch `Q2` sit between `U1`'s `5V_REG` output net and the `5V` loads. Using the actual datasheet load currents corrects both numbers:

| Device & Package | Operating Condition | Current (`I`) | Voltage Drop / `R_on` | Power (`P_diss`) | Effective `Rθ_JA` (`25 °C` amb) | Estimated `T_J` (`T_J,max`) | Evidence Basis & Verdict |
|------------------|---------------------|--------------:|----------------------:|-----------------:|--------------------------------:|----------------------------:|--------------------------|
| **`U7` (`AMS1117-3.3`)**<br>`SOT-223-3` | Typical active (`U6` STM32 @ `72 MHz` Flash + I/O) | `55 mA` (`51 mA` typ per `stm32f103中文资料.pdf` Table 18 p. 38) | `5.0 V − 3.3 V = 1.7 V` | **`0.094 W`** | `60 °C/W` (`SOT-223` surface copper) | **`30.6 °C`** (`125 °C`) | **Datasheet-verified load + Inference-only `Rθ_JA`**: `+94.4 °C` margin; **`TS-001` (`127 °C`) is a heuristic false positive**. |
| **`U7` (`AMS1117-3.3`)**<br>`SOT-223-3` | Max MCU internal load (`72 MHz` all peripherals max, Table 14 p. 34) | `70 mA` | `1.7 V` | **`0.119 W`** | `60 °C/W` | **`32.1 °C`** (`125 °C`) | Safe (`+92.9 °C` margin). Do not draw `> 500 mA` external `3.3V` load from `J5.1/J6.3`. |
| **`U1` (`LM78M05`)**<br>`TO-252-2` (`4` GND vias) | Typical active balancing (`U6` `55 mA` + `U7 Iq` `5 mA` + `J4` BT `15–30 mA` + `2×` Hall enc `16 mA` + `U5` `4 mA` + `J3` `5 mA` + `U3/U4/U0/LEDs` `15 mA`) @ `12.6 V` full 3S | `115 – 145 mA` | `12.6 V − 5.0 V = 7.6 V` | **`0.87 – 1.10 W`** | `~52 °C/W` (`TO-252` tab + `4× Ø0.3 mm` vias to `B.Cu` `GND`) | **`70.2 – 82.2 °C`** (`125 °C` op / `150 °C` abs) | **Inference-only (`U1` thermal)**: Noticeably warm in enclosed acrylic stack (`Z = 75.6..100 mm` air gap under Deck 2), **safe for normal operation**. |
| **`U1` (`LM78M05`)**<br>`TO-252-2` (`4` GND vias) | Worst-case auxiliary `J7` load up to `F1` (`MF-NSMF050`) `500 mA` continuous hold @ `12.6 V` | `500 mA` | `7.6 V` | **`3.80 W`** | `~52 °C/W` | **`> 150 °C` (Thermal Shutdown!)** | **WARNING**: `U1` internal thermal protection will throttle `5V` long before `F1` (`0.5 A` hold / `1.0 A` trip) opens! Limit continuous external `J7` `5V` loads to **`<= 100 mA`** when running on `3S` battery. |
| **`U4` (`TB6612FNG`)**<br>`SSOP-24` on breakout | `2× GB37-520` rated load (`4.8 W @ 12 V → 400 mA/ch`, `250 mA` no-load) | `2 × 0.40 A` | `R_on(U+L) = 0.5 Ω` typ (`TB6612FNG.pdf` p. 1) | **`0.160 W`** (`0.063 W` no-load) | `~110 °C/W` on breakout PCB (`TB6612FNG.pdf` p. 6) | **`42.6 °C`** (`150 °C` / `TSD = 175 °C`) | **Datasheet-verified**: Cool during normal balancing. Note `GB37` stall current (`6.5 A`, `GB37 带测速码盘.pdf` p. 2) exceeds `TB6612FNG` `1.2 A` ave / `3.2 A` peak rating — firmware **must** cut PWM when tilt exceeds fall-over angle (`±40°`). |

### Sleep Current & Inrush Audit (`Analyzer-derived` + `Raw-file verified`)

- **Quiescent / Standby Drain:** Because `S1` is a physical mechanical DPDT latching switch disconnecting `BATT_POS` from `VM`, **switched-off battery leakage is `0 µA`** (only `D0` reverse leakage `< 5 µA` if cell remains plugged in). With `S1` ON and motors idle, `schematic.json` estimates `5.70 mA` (`U7 AMS1117 Iq ≈ 5.0 mA`, `U1 Iq` + `D2/D4` LEDs), plus manual `VM` resistive paths (`R1/D1 ≈ 1.07 mA`, `R3/Q3 ≈ 1.01 mA`, `R5/R6 ≈ 0.87 mA`, `R10/R11 ≈ 0.95 mA`, `U1` actual `78M05` quiescent `~3–4 mA`), totaling **`~13 mA` idle board current** (`> 150 hours` on `2000 mAh` 3S `18650`, guarded by the `~9.2–9.4 V` hardware UVLO).
- **Power-On Inrush (`inrush_analysis`):** `C1` (`330 µF`) and `C4` (`330 µF`, via `D3 M7`) charge through `S1` + `Q1` + JST-XH wire harness resistance (`~0.15–0.3 Ω`). Downstream `5V` bulk capacitance (`C2 + C13 = 800 µF`) is naturally soft-started by `U1`'s internal current/SOA foldback (`~0.7–1.0 A`) plus `F1` (`MF-NSMF050` cold resistance `0.35–1.0 Ω`), which also bounds `U7`'s `3.3V` output charge into `C14` (`470 µF`) below `1.0 A` (dismissing the unconstrained `3.10 A / 0.5 ms` step-source heuristic in `inrush_analysis`).

---

## PCB Layout Analysis

### 1. Physical Geometry, Layer Stackup & Routing Summary (`Raw-file verified` + `Analyzer-derived`)

- **Outline & Mechanical Registration (`SPEC.md` §1):** `95.0 × 75.0 × 1.6 mm` (`X_kicad: 52.5..147.5 mm`, `Y_kicad: 62.5..137.5 mm` centered at `(100.0, 100.0) mm`), `8` `Edge.Cuts` primitives (`4` lines + `4` `R3.0 mm` corner arcs), `7,125.0 mm²` nominal area, `4 × Ø3.2 mm` M3 NPTH mounting holes (`H1..H4`) at `(±44.0, ±34.0) mm` (`88.0 × 68.0 mm` pitch — 100% locked to Deck 1 inner M3 standoffs). Under `SPEC.md` §1's right-handed 3D rigid isometry (`F.Cu` facing `+Z` upward, **`X_mcad = 100.0 - X_kicad`**, **`Y_mcad = Y_kicad - 100.0`**), `+X_kicad` maps to **`-X_mcad` (Vehicle Right / Starboard `M1`, `U4 TB6612FNG`, tandem `M1/M2` headers)**, `-X_kicad` maps to **`+X_mcad` (Vehicle Left / Port `M2`, `U5 MPU6050`, `J0/U0` USB-ISP)**, and front `J3` maps to `(0.0, -34.50) mm` (mating `HC-SR04` at `HCSR04_Y = -37.20 mm`) inside the `118`-part `195.00 × 89.05 × 133.00 mm` MCAD assembly (`0` B-rep overlaps).
- **2-Layer Stackup (`yb-bst01.kicad_pcb`):** `F.Cu` (`0.035 mm` / `1 oz` Cu) + `1.51 mm` FR-4 core (`ε_r = 4.5`, `tan δ = 0.02`) + `B.Cu` (`0.035 mm` / `1 oz` Cu) + `0.01 mm` top/bottom solder mask (`1.60 mm` total), front & back via tenting enabled.
- **Routing & Via Metrics:**
  - **`1,262` copper track segments** (`0` arcs), **`2,666.99 mm` total routed length** (`944` segments on `F.Cu`, `318` segments on `B.Cu`), **`0` unrouted nets (`100%` routing completion)**.
  - **Track widths used (`11` widths):** `1.00 mm` (`126` segs) & `0.96 mm` (`4` segs) on high-current battery/motor paths (`BATT_POS`, `BATT_NEG`, `VM`, `5V_REG`, `5V_FUSED`, `M1_P/N`, `M2_P/N`); `0.80 mm` (`134` segs) on `5V` and `3.3V` trunks; `0.50–0.60 mm` (`33` segs) on `USB_VBUS`/`UVLO_VM`; `0.30–0.48 mm` (`519` segs) on USB/crystal/pad-entry stubs; `0.25 mm` (`446` segs) on logic signals.
  - **`104` through-hole vias:** uniform `0.65 mm` pad diameter / `0.30 mm` drill (`0.175 mm` annular ring, exceeding IPC-2221 Class 2 `0.05 mm` and standard fab `0.13 mm` minimums), including `41` `GND` zone-stitching vias and `4` thermal vias under `U1` (`TO-252-2` pad 2).
- **Ground Copper Pours:**
  - `F.Cu` `GND` zone: filled (`is_filled: true`), `3,982.49 mm²` filled copper (`56.1%` of `7,100 mm²` rounded board / `57.1%` of `6,972.81 mm²` zone outline).
  - `B.Cu` `GND` zone: filled (`is_filled: true`), `5,164.38 mm²` filled copper (`74.2%` of board / `74.1%` of `6,972.81 mm²` zone outline).
  - Union-find over `GND` (`pcb.json` `connectivity_graph['GND']`): **`1` single contiguous island (`0` orphaned ground islands)**.

### 2. USB Differential Pair, Crystal & Bus Signal Integrity (`Analyzer-derived` + `Raw-file verified`)

| Signal / Pair | Routed Length(s) | Delta (`ΔL`) | Protocol Limit | Vias / Layers | Assessment |
|---------------|------------------|-------------:|----------------|---------------|------------|
| **USB 2.0 FS (`USB_DP` / `USB_DM`)** | `USB_DP = 7.374 mm`<br>`USB_DM = 8.223 mm` | **`0.849 mm`** (`~5.7 ps`) | `±25.0 mm` (USB 2.0 Full-Speed `12 Mbps`) | `USB_DP`: `0` vias (`F.Cu`)<br>`USB_DM`: `2` vias (`2.121 mm` `B.Cu` crossover) | **Excellent length matching (`3.4%` of budget)** and ultra-short `< 8.5 mm` stub length (`J0 → U0`). `USB_DM` uses a `2.12 mm` `B.Cu` hop (`DP-003` / `RP-001`) — benign at `12 Mbps` (`t_r ≥ 4 ns`, `λ/10 > 60 mm`), though adding a `GND` stitching via next to the `USB_DM` via pair is recommended if respinning. |
| **12 MHz Crystal (`XTAL_XI` / `XTAL_XO`)** | `XTAL_XI = 16.923 mm`<br>`XTAL_XO = 12.522 mm` | `4.401 mm` | Keep `< 25 mm`, `0` vias | `0` vias (`100% F.Cu`, `0.30 mm` width) | Clean single-layer routing adjacent to `U0` pins `7/8` with local `C11/C12` (`30 pF` C0G) return to `GND`. |
| **IMU I2C (`SCL` / `SDA`)** | `SCL = 33.901 mm`<br>`SDA = 33.853 mm` | **`0.048 mm`** | `400 kHz` Fast-Mode I2C (`C_bus ≈ 10 pF << 400 pF`) | `0` vias (`B.Cu` parallel pair between `U6` and `U5`) | Tightly length-matched `33.9 mm` direct route on `B.Cu`, isolated away from `U4`/`M1`/`M2` right-side motor power traces (satisfying `MPU6050.pdf` p. 4 EMI placement guidance!). |

### 3. Decoupling Capacitor Placement Distances (`Analyzer-derived`)

| Target IC / Socket | Local / Nearby Capacitor(s) | Center-to-Center Distance | Placement Verdict |
|--------------------|-----------------------------|--------------------------:|-------------------|
| `U0` (`CH340G` SOIC-16) | `C7` (`1 µF` `5V`), `C8` (`100 nF` `5V`), `C9` (`100 nF` `U0_V3`) | **`3.50 mm`**, **`3.52 mm`**, `8.51 mm` | Good (`VCC` caps right beside pin 16; `C9` within `8.5 mm` of pin 4). |
| `U7` (`AMS1117-3.3` SOT-223) | `C15` (`100 nF` `3.3V`), `C14` (`470 µF` `3.3V`) | **`4.20 mm`**, **`4.27 mm`** | Tight output decoupling at `U7` tab/pin 2. (`C13 470 µF` sits on shared `5V` bulk bank). |
| `U6` (`STM32` BluePill socket) | `C15` (`100 nF` `3.3V`), `C16` (`100 nF` `PA0`) + **onboard BluePill MLCCs** | `6.66 mm`, `7.28 mm` | Adequate; high-frequency `VDD`/`VDDA` `100 nF` caps reside `< 2 mm` from the `LQFP-48` die on the plug-in BluePill module. |
| `U2` (`LM321` UVLO) & `Q3` (`TL431`) | `C6` (`100 nF` `UVLO_INP`), `C5` (`100 nF` `UVLO_VREF`) | `7.42 mm`, `9.27 mm` (`4.0 mm` from `Q3`) | Good for quasi-DC comparator filtering. |
| `U4` (`TB6612FNG` module socket) | `C1` (`330 µF` `VM`), `C3` (`100 nF` `5V`) + **onboard breakout `10 µF + 2× 0.1 µF`** | `8.60 mm`, `9.81 mm` | Good (`C1` provides carrier bulk energy near `U4.1`, while breakout `C1/C2/C3` decouple the SSOP-24 die locally per `TB6612FNG驱动模块.pdf` p. 6). |
| `U5` (`GY-521 MPU6050` socket) | `C2` (`330 µF` `5V`) + **onboard GY-521 `C30/C31/C11/C16`** | `9.32 mm` | Good (local `100 nF + 10 nF` die caps reside on the plug-in GY-521 module per `MPU6050.pdf` Fig. 4 p. 4). |

### 4. Placement & Thermal Via Findings (`PM-001`, `PM-002`, `TV-001`)

- **`U1` Thermal Pad Vias (`TV-001`):** `U1` pad `2` (`GND` TO-252-2 tab) is connected through **`4` thermal vias (`Ø0.30 mm` drill)** into the `B.Cu` `GND` pour (analyzer generic QFN heuristic recommends `18`). Adequate for `0.87–1.10 W` normal balancing dissipation (`Tj ≈ 70–82 °C`), but adding `4–8` more `Ø0.30 mm` vias under the `6.4 × 5.8 mm` tab would reduce `Rθ_JA` by `~10–15 °C/W` if higher `J7` `5V` loads are expected.
- **Front Edge Clearance on `U3` (`PM-002`):** `U3` (`HS0038B` IR receiver at `(76.54, 67.2) mm`, `180°`) has its front epoxy dome `0.57 mm` inside the front `-Y` board edge (`Y = 62.5 mm`). **Intentional mechatronic placement:** aligns the IR lens flush with the front perimeter between Deck 1 and Deck 2 for unobstructed line-of-sight remote control (`0` native KiCad DRC copper-to-edge violations). Use V-score avoidance or mouse-bite tabs away from `X = 70..78 mm` if panelizing.
- **Courtyard Corner Touch `Y1` / `C9` (`PM-001`):** `Y1` (`[60.49..72.39, 125.67..131.33]`) and `C9` (`[58.02..60.98, 124.27..125.73]`) bounding boxes overlap by `0.49 × 0.06 mm = 0.029 mm²` (`< 1.0 mm²` error threshold; `0` native `kicad-cli pcb drc` courtyard violations because the actual `HC-49S` oval can clears `C9` `0603` pad by `> 1.5 mm`).

---

## EMC & Cross-Domain Analysis

### 1. Inherited Yahboom `VER:3.0` `5V ↔ 3.3V` Cross-Domain Traits (`Datasheet-verified`)

Cross-referencing every `5V`-interfaced signal on `U6` (`STM32F103C8T6`) against **`1.STM32/stm32f103中文资料.pdf` Table 5 (pp. 20–25) and Tables 7–8 (p. 31)** separates true `FT` (`5V`-tolerant, `VIN_max = 5.5 V`) pins from standard `3.3 V`-only pins (`VIN_max = VDD + 0.3 V = 3.6 V`, `|I_INJ(PIN)| <= 5 mA`):

| Signal Net | Source / Load (`5V` Domain) | STM32 Pin (`U6`) | STM32 `FT` Status (`stm32f103中文资料.pdf`) | Electrical Behavior & Engineering Verdict |
|------------|-----------------------------|------------------|---------------------------------------------|-------------------------------------------|
| `ECHO` | `J3.2` (`HC-SR04` `5V` TTL output) | `PB1` (`U6.34`, `ADC12_IN9`) | **Non-`FT` (`3.6 V` max, p. 21)** | **WARNING (Inherited `VER:3.0` trait):** `HC-SR04` drives `5V` push-pull directly into `PB1` with `0 Ω` series resistance, clamping through `PB1`'s `VDD` protection diode during echo pulses. *Optional `VER:3.1` hardening:* insert a `2.2 kΩ / 3.3 kΩ` divider (or `4.7 kΩ` series resistor). |
| `M1A`, `M1B` | `M1.6`, `M1.5` (Right GB37 Hall encoder, `VCC = 5V`) | `PA6` (`U6.31`), `PA7` (`U6.32`, `TIM3_CH1/2`, `ADC12_IN6/7`) | **Non-`FT` (`3.6 V` max, p. 21)** | **WARNING (Inherited `VER:3.0` trait):** Rear Hall encoder PCB pulls open-collector outputs to `5V` via onboard pull-ups (`~4.7–10 kΩ`), injecting `~0.14–0.30 mA` (`<< 5 mA` abs max, Table 8 p. 31) into `PA6/PA7`, which can slightly perturb `ADC1` accuracy (Table 8 Note 3). *Note:* Powering `M1.4/M2.4` from `3.3V` (if Hall IC supports `3.3V`, e.g., `AH3144`/`SS41` requires `≥ 3.8–4.5 V`, so keep `5V` supply and divide outputs if hardening!). |
| `M2A`, `M2B` | `M2.6`, `M2.5` (Left GB37 Hall encoder, `VCC = 5V`) | `PB6` (`U6.14`), `PB7` (`U6.15`, `TIM4_CH1/2`) | **`FT` (`5.5 V` max, p. 24)** | **PASS (`Datasheet-verified`):** Fully `5V`-tolerant (`0` clamp injection). Note STM32 firmware must leave internal `PB6/PB7` pull-ups **disabled** (`GPIO_Mode_IN_FLOATING`) when `5V` external pull-ups are active. |
| `PA4` (`IR_RAW`) | `U3.1` (`HS0038B`, `VCC = 5V`) via `R8 = 1 kΩ` | `PA4` (`U6.29`, `ADC12_IN4`) | **Non-`FT` (`3.6 V` max, p. 21)** | **MINOR WARNING (Inherited `VER:3.0` trait):** `HS0038B` internal `~30 kΩ` pull-up + `R8 = 1 kΩ` limits idle clamp current to `~45 µA` (`< 1%` of `5 mA` limit). |
| `SCL`, `SDA` | `U5.3`, `U5.4` (`GY-521 MPU6050`, `VCC = 5V`) | `PB8` (`U6.16`), `PB9` (`U6.17`) | **`FT` (`5.5 V` max, p. 24)** | **PASS (`Datasheet-verified`):** `PB8/PB9` are `FT` **and** `GY-521` pulls `SCL/SDA` to its onboard `3.3V` LDO (`MPU6050.pdf` Fig. 4 p. 4). |
| `BT_RX`, `BT_TX` | `J4.4`, `J4.3` (`HC-06` Bluetooth, `VCC = 5V`) | `PB10` (`U6.35`), `PB11` (`U6.36`) | **`FT` (`5.5 V` max, p. 22)** | **PASS (`Datasheet-verified`):** `PB10/PB11` are `FT` **and** `HC-06` carrier regulates to `3.3V` UART I/O (`蓝牙模块.pdf` p. 1). |
| `PA9`, `PA10` | `U0.3 (RXD)`, `D5.2 ← U0.2 (TXD)` (`CH340G`, `5V`) | `PA9` (`U6.6`), `PA10` (`U6.7`) | **`FT` (`5.5 V` max, p. 23)** | **PASS (`Datasheet-verified`):** `PA9` (`3.3V` `VOH`) exceeds `CH340G` `VIH(min) ≈ 2.0–2.3 V`, and `D5` (`SS14`) blocks `5V` from `PA10`. |

### 2. EMC Pre-Compliance & Return-Path Assessment (`emc.json` & `cross_analysis.json`)

- **Cross-Domain Structural Checks (`cross_analysis.json`):** Passed `CC-001` (connector current capacity across all `8` connectors: `0` issues), `EG-001` (`0` issues), `XV-001..003` (schematic/PCB sync across all `63` footprints: `0` issues), `NR-001` (`1,262` segments: `0` issues), and `VS-002` (`104` vias: `0` issues). The only `2` warnings (`PS-002`, `RP-002`) are confirmed T-junction analyzer false positives (see [False Positives / Reviewer Overrides](#false-positives--reviewer-overrides)).
- **2-Layer Reference Plane & Return Paths (`GP-001`, `GP-004`, `RP-001`):** In a 2-layer THT-socketed carrier where `U6` (`40` THT pins) and `J5/J6` (`40` THT pins) form three `50.8 mm`-tall vertical `2.54 mm` pin columns across the center of the board, `B.Cu` signal traces crossing under pad antipads or orthogonal `B.Cu` traces trigger `GP-001` heuristic reference-gap alerts (notably on `13` unrouted expansion pins `PA1, PA5, PA8, PA11, PA12, PA15, PB3..PB5, PC13..PC15, U6_5V` that carry `0 Hz` static/unused signals!). With `74.2%` `B.Cu` + `56.1%` `F.Cu` `GND` copper coverage stitched by `41` `GND` vias, return-path inductance is well controlled for `< 20 kHz` motor PWM, `400 kHz` I2C, and `115.2 kbps` UART.
- **Connector I/O Filtering & ESD (`IO-001`, `UC-001`, `UC-002`):** Matching commercial educational balance-car practice, `J0` (Micro-USB) and `J1` (`DC-005`) omit dedicated TVS diodes (`USBLC6-2SC6` / `SMAJ15A`) and common-mode chokes. Observe standard ESD handling when plugging Micro-USB cables.

---

## Gerber Verification

`analyze_gerbers.py` (`gerber.json`) verified all **`22` fabrication files** inside `embedded/boards/stm32/yb-bst01/hardware/kicad/fab/gerbers/` (generated by `KiCad Pcbnew 10.0.8` with Gerber X2 attributes, plus centroid placement file `fab/yb-bst01-pos.csv`):

- **File Inventory (`22` files):** `20` `.gbr`/`.gt*`/`.gb*`/`.gm1` Gerber X2 layers (`F_Cu.gtl`, `B_Cu.gbl`, `F_Mask.gts`, `B_Mask.gbs`, `F_Paste.gtp`, `B_Paste.gbp`, `F_Silkscreen.gto`, `B_Silkscreen.gbo`, `Edge_Cuts.gm1`, `F/B_Adhesive`, `F/B_Courtyard`, `F/B_Fab`, `Margin`, `User_Comments`, `User_Drawings`, `User_Eco1`, `User_Eco2`), `1` `yb-bst01.drl` Excellon mixed PTH/NPTH drill file, and `1` `yb-bst01-job.gbrjob` job file.
- **Layer Completeness & Registration (`Raw-file verified`):** `completeness.complete = true` (`0` missing layers), `alignment.aligned = true` (`0` alignment issues), `Edge.Cuts` extents **`95.0 × 75.0 mm`** (`F.Cu` / `B.Cu` zone copper inset cleanly to `94.1 × 74.1 mm`, `0.45 mm` edge clearance).
- **Excellon Drill Verification (`260` total holes):**
  - **`104` Vias:** `104 × Ø0.30 mm` PTH.
  - **`152` Component THT Holes (`6` tools):** `2 × Ø0.60 mm`, `12 × Ø0.75 mm`, `2 × Ø0.80 mm`, `2 × Ø0.85 mm`, `9 × Ø0.90 mm`, `125 × Ø1.00 mm` (`U6` `40P` + `J5` `20P` + `J6` `20P` + `U4` `16P` + `U5` `8P` + `J7` `8P` + `J3` `4P` + `J4` `4P` + `U3` `3P` + `Y1` `2P` = `125` `Ø1.00 mm` pins!).
  - **`4` Mechanical Mounting Holes:** `4 × Ø3.20 mm` NPTH (`H1..H4`).
- **Gerber X2 Netlist Parity:** `63` unique components (`63` front, `0` back), `77` nets, `262` electrical pins on `F.Cu` — **100% identical to schematic and PCB**.

---

## Ordering & DFM Notes

- **DFM Capability Tier (`pcb.json` `dfm_summary`):** **`standard` 2-layer PCB tier (`0` DFM violations)** — compatible with standard-cost 2-layer prototyping processes at any commercial PCB fab house:
  - **Layers & Dimensions:** `2` copper layers, `95.0 × 75.0 mm`, `1.6 mm` FR-4 thickness.
  - **Copper Weight:** `1 oz` (`0.035 mm`) outer layers (`1.0 mm` motor/battery traces carry `~2.6 A` @ `10 °C` rise per IPC-2221, suitable for `250–400 mA` continuous motor current and `0.5 A` polyfuse-limited logic rails).
  - **Minimum Feature Geometries:** Min trace width **`0.25 mm`** (rule `0.20 mm`), min copper spacing **`0.309 mm`** (rule `0.20 mm`), min via drill **`0.30 mm`** (`0.65 mm` pad, **`0.175 mm` annular ring**), min THT drill **`0.60 mm`**.
  - **Surface Finish & Solder Mask:** Stackup specifies `HASL with lead` (select **`Lead-Free HASL`** or **`ENIG`** for RoHS compliance); standard green (or black/blue) solder mask with tented vias (`front: yes, back: yes`).
- **Stencil & Assembly Notes:**
  - Order a **top-side only (`F.Paste`) stainless-steel stencil** (`0.12 mm` standard thickness; `B.Paste` is empty because all `44` SMD parts reside on `F.Cu`). Note `U1` (`TO-252-2`) already incorporates `4` window-pane `F.Paste` apertures (`3.05 × 2.75 mm`) to prevent solder voiding/floating on the `GND` heatsink tab.
  - **Assembly sequence:** (1) Reflow all `44` front-side SMD parts (`U0, U1, U2, U7, Q1..Q3, D0..D5, F0..F1, R0..R11, C1..C16`, plus `J0` Micro-USB SMD pads with THT shield legs in paste-in-hole or post-solder); (2) Hand- or selective-wave-solder the `15` THT components (`Y1, U3, S1, J1, J2, J3, J4, J5, J6, J7, M1, M2, U4, U5, U6` sockets), soldering shorter sockets/headers before tall vertical connectors; (3) If running automated SMT pick-and-place, add `3 × Ø1.0 mm` global fiducial markers on the panel breakaway rails (`FD-001`).

---

## False Positives / Reviewer Overrides

Every high/warning analyzer alert below was investigated against the raw KiCad files and local manufacturer PDFs and confirmed benign:

| Rule ID (Source) | Raw Analyzer Alert | Forensic Verification & Override Rationale |
|------------------|--------------------|--------------------------------------------|
| **`TS-001`, `TS-004`, `TP-001`** (`thermal.json`) | `U7 (AMS1117-3.3)` estimated `Tj = 127 °C > 125 °C` (`1.70 W` with no thermal vias) | **False Positive (`Datasheet-verified` load):** `analyze_thermal.py` multiplied `(5.0 − 3.3 V)` by `AMS1117`'s `1.0 A` datasheet max rating rather than `schematic.json`'s `50 mA` `3.3V` rail load (`U6` STM32 draws `30.5–51 mA` typ / `69 mA` max @ `72 MHz` per `stm32f103中文资料.pdf` pp. 34, 38). Actual `P_diss = 0.094–0.119 W` (`Tj ≈ 31–32 °C`). |
| **`PS-002`, `RP-002`** (`cross_analysis.json`) | `5V plane split: 5 islands, 11 signals crossing` & `3.3V crosses 5V plane gap` | **False Positive (`Raw-file verified`):** Neither `5V` nor `3.3V` is a copper plane (only `2` `GND` zones exist, and `GND` has `1` contiguous island). On `3.3V` and `5V`, stub tracks tee into the midpoint of continuous trunk segments — e.g., on `3.3V`, horizontal stub `(112.5, 75.0)→(114.25, 75.0)` intersects vertical trunk `(112.5, 69.25)→(112.5, 76.75)` mid-segment. `analyze_pcb.py`'s endpoint-only union-find counts mid-segment T-junctions as separate islands, whereas KiCad's native geometric DRC solver (`kicad-cli pcb drc`) confirms **`0` unconnected items**. |
| **`PR-001`** (`schematic.json`) | `I2C bus SDA/SCL: missing pull-up` (`2` errors) | **False Positive (`Datasheet-verified`):** `U5` is a plug-in `GY-521 MPU6050` daughterboard containing onboard `SCL`/`SDA` pull-ups to its `3.3V` LDO (`2.MPU6050/MPU6050.pdf` Fig. 4 p. 4). Omitting duplicate pull-ups on the carrier matches Yahboom's `VER:3.0` schematic. |
| **`DC-001` (`U4, U5`), `DC-002` (`U3`)** (`emc.json`) | `Decoupling cap too far from U4 / U5`; `No decoupling cap found near U3` | **False Positive (`Datasheet-verified` for `U4, U5`):** `U4` (`TB6612FNG` module) and `U5` (`GY-521` module) are plug-in daughterboards carrying local `0.1 µF + 10 µF` decoupling caps right beside their ICs (`TB6612FNG驱动模块.pdf` p. 6; `MPU6050.pdf` p. 4). `U3` (`HS0038B`, `< 1.5 mA`) is decoupled by the `5V` rail bulk/HF capacitor bank. |
| **`DP-001`** (`emc.json`) | `differential diff pair skew approaching limit` on `M2_P / M2_N` | **False Positive (`Raw-file verified`):** Suffix-pair heuristic matched `_P`/`_N` on `12 V` brushed DC motor power leads (`1.0 mm` H-bridge traces switching at `< 20 kHz`), not a high-speed differential data pair. |
| **`GR-004`** (`gerber.json`) | `F.Paste: 119 flashes vs 374 F.Cu flashes (32%)` | **False Positive (`Raw-file verified`):** Expected on a mixed SMD + THT board: `374` `F.Cu` flashes = `118` SMD pads (`119` `F.Paste` flashes due to `U1`'s `4` window-pane paste apertures minus `1` solid tab) + `152` THT pads + `104` vias (`152 + 104 = 256` non-paste holes). |
| **`PU-001`** (`schematic.json`) | `U6 NRST (RES)` and `U5 INT` missing pull-up | **False Positive (`Datasheet-verified`):** `STM32F103C8T6` integrates an internal `~40 kΩ` pull-up on `NRST` (plus `100 nF` filter cap on the BluePill module), and `U5.8 (INT)` is intentionally `NC` (firmware polls/reads DMP over `I2C1`). |
| **`RS-001`** (`schematic.json`) | `5V_FUSED` and `VBAT` have no declared source | **Benign Topology Artifact (`Raw-file verified`):** `5V_FUSED` is driven by `U1.VOUT (5V_REG)` through passive fuse `F1` (annotated with `PWR_FLAG` for clean `0`-error KiCad ERC); `VBAT` connects `U6.21` to expansion pin `J6.20` (supplied on the BluePill module). |

---

## Positive Findings

1. **100% Native KiCad `10.0.8` Verification Parity:** `0` ERC errors/warnings, `0` DRC errors/warnings, `0` unconnected copper items, `59 / 59` component completeness, and `262 / 262` schematic-to-PCB pin-net equivalence.
2. **100% Mechatronic Envelope & Standoff Alignment (`SPEC.md` §1):** `95.0 × 75.0 × 1.6 mm` board outline, `4 × Ø3.2 mm` M3 holes at `(±44.0, ±34.0) mm`, front-center `-Y` `HC-SR04` socket `J3` (`Y_mcad = -34.50 mm`, `HCSR04_Y = -37.20 mm`), front `-Y` `HS0038B` IR dome `U3`, rear `+Y` `DC-005`/`JST-XH`/`DPDT`/`BT` interfaces, and Starboard (`+X_kicad` / `-X_mcad`) `M1/M2` motor headers match the `118`-part (`195.00 × 89.05 × 133.00 mm`) `build123d` 3D chassis assembly 1-to-1 under rigid isometry (`X_mcad = 100.0 - X_kicad`, `Y_mcad = Y_kicad - 100.0`) with `0` B-rep interference.
3. **Pinout-Invariant SOT-23 `TL431` Footprint Wiring (`Q3`):** Tying both SOT-23 Pad 1 and Pad 2 to `UVLO_VREF` with Pad 3 to `GND` immunizes assembly against the notorious industry `TL431` (`1=K, 2=REF, 3=A`) vs `TL431R`/`CJ431` (`1=REF, 2=K, 3=A`) pinout split.
4. **BluePill `5V` Rail Contention Avoidance (`U6.18`):** Keeping `U6.18 (5V_BP)` isolated on `J5.3` (`U6_5V`) while feeding regulated `3.3V` from `U7` (`AMS1117-3.3`) prevents dual-LDO back-feeding on the plug-in BluePill module.
5. **Clean Signal Separation:** `MPU6050` `I2C1` (`SCL/SDA`, `ΔL = 0.048 mm`) and `CH340G` USB (`USB_DP/USB_DM`, `ΔL = 0.849 mm`, `< 8.3 mm` total length) are partitioned onto the `-X_kicad` (`+X_mcad` Port) low-noise zone of the board, well away from `+X_kicad` (`-X_mcad` Starboard) `TB6612FNG` motor H-bridge switching loops (`U4`, `M1`, `M2`).

---

## Analyzer Gaps & Not Performed / Review Limits

### Analyzer Gaps Identified During Manual Cross-Verification

1. **Regulator Load Tracking Across Series Fuse + Load Switch (`analyze_thermal.py`):** Because `F1` (`MF-NSMF050`) and `Q2` (`SI2306`) separate `U1.3` (`5V_REG`) from the `5V` rail loads, `analyze_thermal.py` saw `0 mA` on `5V_REG` and skipped `U1` (`LM78M05`), which is actually the warmest component on the PCB (`0.87–1.10 W` typical active).
2. **Mid-Segment T-Junction Union-Find (`analyze_pcb.py --full` / `cross_analysis.py`):** `connectivity_graph` checks segment endpoint coincidence rather than geometric segment-to-segment intersection, reporting false multi-island splits (`PS-002`, `RP-002`) on T-routed power trunks that pass native `kicad-cli pcb drc` with `0` unconnected items.
3. **STM32 Per-Pin `FT` (`5V`-Tolerant) Discrimination (`analyze_schematic.py`):** Automated cross-domain analysis could not distinguish `FT`-rated STM32 pins (`PB6/PB7`, `PB8..PB15`, `PA8..PA12`) from non-`FT` `3.3V`/ADC pins (`PB1`, `PA6/PA7`, `PA4`), which required manual datasheet Table 5 verification.

### Not Performed / Review Limits

- **SPICE Simulation Not Performed:** `which ngspice ltspice xyce` confirmed no SPICE simulator is installed in this environment. Voltage-divider (`R10/R11`, `R5/R6`), RC filter (`R3/C5`, `R10||R11/C16`), and Schmitt-hysteresis (`R4 = 1 MΩ`) behaviors were verified analytically instead.
- **Component Lifecycle & Temperature Audit Not Performed (`LC-007`):** Live distributor API queries (`--lifecycle` / `lifecycle_audit.py`) were not run due to offline execution without distributor API credentials. All `37` unique MPNs are mature, multi-sourced commodity parts (`CH340G`, `LM78M05`, `AMS1117-3.3`, `LM321`, `TL431`, `SI2306`, `TB6612FNG`, `MPU6050`, `STM32F103C8T6`), though `MPU6050` is legacy/NRND at TDK InvenSense for brand-new commercial designs while widely stocked as `GY-521` educational modules.
- **Automated Datasheet Cache / `deep_review.json` Not Available (`DS-002` — Partial Local PDF Set):** Cross-verification used the 8 official PDFs in `~/Downloads/亚博智能 STM32平衡小车20210913/3.硬件资料/` (`STM32 3.0(YB-BST01)（20190622后）.pdf`, `TB6612FNG.pdf`, `TB6612FNG驱动模块.pdf`, `STM32 C8T6.pdf`, `stm32f103中文资料.pdf`, `GB37 带测速码盘.pdf`, `MPU6050.pdf`, `超声波测距模块_HC-SR04_ 用户手册.pdf`, `蓝牙模块.pdf`). Standalone manufacturer PDFs for discrete power/interface parts (`CH340G`, `LM78M05`, `AMS1117-3.3`, `LM321`, `TL431DBZ`, `SI2306`, `HS0038B`, `SS34`, `SS14`, `M7`, `MF-NSMF050`) were not present on local disk and were assessed via official schematic + JEDEC package conventions.

---

## Final Verdict

**READY FOR FABRICATION (Faithful `YB-BST01 VER:3.0` Reference Reproduction)**

The KiCad `10.0.8` schematic, 2-layer `95.0 × 75.0 × 1.6 mm` PCB, BOM, centroid file, 3D STEP model, and 22-file Gerber/Excellon fabrication package are electrically complete, `100%` netlist-equivalent (`59` RefDes, `262 / 262` pins, `0` ERC violations, `0` DRC/parity violations), standard-tier DFM clean (`0` violations), and mechanically locked to the 3-tier `YB-BST01` chassis (`SPEC.md`). If evolving beyond strict `VER:3.0` reference parity into a hardened `VER:3.1` revision, prioritize: (1) adding a `2.2 kΩ / 3.3 kΩ` divider on `HC-SR04` `ECHO → PB1`, (2) jumpering `U4` (`TB6612FNG`) `VCC/STBY` to `3.3V`, (3) adding ideal-diode/Schottky ORing between `USB_VBUS` and `U1` `5V`, and (4) adding a local `100 nF` MLCC on `5V_REG` plus `6–8` additional thermal vias under `U1`'s `TO-252-2` tab.
