"""Complete 3-tier YB-BST01 self-balancing robot 3D assembly.

Global right-handed 3D coordinate frame (SPEC.md VER:3.0, (-Y) x (+Z) = -X):
  -X : Right / Starboard wheel M1 | +X : Left / Port wheel M2
  -Y : Front (HC-SR04 on J3)      | +Y : Rear (J1 DC-005 / J2 / S1 / J4 BT_UART)
  +Z : Upward from floor          | Z = 0.0 at bottom of Ø67.0 mm tires
"""

import math

import build123d as bd
from cad import model

from acrylic_deck import acrylic_deck
from gb37_motor import gb37_motor
from modules_3d import battery_box_3s, hcsr04_module, yb_bst01_pcba_3d
from motor_bracket import motor_bracket
import specs as sp
from wheel_assembly import balance_wheel, hex_coupler


def _make_brass_hex_standoff(height_mm, label):
    from bd_materials import metals

    circum_r = sp.STANDOFF_HEX_AF / math.sqrt(3.0)
    with bd.BuildSketch(bd.Plane.XY) as sk:
        bd.RegularPolygon(radius=circum_r, side_count=6, major_radius=True)
        bd.Circle(sp.STANDOFF_BORE_D / 2.0, mode=bd.Mode.SUBTRACT)
    post = bd.extrude(sk.sketch.face(), amount=height_mm)
    post.material = metals.brass()
    post.material.pbr = post.material.pbr.override(roughness=0.26, metalness=0.92)
    post.color = "#d4af37"
    post.label = label
    return post


