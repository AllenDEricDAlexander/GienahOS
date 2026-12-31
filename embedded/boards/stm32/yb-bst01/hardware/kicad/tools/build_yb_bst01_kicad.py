#!/usr/bin/env python3
"""Deterministic KiCad 10.0.8 generator for YB-BST01 Two-Wheel Balance Car (VER:3.0).

Generates:
  - fp-lib-table, sym-lib-table, yb-bst01.kicad_pro
  - footprints.pretty/*.kicad_mod (self-contained footprints + KiCad 10 3D STEP paths)
  - yb-bst01.kicad_sym & yb-bst01.kicad_sch (all 59 RefDes, 5 functional blocks, PWR_FLAGs, NCs)
  - yb-bst01.kicad_pcb (95x75mm R3.0mm outline, 59 components + H1..H4 M3 holes,
    100% collision-free 2-layer octolinear routing + GND pours refilled by kicad-cli 10.0.8)
"""
from __future__ import annotations

import heapq
import json
import math
import re
import shutil
import subprocess
import sys
import uuid
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

TOOLS_DIR = Path(__file__).resolve().parent
KICAD_DIR = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

from yb_bst01_data import (  # noqa: E402
    BOX_SYMBOLS,
    COMPONENTS,
    ComponentSpec,
    HIGH_CURRENT_1MM_NETS,
    MEDIUM_0P5MM_NETS,
    MOUNTING_HOLES,
    POWER_0P8MM_NETS,
    PinDef,
    USB_XTAL_0P3MM_NETS,
)

UUID_NS = uuid.UUID("7b8e4c1a-29f3-4d61-9a52-18c0e5b47301")
STOCK_FP_ROOT = Path("/Applications/KiCad/KiCad.app/Contents/SharedSupport/footprints")
KICAD_CLI = Path("/opt/homebrew/bin/kicad-cli")

# Board geometry (mm)
BOARD_CX, BOARD_CY = 100.0, 100.0
BOARD_W, BOARD_H = 95.0, 75.0
BOARD_X0, BOARD_X1 = BOARD_CX - BOARD_W / 2.0, BOARD_CX + BOARD_W / 2.0  # 52.5 .. 147.5
BOARD_Y0, BOARD_Y1 = BOARD_CY - BOARD_H / 2.0, BOARD_CY + BOARD_H / 2.0  # 62.5 .. 137.5
CORNER_R = 3.0


def det_uuid(key: str) -> str:
    return str(uuid.uuid5(UUID_NS, key))


def fmt(val: float) -> str:
    v = round(val, 6)
    if abs(v) < 1e-9:
        v = 0.0
    s = f"{v:.4f}".rstrip("0").rstrip(".")
    return s if s else "0"


# ---------------------------------------------------------------------------
# Minimal exact S-expression parser & serializer for KiCad .kicad_mod files
# ---------------------------------------------------------------------------

def parse_sexp(text: str) -> list:
    tokens = re.findall(r'"(?:\\.|[^"\\])*"|\(|\)|[^\s()]+', text)
    stack: List[list] = [[]]
    for tok in tokens:
        if tok == "(":
            node: list = []
            stack[-1].append(node)
            stack.append(node)
        elif tok == ")":
            stack.pop()
        else:
            stack[-1].append(tok)
    return stack[0][0]


def unquote(tok: str) -> str:
    if isinstance(tok, str) and len(tok) >= 2 and tok[0] == '"' and tok[-1] == '"':
        return tok[1:-1].replace('\\"', '"').replace("\\\\", "\\")
    return str(tok)


def quote(s: str) -> str:
    escaped = s.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def dump_sexp(node, indent: int = 0) -> str:
    if not isinstance(node, list):
        return str(node)
    if not node:
        return "()"
    head = str(node[0])
    # Compact single-line nodes for short leaf expressions
    if all(not isinstance(x, list) for x in node) and len(node) <= 8:
        return "(" + " ".join(str(x) for x in node) + ")"
    if head in ("pts", "xy", "at", "size", "drill", "offset", "scale", "rotate", "layers", "font", "stroke", "fill", "net"):
        return "(" + " ".join(dump_sexp(x, 0) for x in node) + ")"
    pad = "\t" * indent
    parts = [f"{pad}({head}"]
    inline_scalars = []
    sublists = []
    seen_list = False
    for child in node[1:]:
        if not isinstance(child, list) and not seen_list:
            inline_scalars.append(str(child))
        else:
            seen_list = True
            sublists.append(child)
    if inline_scalars:
        parts[0] += " " + " ".join(inline_scalars)
    if not sublists:
        return parts[0] + ")"
    lines = [parts[0]]
    for child in sublists:
        if isinstance(child, list):
            lines.append(dump_sexp(child, indent + 1))
        else:
            lines.append("\t" * (indent + 1) + str(child))
    lines.append(f"{pad})")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Step 1: Build self-contained project footprint library `footprints.pretty/`
# ---------------------------------------------------------------------------

STOCK_FP_SOURCES: Dict[str, str] = {
    "SOIC-16_3.9x9.9mm_P1.27mm": "Package_SO.pretty/SOIC-16_3.9x9.9mm_P1.27mm.kicad_mod",
    "TO-252-2": "Package_TO_SOT_SMD.pretty/TO-252-2.kicad_mod",
    "SOT-23-5": "Package_TO_SOT_SMD.pretty/SOT-23-5.kicad_mod",
    "SOT-23": "Package_TO_SOT_SMD.pretty/SOT-23.kicad_mod",
    "SOT-223-3_TabPin2": "Package_TO_SOT_SMD.pretty/SOT-223-3_TabPin2.kicad_mod",
    "D_SMA": "Diode_SMD.pretty/D_SMA.kicad_mod",
    "LED_0603_1608Metric": "LED_SMD.pretty/LED_0603_1608Metric.kicad_mod",
    "Fuse_1206_3216Metric": "Fuse.pretty/Fuse_1206_3216Metric.kicad_mod",
    "Crystal_HC49-U_Vertical": "Crystal.pretty/Crystal_HC49-U_Vertical.kicad_mod",
    "USB_Micro-B_Molex-105017-0001": "Connector_USB.pretty/USB_Micro-B_Molex-105017-0001.kicad_mod",
    "BarrelJack_Horizontal": "Connector_BarrelJack.pretty/BarrelJack_Horizontal.kicad_mod",
    "JST_XH_S2B-XH-A_1x02_P2.50mm_Horizontal": "Connector_JST.pretty/JST_XH_S2B-XH-A_1x02_P2.50mm_Horizontal.kicad_mod",
    "JST_PH_B6B-PH-K_1x06_P2.00mm_Vertical": "Connector_JST.pretty/JST_PH_B6B-PH-K_1x06_P2.00mm_Vertical.kicad_mod",
    "PinSocket_1x04_P2.54mm_Vertical": "Connector_PinSocket_2.54mm.pretty/PinSocket_1x04_P2.54mm_Vertical.kicad_mod",
    "PinSocket_1x08_P2.54mm_Vertical": "Connector_PinSocket_2.54mm.pretty/PinSocket_1x08_P2.54mm_Vertical.kicad_mod",
    "PinHeader_1x20_P2.54mm_Vertical": "Connector_PinHeader_2.54mm.pretty/PinHeader_1x20_P2.54mm_Vertical.kicad_mod",
    "PinHeader_2x04_P2.54mm_Vertical": "Connector_PinHeader_2.54mm_Vertical.kicad_mod",
    "R_0603_1608Metric": "Resistor_SMD.pretty/R_0603_1608Metric.kicad_mod",
    "C_0603_1608Metric": "Capacitor_SMD.pretty/C_0603_1608Metric.kicad_mod",
    "CP_Elec_6.3x7.7": "Capacitor_SMD.pretty/CP_Elec_6.3x7.7.kicad_mod",
    "Vishay_MOLD-3Pin": "OptoDevice.pretty/Vishay_MOLD-3Pin.kicad_mod",
}
STOCK_FP_SOURCES["PinHeader_2x04_P2.54mm_Vertical"] = (
    "Connector_PinHeader_2.54mm.pretty/PinHeader_2x04_P2.54mm_Vertical.kicad_mod"
)


def make_bluepill_footprint() -> str:
    """2x20P 2.54mm female socket, 15.24mm row spacing, DIP-40 CCW pin numbering."""
    pads = []
    # Left row 1..20: X = -7.62, Y = -24.13 + (k-1)*2.54
    for k in range(1, 21):
        y = -24.13 + (k - 1) * 2.54
        shape = "rect" if k == 1 else "circle"
        pads.append(
            f'\t(pad "{k}" thru_hole {shape} (at -7.62 {fmt(y)}) (size 1.7 1.7) (drill 1.0) (layers "*.Cu" "*.Mask"))'
        )
    # Right row 21..40: DIP-40 CCW -> 21 at (+7.62, +24.13) up to 40 at (+7.62, -24.13)
    for k in range(21, 41):
        idx_from_bottom = k - 21
        y = 24.13 - idx_from_bottom * 2.54
        pads.append(
            f'\t(pad "{k}" thru_hole circle (at 7.62 {fmt(y)}) (size 1.7 1.7) (drill 1.0) (layers "*.Cu" "*.Mask"))'
        )
    pads_str = "\n".join(pads)
    return f"""(footprint "BluePill_STM32F103C8T6_2x20_P2.54mm_Row15.24mm"
\t(version 20260206)
\t(generator "yb_bst01_generator")
\t(generator_version "10.0")
\t(layer "F.Cu")
\t(descr "STM32F103C8T6 BluePill carrier socket 2x20P P2.54mm Row15.24mm")
\t(tags "STM32 BluePill 2x20 15.24mm")
\t(property "Reference" "REF**"
\t\t(at 0 -27.2 0)
\t\t(layer "F.SilkS")
\t\t(effects (font (size 1 1) (thickness 0.15)))
\t)
\t(property "Value" "BluePill_STM32F103C8T6"
\t\t(at 0 0 0)
\t\t(layer "F.Fab")
\t\t(effects (font (size 1 1) (thickness 0.15)))
\t)
\t(attr through_hole)
\t(duplicate_pad_numbers_are_jumpers no)
\t(fp_rect (start -6.2 -26.0) (end 6.2 26.0) (stroke (width 0.12) (type solid)) (fill no) (layer "F.SilkS"))
\t(fp_line (start -2.5 26.0) (end -2.5 24.5) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
\t(fp_line (start 2.5 26.0) (end 2.5 24.5) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
\t(fp_line (start -2.5 24.5) (end 2.5 24.5) (stroke (width 0.12) (type solid)) (layer "F.SilkS"))
\t(fp_rect (start -8.85 -26.4) (end 8.85 26.4) (stroke (width 0.1) (type solid)) (fill no) (layer "F.Fab"))
\t(fp_rect (start -8.86 -26.6) (end 8.86 26.6) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))
{pads_str}
\t(model "${{KICAD10_3DMODEL_DIR}}/Connector_PinSocket_2.54mm.3dshapes/PinSocket_1x20_P2.54mm_Vertical.step"
\t\t(offset (xyz -7.62 24.13 0))
\t\t(scale (xyz 1 1 1))
\t\t(rotate (xyz 0 0 0))
\t)
\t(model "${{KICAD10_3DMODEL_DIR}}/Connector_PinSocket_2.54mm.3dshapes/PinSocket_1x20_P2.54mm_Vertical.step"
\t\t(offset (xyz 7.62 24.13 0))
\t\t(scale (xyz 1 1 1))
\t\t(rotate (xyz 0 0 0))
\t)
\t(embedded_fonts no)
)
"""


def make_tb6612_footprint() -> str:
    """2x8P 2.54mm female socket, 15.24mm row spacing, DIP-16 CCW pin numbering."""
    pads = []
    for k in range(1, 9):
        y = -8.89 + (k - 1) * 2.54
        shape = "rect" if k == 1 else "circle"
        pads.append(
            f'\t(pad "{k}" thru_hole {shape} (at -7.62 {fmt(y)}) (size 1.7 1.7) (drill 1.0) (layers "*.Cu" "*.Mask"))'
        )
    for k in range(9, 17):
        y = 8.89 - (k - 9) * 2.54
        pads.append(
            f'\t(pad "{k}" thru_hole circle (at 7.62 {fmt(y)}) (size 1.7 1.7) (drill 1.0) (layers "*.Cu" "*.Mask"))'
        )
    pads_str = "\n".join(pads)
    return f"""(footprint "TB6612FNG_Module_2x08_P2.54mm_Row15.24mm"
\t(version 20260206)
\t(generator "yb_bst01_generator")
\t(generator_version "10.0")
\t(layer "F.Cu")
\t(descr "TB6612FNG Dual Motor Driver carrier socket 2x8P P2.54mm Row15.24mm")
\t(tags "TB6612FNG Motor Driver 2x08 15.24mm")
\t(property "Reference" "REF**"
\t\t(at 0 -11.4 0)
\t\t(layer "F.SilkS")
\t\t(effects (font (size 0.9 0.9) (thickness 0.14)))
\t)
\t(property "Value" "TB6612FNG_Module"
\t\t(at 0 0 0)
\t\t(layer "F.Fab")
\t\t(effects (font (size 1 1) (thickness 0.15)))
\t)
\t(attr through_hole)
\t(duplicate_pad_numbers_are_jumpers no)
\t(fp_rect (start -6.1 -10.2) (end 6.1 10.2) (stroke (width 0.12) (type solid)) (fill no) (layer "F.SilkS"))
\t(fp_rect (start -9.0 -10.3) (end 9.0 10.3) (stroke (width 0.1) (type solid)) (fill no) (layer "F.Fab"))
\t(fp_rect (start -9.3 -10.5) (end 9.3 10.5) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))
{pads_str}
\t(model "${{KICAD10_3DMODEL_DIR}}/Connector_PinSocket_2.54mm.3dshapes/PinSocket_1x08_P2.54mm_Vertical.step"
\t\t(offset (xyz -7.62 8.89 0))
\t\t(scale (xyz 1 1 1))
\t\t(rotate (xyz 0 0 0))
\t)
\t(model "${{KICAD10_3DMODEL_DIR}}/Connector_PinSocket_2.54mm.3dshapes/PinSocket_1x08_P2.54mm_Vertical.step"
\t\t(offset (xyz 7.62 8.89 0))
\t\t(scale (xyz 1 1 1))
\t\t(rotate (xyz 0 0 0))
\t)
\t(embedded_fonts no)
)
"""


