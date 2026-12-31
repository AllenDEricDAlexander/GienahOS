# YB-BST01 Two-Wheel Self-Balancing Car — Frozen Mechatronic Specification (`VER:3.0`)

This document freezes the shared geometric, electrical, and coordinate contract between:
- **ECAD (`KiCad 10.0`)**: `embedded/boards/stm32/yb-bst01/hardware/kicad/`
- **MCAD (`text-to-cad` / `build123d`)**: `embedded/boards/stm32/yb-bst01/hardware/cad/`

## 1. Global Coordinate Frame & Units
- **Units**: Millimetres (`mm`).
- **World Axes (Right-Handed 3D MCAD: `(-Y) × (+Z) = -X`)**:
  - `-X`: Vehicle physical **Right / Starboard** side (`M1` right wheel / `TIM3` / `TIM2_CH4` `PWMB`; appears on viewer's left when facing the `-Y` front).
  - `+X`: Vehicle physical **Left / Port** side (`M2` left wheel / `TIM4` / `TIM2_CH3` `PWMA`; appears on viewer's right when facing the `-Y` front).
  - `-Y`: Vehicle front (`HC-SR04` ultrasonic transducers point along `-Y`).
  - `+Y`: Vehicle rear (DC barrel jack `J1` / battery connector `J2` / switch `S1` / Bluetooth socket `J4` side).
  - `+Z`: Upward from floor plane (`Z = 0` at tire bottom contact patch; wheel axle centerline at `Z = 33.5 mm`).
- **Rigid ECAD ↔ MCAD Isometry (`F.Cu` facing `+Z` upward in both frames)**:
  - KiCad PCB workspace has `+X_kicad` right, `+Y_kicad` down, and board center at `(100.0, 100.0) mm`. Rotating the 3D board `180°` about `+Z` in right-handed 3D so front `J3` (`Y_kicad = 65.5 mm`) sits on the `-Y` vehicle front yields the exact rigid transform:
    - **`X_mcad = 100.0 - X_kicad`**
    - **`Y_mcad = Y_kicad - 100.0`**
- **PCB Frame (KiCad)**:
  - Coordinates in `mm`, `+Y` down on sheet/PCB canvas: board centered at `(100.0, 100.0)` mm in KiCad PCB workspace (`X: 52.5..147.5 mm`, `Y: 62.5..137.5 mm`), so relative to board center `(0, 0)`:
    - Board width (`X`): **`95.0 mm`** (`-47.5..+47.5 mm`)
    - Board depth (`Y`): **`75.0 mm`** (`-37.5..+37.5 mm`)
    - Board thickness: **`1.6 mm`**, 2-layer FR-4, `R3.0 mm` rounded corners
    - **`4 × Ø3.2 mm` M3 Mounting Holes** (`Ø6.0 mm` annular pad/courtyard clearance) at **`(±44.0, ±34.0) mm`** (`88.0 × 68.0 mm` pitch, `3.5 mm` inset from board edges) — **100% locked to Deck 1 inner M3 standoff holes!**

## 2. Mechanical Envelope & Stackup (`Z` Elevation Map)
- **Wheels (`2×`)**: `Ø67.0 mm` OD × `27.0 mm` width rubber tread on 10-spoke blue hub; track width **`168.0 mm`** center-to-center (`X = ±84.0 mm`; outer span `195.0 mm`); brass hex coupler `12.0 mm` A/F × `18.0 mm` length (`Ø6.0 mm` D-bore).
- **GB37-520 Geared Motors + Hall Encoders (`2×`, Verified `GB37 带测速码盘.pdf`)**:
  - Gearbox `Ø37.0 × 22.0 mm`, `6 × M3` mounting holes on `Ø31.0 mm` BCD (`60°` spacing); output shaft eccentric **`7.0 mm` downward** (`axle Z = 33.5 mm`, `gearbox center Z = 40.5 mm`); `Ø12.0 × 6.0 mm` pilot boss; `Ø6.0 × 21.0 mm` D-shaft (`5.5 mm` across flat × `12.0 mm`).
  - 520 motor can `Ø33.0 × 23.0 mm` + rear Hall PCB (`Ø33.0 × 1.6 mm`) + magnetic cap (`Ø14.0 × 6.0 mm`) + white `PH-6P` connector (`~53.5 mm` total motor body length inward from `X = ±61.0 mm`, leaving `~15.0 mm` center clearance between left/right encoder caps).
- **Motor L-Brackets (`2×`, Nominal DSLR-Calibrated)**:
  - `2.0 mm` black powder-coated steel, `40.0 mm` (Y) × `40.0 mm` (Z vertical web) × `36.0 mm` (X top flange); outer vertical face at `X = ±63.0 mm`, inner face at `X = ±61.0 mm`, top flange bottom under Deck 1 (`Z = 59.0..61.0 mm`).
- **3-Tier Universal Clear PMMA Acrylic Decks (`3×` Identical Laser-Cut Plates, Nominal DSLR-Calibrated)**:
  - Dimensions: **`126.0 (X) × 78.0 (Y) × 4.0 (Z) mm`**, `R3.5 mm` corner fillets.
  - Hole pattern on every plate:
    - `4 × Ø3.2 mm` outer corner M3 standoff holes at **`(±58.0, ±34.0) mm`** (`116.0 × 68.0 mm` pitch)
    - `4 × Ø3.2 mm` inner PCB M3 standoff holes at **`(±44.0, ±34.0) mm`** (`88.0 × 68.0 mm` pitch)
    - `8 × Ø3.2 mm` motor bracket holes (`2×2` per side at `X = ±45.0, ±55.0 mm`, `Y = ±12.0 mm`)
    - `2 × Ø3.2 mm` central battery holder M3 holes at **`(±20.0, 0.0) mm`**
    - `4 ×` rounded wire/velcro slots **`18.0 (X) × 4.5 (Y) mm`** centered at **`(±38.0, ±22.0) mm`**
  - Elevations:
    - **Deck 1 (Mainboard & Motor Deck)**: `Z = 61.0..65.0 mm`
    - **Mainboard PCB (`95 × 75 × 1.6 mm`)**: Mounted on `4 × M3×9.0 mm` brass standoffs (`Z = 65.0..74.0 mm`), PCB at `Z = 74.0..75.6 mm`
    - **Front `HC-SR04` Ultrasonic (`45 × 20 × 1.6 mm`)**: Plugged into front-center `J3` (`Y_board = +34.5 mm` in KiCad / `Y_world = -34.5 mm` in MCAD), transducers pointing `-Y` (`Z = 75.6..95.6 mm`, `4.4 mm` clearance below Deck 2)
    - **Deck 2 (Battery Deck)**: Supported by `4 × M3×35.0 mm` corner brass standoffs (`Z = 65.0..100.0 mm`), plate at `Z = 100.0..104.0 mm`
    - **3S 18650 Battery Holder (`77.5 Y × 59.5 X × 21.3 Z mm`)**: Centered on Deck 2 (`Z = 104.0..125.3 mm`) with `3 × Ø18.0 × 65.0 mm` 18650 cells (`3.7 mm` clearance below Deck 3)
    - **Deck 3 (Top Protective Deck)**: Supported by `4 × M3×25.0 mm` corner brass standoffs (`Z = 104.0..129.0 mm`), plate at `Z = 129.0..133.0 mm`

## 3. ECAD Verification Contract (`STM32 3.0(YB-BST01)`, All 59 RefDes)
- **Target Format**: Stable KiCad `10.0` (`kicad-cli 10.0.8` native openable — do NOT leave files in `10.99` nightly format).
- **Completeness**: All 59 RefDes (`U0..U7`, `Q1..Q3`, `D0..D5`, `F0..F1`, `S1`, `Y1`, `J0..J7`, `M1..M2`, `R0..R11`, `C1..C16`) present in both `.kicad_sch` and `.kicad_pcb` with 100% bound footprints, 100% routed copper + filled top/bottom `GND` pours, `0` ERC violations, and `0` DRC + `--schematic-parity` violations.
