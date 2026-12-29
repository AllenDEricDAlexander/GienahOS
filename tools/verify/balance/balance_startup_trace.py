"""Replay two observed YB-BST01 scenarios through the ARM controller.

The CSV retains only timestamps, Roll (centidegrees) and gyro[0] (tenths
of degrees per second) from 360 original telemetry frames. Each row was
cross-checked against the captured wire frame and its CRC. The first
observation is at 4600 ms, and no telemetry was lost after that point.
The missing prefix is filled with the first measured, still-biased sample.
Linear interpolation supplies synthetic 100 Hz FIFO samples between the
10 Hz measurements; Pitch, gyro[1:3] and wheel increments are assumed zero.
The second CSV retains a later 120-frame battery-powered trace on the tail
of the car, recorded while the older firmware waited for an upright pose.
Cold power-on is simulated using its median pose, gyro and voltage, with
zero encoder increments. The real capture does not include cold power-on
or any mechanical response. Holding the median for eight control ticks
deliberately models a car unable to move in response to the motor output.
"""

from __future__ import annotations

import csv
import math
import statistics
import struct
import sys
from bisect import bisect_right
from collections import deque
from itertools import pairwise
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

TRACE_PATH = Path(__file__).resolve().parent / "data" / "yb_bst01_startup.csv"
FASTBLINK_PATH = TRACE_PATH.with_name("yb_bst01_fastblink.csv")
TRACE_END_MS = 24000
DMP_MS = 10
TASK_MS = 5
STABLE_MS = 1500
MAX_SPAN_CD = 20
# The measured gyro after convergence stays within this stricter bound.
QUIET_DPS10 = 2


def _load_trace():
    with TRACE_PATH.open(newline="") as file:
        reader = csv.DictReader(file)
        assert reader.fieldnames == ["t_ms", "roll_cd", "gyro_dps10"]
        rows = [
            (int(row["t_ms"]), int(row["roll_cd"]), int(row["gyro_dps10"]))
            for row in reader
        ]
    assert len(rows) == 360
    assert rows[0] == (4600, -2763, 14)
    assert rows[-1][0] == 40500
    assert all(b[0] - a[0] == 100 for a, b in pairwise(rows))
    return rows


def _resample(rows):
    """Produce one FIFO pose every 10 ms for the fixed replay interval."""
    times = [row[0] for row in rows]
    for now in range(0, TRACE_END_MS + 1, DMP_MS):
        left = bisect_right(times, now) - 1
        if left < 0:
            yield now, rows[0][1], rows[0][2]
            continue
        t0, roll0, gyro0 = rows[left]
        t1, roll1, gyro1 = rows[left + 1]
        fraction = (now - t0) / (t1 - t0)
        yield (
            now,
            roll0 + fraction * (roll1 - roll0),
            gyro0 + fraction * (gyro1 - gyro0),
        )


def _first_stable_window(samples):
    """Independent lower bound from the interpolated trace's quiet interval."""
    window = deque()
    for sample in samples:
        now = sample[0]
        window.append(sample)
        while now - window[0][0] > STABLE_MS:
            window.popleft()
        if now - window[0][0] < STABLE_MS:
            continue
        angles = [row[1] for row in window]
        quiet = max(abs(row[2]) for row in window) <= QUIET_DPS10
        if quiet and max(angles) - min(angles) <= MAX_SPAN_CD:
            return now
    raise AssertionError("recorded startup never converged")


