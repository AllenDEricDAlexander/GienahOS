#!/usr/bin/env python3
"""Cross-check the local 0327 ARM image against the shipped Gienah QEMU task.

No hardware, Bluetooth, saved pairings, serial or flash utilities are used.
Example: uv run --offline --with unicorn --with pyelftools python \
    tools/verify/balance/balance_factory.py --image <qemu/firmware.elf> --report <out.json>
The original vendor files are never packaged or modified.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
from hashlib import sha256
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from balance_dynamics import cases, simulate
from balance_oracle import find_vendor_root
from keil0327 import IMAGE_SHA256, Keil0327
from test_balance_qemu import Car, Guest, fifo, require


class Original:
    """Actuator interface for the dynamic model. Keil has no Gienah telemetry."""

    commands_sent = fault = extra_kind = 0
    mode = state = None

    def __init__(self, root, echo_ticks=20):
        self.cpu = Keil0327(root, echo_ticks)
        self.raw = (0, 0)

    def tick(self, packet, counts, battery, heartbeat):
        require(not heartbeat and battery == 11350, "unexpected external input")
        self.raw = tuple((n + d) & 65535 for n, d in zip(self.raw, counts))
        return self.cpu.tick(packet, *counts).pwm


class PairedCar(Car):
    """Run both controllers with the same raw inputs, before moving the plant."""

    def __init__(self, guest, root):
        super().__init__(guest)
        self.original = Keil0327(root, echo_ticks=20)
        self.digest = sha256()
        self.ticks = self.packets = self.zeros = self.reverse = self.full = 0
        self.pose_error = 0.0

    def tick(self, packet, counts=(0, 0), battery=11350, heartbeat=False):
        require(not heartbeat and battery == 11350, "unexpected command")
        ref = self.original.tick(packet, *counts)
        pwm = super().tick(packet, counts, battery=battery, heartbeat=False)
        self.pose_error = max(
            self.pose_error, abs(ref.roll - self.pose[0]), abs(ref.pitch - self.pose[1])
        )
        info = f"tick={self.ticks} {ref=} {pwm=} pins={self.pins:x} {self.pose=}"
        require(
            ref.sonar == 0 and self.active, "unexpected stop or external force " + info
        )
        require(
            self.pose_error < 0.00002 and ref.gyro_x == self.pose[2], "pose " + info
        )
        require(ref.pwm == pwm and ref.direction == self.pins, "duty or GPIO " + info)
        require(tuple(min(cc, 1000) for cc in ref.ccr) == self.ccr, "compare " + info)
        require(self.fresh == (packet is not None), "frame reuse " + info)
        self.digest.update(struct.pack("<2h3H", *pwm, *self.ccr, self.pins))
        self.ticks += 1
        self.packets += int(self.fresh)
        self.zeros += int(pwm == (0, 0))
        self.reverse += int(pwm[0] < 0)
        self.full += int(abs(pwm[0]) == 1000)
        return pwm

    def summary(self, name):
        return {
            "name": name,
            "ticks": self.ticks,
            "fresh": self.packets,
            "zeros": self.zeros,
            "negative": self.reverse,
            "full": self.full,
            "max_pose_error_deg": self.pose_error,
            "duty_differences": 0,
            "pin_differences": 0,
            "sha256": self.digest.hexdigest(),
        }


def scripted(g, root):
    car = PairedCar(g, root)
    for i in range(512):
        if i < 80:
            roll, rate = [
                (0.0, 0.0),
                (1.0, 0.0),
                (0.0, -40.0),
                (-1.0, 0.0),
                (0.0, 40.0),
            ][i // 2 % 5]
            pkt = fifo(roll, rate=rate)
            delta = (0, 0)
        else:
            pkt = fifo(
                2.6 * math.sin(i / 12), 1.4 * math.sin(i / 23), 43 * math.cos(i / 12)
            )
            delta = ((3 * i) % 11 - 5, 6 - (7 * i) % 13)
        car.tick(pkt if i % 2 == 0 else None, delta)
    require(car.zeros > 0 and car.reverse > 0, "no crossings observed")
    rows = [car.summary("zero_gyro_signed_encoders")]
    for sign in (-1, 1):
        car = PairedCar(g, root)
        for i in range(48):
            angle = sign * 31.46 * (1 - min(1, i / 42))
            delta = (sign, -sign) if 0 < i < 40 else (0, 0)
            car.tick(fifo(angle) if not i % 2 else None, delta)
        require(car.full > 30, "no saturated ticks")
        rows.append(car.summary(f"prescribed_recovery_{sign}"))
    return rows


def observed_hold(g):
    car = Car(g)
    first_stop = None
    for i in range(101):
        p = car.tick(fifo(1) if i % 2 == 0 else None, heartbeat=False)
        if p == (0, 0) and first_stop is None:
            first_stop = 5 * i
    return {"first_zero_ms": first_stop, "reported_fault": car.fault, "release_pwm": p}


def righting(g, root):
    car = Car(g)
    cpu = Keil0327(root)
    samples = []
    for i in range(40):
        angle = 52 if i < 20 else (31 if i < 32 else 1)
        packet = fifo(angle) if not i % 2 else None
        origin = cpu.tick(packet, 0, 0)
        out = car.tick(packet, heartbeat=False)
        require(
            origin.pwm
            == ((0, 0) if i < 20 else (1000, 1000) if i < 32 else (191, 191)),
            f"vendor righting {i}",
        )
        require(out == origin.pwm, f"righting mismatch {i}: {out} vs {origin.pwm}")
        if i in (0, 20, 32, 34, 36, 39):
            samples.append(
                {"ms": 5 * i, "angle": angle, "keil": origin.pwm, "reference": out}
            )
    return samples


def no_wheel_feedback(g, root):
    # A prescribed large swing with silent encoders must continue balancing
    # with the exact factory 0327 output rather than latching a false stall fault.
    current = Car(g)
    original = Keil0327(root)
    first, changed = None, None
    for i in range(61):
        angle = -31.46 * (1 - min(1, i / 42))
        packet = fifo(angle) if not i % 2 else None
        ref = original.tick(packet, 0, 0)
        out = current.tick(packet, heartbeat=False)
        if first is None and out != ref.pwm:
            first = i * 5
            changed = {"factory": ref.pwm, "gienah": out}
        require(current.active and current.fault == 0, "silent encoders latched off")
    require(first is None, f"silent-encoder output diverged from factory: {changed}")
    return {"first_difference_ms": first, "pwm": changed, "gienah_fault": current.fault}


def sonar_effect(root):
    # TIM1 CNT=20 means 17 cm (no obstacle term); zero models no echo.
    rows = {}
    for ticks in (0, 20):
        cpu = Keil0327(root, echo_ticks=ticks)
        records = []
        for i in range(81):
            out = cpu.tick(fifo() if not i % 2 else None, 0, 0)
            if i in (0, 7, 8, 16, 80):
                records.append(
                    {
                        "tick": i + 1,
                        "pwm": out.pwm,
                        "sonar": out.sonar,
                        "position": out.position,
                    }
                )
        require(
            out.pwm == ((-300, -300) if ticks == 0 else (0, 0)),
            "unexpected echo behavior",
        )
        rows[str(ticks)] = records
    return rows


def metrics(r):
    return {
        k: r[k]
        for k in (
            "survived",
            "peak_angle_deg",
            "rms_final_angle_deg",
            "release_v_mps",
            "peak_travel_m",
            "end_position_m",
            "final_rms_pwm",
            "peak_pwm",
            "fall65_ms",
        )
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--previous", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    root = find_vendor_root()
    scenarios = {case.name: case for case in cases()}
    report = {
        "flash_sha256": IMAGE_SHA256,
        "flash_bytes": 42456,
        "qemu_sha256": sha256(args.image.read_bytes()).hexdigest(),
        "scope": "Original ARM code in Unicorn + Rust ARM task in QEMU. Synthetic FIFO, echo and plant. No physical timing or validation.",
        "parity": "neutral echo CNT=20, effective duty clipped by ARR=999; GPIO direction includes active zero",
        "sonar": sonar_effect(root),
    }
    if args.previous:
        with Guest(args.previous.resolve()) as old:
            report["previous"] = {
                "sha256": sha256(args.previous.read_bytes()).hexdigest(),
                "fixed_1deg": observed_hold(old),
            }
    with Guest(args.image.resolve()) as g:
        report["fixed_1deg"] = observed_hold(g)
        require(
            report["fixed_1deg"]
            == {"first_zero_ms": None, "reported_fault": 0, "release_pwm": (191, 191)},
            "fixed tilt tripped before release",
        )
        report["righting"] = righting(g, root)
        report["no_wheel_feedback"] = no_wheel_feedback(g, root)
        matches = scripted(g, root)
        for name in (
            "nominal",
            "release_negative",
            "supported_still_1deg",
            "kick_40dps",
            "short_brake",
            "encoder_m1_forward_lost",
            "encoder_m2_forward_lost",
            "encoder_m1_lost",
            "encoder_m2_lost",
            "tail_unconstrained",
            "nose_unconstrained",
        ):
            car = PairedCar(g, root)
            result, _ = simulate(g, scenarios[name], car=car)
            require(result["survived"], f"model instability in {name}")
            row = car.summary(name)
            row.update(model=metrics(result))
            matches.append(row)
            print("matched", name, car.ticks, flush=True)
        report.update(matched=matches, matched_ticks=sum(x["ticks"] for x in matches))
        report["supported"] = {}
        for name in ("supported_rolling_500ms", "supported_rolling_2s"):
            origin, _ = simulate(None, scenarios[name], car=Original(root))
            current, _ = simulate(g, scenarios[name])
            require(
                metrics(current) == metrics(origin),
                f"supported rolling diverged from factory: {current} vs {origin}",
            )
            report["supported"][name] = {
                "factory": metrics(origin),
                "gienah": metrics(current),
            }
        report["qemu_exchanges"] = g.count
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n")
    print(
        f"[ok] {report['matched_ticks']} direct ARM/ARM comparisons, QEMU {g.count} exchanges"
    )


if __name__ == "__main__":
    main()