def make_sw_9x9_dpdt_footprint() -> str:
    """DPDT switch with DIP-6 CCW numbering (1=NC,2=BATT_POS,3=VM, 4=VM,5=BATT_POS,6=NC) and native 3D STEP."""
    src = (STOCK_FP_ROOT / "Button_Switch_THT.pretty/SW_CK_JS202011CQN_DPDT_Straight.kicad_mod").read_text()
    tree = parse_sexp(src)
    tree[1] = quote("SW_9x9x9_DPDT")
    for item in tree[2:]:
        if isinstance(item, list) and item and item[0] == "property" and unquote(item[1]) == "Value":
            item[2] = quote("SW_9x9x9_DPDT")
    return dump_sexp(tree) + "\n"


def make_mounting_hole_m3_footprint() -> str:
    """Board-only Ø3.2mm M3 mounting hole with Ø6.0mm (R3.0mm) standoff clearance courtyard."""
    return """(footprint "MountingHole_3.2mm_M3"
\t(version 20260206)
\t(generator "yb_bst01_generator")
\t(generator_version "10.0")
\t(layer "F.Cu")
\t(descr "Mounting Hole 3.2mm, M3, R3.0mm standoff clearance")
\t(tags "mountinghole M3")
\t(property "Reference" "REF**"
\t\t(at 0 -3.6 0)
\t\t(layer "F.Fab")
\t\t(hide yes)
\t\t(effects (font (size 0.8 0.8) (thickness 0.12)))
\t)
\t(property "Value" "MountingHole_3.2mm_M3"
\t\t(at 0 3.6 0)
\t\t(layer "F.Fab")
\t\t(hide yes)
\t\t(effects (font (size 0.8 0.8) (thickness 0.12)))
\t)
\t(attr board_only exclude_from_pos_files exclude_from_bom)
\t(duplicate_pad_numbers_are_jumpers no)
\t(fp_circle (center 0 0) (end 3.0 0) (stroke (width 0.12) (type solid)) (fill no) (layer "Cmts.User"))
\t(fp_circle (center 0 0) (end 3.0 0) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))
\t(pad "" np_thru_hole circle (at 0 0) (size 3.2 3.2) (drill 3.2) (layers "*.Cu" "*.Mask"))
\t(embedded_fonts no)
)
"""


def build_footprint_library() -> Dict[str, list]:
    """Populate `footprints.pretty/` and return parsed S-exp trees keyed by footprint name."""
    fp_dir = KICAD_DIR / "footprints.pretty"
    fp_dir.mkdir(parents=True, exist_ok=True)
    trees: Dict[str, list] = {}

    for name, rel in STOCK_FP_SOURCES.items():
        txt = (STOCK_FP_ROOT / rel).read_text()
        tree = parse_sexp(txt)
        tree[1] = quote(name)

        if name == "USB_Micro-B_Molex-105017-0001":
            # Map all shield pads "SH" -> "6" and bind stock Molex Micro-B 3D STEP model present in KiCad 10.0.8
            for item in tree[2:]:
                if isinstance(item, list) and item and item[0] == "pad" and unquote(item[1]) == "SH":
                    item[1] = quote("6")
                elif isinstance(item, list) and item and item[0] == "model":
                    item[1] = quote("${KICAD10_3DMODEL_DIR}/Connector_USB.3dshapes/USB_Micro-B_Molex_47346-0001.step")
                elif isinstance(item, list) and item and item[0] == "property" and unquote(item[1]) == "Reference":
                    for sub in item[3:]:
                        if isinstance(sub, list) and sub and sub[0] == "at":
                            sub[1], sub[2] = "-5.6", "-0.5"

        elif name == "PinHeader_1x20_P2.54mm_Vertical":
            # Trim X courtyard from +-1.77 to +-1.24 and X silkscreen to +-1.18 so J5/J6 sit flush 2.54mm beside U6
            new_items = [tree[0], tree[1]]
            for item in tree[2:]:
                if isinstance(item, list) and item and item[0] in ("fp_line", "fp_rect"):
                    layer = None
                    for sub in item[1:]:
                        if isinstance(sub, list) and sub and sub[0] == "layer":
                            layer = unquote(sub[1])
                    if layer in ("F.CrtYd", "F.SilkS"):
                        continue
                new_items.append(item)
            new_items.append(parse_sexp('(fp_rect (start -1.16 -1.27) (end 1.16 49.53) (stroke (width 0.12) (type solid)) (fill no) (layer "F.SilkS"))'))
            new_items.append(parse_sexp('(fp_rect (start -1.24 -1.5) (end 1.24 49.76) (stroke (width 0.05) (type solid)) (fill no) (layer "F.CrtYd"))'))
            tree = new_items

        out_txt = dump_sexp(tree) + "\n"
        (fp_dir / f"{name}.kicad_mod").write_text(out_txt)
        trees[name] = parse_sexp(out_txt)

    custom_map = {
        "BluePill_STM32F103C8T6_2x20_P2.54mm_Row15.24mm": make_bluepill_footprint(),
        "TB6612FNG_Module_2x08_P2.54mm_Row15.24mm": make_tb6612_footprint(),
        "SW_9x9x9_DPDT": make_sw_9x9_dpdt_footprint(),
        "MountingHole_3.2mm_M3": make_mounting_hole_m3_footprint(),
    }
    for name, txt in custom_map.items():
        (fp_dir / f"{name}.kicad_mod").write_text(txt)
        trees[name] = parse_sexp(txt)

    return trees


# ---------------------------------------------------------------------------
# Step 2: Build Schematic Symbols (`yb-bst01.kicad_sym`) & Schematic (`yb-bst01.kicad_sch`)
# ---------------------------------------------------------------------------

def build_two_pin_symbol(name: str, ref_prefix: str, kind: str) -> Tuple[str, Dict[str, Tuple[float, float, int]]]:
    """Build a 2-pin horizontal symbol (pin 1 at (-5.08, 0), pin 2 at (+5.08, 0) in sym coords)."""
    if kind == "R":
        gfx = '(rectangle (start -2.54 -1.016) (end 2.54 1.016) (stroke (width 0.254) (type default)) (fill (type none)))'
        p1_len, p2_len = 2.54, 2.54
        p1_name, p2_name = "~", "~"
    elif kind == "C":
        gfx = (
            '(polyline (pts (xy -0.635 -1.905) (xy -0.635 1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))'
            '(polyline (pts (xy 0.635 -1.905) (xy 0.635 1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))'
        )
        p1_len, p2_len = 4.445, 4.445
        p1_name, p2_name = "~", "~"
    elif kind == "CP":
        gfx = (
            '(polyline (pts (xy -0.635 -1.905) (xy -0.635 1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))'
            '(polyline (pts (xy 0.635 -1.905) (xy 0.635 1.905)) (stroke (width 0.3048) (type default)) (fill (type none)))'
            '(polyline (pts (xy -2.286 1.27) (xy -1.27 1.27)) (stroke (width 0.2032) (type default)) (fill (type none)))'
            '(polyline (pts (xy -1.778 0.762) (xy -1.778 1.778)) (stroke (width 0.2032) (type default)) (fill (type none)))'
        )
        p1_len, p2_len = 4.445, 4.445
        p1_name, p2_name = "+", "-"
    elif kind in ("D", "LED"):
        # KiCad standard: Pin 1 = K (left bar at -1.27), Pin 2 = A (right triangle base at +1.27)
        arrows = ""
        if kind == "LED":
            arrows = (
                '(polyline (pts (xy -0.508 1.778) (xy -1.778 3.048)) (stroke (width 0.2032) (type default)) (fill (type none)))'
                '(polyline (pts (xy 0.508 1.778) (xy -0.762 3.048)) (stroke (width 0.2032) (type default)) (fill (type none)))'
            )
        gfx = (
            '(polyline (pts (xy -1.27 -1.27) (xy -1.27 1.27)) (stroke (width 0.254) (type default)) (fill (type none)))'
            '(polyline (pts (xy 1.27 -1.27) (xy 1.27 1.27) (xy -1.27 0) (xy 1.27 -1.27)) (stroke (width 0.254) (type default)) (fill (type none)))'
            + arrows
        )
        p1_len, p2_len = 3.81, 3.81
        p1_name, p2_name = "K", "A"
    elif kind == "FUSE":
        gfx = (
            '(rectangle (start -2.54 -1.016) (end 2.54 1.016) (stroke (width 0.254) (type default)) (fill (type none)))'
            '(polyline (pts (xy -2.54 0) (xy 2.54 0)) (stroke (width 0.2032) (type default)) (fill (type none)))'
        )
        p1_len, p2_len = 2.54, 2.54
        p1_name, p2_name = "~", "~"
    elif kind == "XTAL":
        gfx = (
            '(rectangle (start -0.762 -1.905) (end 0.762 1.905) (stroke (width 0.254) (type default)) (fill (type none)))'
            '(polyline (pts (xy -1.524 -1.524) (xy -1.524 1.524)) (stroke (width 0.254) (type default)) (fill (type none)))'
            '(polyline (pts (xy 1.524 -1.524) (xy 1.524 1.524)) (stroke (width 0.254) (type default)) (fill (type none)))'
        )
        p1_len, p2_len = 3.556, 3.556
        p1_name, p2_name = "1", "2"
    else:
        raise ValueError(f"Unknown 2-pin symbol kind: {kind}")

    sym = f"""\t(symbol "{name}"
\t\t(pin_names (offset 0.508) hide)
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(property "Reference" "{ref_prefix}" (at 0 3.048 0) (effects (font (size 1.27 1.27))))
\t\t(property "Value" "{name}" (at 0 -3.048 0) (effects (font (size 1.1 1.1))))
\t\t(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(symbol "{name}_0_1"
\t\t\t{gfx}
\t\t)
\t\t(symbol "{name}_1_1"
\t\t\t(pin passive line (at -5.08 0 0) (length {fmt(p1_len)}) (name "{p1_name}" (effects (font (size 1.0 1.0)))) (number "1" (effects (font (size 1.0 1.0)))))
\t\t\t(pin passive line (at 5.08 0 180) (length {fmt(p2_len)}) (name "{p2_name}" (effects (font (size 1.0 1.0)))) (number "2" (effects (font (size 1.0 1.0)))))
\t\t)
\t\t(embedded_fonts no)
\t)"""
    # Local pin map: pin_num -> (px_sym, py_sym, side_dir: -1 for left, +1 for right)
    return sym, {"1": (-5.08, 0.0, -1), "2": (5.08, 0.0, 1)}


def build_three_pin_active_symbol(name: str, kind: str) -> Tuple[str, Dict[str, Tuple[float, float, int]]]:
    """3-pin SOT-23 active symbol (NMOS SI2306: 1=G,2=S,3=D; TL431: 1=REF,2=K,3=A)."""
    if kind == "NMOS":
        pdefs = [
            ("1", "G", "input",   -7.62,  0.0,   0),
            ("3", "D", "passive",  7.62,  2.54, 180),
            ("2", "S", "passive",  7.62, -2.54, 180),
        ]
    elif kind == "TL431":
        pdefs = [
            ("1", "REF", "input",   -7.62,  0.0,   0),
            ("2", "K",   "passive",  7.62,  2.54, 180),
            ("3", "A",   "passive",  7.62, -2.54, 180),
        ]
    else:
        raise ValueError(kind)

    pin_lines = []
    pin_map: Dict[str, Tuple[float, float, int]] = {}
    for num, pname, etype, px, py, ang in pdefs:
        pin_lines.append(
            f'\t\t\t(pin {etype} line (at {fmt(px)} {fmt(py)} {ang}) (length 2.54) (name "{pname}" (effects (font (size 1.0 1.0)))) (number "{num}" (effects (font (size 0.9 0.9)))))'
        )
        pin_map[num] = (px, py, -1 if px < 0 else 1)

    sym = f"""\t(symbol "{name}"
\t\t(pin_names (offset 0.6))
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(property "Reference" "Q" (at 0 6.35 0) (effects (font (size 1.27 1.27))))
\t\t(property "Value" "{name}" (at 0 -6.35 0) (effects (font (size 1.1 1.1))))
\t\t(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(symbol "{name}_0_1"
\t\t\t(rectangle (start -5.08 -5.08) (end 5.08 5.08) (stroke (width 0.254) (type default)) (fill (type background)))
\t\t)
\t\t(symbol "{name}_1_1"
{chr(10).join(pin_lines)}
\t\t)
\t\t(embedded_fonts no)
\t)"""
    return sym, pin_map


