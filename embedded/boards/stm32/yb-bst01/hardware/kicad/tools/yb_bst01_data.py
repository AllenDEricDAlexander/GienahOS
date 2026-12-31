#!/usr/bin/env python3
"""Single-source-of-truth component, netlist, schematic, and PCB data for YB-BST01 VER:3.0.

Matches frozen contract `embedded/boards/stm32/yb-bst01/hardware/SPEC.md` and
Yahboom schematic `STM32 3.0(YB-BST01)（20190622后）.pdf` across all 59 RefDes + H1..H4.
"""
from __future__ import annotations
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Tuple


@dataclass(frozen=True)
class PinDef:
    number: str
    name: str
    etype: str  # passive, power_in, power_out, input, output, bidirectional, free
    side: str   # L, R, T, B (for schematic box symbols)


@dataclass(frozen=True)
class ComponentSpec:
    ref: str
    value: str
    sym_type: str        # R, C, CP, D, LED, FUSE, NMOS, TL431, XTAL, BOX
    footprint: str       # footprint name inside yb-bst01 (`footprints.pretty/<name>.kicad_mod`)
    mpn: str
    manufacturer: str
    lcsc: str
    datasheet: str
    description: str
    pins: Dict[str, str]  # pin_number -> net_name ("NC" for explicit no_connect)
    pcb_pos: Tuple[float, float, float]  # (x_mm, y_mm, rot_deg)
    sch_block: str
    sch_pos: Tuple[float, float, float]  # (x_mm, y_mm, rot_deg) on A1 sheet
    ref_offset: Optional[Tuple[float, float]] = None  # optional PCB silkscreen ref offset override


# Mirroring helpers for U6 (STM32F103C8T6 BluePill 2x20) + J5 (left 1x20) + J6 (right 1x20)
U6_LEFT_PINS: List[Tuple[str, str, str, str]] = [
    # (pin_num, pin_name, net_name, etype)
    ("1",  "PB12",  "BIN2",  "bidirectional"),
    ("2",  "PB13",  "BIN1",  "bidirectional"),
    ("3",  "PB14",  "AIN1",  "bidirectional"),
    ("4",  "PB15",  "AIN2",  "bidirectional"),
    ("5",  "PA8",   "PA8",   "bidirectional"),
    ("6",  "PA9",   "PA9",   "bidirectional"),
    ("7",  "PA10",  "PA10",  "bidirectional"),
    ("8",  "PA11",  "PA11",  "bidirectional"),
    ("9",  "PA12",  "PA12",  "bidirectional"),
    ("10", "PA15",  "PA15",  "bidirectional"),
    ("11", "PB3",   "PB3",   "bidirectional"),
    ("12", "PB4",   "PB4",   "bidirectional"),
    ("13", "PB5",   "PB5",   "bidirectional"),
    ("14", "PB6",   "M2A",   "bidirectional"),
    ("15", "PB7",   "M2B",   "bidirectional"),
    ("16", "PB8",   "SCL",   "bidirectional"),
    ("17", "PB9",   "SDA",   "bidirectional"),
    ("18", "5V_BP", "U6_5V", "passive"),
    ("19", "GND",   "GND",   "power_in"),
    ("20", "3V3",   "3.3V",  "power_in"),
]

# Right row pins 21..40 in DIP-40 CCW order (21 at bottom-right +Y, 40 at top-right -Y)
U6_RIGHT_PINS: List[Tuple[str, str, str, str]] = [
    ("21", "VBAT", "VBAT",  "passive"),
    ("22", "PC13", "PC13",  "bidirectional"),
    ("23", "PC14", "PC14",  "bidirectional"),
    ("24", "PC15", "PC15",  "bidirectional"),
    ("25", "PA0",  "PA0",   "bidirectional"),
    ("26", "PA1",  "PA1",   "bidirectional"),
    ("27", "PA2",  "PWMA",  "bidirectional"),
    ("28", "PA3",  "PWMB",  "bidirectional"),
    ("29", "PA4",  "PA4",   "bidirectional"),
    ("30", "PA5",  "PA5",   "bidirectional"),
    ("31", "PA6",  "M1A",   "bidirectional"),
    ("32", "PA7",  "M1B",   "bidirectional"),
    ("33", "PB0",  "TRIG",  "bidirectional"),
    ("34", "PB1",  "ECHO",  "bidirectional"),
    ("35", "PB10", "BT_RX", "bidirectional"),
    ("36", "PB11", "BT_TX", "bidirectional"),
    ("37", "NRST", "RES",   "bidirectional"),
    ("38", "3V3",  "3.3V",  "power_in"),
    ("39", "GND",  "GND",   "power_in"),
    ("40", "GND",  "GND",   "power_in"),
]

U6_PINS_MAP: Dict[str, str] = {num: net for num, _, net, _ in (U6_LEFT_PINS + U6_RIGHT_PINS)}
# J5.20..1 mirrors U6.1..20 (J5 rotated 180 deg at (89.84, 124.13) -> J5.20 at Y=75.87, J5.1 at Y=124.13)
J5_PINS_MAP: Dict[str, str] = {str(21 - int(num)): net for num, _, net, _ in U6_LEFT_PINS}
# J6.1..20 mirrors U6.40..21 (J6 rotated 0 deg at (110.16, 75.87) -> J6.1 at Y=75.87, J6.20 at Y=124.13)
J6_PINS_MAP: Dict[str, str] = {str(41 - int(num)): net for num, _, net, _ in U6_RIGHT_PINS}


