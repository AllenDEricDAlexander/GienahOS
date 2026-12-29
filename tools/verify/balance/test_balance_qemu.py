#!/usr/bin/env python3
"""Exercise the actual thumbv7m balance task on QEMU, with no physical port.

UART0 is a deterministic record/reply stream. The IMU, wheel counts and power
are simulated. The Rust controller, packet decoder, motor mapping, Bluetooth
parser and Gienah scheduler are the production components.
"""

from __future__ import annotations

import argparse
import binascii
import hashlib
import json
import math
import os
import select
import struct
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from balance_hold import test_stationary_control as stationary_control
from balance_oracle import BalanceOracle, OracleSample, find_vendor_root
from balance_startup_trace import run_trace
from tools.build.firmware import qemu_command, verify
from tools.build.firmware_profile import load

READY = b"GIENAH_BALANCE_QEMU_READY\n"
# SHA-256 of the byte stream of canonical outputs produced by the 0327 C
# functions on the inputs below. For reproducible offline CI without the SDK.
C_OUTPUT_SHA = "377231abd60c32c26aa90a6e01b27d53d811b56526303eca2d71a20589f30a7e"


# Hash of signed PWM pairs from 0327 dmp_read_fifo → MPU6050_Pose →
# SysTick at 20 Hz command, 100 Hz sensor and 200 Hz controller rates.
FIFO_OUTPUT_SHA = "5876af2dc96ccf25f3afeaf1155d2d9fd9e11baa0fe223207bd7502dcf238f1c"


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class Guest:
    def __init__(self, image):
        plan = load("balance", qemu=True)
        verify(plan, image)
        self.command = qemu_command(plan, image)
        self.count = 0

    def __enter__(self):
        self.p = subprocess.Popen(
            self.command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        try:
            require(self.read(len(READY), 6) == READY, "no RTOS ready marker")
            self.reset()
        except BaseException:
            self.close()
            raise
        return self

    def close(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        for f in (self.p.stdout, self.p.stderr, self.p.stdin):
            f.close()

    def __exit__(self, *_):
        self.close()

    def read(self, size, timeout):
        end = time.monotonic() + timeout
        result = bytearray()
        fd = self.p.stdout.fileno()
        while len(result) < size:
            ready, _, _ = select.select([fd], [], [], max(0, end - time.monotonic()))
            require(
                ready, f"QEMU timeout at record {self.count}, got {len(result)}/{size}"
            )
            chunk = os.read(fd, size - len(result))
            if not chunk:
                raise RuntimeError(
                    "QEMU exited: " + self.p.stderr.read(500).decode(errors="replace")
                )
            result.extend(chunk)
        return bytes(result)

    def call(self, packet):
        require(len(packet) == 64, "wrong record size")
        self.count += 1
        require(self.p.stdin.write(packet) == 64, "short QEMU write")
        return self.read(64, 3)

    def reset(self, auto_bias=False, manual=False, csr=None):
        if csr is None:
            csr = 0x10000000 if manual else 0x0C000000
        faults = (1 << 28) | (1 << 29) | (1 << 30) | (1 << 31)
        expected_cold = int((csr & faults) == 0 and (csr & ((1 << 27) | (1 << 26))) != 0)
        response = self.call(struct.pack("<BBxxI56x", 0, int(auto_bias) | 2, csr))
        require(response[14] == expected_cold, "incorrect reset cause handling")
        require(response[:8] == b"YB0327Q1", "wrong replay version")
        require(
            struct.unpack_from("<HHH", response, 8) == (999, 0x21, 0x161),
            "timer wiring",
        )


def vectors():
    # Exactly representable inputs, no libm or RNG dependency in the digest.
    rows = [OracleSample(1, 0, 0, 10, -10) for _ in range(9)]
    for x in [-51, -50, -34.16, -5.23, -3.17, -1, 0, 1, 3.17, 5.23, 31.26, 50, 51]:
        rows.append(OracleSample(x, 0, 0, 0, 0, reset=True))
    for y in [-10.01, -10, 10, 10.01]:
        rows.append(OracleSample(1, y, 0, 0, 0))
    for i in range(40):
        rows.append(
            OracleSample(
                0,
                0,
                0,
                0,
                0,
                800 if i < 32 else -800,
                300 if i % 2 else -300,
                reset=(i == 0),
            )
        )
    seed = 327
    for i in range(1024):
        seed = (1664525 * seed + 1013904223) & 0xFFFFFFFF
        rows.append(
            OracleSample(
                ((seed & 0x7FF) - 1024) / 128,
                11 if i % 53 == 0 else 0,
                (seed >> 21) - 1024,
                ((seed >> 10) & 31) - 16,
                ((seed >> 5) & 31) - 16,
                (0, -800, 0, 800)[(i // 40) % 4],
                ((i // 20) % 3 - 1) * 300,
                reset=(i == 0),
                reset_pid=(i == 512),
            )
        )
    return rows


def reference_bytes(step):
    # The C routine leaves direction bits driven on a zero compare. The
    # electrical duty is zero; this BSP explicitly de-energizes that bridge.
    pins = step.pb12_15 & ((0x3000 if step.ccr4 else 0) | (0xC000 if step.ccr3 else 0))
    return struct.pack(
        "<7f3H2h2H2B",
        step.angle_out,
        step.speed_out_used,
        step.speed_out_next,
        step.filtered_speed,
        step.position,
        step.left_out,
        step.right_out,
        step.ccr3,
        step.ccr4,
        pins,
        step.m1_signed_permille,
        step.m2_signed_permille,
        min(step.ccr3, 1000),
        min(step.ccr4, 1000),
        step.speed_updated,
        step.stopflag,
    )


def reference(rows, require_vendor):
    try:
        root = find_vendor_root()
    except FileNotFoundError:
        if require_vendor or os.environ.get("GIENAH_BALANCE_VENDOR_ROOT"):
            raise
        return None
    c = BalanceOracle(vendor_root=root)
    expected = [reference_bytes(step) for step in c.run(rows)]
    require(len(expected) == len(rows), "missing C rows")
    digest = hashlib.sha256(b"".join(expected)).hexdigest()
    require(digest == C_OUTPUT_SHA, f"unexpected C oracle digest {digest}")
    return expected


def compare(guest, rows, expected):
    digest = hashlib.sha256()
    for i, item in enumerate(rows):
        reply = guest.call(
            struct.pack(
                "<BBxxffhhhxxfff32x",
                1,
                item.reset | (item.reset_pid << 1),
                item.roll_deg,
                item.pitch_deg,
                item.gyro_x_lsb,
                item.tim3_delta,
                item.tim4_delta,
                item.bluetooth_speed,
                item.bluetooth_direction,
                0.0,
            )
        )
        if expected is not None and reply[:44] != expected[i]:
            fmt = "<7f3H2h2H2B"
            raise AssertionError(
                f"0327 mismatch at {i} {item}:\n"
                f"C   {struct.unpack(fmt, expected[i])}\n"
                f"ARM {struct.unpack_from(fmt, reply)}"
            )
        digest.update(reply[:44])
    require(
        digest.hexdigest() == C_OUTPUT_SHA, "ARM output differs from 0327 reference"
    )
    return {
        "ticks": len(rows),
        "digest": digest.hexdigest(),
        "source": "local Keil C and golden" if expected is not None else "C golden",
    }


def crc(data):
    return binascii.crc_hqx(data, 0xFFFF)


def fifo(roll=0.0, pitch=0.0, rate=0.0):
    # Q30 in the DMP's rotated body frame. The FIFO gyro word is fed to
    # AngleControl as measured, without implicit reorientation on the host.
    a, b = math.radians(roll) / 2, math.radians(pitch) / 2
    c, s = math.cos, math.sin
    q = (c(a) * c(b), s(a) * c(b), c(a) * s(b), -s(a) * s(b))
    return struct.pack(
        ">4i6h4x",
        *(round(n * (1 << 30)) for n in q),
        0,
        0,
        16384,
        round(rate * 16.4),
        0,
        0,
    )


class Car:
    def __init__(self, guest, *, check_oscillation=False):
        self.g = guest
        guest.reset()
        self.ms = 0
        self.seq = 0
        self.token = 0
        self.state = self.fault = self.flags = 0
        self.capable = False
        self.calibration = 0
        self.gains = (1913, 210, 700, 100, 0)
        self.check_oscillation = check_oscillation
        self.damping_ms = None
        self.efforts = []
        self.mode = 0
        self.commands_sent = 0
        self.raw = [65530, 4]
        self.report = None
        self.pose = None

    def command(self, kind=1, words=(), flag=0):
        self.seq = (self.seq + 1) & 255
        payload = struct.pack(
            "<4B2BH5h",
            0xA5,
            0x5A,
            1,
            kind,
            self.seq,
            flag,
            self.token,
            *words,
            *([0] * (5 - len(words))),
        )
        return payload + struct.pack("<H", crc(payload))

    def tick(
        self,
        packet=None,
        counts=(0, 0),
        battery=11350,
        flags=0,
        cmd=None,
        heartbeat=True,
    ):
        self.raw = [(n + d) & 0xFFFF for n, d in zip(self.raw, counts)]
        if packet is None:
            flags |= 1
        if cmd is None and heartbeat and self.token and self.ms % 50 == 0:
            cmd = self.command()
        if cmd is not None:
            flags |= 16
            self.commands_sent += 1
        b = struct.pack(
            "<BBHIHH32s20s",
            2,
            flags,
            battery,
            self.ms & 0xFFFFFFFF,
            *self.raw,
            packet or b"",
            cmd or b"",
        )
        reply = self.g.call(b)
        m1, m2, c3, c4, pins = struct.unpack_from("<hhHHH", reply, 40)
        if self.check_oscillation:
            # Verify gain scheduling independently from captured bridge
            # commands. A normal crossing or one large swing cannot qualify.
            require(self.commands_sent == 0, "expected radio-free dynamics")
            if not reply[62]:
                self.efforts.clear()
            elif len(self.efforts) < 17 and abs(m1) >= 500 and m1 == m2:
                if self.efforts and self.ms - self.efforts[-1][0] > 120:
                    self.efforts.clear()
                if not self.efforts or m1 * self.efforts[-1][1] < 0:
                    self.efforts.append((self.ms, m1))
        self.indicator = bool(reply[51])
        self.ms += 5
        if packet:
            self.pose = struct.unpack_from("<ffh", reply, 52)
        if reply[:4] == b"\xa5\x5a\x01\x80":
            t = reply[:40]
            require(
                crc(t[:38]) == int.from_bytes(t[38:40], "little"), "bad telemetry CRC"
            )
            token = int.from_bytes(t[6:8], "little")
            require(token == (self.token + 1) & 65535, "missing telemetry")
            self.token = token
            self.state, self.fault, self.flags = t[8], t[9], t[35]
            self.calibration = t[34]
            self.ack = t[4]
            self.rejected = int.from_bytes(t[36:38], "little")
            require(t[5] == 0x88, f"incorrect harness 0x{t[5]:02x}")
            observed = struct.unpack_from("<5h", t, 24)
            if self.check_oscillation and observed == (1339, 147, 700, 100, 0):
                require(
                    len(self.efforts) >= 17 and self.state == 2 and not self.fault,
                    "PD reduced without eight cycles of high-amplitude oscillation",
                )
                if self.damping_ms is None:
                    self.damping_ms = self.ms - 5
            else:
                require(observed == self.gains, "gain mismatch")
        self.extra_kind = reply[50]
        if reply[50]:
            self.report = self.g.call(bytes([3]) + bytes(63))[:24]
            require(
                crc(self.report[:22]) == int.from_bytes(self.report[22:], "little"),
                "bad extra CRC",
            )
            require(self.report[3] == self.extra_kind, "extension type")
            if self.report[3] == 0x85:
                require(
                    self.state == 3
                    and self.report[4] == self.fault
                    and self.report[5] <= 24
                    and int.from_bytes(self.report[6:8], "little") == self.token,
                    "fault pairing",
                )
            if self.report[3] == 0x83:
                require(
                    self.report[11] in (2, 3, 4, 5) and self.report[10] == 0,
                    "not direct balance",
                )
                require(
                    int.from_bytes(self.report[6:8], "little") == self.token,
                    "stale capability",
                )
                self.capable = True
                self.mode = self.report[11]
        require(
            (c3, c4) == (abs(m2), abs(m1)) and max(c3, c4) <= 1000, "wrong PWM mapping"
        )
        self.active, self.fresh = bool(reply[62]), bool(reply[63])
        self.pins, self.ccr = pins, (c3, c4)
        expected = (0x2000 if m1 < 0 else 0x1000 if m1 or self.active else 0) | (
            0x4000 if m2 < 0 else 0x8000 if m2 or self.active else 0
        )
        require(pins == expected, "wrong PB12..15")
        return m1, m2

    def ready(self, roll=0.0, battery=11350):
        # Explicit manual arm cases use a warm NRST. Cold power is tested separately.
        self.g.reset(manual=True)
        for i in range(361):
            out = self.tick(fifo(roll) if not i % 2 else None, battery=battery)
            require(out == (0, 0), "movement at boot")
        require(self.state == 1 and self.capable, "failed to lock after calibration")
        return self

    def arm(self):
        require(self.flags & 1, "no arm permission")
        return self.tick(fifo(), cmd=self.command(2, flag=0xA5))


def integration(g):
    car = Car(g).ready(battery=3560)
    require(not (car.flags & 3), "USB gave permission")
    require(
        car.tick(fifo(1), cmd=car.command(2, flag=0xA5), battery=3560) == (0, 0),
        "USB enabled",
    )
    car = Car(g).ready(roll=-31.26)
    require(not car.flags & 1, "fallen arm permit")
    for cmd in (car.command(2, flag=0xA5), car.command(11, [2], 0x96)):
        require(
            car.tick(fifo(-31.26), cmd=cmd) == (0, 0),
            "old rise or arm moved fallen car",
        )
    car = Car(g).ready()
    require(car.arm() == (0, 0), "zero at enable")
    require(car.tick(fifo(1)) == (191, 191), "forward lean")
    require(car.tick(None) == (191, 191), "10 ms DMP hold")
    require(car.tick(fifo(-1)) == (-191, -191), "rear lean")
    require(car.tick(fifo(0, 0, 100)) == (344, 344), "gyro scale")
    require(
        car.tick(fifo(), cmd=car.command(1, (0, 1000))) == (-300, 300), "turn polarity"
    )
    require(car.tick(fifo(1), cmd=car.command(4)) == (0, 0), "E-stop delayed")
    tests = ["USB", "no automatic recovery", "signed PWM", "DMP hold", "turn", "E-stop"]
    for name, kw in [
        ("pitch", {"packet": fifo(1, 11)}),
        ("fall", {"packet": fifo(51)}),
        ("corrupt quaternion", {"packet": bytes(32)}),
        ("supply", {"packet": fifo(1), "battery": 6000}),
        ("IMU", {"packet": fifo(1), "flags": 2}),
        ("timing", {"packet": fifo(1), "flags": 4}),
        ("serial", {"packet": fifo(1), "flags": 8}),
    ]:
        car = Car(g).ready()
        car.arm()
        require(car.tick(fifo(1)) == (191, 191), "fault setup")
        require(car.tick(**kw) == (0, 0), name)
        for _ in range(22):
            require(car.tick(fifo(1)) == (0, 0), "latched " + name)
        require(car.state == 3 and car.fault, "missing fault " + name)
        tests.append(name)
    car = Car(g).ready()
    car.arm()
    car.tick(fifo(1))
    for age in range(5, 40, 5):
        require(car.tick(None) == (191, 191), f"hold at {age}")
    require(car.tick(None) == (0, 0), "stale packet did not fail closed")
    tests.append("FIFO deadline")
    return tests


def async_sensor_cases(g):
    """Producer timestamps are independent of control tick delivery."""

    def publish(at, payload):
        reply = g.call(struct.pack("<B3xI4x32s20x", 4, at & 0xFFFFFFFF, payload))
        return reply[0] == 1

    for start in (100, 0xFFFFFFF8):
        car = Car(g)
        car.ms = start
        require(publish(start - 4, fifo(-0.5)), "first independent packet")
        require(publish(start - 2, fifo(1)), "latest independent packet")
        require(
            car.tick(heartbeat=False) == (191, 191) and car.fresh, "oldest FIFO won"
        )
        require(
            car.tick(heartbeat=False) == (191, 191) and not car.fresh, "re-dated packet"
        )
        require(publish(start + 9, fifo(-1)), "second independent packet")
        require(
            car.tick(heartbeat=False) == (-191, -191) and car.fresh,
            "late producer missed",
        )
        for _ in range(7):
            require(
                car.tick(heartbeat=False) == (-191, -191) and not car.fresh,
                "packet reuse",
            )
        require(
            car.tick(heartbeat=False) == (0, 0) and not car.active,
            "stale packet reached motor",
        )
        for _ in range(16):
            require(car.tick(fifo(1), heartbeat=False) == (0, 0), "late FIFO re-armed")
        require(car.fault == 1, "missing producer timeout")
    car = Car(g)
    car.ms = 40
    require(publish(0, fifo(1)), "timestamp zero invalid")
    require(
        car.tick(heartbeat=False) == (0, 0) and car.fault == 1,
        "stale at first consumption",
    )
    car = Car(g)
    require(
        publish(0, fifo(1)) and not publish(0, bytes(32)), "corrupt FIFO acceptance"
    )
    require(
        car.tick(heartbeat=False) == (0, 0) and car.fault == 1,
        "invalidated frame applied",
    )
    return [
        "latest producer sample",
        "fresh once",
        "age from acquisition",
        "u32 wrap",
        "corrupt FIFO",
        "stale boot",
        "latched stream loss",
    ]


def pickup_cases(g):
    """Actual task with no scripted enable, matching official 0327 immediate re-entry."""
    car = Car(g)
    require(car.tick(fifo(1), heartbeat=False) == (191, 191), "initial correction")
    for n in range(4):
        sign = 1 if n % 2 == 0 else -1
        for i in range(60):
            p = fifo(sign * 51) if n < 2 else fifo(0, sign * 11)
            require(
                car.tick(p if i % 2 == 0 else None, heartbeat=False) == (0, 0)
                and not car.active,
                "output when down",
            )
        require((car.fault, car.mode) == (4, 5), "fault did not announce pickup")
        for i in range(40):
            out = car.tick(fifo(sign) if i % 2 == 0 else None, heartbeat=False)
            require(
                out == (sign * 191, sign * 191),
                "immediate posture recovery output",
            )
        require((car.state, car.fault, car.mode) == (2, 0, 4), "no radio-free pickup")
    require(car.commands_sent == 0, "remote needed for righting")
    for command in (3, 4):
        car = Car(g)
        car.tick(fifo(51), heartbeat=False)
        require(
            car.tick(fifo(1), cmd=car.command(command)) == (0, 0),
            "pickup beat explicit stop",
        )
        for _ in range(44):
            require(
                car.tick(fifo(1), heartbeat=False) == (0, 0),
                "pickup after explicit stop",
            )
        require(car.mode == 2 and not car.active, "no manual-only confirmation")
    return {"repeated": 4, "without_bluetooth": True, "stop_priority": [3, 4]}


def power_on_cases(g):
    """No scripted ARM or neutral heartbeat is allowed to start these cases."""
    cases = []

    def advance(
        car,
        until,
        *,
        angle=0.0,
        pitch=0.0,
        rate=0.0,
        battery=11350,
        flags=0,
        quiet=True,
    ):
        while car.ms < until:
            packet = fifo(angle, pitch, rate) if car.ms % 10 == 0 else None
            pwm = car.tick(packet, battery=battery, flags=flags, heartbeat=False)
            if quiet:
                require(pwm == (0, 0), f"unexpected startup PWM {pwm} at {car.ms - 5}")
        return car

    # main.c enables the 5 ms ISR immediately. The first DMP packet must
    # reach the actual motor outputs with no simulated command or warmup.
    car = Car(g)
    require(car.tick(fifo(1), heartbeat=False) == (191, 191), "first DMP packet")
    require(
        car.mode == 4
        and car.state == 2
        and car.indicator
        and car.calibration < 100
        and car.commands_sent == 0
        and not car.flags & 4,
        "cold power did not start the controller on tick zero",
    )
    require(car.tick(fifo(-1), heartbeat=False) == (-191, -191), "autonomous polarity")
    advance(car, 2050)
    require(
        car.state == 2 and car.fault == 0 and car.commands_sent == 0 and car.indicator,
        "requires heartbeat to stay upright",
    )
    cases.append("first DMP frame, no Bluetooth or static wait")

    for roll, pitch, expected in [
        (-31.46, 0, -1000),
        (31.46, 0, 1000),
        (-49.98, 9.98, -1000),
        (49.98, -9.98, 1000),
        (50.1, 0, 0),
        (-50.1, 0, 0),
        (-31.46, 10.1, 0),
        (31.46, -10.1, 0),
    ]:
        car = Car(g)
        g.reset(auto_bias=True)
        result = car.tick(fifo(roll, pitch), heartbeat=False)
        require(
            result == (expected, expected), f"first PWM at {roll}/{pitch}: {result}"
        )
        require(
            (car.state, car.fault) == ((2, 0) if expected else (3, 4)), "fall limits"
        )
        require(car.commands_sent == 0, "radio used at boot")
        cases.append(f"initial roll {roll} pitch {pitch}")
    for label, kw, fault in [
        ("missing first FIFO", {}, 1),
        ("corrupt first FIFO", {"packet": bytes(32)}, 1),
        ("initial timing fault", {"packet": fifo(1), "flags": 4}, 2),
    ]:
        car = Car(g)
        require(car.tick(heartbeat=False, **kw) == (0, 0), label)
        require(car.state == 3 and car.fault == fault, label)
        advance(car, 200, angle=1)
        cases.append(label)

    # A serial fault cannot strand a battery-powered vehicle with the
    # local attitude loop off. A valid STOP following the gap still wins.
    car = Car(g)
    for tick in range(121):
        angle = (1, 0, -1, 0)[(tick // 10) % 4]
        out = car.tick(
            fifo(angle) if tick % 2 == 0 else None,
            flags=8 if tick in (0, 25, 48, 81) else 0,
            heartbeat=False,
        )
        require(
            out == (191 * angle,) * 2 and car.active and car.fault == 0,
            f"autonomous UART error disrupted the controller at {tick}",
        )
    require(car.rejected == 4 and car.commands_sent == 0, "UART errors not counted")
    require(
        car.tick(fifo(1), flags=8, cmd=car.command(4)) == (0, 0) and not car.active,
        "valid emergency ignored after serial gap",
    )
    cases.append("serial errors on boot and during correction, emergency after gap")

    car = Car(g)
    car.tick(fifo(), heartbeat=False)
    for index in range(17):
        sign = 1 if index % 2 == 0 else -1
        require(
            car.tick(fifo(3 * sign), heartbeat=False) == (573 * sign,) * 2,
            "unexpected change to stock angle PD",
        )
        require(
            car.tick(None, heartbeat=False) == (573 * sign,) * 2,
            "sustained oscillation response",
        )
    require(car.tick(fifo(), heartbeat=False) == (0, 0), "fresh zero after oscillation")
    advance(car, 400)
    require(
        car.active and not car.fault,
        "lost local balance",
    )
    require(
        car.tick(fifo(0, rate=-40), heartbeat=False) == (-137, -137),
        "lost full stock gyro feedback",
    )
    require(
        car.tick(fifo(-9), heartbeat=False) == (-1000, -1000),
        "truncated motor authority",
    )
    cases.append("sustained oscillation preserves stock PD gains and full catch")

    # Battery detection happens once. Connecting a pack to a powered USB
    # board cannot convert a diagnostic boot into a later motor start.
    for label, mv in [
        ("USB then battery", 3550),
        ("ADC unavailable", 0),
        ("low battery on boot", 10199),
        ("overvoltage on boot", 13351),
    ]:
        car = Car(g)
        require(car.tick(fifo(1), battery=mv, heartbeat=False) == (0, 0), label)
        advance(car, 1800, angle=1)
        require(
            car.state == 1
            and car.mode == 2
            and car.commands_sent == 0
            and not car.indicator,
            label + " rearmed",
        )
        cases.append(label)

    # Clean NRST button press on battery starts balance just like official 0327.
    car = Car(g)
    g.reset(csr=1 << 26)
    require(car.tick(fifo(1), heartbeat=False) == (191, 191), "NRST battery start")
    require(car.state == 2 and car.mode == 4, "NRST did not start balance")
    cases.append("NRST starts on battery")

    for label, csr in [
        ("watchdog IWDG", 1 << 29),
        ("watchdog WWDG", 1 << 30),
        ("software reset", 1 << 28),
        ("low power reset", 1 << 31),
        ("unknown reset", 0),
        ("POR plus watchdog", (1 << 27) | (1 << 29)),
        ("NRST plus watchdog", (1 << 26) | (1 << 29)),
    ]:
        car = Car(g)
        g.reset(csr=csr)
        advance(car, 1850, angle=-1)
        require(
            car.state == 1 and car.mode == 2 and car.commands_sent == 0,
            label + " started the motors",
        )
        cases.append(label)
    for label, op, state, fault in [
        ("disarm wins at first tick", 3, 1, 0),
        ("emergency wins at first tick", 4, 3, 5),
    ]:
        car = Car(g)
        require(car.tick(fifo(1), cmd=car.command(op)) == (0, 0), label)
        advance(car, 1900, angle=1)
        require(
            car.state == state and car.mode == 2 and car.fault == fault,
            label + " not latched",
        )
        cases.append(label)

    car = advance(Car(g), 1900)
    require(
        car.state == 2 and car.commands_sent == 0, "no autonomous mode to take over"
    )
    # A fresh link starts at zero. A nonzero target cannot seize control
    # after a single heartbeat. Validate a real turn, then stop transmitting.
    require(car.tick(fifo(), cmd=car.command()) == (0, 0), "first after connect")
    require(car.tick(None, cmd=car.command(1, (0, -500))) == (0, 0), "premature drive")
    for i in range(60):
        require(car.tick(fifo() if not i % 2 else None) == (0, 0), "sync with neutral")
    require(
        car.tick(fifo(), cmd=car.command(1, (0, 500))) == (-150, 150), "synced steering"
    )
    for age in range(1, 81):
        pwm = car.tick(None if age % 2 else fifo(), counts=(1, 1), heartbeat=False)
        require(
            pwm == ((-150, 150) if age < 60 else (0, 0)), f"autonomous loss at {age}"
        )
    require(
        car.state == 2 and car.mode == 4 and not car.flags & 4,
        "radio loss dropped balance",
    )
    require(
        car.tick(fifo(-1), cmd=car.command(1, (0, 1000))) == (-191, -191),
        "stale takeover",
    )
    require(car.tick(fifo(), cmd=car.command(3)) == (0, 0), "manual disarm")
    advance(car, 4200, angle=-1)
    require(
        car.state == 1 and car.mode == 2 and car.fault == 0, "restarted after disarm"
    )
    cases.append("attach, zero sync, steer, disconnect, keep balance, stop")

    for label, kw, code in [
        ("IMU lost", {"flags": 2}, 1),
        ("bad scheduler tick", {"flags": 4}, 2),
        ("power fails", {"battery": 6000}, 3),
        ("fell forward", {"packet": fifo(51)}, 4),
        ("sideways fault", {"packet": fifo(0, 12)}, 4),
    ]:
        car = advance(Car(g), 1800)
        require(
            car.tick(fifo(0.8), heartbeat=False) == (153, 153), "correction missing"
        )
        require(car.tick(heartbeat=False, **kw) == (0, 0), label)
        if code == 4:
            advance(car, 2100, angle=51)
            require((car.state, car.mode, car.fault) == (3, 5, 4), label + " pickup")
            advance(car, 2400, angle=1, quiet=False)
            require(
                (car.mode, car.state, car.fault) == (4, 2, 0)
                and car.tick(fifo(1), heartbeat=False) == (191, 191),
                label + " did not recover after righting",
            )
        else:
            advance(car, 2400, angle=1)
            require(
                car.mode == 2 and car.state == 3 and car.fault == code,
                label + " restarted",
            )
        cases.append("automatic: " + label)
    return cases


def cold_start_parity(g, vendor):
    """Replay the same synthetic movement through the production board and C.
    The falling/returning attitude is an input, not evidence of physical lift.
    Accel is chip-frame. Vendor orientation reverses x/y, so y=-sin(roll).
    """
    angles = (
        -31.46,
        -30.8,
        -29.4,
        -27.6,
        -25.7,
        -23.4,
        -20.9,
        -18.2,
        -15.4,
        -12.6,
        -10.0,
        -7.7,
        -5.5,
        -3.8,
        -2.4,
        -1.2,
        -0.4,
        0.0,
        0.2,
        0.15,
        0.1,
        0.05,
        0.0,
        0.0,
    )
    results = []
    for sign in (1, -1):
        packets = []
        for j, a in enumerate(angles):
            rate = (a - angles[j - 1]) * 100 if j else 0.0
            f = bytearray(fifo(a * sign, rate=rate * sign))
            theta = math.radians(a * sign)
            struct.pack_into(
                ">hhh",
                f,
                16,
                0,
                round(-16384 * math.sin(theta)),
                round(16384 * math.cos(theta)),
            )
            packets.append(bytes(f))
        car = Car(g)
        g.reset(auto_bias=True)
        outputs = []
        deltas = []
        for i in range(2 * len(angles)):
            d = 0 if i == 0 or i >= 20 else -sign * 2
            deltas.append((d, -d))
            outputs.append(
                car.tick(
                    packets[i // 2] if not i % 2 else None,
                    (d, -d),
                    battery=11300,
                    heartbeat=False,
                )
            )
            require(
                car.state == 2 and car.fault == 0, f"cutoff during correction at {i}"
            )
        require(
            car.commands_sent == 0 and car.mode == 4, "cold correction used a command"
        )
        require(
            outputs[0] == (-1000 * sign,) * 2 and outputs[8] == outputs[0],
            "cut before first PI output",
        )
        require(
            any(0 < abs(m1) < 1000 for m1, _ in outputs[9:]), "never left saturation"
        )
        if vendor:
            from balance_oracle import reference_poses

            poses = reference_poses(packets)
            samples = [
                OracleSample(*poses[i // 2], *delta) for i, delta in enumerate(deltas)
            ]
            original = BalanceOracle().run(samples)
            expected = [(x.m1_signed_permille, x.m2_signed_permille) for x in original]
            require(len(expected) == len(outputs), "C response size")
            for i, (control, arm) in enumerate(zip(expected, outputs)):
                require(
                    control == arm, f"C vs ARM at cold tick {i}: {control} vs {arm}"
                )
        results.append(
            {
                "initial_deg": sign * angles[0],
                "first_pwm": outputs[0],
                "first_speed_correction_pwm": outputs[8],
                "ticks": len(outputs),
                "bluetooth_commands": car.commands_sent,
                "c_compared": vendor,
                "synthetic_trajectory": True,
                "output_pwm": outputs,
            }
        )
    return results


def closed_loop(
    g,
    initial,
    length=0.12,
    power=25.0,
    *,
    motor_sign=1,
    encoder_sign=1,
    gyro_sign=1,
    impulse=0.0,
):
    """Wheel torque + planar inverted pendulum. This is a feedback sign
    regression, not a fitted model of the floor, wheel slip, battery or IMU.
    The guest alone computes PWM, after actual DMP decode and wire handling.
    """
    car = Car(g)
    dt = 0.005
    theta = math.radians(initial)
    x = v = omega = 0.0
    edges = 0
    history = []
    for i in range(700):
        measured = round(x * 1320 / (math.tau * 0.034))
        delta = encoder_sign * (measured - edges)
        edges = measured
        frame = (
            fifo(math.degrees(theta), rate=gyro_sign * math.degrees(omega))
            if i % 2 == 0
            else None
        )
        m1, m2 = car.tick(frame, (delta, -delta), heartbeat=False)
        if i == 0:
            require(
                car.mode == 4 and car.state == 2 and m1 * initial > 0,
                "missed autonomous capture",
            )
        require(m1 == m2, "differential PWM on a symmetric disturbance")
        if car.fault or abs(theta) > math.radians(65):
            if abs(theta) > math.radians(65) and not car.fault:
                for j in range(1, 20):
                    held = (
                        fifo(math.degrees(theta), 0.0, gyro_sign * math.degrees(omega))
                        if (i + j) % 2 == 0
                        else None
                    )
                    require(
                        car.tick(held, (0, 0), heartbeat=False) == (0, 0),
                        "motor still energized past fall gate",
                    )
                    if car.fault:
                        break
            break
        drive = motor_sign * (m1 + m2) / 2000.0
        acceleration = max(-8.0, min(8.0, (drive - v / 1.14) * power))
        omega += (9.81 * math.sin(theta) - acceleration * math.cos(theta)) * dt / length
        if i == 300:
            omega += math.radians(impulse)
        theta += omega * dt
        v += acceleration * dt
        x += v * dt
        history.append((abs(math.degrees(theta)), abs(v), abs(x), abs(m1)))
    require(car.commands_sent == 0, "closed loop received a Bluetooth command")
    peak = tuple(max(column) for column in zip(*history))
    last = tuple(max(column) for column in zip(*history[-100:]))
    result = {
        "initial_deg": initial,
        "bluetooth_commands": car.commands_sent,
        "pendulum_m": length,
        "acceleration_scale": power,
        "motor_sign": motor_sign,
        "encoder_sign": encoder_sign,
        "gyro_sign": gyro_sign,
        "impulse_dps": impulse,
        "ticks": len(history),
        "fault": car.fault,
        "peak_angle_deg": round(max(abs(initial), peak[0]), 5),
        "peak_pwm": peak[3],
        "final_500ms_max_angle_deg": round(last[0], 5),
        "final_500ms_max_speed_mps": round(last[1], 5),
    }
    if (motor_sign, encoder_sign, gyro_sign) == (1, 1, 1):
        require(
            len(history) == 700 and car.state == 2 and not car.fault,
            f"plant stopped {result}",
        )
        require(
            last[0] < 0.1 and last[1] < 0.01 and peak[2] < 0.05,
            f"did not settle: {result}",
        )
        require(not car.flags & 4, "unexpected heartbeat during standalone test")
    else:
        # A false pass here means the test cannot expose the sign error.
        require(
            peak[0] > 5 and (car.fault == 4 or peak[2] > 0.2),
            f"polarity fault: {result}",
        )
    return result


def feedback_signs(g):
    good = [closed_loop(g, a, impulse=5.0) for a in (1.0, -1.0, 2.0, -2.0)]
    good.extend(
        closed_loop(g, 1.0, **kw)
        for kw in (
            {"length": 0.08},
            {"length": 0.16},
            {"power": 15.0},
            {"power": 40.0},
            {"power": 60.0},
        )
    )
    negative = [
        closed_loop(g, 1.0, **kw)
        for kw in (
            {"motor_sign": -1},
            {"encoder_sign": -1},
            {"motor_sign": -1, "encoder_sign": -1},
            {"gyro_sign": -1},
        )
    ]
    return {
        "settled": good,
        "fault_injections": negative,
        "scope": "Synthetic planar dynamics and 100Hz FIFO, not a physical acceptance test",
    }


def startup_and_faults(g):
    cases = []
    car = Car(g)
    g.reset(auto_bias=True, manual=True)
    # Start the auto-calibration timer just before u32 rollover. A movement
    # restarts it. A held frame at the 9 s boundary must not qualify early.
    car.ms = ((1 << 32) - 1000) // 50 * 50
    for i in range(2001):
        frame = fifo(rate=12.0 if i == 100 else 0.0) if i % 2 == 0 else None
        require(car.tick(frame) == (0, 0), "output during automatic gyro settling")
        if i < 1902:
            require(car.state == 0 and not car.flags & 3, "early DMP calibration")
    require(car.state == 1 and car.flags & 1, "automatic calibration never completed")
    cases += [
        "automatic bias timeout",
        "motion restarts calibration",
        "32-bit time wrap",
    ]
    car = Car(g).ready()
    car.arm()
    for _ in range(40):
        result = car.tick(fifo(6.0), (1, -1))
        require(result == (1000, 1000) and car.fault == 0, "sustained catch stayed active")
    cases.append("sustained full duty catch")
    car = Car(g).ready()
    car.arm()
    for _ in range(60):
        result = car.tick(fifo(1.0), (0, -1))
        require(result != (0, 0) and car.fault == 0, "single encoder stayed active")
    cases.append("one encoder silent continues balancing")
    car = Car(g).ready()
    car.arm()
    for _ in range(16):
        require(
            car.tick(fifo(), cmd=car.command(1, (0, 500))) == (-150, 150),
            "turn not active",
        )
    # Preserve balancing authority on link loss, cancel steering immediately
    # at 300 ms. A disconnected client cannot restart nonzero motion.
    for age in range(1, 66):
        result = car.tick(fifo(), (1, 1), heartbeat=False)
        require(result == ((-150, 150) if age < 60 else (0, 0)), f"link timeout {age}")
    require(car.state == 4 and car.fault == 0, "not in link-lost balance")
    require(
        car.tick(fifo(1), cmd=car.command(1, (1000, -1000))) == (191, 191),
        "stale drive",
    )
    require(car.tick(fifo(), cmd=car.command(3)) == (0, 0), "lost-link disarm failed")
    cases.append("Bluetooth timeout cancels steering")
    return cases


def integrated_parity(g, vendor):
    # End-to-end. Feed only raw quaternions/gyro, raw wrapping 16-bit
    # TIM3/TIM4 counters and real command frames. Include the arm tick.
    car = Car(g).ready()
    received = [car.arm()]
    packets = [fifo()]
    rows = [OracleSample(0, 0, 0, 0, 0)]
    decoded = [car.pose]
    speed = turn = 0
    wraps = [0, 0]
    for i in range(1, 385):
        if i % 2:
            raw = fifo(
                0.9 * math.sin(i / 23.0), 2 * math.sin(i / 19.0), 8 * math.cos(i / 29.0)
            )
            packets.append(raw)
        else:
            raw = None
        # Different wheel speeds, reversals and counter wraps in both axes.
        a = ((3 * i + 1) % 11) - 5
        b = 6 - ((7 * i + 3) % 13)
        for j, delta in enumerate((a, b)):
            wraps[j] += int(not 0 <= car.raw[j] + delta <= 65535)
        # The real Mac sends one 20-byte frame at 20 Hz over 9600 baud.
        cmd = None
        if i % 10 == 0:
            speed = (0, 250, -250, 0)[(i // 40) % 4]
            turn = (0, 200, -200)[(i // 30) % 3]
            cmd = car.command(1, (speed, turn))
        received.append(car.tick(raw, (a, b), cmd=cmd, heartbeat=False))
        if raw:
            decoded.append(car.pose)
        rows.append(OracleSample(*car.pose, a, b, speed * 0.8, turn * 0.3))
        require(car.state in (1, 2) and not car.fault, f"unexpected trip at {i}")
    require(min(wraps) > 0, "both raw timer counters must wrap")
    result = {
        "ticks": len(received),
        "fresh_packets": len(packets),
        "counter_wraps": wraps,
    }
    if vendor:
        from balance_oracle import reference_poses

        official = reference_poses(packets)
        require(len(official) == len(decoded), "pose oracle length")
        worst = 0.0
        for i, (ref, arm) in enumerate(zip(official, decoded)):
            worst = max(worst, abs(ref[0] - arm[0]), abs(ref[1] - arm[1]))
            require(
                worst < 0.00002 and ref[2] == arm[2],
                f"pose mismatch at {i}: {ref}, {arm}",
            )
        # Independent DMP C outputs, not ARM angles, drive the C motor oracle.
        import dataclasses

        for j, step in enumerate(rows):
            roll, pitch, gx = official[(j + 1) // 2]
            rows[j] = dataclasses.replace(
                step, roll_deg=roll, pitch_deg=pitch, gyro_x_lsb=gx
            )
        ref = BalanceOracle().run(rows)
        require(len(ref) == len(received), "short end-to-end oracle response")
        for i, (step, pwm) in enumerate(zip(ref, received)):
            c = (step.m1_signed_permille, step.m2_signed_permille)
            require(
                c == pwm,
                f"integrated C vs ARM mismatch at tick {i}, {c} vs {pwm}: {rows[i]}",
            )
        result.update(
            max_angle_error_deg=worst,
            reference="original C FIFO, pose, SysTick and motor functions",
        )
    digest = hashlib.sha256(
        b"".join(struct.pack("<hh", *p) for p in received)
    ).hexdigest()
    require(digest == FIFO_OUTPUT_SHA, f"integrated 0327 PWM digest mismatch {digest}")
    result["pwm_digest"] = digest
    require(car.tick(fifo(), cmd=car.command(3)) == (0, 0), "disarm")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--require-vendor", action="store_true")
    parser.add_argument("--report", type=Path)
    a = parser.parse_args()
    rows = vectors()
    expected = reference(rows, a.require_vendor)
    with Guest(a.image.resolve()) as guest:
        parity = compare(guest, rows, expected)
        print("PASS 0327 C comparison", parity, flush=True)
        fresh = async_sensor_cases(guest)
        pickup = pickup_cases(guest)
        print(
            "PASS asynchronous producer and physical righting",
            fresh,
            pickup,
            flush=True,
        )
        cases = integration(guest) + startup_and_faults(guest)
        print("PASS integrated controller:", ", ".join(cases), flush=True)
        auto = power_on_cases(guest)
        print("PASS automatic boot:", ", ".join(auto), flush=True)
        cold = cold_start_parity(guest, expected is not None)
        print(
            "PASS cold-start FIFO to PWM:",
            sum(r["ticks"] for r in cold),
            "ticks",
            flush=True,
        )
        trace = run_trace(guest, vendor=expected is not None)
        print("PASS startup replay:", trace, flush=True)
        integrated = integrated_parity(guest, expected is not None)
        print("PASS DMP to PWM:", integrated, flush=True)
        feedback = feedback_signs(guest)
        print(
            f"PASS closed loop: {len(feedback['settled'])} settled, {len(feedback['fault_injections'])} inverted sign cases detected",
            flush=True,
        )
        hold = stationary_control(guest, expected is not None)
        print(
            "PASS zero crossings, 480 ms history, position hold",
            hold["stationary"],
            flush=True,
        )
        report = {
            "hold": hold,
            "machine": "lm3s6965evb",
            "cpu": "cortex-m3",
            "image_sha256": hashlib.sha256(a.image.read_bytes()).hexdigest(),
            "control": parity,
            "integration": cases,
            "pickup": pickup,
            "producer": fresh,
            "automatic": auto,
            "startup_trace": trace,
            "cold_start_pwm": cold,
            "dmp_to_pwm": integrated,
            "feedback": feedback,
            "exchanges": guest.count,
        }
        report_path = a.report or a.image.parent / "qemu-report.json"
        report_path.write_text(json.dumps(report, indent=2) + "\n")
        print(f"[ok] balance QEMU RTOS task: {guest.count} exchanges", flush=True)


if __name__ == "__main__":
    main()