def build_box_symbol(name: str, ref_prefix: str, pins: List[PinDef]) -> Tuple[str, Dict[str, Tuple[float, float, int]]]:
    """Build rectangular IC/Module/Connector box symbol on exact 2.54mm/5.08mm pitch."""
    left_pins = [p for p in pins if p.side == "L"]
    right_pins = [p for p in pins if p.side == "R"]
    nrows = max(len(left_pins), len(right_pins), 1)
    pitch = 5.08  # generous 200 mil vertical pin spacing for crisp non-overlapping labels
    half_w = 12.7 if len(name) > 12 or (left_pins and right_pins) else 8.89
    top_y = 0.0
    bot_y = -(nrows + 1) * pitch

    pin_lines = []
    pin_map: Dict[str, Tuple[float, float, int]] = {}
    for idx, p in enumerate(left_pins):
        py = -(idx + 1) * pitch
        px = -(half_w + 5.08)
        pin_lines.append(
            f'\t\t\t(pin {p.etype} line (at {fmt(px)} {fmt(py)} 0) (length 5.08) (name "{p.name}" (effects (font (size 1.1 1.1)))) (number "{p.number}" (effects (font (size 1.0 1.0)))))'
        )
        pin_map[p.number] = (px, py, -1)

    for idx, p in enumerate(right_pins):
        py = -(idx + 1) * pitch
        px = half_w + 5.08
        pin_lines.append(
            f'\t\t\t(pin {p.etype} line (at {fmt(px)} {fmt(py)} 180) (length 5.08) (name "{p.name}" (effects (font (size 1.1 1.1)))) (number "{p.number}" (effects (font (size 1.0 1.0)))))'
        )
        pin_map[p.number] = (px, py, 1)

    sym = f"""\t(symbol "{name}"
\t\t(pin_names (offset 0.8))
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(property "Reference" "{ref_prefix}" (at 0 3.81 0) (effects (font (size 1.27 1.27))))
\t\t(property "Value" "{name}" (at 0 1.524 0) (effects (font (size 1.1 1.1))))
\t\t(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(symbol "{name}_0_1"
\t\t\t(rectangle (start {fmt(-half_w)} {fmt(top_y)}) (end {fmt(half_w)} {fmt(bot_y)}) (stroke (width 0.254) (type default)) (fill (type background)))
\t\t)
\t\t(symbol "{name}_1_1"
{chr(10).join(pin_lines)}
\t\t)
\t\t(embedded_fonts no)
\t)"""
    return sym, pin_map


def build_power_rail_symbol(sname: str, rail: str) -> str:
    return f"""\t(symbol "{sname}"
\t\t(power)
\t\t(pin_numbers (hide yes))
\t\t(pin_names (offset 0) (hide yes))
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(property "Reference" "#PWR" (at 0 -3.81 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Value" "{rail}" (at 0 3.556 0) (effects (font (size 1.0 1.0))))
\t\t(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Description" "Power rail symbol {rail}" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "ki_keywords" "global power" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(symbol "{sname}_0_1"
\t\t\t(polyline (pts (xy -0.762 1.27) (xy 0 2.54)) (stroke (width 0.2) (type default)) (fill (type none)))
\t\t\t(polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0.2) (type default)) (fill (type none)))
\t\t\t(polyline (pts (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0.2) (type default)) (fill (type none)))
\t\t)
\t\t(symbol "{sname}_1_1"
\t\t\t(pin power_in line (at 0 0 90) (length 0) (name "{rail}" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
\t\t)
\t\t(embedded_fonts no)
\t)"""


def build_pwr_flag_symbol() -> str:
    return """\t(symbol "PWR_FLAG"
\t\t(power)
\t\t(pin_numbers (hide yes))
\t\t(pin_names (offset 0) (hide yes))
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(property "Reference" "#FLG" (at 0 1.905 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Value" "PWR_FLAG" (at 0 3.81 0) (effects (font (size 1.0 1.0))))
\t\t(property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Description" "Special symbol for telling ERC where power comes from" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "ki_keywords" "flag power" (at 0 0 0) (effects (font (size 1.27 1.27)) hide))
\t\t(symbol "PWR_FLAG_0_0"
\t\t\t(pin power_out line (at 0 0 90) (length 0) (name "pwr" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
\t\t)
\t\t(symbol "PWR_FLAG_0_1"
\t\t\t(polyline (pts (xy 0 0) (xy 0 1.27) (xy -1.016 1.905) (xy 0 2.54) (xy 1.016 1.905) (xy 0 1.27)) (stroke (width 0.2) (type default)) (fill (type none)))
\t\t)
\t\t(embedded_fonts no)
\t)"""


def build_symbols_and_schematic() -> None:
    """Write `yb-bst01.kicad_sym` and `yb-bst01.kicad_sch`."""
    sym_defs: Dict[str, str] = {}
    pin_maps: Dict[str, Dict[str, Tuple[float, float, int]]] = {}

    two_pin_specs = [
        ("R", "R", "R"),
        ("C", "C", "C"),
        ("CP", "C", "CP"),
        ("D", "D", "D"),
        ("LED", "D", "LED"),
        ("FUSE", "F", "FUSE"),
        ("XTAL", "Y", "XTAL"),
    ]
    for sname, rpref, kind in two_pin_specs:
        s, pm = build_two_pin_symbol(sname, rpref, kind)
        sym_defs[sname] = s
        pin_maps[sname] = pm

    for sname in ("NMOS", "TL431"):
        s, pm = build_three_pin_active_symbol(sname, sname)
        sym_defs[sname] = s
        pin_maps[sname] = pm

    ref_prefix_for_box = {
        "CH340G": "U", "LM78M05": "U", "AMS1117-3.3": "U", "LM321": "U",
        "HS0038B": "U", "TB6612FNG_Module": "U", "MPU6050_GY521": "U",
        "STM32F103C8T6_BluePill": "U", "SW_9x9x9_DPDT": "S",
        "USB_B_Micro": "J", "DC-005_12.6V": "J", "CDS-2P": "J",
        "Conn_01x04_Socket": "J", "Conn_01x20_Left": "J", "Conn_01x20_Right": "J",
        "Conn_02x04": "J", "Conn_Motor_Enc_6P": "M",
    }
    for bname, pdefs in BOX_SYMBOLS.items():
        s, pm = build_box_symbol(bname, ref_prefix_for_box[bname], pdefs)
        sym_defs[bname] = s
        pin_maps[bname] = pm

    sym_defs["PWR_FLAG"] = build_pwr_flag_symbol()
    for prail in ("GND", "BATT_POS", "BATT_NEG", "VM", "5V"):
        sym_defs[f"PWR_{prail}"] = build_power_rail_symbol(f"PWR_{prail}", prail)

    # 1) Standalone project symbol library `yb-bst01.kicad_sym`
    sym_lib_content = (
        '(kicad_symbol_lib\n\t(version 20231120)\n\t(generator "yb_bst01_generator")\n\t(generator_version "10.0")\n'
        + "\n".join(sym_defs.values())
        + "\n)\n"
    )
    (KICAD_DIR / "yb-bst01.kicad_sym").write_text(sym_lib_content)

    # 2) Embedded `(lib_symbols ...)` inside `yb-bst01.kicad_sch` carries `"yb-bst01:<Name>"`
    embedded_syms = []
    for sname, sbody in sym_defs.items():
        prefixed = sbody.replace(f'(symbol "{sname}"', f'(symbol "yb-bst01:{sname}"', 1)
        embedded_syms.append(prefixed)

    root_uuid = det_uuid("yb-bst01-root-sch")
    body_items: List[str] = []

    # Clean functional section frames & titles on A1 (841 x 594 mm)
    blocks = [
        ("1. POWER INPUT, REVERSE-POLARITY, UVLO (LM321/TL431) & 5V/3.3V REGULATORS", 20.32, 22.86, 284.48, 274.32),
        ("2. CH340G USB-TO-UART AUTO-ISP & BATTERY VOLTAGE ADC DIVIDER", 20.32, 284.48, 284.48, 558.80),
        ("3. STM32F103C8T6 BLUEPILL CORE (U6) & 2x20 EXPANSION HEADERS (J5/J6/J7)", 292.10, 22.86, 574.04, 558.80),
        ("4. TB6612FNG DUAL H-BRIDGE DRIVER (U4) & GB37 ENCODER MOTORS (M1/M2)", 581.66, 22.86, 820.42, 274.32),
        ("5. ATTITUDE IMU (MPU6050), ULTRASONIC (HC-SR04), IR (HS0038B) & BLUETOOTH", 581.66, 284.48, 820.42, 558.80),
    ]
    for idx, (title, x0, y0, x1, y1) in enumerate(blocks):
        body_items.append(
            f'\t(polyline (pts (xy {fmt(x0)} {fmt(y0)}) (xy {fmt(x1)} {fmt(y0)}) (xy {fmt(x1)} {fmt(y1)}) (xy {fmt(x0)} {fmt(y1)}) (xy {fmt(x0)} {fmt(y0)})) '
            f'(stroke (width 0.254) (type dash)) (fill (type none)) (uuid "{det_uuid(f"blk_box_{idx}")}"))'
        )
        body_items.append(
            f'\t(text "{title}" (at {fmt(x0 + 5.08)} {fmt(y0 + 6.35)} 0) '
            f'(effects (font (size 2.0 2.0) (bold yes)) (justify left)) (uuid "{det_uuid(f"blk_txt_{idx}")}"))'
        )

    # Place all 59 electrical components + wires + net labels + no_connects
    for comp in COMPONENTS:
        sname = comp.sym_type.split(":", 1)[1] if comp.sym_type.startswith("BOX:") else comp.sym_type
        sx, sy, srot = comp.sch_pos
        assert srot == 0.0, "All schematic components use upright 0-deg orientation"

        pmap = pin_maps[sname]
        is_box = comp.sym_type.startswith("BOX:")
        ref_y = sy - 5.08 if is_box else sy - 3.81
        val_y = sy - 2.54 if is_box else sy + 4.064
        if sname in ("NMOS", "TL431"):
            ref_y = sy - 6.858
            val_y = sy + 6.858

        pin_uuids = "\n".join(
            f'\t\t(pin "{pnum}" (uuid "{det_uuid(f"sch_pin_{comp.ref}_{pnum}")}"))'
            for pnum in sorted(pmap.keys(), key=lambda z: int(z) if z.isdigit() else z)
        )
        comp_uuid = det_uuid(f"sch_sym_{comp.ref}")
        body_items.append(f"""\t(symbol
\t\t(lib_id "yb-bst01:{sname}")
\t\t(at {fmt(sx)} {fmt(sy)} 0)
\t\t(unit 1)
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(dnp no)
\t\t(uuid "{comp_uuid}")
\t\t(property "Reference" "{comp.ref}" (at {fmt(sx)} {fmt(ref_y)} 0) (effects (font (size 1.27 1.27) (bold yes))))
\t\t(property "Value" "{comp.value}" (at {fmt(sx)} {fmt(val_y)} 0) (effects (font (size 1.1 1.1))))
\t\t(property "Footprint" "yb-bst01:{comp.footprint}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "{comp.datasheet}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Description" "{comp.description}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "MPN" "{comp.mpn}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Manufacturer" "{comp.manufacturer}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "LCSC" "{comp.lcsc}" (at {fmt(sx)} {fmt(sy)} 0) (effects (font (size 1.27 1.27)) hide))
{pin_uuids}
\t\t(instances
\t\t\t(project "yb-bst01"
\t\t\t\t(path "/{root_uuid}"
\t\t\t\t\t(reference "{comp.ref}")
\t\t\t\t\t(unit 1)
\t\t\t\t)
\t\t\t)
\t\t)
\t)""")

        # Connect every pin strictly on 2.54mm grid
        assert set(comp.pins.keys()) == set(pmap.keys()), f"Pin mismatch on {comp.ref}: {comp.pins.keys()} vs {pmap.keys()}"
        for pnum, net in comp.pins.items():
            px_sym, py_sym, side_dir = pmap[pnum]
            # KiCad schematic transform: X_sheet = sx + px_sym, Y_sheet = sy - py_sym
            tip_x = sx + px_sym
            tip_y = sy - py_sym
            if net == "NC":
                body_items.append(
                    f'\t(no_connect (at {fmt(tip_x)} {fmt(tip_y)}) (uuid "{det_uuid(f"nc_{comp.ref}_{pnum}")}"))'
                )
            else:
                stub_len = 7.62
                end_x = tip_x + side_dir * stub_len
                end_y = tip_y
                body_items.append(
                    f'\t(wire (pts (xy {fmt(tip_x)} {fmt(tip_y)}) (xy {fmt(end_x)} {fmt(end_y)})) '
                    f'(stroke (width 0.1524) (type default)) (uuid "{det_uuid(f"wire_{comp.ref}_{pnum}")}"))'
                )
                lbl_ang = 0 if side_dir > 0 else 180
                just = "left" if side_dir > 0 else "right"
                body_items.append(
                    f'\t(global_label "{net}" (shape bidirectional) (at {fmt(end_x)} {fmt(end_y)} {lbl_ang}) '
                    f'(effects (font (size 1.0 1.0)) (justify {just})) '
                    f'(uuid "{det_uuid(f"lbl_{comp.ref}_{pnum}")}") '
                    f'(property "Intersheetrefs" "${{INTERSHEET_REFS}}" (at {fmt(end_x)} {fmt(end_y)} 0) (effects (font (size 1.0 1.0)) hide)))'
                )

    # Explicit PWR_FLAGs on passive-switched / input power rails (3.3V driven by U7.2, 5V_REG by U1.3, USB_VBUS by J0.1)
    pwr_flags = ["GND", "BATT_POS", "BATT_NEG", "VM", "5V"]
    for idx, rail in enumerate(pwr_flags):
        fx = 45.72 + idx * 45.72
        fy = 264.16
        flg_ref = f"#FLG0{idx + 1}"
        f_uuid = det_uuid(f"pwr_flg_{rail}")
        body_items.append(f"""\t(symbol
\t\t(lib_id "yb-bst01:PWR_FLAG")
\t\t(at {fmt(fx)} {fmt(fy)} 0)
\t\t(unit 1)
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(dnp no)
\t\t(uuid "{f_uuid}")
\t\t(property "Reference" "{flg_ref}" (at {fmt(fx)} {fmt(fy - 2.54)} 0) (effects (font (size 1.0 1.0)) hide))
\t\t(property "Value" "PWR_FLAG" (at {fmt(fx)} {fmt(fy - 4.572)} 0) (effects (font (size 0.9 0.9))))
\t\t(property "Footprint" "" (at {fmt(fx)} {fmt(fy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at {fmt(fx)} {fmt(fy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(pin "1" (uuid "{det_uuid(f"pwr_flg_pin_{rail}")}"))
\t\t(instances
\t\t\t(project "yb-bst01"
\t\t\t\t(path "/{root_uuid}"
\t\t\t\t\t(reference "{flg_ref}")
\t\t\t\t\t(unit 1)
\t\t\t\t)
\t\t\t)
\t\t)
\t)""")
        body_items.append(
            f'\t(wire (pts (xy {fmt(fx)} {fmt(fy)}) (xy {fmt(fx + 5.08)} {fmt(fy)})) '
            f'(stroke (width 0.1524) (type default)) (uuid "{det_uuid(f"pwr_flg_w1_{rail}")}"))'
        )
        body_items.append(
            f'\t(wire (pts (xy {fmt(fx + 5.08)} {fmt(fy)}) (xy {fmt(fx + 10.16)} {fmt(fy)})) '
            f'(stroke (width 0.1524) (type default)) (uuid "{det_uuid(f"pwr_flg_w2_{rail}")}"))'
        )
        pwr_ref = f"#PWR0{idx + 1}"
        body_items.append(f"""\t(symbol
\t\t(lib_id "yb-bst01:PWR_{rail}")
\t\t(at {fmt(fx + 5.08)} {fmt(fy)} 0)
\t\t(unit 1)
\t\t(exclude_from_sim no)
\t\t(in_bom yes)
\t\t(on_board yes)
\t\t(dnp no)
\t\t(uuid "{det_uuid(f"pwr_sym_{rail}")}")
\t\t(property "Reference" "{pwr_ref}" (at {fmt(fx + 5.08)} {fmt(fy + 2.54)} 0) (effects (font (size 1.0 1.0)) hide))
\t\t(property "Value" "{rail}" (at {fmt(fx + 5.08)} {fmt(fy - 3.81)} 0) (effects (font (size 0.9 0.9))))
\t\t(property "Footprint" "" (at {fmt(fx + 5.08)} {fmt(fy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(property "Datasheet" "" (at {fmt(fx + 5.08)} {fmt(fy)} 0) (effects (font (size 1.27 1.27)) hide))
\t\t(pin "1" (uuid "{det_uuid(f"pwr_sym_pin_{rail}")}"))
\t\t(instances
\t\t\t(project "yb-bst01"
\t\t\t\t(path "/{root_uuid}"
\t\t\t\t\t(reference "{pwr_ref}")
\t\t\t\t\t(unit 1)
\t\t\t\t)
\t\t\t)
\t\t)
\t)""")
        body_items.append(
            f'\t(junction (at {fmt(fx + 5.08)} {fmt(fy)}) (diameter 0) (color 0 0 0 0) (uuid "{det_uuid(f"pwr_junc_{rail}")}"))'
        )
        body_items.append(
            f'\t(global_label "{rail}" (shape passive) (at {fmt(fx + 10.16)} {fmt(fy)} 0) '
            f'(effects (font (size 1.0 1.0)) (justify left)) '
            f'(uuid "{det_uuid(f"pwr_flg_l_{rail}")}") '
            f'(property "Intersheetrefs" "${{INTERSHEET_REFS}}" (at {fmt(fx + 10.16)} {fmt(fy)} 0) (effects (font (size 1.0 1.0)) hide)))'
        )

    sch_text = f"""(kicad_sch
\t(version 20231120)
\t(generator "yb_bst01_generator")
\t(generator_version "10.0")
\t(uuid "{root_uuid}")
\t(paper "A1")
\t(title_block
\t\t(title "GienahOS YB-BST01 Two-Wheel Self-Balancing Car Mainboard")
\t\t(date "2026-12-31")
\t\t(rev "VER:3.0")
\t\t(company "GienahOS / Yahboom YB-BST01 Reference")
\t\t(comment 1 "59 Electrical RefDes + 4x M3 Standoff Mounting Holes (95.0 x 75.0 x 1.6 mm 2-Layer FR-4)")
\t\t(comment 2 "STM32F103C8T6 BluePill + TB6612FNG + MPU6050 + CH340G + LM321/TL431 UVLO")
\t)
\t(lib_symbols
{chr(10).join(embedded_syms)}
\t)
{chr(10).join(body_items)}
\t(sheet_instances
\t\t(path "/"
\t\t\t(page "1")
\t\t)
\t)
)
"""
    (KICAD_DIR / "yb-bst01.kicad_sch").write_text(sch_text)


