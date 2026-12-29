#!/usr/bin/env python3
"""QEMU longitudinal balance sensitivity study using the production firmware.

Run with --image <verified QEMU ELF> --report <json>. Outcomes are measurements
of synthetic scenarios; a fault or fall is recorded, not a test-run failure.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
from collections import deque
from dataclasses import asdict, dataclass, replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

RADIUS = 0.034
NO_LOAD_SPEED = 1.14
G = 9.81
ENCODER_EDGES = 1320
OMEGA0 = NO_LOAD_SPEED / RADIUS
TRACE_INTERVAL_MS = 20


@dataclass(frozen=True)
class Case:
    name: str
    initial_deg: float = 1.0
    duration_ms: int = 6000
    body_kg: float = 0.45
    base_kg: float = 0.22  # wheel/base + equivalent rolling inertia
    com_m: float = 0.08
    gyration_m: float = 0.055
    torque_nm: float = 0.22  # effective per motor, bounded by assumed traction
    friction: float = 0.015  # rolling resistance as fraction of weight
    traction: float = 0.65
    deadband: float = 0.06
    backlash_deg: float = 0.6
    motor_lag_ms: float = 5
    sensor_delay_ms: int = 5
    sensor_angle_noise_deg: float = 0.0
    sensor_gyro_noise_dps: float = 0.0
    integration_step_ms: float = 0.5
    encoder_sign1: int = 1
    encoder_sign2: int = 1
    motor_sign: int = 1
    encoder_relative: bool = True
    encoder_edges: int = ENCODER_EDGES
    # Sensitivity variants only. The original 44 comparisons retain the
    # conservative coast model, so the same historical inputs remain usable.
    brake_factor: float = 0.0
    forward_dropout: int = 0
    jitter_ms: tuple[int, ...] = (5,)
    bad_tick_ms: int = 0
    dmp_gap_ms: int = 0
    hold_ms: int = 0
    hold_wheels: bool = True
    impulse_dps: float = 20
    impulse_at_ms: int = 2000
    legacy_plant: bool = False


def clamp(x, low, high):
    return max(low, min(high, x))


def sign(x):
    return 1 if x > 0 else -1 if x < 0 else 0


class Plant:
    """Planar rigid body with rolling wheels and finite motor torque.

    x is axle position and theta is body lean from vertical (positive forward).
    A torque on a wheel has equal and opposite reaction on the body. The
    geared encoder observes wheel angle relative to the motor/body.

    A = m + effective base mass, B = m*l*cos(theta), C = m*(l²+k²).
    Solving the 2x2 mass matrix includes the reaction torque on the chassis,
    unlike the previous direct PWM-to-acceleration plant.
    """

    def __init__(self, c):
        self.c = c
        self.x = self.v = self.w = 0.0
        self.theta = math.radians(c.initial_deg)
        self.offset = [0.0, 0.0]
        self.motor_torque = [0.0, 0.0]
        self.transmitted = 0.0
        self.history = deque([(0.0, self.theta, self.w)])
        self.m = c.body_kg
        self.A = self.m + c.base_kg
        self.C = self.m * (c.com_m**2 + c.gyration_m**2)
        self.Fc = c.friction * self.A * G

    def state_at(self, time):
        h = self.history
        if time <= h[0][0]:
            return h[0][1:]
        for i in range(len(h) - 1, 0, -1):
            if h[i - 1][0] <= time:
                t0, th0, w0 = h[i - 1]
                t1, th1, w1 = h[i]
                p = clamp((time - t0) / (t1 - t0), 0.0, 1.0)
                return th0 + p * (th1 - th0), w0 + p * (w1 - w0)
        return h[-1][1:]

    def encoders(self):
        if self.c.legacy_plant or not self.c.encoder_relative:
            relative = self.x / RADIUS
        else:
            relative = self.x / RADIUS - self.theta
        # Zero hardware counters at power-up, but count subsequent absolute
        # output-shaft relative motion and approximate upstream gear slack.
        initial = (
            0.0
            if self.c.legacy_plant or not self.c.encoder_relative
            else -math.radians(self.c.initial_deg)
        )
        counts_per_rad = self.c.encoder_edges / math.tau
        n1, n2 = [
            round((relative - initial + off) * counts_per_rad) for off in self.offset
        ]
        return self.c.encoder_sign1 * n1, -self.c.encoder_sign2 * n2

    def integrate(self, now, dt_ms, pwm):
        c = self.c
        steps = math.ceil(dt_ms / c.integration_step_ms)
        h = dt_ms / steps / 1000
        for k in range(steps):
            held = now + k * h * 1000 < c.hold_ms
            if c.legacy_plant:
                drive = c.motor_sign * sum(pwm) / 2000
                acc = clamp((drive - self.v / NO_LOAD_SPEED) * 25, -8.0, 8.0)
                alpha = (G * math.sin(self.theta) - acc * math.cos(self.theta)) / 0.12
            else:
                relative_speed = self.v / RADIUS - self.w
                u = [c.motor_sign * p / 1000 for p in pwm]
                per_wheel_traction = c.traction * self.A * G * RADIUS / 2
                for i, request in enumerate(u):
                    # Toshiba H-SW table p.4: opposite inputs, PWM low,
                    # STBY high => short brake. Compare idealized back-EMF
                    # damping to the original coast limit below breakaway.
                    # Unknown series resistance/gear compliance affect it.
                    effective = sign(request) * max(
                        0.0, (abs(request) - c.deadband) / (1 - c.deadband)
                    )
                    half = math.radians(c.backlash_deg) / 2
                    goal = sign(effective) * half if effective else self.offset[i]
                    travel = abs(effective) * OMEGA0 * h
                    self.offset[i] += clamp(goal - self.offset[i], -travel, travel)
                    engaged = abs(goal - self.offset[i]) < 1e-8 and (
                        effective != 0.0 or c.brake_factor > 0.0
                    )
                    braking = 1.0 if effective else c.brake_factor
                    desired = c.torque_nm * (
                        effective - braking * relative_speed / OMEGA0
                    )
                    desired = clamp(desired, -c.torque_nm, c.torque_nm)
                    frac = (
                        1.0 - math.exp(-h / (c.motor_lag_ms / 1000))
                        if c.motor_lag_ms
                        else 1.0
                    )
                    self.motor_torque[i] += frac * (desired - self.motor_torque[i])
                    # During gear slack take-up, encoder movement is possible
                    # even though little torque has reached the rolling wheel.
                    if not engaged:
                        self.motor_torque[i] = 0.0
                tau = sum(
                    clamp(t, -per_wheel_traction, per_wheel_traction)
                    for t in self.motor_torque
                )
                self.transmitted = tau
                B = self.m * c.com_m * math.cos(self.theta)
                rhs2 = (
                    self.m * G * c.com_m * math.sin(self.theta) - tau - 0.002 * self.w
                )
                rhs1 = (
                    tau / RADIUS
                    + self.m * c.com_m * math.sin(self.theta) * self.w**2
                    - 0.12 * self.v
                )
                # Static rolling resistance cancels a sufficiently small axle
                # force near rest, without artificially holding the body.
                free_force = rhs1 - B * rhs2 / self.C
                if abs(self.v) < 0.001 and abs(free_force) < 1.3 * self.Fc:
                    resistance = free_force
                else:
                    resistance = (
                        self.Fc * math.tanh(self.v / 0.003)
                        if abs(self.v) >= 0.001
                        else self.Fc * sign(free_force)
                    )
                rhs1 -= resistance
                denom = self.A * self.C - B * B
                acc = (self.C * rhs1 - B * rhs2) / denom
                alpha = (self.A * rhs2 - B * rhs1) / denom
                if held and not c.hold_wheels:
                    # The hand constrains pitch, not axle translation.
                    acc = rhs1 / self.A
            if held:
                self.theta = math.radians(c.initial_deg)
                self.w = 0.0
                if c.hold_wheels:
                    self.x = self.v = 0.0
                else:
                    self.v += acc * h
                    self.x += self.v * h
            else:
                self.w += alpha * h
                self.theta += self.w * h
                self.v += acc * h
                self.x += self.v * h
            self.history.append((now + (k + 1) * h * 1000, self.theta, self.w))
            while len(self.history) > 2 and self.history[1][0] < now - 100:
                self.history.popleft()


def simulate(guest, case, *, car=None):
    # Local import also lets this module be imported by the QEMU runner
    # without creating a circular dependency.
    from test_balance_qemu import Car, fifo

    if car is None:
        car = Car(guest, check_oscillation=True)
    plant = Plant(case)
    now = 0
    next_dmp = 0
    measured_angle = case.initial_deg
    measured_rate = 0.0
    previous_counts = (0, 0)
    fault_ms = fall_ms = last_powered = None
    first_mode = None
    trigger = None
    impulse_given = bad_tick = False
    rows = []
    step = 0

    while now <= case.hold_ms + case.duration_ms:
        relative_ms = now - case.hold_ms
        if not impulse_given and relative_ms >= case.impulse_at_ms and case.impulse_dps:
            plant.w += math.radians(case.impulse_dps)
            plant.history[-1] = (plant.history[-1][0], plant.theta, plant.w)
            impulse_given = True

        packet = None
        if now >= next_dmp:
            while next_dmp <= now:
                sample_time = next_dmp
                next_dmp += 10
            drop = case.dmp_gap_ms and 1000 <= relative_ms < 1000 + case.dmp_gap_ms
            if not drop:
                theta, omega = plant.state_at(sample_time - case.sensor_delay_ms)
                measured_angle = math.degrees(
                    theta
                ) + case.sensor_angle_noise_deg * math.sin(sample_time * 0.173 + 0.6)
                measured_rate = clamp(
                    math.degrees(omega)
                    + case.sensor_gyro_noise_dps * math.sin(sample_time * 0.097 + 1.1),
                    -1900.0,
                    1900.0,
                )
                packet = fifo(measured_angle, rate=measured_rate)

        counts = plant.encoders()
        delta = tuple(
            current - previous for current, previous in zip(counts, previous_counts)
        )
        previous_counts = counts
        if case.forward_dropout == 1 and delta[0] > 0:
            delta = (0, delta[1])
        if case.forward_dropout == 2 and delta[1] < 0:
            delta = (delta[0], 0)
        # Car.tick advances its own nominal clock by 5 ms. Set the actual
        # integer-millisecond tick before each call for the jitter cases.
        car.ms = now
        m1, m2 = car.tick(packet, counts=delta, battery=11350, heartbeat=False)
        if car.mode and first_mode is None:
            first_mode = car.mode
        if car.fault and fault_ms is None:
            fault_ms = relative_ms
        if car.extra_kind == 0x85 and car.report[5] == 0 and trigger is None:
            # Car has already checked CRC, current ordinary token and fault code.
            trigger = dict(
                zip(
                    (
                        "roll_cd",
                        "pitch_cd",
                        "rate_dps10",
                        "m1_counts",
                        "m2_counts",
                        "m1_pwm",
                        "m2_pwm",
                    ),
                    struct.unpack_from("<7h", car.report, 8),
                )
            )
            trigger["code"] = car.report[4]
        if m1 or m2:
            last_powered = relative_ms

        rows.append(
            {
                "time_ms": relative_ms,
                "theta_deg": math.degrees(plant.theta),
                "omega_dps": math.degrees(plant.w),
                "x_m": plant.x,
                "v_mps": plant.v,
                "measured_theta": measured_angle,
                "measured_rate": measured_rate,
                "pwm1": m1,
                "pwm2": m2,
                "tau_nm": plant.transmitted,
                "counter1": car.raw[0],
                "counter2": car.raw[1],
                "firmware_state": car.state,
                "fault": car.fault,
                "mode": car.mode,
            }
        )
        # Keep integrating after protection shuts PWM down to observe the
        # physical outcome. End only at the simulated fall limit or horizon.
        if abs(plant.theta) >= math.radians(65):
            fall_ms = relative_ms
            break

        dt = case.jitter_ms[step % len(case.jitter_ms)]
        if case.bad_tick_ms and relative_ms >= 1000 and not bad_tick:
            dt = case.bad_tick_ms
            bad_tick = True
        plant.integrate(now, dt, (m1, m2))
        now += dt
        step += 1

    assert car.commands_sent == 0, "standalone dynamics test emitted a radio command"
    after_release = [r for r in rows if r["time_ms"] >= 0]
    completed = (
        not car.fault
        and fall_ms is None
        and rows[-1]["time_ms"] >= case.duration_ms - 6
    )
    recent = (
        [r for r in after_release if r["time_ms"] >= case.duration_ms - 1000]
        if completed
        else []
    )

    def rms(key):
        return math.sqrt(sum(r[key] ** 2 for r in recent) / len(recent))

    def peak(key, data):
        return max((abs(r[key]) for r in data), default=0.0)

    release = after_release[0] if after_release else rows[-1]
    summary = {
        "name": case.name,
        "fault": car.fault,
        "fault_report_ms": fault_ms,
        "fall65_ms": fall_ms,
        "powered_last_ms": last_powered,
        "simulated_ms": rows[-1]["time_ms"],
        "survived": bool(completed),
        "peak_angle_deg": round(peak("theta_deg", after_release), 3),
        "rms_final_angle_deg": round(rms("theta_deg"), 3) if recent else None,
        "rms_final_speed_mps": round(rms("v_mps"), 4) if recent else None,
        "peak_travel_m": round(peak("x_m", after_release), 4),
        "end_position_m": round(rows[-1]["x_m"], 4),
        "peak_pwm": max(peak("pwm1", rows), peak("pwm2", rows)),
        "final_rms_pwm": round(rms("pwm1"), 1) if recent else None,
        "release_v_mps": round(release["v_mps"], 4),
        "first_mode": first_mode,
        "last_mode": car.mode,
        "release_state": release["firmware_state"],
        "release_fault": release["fault"],
        "release_pwm": [release["pwm1"], release["pwm2"]],
        "fault_trigger": trigger,
        "first_damped_telemetry_ms": getattr(car, "damping_ms", None),
    }

    # Compact trace: one sample approximately every 20ms; also preserve the
    # event transitions, hand release, and last measured control step.
    columns = list(rows[0])
    trace = []
    next_time = rows[0]["time_ms"]
    for index, row in enumerate(rows):
        previous = rows[index - 1] if index else None
        changed = previous is not None and (
            (row["fault"], row["firmware_state"], row["mode"])
            != (previous["fault"], previous["firmware_state"], previous["mode"])
            or previous["time_ms"] < 0 <= row["time_ms"]
            or previous["time_ms"] < case.impulse_at_ms <= row["time_ms"]
            or (
                last_powered is not None
                and previous["time_ms"] <= last_powered <= row["time_ms"]
            )
        )
        if row["time_ms"] >= next_time or changed or index == len(rows) - 1:
            trace.append(
                [
                    round(row[k], 6) if isinstance(row[k], float) else row[k]
                    for k in columns
                ]
            )
            if row["time_ms"] >= next_time:
                next_time = row["time_ms"] + TRACE_INTERVAL_MS
    return summary, {"columns": columns, "samples": trace}


def cases():
    nominal = Case("nominal")
    ideal = replace(
        nominal,
        name="ideal_rigid",
        deadband=0.0,
        backlash_deg=0.0,
        motor_lag_ms=0.0,
        sensor_delay_ms=0,
        friction=0.0,
    )
    return [
        replace(
            nominal,
            name="prior_reduced_plant",
            legacy_plant=True,
            sensor_delay_ms=0,
            impulse_dps=5,
            duration_ms=3500,
        ),
        ideal,
        nominal,
        replace(nominal, name="nominal_no_kick", impulse_dps=0),
        replace(nominal, name="release_negative", initial_deg=-1.0),
        replace(nominal, name="release_2deg", initial_deg=2.0),
        replace(nominal, name="zero_sensor_delay", sensor_delay_ms=0),
        replace(nominal, name="delay_10ms", sensor_delay_ms=10),
        replace(nominal, name="delay_20ms", sensor_delay_ms=20),
        replace(nominal, name="delay_30ms", sensor_delay_ms=30),
        replace(nominal, name="jitter_4_6ms", jitter_ms=(4, 6, 5, 4, 5, 6)),
        replace(
            nominal,
            name="dmp_noise",
            sensor_angle_noise_deg=0.08,
            sensor_gyro_noise_dps=0.7,
        ),
        replace(nominal, name="substep_0p25ms", integration_step_ms=0.25),
        replace(nominal, name="substep_1ms", integration_step_ms=1.0),
        replace(nominal, name="one_7ms_tick", bad_tick_ms=7),
        replace(nominal, name="missing_dmp_20ms", dmp_gap_ms=20),
        replace(nominal, name="no_deadband", deadband=0.0),
        replace(nominal, name="deadband_12pct", deadband=0.12),
        replace(nominal, name="deadband_20pct", deadband=0.20),
        replace(nominal, name="no_backlash", backlash_deg=0.0),
        replace(nominal, name="backlash_2deg", backlash_deg=2),
        replace(nominal, name="backlash_4deg", backlash_deg=4),
        replace(nominal, name="motor_lag_0ms", motor_lag_ms=0),
        replace(nominal, name="motor_lag_10ms", motor_lag_ms=10),
        replace(nominal, name="low_friction", friction=0.004),
        replace(nominal, name="high_friction", friction=0.05),
        replace(nominal, name="torque_0p10", torque_nm=0.10),
        replace(nominal, name="torque_0p40", torque_nm=0.40),
        replace(nominal, name="mass_light", body_kg=0.35, base_kg=0.18),
        replace(nominal, name="mass_heavy", body_kg=0.70, base_kg=0.32),
        replace(nominal, name="com_4cm", com_m=0.04),
        replace(nominal, name="com_12cm", com_m=0.12),
        replace(
            nominal,
            name="light_short",
            body_kg=0.35,
            base_kg=0.18,
            com_m=0.04,
            gyration_m=0.045,
        ),
        replace(
            nominal,
            name="heavy_tall",
            body_kg=0.70,
            base_kg=0.32,
            com_m=0.12,
            gyration_m=0.075,
        ),
        replace(nominal, name="encoder_ground_only", encoder_relative=False),
        replace(
            nominal, name="encoder_both_reversed", encoder_sign1=-1, encoder_sign2=-1
        ),
        replace(nominal, name="encoder_one_reversed", encoder_sign1=-1),
        replace(nominal, name="motor_reversed", motor_sign=-1),
        replace(nominal, name="supported_still_1deg", hold_ms=500, initial_deg=1.0),
        replace(nominal, name="supported_still_halfdeg", hold_ms=500, initial_deg=0.5),
        replace(
            nominal, name="supported_rolling_500ms", hold_ms=500, hold_wheels=False
        ),
        replace(nominal, name="supported_rolling_2s", hold_ms=2000, hold_wheels=False),
        replace(nominal, name="kick_40dps", impulse_dps=40),
        replace(
            nominal,
            name="coupled_difficult",
            body_kg=0.70,
            base_kg=0.32,
            com_m=0.12,
            gyration_m=0.075,
            torque_nm=0.10,
            deadband=0.12,
            backlash_deg=2,
            friction=0.05,
            sensor_delay_ms=20,
        ),
        replace(nominal, name="short_brake", brake_factor=1.0),
        replace(nominal, name="partial_brake", brake_factor=0.4),
        replace(
            nominal,
            name="hand_release_brake",
            brake_factor=1.0,
            hold_ms=500,
            hold_wheels=False,
        ),
        replace(nominal, name="brake_10ms", brake_factor=1.0, sensor_delay_ms=10),
        replace(nominal, name="encoder_660", encoder_edges=660),
        replace(nominal, name="encoder_780", encoder_edges=780),
        replace(nominal, name="encoder_m1_forward_lost", forward_dropout=1),
        replace(nominal, name="encoder_m2_forward_lost", forward_dropout=2),
        replace(nominal, name="encoder_m1_lost", encoder_sign1=0),
        replace(nominal, name="encoder_m2_lost", encoder_sign2=0),
        replace(nominal, name="tail_unconstrained", initial_deg=-31.46),
        replace(nominal, name="nose_unconstrained", initial_deg=31.46),
        replace(nominal, name="long_neutral", duration_ms=60_000),
    ]


def release_sweep():
    return [
        Case(
            f"held_{'fixed' if fixed else 'rolling'}_{sign * angle:+g}deg",
            initial_deg=sign * angle,
            hold_ms=500,
            hold_wheels=fixed,
            impulse_dps=0,
            duration_ms=2000,
        )
        for fixed in (True, False)
        for angle in (0.5, 1, 1.3, 1.5, 2, 3, 4)
        for sign in (-1, 1)
    ]


def run(image, selected=None, sweep=False):
    from test_balance_qemu import Guest

    scenarios = [
        case
        for case in (release_sweep() if sweep else cases())
        if not selected or case.name in selected
    ]
    if not scenarios or (
        selected and set(selected) - {case.name for case in scenarios}
    ):
        raise ValueError("unknown dynamics scenario")
    image = Path(image).resolve()
    digest = hashlib.sha256(image.read_bytes()).hexdigest()
    harness_digest = hashlib.sha256(
        (ROOT / "tools/verify/balance/test_balance_qemu.py").read_bytes()
    ).hexdigest()
    results, traces = [], {}
    with Guest(image) as guest:
        for case in scenarios:
            result, trace = simulate(guest, case)
            results.append(result)
            traces[case.name] = trace
            print(json.dumps(result, ensure_ascii=False), flush=True)

    return {
        "report_version": 1,
        "scope": "Synthetic planar longitudinal dynamics; unknown physical parameters are assumptions.",
        "image": str(image),
        "sha256": digest,
        "qemu_exchanges": guest.count,
        "harness_sha256": harness_digest,
        "model_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "constants": {
            "gravity_mps2": G,
            "wheel_radius_m": RADIUS,
            "no_load_speed_mps": NO_LOAD_SPEED,
            "encoder_edges_per_rev": ENCODER_EDGES,
            "vm_mv": 11350,
        },
        "assumptions": {
            "provenance": "GB37 local vendor documents and existing YB-BST01 0327 model",
            "body": "mass, COM and inertia ranges are hypotheses; base mass includes equivalent rolling inertia",
            "motor": "linear speed/torque relation, traction cap, deadband, approximate backlash and lag",
            "encoder": "relative wheel/body angle, upstream gear slack, M1 positive and M2 negative raw convention",
            "sensor": "100 Hz sampled pose/rate with scenario delay, optional gaps and deterministic noise",
            "integration": "semi-implicit Euler; simulated horizon or absolute body lean 65 degrees",
            "report": "fault report time is ordinary telemetry time; final RMS only for nonfault completed horizon",
            "limitation": "no lateral slip, tail/nose impact, current/voltage dynamics, measured mass or physical acceptance",
            "brake": "factor 0 and 1 bound low-duty back-EMF damping. Neither is a measured braking coefficient.",
            "resolution": "GB37 30:1 x 11 periods x quadrature. Alternate counts are sensitivity checks only.",
        },
        "parameters": [asdict(case) for case in scenarios],
        "results": results,
        "trace_interval_ms": TRACE_INTERVAL_MS,
        "traces": traces,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image", type=Path, required=True, help="verified native QEMU ELF"
    )
    parser.add_argument(
        "--report",
        type=Path,
        required=True,
        help="JSON report with summaries and sampled traces",
    )
    parser.add_argument(
        "--case",
        action="append",
        choices=[case.name for case in cases()],
        help="run only selected scenario(s); repeat or omit for the complete sweep",
    )
    parser.add_argument(
        "--release-sweep",
        action="store_true",
        help="sweep positive and negative hand release with both fixed and rolling wheels",
    )
    args = parser.parse_args()
    if args.case and args.release_sweep:
        parser.error("select --case or --release-sweep")
    report = run(args.image.resolve(), args.case, args.release_sweep)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(
        json.dumps(report, ensure_ascii=False, separators=(",", ":")) + "\n"
    )
    print(
        f"[ok] dynamics: {len(report['results'])} scenarios, {report['qemu_exchanges']} QEMU exchanges",
        flush=True,
    )


if __name__ == "__main__":
    main()