# Box symbol definitions for multi-pin ICs, modules, and connectors
BOX_SYMBOLS: Dict[str, List[PinDef]] = {
    "CH340G": [
        PinDef("16", "VCC",  "power_in",      "L"),
        PinDef("4",  "V3",   "passive",       "L"),
        PinDef("5",  "UD+",  "bidirectional", "L"),
        PinDef("6",  "UD-",  "bidirectional", "L"),
        PinDef("7",  "XI",   "input",         "L"),
        PinDef("8",  "XO",   "output",        "L"),
        PinDef("1",  "GND",  "power_in",      "L"),
        PinDef("2",  "TXD",  "output",        "R"),
        PinDef("3",  "RXD",  "input",         "R"),
        PinDef("13", "DTR#", "output",        "R"),
        PinDef("14", "RTS#", "output",        "R"),
        PinDef("9",  "CTS#", "input",         "R"),
        PinDef("10", "DSR#", "input",         "R"),
        PinDef("11", "RI#",  "input",         "R"),
        PinDef("12", "DCD#", "input",         "R"),
        PinDef("15", "R232", "input",         "R"),
    ],
    "LM78M05": [
        PinDef("1", "VIN",  "power_in",  "L"),
        PinDef("2", "GND",  "power_in",  "L"),
        PinDef("3", "VOUT", "power_out", "R"),
    ],
    "AMS1117-3.3": [
        PinDef("3", "VIN",  "power_in",  "L"),
        PinDef("1", "GND",  "power_in",  "L"),
        PinDef("2", "VOUT", "power_out", "R"),
    ],
    "LM321": [
        PinDef("1", "IN+", "input",    "L"),
        PinDef("3", "IN-", "input",    "L"),
        PinDef("5", "VCC", "power_in", "L"),
        PinDef("2", "V-",  "power_in", "L"),
        PinDef("4", "OUT", "output",   "R"),
    ],
    "HS0038B": [
        PinDef("3", "VCC", "power_in", "L"),
        PinDef("2", "GND", "power_in", "L"),
        PinDef("1", "OUT", "output",   "R"),
    ],
    "TB6612FNG_Module": [
        PinDef("1",  "VM",   "power_in", "L"),
        PinDef("2",  "VCC",  "power_in", "L"),
        PinDef("13", "STBY", "input",    "L"),
        PinDef("16", "PWMA", "input",    "L"),
        PinDef("14", "AIN1", "input",    "L"),
        PinDef("15", "AIN2", "input",    "L"),
        PinDef("12", "BIN1", "input",    "L"),
        PinDef("11", "BIN2", "input",    "L"),
        PinDef("10", "PWMB", "input",    "L"),
        PinDef("4",  "AO1",  "output",   "R"),
        PinDef("5",  "AO2",  "output",   "R"),
        PinDef("6",  "BO2",  "output",   "R"),
        PinDef("7",  "BO1",  "output",   "R"),
        PinDef("3",  "GND1", "power_in", "R"),
        PinDef("8",  "GND2", "power_in", "R"),
        PinDef("9",  "GND3", "power_in", "R"),
    ],
    "MPU6050_GY521": [
        PinDef("1", "VCC", "power_in",      "L"),
        PinDef("2", "GND", "power_in",      "L"),
        PinDef("3", "SCL", "input",         "L"),
        PinDef("4", "SDA", "bidirectional", "L"),
        PinDef("5", "XDA", "bidirectional", "R"),
        PinDef("6", "XCL", "bidirectional", "R"),
        PinDef("7", "AD0", "input",         "R"),
        PinDef("8", "INT", "output",        "R"),
    ],
    "STM32F103C8T6_BluePill": (
        [PinDef(num, name, etype, "L") for num, name, _, etype in U6_LEFT_PINS]
        + [PinDef(num, name, etype, "R") for num, name, _, etype in reversed(U6_RIGHT_PINS)]
    ),
    "SW_9x9x9_DPDT": [
        PinDef("2", "COM1", "passive", "L"),
        PinDef("5", "COM2", "passive", "L"),
        PinDef("1", "NC1",  "passive", "L"),
        PinDef("3", "NO1",  "passive", "R"),
        PinDef("4", "NO2",  "passive", "R"),
        PinDef("6", "NC2",  "passive", "R"),
    ],
    "USB_B_Micro": [
        PinDef("1", "VBUS",   "power_out",     "R"),
        PinDef("2", "D-",     "bidirectional", "R"),
        PinDef("3", "D+",     "bidirectional", "R"),
        PinDef("4", "ID",     "passive",       "R"),
        PinDef("5", "GND",    "passive",       "R"),
        PinDef("6", "SHIELD", "passive",       "R"),
    ],
    "DC-005_12.6V": [
        PinDef("1", "POS",   "passive", "R"),
        PinDef("2", "NEG",   "passive", "R"),
        PinDef("3", "SHUNT", "passive", "R"),
    ],
    "CDS-2P": [
        PinDef("1", "POS", "passive", "R"),
        PinDef("2", "NEG", "passive", "R"),
    ],
    "Conn_01x04_Socket": [
        PinDef("1", "Pin_1", "passive", "L"),
        PinDef("2", "Pin_2", "passive", "L"),
        PinDef("3", "Pin_3", "passive", "L"),
        PinDef("4", "Pin_4", "passive", "L"),
    ],
    "Conn_01x20_Left": [
        PinDef(str(21 - k), f"Pin_{21 - k}", "passive", "R") for k in range(1, 21)
    ],
    "Conn_01x20_Right": [
        PinDef(str(k), f"Pin_{k}", "passive", "L") for k in range(1, 21)
    ],
    "Conn_02x04": [
        PinDef("1", "Pin_1", "passive", "L"),
        PinDef("3", "Pin_3", "passive", "L"),
        PinDef("5", "Pin_5", "passive", "L"),
        PinDef("7", "Pin_7", "passive", "L"),
        PinDef("2", "Pin_2", "passive", "R"),
        PinDef("4", "Pin_4", "passive", "R"),
        PinDef("6", "Pin_6", "passive", "R"),
        PinDef("8", "Pin_8", "passive", "R"),
    ],
    "Conn_Motor_Enc_6P": [
        PinDef("1", "M+",   "passive", "L"),
        PinDef("2", "M-",   "passive", "L"),
        PinDef("3", "GND",  "passive", "L"),
        PinDef("4", "VCC",  "passive", "L"),
        PinDef("5", "ENCB", "passive", "L"),
        PinDef("6", "ENCA", "passive", "L"),
    ],
}