# ---------------------------------------------------------------------------
# Step 3: Build PCB (`yb-bst01.kicad_pcb`), Validate Courtyards, & 2-Layer Route
# ---------------------------------------------------------------------------

@dataclass
class PadGeom:
    ref: str
    num: str
    net: str
    bx: float
    by: float
    hx: float          # half-width in board X (copper + drill envelope)
    hy: float          # half-height in board Y
    layers: Set[str]   # {"F.Cu"}, {"B.Cu"}, or {"F.Cu", "B.Cu"}
    is_tht: bool
    drill: float


def rot_pt(px: float, py: float, deg: float) -> Tuple[float, float]:
    """KiCad PCB local-to-board rotation (`angle` CCW on screen, +Y down)."""
    if deg == 0.0:
        return px, py
    rad = math.radians(-deg)
    c, s = math.cos(rad), math.sin(rad)
    return px * c - py * s, px * s + py * c


def extract_courtyard_bbox(fp_tree: list, fx: float, fy: float, frot: float) -> Tuple[float, float, float, float]:
    xs, ys = [], []
    for item in fp_tree[2:]:
        if not (isinstance(item, list) and item):
            continue
        kind = item[0]
        if kind not in ("fp_line", "fp_rect", "fp_circle", "fp_poly"):
            continue
        layer = None
        pts_local: List[Tuple[float, float]] = []
        center_pt = None
        end_pt = None
        for sub in item[1:]:
            if not (isinstance(sub, list) and sub):
                continue
            if sub[0] == "layer":
                layer = unquote(sub[1])
            elif sub[0] in ("start", "end", "xy"):
                p = (float(sub[1]), float(sub[2]))
                pts_local.append(p)
                if sub[0] == "end":
                    end_pt = p
            elif sub[0] == "center":
                center_pt = (float(sub[1]), float(sub[2]))
            elif sub[0] == "pts":
                for q in sub[1:]:
                    if isinstance(q, list) and q and q[0] == "xy":
                        pts_local.append((float(q[1]), float(q[2])))
        if layer != "F.CrtYd":
            continue
        if kind == "fp_circle" and center_pt and end_pt:
            r = math.hypot(end_pt[0] - center_pt[0], end_pt[1] - center_pt[1])
            for dx in (-r, r):
                for dy in (-r, r):
                    rx, ry = rot_pt(center_pt[0] + dx, center_pt[1] + dy, frot)
                    xs.append(fx + rx)
                    ys.append(fy + ry)
        elif kind == "fp_rect" and len(pts_local) == 2:
            (x0, y0), (x1, y1) = pts_local
            for lx in (x0, x1):
                for ly in (y0, y1):
                    rx, ry = rot_pt(lx, ly, frot)
                    xs.append(fx + rx)
                    ys.append(fy + ry)
        else:
            for lx, ly in pts_local:
                rx, ry = rot_pt(lx, ly, frot)
                xs.append(fx + rx)
                ys.append(fy + ry)
    assert xs and ys, f"Missing F.CrtYd in footprint {fp_tree[1]}"
    return min(xs), min(ys), max(xs), max(ys)


def verify_courtyards(fp_trees: Dict[str, list]) -> None:
    bboxes: List[Tuple[str, Tuple[float, float, float, float]]] = []
    for comp in COMPONENTS:
        fx, fy, frot = comp.pcb_pos
        bb = extract_courtyard_bbox(fp_trees[comp.footprint], fx, fy, frot)
        bboxes.append((comp.ref, bb))
        # Edge check (J0 Micro-USB lip intentionally overhangs left edge X=52.5)
        if comp.ref != "J0":
            assert bb[0] >= BOARD_X0 - 1e-3 and bb[2] <= BOARD_X1 + 1e-3 and bb[1] >= BOARD_Y0 - 1e-3 and bb[3] <= BOARD_Y1 + 1e-3, (
                f"Courtyard of {comp.ref} {bb} extends outside board [{BOARD_X0}..{BOARD_X1}, {BOARD_Y0}..{BOARD_Y1}]"
            )
    for href, hx, hy in MOUNTING_HOLES:
        bb = extract_courtyard_bbox(fp_trees["MountingHole_3.2mm_M3"], hx, hy, 0.0)
        bboxes.append((href, bb))

    overlaps = []
    for i in range(len(bboxes)):
        r1, (ax0, ay0, ax1, ay1) = bboxes[i]
        for j in range(i + 1, len(bboxes)):
            r2, (bx0, by0, bx1, by1) = bboxes[j]
            ox = min(ax1, bx1) - max(ax0, bx0)
            oy = min(ay1, by1) - max(ay0, by0)
            if ox > 1e-4 and oy > 1e-4:
                overlaps.append((r1, r2, round(ox, 3), round(oy, 3), bboxes[i][1], bboxes[j][1]))
    if overlaps:
        msg = "\n".join(f"  {a} <-> {b}: dx={ox}mm dy={oy}mm ({ba} vs {bb})" for a, b, ox, oy, ba, bb in overlaps)
        raise AssertionError(f"Courtyard overlaps detected:\n{msg}")


def nc_net_name(comp: ComponentSpec, pnum: str) -> str:
    """Exact KiCad 10 schematic net name for an explicit `(no_connect ...)` pin."""
    if comp.sym_type.startswith("BOX:"):
        bname = comp.sym_type.split(":", 1)[1]
        for pdef in BOX_SYMBOLS[bname]:
            if pdef.number == pnum:
                return f"unconnected-({comp.ref}-{pdef.name}-Pad{pnum})"
    return f"unconnected-({comp.ref}-Pad{pnum})"


