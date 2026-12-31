"""Black powder-coated 2.0 mm steel L-bracket for GB37-520 motor mounting.

Local coordinate frame (Right / +X orientation):
  - X in [-36.0, 0.0] : Outer vertical web face at X = 0.0, inner web face at X = -2.0,
                        top flange extending inward to X = -36.0.
  - Y in [-20.0, +20.0] : 40.0 mm bracket width, symmetric about Y = 0.0.
  - Z in [-40.0, 0.0] : Top face of flange at Z = 0.0 (placed at Z = 60.95 mm under Deck 1),
                        vertical web extending down to Z = -40.0.
"""

import math

import build123d as bd
from cad import model

import specs as sp


@model
def motor_bracket():
    from cad.build123d import materials

    t = sp.BRACKET_T  # 2.0 mm
    flange_w = sp.BRACKET_FLANGE_W  # 36.0 mm
    web_h = sp.BRACKET_H  # 40.0 mm
    width_y = sp.BRACKET_W  # 40.0 mm

    # Build L-profile in XZ plane and extrude symmetrically along Y (+-20.0 mm)
    with bd.BuildSketch(bd.Plane.XZ) as profile_sk:
        bd.Polygon(
            [
                (0.0, 0.0),
                (-flange_w, 0.0),
                (-flange_w, -t),
                (-t, -t),
                (-t, -web_h),
                (0.0, -web_h),
            ],
            align=None,
        )
        # Outer bend corner at (0, 0) gets exact R2.0 mm fillet; inner corner gets R0.35 mm bend relief
        outer_v = profile_sk.vertices().sort_by_distance((0.0, 0.0))[0]
        bd.fillet(outer_v, radius=sp.BRACKET_BEND_R)
        inner_v = profile_sk.vertices().sort_by_distance((-t, -t))[0]
        bd.fillet(inner_v, radius=0.35)

    body = bd.extrude(profile_sk.sketch, amount=width_y / 2.0, both=True)

    # Round the 4 free outer sheet corners (2 on top flange X=-36, 2 on bottom web Z=-40)
    free_edges = [
        e
        for e in body.edges()
        if (
            (abs(e.center().X + flange_w) < 0.05 and abs(abs(e.center().Y) - width_y / 2.0) < 0.05)
            or (abs(e.center().Z + web_h) < 0.05 and abs(abs(e.center().Y) - width_y / 2.0) < 0.05)
        )
    ]
    if free_edges:
        body = body.fillet(2.5, free_edges)

    # Gearbox center relative to bracket top face (Z_world = 40.50 - 60.95 = -20.45 mm)
    gb_z = sp.GEARBOX_CENTER_Z - sp.BRACKET_TOP_Z  # -20.45 mm
    pilot_z = gb_z - sp.SHAFT_OFFSET  # -27.45 mm

    c_center = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.CENTER)
    cut_tools = []

    # 1. Top flange 4x Ø3.2 mm M3 holes matching DECK BRACKET_HOLES (X_world = 45, 55 -> X_local = -18, -8; Y = +-12)
    for x_local in (45.0 - sp.BRACKET_OUTER_X, 55.0 - sp.BRACKET_OUTER_X):
        for y_local in (-12.0, 12.0):
            cut_tools.append(
                bd.Pos(x_local, y_local, -t / 2.0)
                * bd.Cylinder(sp.BRACKET_M3_HOLE_D / 2.0, t + 2.0, align=c_center)
            )

    # 2. Vertical web Ø13.0 mm pilot boss clearance hole
    cut_tools.append(
        bd.Pos(-t / 2.0, 0.0, pilot_z)
        * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.BRACKET_PILOT_HOLE_D / 2.0, t + 2.0, align=c_center))
    )

    # 3. Vertical web 6x Ø3.2 mm M3 mounting holes on Ø31.0 mm BCD (60 deg spacing)
    bcd_r = sp.GEARBOX_BCD / 2.0
    for deg in sp.GEARBOX_BCD_ANGLES_DEG:
        rad = math.radians(deg)
        hy = bcd_r * math.cos(rad)
        hz = gb_z + bcd_r * math.sin(rad)
        cut_tools.append(
            bd.Pos(-t / 2.0, hy, hz)
            * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.BRACKET_M3_HOLE_D / 2.0, t + 2.0, align=c_center))
        )

    # 4. Coaxial Ø37.30 mm crown clearance saddle along underside of top flange (0.15 mm radial margin to Ø37 gearbox)
    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)
    cut_tools.append(
        bd.Pos(-flange_w - 1.0, 0.0, gb_z)
        * (bd.Rot(0, 90, 0) * bd.Cylinder(sp.GEARBOX_OD / 2.0 + 0.15, flange_w - t + 0.95, align=c_min))
    )

    bracket = body - cut_tools
    bracket.material = materials.powder_coat_black()
    bracket.color = "#22252a"
    bracket.label = "motor_bracket"
    return bracket


if __name__ == "__main__":
    motor_bracket()