# All 59 electrical components (exact RefDes inventory, 0 omissions)
COMPONENTS: List[ComponentSpec] = [
    # --- ICs & Modules (U0..U7: 8) ---
    ComponentSpec(
        ref="U0", value="CH340G", sym_type="BOX:CH340G",
        footprint="SOIC-16_3.9x9.9mm_P1.27mm",
        mpn="CH340G", manufacturer="WCH (Jiangsu Qin Heng)", lcsc="C14267",
        datasheet="https://www.wch-ic.com/downloads/CH340DS1_PDF.html",
        description="USB to UART bridge IC, SOIC-16",
        pins={
            "1": "GND", "2": "CH340_TX", "3": "PA9", "4": "U0_V3",
            "5": "USB_DP", "6": "USB_DM", "7": "XTAL_XI", "8": "XTAL_XO",
            "9": "NC", "10": "NC", "11": "NC", "12": "NC",
            "13": "CH340_DTR", "14": "NC", "15": "NC", "16": "5V",
        },
        pcb_pos=(66.5, 118.0, 0.0),
        sch_block="USB_ISP", sch_pos=(121.92, 365.76, 0.0),
    ),
    ComponentSpec(
        ref="U1", value="LM78M05", sym_type="BOX:LM78M05",
        footprint="TO-252-2",
        mpn="LM78M05CDT-TR", manufacturer="STMicroelectronics", lcsc="C69007",
        datasheet="https://www.st.com/resource/en/datasheet/l78m.pdf",
        description="5V 500mA positive linear voltage regulator, TO-252-2 (DPAK)",
        pins={"1": "VM", "2": "GND", "3": "5V_REG"},
        pcb_pos=(120.0, 111.5, 0.0),
        sch_block="POWER", sch_pos=(187.96, 66.04, 0.0),
    ),
    ComponentSpec(
        ref="U2", value="LM321", sym_type="BOX:LM321",
        footprint="SOT-23-5",
        mpn="LM321MFX/NOPB", manufacturer="Texas Instruments", lcsc="C7972",
        datasheet="https://www.ti.com/lit/ds/symlink/lm321.pdf",
        description="Single low-power operational amplifier configured as UVLO comparator, SOT-23-5",
        pins={"1": "UVLO_INP", "2": "GND", "3": "UVLO_VREF", "4": "ON", "5": "VM"},
        pcb_pos=(127.5, 76.5, 0.0),
        sch_block="POWER", sch_pos=(121.92, 162.56, 0.0),
    ),
    ComponentSpec(
        ref="U3", value="HS0038B", sym_type="BOX:HS0038B",
        footprint="Vishay_MOLD-3Pin",
        mpn="HS0038B", manufacturer="Vishay", lcsc="C191326",
        datasheet="https://www.vishay.com/docs/82491/tsop382.pdf",
        description="38kHz infrared receiver module, 3-pin THT",
        pins={"1": "IR_RAW", "2": "GND", "3": "5V"},
        # Pin 2 is at local (2.54, 0); at 180 deg placed at (76.54, 67.2), center is (74.0, 67.2) with dome facing -Y front
        pcb_pos=(76.54, 67.2, 180.0),
        sch_block="SENSORS", sch_pos=(665.48, 436.88, 0.0),
    ),
    ComponentSpec(
        ref="U4", value="TB6612FNG_Module", sym_type="BOX:TB6612FNG_Module",
        footprint="TB6612FNG_Module_2x08_P2.54mm_Row15.24mm",
        mpn="TB6612FNG-BREAKOUT", manufacturer="Toshiba / Pololu", lcsc="C112042",
        datasheet="https://toshiba.semicon-storage.com/info/TB6612FNG_datasheet_en_20141001.pdf",
        description="Dual DC motor H-bridge driver breakout socket, 2x8P 2.54mm, 15.24mm row spacing",
        pins={
            "1": "VM", "2": "5V", "3": "GND", "4": "M2_P",
            "5": "M2_N", "6": "M1_P", "7": "M1_N", "8": "GND",
            "9": "GND", "10": "PWMB", "11": "BIN2", "12": "BIN1",
            "13": "5V", "14": "AIN1", "15": "AIN2", "16": "PWMA",
        },
        pcb_pos=(128.0, 96.0, 180.0),
        sch_block="MOTOR", sch_pos=(645.16, 106.68, 0.0),
    ),
    ComponentSpec(
        ref="U5", value="MPU6050_GY521", sym_type="BOX:MPU6050_GY521",
        footprint="PinSocket_1x08_P2.54mm_Vertical",
        mpn="GY-521-MPU6050", manufacturer="TDK InvenSense", lcsc="C24112",
        datasheet="https://invensense.tdk.com/wp-content/uploads/2015/02/MPU-6000-Datasheet1.pdf",
        description="6-axis MEMS IMU GY-521 module female header socket, 1x8P 2.54mm",
        pins={
            "1": "5V", "2": "GND", "3": "SCL", "4": "SDA",
            "5": "NC", "6": "NC", "7": "NC", "8": "NC",
        },
        # Pin 1 at (68.0, 87.11) centers the 1x8 socket at (68.0, 96.0)
        pcb_pos=(68.0, 87.11, 0.0),
        sch_block="SENSORS", sch_pos=(665.48, 340.36, 0.0),
    ),
    ComponentSpec(
        ref="U6", value="STM32F103C8T6_BluePill", sym_type="BOX:STM32F103C8T6_BluePill",
        footprint="BluePill_STM32F103C8T6_2x20_P2.54mm_Row15.24mm",
        mpn="STM32F103C8T6-BLUEPILL", manufacturer="STMicroelectronics", lcsc="C8734",
        datasheet="https://www.st.com/resource/en/datasheet/stm32f103c8.pdf",
        description="STM32F103C8T6 BluePill core module female socket, 2x20P 2.54mm, 15.24mm row spacing",
        pins=U6_PINS_MAP,
        pcb_pos=(100.0, 100.0, 0.0),
        sch_block="MCU", sch_pos=(431.8, 127.0, 0.0),
    ),
    ComponentSpec(
        ref="U7", value="AMS1117-3.3", sym_type="BOX:AMS1117-3.3",
        footprint="SOT-223-3_TabPin2",
        mpn="AMS1117-3.3", manufacturer="Advanced Monolithic Systems", lcsc="C6186",
        datasheet="http://www.advanced-monolithic.com/pdf/ds1117.pdf",
        description="3.3V 1A LDO linear voltage regulator, SOT-223-3",
        pins={"1": "GND", "2": "3.3V", "3": "5V"},
        pcb_pos=(117.5, 68.5, 0.0),
        sch_block="POWER", sch_pos=(238.76, 162.56, 0.0),
    ),

    # --- Transistors & Shunt Reference (Q1..Q3: 3) ---
    ComponentSpec(
        ref="Q1", value="SI2306", sym_type="NMOS",
        footprint="SOT-23",
        mpn="SI2306DDS-T1-GE3", manufacturer="Vishay", lcsc="C10487",
        datasheet="https://www.vishay.com/docs/63131/si2306dds.pdf",
        description="30V N-Channel MOSFET low-side reverse-polarity switch, SOT-23",
        pins={"1": "Q1_G", "2": "GND", "3": "BATT_NEG"},
        pcb_pos=(115.5, 121.8, 0.0),
        sch_block="POWER", sch_pos=(116.84, 104.14, 0.0),
    ),
    ComponentSpec(
        ref="Q2", value="SI2306", sym_type="NMOS",
        footprint="SOT-23",
        mpn="SI2306DDS-T1-GE3", manufacturer="Vishay", lcsc="C10487",
        datasheet="https://www.vishay.com/docs/63131/si2306dds.pdf",
        description="30V N-Channel MOSFET UVLO 5V rail load switch, SOT-23",
        pins={"1": "ON", "2": "5V", "3": "5V_FUSED"},
        pcb_pos=(121.0, 117.5, 0.0),
        sch_block="POWER", sch_pos=(238.76, 104.14, 0.0),
    ),
    ComponentSpec(
        ref="Q3", value="TL431DBZ", sym_type="TL431",
        footprint="SOT-23",
        mpn="TL431DBZR", manufacturer="Texas Instruments", lcsc="C181103",
        datasheet="https://www.ti.com/lit/ds/symlink/tl431.pdf",
        description="2.5V precision programmable voltage reference, SOT-23",
        pins={"1": "UVLO_VREF", "2": "UVLO_VREF", "3": "GND"},
        pcb_pos=(135.5, 76.5, 0.0),
        sch_block="POWER", sch_pos=(66.04, 218.44, 0.0),
    ),

    # --- Diodes & LEDs (D0..D5: 6, all KiCad standard 1=K, 2=A) ---
    ComponentSpec(
        ref="D0", value="SS34", sym_type="D",
        footprint="D_SMA",
        mpn="SS34", manufacturer="Vishay / MDD", lcsc="C8678",
        datasheet="https://www.vishay.com/docs/88751/ss32.pdf",
        description="40V 3A Schottky barrier diode reverse-polarity clamp, SMA",
        pins={"1": "BATT_POS", "2": "BATT_NEG"},
        pcb_pos=(132.2, 119.2, 0.0),
        sch_block="POWER", sch_pos=(66.04, 104.14, 0.0),
    ),
    ComponentSpec(
        ref="D1", value="LED_Red", sym_type="LED",
        footprint="LED_0603_1608Metric",
        mpn="KT-0603R", manufacturer="Hubei KENTO Elec", lcsc="C2286",
        datasheet="https://datasheet.lcsc.com/lcsc/1811101510_Hubei-KENTO-Elec-KT-0603R_C2286.pdf",
        description="VM battery power indicator red LED, 0603",
        pins={"1": "GND", "2": "D1_A"},
        pcb_pos=(83.5, 70.5, 0.0),
        sch_block="POWER", sch_pos=(182.88, 223.52, 0.0),
    ),
    ComponentSpec(
        ref="D2", value="LED_Red", sym_type="LED",
        footprint="LED_0603_1608Metric",
        mpn="KT-0603R", manufacturer="Hubei KENTO Elec", lcsc="C2286",
        datasheet="https://datasheet.lcsc.com/lcsc/1811101510_Hubei-KENTO-Elec-KT-0603R_C2286.pdf",
        description="5V regulated rail indicator red LED, 0603",
        pins={"1": "GND", "2": "D2_A"},
        pcb_pos=(83.5, 74.0, 0.0),
        sch_block="POWER", sch_pos=(243.84, 223.52, 0.0),
    ),
    ComponentSpec(
        ref="D3", value="M7", sym_type="D",
        footprint="D_SMA",
        mpn="M7", manufacturer="MDD (Microdiode)", lcsc="C95872",
        datasheet="https://datasheet.lcsc.com/lcsc/1811081915_MDD-Microdiode-Electronics-M7_C95872.pdf",
        description="1000V 1A general-purpose rectifier feeding UVLO sense hold-up, SMA",
        pins={"1": "UVLO_VM", "2": "VM"},
        pcb_pos=(136.8, 66.5, 0.0),
        sch_block="POWER", sch_pos=(66.04, 152.4, 0.0),
    ),
    ComponentSpec(
        ref="D4", value="LED_Yellow", sym_type="LED",
        footprint="LED_0603_1608Metric",
        mpn="KT-0603Y", manufacturer="Hubei KENTO Elec", lcsc="C2297",
        datasheet="https://datasheet.lcsc.com/lcsc/1810231112_Hubei-KENTO-Elec-KT-0603Y_C2297.pdf",
        description="CH340G UART TX activity yellow LED, 0603",
        pins={"1": "CH340_TX", "2": "D4_A"},
        pcb_pos=(76.5, 111.5, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 345.44, 0.0),
    ),
    ComponentSpec(
        ref="D5", value="SS14", sym_type="D",
        footprint="D_SMA",
        mpn="SS14", manufacturer="MDD (Microdiode)", lcsc="C2480",
        datasheet="https://www.vishay.com/docs/88746/ss12.pdf",
        description="40V 1A Schottky UART TX isolation diode to PA10, SMA",
        pins={"1": "CH340_TX", "2": "PA10"},
        pcb_pos=(77.5, 116.5, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 370.84, 0.0),
    ),

    # --- Polyfuses (F0..F1: 2) ---
    ComponentSpec(
        ref="F0", value="MF-NSMF050", sym_type="FUSE",
        footprint="Fuse_1206_3216Metric",
        mpn="MF-NSMF050-2", manufacturer="Bourns", lcsc="C70068",
        datasheet="https://www.bourns.com/docs/Product-Datasheets/mfnsmf.pdf",
        description="500mA resettable PPTC polyfuse for USB VBUS, 1206",
        pins={"1": "USB_VBUS", "2": "5V"},
        pcb_pos=(60.5, 110.5, 0.0),
        sch_block="USB_ISP", sch_pos=(66.04, 325.12, 0.0),
    ),
    ComponentSpec(
        ref="F1", value="MF-NSMF050", sym_type="FUSE",
        footprint="Fuse_1206_3216Metric",
        mpn="MF-NSMF050-2", manufacturer="Bourns", lcsc="C70068",
        datasheet="https://www.bourns.com/docs/Product-Datasheets/mfnsmf.pdf",
        description="500mA resettable PPTC polyfuse for 5V regulator output, 1206",
        pins={"1": "5V_REG", "2": "5V_FUSED"},
        pcb_pos=(126.2, 117.2, 0.0),
        sch_block="POWER", sch_pos=(243.84, 66.04, 0.0),
    ),

    # --- Power Switch & Crystal (S1, Y1: 2) ---
    ComponentSpec(
        ref="S1", value="SW_9x9x9_DPDT", sym_type="BOX:SW_9x9x9_DPDT",
        footprint="SW_9x9x9_DPDT",
        mpn="KDC-A04-6P", manufacturer="Korean Hroparts Elec", lcsc="C128955",
        datasheet="https://www.ckswitches.com/media/1468/pva.pdf",
        description="9x9mm latching DPDT push power switch, 6-pin THT",
        pins={"1": "NC", "2": "BATT_POS", "3": "VM", "4": "VM", "5": "BATT_POS", "6": "NC"},
        pcb_pos=(139.2, 118.5, 0.0),
        sch_block="POWER", sch_pos=(121.92, 58.42, 0.0),
    ),
    ComponentSpec(
        ref="Y1", value="12MHz", sym_type="XTAL",
        footprint="Crystal_HC49-U_Vertical",
        mpn="HC-49S-12MHZ", manufacturer="Yangxing Tech", lcsc="C12674",
        datasheet="https://datasheet.lcsc.com/lcsc/1810171817_Yangxing-Tech-X49SD12MSD2SC_C12674.pdf",
        description="12.000MHz quartz crystal for CH340G USB clock, HC-49S THT",
        pins={"1": "XTAL_XO", "2": "XTAL_XI"},
        pcb_pos=(64.0, 128.5, 0.0),
        sch_block="USB_ISP", sch_pos=(66.04, 444.5, 0.0),
    ),

    # --- Connectors & Motor Headers (J0..J7, M1..M2: 10) ---
    ComponentSpec(
        ref="J0", value="USB_B_Micro", sym_type="BOX:USB_B_Micro",
        footprint="USB_Micro-B_Molex-105017-0001",
        mpn="105017-0001", manufacturer="Molex", lcsc="C132563",
        datasheet="https://www.molex.com/en-us/products/part-detail/1050170001",
        description="Micro-USB B receptacle for CH340G serial & ISP, SMD+THT shield",
        pins={"1": "USB_VBUS", "2": "USB_DM", "3": "USB_DP", "4": "NC", "5": "GND", "6": "GND"},
        pcb_pos=(55.6, 118.0, 270.0),
        sch_block="USB_ISP", sch_pos=(60.96, 365.76, 0.0),
    ),
    ComponentSpec(
        ref="J1", value="DC-005_12.6V", sym_type="BOX:DC-005_12.6V",
        footprint="BarrelJack_Horizontal",
        mpn="DC-005-2.1MM", manufacturer="XKB Connectivity", lcsc="C319134",
        datasheet="https://www.cuidevices.com/product/resource/pj-002a.pdf",
        description="5.5x2.1mm DC barrel power/charging jack (12.6V 3S Li-ion), THT",
        pins={"1": "BATT_POS", "2": "BATT_NEG", "3": "BATT_NEG"},
        pcb_pos=(129.0, 123.3, 90.0),
        sch_block="POWER", sch_pos=(55.88, 53.34, 0.0),
    ),
    ComponentSpec(
        ref="J2", value="CDS-2P", sym_type="BOX:CDS-2P",
        footprint="JST_XH_S2B-XH-A_1x02_P2.50mm_Horizontal",
        mpn="S2B-XH-A(LF)(SN)", manufacturer="JST", lcsc="C158012",
        datasheet="https://www.jst-mfg.com/product/pdf/eng/eXH.pdf",
        description="2-pin JST-XH horizontal 3S battery pack input connector, P2.50mm",
        pins={"1": "BATT_POS", "2": "BATT_NEG"},
        pcb_pos=(116.0, 127.5, 0.0),
        sch_block="POWER", sch_pos=(55.88, 78.74, 0.0),
    ),
    ComponentSpec(
        ref="J3", value="HC-SR04", sym_type="BOX:Conn_01x04_Socket",
        footprint="PinSocket_1x04_P2.54mm_Vertical",
        mpn="FH-1X4P-2.54", manufacturer="BOOMELE", lcsc="C492401",
        datasheet="https://cdn.sparkfun.com/datasheets/Sensors/Proximity/HCSR04.pdf",
        description="HC-SR04 front ultrasonic rangefinder 1x4P 2.54mm female socket",
        pins={"1": "GND", "2": "ECHO", "3": "TRIG", "4": "5V"},
        # Pin 1 at (96.19, 65.5) with 90 deg rotation centers pins 1..4 symmetrically around (100.0, 65.5)!
        pcb_pos=(96.19, 65.5, 90.0),
        sch_block="SENSORS", sch_pos=(762.0, 340.36, 0.0),
    ),
    ComponentSpec(
        ref="J4", value="BT_UART", sym_type="BOX:Conn_01x04_Socket",
        footprint="PinSocket_1x04_P2.54mm_Vertical",
        mpn="FH-1X4P-2.54", manufacturer="BOOMELE", lcsc="C492401",
        datasheet="https://www.samtec.com/products/ssq",
        description="Bluetooth UART module 1x4P 2.54mm female socket",
        pins={"1": "5V", "2": "GND", "3": "BT_TX", "4": "BT_RX"},
        pcb_pos=(96.19, 133.5, 90.0),
        sch_block="SENSORS", sch_pos=(762.0, 436.88, 0.0),
    ),
    ComponentSpec(
        ref="J5", value="CONN_01x20", sym_type="BOX:Conn_01x20_Left",
        footprint="PinHeader_1x20_P2.54mm_Vertical",
        mpn="PH-1X20P-2.54", manufacturer="BOOMELE", lcsc="C2337",
        datasheet="https://www.samtec.com/products/tsw",
        description="Left 1x20P 2.54mm male expansion pin header mirroring BluePill U6.1..20",
        pins=J5_PINS_MAP,
        pcb_pos=(89.84, 124.13, 180.0),
        sch_block="MCU", sch_pos=(330.2, 127.0, 0.0),
    ),
    ComponentSpec(
        ref="J6", value="CONN_01x20", sym_type="BOX:Conn_01x20_Right",
        footprint="PinHeader_1x20_P2.54mm_Vertical",
        mpn="PH-1X20P-2.54", manufacturer="BOOMELE", lcsc="C2337",
        datasheet="https://www.samtec.com/products/tsw",
        description="Right 1x20P 2.54mm male expansion pin header mirroring BluePill U6.40..21",
        pins=J6_PINS_MAP,
        pcb_pos=(110.16, 75.87, 0.0),
        sch_block="MCU", sch_pos=(533.4, 127.0, 0.0),
    ),
    ComponentSpec(
        ref="J7", value="CONN_02x04", sym_type="BOX:Conn_02x04",
        footprint="PinHeader_2x04_P2.54mm_Vertical",
        mpn="PH-2X4P-2.54", manufacturer="BOOMELE", lcsc="C49257",
        datasheet="https://www.samtec.com/products/tsw",
        description="Auxiliary 2x4P 2.54mm 5V/GND power distribution header",
        pins={"1": "5V", "2": "GND", "3": "5V", "4": "GND", "5": "5V", "6": "GND", "7": "5V", "8": "GND"},
        pcb_pos=(63.5, 68.5, 0.0),
        sch_block="MCU", sch_pos=(431.8, 457.2, 0.0),
    ),
    ComponentSpec(
        ref="M1", value="MOTOR_R_6P", sym_type="BOX:Conn_Motor_Enc_6P",
        footprint="JST_PH_B6B-PH-K_1x06_P2.00mm_Vertical",
        mpn="B6B-PH-K-S(LF)(SN)", manufacturer="JST", lcsc="C131339",
        datasheet="https://www.jst-mfg.com/product/pdf/eng/ePH.pdf",
        description="Right GB37-520 geared motor + quadrature Hall encoder 6-pin JST-PH header",
        pins={"1": "M1_P", "2": "M1_N", "3": "GND", "4": "5V", "5": "M1B", "6": "M1A"},
        # Pin 1 at (143.0, 81.0) rotated 270 deg centers pins 1..6 at (143.0, 86.0)
        pcb_pos=(143.0, 81.0, 270.0),
        sch_block="MOTOR", sch_pos=(762.0, 86.36, 0.0),
    ),
    ComponentSpec(
        ref="M2", value="MOTOR_L_6P", sym_type="BOX:Conn_Motor_Enc_6P",
        footprint="JST_PH_B6B-PH-K_1x06_P2.00mm_Vertical",
        mpn="B6B-PH-K-S(LF)(SN)", manufacturer="JST", lcsc="C131339",
        datasheet="https://www.jst-mfg.com/product/pdf/eng/ePH.pdf",
        description="Left GB37-520 geared motor + quadrature Hall encoder 6-pin JST-PH header",
        pins={"1": "M2_P", "2": "M2_N", "3": "GND", "4": "5V", "5": "M2B", "6": "M2A"},
        # Pin 1 at (143.0, 103.0) rotated 270 deg centers pins 1..6 at (143.0, 108.0)
        pcb_pos=(143.0, 103.0, 270.0),
        sch_block="MOTOR", sch_pos=(762.0, 187.96, 0.0),
    ),

    # --- Resistors (R0..R11: 12) ---
    ComponentSpec(
        ref="R0", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 thick-film resistor, Q1 gate pull-up to VM",
        pins={"1": "VM", "2": "Q1_G"},
        pcb_pos=(115.5, 117.5, 0.0),
        sch_block="POWER", sch_pos=(116.84, 127.0, 0.0),
    ),
    ComponentSpec(
        ref="R1", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 current-limiting resistor for VM indicator LED D1",
        pins={"1": "VM", "2": "D1_A"},
        pcb_pos=(83.5, 67.5, 0.0),
        sch_block="POWER", sch_pos=(182.88, 203.2, 0.0),
    ),
    ComponentSpec(
        ref="R2", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 current-limiting resistor for 5V indicator LED D2",
        pins={"1": "5V", "2": "D2_A"},
        pcb_pos=(83.5, 77.0, 0.0),
        sch_block="POWER", sch_pos=(243.84, 203.2, 0.0),
    ),
    ComponentSpec(
        ref="R3", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 cathode bias resistor for TL431 UVLO 2.5V reference",
        pins={"1": "VM", "2": "UVLO_VREF"},
        pcb_pos=(135.5, 72.5, 0.0),
        sch_block="POWER", sch_pos=(66.04, 198.12, 0.0),
    ),
    ComponentSpec(
        ref="R4", value="1M", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1004T5E", manufacturer="UNI-ROYAL", lcsc="C22935",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="1MOhm 1% 0603 positive-feedback hysteresis resistor for LM321 UVLO",
        pins={"1": "ON", "2": "UVLO_INP"},
        pcb_pos=(122.0, 76.5, 0.0),
        sch_block="POWER", sch_pos=(121.92, 203.2, 0.0),
    ),
    ComponentSpec(
        ref="R5", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 upper UVLO battery sense divider resistor",
        pins={"1": "UVLO_VM", "2": "UVLO_INP"},
        pcb_pos=(122.0, 80.0, 0.0),
        sch_block="POWER", sch_pos=(66.04, 172.72, 0.0),
    ),
    ComponentSpec(
        ref="R6", value="3.9K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF3901T5E", manufacturer="UNI-ROYAL", lcsc="C22986",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="3.9kOhm 1% 0603 lower UVLO battery sense divider resistor (~9.0V cutoff)",
        pins={"1": "UVLO_INP", "2": "GND"},
        pcb_pos=(127.5, 81.5, 0.0),
        sch_block="POWER", sch_pos=(121.92, 223.52, 0.0),
    ),
    ComponentSpec(
        ref="R7", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 pull-up assistance resistor on UVLO output ON",
        pins={"1": "VM", "2": "ON"},
        pcb_pos=(127.5, 72.5, 0.0),
        sch_block="POWER", sch_pos=(182.88, 162.56, 0.0),
    ),
    ComponentSpec(
        ref="R8", value="1K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1001T5E", manufacturer="UNI-ROYAL", lcsc="C21190",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="1kOhm 1% 0603 series protection resistor from HS0038B IR_RAW to PA4",
        pins={"1": "PA4", "2": "IR_RAW"},
        pcb_pos=(74.0, 73.0, 0.0),
        sch_block="SENSORS", sch_pos=(665.48, 487.68, 0.0),
    ),
    ComponentSpec(
        ref="R9", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 series resistor for CH340G TX indicator LED D4",
        pins={"1": "5V", "2": "D4_A"},
        pcb_pos=(76.5, 108.0, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 325.12, 0.0),
    ),
    ComponentSpec(
        ref="R10", value="10K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF1002T5E", manufacturer="UNI-ROYAL", lcsc="C25804",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="10kOhm 1% 0603 upper battery ADC divider resistor (VM to PA0, ratio 3.3/13.3)",
        pins={"1": "VM", "2": "PA0"},
        pcb_pos=(115.0, 78.0, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 439.42, 0.0),
    ),
    ComponentSpec(
        ref="R11", value="3.3K", sym_type="R", footprint="R_0603_1608Metric",
        mpn="0603WAF3301T5E", manufacturer="UNI-ROYAL", lcsc="C22978",
        datasheet="https://www.yageo.com/upload/media/product/productsearch/datasheet/rchip/PYu-RC_Group_51_RoHS_L_12.pdf",
        description="3.3kOhm 1% 0603 lower battery ADC divider resistor (PA0 to GND)",
        pins={"1": "PA0", "2": "GND"},
        pcb_pos=(115.0, 81.0, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 459.74, 0.0),
    ),

    # --- Capacitors (C1..C16: 16; no C0 in YB-BST01 schematic) ---
    ComponentSpec(
        ref="C1", value="330uF/16V", sym_type="CP", footprint="CP_Elec_6.3x7.7",
        mpn="EEE-FK1C331P", manufacturer="Panasonic", lcsc="C72496",
        datasheet="https://industrial.panasonic.com/cdbs/www-data/pdf/RDE0000/ABA0000C1181.pdf",
        description="330uF 16V SMD aluminum electrolytic bulk capacitor on VM rail, 6.3x7.7mm",
        pins={"1": "VM", "2": "GND"},
        pcb_pos=(134.5, 110.8, 0.0),
        sch_block="POWER", sch_pos=(182.88, 111.76, 0.0),
    ),
    ComponentSpec(
        ref="C2", value="330uF/16V", sym_type="CP", footprint="CP_Elec_6.3x7.7",
        mpn="EEE-FK1C331P", manufacturer="Panasonic", lcsc="C72496",
        datasheet="https://industrial.panasonic.com/cdbs/www-data/pdf/RDE0000/ABA0000C1181.pdf",
        description="330uF 16V SMD aluminum electrolytic output capacitor on 5V rail, 6.3x7.7mm",
        pins={"1": "5V", "2": "GND"},
        pcb_pos=(78.5, 82.0, 0.0),
        sch_block="POWER", sch_pos=(182.88, 134.62, 0.0),
    ),
    ComponentSpec(
        ref="C3", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 decoupling capacitor on 5V rail",
        pins={"1": "5V", "2": "GND"},
        pcb_pos=(127.2, 108.5, 0.0),
        sch_block="POWER", sch_pos=(243.84, 134.62, 0.0),
    ),
    ComponentSpec(
        ref="C4", value="330uF/16V", sym_type="CP", footprint="CP_Elec_6.3x7.7",
        mpn="EEE-FK1C331P", manufacturer="Panasonic", lcsc="C72496",
        datasheet="https://industrial.panasonic.com/cdbs/www-data/pdf/RDE0000/ABA0000C1181.pdf",
        description="330uF 16V SMD electrolytic hold-up capacitor on UVLO_VM sense node, 6.3x7.7mm",
        pins={"1": "UVLO_VM", "2": "GND"},
        pcb_pos=(78.5, 91.0, 0.0),
        sch_block="POWER", sch_pos=(66.04, 132.08, 0.0),
    ),
    ComponentSpec(
        ref="C5", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 bypass capacitor on TL431 UVLO_VREF",
        pins={"1": "UVLO_VREF", "2": "GND"},
        pcb_pos=(135.5, 80.5, 0.0),
        sch_block="POWER", sch_pos=(66.04, 243.84, 0.0),
    ),
    ComponentSpec(
        ref="C6", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 filter capacitor on LM321 UVLO_INP",
        pins={"1": "UVLO_INP", "2": "GND"},
        pcb_pos=(122.0, 83.0, 0.0),
        sch_block="POWER", sch_pos=(121.92, 243.84, 0.0),
    ),
    ComponentSpec(
        ref="C7", value="1uF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10A105KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C15849",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10A105KB8NNNC.pdf",
        description="1uF 25V X5R 0603 bulk decoupling capacitor near CH340G VCC",
        pins={"1": "5V", "2": "GND"},
        pcb_pos=(66.5, 110.5, 0.0),
        sch_block="USB_ISP", sch_pos=(121.92, 325.12, 0.0),
    ),
    ComponentSpec(
        ref="C8", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 high-frequency decoupling capacitor near CH340G VCC",
        pins={"1": "5V", "2": "GND"},
        pcb_pos=(71.5, 110.5, 0.0),
        sch_block="USB_ISP", sch_pos=(165.1, 325.12, 0.0),
    ),
    ComponentSpec(
        ref="C9", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 internal 3.3V regulator bypass capacitor on CH340G V3",
        pins={"1": "U0_V3", "2": "GND"},
        pcb_pos=(59.5, 125.0, 0.0),
        sch_block="USB_ISP", sch_pos=(121.92, 444.5, 0.0),
    ),
    ComponentSpec(
        ref="C10", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 AC coupling capacitor from CH340_DTR to MCU NRST (RES)",
        pins={"1": "CH340_DTR", "2": "RES"},
        pcb_pos=(77.5, 121.5, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 396.24, 0.0),
    ),
    ComponentSpec(
        ref="C11", value="30pF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10C300JB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1659",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10C300JB8NNNC.pdf",
        description="30pF 50V C0G 0603 crystal load capacitor on XTAL_XO",
        pins={"1": "XTAL_XO", "2": "GND"},
        pcb_pos=(64.0, 134.0, 0.0),
        sch_block="USB_ISP", sch_pos=(66.04, 467.36, 0.0),
    ),
    ComponentSpec(
        ref="C12", value="30pF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10C300JB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1659",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10C300JB8NNNC.pdf",
        description="30pF 50V C0G 0603 crystal load capacitor on XTAL_XI",
        pins={"1": "XTAL_XI", "2": "GND"},
        pcb_pos=(72.5, 134.0, 0.0),
        sch_block="USB_ISP", sch_pos=(66.04, 487.68, 0.0),
    ),
    ComponentSpec(
        ref="C13", value="470uF/10V", sym_type="CP", footprint="CP_Elec_6.3x7.7",
        mpn="EEE-FK1A471P", manufacturer="Panasonic", lcsc="C134747",
        datasheet="https://industrial.panasonic.com/cdbs/www-data/pdf/RDE0000/ABA0000C1181.pdf",
        description="470uF 10V SMD electrolytic input bulk capacitor near AMS1117-3.3, 6.3x7.7mm",
        pins={"1": "5V", "2": "GND"},
        pcb_pos=(78.5, 100.0, 0.0),
        sch_block="POWER", sch_pos=(182.88, 180.34, 0.0),
    ),
    ComponentSpec(
        ref="C14", value="470uF/10V", sym_type="CP", footprint="CP_Elec_6.3x7.7",
        mpn="EEE-FK1A471P", manufacturer="Panasonic", lcsc="C134747",
        datasheet="https://industrial.panasonic.com/cdbs/www-data/pdf/RDE0000/ABA0000C1181.pdf",
        description="470uF 10V SMD electrolytic output bulk capacitor on 3.3V rail, 6.3x7.7mm",
        pins={"1": "3.3V", "2": "GND"},
        pcb_pos=(127.5, 67.5, 0.0),
        sch_block="POWER", sch_pos=(243.84, 180.34, 0.0),
    ),
    ComponentSpec(
        ref="C15", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 high-frequency decoupling capacitor on 3.3V rail",
        pins={"1": "3.3V", "2": "GND"},
        pcb_pos=(115.0, 75.0, 0.0),
        sch_block="POWER", sch_pos=(243.84, 243.84, 0.0),
    ),
    ComponentSpec(
        ref="C16", value="100nF", sym_type="C", footprint="C_0603_1608Metric",
        mpn="CL10B104KB8NNNC", manufacturer="Samsung Electro-Mechanics", lcsc="C1591",
        datasheet="https://www.samsungsem.com/resources/file/global/product/mlcc/CL10B104KB8NNNC.pdf",
        description="100nF 50V X7R 0603 ADC anti-aliasing filter capacitor on PA0",
        pins={"1": "PA0", "2": "GND"},
        pcb_pos=(115.0, 84.0, 0.0),
        sch_block="USB_ISP", sch_pos=(218.44, 480.06, 0.0),
    ),
]

assert len(COMPONENTS) == 59, f"Expected 59 electrical RefDes, got {len(COMPONENTS)}"

# 4x M3 mechanical mounting holes at (+-44.0, +-34.0) mm relative to board center (100.0, 100.0)
MOUNTING_HOLES: List[Tuple[str, float, float]] = [
    ("H1", 56.0,  66.0),
    ("H2", 144.0, 66.0),
    ("H3", 56.0,  134.0),
    ("H4", 144.0, 134.0),
]

# Track width classes (mm) by net name
HIGH_CURRENT_1MM_NETS = {
    "BATT_POS", "BATT_NEG", "VM", "5V_REG", "5V_FUSED",
    "M1_P", "M1_N", "M2_P", "M2_N",
}
POWER_0P8MM_NETS = {"5V", "3.3V"}
MEDIUM_0P5MM_NETS = {"USB_VBUS", "UVLO_VM"}
USB_XTAL_0P3MM_NETS = {"USB_DM", "USB_DP", "XTAL_XI", "XTAL_XO", "U0_V3", "ON", "Q1_G"}