def instantiate_pcb_footprint(
    fp_tree: list,
    ref: str,
    val: str,
    fp_name: str,
    fx: float,
    fy: float,
    frot: float,
    pin_nets: Dict[str, str],
    net_ids: Dict[str, int],
    comp: Optional[ComponentSpec],
) -> Tuple[str, List[PadGeom]]:
    """Transform `.kicad_mod` S-exp into embedded `.kicad_pcb` `(footprint ...)` + extract PadGeoms."""
    import copy
    tree = copy.deepcopy(fp_tree)
    tree[1] = quote(f"yb-bst01:{fp_name}")

    # Insert `(at fx fy [frot])` and `(uuid ...)` right after `(layer "F.Cu")`
    at_node = ["at", fmt(fx), fmt(fy)] + ([fmt(frot)] if frot != 0 else [])
    uuid_node = ["uuid", quote(det_uuid(f"pcb_fp_{ref}"))]

    out_nodes = [tree[0], tree[1]]
    inserted_header = False
    pads_out: List[PadGeom] = []

    is_compact_smd = fp_name in (
        "R_0603_1608Metric", "C_0603_1608Metric", "LED_0603_1608Metric",
        "Fuse_1206_3216Metric", "SOT-23", "SOT-23-5", "D_SMA",
    )

    for item in tree[2:]:
        if not (isinstance(item, list) and item):
            out_nodes.append(item)
            continue
        head = item[0]
        if head in ("version", "generator", "generator_version"):
            continue

        if head == "layer" and not inserted_header:
            out_nodes.append(item)
            out_nodes.append(uuid_node)
            out_nodes.append(at_node)
            inserted_header = True
            continue

        if head == "property":
            pname = unquote(item[1])
            if pname == "Reference":
                item[2] = quote(ref)
                for sub in item[3:]:
                    if isinstance(sub, list) and sub and sub[0] == "at":
                        la = float(sub[3]) if len(sub) >= 4 else 0.0
                        ta = (la + frot) % 360.0
                        if len(sub) >= 4:
                            sub[3] = fmt(ta)
                        elif ta != 0:
                            sub.append(fmt(ta))
                        # Place Reference labels in clear neighboring pockets to guarantee 0 silk_overlap
                        ref_overrides = {
                            "J5": ("0", "51.0"),
                            "J6": ("0", "-2.6"),
                            "U4": ("0", "0"),
                            "U6": ("0", "-18.0"),
                            "C14": ("-3.3", "4.3"),
                            "C1": ("0", "4.4"),
                            "R7": ("2.4", "0"),
                            "S1": ("2.5", "6.2"),
                            "Q2": ("0", "2.4"),
                            "C3": ("0", "-1.5"),
                        }
                        if ref in ref_overrides:
                            sub[1], sub[2] = ref_overrides[ref]
                    elif isinstance(sub, list) and sub and sub[0] == "effects":
                        if is_compact_smd:
                            for esub in sub[1:]:
                                if isinstance(esub, list) and esub and esub[0] == "font":
                                    esub[:] = ["font", ["size", "0.7", "0.7"], ["thickness", "0.11"]]
                # Give every child property a deterministic UUID
                item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
                item.append(["uuid", quote(det_uuid(f"pcb_prop_{ref}_Ref"))])
            elif pname == "Value":
                item[2] = quote(val)
                for sub in item[3:]:
                    if isinstance(sub, list) and sub and sub[0] == "at":
                        la = float(sub[3]) if len(sub) >= 4 else 0.0
                        ta = (la + frot) % 360.0
                        if len(sub) >= 4:
                            sub[3] = fmt(ta)
                        elif ta != 0:
                            sub.append(fmt(ta))
                item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
                item.append(["uuid", quote(det_uuid(f"pcb_prop_{ref}_Val"))])
            else:
                item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
                item.append(["uuid", quote(det_uuid(f"pcb_prop_{ref}_{pname}"))])
            out_nodes.append(item)
            continue

        if head == "fp_text":
            for sub in item[1:]:
                if isinstance(sub, list) and sub and sub[0] == "at":
                    la = float(sub[3]) if len(sub) >= 4 else 0.0
                    ta = (la + frot) % 360.0
                    if len(sub) >= 4:
                        sub[3] = fmt(ta)
                    elif ta != 0:
                        sub.append(fmt(ta))
            item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
            item.append(["uuid", quote(det_uuid(f"pcb_fptxt_{ref}_{len(out_nodes)}"))])
            out_nodes.append(item)
            continue

        if head in ("fp_line", "fp_rect", "fp_circle", "fp_arc", "fp_poly"):
            item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
            item.append(["uuid", quote(det_uuid(f"pcb_gfx_{ref}_{len(out_nodes)}"))])
            out_nodes.append(item)
            continue

        if head == "pad":
            pnum = unquote(item[1])
            ptype = str(item[2])
            px, py, pa = 0.0, 0.0, 0.0
            sx, sy = 1.0, 1.0
            drill = 0.0
            pad_layers: List[str] = []
            for sub in item[4:]:
                if not (isinstance(sub, list) and sub):
                    continue
                if sub[0] == "at":
                    px, py = float(sub[1]), float(sub[2])
                    pa = float(sub[3]) if len(sub) >= 4 else 0.0
                    ta = (pa + frot) % 360.0
                    if ta != 0:
                        if len(sub) >= 4:
                            sub[3] = fmt(ta)
                        else:
                            sub.append(fmt(ta))
                    elif len(sub) >= 4:
                        sub.pop(3)
                elif sub[0] == "size":
                    sx, sy = float(sub[1]), float(sub[2])
                elif sub[0] == "drill":
                    if len(sub) >= 2:
                        if sub[1] == "oval" and len(sub) >= 4:
                            drill = max(float(sub[2]), float(sub[3]))
                        else:
                            try:
                                drill = float(sub[1])
                            except ValueError:
                                drill = 0.0
                elif sub[0] == "layers":
                    pad_layers = [unquote(x) for x in sub[1:]]

            cu_layers: Set[str] = set()
            if "*.Cu" in pad_layers:
                cu_layers = {"F.Cu", "B.Cu"}
            else:
                if "F.Cu" in pad_layers:
                    cu_layers.add("F.Cu")
                if "B.Cu" in pad_layers:
                    cu_layers.add("B.Cu")

            net_name = ""
            if cu_layers and pnum:
                raw_net = pin_nets.get(pnum, "")
                if raw_net == "NC" and comp is not None:
                    net_name = nc_net_name(comp, pnum)
                else:
                    net_name = raw_net
                if net_name:
                    item.append(["net", str(net_ids[net_name]), quote(net_name)])

            item = [x for x in item if not (isinstance(x, list) and x and x[0] == "uuid")]
            item.append(["uuid", quote(det_uuid(f"pcb_pad_{ref}_{pnum}_{len(pads_out)}"))])
            out_nodes.append(item)

            if cu_layers or ptype == "np_thru_hole":
                rx, ry = rot_pt(px, py, frot)
                bx, by = fx + rx, fy + ry
                ta = (pa + frot) % 360.0
                if abs(ta - 90.0) < 1e-3 or abs(ta - 270.0) < 1e-3:
                    hx, hy = sy / 2.0, sx / 2.0
                else:
                    hx, hy = sx / 2.0, sy / 2.0
                hx = max(hx, drill / 2.0)
                hy = max(hy, drill / 2.0)
                pads_out.append(
                    PadGeom(
                        ref=ref,
                        num=pnum,
                        net=net_name,
                        bx=round(bx, 4),
                        by=round(by, 4),
                        hx=hx,
                        hy=hy,
                        layers=cu_layers if cu_layers else {"F.Cu", "B.Cu"},
                        is_tht=("thru_hole" in ptype),
                        drill=drill,
                    )
                )
            continue

        out_nodes.append(item)

    if comp is not None:
        for pk, pv in (
            ("Datasheet", comp.datasheet),
            ("Description", comp.description),
            ("MPN", comp.mpn),
            ("Manufacturer", comp.manufacturer),
            ("LCSC", comp.lcsc),
        ):
            # Add or replace hidden BOM metadata properties on PCB footprint for 100% parity
            out_nodes = [
                n for n in out_nodes
                if not (isinstance(n, list) and n and n[0] == "property" and unquote(n[1]) == pk)
            ]
            out_nodes.insert(
                5,
                [
                    "property", quote(pk), quote(pv),
                    ["at", "0", "0", "0"],
                    ["layer", quote("F.Fab")],
                    ["hide", "yes"],
                    ["uuid", quote(det_uuid(f"pcb_meta_{ref}_{pk}"))],
                    ["effects", ["font", ["size", "1.0", "1.0"], ["thickness", "0.15"]]],
                ],
            )
        out_nodes.append(["path", quote(f"/{det_uuid('yb-bst01-root-sch')}/{det_uuid(f'sch_sym_{ref}')}")])

    return dump_sexp(out_nodes, indent=1), pads_out


# ---------------------------------------------------------------------------
# Deterministic 2-Layer Obstacle-Aware Octolinear Router
# ---------------------------------------------------------------------------

