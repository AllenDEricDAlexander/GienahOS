"""GB37-520 geared DC motor with rear magnetic Hall quadrature encoder.

Local coordinate frame:
  - Gearbox front mounting face lies on X = 0.0.
  - Gearbox & 520 motor axis lies on (Y = 0.0, Z = 0.0), extending along -X.
  - Eccentric Ø12x6 pilot boss & Ø6x15 steel D-shaft lie at (Y = 0.0, Z = -7.0),
    protruding along +X.
  - Rotating 180 deg around Z in the top-level assembly places the left motor
    while keeping the -7.0 mm shaft offset downward (-Z) on both wheels.
"""

import math

import build123d as bd
from cad import model

import specs as sp


@model
def gb37_motor():
    from bd_materials import metals, plastics
    from cad.build123d import materials

    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)

    # 1. Silver aluminum Ø37.0 x 22.0 mm gearbox + eccentric Ø12.0 x 6.0 mm pilot boss
    gearbox_cyl = bd.Pos(-sp.GEARBOX_L, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.GEARBOX_OD / 2.0, sp.GEARBOX_L, align=c_min)
    )
    # Subtle front gearplate seam groove at X = -3.2 mm
    seam_ring = (
        bd.Pos(-3.4, 0.0, 0.0)
        * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.GEARBOX_OD / 2.0 + 0.2, 0.4, align=c_min))
    ) - (
        bd.Pos(-3.5, 0.0, 0.0)
        * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.GEARBOX_OD / 2.0 - 0.25, 0.6, align=c_min))
    )
    pilot_boss = bd.Pos(0.0, 0.0, -sp.SHAFT_OFFSET) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.PILOT_BOSS_OD / 2.0, sp.PILOT_BOSS_L, align=c_min)
    )

    # Cut tools: 6x Ø3.0 x 3.5 mm blind holes on Ø31.0 mm BCD + Ø6.3 mm shaft clearance bore
    bcd_r = sp.GEARBOX_BCD / 2.0
    cut_tools = [
        bd.Pos(-2.0, 0.0, -sp.SHAFT_OFFSET)
        * (bd.Rot(0, 90, 0) * bd.Cylinder((sp.SHAFT_OD + 0.3) / 2.0, sp.PILOT_BOSS_L + 2.2, align=c_min))
    ]
    for deg in sp.GEARBOX_BCD_ANGLES_DEG:
        rad = math.radians(deg)
        hy = bcd_r * math.cos(rad)
        hz = bcd_r * math.sin(rad)
        cut_tools.append(
            bd.Pos(-sp.GEARBOX_HOLE_DEPTH, hy, hz)
            * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.GEARBOX_HOLE_D / 2.0, sp.GEARBOX_HOLE_DEPTH + 0.2, align=c_min))
        )

    gearbox = (gearbox_cyl + pilot_boss) - seam_ring - cut_tools
    gearbox.material = metals.aluminum()
    gearbox.material.pbr = gearbox.material.pbr.override(roughness=0.28, metalness=0.9)
    gearbox.color = "#c8cfd8"
    gearbox.label = "gearbox_housing"

    # 2. Steel eccentric D-shaft: Ø6.0 mm, protruding 15.0 mm past pilot boss (5.5 mm A/F x 12.0 mm flat)
    shaft_x0 = 0.10
    shaft_len = sp.SHAFT_TOTAL_L - shaft_x0
    shaft_raw = bd.Pos(shaft_x0, 0.0, -sp.SHAFT_OFFSET) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.SHAFT_OD / 2.0, shaft_len, align=c_min)
    )
    # Cut 0.5 mm flat off +Z top over outer 12.0 mm (X in [9.0, 21.0]) so across-flat = 5.5 mm
    flat_depth = sp.SHAFT_OD - sp.SHAFT_FLAT_AF  # 0.5 mm
    flat_z_bottom = -sp.SHAFT_OFFSET + (sp.SHAFT_OD / 2.0 - flat_depth)
    d_flat_cut = bd.Pos(
        sp.SHAFT_TOTAL_L - sp.SHAFT_FLAT_L / 2.0,
        0.0,
        flat_z_bottom + 1.0,
    ) * bd.Box(sp.SHAFT_FLAT_L + 0.2, sp.SHAFT_OD + 2.0, 2.0)
    shaft = shaft_raw - d_flat_cut
    shaft.material = metals.stainless()
    shaft.material.pbr = shaft.material.pbr.override(roughness=0.20, metalness=0.95)
    shaft.color = "#e1e6ec"
    shaft.label = "output_d_shaft"

    # 3. Dark metallic Ø33.0 x 23.0 mm 520 DC motor can (0.05 mm axial gap behind gearbox)
    can_x1 = -sp.GEARBOX_L - sp.FIT_CLEARANCE  # -22.05
    can_x0 = can_x1 - sp.MOTOR_L  # -45.05
    motor_can = bd.Pos(can_x0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.MOTOR_OD / 2.0, sp.MOTOR_L, align=c_min)
    )
    motor_can.material = metals.mild_steel()
    motor_can.material.pbr = motor_can.material.pbr.override(roughness=0.38, metalness=0.85)
    motor_can.color = "#2d3136"
    motor_can.label = "motor_can_520"

    # 4. Black rear plastic endbell (0.05 mm gap behind motor can)
    eb_x1 = can_x0 - sp.FIT_CLEARANCE  # -45.10
    eb_x0 = eb_x1 - sp.ENDBELL_L  # -46.50
    endbell = bd.Pos(eb_x0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.ENDBELL_OD / 2.0, sp.ENDBELL_L, align=c_min)
    )
    endbell.material = plastics.abs_()
    endbell.color = "#1b1d20"
    endbell.label = "rear_endbell"

    # 5. Blue Ø33.0 x 1.6 mm Hall encoder PCB (0.05 mm gap behind endbell)
    pcb_x1 = eb_x0 - sp.FIT_CLEARANCE  # -46.55
    pcb_x0 = pcb_x1 - sp.ENCODER_PCB_T  # -48.15
    enc_pcb = bd.Pos(pcb_x0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.ENCODER_PCB_OD / 2.0, sp.ENCODER_PCB_T, align=c_min)
    )
    # Small decorative mounting notches / wire solder holes clear of connector & cap
    enc_holes = [
        bd.Pos(pcb_x0 - 0.1, hy, 0.0)
        * (bd.Rot(0, 90, 0) * bd.Cylinder(0.8, sp.ENCODER_PCB_T + 0.2, align=c_min))
        for hy in (-12.5, 12.5)
    ]
    enc_pcb = enc_pcb - enc_holes
    enc_pcb.material = materials.soldermask("#1b5e91")
    enc_pcb.color = "#1b5e91"
    enc_pcb.label = "hall_encoder_pcb"

    # 6. Black Ø14.0 x 6.0 mm magnetic encoder disk protective cap (0.05 mm gap behind PCB)
    cap_x1 = pcb_x0 - sp.FIT_CLEARANCE  # -48.20
    cap_x0 = cap_x1 - sp.ENCODER_CAP_L  # -54.20
    mag_cap = bd.Pos(cap_x0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.ENCODER_CAP_OD / 2.0, sp.ENCODER_CAP_L, align=c_min)
    )
    mag_cap.material = plastics.abs_()
    mag_cap.color = "#181a1d"
    mag_cap.label = "magnetic_disk_cap"

    # 7. White JST PH-6P 6-pin shrouded connector housing on rear of encoder PCB
    # Positioned at Z = +11.2 mm (bottom at +9.0 mm, well clear of Ø14 mm cap R=7.0 mm)
    jst_d = 5.6
    jst_w = 13.6  # 6 pins at 2.0 mm pitch + shroud walls
    jst_h = 4.4
    jst_x_center = cap_x1 - jst_d / 2.0
    jst_outer = bd.Pos(jst_x_center, 0.0, 11.2) * bd.Box(jst_d, jst_w, jst_h)
    jst_cavity = bd.Pos(jst_x_center - 0.6, 0.0, 11.2) * bd.Box(jst_d - 1.0, jst_w - 1.4, jst_h - 1.2)
    jst_housing = jst_outer - jst_cavity
    jst_housing.material = materials.connector_housing("#f2efe9")
    jst_housing.color = "#f2efe9"
    jst_housing.label = "ph6p_connector"

    return bd.Compound(
        children=[
            gearbox,
            shaft,
            motor_can,
            endbell,
            enc_pcb,
            mag_cap,
            jst_housing,
        ],
        label="gb37_motor",
    )


if __name__ == "__main__":
    gb37_motor()
