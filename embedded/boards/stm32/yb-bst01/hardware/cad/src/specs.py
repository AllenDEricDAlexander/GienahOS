"""Frozen mechatronic dimensions and coordinates for YB-BST01 (VER:3.0).

All values are in millimetres (mm) in the right-handed 3D MCAD coordinate frame ((-Y) x (+Z) = -X):
  -X : Vehicle Right / Starboard wheel M1 (TIM3 / PWMB; tandem M1/M2 headers & U4 TB6612FNG side)
  +X : Vehicle Left / Port wheel M2 (TIM4 / PWMA; U5 MPU6050 & J0/U0 USB-ISP side)
  -Y : Vehicle Front (J3 socket at Y = -34.50 mm; HC-SR04 ultrasonic transducers face -Y)
  +Y : Vehicle Rear (DC-005 jack J1, battery header J2, power switch S1, Bluetooth socket J4)
  +Z : Upward from floor plane (Z = 0.0 at tire ground contact)

Rigid ECAD <-> MCAD 3D transform (F.Cu facing +Z up, 180 deg +Z rotation from KiCad sheet):
  X_mcad = 100.0 - X_kicad
  Y_mcad = Y_kicad - 100.0

Keep only pure numbers, tuples, and lists at module top level so importing
this module never triggers build123d OCCT kernel loading outside the CAD worker.
"""

# ---------------------------------------------------------------------------
# 1. Universal 3-Tier Clear PMMA Acrylic Deck (3x identical laser-cut plates)
# ---------------------------------------------------------------------------
DECK_W = 126.0
DECK_D = 78.0
DECK_T = 4.0
DECK_FILLET = 3.5

M3_HOLE_D = 3.2

# 4x outer corner M3 standoff holes (116.0 x 68.0 mm pitch)
CORNER_HOLES = [
    (-58.0, -34.0),
    (58.0, -34.0),
    (-58.0, 34.0),
    (58.0, 34.0),
]

# 4x inner PCB M3 standoff holes (88.0 x 68.0 mm pitch — 100% locked to KiCad PCB)
PCB_HOLES = [
    (-44.0, -34.0),
    (44.0, -34.0),
    (-44.0, 34.0),
    (44.0, 34.0),
]

# 8x motor L-bracket M3 holes (2x2 per side at X = +-45.0, +-55.0; Y = +-12.0)
BRACKET_HOLES = [
    (-55.0, -12.0),
    (-45.0, -12.0),
    (-55.0, 12.0),
    (-45.0, 12.0),
    (45.0, -12.0),
    (55.0, -12.0),
    (45.0, 12.0),
    (55.0, 12.0),
]

# 2x central 3S battery holder M3 holes
BATTERY_HOLES = [
    (-20.0, 0.0),
    (20.0, 0.0),
]

# All 18 M3 holes on each universal acrylic deck
ALL_DECK_M3_HOLES = CORNER_HOLES + PCB_HOLES + BRACKET_HOLES + BATTERY_HOLES

# 4x rounded wire / battery-strap slots (18.0 x 4.5 mm)
WIRE_SLOT_W = 18.0
WIRE_SLOT_H = 4.5
WIRE_SLOTS = [
    (-38.0, -22.0),
    (38.0, -22.0),
    (-38.0, 22.0),
    (38.0, 22.0),
]

# Deck bottom Z elevations & overall stackup
DECK1_Z = 61.0
DECK2_Z = 100.0
DECK3_Z = 129.0

STANDOFF_HEX_AF = 5.5
STANDOFF_BORE_D = 2.5
STANDOFF_PCB_L = 9.0
STANDOFF_TIER1_L = 35.0
STANDOFF_TIER2_L = 25.0

# Axial mating micro-clearance preventing false contact-volume hits & PMMA mottling
FIT_CLEARANCE = 0.05

# ---------------------------------------------------------------------------
# 2. Wheels & Brass Hex Couplers (2x)
# ---------------------------------------------------------------------------
WHEEL_OD = 67.0
WHEEL_HUB_OD = 52.0
WHEEL_W = 27.0
WHEEL_SPOKE_COUNT = 10
TRACK_W = 168.0
WHEEL_CENTER_X = TRACK_W / 2.0  # 84.0 mm
OUTER_SPAN_X = TRACK_W + WHEEL_W  # 195.0 mm
AXLE_Z = WHEEL_OD / 2.0  # 33.5 mm (bottom of Ø67.0 tire rests on Z = 0.0)

