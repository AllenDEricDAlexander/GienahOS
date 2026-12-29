#!/usr/bin/env python3
"""Run a production Swift protocol peer against the GienahOS 0327 QEMU image."""

import argparse
import base64
import hashlib
import json
import select
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)
from test_balance_qemu import Guest, fifo, require

IMAGE = ROOT / "target/firmware/stm32-yb-bst01/balance/qemu/direct/firmware.elf"
SWIFT = ROOT / "server/balance/macos/Sources/Balance"


class SwiftPeer:
    def __init__(self, executable):
        self.process = subprocess.Popen(
            [str(executable)], stdin=subprocess.PIPE, stdout=subprocess.PIPE
        )
        self.status = {}

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        self.process.stdin.close()
        try:
            code = self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise
        finally:
            self.process.stdout.close()
        if kind is None:
            require(code == 0, f"Swift peer exited {code}")

    def call(self, action, now, frames=b""):
        payload = {
            "action": action,
            "nowMS": now,
            "frames": base64.b64encode(frames).decode("ascii"),
        }
        self.process.stdin.write(json.dumps(payload).encode() + b"\n")
        self.process.stdin.flush()
        readable, _, _ = select.select([self.process.stdout], [], [], 3)
        require(readable, f"Swift timed out during {action}")
        line = self.process.stdout.readline()
        require(line, f"Swift exited during {action}")
        self.status = json.loads(line)
        command = base64.b64decode(self.status["command"])
        require(len(command) in (0, 20), "Unexpected Swift command length")
        return command


