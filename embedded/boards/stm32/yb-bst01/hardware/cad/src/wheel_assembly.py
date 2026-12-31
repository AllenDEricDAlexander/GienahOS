"""Brass 12 mm hex shaft coupler and 67x27 mm 10-spoke balance wheel assembly.

Local coordinate frames:
  - hex_coupler():
      Axis along +X, X in [0.0, 18.0] (16.0 mm 12 mm A/F hex + 2.0 mm Ø8.0 mm M4 wheel boss),
      Ø6.1 mm motor shaft bore from X = 0.0 to 14.8 mm, M4 tap bore through to X = 18.0 mm.
  - balance_wheel():
      Axis along X, centered at origin (X in [-13.5, +13.5], OD = 67.0 mm, width = 27.0 mm).
      -X is inner chassis side (recessed 12.3 mm A/F hex drive socket); +X is outer 10-spoke dish.
      Hub and tire have an exact >= 0.08 mm fit clearance so interference is zero.
"""

import math

import build123d as bd
from cad import model

import specs as sp


@model
def hex_coupler():
    from bd_materials import metals

    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)
    # Regular hexagon: circumscribed radius = (A/F) / sqrt(3)
    circum_r = sp.COUPLER_AF / math.sqrt(3.0)

    with bd.BuildSketch(bd.Plane.YZ) as hex_sk:
        bd.RegularPolygon(radius=circum_r, side_count=6, major_radius=True)
    hex_body = bd.extrude(hex_sk.sketch, amount=sp.COUPLER_HEX_L)

    boss = bd.Pos(sp.COUPLER_HEX_L, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.COUPLER_BOSS_OD / 2.0, sp.COUPLER_BOSS_L, align=c_min)
    )

    shaft_bore = bd.Pos(-0.2, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(sp.COUPLER_BORE_D / 2.0, sp.COUPLER_BORE_DEPTH + 0.2, align=c_min)
    )
    m4_tap_bore = bd.Pos(sp.COUPLER_BORE_DEPTH - 0.2, 0.0, 0.0) * (
        bd.Rot(0, 90, 0)
        * bd.Cylinder(sp.COUPLER_M4_TAP_D / 2.0, sp.COUPLER_L - sp.COUPLER_BORE_DEPTH + 0.5, align=c_min)
    )
    # Radial M3 set-screw hole through top hex flat at X = 5.0 mm
    set_screw_hole = bd.Pos(5.0, 0.0, 0.0) * bd.Cylinder(1.3, sp.COUPLER_AF, align=c_min)

    coupler = (hex_body + boss) - [shaft_bore, m4_tap_bore, set_screw_hole]
    coupler.material = metals.brass()
    coupler.material.pbr = coupler.material.pbr.override(roughness=0.25, metalness=0.92)
    coupler.color = "#d4af37"
    coupler.label = "hex_coupler"
    return coupler


