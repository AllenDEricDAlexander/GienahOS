#!/usr/bin/env python3
"""Drive a simulated pendulum with the actual STM32 flash image from reset.

The production image, including RTOS, HAL, GPIO, PWM, two timers for wheel
feedback and the Bluetooth TX path runs in Unicorn. No radio or UART input.
Actual timing, contact forces, electrical effects and balance remain untested.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
from dataclasses import asdict, replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from balance_dynamics import Case, Plant
from stm32_balance_boot import CPU_HZ, BootBoard
from stm32_balance_pins import CNT, TIM3, TIM4, Image, require
from test_balance_qemu import crc, fifo


def duty(ccr, level, positive, negative):
    if not ccr:
        return 0
    pins = level & (positive | negative)
    require(pins in (positive, negative), "invalid bridge direction")
    return min(1000, ccr) * (1 if pins == positive else -1)


def check_uart(stream):
    """Inspect only fully transmitted packets. A tail can still be queued."""
    count = extensions = 0
    rows = []
    while len(stream) >= 4:
        op = stream[3]
        require(
            stream[:3] == b"\xa5\x5a\x01" and op in (0x80, 0x83, 0x85),
            "lost UART framing",
        )
        size = 40 if op == 0x80 else 24
        if len(stream) < size:
            break
        packet, stream = stream[:size], stream[size:]
        require(
            crc(packet[:-2]) == int.from_bytes(packet[-2:], "little"), "UART checksum"
        )
        if op == 0x80:
            count += 1
            seq = struct.unpack_from("<H", packet, 6)[0]
            require(seq == count and packet[5] == 0x88, "broken continuity")
            rows.append(
                [seq, packet[8], packet[9], *struct.unpack_from("<6h", packet, 12)]
            )
        elif op == 0x83:
            require(
                packet[11] in (4, 5, 2)
                and struct.unpack_from("<H", packet, 6)[0] == count,
                "bad mode",
            )
            extensions += 1
    return {"telemetry": count, "extensions": extensions, "samples": rows}


class MovingBoard(BootBoard):
    def __init__(self, directory, case):
        super().__init__(
            Image(directory), directory, case.initial_deg, 1 << 27, 3495, None
        )
        self.case = case
        self.plant = Plant(case)
        self.mpu.packet_at = self.sample_pose
        self.rows = []
        self.packet_times = []
        self.sample_ages = []
        self.consumed = 0

    def sample_pose(self, cycles):
        ms = (cycles - self.epoch) * 1000 / CPU_HZ if self.epoch is not None else 0.0
        self.packet_times.append(ms)
        theta, omega = self.plant.state_at(ms - self.case.sensor_delay_ms)
        packet = bytearray(
            fifo(math.degrees(theta), rate=max(-1900, min(1900, math.degrees(omega))))
        )
        # Project gravity; the model does not synthesize accelerometer noise.
        struct.pack_into(
            ">3h",
            packet,
            16,
            0,
            round(-16384 * math.sin(theta)),
            round(16384 * math.cos(theta)),
        )
        return bytes(packet)

    def _enter(self, number, *, first=False):
        if number == 15:
            # Integrate the preceding millisecond with the latest latched
            # compares. Write the real 16-bit timer inputs before SysTick.
            now = self.ticks
            p = self.plant
            if now == self.case.hold_ms + self.case.impulse_at_ms:
                p.w += math.radians(self.case.impulse_dps)
                p.history[-1] = (now, p.theta, p.w)
            state = self.state()
            pins = state["direction"]
            m1 = duty(self.active[0], pins, 1 << 12, 1 << 13)
            m2 = duty(self.active[1], pins, 1 << 15, 1 << 14)
            if not now % 5:
                # Age from modeled FIFO generation to observed 5 ms motor
                # update. Includes transport & scheduling but not sensor lag.
                n = self.mpu.read_packets
                if n and n != self.consumed:
                    self.sample_ages.append(now - self.packet_times[n - 1])
                    self.consumed = n
                self.rows.append(
                    [now, math.degrees(p.theta), math.degrees(p.w), p.x, p.v, m1, m2]
                )
            p.integrate(now, 1, (m1, m2))
            a, b = p.encoders()
            self.put(TIM3 + CNT, a & 0xFFFF)
            self.put(TIM4 + CNT, b & 0xFFFF)
        super()._enter(number, first=first)

    def run(self):
        end = self.case.hold_ms + self.case.duration_ms
        self.execute(end)
        require(
            [s["tick"] for s in self.motor_samples] == list(range(0, end + 1, 5)),
            "missed motor period",
        )
        require(
            all(s["accepted"] for s in self.motor_samples) and not self.tripped(),
            "actuator deadline",
        )
        radio = check_uart(self.bluetooth)
        require(
            radio["telemetry"] >= end // 100 and radio["extensions"] > 0,
            "insufficient UART",
        )
        recent = self.rows[-100:]
        rms = lambda k: math.sqrt(sum(r[k] ** 2 for r in recent) / len(recent))
        return {
            "case": asdict(self.case),
            "arrival_ages_ms": [round(a, 3) for a in self.sample_ages[1:]],
            "factory_sha256": self.image.sha,
            "updates": len(self.motor_samples),
            "uart": radio,
            "dmp_packets": self.mpu.read_packets,
            "watchdog_feeds": len(self.watchdog_feeds) - 1,
            "max_abs_degrees": max(abs(r[1]) for r in self.rows),
            "max_abs_m": max(abs(r[3]) for r in self.rows),
            "rms_degrees_last_500ms": rms(1),
            "rms_speed_last_500ms": rms(4),
            "rms_pwm_last_500ms": rms(5),
            "columns": [
                "ms",
                "angle_deg",
                "angular_rate_dps",
                "x_m",
                "v_mps",
                "m1",
                "m2",
            ],
            "trace": [[round(v, 6) for v in row] for row in self.rows],
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image-dir",
        type=Path,
        default=ROOT / "target/firmware/stm32-yb-bst01/balance/hardware/direct",
    )
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--case", action="append")
    args = parser.parse_args()
    base = Case("nominal", duration_ms=1500, impulse_at_ms=600)
    scenarios = [
        base,
        replace(base, name="held", hold_ms=500),
        replace(base, name="rolling", duration_ms=3000, hold_ms=500, hold_wheels=False),
        replace(base, name="reverse", initial_deg=-1.0, impulse_dps=-20),
        replace(base, name="low_duty_brake", brake_factor=1.0),
    ]
    if args.case:
        scenarios = [c for c in scenarios if c.name in args.case]
        require({c.name for c in scenarios} == set(args.case), "unknown scenario")
    out = {
        "scope": "Production ARM reset to real PWM registers and UART TX, modeled time, DMP and plant. No hardware.",
        "results": [],
    }
    for case in scenarios:
        report = MovingBoard(args.image_dir, case).run()
        out["results"].append(report)
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(out, separators=(",", ":")) + "\n")
        print(
            case.name,
            {
                k: v
                for k, v in report.items()
                if k not in ("trace", "uart", "case", "columns", "arrival_ages_ms")
            },
            flush=True,
        )
        require(
            all(r[1:3] == [2, 0] for r in report["uart"]["samples"]),
            "firmware stopped balancing",
        )
        angle_limit, travel_limit, speed_limit = (
            (22.0, 1.30, 0.18) if case.name == "rolling" else (5.0, 0.10, 0.03)
        )
        require(
            report["max_abs_degrees"] < angle_limit
            and report["max_abs_m"] < travel_limit
            and report["rms_degrees_last_500ms"] < 1.0
            and report["rms_speed_last_500ms"] < speed_limit,
            f"body failed to settle: {case.name} {report['max_abs_degrees']} deg",
        )


if __name__ == "__main__":
    main()
