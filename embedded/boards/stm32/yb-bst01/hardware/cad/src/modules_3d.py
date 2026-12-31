"""3D electronic & power sub-assemblies for YB-BST01 (VER:3.0):
  - yb_bst01_pcba_3d() : 95.0 x 75.0 x 1.6 mm mainboard PCBA matching yb-bst01.kicad_pcb
                         under the exact rigid-body 3D isometry:
                           (X_mcad, Y_mcad) = (100.0 - X_kicad, Y_kicad - 100.0)
                         with U6 STM32F103C8T6 BluePill + J5/J6 1x20 headers, U4 red
                         TB6612FNG + tandem M1/M2 JST-PH-6P on -X (Starboard), U5 blue
                         GY-521 MPU6050 + J0/U0/Y1/D5/F0 USB-ISP on +X (Port), front -Y
                         J3/U3/J7, rear +Y J4/J2/J1/S1, U1/U7/U2/Q1..Q3, and C1/C2/C4/C13/C14.
  - hcsr04_module()    : 45.0 x 20.0 x 1.6 mm vertical ultrasonic rangefinder with
                         2x Ø16.0 x 12.0 mm aluminum transducers at 26.0 mm pitch.
  - battery_box_3s()   : 59.5 x 77.5 x 21.3 mm black ABS 3-slot 18650 cradle holding
                         3x Ø18.0 x 65.0 mm blue Li-ion cells (0.15 mm cradle clearance).

Every sub-part inside each Compound maintains >= 0.05 mm physical clearance so
`cad model interference` reports zero overlaps.
"""

import build123d as bd
from cad import model

import specs as sp


def _box_zmin(w_x, d_y, h_z, x=0.0, y=0.0, z=0.0):
    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)
    return bd.Pos(x, y, z) * bd.Box(w_x, d_y, h_z, align=c_min)


def _cyl_zmin(r, h_z, x=0.0, y=0.0, z=0.0):
    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)
    return bd.Pos(x, y, z) * bd.Cylinder(r, h_z, align=c_min)


def _make_pin_array_1d(count, pitch_y, x_center, y_center, z_base_top):
    """Build a single connected gold pin comb (0.05 mm above plastic base) for 1xN male headers."""
    z_pin_0 = z_base_top + sp.FIT_CLEARANCE
    runner = _box_zmin(0.64, (count - 1) * pitch_y + 0.64, 0.35, x=x_center, y=y_center, z=z_pin_0)
    posts = [
        _box_zmin(
            0.64,
            0.64,
            5.25,
            x=x_center,
            y=y_center + (i - (count - 1) / 2.0) * pitch_y,
            z=z_pin_0,
        )
        for i in range(count)
    ]
    comb = runner + posts
    return comb