@model
def balance_wheel():
    from bd_materials import plastics
    from cad.build123d import materials

    c_center = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.CENTER)
    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)

    hub_r = sp.WHEEL_HUB_OD / 2.0  # 26.0 mm
    hub_w = 24.4  # X in [-12.2, +12.2]
    rim_inner_r = 23.2

    # --- 1. 10-Spoke Metallic Blue Rim Hub ---
    rim_barrel = (
        bd.Rot(0, 90, 0) * bd.Cylinder(hub_r, hub_w, align=c_center)
    ) - (
        bd.Rot(0, 90, 0) * bd.Cylinder(rim_inner_r, hub_w + 0.4, align=c_center)
    )

    # Central boss spanning X in [-6.0, +8.5] (receives hex_coupler on -X side)
    center_boss = bd.Pos(-6.0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(9.2, 14.5, align=c_min)
    )

    # 10 radial spokes (36 deg pitch) connecting central boss (R=8.5) to outer rim barrel (R=24.0)
    spokes = []
    spoke_len = rim_inner_r - 8.0 + 1.4  # overlaps into boss & rim barrel cleanly
    spoke_r_mid = (8.0 + rim_inner_r) / 2.0
    for i in range(sp.WHEEL_SPOKE_COUNT):
        angle_deg = i * (360.0 / sp.WHEEL_SPOKE_COUNT)
        spoke = (
            bd.Rot(angle_deg, 0, 0)
            * bd.Pos(4.5, 0.0, spoke_r_mid)
            * bd.Box(5.2, 2.8, spoke_len)
        )
        spokes.append(spoke)

    # Subtle inner backing ring near X = +1.5 mm stiffening spoke roots
    web_ring = (
        bd.Pos(2.6, 0.0, 0.0) * (bd.Rot(0, 90, 0) * bd.Cylinder(13.5, 2.2, align=c_center))
    )

    hub_raw = rim_barrel + center_boss + web_ring + spokes

    # Subtract rear 12.30 mm A/F hex socket (X in [-6.2, -0.35]), Ø8.30 mm boss pocket, & Ø4.30 mm M4 hole
    socket_af = sp.COUPLER_AF + 0.30  # 12.30 mm A/F -> 0.15 mm clearance per flat
    socket_circum_r = socket_af / math.sqrt(3.0)
    with bd.BuildSketch(bd.Plane.YZ) as sock_sk:
        bd.RegularPolygon(radius=socket_circum_r, side_count=6, major_radius=True)
    hex_socket = bd.Pos(-6.2, 0.0, 0.0) * bd.extrude(sock_sk.sketch, amount=5.85)  # ends at X = -0.35

    boss_pocket = bd.Pos(-0.40, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder((sp.COUPLER_BOSS_OD + 0.30) / 2.0, 2.10, align=c_min)
    )  # X in [-0.40, +1.70], clearing coupler boss ending at X_local = +1.50
    m4_through = bd.Pos(1.50, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(2.15, 8.0, align=c_min)
    )
    front_cbore = bd.Pos(5.0, 0.0, 0.0) * (
        bd.Rot(0, 90, 0) * bd.Cylinder(4.1, 4.0, align=c_min)
    )

    wheel_hub = hub_raw - [hex_socket, boss_pocket, m4_through, front_cbore]
    wheel_hub.material = materials.anodized("#1e6bb8")
    wheel_hub.color = "#1e6bb8"
    wheel_hub.label = "wheel_hub_10spoke"

    # --- 2. Matte Black Treaded Rubber Tire (Ø67.0 x 27.0 mm, >= 0.08 mm clearance to hub) ---
    tire_r = sp.WHEEL_OD / 2.0  # 33.5 mm
    tire_half_w = sp.WHEEL_W / 2.0  # 13.5 mm
    seat_r = hub_r + 0.08  # 26.08 mm (0.08 mm radial gap to Ø52.00 mm hub)
    seat_half_w = hub_w / 2.0 + 0.10  # 12.30 mm (0.10 mm axial gap to hub faces)
    bead_r = 24.4  # Sidewall bead lip wrapping outside X = +-12.30 mm

    # Revolve clean tire cross-section around X axis (in XY plane revolved about Axis.X)
    shoulder = 1.8
    with bd.BuildSketch(bd.Plane.XZ) as tire_sk:
        bd.Polygon(
            [
                (-tire_half_w, bead_r),
                (-tire_half_w, tire_r - shoulder),
                (-tire_half_w + shoulder, tire_r),
                (tire_half_w - shoulder, tire_r),
                (tire_half_w, tire_r - shoulder),
                (tire_half_w, bead_r),
                (seat_half_w, bead_r),
                (seat_half_w, seat_r),
                (-seat_half_w, seat_r),
                (-seat_half_w, bead_r),
            ],
            align=None,
        )
    tire_base = bd.revolve(tire_sk.sketch, axis=bd.Axis.X, revolution_arc=360.0)

    # Circumferential tread channels (2 grooves at X = +-4.6 mm, keeping center & outer ribs at full Ø67.0 mm)
    groove_depth = 1.3
    circ_grooves = []
    for gx in (-4.6, 4.6):
        g_outer = bd.Pos(gx, 0.0, 0.0) * (bd.Rot(0, 90, 0) * bd.Cylinder(tire_r + 0.5, 1.6, align=c_center))
        g_inner = bd.Pos(gx, 0.0, 0.0) * (
            bd.Rot(0, 90, 0) * bd.Cylinder(tire_r - groove_depth, 2.0, align=c_center)
        )
        circ_grooves.append(g_outer - g_inner)

    # 24 lateral tread grooves offset by half-pitch (7.5 deg) so solid tread blocks sit squarely at 0/90/180/270 deg
    # (preserving exact Z = 0.0 ground contact patch and 67.0 x 67.0 x 27.0 mm bounds!)
    lat_grooves = []
    num_lugs = 24
    for i in range(num_lugs):
        ang = (i + 0.5) * (360.0 / num_lugs)
        # Alternate slight chevron angle across center rib without cutting the very center spine
        lug_cut = (
            bd.Rot(ang, 0, 0)
            * bd.Pos(0.0, 0.0, tire_r - groove_depth / 2.0 + 0.35)
            * bd.Box(sp.WHEEL_W - 3.6, 1.7, groove_depth + 0.7)
        )
        lat_grooves.append(lug_cut)

    rubber_tire = tire_base - circ_grooves - lat_grooves
    rubber_tire.material = plastics.rubber()
    rubber_tire.material.pbr = rubber_tire.material.pbr.override(roughness=0.88, metalness=0.0)
    rubber_tire.color = "#1f2125"
    rubber_tire.label = "treaded_rubber_tire"

    return bd.Compound(children=[wheel_hub, rubber_tire], label="balance_wheel")


if __name__ == "__main__":
    hex_coupler()
    balance_wheel()
