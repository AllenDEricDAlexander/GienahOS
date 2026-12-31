"""ISO A3 engineering drawing for the complete 97-part YB-BST01 balance car assembly."""

from pathlib import Path
import sys

import build123d as bd  # noqa: F401

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from cad.eng_drawing import Sheet, eng_drawing

import specs as sp
from yb_bst01_assembly import yb_bst01_car


@eng_drawing(out="../PDF/yb_bst01_assembly_drawing.pdf")
def yb_bst01_assembly_drawing():
    part = yb_bst01_car().shape
    sheet = Sheet(
        "A3",
        scale=0.6,
        title="YB-BST01 SELF-BALANCING CAR",
        part_number="YB-BST01-ASSY-V3",
        material="MECHATRONIC ASSY",
        revision="A",
        general_tolerance="ISO 2768-m",
        notes=[
            "ALL DIMENSIONS IN MM.",
            "-Y FRONT HC-SR04 ULTRASONIC.",
            "3X CLEAR PMMA DECKS 4.0 MM.",
        ],
    )
    top, front, right, iso = sheet.three_views(part, iso=True, gap=34)

    # Top view: overall width (195 mm) and overall depth (86.35 mm)
    top.overall()

    # Front view: wheel track (168 mm), overall height (133 mm), and Deck 1/2/3 Z-elevations (61, 100, 129)
    front.dim(
        (-sp.WHEEL_CENTER_X, 0.0, 0.0),
        (sp.WHEEL_CENTER_X, 0.0, 0.0),
        orientation="h",
    )
    front.dim(
        (sp.WHEEL_CENTER_X, 0.0, 0.0),
        (sp.DECK_W / 2.0, 0.0, sp.CAR_OVERALL_H),
        orientation="v",
        offset=24,
    )
    front.dim(
        (-sp.WHEEL_CENTER_X, 0.0, 0.0),
        (-sp.DECK_W / 2.0, 0.0, sp.DECK1_Z),
        orientation="v",
        offset=-16,
    )
    front.dim(
        (-sp.WHEEL_CENTER_X, 0.0, 0.0),
        (-sp.DECK_W / 2.0, 0.0, sp.DECK2_Z),
        orientation="v",
        offset=-26,
    )
    front.dim(
        (-sp.WHEEL_CENTER_X, 0.0, 0.0),
        (-sp.DECK_W / 2.0, 0.0, sp.DECK3_Z),
        orientation="v",
        offset=-36,
    )

    # Right view: wheel OD (Ø67 via R=33.5) and axle Z height (33.5 mm)
    right.diameter(
        (sp.WHEEL_CENTER_X, 0.0, sp.AXLE_Z),
        sp.WHEEL_OD / 2.0,
        angle=45,
    )
    right.dim(
        (sp.WHEEL_CENTER_X, 0.0, 0.0),
        (sp.WHEEL_CENTER_X, -sp.WHEEL_OD / 2.0, sp.AXLE_Z),
        orientation="v",
    )

    return sheet


if __name__ == "__main__":
    yb_bst01_assembly_drawing()