class TwoLayerRouter:
    """Fine-grid (0.25mm step, 0.125mm half-step collision bitmap) 2-layer octolinear router."""

    STEP = 0.25
    HALF = 0.125
    CLEARANCE = 0.23  # > 0.20mm DRC copper clearance with safety margin

    def __init__(self, pads: List[PadGeom], net_ids: Dict[str, int]):
        self.pads = pads
        self.net_ids = net_ids
        self.gx0 = BOARD_X0 + 0.75  # 53.25
        self.gy0 = BOARD_Y0 + 0.75  # 63.25
        self.nx = int(round((BOARD_X1 - 0.75 - self.gx0) / self.STEP)) + 1
        self.ny = int(round((BOARD_Y1 - 0.75 - self.gy0) / self.STEP)) + 1
        # Half-step bitmap indices: hx in [0 .. 2*(nx-1)], hy in [0 .. 2*(ny-1)]
        self.hnx = 2 * (self.nx - 1) + 1
        self.hny = 2 * (self.ny - 1) + 1

        self.segments: List[Tuple[float, float, float, float, float, str, str]] = []
        # (x1, y1, x2, y2, width, layer, net)
        self.vias: List[Tuple[float, float, str]] = []  # (x, y, net)

    def net_width(self, net: str) -> float:
        if net in HIGH_CURRENT_1MM_NETS:
            return 1.00
        if net in POWER_0P8MM_NETS:
            return 0.80
        if net in MEDIUM_0P5MM_NETS:
            return 0.50
        if net in USB_XTAL_0P3MM_NETS:
            return 0.30
        return 0.25

    def to_grid(self, x: float, y: float) -> Tuple[int, int]:
        ix = max(0, min(self.nx - 1, int(round((x - self.gx0) / self.STEP))))
        iy = max(0, min(self.ny - 1, int(round((y - self.gy0) / self.STEP))))
        return ix, iy

    def grid_xy(self, ix: int, iy: int) -> Tuple[float, float]:
        return round(self.gx0 + ix * self.STEP, 4), round(self.gy0 + iy * self.STEP, 4)

    def half_xy(self, hix: int, hiy: int) -> Tuple[float, float]:
        return self.gx0 + hix * self.HALF, self.gy0 + hiy * self.HALF

    def _mark_box(self, bmp: bytearray, x0: float, y0: float, x1: float, y1: float) -> None:
        i0 = max(0, int(math.floor((x0 - self.gx0) / self.HALF)))
        i1 = min(self.hnx - 1, int(math.ceil((x1 - self.gx0) / self.HALF)))
        j0 = max(0, int(math.floor((y0 - self.gy0) / self.HALF)))
        j1 = min(self.hny - 1, int(math.ceil((y1 - self.gy0) / self.HALF)))
        hnx = self.hnx
        for j in range(j0, j1 + 1):
            row = j * hnx
            for i in range(i0, i1 + 1):
                bmp[row + i] = 1

    def _mark_capsule(self, bmp: bytearray, x1: float, y1: float, x2: float, y2: float, r: float) -> None:
        i0 = max(0, int(math.floor((min(x1, x2) - r - self.gx0) / self.HALF)))
        i1 = min(self.hnx - 1, int(math.ceil((max(x1, x2) + r - self.gx0) / self.HALF)))
        j0 = max(0, int(math.floor((min(y1, y2) - r - self.gy0) / self.HALF)))
        j1 = min(self.hny - 1, int(math.ceil((max(y1, y2) + r - self.gy0) / self.HALF)))
        dx, dy = x2 - x1, y2 - y1
        l2 = dx * dx + dy * dy
        r2 = r * r
        hnx = self.hnx
        for j in range(j0, j1 + 1):
            py = self.gy0 + j * self.HALF
            row = j * hnx
            for i in range(i0, i1 + 1):
                px = self.gx0 + i * self.HALF
                if l2 < 1e-12:
                    dd = (px - x1) ** 2 + (py - y1) ** 2
                else:
                    t = max(0.0, min(1.0, ((px - x1) * dx + (py - y1) * dy) / l2))
                    qx, qy = x1 + t * dx, y1 + t * dy
                    dd = (px - qx) ** 2 + (py - qy) ** 2
                if dd <= r2:
                    bmp[row + i] = 1

    def build_obstacle_maps(self, target_net: str, width: float) -> Tuple[Dict[str, bytearray], bytearray]:
        """Return half-grid obstacle bitmaps for F.Cu/B.Cu and full-grid via_blocked bitmap."""
        hw = width / 2.0
        obs = {
            "F.Cu": bytearray(self.hnx * self.hny),
            "B.Cu": bytearray(self.hnx * self.hny),
        }
        via_blk = bytearray(self.nx * self.ny)
        via_r = 0.325  # 0.65mm via pad / 0.30mm drill (0.175mm annular ring > 0.13mm JLCPCB std)

        # Corner rounding exclusion near R3.0mm board corners
        corners = [
            (BOARD_X0 + CORNER_R, BOARD_Y0 + CORNER_R, -1, -1),
            (BOARD_X1 - CORNER_R, BOARD_Y0 + CORNER_R,  1, -1),
            (BOARD_X0 + CORNER_R, BOARD_Y1 - CORNER_R, -1,  1),
            (BOARD_X1 - CORNER_R, BOARD_Y1 - CORNER_R,  1,  1),
        ]
        for hiy in range(self.hny):
            py = self.gy0 + hiy * self.HALF
            for hix in range(self.hnx):
                px = self.gx0 + hix * self.HALF
                for cx, cy, sx_s, sy_s in corners:
                    if (px - cx) * sx_s > 0 and (py - cy) * sy_s > 0:
                        if math.hypot(px - cx, py - cy) > CORNER_R - 0.55 - hw:
                            obs["F.Cu"][hiy * self.hnx + hix] = 1
                            obs["B.Cu"][hiy * self.hnx + hix] = 1

        # Block all foreign pads/NPTH holes on copper maps, and ALL pads on via map (zero via-in-pad VP-001!)
        for p in self.pads:
            if p.net != target_net or not p.net:
                clr = 0.34 if p.drill > 0 else self.CLEARANCE
                rx = p.hx + hw + clr
                ry = p.hy + hw + clr
                for lyr in p.layers:
                    self._mark_box(obs[lyr], p.bx - rx, p.by - ry, p.bx + rx, p.by + ry)
            # Block vias over EVERY pad (even same-net) to prevent via-in-pad
            vrx = p.hx + via_r + 0.30
            vry = p.hy + via_r + 0.30
            gi0 = max(0, int(math.floor((p.bx - vrx - self.gx0) / self.STEP)))
            gi1 = min(self.nx - 1, int(math.ceil((p.bx + vrx - self.gx0) / self.STEP)))
            gj0 = max(0, int(math.floor((p.by - vry - self.gy0) / self.STEP)))
            gj1 = min(self.ny - 1, int(math.ceil((p.by + vry - self.gy0) / self.STEP)))
            for gj in range(gj0, gj1 + 1):
                for gi in range(gi0, gi1 + 1):
                    via_blk[gj * self.nx + gi] = 1

        # Block previously routed foreign segments
        for x1, y1, x2, y2, w_prev, lyr, snet in self.segments:
            if snet != target_net:
                r = w_prev / 2.0 + hw + self.CLEARANCE
                self._mark_capsule(obs[lyr], x1, y1, x2, y2, r)
                # Also block vias near foreign segments
                vr = w_prev / 2.0 + via_r + self.CLEARANCE
                gi0 = max(0, int(math.floor((min(x1, x2) - vr - self.gx0) / self.STEP)))
                gi1 = min(self.nx - 1, int(math.ceil((max(x1, x2) + vr - self.gx0) / self.STEP)))
                gj0 = max(0, int(math.floor((min(y1, y2) - vr - self.gy0) / self.STEP)))
                gj1 = min(self.ny - 1, int(math.ceil((max(y1, y2) + vr - self.gy0) / self.STEP)))
                dx, dy = x2 - x1, y2 - y1
                l2 = dx * dx + dy * dy
                vr2 = vr * vr
                for gj in range(gj0, gj1 + 1):
                    py = self.gy0 + gj * self.STEP
                    for gi in range(gi0, gi1 + 1):
                        px = self.gx0 + gi * self.STEP
                        t = 0.0 if l2 < 1e-12 else max(0.0, min(1.0, ((px - x1) * dx + (py - y1) * dy) / l2))
                        if (px - (x1 + t * dx)) ** 2 + (py - (y1 + t * dy)) ** 2 <= vr2:
                            via_blk[gj * self.nx + gi] = 1

        # Block previously placed foreign vias (and hole-to-hole on same-net vias)
        for vx, vy, vnet in self.vias:
            if vnet != target_net:
                r = via_r + hw + self.CLEARANCE
                self._mark_capsule(obs["F.Cu"], vx, vy, vx, vy, r)
                self._mark_capsule(obs["B.Cu"], vx, vy, vx, vy, r)
            vr = 2 * via_r + 0.30
            gi0 = max(0, int(math.floor((vx - vr - self.gx0) / self.STEP)))
            gi1 = min(self.nx - 1, int(math.ceil((vx + vr - self.gx0) / self.STEP)))
            gj0 = max(0, int(math.floor((vy - vr - self.gy0) / self.STEP)))
            gj1 = min(self.ny - 1, int(math.ceil((vy + vr - self.gy0) / self.STEP)))
            for gj in range(gj0, gj1 + 1):
                py = self.gy0 + gj * self.STEP
                for gi in range(gi0, gi1 + 1):
                    px = self.gx0 + gi * self.STEP
                    if (px - vx) ** 2 + (py - vy) ** 2 <= vr * vr:
                        via_blk[gj * self.nx + gi] = 1

        # Also block vias within 1.2mm of board edges (BV-001)
        for gj in range(self.ny):
            py = self.gy0 + gj * self.STEP
            for gi in range(self.nx):
                px = self.gx0 + gi * self.STEP
                if px < BOARD_X0 + 1.2 or px > BOARD_X1 - 1.2 or py < BOARD_Y0 + 1.2 or py > BOARD_Y1 - 1.2:
                    via_blk[gj * self.nx + gi] = 1
                # And if half-grid is blocked on either layer, via is blocked
                hix, hiy = 2 * gi, 2 * gj
                if obs["F.Cu"][hiy * self.hnx + hix] or obs["B.Cu"][hiy * self.hnx + hix]:
                    via_blk[gj * self.nx + gi] = 1

        return obs, via_blk

    def pad_anchor(self, p: PadGeom, obs: Dict[str, bytearray], net: str, width: float) -> Tuple[int, int, int]:
        """Return clean grid anchor (ix, iy, layer_idx) for pad p and emit exact pad-to-anchor stub if off-grid."""
        # Special fanout escape for 0.65mm fine-pitch Micro-USB J0 pads 1, 2, 3
        if p.ref == "J0" and p.num in ("1", "2", "3"):
            escape_x = 58.50  # strictly past J0 neighbor pads' X-halo (58.15mm)
            fan_y = {"1": 116.25, "2": 117.25, "3": 118.00}[p.num]
            dy = round(abs(fan_y - p.by), 4)
            anchor_x = round((escape_x + math.ceil(dy / self.STEP) * self.STEP) / self.STEP) * self.STEP
            mid_x = round(anchor_x - dy, 4)
            self.segments.append((p.bx, p.by, mid_x, p.by, 0.25, "F.Cu", net))
            if dy > 1e-4:
                self.segments.append((mid_x, p.by, anchor_x, fan_y, 0.25, "F.Cu", net))
            ix, iy = self.to_grid(anchor_x, fan_y)
            obs["F.Cu"][(2 * iy) * self.hnx + (2 * ix)] = 0
            return ix, iy, 0

        pref_layers = [0, 1] if ("F.Cu" in p.layers and "B.Cu" in p.layers) else ([0] if "F.Cu" in p.layers else [1])
        ix0, iy0 = self.to_grid(p.bx, p.by)

        # Find closest unblocked grid node within pad envelope (or punch clean inside same-net pad)
        best = None
        for r in range(0, 4):
            for dy in range(-r, r + 1):
                for dx in range(-r, r + 1):
                    ix, iy = ix0 + dx, iy0 + dy
                    if not (0 <= ix < self.nx and 0 <= iy < self.ny):
                        continue
                    gx, gy = self.grid_xy(ix, iy)
                    for lidx in pref_layers:
                        lname = "F.Cu" if lidx == 0 else "B.Cu"
                        if not obs[lname][(2 * iy) * self.hnx + (2 * ix)]:
                            dist = math.hypot(gx - p.bx, gy - p.by)
                            if best is None or dist < best[0]:
                                best = (dist, ix, iy, lidx)
            if best is not None:
                break

        if best is None:
            lidx = pref_layers[0]
            lname = "F.Cu" if lidx == 0 else "B.Cu"
            obs[lname][(2 * iy0) * self.hnx + (2 * ix0)] = 0
            ix, iy = ix0, iy0
        else:
            _, ix, iy, lidx = best

        gx, gy = self.grid_xy(ix, iy)
        lname = "F.Cu" if lidx == 0 else "B.Cu"
        if math.hypot(gx - p.bx, gy - p.by) > 1e-4:
            # Emit short octolinear pad-center-to-grid-anchor link
            stub_w = min(width, max(0.25, min(p.hx, p.hy) * 1.6))
            dx, dy = gx - p.bx, gy - p.by
            adx, ady = abs(dx), abs(dy)
            if adx < 1e-4 or ady < 1e-4 or abs(adx - ady) < 1e-4:
                self.segments.append((p.bx, p.by, gx, gy, stub_w, lname, net))
            else:
                dmin = min(adx, ady)
                mx = p.bx + math.copysign(dmin, dx)
                my = p.by + math.copysign(dmin, dy)
                self.segments.append((p.bx, p.by, round(mx, 4), round(my, 4), stub_w, lname, net))
                self.segments.append((round(mx, 4), round(my, 4), gx, gy, stub_w, lname, net))
        return ix, iy, lidx

    def astar_connect(
        self,
        tree_nodes: Set[Tuple[int, int, int]],
        target: Tuple[int, int, int],
        target_is_tht: bool,
        obs: Dict[str, bytearray],
        via_blk: bytearray,
    ) -> Optional[List[Tuple[int, int, int]]]:
        """Shortest octolinear 2-layer path from `tree_nodes` to `target`."""
        tx, ty, tl = target
        goals = {(tx, ty, 0), (tx, ty, 1)} if target_is_tht else {target}
        if tree_nodes & goals:
            return []

        hnx = self.hnx
        nx, ny = self.nx, self.ny
        obs_arr = (obs["F.Cu"], obs["B.Cu"])

        def h(ix: int, iy: int) -> float:
            dx, dy = abs(ix - tx), abs(iy - ty)
            return max(dx, dy) + 0.41421356 * min(dx, dy)

        g_cost: Dict[Tuple[int, int, int], float] = {}
        parent: Dict[Tuple[int, int, int], Tuple[int, int, int]] = {}
        pq: List[Tuple[float, float, int, int, int]] = []

        for s in tree_nodes:
            g_cost[s] = 0.0
            pq.append((h(s[0], s[1]), 0.0, s[0], s[1], s[2]))
        heapq.heapify(pq)

        dirs = (
            (1, 0, 1.0), (-1, 0, 1.0), (0, 1, 1.0), (0, -1, 1.0),
            (1, 1, 1.41421356), (1, -1, 1.41421356), (-1, 1, 1.41421356), (-1, -1, 1.41421356),
        )
        via_penalty = 9.0  # prefer staying on F.Cu unless blocked

        while pq:
            f, g, ix, iy, lyr = heapq.heappop(pq)
            state = (ix, iy, lyr)
            if g > g_cost.get(state, 1e18) + 1e-9:
                continue
            if state in goals:
                path = [state]
                cur = state
                while cur in parent:
                    cur = parent[cur]
                    path.append(cur)
                path.reverse()
                return path

            layer_penalty = 1.0 if lyr == 0 else 1.12
            ob = obs_arr[lyr]
            hix0, hiy0 = 2 * ix, 2 * iy

            for dx, dy, step_c in dirs:
                nix, niy = ix + dx, iy + dy
                if not (0 <= nix < nx and 0 <= niy < ny):
                    continue
                # Check midpoint AND endpoint on 0.125mm half-grid obstacle bitmap!
                if ob[(hiy0 + dy) * hnx + (hix0 + dx)]:
                    continue
                if ob[(2 * niy) * hnx + (2 * nix)]:
                    continue
                ng = g + step_c * layer_penalty
                nstate = (nix, niy, lyr)
                if ng + 1e-6 < g_cost.get(nstate, 1e18):
                    g_cost[nstate] = ng
                    parent[nstate] = state
                    heapq.heappush(pq, (ng + h(nix, niy), ng, nix, niy, lyr))

            # Via transition
            olyr = 1 - lyr
            if not via_blk[iy * nx + ix]:
                ng = g + via_penalty
                nstate = (ix, iy, olyr)
                if ng + 1e-6 < g_cost.get(nstate, 1e18):
                    g_cost[nstate] = ng
                    parent[nstate] = state
                    heapq.heappush(pq, (ng + h(ix, iy), ng, ix, iy, olyr))

        return None

    def emit_path(self, path: List[Tuple[int, int, int]], net: str, width: float) -> None:
        if len(path) < 2:
            return
        # Extract vias and compress collinear segments
        run_start = path[0]
        prev = path[0]
        prev_dir = None

        for cur in path[1:]:
            if cur[2] != prev[2]:
                # Flush current layer segment before via
                if prev != run_start:
                    x1, y1 = self.grid_xy(run_start[0], run_start[1])
                    x2, y2 = self.grid_xy(prev[0], prev[1])
                    self.segments.append((x1, y1, x2, y2, width, "F.Cu" if prev[2] == 0 else "B.Cu", net))
                vx, vy = self.grid_xy(cur[0], cur[1])
                if (vx, vy, net) not in self.vias:
                    self.vias.append((vx, vy, net))
                run_start = cur
                prev = cur
                prev_dir = None
            else:
                d = (cur[0] - prev[0], cur[1] - prev[1])
                if prev_dir is not None and d != prev_dir:
                    x1, y1 = self.grid_xy(run_start[0], run_start[1])
                    x2, y2 = self.grid_xy(prev[0], prev[1])
                    self.segments.append((x1, y1, x2, y2, width, "F.Cu" if prev[2] == 0 else "B.Cu", net))
                    run_start = prev
                prev_dir = d
                prev = cur

        if prev != run_start:
            x1, y1 = self.grid_xy(run_start[0], run_start[1])
            x2, y2 = self.grid_xy(prev[0], prev[1])
            self.segments.append((x1, y1, x2, y2, width, "F.Cu" if prev[2] == 0 else "B.Cu", net))

    def route_all(self) -> None:
        by_net: Dict[str, List[PadGeom]] = defaultdict(list)
        for p in self.pads:
            if p.net:
                by_net[p.net].append(p)

        # 1) Pre-route all 40 direct 2.54mm horizontal U6 <-> J5/J6 links on F.Cu
        pre_paired: Dict[str, Set[Tuple[str, str, float, float]]] = defaultdict(set)
        u6_pads = {p.num: p for p in self.pads if p.ref == "U6"}
        j5_pads = {p.num: p for p in self.pads if p.ref == "J5"}
        j6_pads = {p.num: p for p in self.pads if p.ref == "J6"}

        for k in range(1, 21):
            pu = u6_pads[str(k)]
            pj = j5_pads[str(21 - k)]
            assert pu.net == pj.net and abs(pu.by - pj.by) < 1e-3
            w = 0.80 if pu.net in ("3.3V", "GND") else 0.40
            self.segments.append((pj.bx, pj.by, pu.bx, pu.by, w, "F.Cu", pu.net))
            pre_paired[pu.net].add((pu.ref, pu.num, pu.bx, pu.by))

        for k in range(21, 41):
            pu = u6_pads[str(k)]
            pj = j6_pads[str(41 - k)]
            assert pu.net == pj.net and abs(pu.by - pj.by) < 1e-3
            w = 0.80 if pu.net in ("3.3V", "GND") else 0.40
            self.segments.append((pu.bx, pu.by, pj.bx, pj.by, w, "F.Cu", pu.net))
            pre_paired[pu.net].add((pu.ref, pu.num, pu.bx, pu.by))

        # 1b) Step-0 Real-World 2-Layer Practice: Fan out EVERY SMD GND pad to its own adjacent GND via FIRST
        # while the board is 100% open! Guarantees ultra-low-inductance return paths & zero boxed-in F.Cu GND pads.
        high_curr_gnd_refs = {"Q1", "U1", "U7", "C1", "C2", "C4", "C13", "C14"}
        gnd_via_nodes: List[Tuple[int, int]] = []
        for p in by_net["GND"]:
            if p.is_tht:
                continue
            # J0 pads sit 0.6-1.2mm from J0's 4 THT GND shield holes; let normal GND pass link them cleanly below J0
            if p.ref == "J0":
                continue
            gw = 0.60 if p.ref in high_curr_gnd_refs else 0.35
            obs_g0, via_g0 = self.build_obstacle_maps("GND", gw)
            ix0, iy0, _ = self.pad_anchor(p, obs_g0, "GND", gw)
            best_v = None
            for r in range(2, 10):
                for dy in range(-r, r + 1):
                    for dx in range(-r, r + 1):
                        if max(abs(dx), abs(dy)) != r:
                            continue
                        ix, iy = ix0 + dx, iy0 + dy
                        if not (0 <= ix < self.nx and 0 <= iy < self.ny):
                            continue
                        if via_g0[iy * self.nx + ix]:
                            continue
        # Reserve J0..U0 USB runway (X: 57..65, Y: 116..119) when placing Step-0 SMD GND fanout vias
                        if 56.5 <= self.gx0 + ix * self.STEP <= 65.5 and 115.8 <= self.gy0 + iy * self.STEP <= 119.2:
                            continue
                        path = self.astar_connect({(ix0, iy0, 0)}, (ix, iy, 0), False, obs_g0, via_g0)
                        if path is not None:
                            best_v = (ix, iy, path)
                            break
                    if best_v is not None:
                        break
                if best_v is not None:
                    break
            if best_v is not None:
                vix, viy, vpath = best_v
                self.emit_path(vpath, "GND", gw)
                vx, vy = self.grid_xy(vix, viy)
                if (vx, vy, "GND") not in self.vias:
                    self.vias.append((vx, vy, "GND"))
                gnd_via_nodes.append((vix, viy))
                pre_paired["GND"].add((p.ref, p.num, p.bx, p.by))

        # 2) Order nets (including GND backbone across THT GND pads + pre-placed SMD GND vias last)
        nets_to_route = [n for n in by_net if not n.startswith("unconnected-(")]

        def net_span(n: str) -> float:
            ps = [p for p in by_net[n] if (p.ref, p.num, p.bx, p.by) not in pre_paired[n]]
            if len(ps) <= 1:
                return 0.0
            xs = [p.bx for p in ps]
            ys = [p.by for p in ps]
            return (max(xs) - min(xs)) + (max(ys) - min(ys))

        def has_smd(n: str) -> bool:
            return any(not p.is_tht for p in by_net[n] if (p.ref, p.num, p.bx, p.by) not in pre_paired[n])

        def priority_key(n: str) -> Tuple[int, float]:
            if n == "GND":
                return (5, 0.0)
            if n in ("USB_DM", "USB_DP", "U0_V3", "XTAL_XI", "XTAL_XO", "5V_REG", "5V_FUSED"):
                return (0, net_span(n))
            if n in ("M1_P", "M1_N", "M2_P", "M2_N", "BATT_POS", "BATT_NEG"):
                return (1, net_span(n))
            # Short local SMD nets before global power rails, global SMD-touching power rails before pure THT-to-THT buses!
            if has_smd(n) and n not in ("3.3V", "VM", "5V"):
                return (2, net_span(n))
            if n in ("3.3V", "VM", "5V"):
                return (3, net_span(n))
            # Pure THT-to-THT nets route effortlessly on F.Cu or B.Cu!
            return (4, net_span(n))

        nets_to_route.sort(key=priority_key)

        for net in nets_to_route:
            # Skip U6 pad when its paired J5/J6 pad is already tied by the 2.54mm bar (and SMD GND pads tied to gnd_via_nodes)
            active_pads = [p for p in by_net[net] if (p.ref, p.num, p.bx, p.by) not in pre_paired[net]]
            if net != "GND" and len(active_pads) <= 1:
                continue

            w_main = 0.40 if net == "GND" else self.net_width(net)
            # Split power rails into high-current backbone pads (routed at 0.8-1.0mm) and low-current fine-SMD taps (0.35mm)
            low_current_smd_refs = {
                "U0", "U2", "R0", "R1", "R2", "R3", "R7", "R9", "R10",
                "C3", "C7", "C8", "C15",
            }
            if net != "GND" and w_main >= 0.80:
                backbone_pads = [
                    p for p in active_pads
                    if p.ref not in low_current_smd_refs and not (p.ref == "U4" and p.num == "13")
                ]
                tap_pads = [
                    p for p in active_pads
                    if p.ref in low_current_smd_refs or (p.ref == "U4" and p.num == "13")
                ]
                if not backbone_pads:
                    backbone_pads, tap_pads = active_pads, []
            else:
                backbone_pads, tap_pads = active_pads, []

            tree_nodes: Set[Tuple[int, int, int]] = set()

            for phase_pads, w in ((backbone_pads, w_main), (tap_pads, 0.35)):
                if not phase_pads and not (net == "GND" and gnd_via_nodes):
                    continue
                if net != "GND" and not tree_nodes and len(phase_pads) <= 1 and not tap_pads:
                    continue
                obs, via_blk = self.build_obstacle_maps(net, w)
                terms: List[Tuple[int, int, int, bool, Optional[PadGeom]]] = []
                for p in phase_pads:
                    ix, iy, lidx = self.pad_anchor(p, obs, net, w)
                    terms.append((ix, iy, lidx, p.is_tht, p))
                if net == "GND":
                    for vix, viy in gnd_via_nodes:
                        obs["F.Cu"][(2 * viy) * self.hnx + (2 * vix)] = 0
                        obs["B.Cu"][(2 * viy) * self.hnx + (2 * vix)] = 0
                        terms.append((vix, viy, 1, True, None))

                if not terms:
                    continue
                if not tree_nodes:
                    sx, sy, sl, s_tht, _ = terms[0]
                    tree_nodes.update({(sx, sy, 0), (sx, sy, 1)} if s_tht else {(sx, sy, sl)})
                    remaining = list(terms[1:])
                else:
                    remaining = list(terms)

                while remaining:
                    remaining.sort(
                        key=lambda t: min(abs(t[0] - q[0]) + abs(t[1] - q[1]) for q in tree_nodes)
                    )
                    tx, ty, tl, t_tht, tp = remaining.pop(0)
                    path = self.astar_connect(tree_nodes, (tx, ty, tl), t_tht, obs, via_blk)
                    if path is None and tp is not None and w > 0.30:
                        w_neck = 0.30
                        obs_n, via_n = self.build_obstacle_maps(net, w_neck)
                        ntx, nty, ntl = self.pad_anchor(tp, obs_n, net, w_neck)
                        path = self.astar_connect(tree_nodes, (ntx, nty, ntl), t_tht, obs_n, via_n)
                        if path is not None:
                            self.emit_path(path, net, w_neck)
                            for node in path:
                                tree_nodes.add(node)
                            if t_tht:
                                tree_nodes.update({(ntx, nty, 0), (ntx, nty, 1)})
                            continue
                    if path is None:
                        desc = f"{tp.ref}.{tp.num} at ({tp.bx}, {tp.by})" if tp else f"GND_via at {self.grid_xy(tx, ty)}"
                        raise RuntimeError(f"Failed to route net '{net}' to {desc}")
                    self.emit_path(path, net, w)
                    for node in path:
                        tree_nodes.add(node)
                    if t_tht:
                        tree_nodes.update({(tx, ty, 0), (tx, ty, 1)})

        # 3) Add clean grid of GND stitching vias ONLY where a 1.3mm radius on BOTH F.Cu & B.Cu is open (zero dangling vias!)
        obs_gnd, via_blk_gnd = self.build_obstacle_maps("GND", 0.35)
        for sx_mm in range(58, 144, 10):
            if 90 <= sx_mm <= 110:
                continue
            for sy_mm in range(68, 134, 10):
                ix, iy = self.to_grid(float(sx_mm), float(sy_mm))
                if via_blk_gnd[iy * self.nx + ix]:
                    continue
                # Verify 2.25mm radius on both F.Cu and B.Cu half-grid is completely clear so both zones pour around via
                hix0, hiy0 = 2 * ix, 2 * iy
                clear_both = True
                for hd_y in range(-18, 19):
                    for hd_x in range(-18, 19):
                        nhx, nhy = hix0 + hd_x, hiy0 + hd_y
                        if not (0 <= nhx < self.hnx and 0 <= nhy < self.hny):
                            clear_both = False
                            break
                        if obs_gnd["F.Cu"][nhy * self.hnx + nhx] or obs_gnd["B.Cu"][nhy * self.hnx + nhx]:
                            clear_both = False
                            break
                    if not clear_both:
                        break
                if clear_both:
                    vx, vy = self.grid_xy(ix, iy)
                    self.vias.append((vx, vy, "GND"))
                    for gj in range(max(0, iy - 6), min(self.ny, iy + 7)):
                        for gi in range(max(0, ix - 6), min(self.nx, ix + 7)):
                            via_blk_gnd[gj * self.nx + gi] = 1