@model
def yb_bst01_pcba_3d():
    from bd_materials import metals, plastics
    from cad.build123d import materials

    parts = []
    z_top = sp.PCB_T + sp.FIT_CLEARANCE  # 1.65 mm

    # -----------------------------------------------------------------------
    # 1. Mainboard 95.0 x 75.0 x 1.6 mm blue FR-4 PCB (R3.0, 4x Ø3.2 mm M3)
    # -----------------------------------------------------------------------
    with bd.BuildSketch(bd.Plane.XY) as pcb_sk:
        bd.RectangleRounded(sp.PCB_W, sp.PCB_D, sp.PCB_FILLET)
        with bd.Locations(*sp.PCB_HOLES):
            bd.Circle(sp.M3_HOLE_D / 2.0, mode=bd.Mode.SUBTRACT)
    main_pcb = bd.extrude(pcb_sk.sketch.face(), amount=sp.PCB_T)
    main_pcb.material = materials.soldermask("#13528a")
    main_pcb.color = "#13528a"
    main_pcb.label = "mainboard_pcb"
    parts.append(main_pcb)

    # -----------------------------------------------------------------------
    # 2. U6 STM32F103C8T6 BluePill (0.0, 0.0) + J5 (+10.16, 0.0) & J6 (-10.16, 0.0)
    # -----------------------------------------------------------------------
    for tag, hx in (("j6_starboard", -7.62), ("j5_port", 7.62)):
        hdr = _box_zmin(2.40, 50.8, 8.5, x=hx, y=0.0, z=z_top)
        hdr.material = materials.connector_housing("#1f2226")
        hdr.color = "#1f2226"
        hdr.label = f"u6_bluepill_socket_{tag}"
        parts.append(hdr)

    # Flanking 1x20 male expansion pin headers J5 (+10.16, 0.0) & J6 (-10.16, 0.0)
    # Base height 2.50 mm + gold pins 5.25 mm -> pin top at Z = 9.45 mm (0.75 mm below U6 PCB at 10.20 mm!)
    for ref_tag, mx in (("j5_port", 10.16), ("j6_starboard", -10.16)):
        m_base = _box_zmin(2.40, 50.8, 2.50, x=mx, y=0.0, z=z_top)
        m_base.material = plastics.nylon()
        m_base.color = "#1f2226"
        m_base.label = f"{ref_tag}_header_base"
        parts.append(m_base)

        m_pins = _make_pin_array_1d(20, 2.54, x_center=mx, y_center=0.0, z_base_top=z_top + 2.50)
        m_pins.material = metals.brass()
        m_pins.color = "#e5c158"
        m_pins.label = f"{ref_tag}_header_pins"
        parts.append(m_pins)

    z_bp = z_top + 8.5 + sp.FIT_CLEARANCE  # 10.20 mm
    with bd.BuildSketch(bd.Plane.XY) as bp_sk:
        bd.RectangleRounded(22.86, 53.34, 1.0)
    bp_pcb = bd.Pos(0.0, 0.0, z_bp) * bd.extrude(bp_sk.sketch.face(), amount=1.6)
    bp_pcb.material = materials.soldermask("#18609c")
    bp_pcb.color = "#18609c"
    bp_pcb.label = "u6_stm32_bluepill_pcb"
    parts.append(bp_pcb)

    # BluePill top components oriented identically to U6 silkscreen in pcb_top.png (SWD at -Y, USB at +Y)
    z_bp_top = z_bp + 1.6 + sp.FIT_CLEARANCE  # 11.85 mm
    mcu = bd.Pos(0.0, -2.0, z_bp_top) * (
        bd.Rot(0, 0, 45) * bd.Box(7.0, 7.0, 1.4, align=(bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN))
    )
    mcu.material = materials.mold_compound()
    mcu.color = "#191b1e"
    mcu.label = "u6_stm32f103c8t6_ic"
    parts.append(mcu)

    bp_xtal = _box_zmin(10.4, 4.4, 3.5, x=0.0, y=-11.0, z=z_bp_top)
    bp_xtal.material = metals.aluminum()
    bp_xtal.color = "#d2d7df"
    bp_xtal.label = "u6_bluepill_8mhz_xtal"
    parts.append(bp_xtal)

    swd_hdr = _box_zmin(10.2, 2.5, 3.5, x=0.0, y=-24.2, z=z_bp_top)
    swd_hdr.material = materials.connector_housing("#24272b")
    swd_hdr.color = "#24272b"
    swd_hdr.label = "u6_bluepill_swd_header"
    parts.append(swd_hdr)

    boot_jmp = _box_zmin(5.2, 5.2, 4.5, x=0.0, y=9.5, z=z_bp_top)
    boot_jmp.material = plastics.nylon()
    boot_jmp.color = "#e2b824"
    boot_jmp.label = "u6_bluepill_boot_jumpers"
    parts.append(boot_jmp)

    rst_btn = _box_zmin(4.2, 3.2, 2.0, x=-4.2, y=17.0, z=z_bp_top)
    rst_btn.material = metals.stainless()
    rst_btn.color = "#dfe4ea"
    rst_btn.label = "u6_bluepill_reset_button"
    parts.append(rst_btn)

    bp_usb = _box_zmin(7.5, 5.5, 2.7, x=0.0, y=23.9, z=z_bp_top)
    bp_usb.material = metals.stainless()
    bp_usb.color = "#cfd5dc"
    bp_usb.label = "u6_bluepill_micro_usb"
    parts.append(bp_usb)

    # -----------------------------------------------------------------------
    # 3. Starboard (-X) Motor Drive Zone: U4 TB6612FNG (-28.0, -4.0) + Tandem M1 & M2
    # -----------------------------------------------------------------------
    for side, thx in (("inner", -20.38), ("outer", -35.62)):
        th = _box_zmin(2.40, 20.32, 8.5, x=thx, y=-4.0, z=z_top)
        th.material = materials.connector_housing("#1f2226")
        th.color = "#1f2226"
        th.label = f"u4_tb6612_socket_{side}"
        parts.append(th)

    tb_pcb = _box_zmin(20.4, 20.4, 1.6, x=-28.0, y=-4.0, z=z_bp)
    tb_pcb.material = materials.soldermask("#b82025")
    tb_pcb.color = "#b82025"
    tb_pcb.label = "u4_tb6612fng_red_pcb"
    parts.append(tb_pcb)

    tb_ic = _box_zmin(8.2, 5.6, 1.5, x=-28.0, y=-4.5, z=z_bp_top)
    tb_ic.material = materials.mold_compound()
    tb_ic.color = "#181a1d"
    tb_ic.label = "u4_tb6612fng_ssop24"
    parts.append(tb_ic)

    tb_cap = _box_zmin(3.5, 2.8, 1.8, x=-28.0, y=2.5, z=z_bp_top)
    tb_cap.material = plastics.abs_()
    tb_cap.color = "#dca624"
    tb_cap.label = "u4_tb6612_tantalum_cap"
    parts.append(tb_cap)

    # M1 (-43.0, -14.0) & M2 (-43.0, +8.0): BOTH tandem white JST-PH-6P on -X Starboard edge!
    for tag, my in (("m1_right", -14.0), ("m2_left", 8.0)):
        outer = _box_zmin(5.6, 13.8, 6.4, x=-43.0, y=my, z=z_top)
        cav = _box_zmin(4.0, 12.2, 5.0, x=-43.0, y=my, z=z_top + 1.6)
        side_slot = _box_zmin(2.0, 9.0, 4.4, x=-45.2, y=my, z=z_top + 2.2)
        ph = outer - cav - side_slot
        ph.material = materials.connector_housing("#f2efe9")
        ph.color = "#f2efe9"
        ph.label = f"{tag}_ph6p_header"
        parts.append(ph)

    # -----------------------------------------------------------------------
    # 4. Port (+X) IMU Zone: U5 GY-521 MPU6050 (+32.0, -4.0)
    # -----------------------------------------------------------------------
    gy_hdr = _box_zmin(2.40, 20.32, 8.5, x=32.0, y=-4.0, z=z_top)
    gy_hdr.material = materials.connector_housing("#1f2226")
    gy_hdr.color = "#1f2226"
    gy_hdr.label = "u5_gy521_socket"
    parts.append(gy_hdr)

    gy_pcb = _box_zmin(15.5, 20.5, 1.6, x=37.5, y=-4.0, z=z_bp)
    gy_pcb.material = materials.soldermask("#175c96")
    gy_pcb.color = "#175c96"
    gy_pcb.label = "u5_gy521_mpu6050_pcb"
    parts.append(gy_pcb)

    mpu_ic = _box_zmin(4.0, 4.0, 0.9, x=38.0, y=-4.0, z=z_bp_top)
    mpu_ic.material = materials.mold_compound()
    mpu_ic.color = "#181a1d"
    mpu_ic.label = "u5_mpu6050_qfn24"
    parts.append(mpu_ic)

    # -----------------------------------------------------------------------
    # 5. Front (-Y) Sensors & Aux Header: J3 (0.0, -34.50), U3 (+26.0, -32.8), J7 (+35.23, -27.69)
    # -----------------------------------------------------------------------
    j3_outer = _box_zmin(10.4, 2.5, 5.0, x=0.0, y=sp.J3_SOCKET_Y, z=z_top)
    j3_holes = [
        _box_zmin(1.3, 1.3, 5.4, x=px, y=sp.J3_SOCKET_Y, z=z_top - 0.1)
        for px in (-3.81, -1.27, 1.27, 3.81)
    ]
    j3_sock = j3_outer - j3_holes
    j3_sock.material = materials.connector_housing("#1f2226")
    j3_sock.color = "#1f2226"
    j3_sock.label = "j3_hcsr04_socket"
    parts.append(j3_sock)

    # U3 HS0038B IR receiver (+26.0, -32.8) with -Y facing hemisphere dome
    u3_box = _box_zmin(6.0, 4.5, 7.0, x=26.0, y=-32.55, z=z_top)
    u3_dome = bd.Pos(26.0, -34.80, z_top + 4.1) * bd.Sphere(2.1)
    u3_ir = u3_box + u3_dome
    u3_ir.material = materials.mold_compound()
    u3_ir.color = "#181a1d"
    u3_ir.label = "u3_hs0038b_ir_receiver"
    parts.append(u3_ir)

    # J7 2x4 male power distribution header (+35.23, -27.69)
    j7_base = _box_zmin(5.0, 10.16, 2.50, x=35.23, y=-27.69, z=z_top)
    j7_base.material = plastics.nylon()
    j7_base.color = "#1f2226"
    j7_base.label = "j7_aux_power_base"
    parts.append(j7_base)

    j7_pin_0 = z_top + 2.50 + sp.FIT_CLEARANCE
    j7_runner = _box_zmin(3.2, 8.3, 0.35, x=35.23, y=-27.69, z=j7_pin_0)
    j7_posts = [
        _box_zmin(
            0.64,
            0.64,
            5.25,
            x=35.23 + dx,
            y=-27.69 + (row - 1.5) * 2.54,
            z=j7_pin_0,
        )
        for dx in (-1.27, 1.27)
        for row in range(4)
    ]
    j7_pins = j7_runner + j7_posts
    j7_pins.material = metals.brass()
    j7_pins.color = "#e5c158"
    j7_pins.label = "j7_aux_power_pins"
    parts.append(j7_pins)

    # D1 (+16.5, -29.5) & D2 (+16.5, -26.0) red power indicator LEDs
    for led_ref, ly in (("d1_vm_led", -29.5), ("d2_5v_led", -26.0)):
        led = _box_zmin(1.6, 0.8, 0.7, x=16.5, y=ly, z=z_top)
        led.material = materials.led_lens("red", diffused=True)
        led.color = "#e02828"
        led.label = led_ref
        parts.append(led)

    # -----------------------------------------------------------------------
    # 6. Port (+X, +Y) USB-ISP Section: J0, U0, Y1, D5, F0, D4
    # -----------------------------------------------------------------------
    j0_shell = _box_zmin(5.6, 7.6, 2.8, x=44.4, y=18.0, z=z_top)
    j0_slot = _box_zmin(3.8, 5.8, 1.7, x=45.6, y=18.0, z=z_top + 0.55)
    j0_usb = j0_shell - j0_slot
    j0_usb.material = metals.stainless()
    j0_usb.color = "#cfd5dc"
    j0_usb.label = "j0_micro_usb_isp"
    parts.append(j0_usb)

    u0_ic = _box_zmin(4.0, 10.0, 1.6, x=33.5, y=18.0, z=z_top)
    u0_ic.material = materials.mold_compound()
    u0_ic.color = "#1b1d20"
    u0_ic.label = "u0_ch340g_soic16"
    parts.append(u0_ic)

    with bd.BuildSketch(bd.Plane.XY) as y1_sk:
        with bd.Locations((33.56, 28.5)):
            bd.SlotOverall(10.5, 4.6)
    y1_can = bd.Pos(0.0, 0.0, z_top) * bd.extrude(y1_sk.sketch.face(), amount=3.8)
    y1_can.material = metals.aluminum()
    y1_can.color = "#d0d6de"
    y1_can.label = "y1_12mhz_crystal"
    parts.append(y1_can)

    d5_sma = _box_zmin(4.5, 2.7, 2.2, x=22.5, y=16.5, z=z_top)
    d5_sma.material = materials.mold_compound()
    d5_sma.color = "#1c1e22"
    d5_sma.label = "d5_ss14_diode"
    parts.append(d5_sma)

    f0_fuse = _box_zmin(3.2, 1.6, 0.9, x=39.5, y=10.5, z=z_top)
    f0_fuse.material = plastics.fr4()
    f0_fuse.color = "#28664b"
    f0_fuse.label = "f0_usb_pptc_fuse"
    parts.append(f0_fuse)

    d4_led = _box_zmin(1.6, 0.8, 0.7, x=23.5, y=11.5, z=z_top)
    d4_led.material = materials.led_lens("yellow", diffused=True)
    d4_led.color = "#e5b822"
    d4_led.label = "d4_tx_yellow_led"
    parts.append(d4_led)

    # -----------------------------------------------------------------------
    # 7. Regulators, Diodes, UVLO ICs/Transistors & All 5 Electrolytic Capacitors
    # -----------------------------------------------------------------------
    u1_reg = _box_zmin(6.6, 6.2, 2.3, x=-20.0, y=11.5, z=z_top)
    u1_reg.material = materials.mold_compound()
    u1_reg.color = "#1e2024"
    u1_reg.label = "u1_lm78m05_regulator"
    parts.append(u1_reg)

    u7_reg = _box_zmin(6.2, 6.5, 1.6, x=-17.5, y=-31.5, z=z_top)
    u7_reg.material = materials.mold_compound()
    u7_reg.color = "#1e2024"
    u7_reg.label = "u7_ams1117_3v3_regulator"
    parts.append(u7_reg)

    u2_amp = _box_zmin(3.0, 2.8, 1.2, x=-27.5, y=-23.5, z=z_top)
    u2_amp.material = materials.mold_compound()
    u2_amp.color = "#1e2024"
    u2_amp.label = "u2_lm321_uvlo"
    parts.append(u2_amp)

    for q_ref, qx, qy in (
        ("q1_si2306_mosfet", -15.5, 21.8),
        ("q2_si2306_mosfet", -21.0, 17.5),
        ("q3_tl431_vref", -35.5, -23.5),
    ):
        q_pkg = _box_zmin(2.9, 2.4, 1.1, x=qx, y=qy, z=z_top)
        q_pkg.material = materials.mold_compound()
        q_pkg.color = "#1d1f23"
        q_pkg.label = q_ref
        parts.append(q_pkg)

    for d_ref, dx, dy in (("d0_ss34_diode", -32.2, 19.2), ("d3_m7_diode", -36.8, -33.5)):
        d_pkg = _box_zmin(4.5, 2.7, 2.2, x=dx, y=dy, z=z_top)
        d_pkg.material = materials.mold_compound()
        d_pkg.color = "#1c1e22"
        d_pkg.label = d_ref
        parts.append(d_pkg)

    f1_fuse = _box_zmin(3.2, 1.6, 0.9, x=-26.2, y=17.2, z=z_top)
    f1_fuse.material = plastics.fr4()
    f1_fuse.color = "#28664b"
    f1_fuse.label = "f1_5v_pptc_fuse"
    parts.append(f1_fuse)

    # All 5 SMD aluminum electrolytic capacitors (6.3 x 7.7 mm): C1, C2, C4, C13, C14
    elec_caps = (
        ("c1_330uf_vm", -34.5, 10.8),
        ("c2_330uf_5v", 21.5, -18.0),
        ("c4_330uf_uvlo", 21.5, -9.0),
        ("c13_470uf_5v", 21.5, 0.0),
        ("c14_470uf_3v3", -27.5, -32.5),
    )
    for c_name, cx, cy in elec_caps:
        cap_base = _box_zmin(6.6, 6.6, 1.2, x=cx, y=cy, z=z_top)
        cap_base.material = plastics.abs_()
        cap_base.color = "#1b1d20"
        cap_base.label = f"{c_name}_base"
        parts.append(cap_base)

        cap_can = _cyl_zmin(3.15, 6.4, x=cx, y=cy, z=z_top + 1.2 + sp.FIT_CLEARANCE)
        cap_can.material = metals.aluminum()
        cap_can.color = "#d5dbe2"
        cap_can.label = f"{c_name}_can"
        parts.append(cap_can)

    # -----------------------------------------------------------------------
    # 8. Rear (+Y) Connectors & Power Switch: J4 (0, +33.5), J2 (-17.25, +29.0), J1 (-29.0, +29.5), S1 (-40.45, +21.0)
    # -----------------------------------------------------------------------
    j4_outer = _box_zmin(10.4, 2.5, 8.5, x=0.0, y=33.50, z=z_top)
    j4_holes = [
        _box_zmin(1.1, 1.1, 4.0, x=px, y=33.50, z=z_top + 4.7)
        for px in (-3.81, -1.27, 1.27, 3.81)
    ]
    j4_sock = j4_outer - j4_holes
    j4_sock.material = materials.connector_housing("#1f2226")
    j4_sock.color = "#1f2226"
    j4_sock.label = "j4_bt_uart_socket"
    parts.append(j4_sock)

    # J2 CDS-2P white horizontal JST-XH-2P battery connector (-17.25, +29.0) opening toward +Y rear
    j2_outer = _box_zmin(5.8, 7.0, 5.8, x=-17.25, y=29.0, z=z_top)
    j2_cav = _box_zmin(4.2, 5.4, 4.2, x=-17.25, y=29.9, z=z_top + 0.8)
    j2_top_notch = _box_zmin(2.6, 3.6, 1.5, x=-17.25, y=31.0, z=z_top + 4.6)
    j2_hdr = j2_outer - j2_cav - j2_top_notch
    j2_hdr.material = materials.connector_housing("#f2efe9")
    j2_hdr.color = "#f2efe9"
    j2_hdr.label = "j2_cds2p_battery_header"
    parts.append(j2_hdr)

    # J1 DC-005 12.6V barrel jack (-29.0, +29.5) opening toward +Y rear
    j1_body = _box_zmin(9.0, 14.0, 10.8, x=-29.0, y=29.5, z=z_top)
    j1_bore = bd.Pos(-29.0, 36.6, z_top + 5.6) * (
        bd.Rot(90, 0, 0) * bd.Cylinder(3.15, 9.5, align=(bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN))
    )
    j1_pin = bd.Pos(-29.0, 35.9, z_top + 5.6) * (
        bd.Rot(90, 0, 0) * bd.Cylinder(1.0, 8.2, align=(bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN))
    )
    j1_jack = (j1_body - j1_bore) + j1_pin
    j1_jack.material = materials.connector_housing("#1c1e22")
    j1_jack.color = "#1c1e22"
    j1_jack.label = "j1_dc005_barrel_jack"
    parts.append(j1_jack)

    # S1 SW_9x9x9_DPDT latching push power switch (-40.45, +21.0)
    sw_body = _box_zmin(8.6, 8.6, 7.2, x=-40.45, y=21.0, z=z_top)
    sw_body.material = plastics.abs_()
    sw_body.color = "#f0ede6"
    sw_body.label = "s1_switch_body"
    parts.append(sw_body)

    sw_cap = _box_zmin(4.8, 4.8, 4.0, x=-40.45, y=21.0, z=z_top + 7.2 + sp.FIT_CLEARANCE)
    sw_cap.material = plastics.abs_()
    sw_cap.color = "#d92b2b"
    sw_cap.label = "s1_switch_cap"
    parts.append(sw_cap)

    return bd.Compound(children=parts, label="yb_bst01_pcba_3d")


