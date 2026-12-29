#!/usr/bin/env python3
"""Paired continuous closed-loop experiments (official AXF vs QEMU controller).

Use the real original ARM instructions via keil0327 and the Gienah
QEMU Guest/Car. Only the virtual mechanics and disturbance schedule are
synthetic. A fault/fall is a reportable outcome, not a CLI failure.
Example:
  uv run --offline --with unicorn --with pyelftools python \
    tools/verify/balance/balance_continuous.py --image <QEMU ELF> --report <JSON>
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
from dataclasses import asdict, dataclass, replace
from hashlib import sha256
from itertools import pairwise
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from balance_dynamics import Case, Plant, clamp
from balance_oracle import find_vendor_root
from keil0327 import AXF_SHA256, Keil0327
from test_balance_qemu import Car, Guest, fifo

TICK_MS = 5
ANGLE_DEADBAND = 0.05  # symmetric zero-crossing hysteresis, degrees
DUTY_DEADBAND = 50  # signed permille; ignore tiny quantization reversals
SETTLE_ANGLE = 1.0  # degrees, descriptive physical settle criterion
SETTLE_SPEED = 0.05  # m/s
SETTLE_MS = 200


@dataclass(frozen=True)
class Block:
    at_ms: int
    duration_ms: int
    angle_deg: float | None = None  # None = obstruct axle, body remains free
    wheels: bool = True

    @property
    def end_ms(self):
        return self.at_ms + self.duration_ms


@dataclass(frozen=True)
class Scenario:
    name: str
    mechanics: Case
    kicks: tuple[tuple[int, float], ...] = ()
    blocks: tuple[Block, ...] = ()
    age_window: tuple[int, int] | None = None
    age_pattern: tuple[int, ...] = (3, 8, 12, 5, 10, 2, 5)
    tilt: tuple[tuple[int, float], ...] = ()


def scenarios():
    # Keep the initial disturbance ladder fixed. Additional regressions
    # below capture failures found by varying the impulse phase and plant.
    base = Case("continuous", initial_deg=0, duration_ms=8000, impulse_dps=0)
    times = (1000, 2300, 3600, 4900, 6200)
    small = tuple(zip(times, (20, -25, 35, -40, 30)))
    moderate = tuple(zip(times, (55, -65, 70, -80, 65)))
    strong = tuple(zip(times, (100, -120, 140, -160, 100)))
    # The saturation boundary of the stock 191.3 permille/degree P term is
    # 5.23 degrees. Cover that region and the old 40/80ms progress windows
    # explicitly; retain the smaller cases as continuous parity controls.
    large = tuple(zip(times, (200, -220, 240, -260, 180)))
    return [
        Scenario("alternating_small", base, small),
        Scenario("alternating_moderate", base, moderate),
        Scenario("alternating_strong", base, strong),
        Scenario("alternating_large", base, large),
        # The FIFO still delivers every 10 ms. These deliberately bad
        # observation ages exercise persistent oscillation, not a FIFO gap.
        *[
            Scenario(
                f"oscillation_{lag}ms",
                replace(base, initial_deg=1.0, duration_ms=6000, sensor_delay_ms=lag),
                ((2000, 20),),
            )
            for lag in (5, 10, 15, 20)
        ],
        # At zero delay the first saturated sample has exactly zero
        # angle and nonzero rate. At 5 ms the peak arrives midway through
        # an 80 ms burst. Use opposite signs to exercise both polarities.
        Scenario(
            "impulse_at_zero",
            replace(base, duration_ms=4200, sensor_delay_ms=0),
            ((600, 320), (1700, -320)),
        ),
        Scenario(
            "braking_after_peak",
            replace(base, duration_ms=4200),
            ((600, -320), (1700, 320)),
        ),
        Scenario(
            "late_peak_low_traction",
            replace(
                base,
                duration_ms=4200,
                body_kg=0.37,
                com_m=0.094,
                torque_nm=0.212,
                traction=0.36,
                deadband=0.08,
                motor_lag_ms=1.7,
                sensor_delay_ms=3,
            ),
            ((1000, 220), (1800, -243), (2500, 150)),
        ),
        Scenario(
            "continuous_minute",
            replace(base, duration_ms=60000),
            tuple(
                (2000 + 2000 * n, (45, -60, 75, -40, 140, -120, 200, -210)[n % 8])
                for n in range(28)
            ),
        ),
        Scenario(
            "rapid_reversals",
            base,
            (
                (1000, 60),
                (1300, -70),
                (1600, 85),
                (1900, -80),
                (2200, 55),
                (2500, -60),
                (4000, 60),
                (5300, -55),
            ),
        ),
        Scenario("short_brake_alternating", replace(base, brake_factor=1.0), moderate),
        Scenario("delay_irregular", base, moderate, age_window=(900, 6600)),
        Scenario("delay_short_burst", base, moderate, age_window=(2260, 2480)),
        Scenario(
            "short_body_irregular",
            replace(base, body_kg=0.35, base_kg=0.18, com_m=0.04, gyration_m=0.045),
            moderate,
            age_window=(900, 6600),
        ),
        Scenario(
            "held_then_thrown",
            replace(base, initial_deg=1, hold_ms=500),
            ((500, -60), (1800, 55), (3100, -45), (4400, 60), (5700, -55)),
        ),
        Scenario(
            "hand_recapture_1p5deg",
            base,
            ((1000, 25), (3000, -40), (5400, 30)),
            (Block(1800, 250, 1.5), Block(4200, 250, -1.5)),
        ),
        Scenario(
            "hand_recapture_2deg",
            base,
            ((1000, -25), (3000, 40), (5400, -30)),
            (Block(1800, 250, -2), Block(4200, 250, 2)),
        ),
        Scenario(
            "saturated_recapture_6deg",
            base,
            ((1000, 25), (3400, -40), (5800, 30)),
            (Block(2100, 100, 6), Block(4600, 100, -6)),
        ),
        Scenario(
            "near_saturation_recapture",
            base,
            ((1000, -25), (3400, 40), (5800, -30)),
            (Block(2100, 85, -5.5), Block(4600, 85, 5.5)),
        ),
        Scenario(
            "tilt_step_8deg",
            base,
            ((1000, 25), (4400, -45), (6100, 30)),
            tilt=((2350, 8), (5100, -8)),
        ),
        Scenario(
            "axle_block_100ms",
            base,
            ((1000, 25), (2400, 60), (4200, -60), (6000, 30)),
            (Block(2400, 100), Block(4200, 100)),
        ),
        Scenario(
            "axle_block_180ms",
            base,
            ((1000, -25), (2400, -60), (4200, 60), (6000, -30)),
            (Block(2400, 180), Block(4200, 180)),
        ),
        Scenario(
            "axle_block_250ms",
            base,
            ((1000, 25), (2400, 80), (4200, -80), (6000, 30)),
            (Block(2400, 250), Block(4200, 250)),
        ),
        Scenario("overwhelming_impulse", base, ((1000, 20), (3200, 1200))),
        Scenario(
            "tilt_beyond_gate", base, ((1000, 20), (3200, 80)), tilt=((3200, 52.0),)
        ),
    ]


def arm_input(plant, scenario, now):
    for at, angle in scenario.tilt:
        if at == now:
            plant.theta = math.radians(angle)
    for block in scenario.blocks:
        if block.at_ms == now:
            if block.angle_deg is not None:
                plant.theta, plant.w = math.radians(block.angle_deg), 0.0
            if block.wheels:
                plant.v = 0.0
    for at, rate in scenario.kicks:
        if at == now:
            plant.w += math.radians(rate)
    if any(at == now for at, _ in (*scenario.kicks, *scenario.tilt)) or any(
        block.at_ms == now for block in scenario.blocks
    ):
        plant.history[-1] = (now, plant.theta, plant.w)


def advance(plant, scenario, now, pwm):
    block = next((b for b in scenario.blocks if b.at_ms <= now < b.end_ms), None)
    if block is None:
        plant.integrate(now, TICK_MS, pwm)
        return
    if block.angle_deg is not None:
        # Reuse the hand-support mechanics of the existing plant. Always
        # restore the original encoder zero before sampling next tick.
        original = plant.c
        plant.c = replace(
            original,
            initial_deg=block.angle_deg,
            hold_ms=block.end_ms,
            hold_wheels=block.wheels,
        )
        plant.integrate(now, TICK_MS, pwm)
        plant.c = original
        return

    # Mechanical axle obstruction: constrain translation, not the pendulum.
    # Reuse motor/backlash integration, then solve the constrained angular
    # equation C*theta_dd = m*g*l*sin(theta) - tau - b*theta_dot.
    anchor = plant.x
    substeps = math.ceil(TICK_MS / plant.c.integration_step_ms)
    dt = TICK_MS / substeps
    for k in range(substeps):
        theta, omega = plant.theta, plant.w
        plant.x, plant.v = anchor, 0.0
        plant.integrate(now + k * dt, dt, pwm)
        alpha = (
            plant.m * 9.81 * plant.c.com_m * math.sin(theta)
            - plant.transmitted
            - 0.002 * omega
        ) / plant.C
        plant.x, plant.v = anchor, 0.0
        plant.w = omega + alpha * dt / 1000
        plant.theta = theta + plant.w * dt / 1000
        plant.history[-1] = (now + (k + 1) * dt, plant.theta, plant.w)


class Original:
    """Original AXF executes both pose decoding and the actual SysTick law."""

    def __init__(self, root):
        self.cpu = Keil0327(root)

    def tick(self, now, packet, counts):
        r = self.cpu.tick(packet, *counts)
        return {
            "pwm": r.pwm,
            "active": not r.stopflag and abs(r.pitch) <= 10.0,
            "state": None,
            "mode": None,
            "fault": None,
            "roll": r.roll,
            "rate": r.gyro_x / 16.4,
            "position_term_input": r.position,
            "angle_pwm": r.angle_pwm,
            "velocity_pwm": r.velocity_pwm,
        }


class Firmware:
    def __init__(self, guest):
        self.car = Car(guest, check_oscillation=True)

    def tick(self, now, packet, counts):
        c = self.car
        c.ms = now
        pwm = c.tick(packet, counts=counts, heartbeat=False)
        return {
            "pwm": pwm,
            "active": c.active,
            "mode": c.mode,
            "state": c.state,
            "fault": c.fault,
            "first_damped_telemetry_ms": c.damping_ms,
            "roll": c.pose[0] if c.pose else None,
            "rate": c.pose[2] / 16.4 if c.pose else None,
        }


def signed(value, threshold):
    return 1 if value > threshold else -1 if value < -threshold else 0


def transitions(rows, key, threshold):
    previous = 0
    result = []
    for row in rows:
        current = signed(row[key], threshold)
        if current and previous and current != previous:
            result.append(row["ms"])
        if current:
            previous = current
    return result


def rms(rows, key):
    return math.sqrt(sum(r[key] ** 2 for r in rows) / len(rows)) if rows else None


def summarize(scenario, rows):
    events = sorted(
        {at for at, _ in scenario.kicks + scenario.tilt}
        | {b.end_ms for b in scenario.blocks}
        | ({scenario.mechanics.hold_ms} if scenario.mechanics.hold_ms else set())
    )
    observations = []
    reversals = transitions(rows, "common_pwm", DUTY_DEADBAND)
    for index, event in enumerate(events):
        end = (
            events[index + 1]
            if index + 1 < len(events)
            else scenario.mechanics.duration_ms + 1
        )
        window = [r for r in rows if event <= r["ms"] < end]
        if not window:
            observations.append({"at_ms": event, "observed": False})
            continue
        settled_since = settled_at = None
        for r in window:
            if (
                r["active"]
                and abs(r["angle_deg"]) <= SETTLE_ANGLE
                and abs(r["v_mps"]) <= SETTLE_SPEED
            ):
                if settled_since is None:
                    settled_since = r["ms"]
                if r["ms"] - settled_since >= SETTLE_MS and settled_at is None:
                    settled_at = r["ms"]
            else:
                settled_since = None
        first_reverse = next((t for t in reversals if event <= t < end), None)
        observations.append(
            {
                "at_ms": event,
                "observed": True,
                "end_ms": window[-1]["ms"],
                "peak_angle_deg": max(abs(r["angle_deg"]) for r in window),
                "settle_interval_ms": None
                if settled_at is None
                else settled_at - event,
                "first_reversal_ms": None
                if first_reverse is None
                else first_reverse - event,
                "disabled": any(not r["active"] for r in window),
            }
        )
    complete = rows[-1]["ms"] == scenario.mechanics.duration_ms
    tail = (
        [r for r in rows if r["ms"] >= scenario.mechanics.duration_ms - 1000]
        if complete
        else []
    )
    tail_angle, tail_speed = rms(tail, "angle_deg"), rms(tail, "v_mps")
    cut = next((r for r in rows if not r["active"]), None)
    restarts = [
        r["ms"]
        for previous, r in pairwise(rows)
        if r["active"] and not previous["active"]
    ]
    inactive_ms = sum(TICK_MS for r in rows if not r["active"])
    nominal_completed = complete and cut is None
    settled = bool(
        nominal_completed
        and tail_angle <= SETTLE_ANGLE
        and tail_speed <= SETTLE_SPEED
        and max(abs(r["angle_deg"]) for r in tail) <= 2.0
    )
    return {
        "completed_horizon": complete,
        "continuous": nominal_completed,
        "settled_on_reference_criteria": settled,
        "end_ms": rows[-1]["ms"],
        "peak_angle_deg": max(abs(r["angle_deg"]) for r in rows),
        "peak_travel_m": max(abs(r["x_m"]) for r in rows),
        "tail_angle_rms_deg": tail_angle,
        "tail_speed_rms_mps": tail_speed,
        "first_cut_ms": cut["ms"] if cut else None,
        "first_cut_angle_deg": cut["angle_deg"] if cut else None,
        "inactive_ms": inactive_ms,
        "active_restart_ms": restarts,
        "first_fault": next((r["fault"] for r in rows if r["fault"]), None),
        "first_damped_telemetry_ms": rows[-1].get("first_damped_telemetry_ms"),
        "zero_crossings": transitions(rows, "angle_deg", ANGLE_DEADBAND),
        "pwm_reversals": reversals,
        "events": observations,
    }


def simulate(adapter, scenario):
    plant = Plant(scenario.mechanics)
    previous_counts = (0, 0)
    rows = []
    inputs = []
    delivered_age = None
    sample_number = 0
    last_capture = -float("inf")
    for now in range(0, scenario.mechanics.duration_ms + 1, TICK_MS):
        arm_input(plant, scenario, now)
        packet = None
        if now % 10 == 0:
            age = scenario.mechanics.sensor_delay_ms
            if (
                scenario.age_window
                and scenario.age_window[0] <= now < scenario.age_window[1]
            ):
                age = scenario.age_pattern[sample_number % len(scenario.age_pattern)]
            # Emit temporally ordered captures even when the age varies.
            capture = max(last_capture, now - age)
            last_capture = capture
            delivered_age = now - capture
            theta, omega = plant.state_at(capture)
            packet = fifo(
                math.degrees(theta), rate=clamp(math.degrees(omega), -1900.0, 1900.0)
            )
            sample_number += 1
        counts = plant.encoders()
        delta = tuple(
            current - previous for current, previous in zip(counts, previous_counts)
        )
        previous_counts = counts
        out = adapter.tick(now, packet, delta)
        m1, m2 = out["pwm"]
        row = dict(
            ms=now,
            angle_deg=math.degrees(plant.theta),
            rate_dps=math.degrees(plant.w),
            x_m=plant.x,
            v_mps=plant.v,
            encoder_delta=delta,
            dmp_age_ms=delivered_age,
            common_pwm=(m1 + m2) / 2,
            **out,
        )
        rows.append(row)
        inputs.append((now, packet, delta))
        if abs(plant.theta) >= math.radians(65):
            break
        advance(plant, scenario, now, (m1, m2))
    return summarize(scenario, rows), rows, inputs


def replay_reference(guest, original_rows, inputs):
    firmware = Firmware(guest)
    mismatch = cut = incompatible_cut = outside_gate_drive = None
    fault_trigger = None
    rows = []
    for original, (now, packet, counts) in zip(original_rows, inputs):
        current = firmware.tick(now, packet, counts)
        if current["pwm"] != original["pwm"] and mismatch is None:
            mismatch = now
        if not current["active"] and original["active"] and cut is None:
            cut = now
        if (
            not original["active"]
            and any(current["pwm"])
            and outside_gate_drive is None
        ):
            outside_gate_drive = now
        if (
            not current["active"]
            and original["active"]
            and any(original["pwm"])
            and incompatible_cut is None
        ):
            incompatible_cut = {
                "ms": now,
                "physical_angle_deg": original["angle_deg"],
                "physical_rate_dps": original["rate_dps"],
                "measured_angle_deg": original["roll"],
                "measured_rate_dps": original["rate"],
                "original_pwm": original["pwm"],
                "gienah_pwm": current["pwm"],
                "original_velocity_pwm": original["velocity_pwm"],
                "original_position": original["position_term_input"],
                "encoder_delta": counts,
            }
        c = firmware.car
        if c.extra_kind == 0x85 and c.report[5] == 0 and fault_trigger is None:
            values = struct.unpack_from("<7h", c.report, 8)
            fault_trigger = dict(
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
                    values,
                )
            )
            fault_trigger["code"] = c.report[4]
        rows.append(
            {
                "ms": now,
                "pwm": current["pwm"],
                "active": current["active"],
                "fault": current["fault"],
                "mode": current["mode"],
            }
        )
    return {
        "first_pwm_difference_ms": mismatch,
        "first_unshared_cut_ms": cut,
        "first_cut_while_original_drives": incompatible_cut,
        "first_drive_outside_original_gate_ms": outside_gate_drive,
        "fault_trigger": fault_trigger,
        "trace": rows,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True, help="QEMU firmware ELF")
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--vendor-root", type=Path, default=None)
    parser.add_argument(
        "--case", choices=[s.name for s in scenarios()], action="append"
    )
    parser.add_argument(
        "--verify",
        action="store_true",
        help="fail on different commands or failure to recover on reference-stable inputs, or output outside the original gate",
    )
    args = parser.parse_args()
    vendor = find_vendor_root(args.vendor_root)
    image = args.image.resolve()
    results = []
    with Guest(image) as guest:
        for scenario in scenarios():
            if args.case and scenario.name not in args.case:
                continue
            original, reference_rows, reference_input = simulate(
                Original(vendor), scenario
            )
            current, current_rows, _ = simulate(Firmware(guest), scenario)
            replay = replay_reference(guest, reference_rows, reference_input)
            classified = bool(
                original["settled_on_reference_criteria"]
                and (
                    current["first_cut_ms"] is not None
                    or replay["first_cut_while_original_drives"] is not None
                )
            )
            entry = {
                "scenario": asdict(scenario),
                "original": original,
                "gienah": current,
                "reference_replay": replay,
                "recoverable_reference_early_cut": classified,
                "original_trace": reference_rows,
                "gienah_trace": current_rows,
            }
            results.append(entry)
            print(
                json.dumps(
                    {
                        "case": scenario.name,
                        "original": original,
                        "gienah": current,
                        "same_input_cut": replay["first_cut_while_original_drives"],
                        "fault_trigger": replay["fault_trigger"],
                        "recoverable_reference_early_cut": classified,
                    }
                ),
                flush=True,
            )
    failures = []
    for entry in results:
        name = entry["scenario"]["name"]
        if entry["gienah"]["first_damped_telemetry_ms"] is not None:
            failures.append({"case": name, "reason": "unexpected_gain_detuning"})
        if entry["reference_replay"]["first_pwm_difference_ms"] is not None:
            failures.append({"case": name, "reason": "changed_factory_torque"})
        if entry["original"]["settled_on_reference_criteria"]:
            if entry["recoverable_reference_early_cut"]:
                failures.append({"case": name, "reason": "premature_disable"})
            elif not entry["gienah"]["settled_on_reference_criteria"]:
                failures.append(
                    {
                        "case": name,
                        "reason": "reference_recovers_but_candidate_does_not",
                    }
                )
        if (
            entry["reference_replay"]["first_drive_outside_original_gate_ms"]
            is not None
        ):
            failures.append(
                {"case": name, "reason": "output_beyond_original_angle_gate"}
            )
    report = {
        "schema_version": 1,
        "script_sha256": sha256(Path(__file__).read_bytes()).hexdigest(),
        "mechanics_sha256": sha256(
            (ROOT / "tools/verify/balance/balance_dynamics.py").read_bytes()
        ).hexdigest(),
        "harness_sha256": sha256(
            (ROOT / "tools/verify/balance/test_balance_qemu.py").read_bytes()
        ).hexdigest(),
        "scope": "Synthetic longitudinal closed loop, original factory AXF and production firmware executed",
        "image": str(image),
        "sha256": sha256(image.read_bytes()).hexdigest(),
        "original_axf_sha256": AXF_SHA256,
        "qemu_exchanges": guest.count,
        "criteria": {
            "zero_crossing_deadband_deg": ANGLE_DEADBAND,
            "reverse_deadband_permille": DUTY_DEADBAND,
            "reference_settled": "no disable/fall, full horizon, final 1s angle RMS <= 1deg, peak <= 2deg, velocity RMS <= 0.05m/s",
            "event_settle": "200ms continuously active, abs(angle)<=1deg, abs(v)<=0.05m/s",
            "early_cut": "reference independently settles and candidate disables on own closed-loop or same recorded inputs",
            "fall_model_limit_deg": 65,
        },
        "results": results,
        "verification_failures": failures,
    }
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, separators=(",", ":")) + "\n")
    print(
        f"[ok] continuous dynamics: {len(results)} scenarios, {guest.count} QEMU exchanges"
    )
    if args.verify and failures:
        raise SystemExit(f"continuous balance verification failed: {failures}")


if __name__ == "__main__":
    main()