def _run_usb(guest, samples, stable_ms):
    # Import lazily to allow use from test_balance_qemu.py's main entry point.
    from test_balance_qemu import Car, fifo, require

    car = Car(guest)
    guest.reset(auto_bias=True)
    first_calibration = None
    for now in range(0, TRACE_END_MS + 1, TASK_MS):
        packet = None
        if now % DMP_MS == 0:
            _, roll_cd, gyro_dps10 = samples[now // DMP_MS]
            packet = fifo(roll_cd / 100, rate=gyro_dps10 / 10)
        duty = car.tick(packet, battery=3534, heartbeat=False)
        require(car.fault == 0, f"startup fault {car.fault:#x} at {now} ms")
        if now < stable_ms:
            require(car.calibration < 100, f"premature qualification at {now} ms")
        if car.calibration == 100 and first_calibration is None:
            first_calibration = now
        require(duty == (0, 0), f"USB motor output at {now} ms: {duty}")
        require(car.state != 2 and car.mode == 2, f"USB enabled at {now} ms")

    require(car.commands_sent == 0, "USB startup replay sent a Bluetooth command")
    require(
        first_calibration == 19300,
        f"USB sensor qualification changed: {first_calibration}",
    )
    require(car.state == 1 and car.mode == 2, "USB startup did not remain locked")
    return {
        "battery_mv": 3534,
        "calibrated_ms": first_calibration,
        "automatic_ms": None,
        "last_state": car.state,
        "last_fault": car.fault,
        "last_calibration": car.calibration,
        "last_stage": car.mode,
        "max_abs_pwm": 0,
    }


def _load_fastblink():
    """Read wire-verified observations, with capture-relative timestamps."""
    with FASTBLINK_PATH.open(newline="") as file:
        reader = csv.DictReader(file)
        assert reader.fieldnames == [
            "t_ms",
            "roll_cd",
            "gyro_dps10",
            "battery_mv",
            "state",
            "fault",
            "calibration",
            "m1_counts",
            "m2_counts",
            "m1_pwm_pm",
            "m2_pwm_pm",
        ]
        rows = [{key: int(value) for key, value in row.items()} for row in reader]
    assert len(rows) == 120
    for i, row in enumerate(rows):
        assert row["t_ms"] == i * 100
        assert (row["state"], row["fault"], row["calibration"]) == (1, 0, 100)
        assert all(
            row[key] == 0
            for key in ("m1_counts", "m2_counts", "m1_pwm_pm", "m2_pwm_pm")
        )
    return rows


def _tilted_fifo(roll, rate):
    from test_balance_qemu import fifo

    packet = bytearray(fifo(roll, rate=rate))
    radians = math.radians(roll)
    # The vendor DMP orientation matrix is diag(-1,-1,+1). The raw
    # accelerometer in the packet is not rotated into the quaternion frame.
    struct.pack_into(
        ">hhh",
        packet,
        16,
        0,
        round(-16384 * math.sin(radians)),
        round(16384 * math.cos(radians)),
    )
    return bytes(packet)


def _run_fastblink(guest, *, vendor):
    from test_balance_qemu import Car, require

    rows = _load_fastblink()
    roll_cd = statistics.median(row["roll_cd"] for row in rows)
    gyro_dps10 = statistics.median(row["gyro_dps10"] for row in rows)
    battery = int(statistics.median(row["battery_mv"] for row in rows))
    assert (roll_cd, gyro_dps10, battery) == (-3146, 0, 11303)
    packet = _tilted_fifo(roll_cd / 100, gyro_dps10 / 10)
    # Fixed reference for offline CI, obtained from the official 0327 C law.
    expected = (-1000, -1000)
    if vendor:
        from balance_oracle import BalanceOracle, OracleSample, reference_poses

        pose = reference_poses([packet])[0]
        step = BalanceOracle().run([OracleSample(*pose, 0, 0, reset=True)])[0]
        require(
            (step.m1_signed_permille, step.m2_signed_permille) == expected,
            "vendor cold-start PWM changed",
        )

    cases = []
    for auto_bias in (False, True):
        car = Car(guest)
        guest.reset(auto_bias=auto_bias)
        first = car.tick(packet, battery=battery, heartbeat=False)
        require(first == expected, f"first cold-start PWM differs from vendor: {first}")
        require(
            car.token == 1 and car.state == 2 and car.mode == 4,
            "first valid FIFO did not enter autonomous balance",
        )
        require(
            car.calibration < 100,
            "cold start unexpectedly requires completed qualification",
        )
        first_calibration = car.calibration
        pwm_trace = [first]
        for i in range(1, 41):
            duty = car.tick(
                packet if i % 2 == 0 else None, battery=battery, heartbeat=False
            )
            if i < 8:
                pwm_trace.append(duty)
            require(duty == expected, "sustained tilt prematurely cut motor output")
        require(
            (car.fault, car.state, car.mode) == (0, 2, 4),
            "sustained tilt inside ±50° unexpectedly exited autonomous balance",
        )
        require(car.commands_sent == 0, "cold-start replay sent a Bluetooth command")
        cases.append(
            {
                "dmp_auto_bias": auto_bias,
                "first_state": 2,
                "first_mode": 4,
                "first_calibration": first_calibration,
                "first_pwm": first,
                "first_eight_pwm": pwm_trace,
                "last_state": car.state,
                "last_mode": car.mode,
                "last_fault": car.fault,
                "commands_sent": car.commands_sent,
            }
        )
    return {
        "source_rows": len(rows),
        "observed_roll_cd_range": [
            min(row["roll_cd"] for row in rows),
            max(row["roll_cd"] for row in rows),
        ],
        "observed_battery_mv_range": [
            min(row["battery_mv"] for row in rows),
            max(row["battery_mv"] for row in rows),
        ],
        "observed_state": 1,
        "observed_fault": 0,
        "observed_pwm": [0, 0],
        "observed_calibration": 100,
        "synthetic_inputs": "median measured pose/gyro/voltage held from simulated cold power-on, Pitch and other gyro axes zero, stationary encoders, tilted gravity vector, 100 Hz FIFO; frozen mechanical response",
        "roll_cd": roll_cd,
        "gyro_dps10": gyro_dps10,
        "battery_mv": battery,
        "reference_first_pwm": expected,
        "reference_live_vendor": vendor,
        "cases": cases,
    }


def run_trace(guest, vendor=False):
    """Run both scenarios using only sensor input and the QEMU task clock."""
    rows = _load_trace()
    samples = list(_resample(rows))
    stable_ms = _first_stable_window(samples)
    assert stable_ms == 18600, f"unexpected recorded settling time: {stable_ms} ms"
    return {
        "source_rows": len(rows),
        "first_observed_ms": rows[0][0],
        "missing_prefix_ms": rows[0][0],
        "prefix": "held first measured biased sample",
        "resampling": "linear interpolation from 10 Hz telemetry to 100 Hz FIFO",
        "synthetic_inputs": "Pitch and remaining gyro axes zero, stationary encoders, fixed battery",
        "replay_end_ms": TRACE_END_MS,
        "usb_ticks": TRACE_END_MS // TASK_MS + 1,
        "first_stable_window_ms": stable_ms,
        "usb": _run_usb(guest, samples, stable_ms),
        "cold_battery_fastblink": _run_fastblink(guest, vendor=vendor),
    }
