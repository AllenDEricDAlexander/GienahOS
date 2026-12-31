"""Universal laser-cut clear tinted PMMA acrylic deck (126.0 x 78.0 x 4.0 mm) and 2D DXF profile.

Every tier of the 3-tier YB-BST01 chassis uses this identical plate:
  - 18x Ø3.2 mm M3 holes (4 corner standoffs, 4 inner PCB standoffs, 8 motor bracket, 2 battery box)
  - 4x rounded 18.0 x 4.5 mm wire / strap slots
"""

import build123d as bd
from cad import model

import specs as sp


def _deck_face_2d():
    with bd.BuildSketch(bd.Plane.XY) as sk:
        bd.RectangleRounded(sp.DECK_W, sp.DECK_D, sp.DECK_FILLET)
        with bd.Locations(*sp.ALL_DECK_M3_HOLES):
            bd.Circle(sp.M3_HOLE_D / 2.0, mode=bd.Mode.SUBTRACT)
        with bd.Locations(*sp.WIRE_SLOTS):
            bd.SlotOverall(sp.WIRE_SLOT_W, sp.WIRE_SLOT_H, mode=bd.Mode.SUBTRACT)
    return sk.sketch.face()


@model
def acrylic_deck_profile():
    face = _deck_face_2d()
    face.label = "CUT"
    return face


@model
def acrylic_deck():
    from bd_materials import plastics

    plate = bd.extrude(_deck_face_2d(), amount=sp.DECK_T)
    plate.material = plastics.pmma()
    plate.material.pbr = plate.material.pbr.override(
        transmission=0.92,
        roughness=0.06,
        ior=1.49,
        clearcoat=0.4,
        clearcoat_roughness=0.05,
    )
    plate.color = "#ccecf7"
    plate.label = "acrylic_deck"
    return plate


if __name__ == "__main__":
    acrylic_deck_profile()
    acrylic_deck()
