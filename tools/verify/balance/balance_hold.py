"""Regressions for zero crossings, standstill feedback and fault snapshots.

The wheel/pendulum model is the one used by the balance profile. Sensor
offset is an imposed measurement error, not a measurement of this chassis.
"""

from __future__ import annotations

import math
import struct
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)


def _crossings(g, vendor):
    from balance_oracle import BalanceOracle, OracleSample
    from test_balance_qemu import Car, fifo, require

    inputs = [(1, 0), (0, -40), (-1, 0), (0, 0), (0, 0), (1, 0), (0, 10), (-1, 0)]
    expected = [191, -137, -191, 0, 0, 191, 34, -191]
    if vendor:
        outputs = BalanceOracle().run(
            [OracleSample(a, 0, round(w * 16.4), 0, 0) for a, w in inputs]
        )
        require(
            [(row.m1_signed_permille, row.m2_signed_permille) for row in outputs]
            == [(x, x) for x in expected],
            "0327 C zero crossing",
        )
    car = Car(g)
    # Repeat through many speed and telemetry windows, including true
    # zero torque and both directions of travel through the setpoint.
    for _ in range(24):
        for (angle, rate), pwm in zip(inputs, expected):
            actual = car.tick(fifo(angle, rate=rate), heartbeat=False)
            require(
                actual == (pwm, pwm) and car.state == 2 and car.fault == 0,
                "stopped after crossing 0",
            )
    car = Car(g)
    for i in range(201):
        require(
            car.tick(fifo(0.5) if i % 2 == 0 else None, heartbeat=False) == (95, 95),
            "low holding torque tripped",
        )
    require(
        car.state == 2 and car.fault == 0 and car.commands_sent == 0, "hold needs radio"
    )
    for i in range(60):
        pwm = car.tick(fifo(1.5) if i % 2 == 0 else None, heartbeat=False)
        require(pwm == (286, 286), "sustained 1.5 deg holding torque cut out")
    require(car.fault == 0 and car.state == 2, "unexpected stall fault")
    return {
        "inputs_deg_and_dps": inputs,
        "pwm_permille": expected,
        "repetitions": 24,
        "holding_0_5_deg_ms": 1000,
        "holding_1_5_deg_ms": 300,
        "live_c": vendor,
    }