@model
def hcsr04_module():
    from bd_materials import metals, plastics
    from cad.build123d import materials

    c_min = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.MIN)
    parts = []

    # 1. Vertical 45.0 (X) x 20.0 (Z) x 1.6 (Y) mm blue PCB, bottom edge at Z = 0.0
    corner_pts = [
        (hx, hz)
        for hx in (-20.5, 20.5)
        for hz in (2.0, sp.HCSR04_H - 2.0)
    ]
    with bd.BuildSketch(bd.Plane.XZ) as pcb_sk:
        with bd.Locations((0.0, sp.HCSR04_H / 2.0)):
            bd.RectangleRounded(sp.HCSR04_W, sp.HCSR04_H, 1.2)
        with bd.Locations(*corner_pts):
            bd.Circle(0.8, mode=bd.Mode.SUBTRACT)
    pcb = bd.extrude(pcb_sk.sketch.face(), amount=sp.HCSR04_T / 2.0, both=True)
    pcb.material = materials.soldermask("#165a96")
    pcb.color = "#165a96"
    pcb.label = "hcsr04_pcb"
    parts.append(pcb)

    # 2. 2x Ø16.0 x 12.0 mm silver aluminum ultrasonic cylinders at 26.0 mm pitch pointing -Y
    y_front = -sp.HCSR04_T / 2.0 - sp.FIT_CLEARANCE  # -0.85 mm
    r_can = sp.HCSR04_TRANSDUCER_OD / 2.0  # 8.0 mm
    for tag, tx in (("tx", -sp.HCSR04_PITCH / 2.0), ("rx", sp.HCSR04_PITCH / 2.0)):
        # Rot(90, 0, 0) maps +Z cylinder axis to -Y!
        outer_can = bd.Pos(tx, y_front, sp.HCSR04_H / 2.0) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(r_can, sp.HCSR04_TRANSDUCER_L, align=c_min)
        )
        front_recess = bd.Pos(tx, y_front - sp.HCSR04_TRANSDUCER_L + 1.2, sp.HCSR04_H / 2.0) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(r_can - 1.3, 1.5, align=c_min)
        )
        shell = outer_can - front_recess
        shell.material = metals.aluminum()
        shell.material.pbr = shell.material.pbr.override(roughness=0.25, metalness=0.92)
        shell.color = "#d4dae2"
        shell.label = f"ultrasonic_can_{tag}"
        parts.append(shell)

        # Inner dark acoustic mesh disc (0.08 mm radial & 0.05 mm axial gap inside recessed cup)
        mesh_disc = bd.Pos(tx, y_front - sp.HCSR04_TRANSDUCER_L + 1.15, sp.HCSR04_H / 2.0) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(r_can - 1.38, 0.5, align=c_min)
        )
        mesh_disc.material = metals.stainless()
        mesh_disc.color = "#2e333a"
        mesh_disc.label = f"ultrasonic_mesh_{tag}"
        parts.append(mesh_disc)

    # 3. Center 4 MHz HC-49S crystal between transducers
    xtal = bd.Pos(0.0, y_front - 1.6, sp.HCSR04_H / 2.0) * bd.Box(8.2, 3.2, 4.0)
    xtal.material = metals.aluminum()
    xtal.color = "#cfd5dd"
    xtal.label = "hcsr04_crystal"
    parts.append(xtal)

    # 4. Rear (+Y) 4-pin right-angle header mating into mainboard J3 (at Y_world = -34.50 mm)
    y_back = sp.HCSR04_T / 2.0 + sp.FIT_CLEARANCE  # +0.85 mm
    insulator = bd.Pos(0.0, y_back + 0.75, 6.4) * bd.Box(10.16, 1.5, 2.5)  # Y in [0.85, 2.35], Z in [5.15, 7.65]
    insulator.material = plastics.nylon()
    insulator.color = "#1f2226"
    insulator.label = "hcsr04_header_insulator"
    parts.append(insulator)

    # 4 gold right-angle pins inserting cleanly into J3's 1.3x1.3 mm bores at y_local = +2.70 mm
    for idx, px in enumerate((-3.81, -1.27, 1.27, 3.81), start=1):
        horiz = bd.Pos(px, 2.6875, 6.4) * bd.Box(0.55, 0.575, 0.55)  # Y in [2.40, 2.975]
        vert = bd.Pos(px, 2.70, 3.70) * bd.Box(0.55, 0.55, 5.95)  # Y in [2.425, 2.975], Z in [0.725, 6.675]
        pin = horiz + vert
        pin.material = metals.brass()
        pin.color = "#e5c158"
        pin.label = f"hcsr04_pin_{idx}"
        parts.append(pin)

    return bd.Compound(children=parts, label="hcsr04_module")


