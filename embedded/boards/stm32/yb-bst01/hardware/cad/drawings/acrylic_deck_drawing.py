"""ISO A3 engineering drawing for the YB-BST01 universal clear PMMA acrylic deck."""

from pathlib import Path
import sys

import build123d as bd  # noqa: F401

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from cad.eng_drawing import Sheet, eng_drawing

from acrylic_deck import acrylic_deck
import specs as sp


@eng_drawing(out="../PDF/acrylic_deck_drawing.pdf")
def acrylic_deck_drawing():
    part = acrylic_deck().shape
    sheet = Sheet(
        "A3",
        scale=1.5,
        title="UNIVERSAL CLEAR PMMA DECK",
        part_number="YB-BST01-DECK-01",
        material="CLEAR PMMA 4.0 MM",
        revision="A",
        general_tolerance="ISO 2768-m",
        notes=[
            "ALL DIMENSIONS IN MM.",
            "DEBURR LASER EDGES MAX 0.1 MM.",
            "KEEP PROTECTIVE FILM ON FACES.",
        ],
    )
    top, front, right, iso = sheet.three_views(part, iso=True, gap=38)

    # Overall plate envelope (126 x 78 mm)
    top.overall()

    # Outer corner M3 standoff pitch (116 x 68 mm)
    top.dim(
        (sp.CORNER_HOLES[2][0], sp.CORNER_HOLES[2][1], sp.DECK_T),
        (sp.CORNER_HOLES[3][0], sp.CORNER_HOLES[3][1], sp.DECK_T),
    )
    top.dim(
        (sp.CORNER_HOLES[1][0], sp.CORNER_HOLES[1][1], sp.DECK_T),
        (sp.CORNER_HOLES[3][0], sp.CORNER_HOLES[3][1], sp.DECK_T),
        offset=18,
    )

    # Inner PCB M3 standoff pitch (88 x 68 mm — shares 68 mm Y pitch with corner standoffs)
    top.dim(
        (sp.PCB_HOLES[0][0], sp.PCB_HOLES[0][1], sp.DECK_T),
        (sp.PCB_HOLES[1][0], sp.PCB_HOLES[1][1], sp.DECK_T),
        offset=-26,
    )

    # Central 3S battery holder M3 pitch (40 mm)
    top.dim(
        (sp.BATTERY_HOLES[0][0], sp.BATTERY_HOLES[0][1], sp.DECK_T),
        (sp.BATTERY_HOLES[1][0], sp.BATTERY_HOLES[1][1], sp.DECK_T),
        offset=-66,
    )

    # 18x Ø3.2 THRU M3 hole callout
    top.hole(
        (sp.CORNER_HOLES[3][0], sp.CORNER_HOLES[3][1], sp.DECK_T),
        sp.M3_HOLE_D,
        thru=True,
        count=len(sp.ALL_DECK_M3_HOLES),
        angle=40,
    )

    # Sheet thickness (4.0 mm) on front orthographic view
    front.dim(
        (sp.DECK_W / 2.0, 0.0, 0.0),
        (sp.DECK_W / 2.0, 0.0, sp.DECK_T),
        orientation="v",
    )

    return sheet


if __name__ == "__main__":
    acrylic_deck_drawing()