def build_edge_cuts() -> List[str]:
    """Exact 95.0 x 75.0 mm watertight board outline with R3.0 mm corner arcs."""
    x0, x1 = BOARD_X0, BOARD_X1  # 52.5, 147.5
    y0, y1 = BOARD_Y0, BOARD_Y1  # 62.5, 137.5
    r = CORNER_R
    d45 = r * math.cos(math.pi / 4.0)
    items = [
        f'\t(gr_line (start {fmt(x0 + r)} {fmt(y0)}) (end {fmt(x1 - r)} {fmt(y0)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_top")}"))',
        f'\t(gr_arc (start {fmt(x1 - r)} {fmt(y0)}) (mid {fmt(x1 - r + d45)} {fmt(y0 + r - d45)}) (end {fmt(x1)} {fmt(y0 + r)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_tr")}"))',
        f'\t(gr_line (start {fmt(x1)} {fmt(y0 + r)}) (end {fmt(x1)} {fmt(y1 - r)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_right")}"))',
        f'\t(gr_arc (start {fmt(x1)} {fmt(y1 - r)}) (mid {fmt(x1 - r + d45)} {fmt(y1 - r + d45)}) (end {fmt(x1 - r)} {fmt(y1)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_br")}"))',
        f'\t(gr_line (start {fmt(x1 - r)} {fmt(y1)}) (end {fmt(x0 + r)} {fmt(y1)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_bot")}"))',
        f'\t(gr_arc (start {fmt(x0 + r)} {fmt(y1)}) (mid {fmt(x0 + r - d45)} {fmt(y1 - r + d45)}) (end {fmt(x0)} {fmt(y1 - r)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_bl")}"))',
        f'\t(gr_line (start {fmt(x0)} {fmt(y1 - r)}) (end {fmt(x0)} {fmt(y0 + r)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_left")}"))',
        f'\t(gr_arc (start {fmt(x0)} {fmt(y0 + r)}) (mid {fmt(x0 + r - d45)} {fmt(y0 + r - d45)}) (end {fmt(x0 + r)} {fmt(y0)}) (stroke (width 0.1) (type solid)) (layer "Edge.Cuts") (uuid "{det_uuid("edge_tl")}"))',
    ]
    return items