@model
def battery_box_3s():
    from bd_materials import metals, plastics
    from cad.build123d import paint

    c_center = (bd.Align.CENTER, bd.Align.CENTER, bd.Align.CENTER)

    w_x = sp.BATTERY_BOX_W  # 59.5 mm
    d_y = sp.BATTERY_BOX_D  # 77.5 mm
    h_z = sp.BATTERY_BOX_H  # 21.3 mm
    cell_r = sp.CELL_18650_OD / 2.0  # 9.0 mm
    trough_r = cell_r + sp.BATTERY_CRADLE_CLEARANCE  # 9.15 mm (0.15 mm radial clearance!)
    cell_z = 2.0 + trough_r  # 11.15 mm

    # 1. Black ABS 3-slot 18650 battery holder cradle (59.5 x 77.5 x 21.3 mm)
    with bd.BuildSketch(bd.Plane.XY) as base_sk:
        bd.RectangleRounded(w_x, d_y, 2.0)
    outer_box = bd.extrude(base_sk.sketch.face(), amount=h_z)

    bay_len_y = 72.5  # leaves 2.5 mm solid end walls at Y = +-38.75 mm
    cut_tools = []
    for cx in (-sp.CELL_18650_PITCH_X, 0.0, sp.CELL_18650_PITCH_X):
        cyl_trough = bd.Pos(cx, 0.0, cell_z) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(trough_r, bay_len_y, align=c_center)
        )
        top_slot = _box_zmin(trough_r * 2.0, bay_len_y, h_z, x=cx, y=0.0, z=cell_z)
        cut_tools.append(cyl_trough + top_slot)

    # Side finger-grip scoop along central 38 mm of Y so cells are easy to extract & clearly visible
    cut_tools.append(_box_zmin(w_x + 2.0, 38.0, h_z, x=0.0, y=0.0, z=12.8))

    # 2x Ø3.2 mm M3 mounting holes in floor matching DECK BATTERY_HOLES (+-20.0, 0.0)
    for bx, by in sp.BATTERY_HOLES:
        cut_tools.append(_cyl_zmin(sp.M3_HOLE_D / 2.0, 6.0, x=bx, y=by, z=-0.5))

    cradle = outer_box - cut_tools
    cradle.material = plastics.abs_()
    cradle.material.pbr = cradle.material.pbr.override(roughness=0.65)
    cradle.color = "#1f2226"
    cradle.label = "abs_3s_cradle"

    parts = [cradle]

    # 2. 3x Ø18.0 x 65.0 mm blue 18650 Li-ion cells (0.15 mm radial & 3.75 mm end clearance)
    nickel = metals.stainless()
    nickel.pbr = nickel.pbr.override(roughness=0.22, metalness=0.92)
    for idx, cx in enumerate((-sp.CELL_18650_PITCH_X, 0.0, sp.CELL_18650_PITCH_X), start=1):
        body_cyl = bd.Pos(cx, 0.0, cell_z) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(cell_r, sp.CELL_18650_L - 1.2, align=c_center)
        )
        pos_sign = 1.0 if idx % 2 == 1 else -1.0
        pos_cap = bd.Pos(cx, pos_sign * (sp.CELL_18650_L / 2.0 - 0.6), cell_z) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(4.5, 1.2, align=c_center)
        )
        neg_pad = bd.Pos(cx, -pos_sign * (sp.CELL_18650_L / 2.0 - 0.6), cell_z) * (
            bd.Rot(90, 0, 0) * bd.Cylinder(cell_r - 0.5, 1.2, align=c_center)
        )
        cell = body_cyl + pos_cap + neg_pad
        cell.material = plastics.petg()
        cell.material.pbr = cell.material.pbr.override(roughness=0.22, clearcoat=0.3)
        cell.color = "#1c6fb8"
        end_faces = [
            f
            for f in cell.faces()
            if abs(abs(f.center().Y) - sp.CELL_18650_L / 2.0) < 0.15
        ]
        if end_faces:
            paint(cell, end_faces, nickel)
        cell.label = f"cell_18650_{idx}"
        parts.append(cell)

        for end_tag, cy in (("front", -34.8), ("rear", 34.8)):
            tab = bd.Pos(cx, cy, cell_z) * bd.Box(7.0, 0.8, 9.0)
            tab.material = metals.stainless()
            tab.color = "#d8dde4"
            tab.label = f"contact_tab_{idx}_{end_tag}"
            parts.append(tab)

    return bd.Compound(children=parts, label="battery_box_3s")


if __name__ == "__main__":
    yb_bst01_pcba_3d()
    hcsr04_module()
    battery_box_3s()