def _plant(g, offset, *, radio=False, trim=False, vendor=False):
    from test_balance_qemu import Car, fifo, require

    car = Car(g)
    packets = []
    increments = []
    pwm = []
    if trim:
        # Deliberately apply the *known* injected error via the public Mac
        # command on a locked session. No post-hoc change to the raw pose.
        car.ready(roll=offset)
        car.gains = (*car.gains[:4], round(offset * 100))
        config = car.command(12, car.gains, flag=8)
        require(car.tick(fifo(offset), cmd=config) == (0, 0), "config drove motors")
        for j in range(65):
            require(
                car.tick(fifo(offset) if j % 2 else None) == (0, 0), "trim activated"
            )
        require(car.flags & 1 and car.state == 1, "trimmed manual not ready")
        require(
            car.tick(fifo(offset), cmd=car.command(2, flag=0xA5)) == (0, 0),
            "trimmed arm caused a jump",
        )
        for _ in range(21):
            require(car.tick(fifo(offset)) == (0, 0), "level bias still drives")
    else:
        g.reset(auto_bias=True)
    sent_before = car.commands_sent
    x = v = theta = omega = 0.0
    dt = 0.005
    edges = 0
    path = []
    peak_tilt = 0.0
    for i in range(1400):
        count = round(x * 1320 / (math.tau * 0.034))
        step = count - edges
        edges = count
        frame = None
        if i % 2 == 0:
            frame = bytearray(
                fifo(math.degrees(theta) + offset, rate=math.degrees(omega))
            )
            struct.pack_into(
                ">hhh",
                frame,
                16,
                0,
                round(-math.sin(theta) * 16384),
                round(math.cos(theta) * 16384),
            )
        # Idle radio connects and goes away twice without commanding travel.
        link = trim or (radio and (80 <= i < 250 or 520 <= i < 710))
        if frame is not None:
            packets.append(bytes(frame))
        increments.append(step)
        a, b = car.tick(frame, (step, -step), battery=11300, heartbeat=link)
        pwm.append((a, b))
        require(a == b and car.state == 2 and not car.fault, "zero-target balance lost")
        acceleration = max(-8.0, min(8.0, (a / 1000 - v / 1.14) * 25.0))
        omega += (9.81 * math.sin(theta) - acceleration * math.cos(theta)) * dt / 0.12
        theta += omega * dt
        v += acceleration * dt
        x += v * dt
        path.append((x, v))
        peak_tilt = max(peak_tilt, abs(math.degrees(theta)))
    end = max(abs(x) for x, _ in path[-100:]) * 1000
    max_speed = max(abs(v) for _, v in path[-100:]) * 1000
    peak = max(abs(x) for x, _ in path) * 1000
    neutral = car.commands_sent - sent_before
    require((neutral > 0) == (radio or trim), "unexpected radio behavior")
    if trim or offset == 0:
        require(
            end < 5
            and max_speed < 5
            and peak < max(5, 45 * abs(offset))
            and peak_tilt < 4,
            f"known-trim hold failed: offset={offset}, peak={peak}, end={end}, speed={max_speed}",
        )
    elif vendor:
        # Quantify drift under UNKNOWN bias. Equality with factory control is
        # checked at every motor update, not inferred from the final position.
        from balance_oracle import BalanceOracle, OracleSample, reference_poses

        poses = reference_poses(packets)
        rows = [
            OracleSample(*poses[i // 2], dx, -dx) for i, dx in enumerate(increments)
        ]
        reference = BalanceOracle().run(rows)
        require(len(reference) == len(pwm), "short offset reference")
        for i, ref in enumerate(reference):
            require(
                pwm[i] == (ref.m1_signed_permille, ref.m2_signed_permille),
                f"0327 position divergence at {offset=} {i=}",
            )

    return {
        "offset_deg": offset,
        "trim_applied_deg": offset if trim else 0,
        "neutral_heartbeats": neutral,
        "reference_ticks": len(pwm) if vendor and offset and not trim else 0,
        "within_5mm_last_500ms": end < 5 and max_speed < 5,
        "ticks": len(path),
        "peak_mm": round(peak, 3),
        "final_mm": round(1000 * x, 3),
        "max_abs_last_500ms_mm": round(end, 3),
        "max_abs_last_500ms_mm_s": round(max_speed, 3),
        "peak_body_deg": round(peak_tilt, 3),
        "fault": car.fault,
    }


def _fault_history(g):
    from test_balance_qemu import Car, fifo, require

    car = Car(g)
    expected = []
    for i in range(120):
        angle = 0.5 if i < 60 else -0.5
        pwm = car.tick(fifo(angle) if i % 2 == 0 else None, heartbeat=False)
        expected.append(pwm)
    require(car.tick(fifo(0.5, 12), heartbeat=False) == (0, 0), "side tilt not stopped")
    require(car.fault == 4, "wrong pitch fault")
    frames = {}
    for i in range(780):
        require(
            car.tick(None if i % 2 == 0 else fifo(0.5, 12), heartbeat=False) == (0, 0),
            "motion during fault replay",
        )
        if car.extra_kind != 0x85:
            continue
        r = car.report
        require(
            r[4] == 4 and int.from_bytes(r[6:8], "little") == car.token, "fault pairing"
        )
        idx = r[5]
        row = struct.unpack_from("<7h", r, 8)
        require(
            idx <= 24 and (idx not in frames or row == frames[idx]),
            "overwritten fault sample",
        )
        require(
            row[5:] == expected[120 - 4 * idx if idx else -1],
            "incorrect frozen motor output",
        )
        frames[idx] = row
    require(
        set(frames) == set(range(25)) and abs(frames[0][1] - 1200) <= 1,
        "fault record incomplete",
    )
    require(frames[1][0] < 0 and frames[24][0] > 0, "missing angle crossing")
    return {
        "frames": len(frames),
        "history_ms": 480,
        "trigger": frames[0],
        "oldest": frames[24],
        "fault": car.fault,
        "commands_sent": car.commands_sent,
    }


def test_stationary_control(g, vendor):
    return {
        "zero": _crossings(g, vendor),
        "history": _fault_history(g),
        "stationary": [_plant(g, 0)]
        + [_plant(g, offset, trim=True) for offset in (1.0, -1.0, 2.0, -2.0)],
        "uncorrected_offsets": [
            _plant(g, offset, radio=radio, vendor=vendor)
            for offset, radio in (
                (1.0, False),
                (-1.0, False),
                (2.0, False),
                (-2.0, False),
                (1.0, True),
            )
        ],
    }
