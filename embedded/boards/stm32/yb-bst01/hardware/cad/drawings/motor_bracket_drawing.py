"""ISO A3 engineering drawing for the GB37-520 SPCC steel L-bracket."""

from pathlib import Path
import sys

import build123d as bd  # noqa: F401

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from cad.eng_drawing import Sheet, eng_drawing

from motor_bracket import motor_bracket
import specs as sp


@eng_drawing(out="../PDF/motor_bracket_drawing.pdf")
def motor_bracket_drawing():
    part = motor_bracket().shape
    sheet = Sheet(
        "A3",
        scale=2.0,
        title="GB37 MOTOR L-BRACKET",
        part_number="YB-BST01-BRK-01",
        material="SPCC STEEL 2.0 MM",
        revision="A",
        general_tolerance="ISO 2768-m",
        notes=[
            "ALL DIMENSIONS IN MM.",
            "BREAK SHARP EDGES 0.2 MM MAX.",
            "FINISH MATTE BLACK POWDER COAT.",
        ],
    )
    top, front, right, iso = sheet.three_views(part, iso=True, gap=28)

    gb_z = sp.GEARBOX_CENTER_Z - sp.BRACKET_TOP_Z  # -20.45 mm
    pilot_z = gb_z - sp.SHAFT_OFFSET  # -27.45 mm
    bcd_r = sp.GEARBOX_BCD / 2.0  # 15.5 mm
    flange_x_outer = 55.0 - sp.BRACKET_OUTER_X  # -8.0 mm
    flange_x_inner = 45.0 - sp.BRACKET_OUTER_X  # -18.0 mm

    # Top view: flange Y width (40 mm on left), M3 hole pitches (10 x 24 mm), 4x M3 callout
    top.dim(
        (-sp.BRACKET_FLANGE_W + 3.0, -sp.BRACKET_W / 2.0, 0.0),
        (-sp.BRACKET_FLANGE_W + 3.0, sp.BRACKET_W / 2.0, 0.0),
        orientation="v",
        offset=-14,
    )
    top.dim((flange_x_inner, -12.0, 0.0), (flange_x_outer, -12.0, 0.0), offset=-25)
    top.dim((flange_x_outer, -12.0, 0.0), (flange_x_outer, 12.0, 0.0), offset=26)
    top.hole(
        (flange_x_outer, -12.0, 0.0),
        sp.BRACKET_M3_HOLE_D,
        thru=True,
        count=4,
        angle=-30,
    )

    # Front view: L-profile overall (36 below, 40 left) and sheet thickness (2.0 mm left inside 40)
    front.dim(
        (-sp.BRACKET_FLANGE_W, -15.0, -sp.BRACKET_T),
        (-sp.BRACKET_FLANGE_W, -15.0, 0.0),
        orientation="v",
        offset=-9,
    )
    front.dim(
        (-sp.BRACKET_FLANGE_W, -15.0, 0.0),
        (0.0, -15.0, -sp.BRACKET_H),
        orientation="v",
        offset=-20,
    )
    front.dim(
        (-sp.BRACKET_FLANGE_W, -15.0, -sp.BRACKET_T),
        (0.0, -15.0, -sp.BRACKET_H),
        orientation="h",
        offset=-10,
    )

    # Right view: vertical web width (40 mm), Ø31 BCD span, Ø13 THRU pilot bore, 6x Ø3.2 THRU BCD holes
    right.dim((0.0, -sp.BRACKET_W / 2.0, -10.0), (0.0, sp.BRACKET_W / 2.0, -10.0), orientation="h")
    right.dim((0.0, -bcd_r, gb_z), (0.0, bcd_r, gb_z), offset=-48)
    right.hole(
        (0.0, 0.0, pilot_z),
        sp.BRACKET_PILOT_HOLE_D,
        thru=True,
        angle=-35,
    )
    right.hole(
        (0.0, bcd_r, gb_z),
        sp.BRACKET_M3_HOLE_D,
        thru=True,
        count=len(sp.GEARBOX_BCD_ANGLES_DEG),
        angle=35,
    )

    return sheet


if __name__ == "__main__":
    motor_bracket_drawing()