@model
def yb_bst01_car():
    deck_shape = acrylic_deck().shape
    bracket_shape = motor_bracket().shape
    motor_shape = gb37_motor().shape
    coupler_shape = hex_coupler().shape
    wheel_shape = balance_wheel().shape
    pcba_shape = yb_bst01_pcba_3d().shape
    hcsr_shape = hcsr04_module().shape
    batt_shape = battery_box_3s().shape

    children = []

    # 1. 3x Clear tinted PMMA acrylic decks at Z = 61.0, 100.0, 129.0 mm
    for tier_idx, dz in enumerate((sp.DECK1_Z, sp.DECK2_Z, sp.DECK3_Z), start=1):
        d_inst = bd.Pos(0.0, 0.0, dz) * deck_shape
        d_inst.label = f"acrylic_deck_tier{tier_idx}"
        children.append(d_inst)

    # 2. Brass M3 hex standoffs (with 0.05 mm axial mating micro-clearance to avoid PMMA mottling & touch hits)
    gap = sp.FIT_CLEARANCE  # 0.05 mm

    # 4x M3x9.0 mm PCB standoffs at (+-44, +-34): Deck 1 top (65.00) -> PCBA bottom (74.05)
    z_pcb_post_0 = sp.DECK1_Z + sp.DECK_T + gap  # 65.05
    h_pcb_post = sp.PCB_Z - gap - z_pcb_post_0  # 8.95 mm
    pcb_post_proto = _make_brass_hex_standoff(h_pcb_post, "standoff_m3x9")
    for idx, (hx, hy) in enumerate(sp.PCB_HOLES, start=1):
        inst = bd.Pos(hx, hy, z_pcb_post_0) * pcb_post_proto
        inst.label = f"pcb_standoff_m3x9_{idx}"
        children.append(inst)

    # 4x M3x35.0 mm Tier-1 corner standoffs at (+-58, +-34): Deck 1 top (65.00) -> Deck 2 bottom (100.00)
    z_t1_post_0 = sp.DECK1_Z + sp.DECK_T + gap  # 65.05
    h_t1_post = (sp.DECK2_Z - gap) - z_t1_post_0  # 34.90 mm
    t1_post_proto = _make_brass_hex_standoff(h_t1_post, "standoff_m3x35")
    for idx, (hx, hy) in enumerate(sp.CORNER_HOLES, start=1):
        inst = bd.Pos(hx, hy, z_t1_post_0) * t1_post_proto
        inst.label = f"tier1_standoff_m3x35_{idx}"
        children.append(inst)

    # 4x M3x25.0 mm Tier-2 corner standoffs at (+-58, +-34): Deck 2 top (104.00) -> Deck 3 bottom (129.00)
    z_t2_post_0 = sp.DECK2_Z + sp.DECK_T + gap  # 104.05
    h_t2_post = (sp.DECK3_Z - gap) - z_t2_post_0  # 24.90 mm
    t2_post_proto = _make_brass_hex_standoff(h_t2_post, "standoff_m3x25")
    for idx, (hx, hy) in enumerate(sp.CORNER_HOLES, start=1):
        inst = bd.Pos(hx, hy, z_t2_post_0) * t2_post_proto
        inst.label = f"tier2_standoff_m3x25_{idx}"
        children.append(inst)

    # 3. Right / Starboard (-X, M1, rotated 180 deg around Z) & Left / Port (+X, M2) drivetrain assemblies
    bracket_r = (bd.Pos(-sp.BRACKET_OUTER_X, 0.0, sp.BRACKET_TOP_Z) * bd.Rot(0, 0, 180)) * bracket_shape
    bracket_r.label = "motor_bracket_right_m1"
    bracket_l = bd.Pos(sp.BRACKET_OUTER_X, 0.0, sp.BRACKET_TOP_Z) * bracket_shape
    bracket_l.label = "motor_bracket_left_m2"
    children.extend([bracket_r, bracket_l])

    motor_r = (bd.Pos(-sp.GEARBOX_MOUNT_X, 0.0, sp.GEARBOX_CENTER_Z) * bd.Rot(0, 0, 180)) * motor_shape
    motor_r.label = "gb37_motor_right_m1"
    motor_l = bd.Pos(sp.GEARBOX_MOUNT_X, 0.0, sp.GEARBOX_CENTER_Z) * motor_shape
    motor_l.label = "gb37_motor_left_m2"
    children.extend([motor_r, motor_l])

    coupler_r = (bd.Pos(-sp.COUPLER_INNER_X, 0.0, sp.AXLE_Z) * bd.Rot(0, 0, 180)) * coupler_shape
    coupler_r.label = "hex_coupler_right_m1"
    coupler_l = bd.Pos(sp.COUPLER_INNER_X, 0.0, sp.AXLE_Z) * coupler_shape
    coupler_l.label = "hex_coupler_left_m2"
    children.extend([coupler_r, coupler_l])

    wheel_r = (bd.Pos(-sp.WHEEL_CENTER_X, 0.0, sp.AXLE_Z) * bd.Rot(0, 0, 180)) * wheel_shape
    wheel_r.label = "balance_wheel_right_m1"
    wheel_l = bd.Pos(sp.WHEEL_CENTER_X, 0.0, sp.AXLE_Z) * wheel_shape
    wheel_l.label = "balance_wheel_left_m2"
    children.extend([wheel_r, wheel_l])

    # 4. Mainboard PCBA (Z = 74.05 mm), Front HC-SR04 Ultrasonic (J3 at Y = -34.50 mm), & 3S Battery Box (Z = 104.05 mm)
    pcba_inst = bd.Pos(0.0, 0.0, sp.PCB_Z) * pcba_shape
    pcba_inst.label = "yb_bst01_pcba"
    children.append(pcba_inst)

    hcsr_inst = bd.Pos(0.0, sp.HCSR04_Y, sp.HCSR04_Z) * hcsr_shape
    hcsr_inst.label = "hcsr04_front_ultrasonic"
    children.append(hcsr_inst)

    batt_inst = bd.Pos(0.0, 0.0, sp.BATTERY_BOX_Z) * batt_shape
    batt_inst.label = "battery_box_3s_pack"
    children.append(batt_inst)

    return bd.Compound(children=children, label="yb_bst01_car")


if __name__ == "__main__":
    yb_bst01_car()