COUPLER_AF = 12.0
COUPLER_L = 18.0
COUPLER_HEX_L = 16.0
COUPLER_BOSS_OD = 8.0
COUPLER_BOSS_L = 2.0
COUPLER_BORE_D = 6.1
COUPLER_BORE_DEPTH = 14.8
COUPLER_M4_TAP_D = 3.3
COUPLER_INNER_X = 67.50  # 0.55 mm clear of pilot boss face at X = 66.95 mm

# ---------------------------------------------------------------------------
# 3. GB37-520 Geared Motors + Rear Magnetic Hall Encoders (2x)
# ---------------------------------------------------------------------------
GEARBOX_OD = 37.0
GEARBOX_L = 22.0
GEARBOX_BCD = 31.0
GEARBOX_BCD_ANGLES_DEG = (0.0, 60.0, 120.0, 180.0, 240.0, 300.0)
GEARBOX_HOLE_D = 3.0
GEARBOX_HOLE_DEPTH = 3.5

SHAFT_OFFSET = 7.0  # Downward (-Z) eccentric shaft offset
GEARBOX_CENTER_Z = AXLE_Z + SHAFT_OFFSET  # 40.5 mm

PILOT_BOSS_OD = 12.0
PILOT_BOSS_L = 6.0
SHAFT_OD = 6.0
SHAFT_L = 15.0  # Protrusion beyond Ø12x6 pilot boss (total 21.0 mm from gearbox face)
SHAFT_TOTAL_L = PILOT_BOSS_L + SHAFT_L  # 21.0 mm
SHAFT_FLAT_AF = 5.5
SHAFT_FLAT_L = 12.0

MOTOR_OD = 33.0
MOTOR_L = 23.0
ENDBELL_OD = 31.5
ENDBELL_L = 1.4
ENCODER_PCB_OD = 33.0
ENCODER_PCB_T = 1.6
ENCODER_CAP_OD = 14.0
ENCODER_CAP_L = 6.0

GEARBOX_MOUNT_X = 60.95  # 0.05 mm clear of inner bracket face at X = 61.0 mm

# ---------------------------------------------------------------------------
# 4. Motor L-Brackets (2x, 2.0 mm black powder-coated steel)
# ---------------------------------------------------------------------------
BRACKET_T = 2.0
BRACKET_W = 40.0  # Y width
BRACKET_H = 40.0  # Z vertical web height
BRACKET_FLANGE_W = 36.0  # X top flange width
BRACKET_BEND_R = 2.0
BRACKET_PILOT_HOLE_D = 13.0
BRACKET_M3_HOLE_D = 3.2
BRACKET_OUTER_X = 63.0
BRACKET_INNER_X = 61.0
BRACKET_TOP_Z = DECK1_Z - FIT_CLEARANCE  # 60.95 mm

# ---------------------------------------------------------------------------
# 5. Mainboard PCBA, Front HC-SR04 Ultrasonic, & 3S 18650 Battery Pack
# ---------------------------------------------------------------------------
PCB_W = 95.0
PCB_D = 75.0
PCB_T = 1.6
PCB_FILLET = 3.0
PCB_Z = DECK1_Z + DECK_T + STANDOFF_PCB_L + FIT_CLEARANCE  # 74.05 mm

HCSR04_W = 45.0
HCSR04_H = 20.0
HCSR04_T = 1.6
HCSR04_TRANSDUCER_OD = 16.0
HCSR04_TRANSDUCER_L = 12.0
HCSR04_PITCH = 26.0
J3_SOCKET_Y = -34.50  # KiCad J3 at (100.0, 65.5) -> Y_mcad = 65.5 - 100.0 = -34.50 mm
HCSR04_Y = -37.20  # Rear pins at y_local = +2.70 mm mate dead-center at Y = -34.50 mm inside J3
HCSR04_Z = PCB_Z + PCB_T + FIT_CLEARANCE  # 75.70 mm

BATTERY_BOX_W = 59.5  # X width
BATTERY_BOX_D = 77.5  # Y length
BATTERY_BOX_H = 21.3  # Z height
BATTERY_BOX_Z = DECK2_Z + DECK_T + FIT_CLEARANCE  # 104.05 mm
BATTERY_CRADLE_CLEARANCE = 0.15
CELL_18650_OD = 18.0
CELL_18650_L = 65.0
CELL_18650_PITCH_X = 19.2

CAR_OVERALL_H = DECK3_Z + DECK_T  # 133.0 mm