def build_pcb(fp_trees: Dict[str, list]) -> None:
    verify_courtyards(fp_trees)

    all_nets = sorted(
        {
            net
            for c in COMPONENTS
            for net in c.pins.values()
            if net and net != "NC"
        }
        | {
            nc_net_name(c, pnum)
            for c in COMPONENTS
            for pnum, net in c.pins.items()
            if net == "NC"
        }
    )
    net_ids: Dict[str, int] = {"": 0}
    for idx, n in enumerate(all_nets, start=1):
        net_ids[n] = idx

    fp_blocks: List[str] = []
    all_pads: List[PadGeom] = []

    for comp in COMPONENTS:
        fx, fy, frot = comp.pcb_pos
        blk, pads = instantiate_pcb_footprint(
            fp_trees[comp.footprint], comp.ref, comp.value, comp.footprint,
            fx, fy, frot, comp.pins, net_ids, comp,
        )
        fp_blocks.append(blk)
        all_pads.extend(pads)

    for href, hx, hy in MOUNTING_HOLES:
        blk, pads = instantiate_pcb_footprint(
            fp_trees["MountingHole_3.2mm_M3"], href, "M3_Hole", "MountingHole_3.2mm_M3",
            hx, hy, 0.0, {}, net_ids, None,
        )
        fp_blocks.append(blk)
        all_pads.extend(pads)

    router = TwoLayerRouter(all_pads, net_ids)
    router.route_all()

    net_decls = "\n".join(f'\t(net {nid} {quote(nname)})' for nname, nid in net_ids.items())
    edge_cuts = "\n".join(build_edge_cuts())

    # Clean silkscreen board title & connector functional labels in open pad-free zones
    silk_labels = [
        ("GienahOS YB-BST01 VER:3.0", 100.0, 102.0, 1.05, 0.16, "F.SilkS", False, 90),
        ("HC-SR04 FRONT (-Y)", 100.0, 69.2, 0.8, 0.12, "F.SilkS", False, 0),
        ("BT_UART", 100.0, 129.8, 0.8, 0.12, "F.SilkS", False, 0),
        ("USB-ISP", 60.0, 106.2, 0.8, 0.12, "F.SilkS", False, 0),
        ("MPU6050", 60.5, 96.0, 0.8, 0.12, "F.SilkS", False, 0),
        ("M1 RIGHT", 143.0, 77.2, 0.75, 0.12, "F.SilkS", False, 0),
        ("M2 LEFT", 143.0, 97.2, 0.75, 0.12, "F.SilkS", False, 0),
        ("12.6V DC / 3S BATT", 98.0, 136.0, 0.75, 0.12, "B.SilkS", True, 0),
        ("GienahOS STM32 Balance Car Mainboard (95x75mm)", 100.0, 100.0, 1.0, 0.15, "B.SilkS", True, 90),
    ]
    silk_items = []
    for idx, (txt, tx, ty, sz, thk, lyr, mir, rot) in enumerate(silk_labels):
        just = " (justify mirror)" if mir else ""
        silk_items.append(
            f'\t(gr_text {quote(txt)} (at {fmt(tx)} {fmt(ty)} {fmt(rot)}) (layer {quote(lyr)}) '
            f'(uuid "{det_uuid(f"silk_lbl_{idx}")}") '
            f'(effects (font (size {fmt(sz)} {fmt(sz)}) (thickness {fmt(thk)})){just}))'
        )

    seg_items = []
    for idx, (x1, y1, x2, y2, w, lyr, net) in enumerate(router.segments):
        if math.hypot(x2 - x1, y2 - y1) < 1e-5:
            continue
        seg_items.append(
            f'\t(segment (start {fmt(x1)} {fmt(y1)}) (end {fmt(x2)} {fmt(y2)}) '
            f'(width {fmt(w)}) (layer {quote(lyr)}) (net {net_ids[net]}) '
            f'(uuid "{det_uuid(f"seg_{idx}_{net}")}"))'
        )

    via_items = []
    for idx, (vx, vy, net) in enumerate(router.vias):
        via_items.append(
            f'\t(via (at {fmt(vx)} {fmt(vy)}) (size 0.65) (drill 0.3) '
            f'(layers "F.Cu" "B.Cu") (net {net_ids[net]}) '
            f'(uuid "{det_uuid(f"via_{idx}_{net}")}"))'
        )

    gnd_id = net_ids["GND"]
    zx0, zy0, zx1, zy1 = BOARD_X0 + 0.45, BOARD_Y0 + 0.45, BOARD_X1 - 0.45, BOARD_Y1 - 0.45
    zones = []
    for lyr in ("F.Cu", "B.Cu"):
        zones.append(f"""\t(zone
\t\t(net {gnd_id})
\t\t(net_name "GND")
\t\t(layer "{lyr}")
\t\t(uuid "{det_uuid(f"zone_gnd_{lyr}")}")
\t\t(hatch edge 0.5)
\t\t(connect_pads (clearance 0.3))
\t\t(min_thickness 0.25)
\t\t(filled_areas_thickness no)
\t\t(fill yes (thermal_gap 0.35) (thermal_bridge_width 0.4))
\t\t(polygon
\t\t\t(pts
\t\t\t\t(xy {fmt(zx0)} {fmt(zy0)})
\t\t\t\t(xy {fmt(zx1)} {fmt(zy0)})
\t\t\t\t(xy {fmt(zx1)} {fmt(zy1)})
\t\t\t\t(xy {fmt(zx0)} {fmt(zy1)})
\t\t\t)
\t\t)
\t)""")

    pcb_text = f"""(kicad_pcb
\t(version 20240108)
\t(generator "yb_bst01_generator")
\t(generator_version "10.0")
\t(general
\t\t(thickness 1.6)
\t\t(legacy_teardrops no)
\t)
\t(paper "A4")
\t(title_block
\t\t(title "GienahOS YB-BST01 Balance Car Mainboard")
\t\t(date "2026-12-31")
\t\t(rev "VER:3.0")
\t\t(company "GienahOS")
\t)
\t(layers
\t\t(0 "F.Cu" signal)
\t\t(31 "B.Cu" signal)
\t\t(32 "B.Adhes" user "B.Adhesive")
\t\t(33 "F.Adhes" user "F.Adhesive")
\t\t(34 "B.Paste" user)
\t\t(35 "F.Paste" user)
\t\t(36 "B.SilkS" user "B.Silkscreen")
\t\t(37 "F.SilkS" user "F.Silkscreen")
\t\t(38 "B.Mask" user)
\t\t(39 "F.Mask" user)
\t\t(40 "Dwgs.User" user "User.Drawings")
\t\t(41 "Cmts.User" user "User.Comments")
\t\t(42 "Eco1.User" user "User.Eco1")
\t\t(43 "Eco2.User" user "User.Eco2")
\t\t(44 "Edge.Cuts" user)
\t\t(45 "Margin" user)
\t\t(46 "B.CrtYd" user "B.Courtyard")
\t\t(47 "F.CrtYd" user "F.Courtyard")
\t\t(48 "B.Fab" user)
\t\t(49 "F.Fab" user)
\t)
\t(setup
\t\t(stackup
\t\t\t(layer "F.SilkS" (type "Top Silk Screen"))
\t\t\t(layer "F.Paste" (type "Top Solder Paste"))
\t\t\t(layer "F.Mask" (type "Top Solder Mask") (thickness 0.01))
\t\t\t(layer "F.Cu" (type "copper") (thickness 0.035))
\t\t\t(layer "dielectric 1" (type "core") (thickness 1.51) (material "FR4") (epsilon_r 4.5) (loss_tangent 0.02))
\t\t\t(layer "B.Cu" (type "copper") (thickness 0.035))
\t\t\t(layer "B.Mask" (type "Bottom Solder Mask") (thickness 0.01))
\t\t\t(layer "B.Paste" (type "Bottom Solder Paste"))
\t\t\t(layer "B.SilkS" (type "Bottom Silk Screen"))
\t\t\t(copper_finish "HASL with lead")
\t\t\t(dielectric_constraints no)
\t\t)
\t\t(pad_to_mask_clearance 0)
\t\t(allow_soldermask_bridges_in_footprints no)
\t\t(pcbplotparams
\t\t\t(layerselection 0x00010fc_ffffffff)
\t\t\t(plot_on_all_layers_selection 0x0000000_00000000)
\t\t\t(disableapertmacros no)
\t\t\t(usegerberextensions no)
\t\t\t(usegerberattributes yes)
\t\t\t(usegerberadvancedattributes yes)
\t\t\t(creategerberjobfile yes)
\t\t\t(dashed_line_dash_ratio 12.000000)
\t\t\t(dashed_line_gap_ratio 3.000000)
\t\t\t(svgprecision 4)
\t\t\t(plotframeref no)
\t\t\t(mode 1)
\t\t\t(useauxorigin no)
\t\t\t(hpglpennumber 1)
\t\t\t(hpglpenspeed 20)
\t\t\t(hpglpendiameter 15.000000)
\t\t\t(pdf_front_fp_property_popups yes)
\t\t\t(pdf_back_fp_property_popups yes)
\t\t\t(pdf_metadata yes)
\t\t\t(pdf_single_document no)
\t\t\t(dxfpolygonmode yes)
\t\t\t(dxfimperialunits yes)
\t\t\t(dxfusepcbnewfont yes)
\t\t\t(psnegative no)
\t\t\t(psa4output no)
\t\t\t(plotreference yes)
\t\t\t(plotvalue no)
\t\t\t(plotfptext yes)
\t\t\t(plotinvisibletext no)
\t\t\t(sketchpadsonfab no)
\t\t\t(subtractmaskfromsilk yes)
\t\t\t(outputformat 1)
\t\t\t(mirror no)
\t\t\t(drillshape 1)
\t\t\t(scaleselection 1)
\t\t\t(outputdirectory "fab/gerbers/")
\t\t)
\t)
{net_decls}
{edge_cuts}
{chr(10).join(silk_items)}
{chr(10).join(fp_blocks)}
{chr(10).join(seg_items)}
{chr(10).join(via_items)}
{chr(10).join(zones)}
)
"""
    pcb_path = KICAD_DIR / "yb-bst01.kicad_pcb"
    pcb_path.write_text(pcb_text)

    # Native KiCad 10.0.8 zone refill (`--refill-zones --save-board`)
    res = subprocess.run(
        [
            str(KICAD_CLI), "pcb", "drc",
            "--refill-zones", "--save-board",
            "--format", "json",
            "-o", "/tmp/yb-bst01-refill-drc.json",
            str(pcb_path),
        ],
        cwd=KICAD_DIR,
        capture_output=True,
        text=True,
        check=False,
    )
    print(f"[build] kicad-cli zone refill stdout: {res.stdout.strip()}")
    if res.stderr.strip():
        print(f"[build] kicad-cli zone refill stderr: {res.stderr.strip()}")
    assert "(filled_polygon" in pcb_path.read_text(), "Zone refill did not write (filled_polygon ...) blocks!"
    print(f"[build] Routed {len(seg_items)} track segments and {len(via_items)} vias; GND zones filled natively in KiCad 10.0.8.")


def build_project_tables_and_pro() -> None:
    (KICAD_DIR / "fp-lib-table").write_text(
        '(fp_lib_table\n  (version 7)\n  (lib (name "yb-bst01") (type "KiCad") (uri "${KIPRJMOD}/footprints.pretty") (options "") (descr "YB-BST01 VER:3.0 self-contained footprints"))\n)\n'
    )
    (KICAD_DIR / "sym-lib-table").write_text(
        '(sym_lib_table\n  (version 7)\n  (lib (name "yb-bst01") (type "KiCad") (uri "${KIPRJMOD}/yb-bst01.kicad_sym") (options "") (descr "YB-BST01 VER:3.0 project symbols"))\n)\n'
    )
    pro = {
        "board": {
            "design_settings": {
                "defaults": {},
                "diff_pair_dimensions": [],
                "drc_exclusions": [],
                "rules": {
                    "min_clearance": 0.2,
                    "min_copper_edge_clearance": 0.3,
                    "min_hole_clearance": 0.25,
                    "min_hole_to_hole": 0.25,
                    "min_microvia_diameter": 0.2,
                    "min_microvia_drill": 0.1,
                    "min_resolved_spokes": 1,
                    "min_silk_clearance": 0.1,
                    "min_text_height": 0.6,
                    "min_text_thickness": 0.08,
                    "min_through_hole_diameter": 0.3,
                    "min_track_width": 0.2,
                    "min_via_annular_width": 0.13,
                    "min_via_diameter": 0.6,
                },
                "track_widths": [0.25, 0.3, 0.4, 0.5, 0.8, 1.0],
                "via_dimensions": [{"diameter": 0.8, "drill": 0.4}],
            }
        },
        "boards": [],
        "libraries": {
            "pinned_footprint_libs": ["yb-bst01"],
            "pinned_symbol_libs": ["yb-bst01"],
        },
        "meta": {
            "filename": "yb-bst01.kicad_pro",
            "version": 1,
        },
        "net_settings": {
            "classes": [
                {
                    "bus_width": 12,
                    "clearance": 0.2,
                    "diff_pair_gap": 0.25,
                    "diff_pair_via_gap": 0.25,
                    "diff_pair_width": 0.3,
                    "line_style": 0,
                    "microvia_diameter": 0.3,
                    "microvia_drill": 0.1,
                    "name": "Default",
                    "pcb_color": "rgba(0, 0, 0, 0.000)",
                    "schematic_color": "rgba(0, 0, 0, 0.000)",
                    "track_width": 0.25,
                    "via_diameter": 0.8,
                    "via_drill": 0.4,
                    "wire_width": 6,
                }
            ],
            "meta": {"version": 3},
        },
        "pcbnew": {"page_layout_descr_file": ""},
        "sheets": [[det_uuid("yb-bst01-root-sch"), "Root"]],
        "text_variables": {},
    }
    (KICAD_DIR / "yb-bst01.kicad_pro").write_text(json.dumps(pro, indent=2) + "\n")


def main() -> int:
    print("[build] Building YB-BST01 KiCad 10.0 project...")
    build_project_tables_and_pro()
    fp_trees = build_footprint_library()
    build_symbols_and_schematic()
    build_pcb(fp_trees)
    print("[build] Done.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