class VirtualCar:
    """Only the 64-byte QEMU envelopes; Swift owns the inner radio protocol."""

    def __init__(self, guest, peer, manual=True, connected=True):
        self.guest, self.peer = guest, peer
        guest.reset(manual=manual)
        peer.call("reset", 0)
        self.connected = connected
        self.ms = 0
        self.raw = [65530, 4]
        self.side_count = 0
        self.telemetry_count = 0

    def tick(
        self,
        action=None,
        roll=0.0,
        pitch=0.0,
        battery=11350,
        drop_capability=False,
        counts=(0, 0),
    ):
        command = b""
        if action is not None:
            command = self.peer.call(action, self.ms)
            require(command, f"Swift refused {action}: {self.peer.status}")
        elif self.connected and self.ms % 50 == 0:
            command = self.peer.call("neutral", self.ms)
        # Replay::exchange operation 2 supplies the raw DMP FIFO, raw 16-bit
        # timer counts, battery, simulation time and opaque UART command.
        packet = fifo(roll, pitch) if self.ms % 10 == 0 else b""
        if action is not None:
            # Command-directed checks must use the exact current pose.
            packet = fifo(roll, pitch)
        flags = (0 if packet else 1) | (16 if command else 0)
        self.raw = [
            (previous + delta) & 0xFFFF for previous, delta in zip(self.raw, counts)
        ]
        reply = self.guest.call(
            struct.pack(
                "<BBHIHH32s20s", 2, flags, battery, self.ms, *self.raw, packet, command
            )
        )
        frames = b""
        if any(reply[:40]):
            frames = reply[:40]
            self.telemetry_count += 1
        if reply[50]:
            extra = self.guest.call(bytes([3]) + bytes(63))[:24]
            require(
                reply[50] in (0x83, 0x85) and extra[3] == reply[50],
                "Unexpected side channel",
            )
            if not drop_capability:
                frames += extra
                self.side_count += 1
        if frames and self.connected:
            require(
                not self.peer.call("poll", self.ms, frames),
                "Unexpected reply to telemetry",
            )
        self.ms += 5
        m1, m2, ccr3, ccr4, pins = struct.unpack_from("<hhHHH", reply, 40)
        require((ccr3, ccr4) == (abs(m2), abs(m1)), "PWM/output mapping mismatch")
        expected = (0x2000 if m1 < 0 else 0x1000 if m1 or reply[62] else 0) | (
            0x4000 if m2 < 0 else 0x8000 if m2 or reply[62] else 0
        )
        require(pins == expected, "PB12..15 direction mismatch")
        return m1, m2

    def wait_zero(self, ms, **kwargs):
        for _ in range(ms // 5):
            require(self.tick(**kwargs) == (0, 0), "Unexpected output while idle")

    def poll(self):
        self.peer.call("poll", self.ms)
        return self.peer.status

    def ready(self):
        self.wait_zero(1805)
        status = self.poll()
        require(
            status["direct"] and status["capabilityFresh"] and status["ready"],
            f"Direct 0327 did not arm-ready: {status}",
        )
        require(
            (status["directions"], status["angleKp"], status["angleKi"])
            == (8, 1913, 0),
            "Incorrect direct configuration",
        )
        return self


def integration(guest, peer):
    car = VirtualCar(guest, peer).ready()
    # Keep ordinary telemetry and neutral commands live, but withhold the
    # matching capability frame. Swift must withhold opcode 2.
    car.wait_zero(850, drop_capability=True)
    status = car.poll()
    require(
        status["direct"] and not status["capabilityFresh"] and not status["ready"],
        "Stale capability was accepted",
    )
    require(not peer.call("arm", car.ms), "Swift emitted arm with stale capability")
    car.wait_zero(550)
    require(car.poll()["ready"], "Fresh capability did not restore arm eligibility")

    require(car.tick("configure") == (0, 0), "Config write moved motors")
    car.wait_zero(500)
    status = car.poll()
    require(
        (status["directions"], status["angleKp"], status["angleKi"]) == (8, 1800, 0),
        f"Official config did not read back: {status}",
    )
    require(status["ready"], "Configuration did not settle")
    require(car.tick("arm") == (0, 0), "Arm at zero pose produced output")
    car.wait_zero(120)
    require(car.poll()["state"] == 2, "Arm was not accepted")

    require(car.tick("turnPositive") == (-300, 300), "Positive turn polarity")
    require(car.tick("turnNegative") == (300, -300), "Negative turn polarity")
    require(car.tick("neutral") == (0, 0), "Neutral command did not clear turn")
    car.wait_zero(120)
    require(car.tick("turnPositive") == (-300, 300), "Turn before stop")
    require(car.tick("disarm") == (0, 0), "Disarm did not clear both bridges")
    car.wait_zero(600)
    status = car.poll()
    require(
        status["state"] == 1 and status["fault"] == 0 and status["ready"],
        "Disarm feedback/re-enable eligibility",
    )

    require(car.tick("arm") == (0, 0), "Re-arm generated movement")
    car.wait_zero(120)
    require(car.poll()["state"] == 2, "Re-arm failed")
    require(car.tick("turnNegative") == (300, -300), "Turn before E-stop")
    require(car.tick("emergencyStop") == (0, 0), "Emergency stop did not clear PWM")
    car.wait_zero(250)
    status = car.poll()
    require(
        status["state"] == 3 and status["fault"] == 5 and not status["ready"],
        "Emergency state missing",
    )
    require(not peer.call("arm", car.ms), "Swift emitted arm in fault state")
    print(
        f"PASS upright: {car.telemetry_count} ordinary, {car.side_count} capability reports"
    )

    for name, inputs in [("fallen", {"roll": -31.26}), ("USB-only", {"battery": 3560})]:
        car = VirtualCar(guest, peer)
        car.wait_zero(1805, **inputs)
        status = car.poll()
        require(
            status["direct"] and status["capabilityFresh"] and not status["ready"], name
        )
        require(not peer.call("arm", car.ms), f"Swift emitted arm for {name}")
        print(f"PASS {name}: arm withheld and motors remained zero")


def automatic_integration(guest, peer):
    # With no attached remote, a five-degree lean on the first valid DMP
    # packet already runs the 0327 loop, beyond the previous launch window.
    car = VirtualCar(guest, peer, manual=False, connected=False)
    initial = car.tick(roll=5.0)
    require(
        initial[0] == initial[1] and 900 <= initial[0] <= 1000,
        f"No immediate positive-lean control: {initial}",
    )
    require(car.tick() == initial, "DMP hold before neutral pose")
    car.wait_zero(200)
    car.connected = True
    car.wait_zero(120)
    status = car.poll()
    require(
        status["state"] == 2 and not status["driveReady"],
        "Unexpected initial driving permit",
    )
    require(not peer.call("arm", car.ms), "Swift tried to arm autonomous balance")
    require(
        not peer.call("turnPositive", car.ms),
        "Swift drove before neutral acknowledgement",
    )
    car.wait_zero(700)
    status = car.poll()
    require(
        status["directMode"] == 4 and status["driveReady"],
        f"No automatic takeover: {status}",
    )
    require(car.tick("turnPositive") == (-300, 300), "Turn after automatic takeover")
    # Lose the radio while moving: balancing remains available, steering
    # expires, and a new peer cannot inherit the old command.
    car.connected = False
    peer.call("reset", car.ms)
    for age in range(1, 86):
        out = car.tick(counts=(-1, -1) if age < 60 else (0, 0))
        require(
            out == ((-300, 300) if age < 60 else (0, 0)),
            f"Disconnect steering timeout at {age * 5} ms: {out}",
        )
    car.connected = True
    car.wait_zero(100)
    require(not car.poll()["driveReady"], "Reconnect inherited driving permit")
    require(
        not peer.call("turnNegative", car.ms),
        "Reconnect issued nonzero drive before sync",
    )
    car.wait_zero(700)
    status = car.poll()
    require(
        status["state"] == 2 and status["directMode"] == 4 and status["driveReady"],
        f"Autonomous balance did not re-sync: {status}",
    )
    require(car.tick("turnNegative") == (300, -300), "New steering after reconnect")
    require(car.tick("disarm") == (0, 0), "Automatic balance disarm")
    car.wait_zero(650, roll=1.0)
    status = car.poll()
    require(
        status["state"] in (0, 1)
        and status["directMode"] == 2
        and not status["driveReady"],
        f"Disarm did not cancel automatic opportunity: {status}",
    )
    # A cold-loop disarm may return to manual calibration. Completing that
    # calibration must not trigger another autonomous start.
    car.wait_zero(1805, roll=1.0)
    status = car.poll()
    require(
        status["state"] == 1 and status["directMode"] == 2 and not status["driveReady"],
        f"Calibration after disarm did not stay locked: {status}",
    )
    print(
        "PASS cold start without Mac, automatic takeover, disconnect/reconnect and disarm"
    )

    # A connected peer sees the closed-loop state in the very first ordinary
    # packet even though static progress might still be low. No arm is sent.
    car = VirtualCar(guest, peer, manual=False)
    initial = car.tick(roll=-5.0)
    require(
        initial[0] == initial[1] and -1000 <= initial[0] <= -900,
        f"No immediate negative-lean control: {initial}",
    )
    status = car.poll()
    require(
        status["token"] == 1 and status["directMode"] == 4 and status["state"] == 2,
        f"First DMP packet did not start automatic loop: {status}",
    )
    require(
        not status["ready"] and not status["driveReady"],
        "First packet granted a driving permit",
    )
    require(not peer.call("arm", car.ms), "Swift emitted unsolicited arm")
    require(not peer.call("turnPositive", car.ms), "First packet permitted steering")
    require(car.tick() == initial, "Negative lean DMP hold")
    car.wait_zero(650)
    status = car.poll()
    require(
        status["state"] == 2 and status["directMode"] == 4 and status["driveReady"],
        f"Connected automatic start failed: {status}",
    )
    require(
        car.tick("turnPositive") == (-300, 300), "Steering after connected auto start"
    )
    require(car.tick("emergencyStop") == (0, 0), "Automatic E-stop")
    car.wait_zero(650, roll=1.0)
    status = car.poll()
    require(
        status["fault"] == 5 and status["directMode"] == 2 and not status["driveReady"],
        "Automatic E-stop did not latch",
    )
    print("PASS initial automatic report, zero acknowledgement, E-stop")

    # The urgent path needs no prior heartbeat or completed calibration.
    car = VirtualCar(guest, peer, manual=False)
    require(car.tick(roll=1.0) == (191, 191), "Cold start did not control")
    status = car.poll()
    require(
        status["directMode"] == 4 and not status["driveReady"], "Unsafe first report"
    )
    require(
        car.tick("emergencyStop", roll=1.0) == (0, 0), "First-report E-stop was gated"
    )
    car.wait_zero(650, roll=1.0)
    require(
        car.poll()["fault"] == 5 and car.poll()["directMode"] == 2,
        "Cold-start E-stop did not latch",
    )
    print("PASS cold-start E-stop before any neutral handshake")

    # A complete automatic pause/resume can fit between two 100 ms
    # telemetry slots. No mode-5 packet reaches this peer. The next
    # ordinary report still MUST revoke its old driving permission.
    car = VirtualCar(guest, peer, manual=False)
    car.wait_zero(810)
    require(car.poll()["driveReady"], "No pre-fall drive session")
    car.wait_zero(10, roll=51.0)
    car.wait_zero(90)
    status = car.poll()
    require(
        (status["directMode"], status["state"], status["fault"]) == (4, 2, 0)
        and not status["driveReady"],
        "Fast pickup kept a stale driving permit",
    )
    require(
        not peer.call("turnPositive", car.ms), "Old controls survived a fast pickup"
    )
    car.wait_zero(700)
    require(car.poll()["driveReady"], "No neutral resynchronization after fast pickup")
    require(car.tick("turnPositive") == (-300, 300), "New drive failed after pickup")
    require(car.tick("disarm") == (0, 0), "Failed to turn off resynced balance")
    print(
        "PASS pickup between ordinary frames, old drive invalidation and new neutral handshake"
    )

    for action in ("disarm", "emergencyStop"):
        car = VirtualCar(guest, peer, manual=False)
        car.wait_zero(300, roll=51.0)
        require(
            car.poll()["directMode"] == 5, "Pending automatic pickup not advertised"
        )
        require(car.tick(action, roll=51.0) == (0, 0), f"{action} allowed energy")
        car.wait_zero(500, roll=1.0)
        status = car.poll()
        require(
            status["directMode"] == 2
            and not status["driveReady"]
            and status["fault"] == (5 if action == "emergencyStop" else 4),
            f"{action} did not cancel pickup",
        )

    # Official angular limits apply even on cold startup.
    for name, pose in [
        ("forward", {"roll": 51.0}),
        ("rearward", {"roll": -51.0}),
        ("sideways", {"pitch": 11.0}),
    ]:
        car = VirtualCar(guest, peer, manual=False)
        car.wait_zero(200, **pose)
        status = car.poll()
        require(not peer.call("arm", car.ms), f"Unsolicited arm past {name} tilt limit")
        if status["driveReady"]:
            require(
                car.tick("turnPositive", **pose) == (0, 0),
                f"Output past {name} tilt limit",
            )
        require(
            status["directMode"] == 5
            and status["fault"] == 4
            and not status["driveReady"],
            f"Missing {name} pickup warning",
        )
        car.wait_zero(100, **pose)
        require(car.tick(roll=1.0) == (191, 191), f"No correction after {name} pickup")
        require(car.tick() == (191, 191), "5 ms half-frame lost the last valid pose")
        car.wait_zero(100)
        status = car.poll()
        require(
            status["directMode"] == 4
            and status["fault"] == 0
            and not status["driveReady"],
            f"Driver input not reset on {name} pickup",
        )
        print(f"PASS cold-start {name} angular gate, righting and neutral resync")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image", type=Path, default=IMAGE, help="verified QEMU balance ELF"
    )
    args = parser.parse_args()
    image = args.image.resolve()
    with tempfile.TemporaryDirectory(
        prefix="direct0327-swift-", dir=ROOT / "target"
    ) as temp:
        peer_path = Path(temp) / "peer"
        subprocess.run(
            [
                "swiftc",
                str(SWIFT / "Wire.swift"),
                str(SWIFT / "BalanceStart.swift"),
                str(Path(__file__).with_name("direct0327.swift")),
                "-o",
                str(peer_path),
            ],
            check=True,
        )
        with Guest(image) as guest, SwiftPeer(peer_path) as peer:
            integration(guest, peer)
            automatic_integration(guest, peer)
            print(
                f"PASS Swift ↔ QEMU: {guest.count} exchanges, SHA-256 {hashlib.sha256(image.read_bytes()).hexdigest()}"
            )


if __name__ == "__main__":
    main()
