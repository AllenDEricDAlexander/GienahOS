"""ISO A3 engineering drawing for the GB37-520 geared motor + rear Hall encoder."""

from pathlib import Path
import sys

import build123d as bd  # noqa: F401

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from cad.eng_drawing import Sheet, eng_drawing

from gb37_motor import gb37_motor
import specs as sp


@eng_drawing(out="../PDF/gb37_motor_drawing.pdf")
def gb37_motor_drawing():
    part = gb37_motor().shape
    sheet = Sheet(
        "A3",
        scale=1.5,
        title="GB37-520 GEARED MOTOR + ENCODER",
        part_number="YB-BST01-MOT-520",
        material="MOTOR SUB-ASSEMBLY",
        revision="A",
        general_tolerance="ISO 2768-m",
        notes=[
            "ALL DIMENSIONS IN MM.",
            "OUTPUT SHAFT ECCENTRIC -7.0 MM.",
            "REAR 2-CH HALL ENCODER JST PH-6P.",
        ],
    )
    top, front, right, iso = sheet.three_views(part, iso=True, gap=36)

    # Top view: overall length (75.2 mm) & gearbox OD width (37 mm), plus 22.0 mm gearbox length
    top.overall()
    top.dim((-sp.GEARBOX_L, sp.GEARBOX_OD / 2.0, 0.0), (0.0, sp.GEARBOX_OD / 2.0, 0.0))

    # Front view: pilot boss length (6.0 mm), total shaft protrusion (21.0 mm), 7.0 mm shaft offset
    front.dim(
        (0.0, 0.0, -sp.SHAFT_OFFSET - sp.PILOT_BOSS_OD / 2.0),
        (sp.PILOT_BOSS_L, 0.0, -sp.SHAFT_OFFSET - sp.PILOT_BOSS_OD / 2.0),
        orientation="h",
    )
    front.dim(
        (0.0, 0.0, -sp.GEARBOX_OD / 2.0),
        (sp.SHAFT_TOTAL_L, 0.0, -sp.SHAFT_OFFSET - sp.SHAFT_OD / 2.0),
        orientation="h",
    )
    front.dim(
        (-sp.GEARBOX_L - sp.FIT_CLEARANCE - sp.MOTOR_L - sp.FIT_CLEARANCE - sp.ENDBELL_L - sp.FIT_CLEARANCE - sp.ENCODER_PCB_T - sp.FIT_CLEARANCE - sp.ENCODER_CAP_L, 0.0, 0.0),
        (sp.SHAFT_TOTAL_L, 0.0, -sp.SHAFT_OFFSET),
        orientation="v",
    )

    # Right view: Ø37 gearbox (R=18.5), Ø33 motor can (R=16.5), Ø12 pilot boss (R=6.0), Ø6 D-shaft (R=3.0)
    right.diameter((0.0, 0.0, 0.0), sp.GEARBOX_OD / 2.0, angle=45)
    right.diameter((-sp.GEARBOX_L - 10.0, 0.0, 0.0), sp.MOTOR_OD / 2.0, angle=135)
    right.diameter((sp.PILOT_BOSS_L, 0.0, -sp.SHAFT_OFFSET), sp.PILOT_BOSS_OD / 2.0, angle=-50)
    right.diameter((sp.PILOT_BOSS_L + 1.0, 0.0, -sp.SHAFT_OFFSET), sp.SHAFT_OD / 2.0, angle=-18)

    return sheet


if __name__ == "__main__":
    gb37_motor_drawing()
