#!/usr/bin/env python3
"""Regression scenarios for sustained standalone YB-BST01 balance.

Each case executes the actual hardware ELF verified byte-for-byte against
factory.bin. All motor outputs below are TIM2 CCR and GPIOB direction register
observations after the production driver returns.

Examples (from the repository root):

    uv run --offline --with unicorn --with pyelftools python tools/verify/balance/stm32_balance_continuous.py \\
      --image-dir target/firmware/stm32-yb-bst01/balance/hardware/direct \\
      --report target/yb-ref-motor-review/current.json

    uv run --offline --with unicorn --with pyelftools python tools/verify/balance/stm32_balance_continuous.py \\
      --image-dir /path/to/candidate/firmware --compare-to /path/to/old/firmware \\
      --report target/yb-ref-motor-review/comparison.json --expect continuous

The "legacy" expectation reproduces the released 0327 REF failure cases.
"continuous" expects standalone correction through hold, modest unmatched
encoder feedback, and damaged UART input, while retaining high-duty stall,
saturation, undervoltage, and independent cutoff protection. The default
"record" applies only hardware/transport consistency assertions and records
the actual behavioral differences. No real devices are accessed. The
peripheral, sample, clock and IRQ models establish functional evidence only.
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
from pathlib import Path

from unicorn import UcError

# The QEMU FIFO generator and frame CRC are shared with the board emulator.
ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)
from stm32_balance_boot import CPU_HZ, UART3, BootBoard
from stm32_balance_pins import (
    CNT,
    TIM3,
    TIM4,
    Image,
    VirtualBoard,
    require,
)
from test_balance_qemu import crc, fifo

DURATION_MS = 400
CASES = (
    "pins",
    "hold",
    "stall",
    "saturated",
    "one-encoder",
    "battery",
    "zero-cross",
    "serial-error",
    "catch",
    "held-release",
)
START_ROLL = {
    "hold": 2.0,
    "stall": 4.5,
    "saturated": 7.0,
    "one-encoder": 1.0,
    "battery": 1.0,
    "zero-cross": 1.0,
    "serial-error": 1.0,
    "catch": 0.0,
    "held-release": 2.0,
}
FRAME_LEN = {0x80: 40, 0x83: 24, 0x85: 24}


def pin_case(image: Image) -> dict:
    board = VirtualBoard(image)
    board.boot()
    board.verify_boot(True)
    sequence = [
        (191, 191),
        (0, 0),
        (-191, -191),
        (0, 0),
        (191, -191),
        (-191, 191),
        (0, 0),
    ]
    for values in sequence * 10:
        board.cycles += 5 * CPU_HZ // 1000
        board._refresh_deadline()
        board.verify_output(values, balance=True)
    require(not board.tripped(), "zero/nonzero or reversal caused hard cutoff")

    # A real expiry must still disconnect and permanently latch the bridge.
    board.verify_output((191, -191), balance=True)
    board.cycles += 12 * CPU_HZ // 1000
    board._refresh_deadline()
    board.call("TIM1_UP")
    board.verify_hard_stop()
    require(not board.apply((191, 191), balance=True), "latched cutoff accepted output")
    board.verify_hard_stop()
    return {
        "case": "pins",
        "transitions_checked": len(sequence) * 10,
        "gap_ms": 5,
        "hard_cutoff_latched": board.tripped(),
        "state": board.state(),
    }


class ContinuousBoard(BootBoard):
    def __init__(self, directory: Path, image: Image, case: str) -> None:
        self.case = case
        super().__init__(image, directory, START_ROLL[case], 1 << 27, 3495, None)
        self.mpu.packet_at = self.sample_pose
        self.serial_injected = False
        self.serial_pending = False

    def sample_pose(self, cycles: int) -> bytes:
        now = (cycles - self.epoch) * 1000 / CPU_HZ if self.epoch is not None else 0.0
        if self.case == "hold":
            # Held at +2 degrees for 130 ms; modest body motion signals
            # release. No speculative dynamics or wheel motion is added.
            roll = 2.0 if now < 130 else 2.4 if now < 150 else 1.0
            return fifo(roll, rate=0 if now < 130 else 6)
        if self.case == "held-release":
            if now < 230:
                return fifo(2.0)
            if now < 260:
                return fifo(2.0, rate=-10)
            if now < 310:
                return fifo(0.0, rate=-10)
            return fifo(-1.0)
        if self.case == "catch":
            # 100 Hz DMP words from the 3.61 s impulse in alternating_large,
            # rounded as in the Rust regression. Isolate the PD path with
            # stationary encoders, repeat with opposite sign after crossing.
            points = (
                (1.953, 3816),
                (4.076, 2937),
                (5.418, 1544),
                (5.926, 198),
                (5.622, -1129),
                (4.5075, -2461),
                (2.7731, -2789),
                (0.0, -1640),
                (-1.0, 0),
            )
            for at, sign in ((30, 1), (200, -1)):
                if at <= now < at + 10 * len(points):
                    roll, gyro = points[int((now - at) // 10)]
                    return fifo(sign * roll, rate=sign * gyro / 16.4)
            return fifo()
        if self.case == "zero-cross":
            return fifo((1, 0, -1, 0)[(int(now) // 30) % 4])
        return fifo(START_ROLL[self.case])

    def _read(self, uc, access, address, size, value, data) -> None:
        super()._read(uc, access, address, size, value, data)
        if self.case != "serial-error" or not self.scheduler_ready or self.ticks < 30:
            return
        # Inject exactly one malformed received character into the already
        # scheduled real USART3 ISR, with STM32's RXNE + framing-error
        # flags. No command, radio, or physical serial port participates.
        if address == UART3 and not self.serial_injected:
            self.serial_pending = True
            self.put(address, self.get(address) | 0x22)
        elif address == UART3 + 4 and self.serial_pending:
            self.put(address, 0)
            self.serial_pending = False
            self.serial_injected = True

    def _enter(self, number: int, *, first: bool = False) -> None:
        if number == 15:
            if self.case == "one-encoder":
                # Only one count every control period. The second wheel
                # remains stationary in the measurement. This is modest
                # unmatched feedback, not an overspeed or full-duty jam.
                self.put(TIM3 + CNT, (self.ticks // 5) & 0xFFFF)
                self.put(TIM4 + CNT, 0)
            if self.case == "battery":
                # 11.35 V -> 9.776 V for 150 ms -> 11.35 V. A recoverable
                # ADC reading must not silently undo a latched supply fault.
                self.battery_raw = 3010 if 30 <= self.ticks < 180 else 3495
        super()._enter(number, first=first)


def radio_frames(stream: bytes) -> list[dict]:
    """Inspect complete actual UART3 TX frames only, leaving its queued tail."""
    frames = []
    while len(stream) >= 4:
        operation = stream[3]
        require(stream[:3] == b"\xa5\x5a\x01", "UART frame header")
        require(operation in FRAME_LEN, f"unexpected UART opcode {operation:#x}")
        length = FRAME_LEN[operation]
        if len(stream) < length:
            break
        packet, stream = stream[:length], stream[length:]
        require(crc(packet[:-2]) == int.from_bytes(packet[-2:], "little"), "UART CRC")
        if operation == 0x80:
            frames.append(
                {
                    "opcode": "0x80",
                    "seq": int.from_bytes(packet[6:8], "little"),
                    "state": packet[8],
                    "fault": packet[9],
                    "voltage_mv": int.from_bytes(packet[10:12], "little"),
                    "angle_cd": struct.unpack_from("<h", packet, 12)[0],
                    "wheel_counts": struct.unpack_from("<2h", packet, 16),
                    "requested_pwm": struct.unpack_from("<2h", packet, 20),
                }
            )
        elif operation == 0x83:
            frames.append(
                {
                    "opcode": "0x83",
                    "seq": int.from_bytes(packet[6:8], "little"),
                    "mode": packet[11],
                }
            )
        else:
            frames.append(
                {
                    "opcode": "0x85",
                    "fault": packet[4],
                    "index": packet[5],
                    "values": struct.unpack_from("<7h", packet, 8),
                }
            )
    return frames


def motor_changes(samples: list[dict]) -> list[dict]:
    return [
        sample
        for index, sample in enumerate(samples)
        if not index
        or any(
            sample[key] != samples[index - 1][key]
            for key in ("ccr3", "ccr4", "direction", "accepted")
        )
    ]


def run_case(directory: Path, image: Image, case: str) -> dict:
    if case == "pins":
        return pin_case(image)
    board = ContinuousBoard(directory, image, case)
    board.execute(DURATION_MS)
    require(
        [sample["tick"] for sample in board.motor_samples]
        == list(range(0, DURATION_MS + 1, 5)),
        "actual motor update cadence missed or duplicated a release",
    )
    require(
        all(s["accepted"] for s in board.motor_samples),
        "motor driver rejected a request",
    )
    require(not board.tripped(), "unexpected independent hardware cutoff")
    require(board.mpu.read_packets >= 3, "no continuing DMP input")
    require(len(board.watchdog_feeds) >= 4, "watchdog stopped feeding")
    if case == "serial-error":
        require(board.serial_injected, "malformed UART character was never consumed")
    frames = radio_frames(bytes(board.bluetooth))
    telemetry = [frame for frame in frames if frame["opcode"] == "0x80"]
    require(len(telemetry) >= 3, "insufficient actual UART evidence")

    return {
        "case": case,
        "duration_ms": DURATION_MS,
        "systick": board.ticks,
        "pendsv": board.switches,
        "adc_reads": board.adc_reads,
        "dmp_packets": board.mpu.read_packets,
        "watchdog_feeds": len(board.watchdog_feeds) - 1,
        "serial_error_injected": board.serial_injected,
        "trip": board.tripped(),
        "motor_changes": motor_changes(board.motor_samples),
        "motor_samples": board.motor_samples,
        "radio": frames,
        "final_state": board.state(),
        "last_telemetry": telemetry[-1],
    }


def check_expectation(result: dict, expectation: str) -> None:
    if expectation == "record" or result["case"] == "pins":
        return
    case = result["case"]
    samples = result["motor_samples"]
    changes = result["motor_changes"]
    final_fault = result["last_telemetry"]["fault"]
    final_state = result["last_telemetry"]["state"]
    if case == "catch":
        if expectation == "legacy":
            require(
                any(f.get("fault") == 7 for f in result["radio"]),
                "missing early cutoff",
            )
            return
        require(
            all(s["direction"] != 0 for s in samples), "feedback stopped during a catch"
        )
        for sign_pins in (0x6000, 0x9000):
            strong = [
                s
                for s in samples
                if s["direction"] == sign_pins
                and s["ccr3"] == s["ccr4"]
                and s["ccr3"] >= 800
            ]
            require(len(strong) >= 6, "cut short a high-power catch")
            require(
                any(
                    s["direction"] == sign_pins
                    and s["ccr3"] == s["ccr4"]
                    and 200 <= s["ccr3"] <= 400
                    for s in samples
                ),
                "lost D term at vertical",
            )
        require(final_fault == 0 and final_state == 2, "catch interrupted balance")
        return
    if case == "held-release":
        require(final_fault == 0 and final_state == 2, "held start interrupted balance")
        if expectation == "continuous":
            require(
                all(
                    s["ccr3"] == s["ccr4"]
                    and s["ccr3"] >= 280
                    and s["direction"] == 0x9000
                    for s in samples
                    if s["tick"] < 230
                ),
                "lost proportional torque while held",
            )
        require(
            any(s["direction"] == 0x9000 and s["ccr3"] >= 250 for s in changes)
            and any(s["direction"] == 0x6000 and 10 <= s["ccr3"] <= 80 for s in changes)
            and any(s["direction"] == 0x6000 and s["ccr3"] >= 130 for s in changes),
            "failed to maintain the angle loop and brake after release",
        )
        return
    if case == "zero-cross":
        require(
            final_fault == 0 and final_state == 2, "zero crossing interrupted balance"
        )
        require(
            any(s["direction"] == 0x9000 and s["ccr3"] == s["ccr4"] >= 130 for s in changes)
            and any(s["direction"] == 0x9000 and s["ccr3"] == s["ccr4"] == 0 for s in changes)
            and any(s["direction"] == 0x6000 and s["ccr3"] == s["ccr4"] >= 130 for s in changes),
            "expected forward, zero and reverse output states",
        )
        return
    if case == "battery":
        require(
            final_fault == 3 and final_state == 3,
            "undervoltage did not latch power fault",
        )
        require(
            changes[-1]["ccr3"] == changes[-1]["ccr4"] == 0, "undervoltage still drives"
        )
        return
    if expectation == "legacy":
        if case == "hold":
            require(
                any(s["tick"] == 35 and s["ccr3"] == s["ccr4"] == 40 for s in changes)
                and any(
                    s["tick"] == 140 and s["ccr3"] == s["ccr4"] == 479 for s in changes
                )
                and final_fault == 0,
                "the REF hold/release behavior was not reproduced",
            )
        else:
            expected = {
                "stall": (195, 6),
                "saturated": (75, 7),
                "one-encoder": (195, 6),
                "serial-error": (35, 8),
            }
            tick, fault = expected[case]
            require(
                final_state == 3
                and final_fault == fault
                and changes[-1]["tick"] == tick
                and changes[-1]["ccr3"] == changes[-1]["ccr4"] == 0,
                f"the REF {case} cutoff was not reproduced",
            )
        return

    # Continuous standalone operation matches official 0327 across held tilts,
    # single-encoder silence, saturation catches, and serial errors, while
    # retaining sustained battery undervoltage and hardware cutoff guards.
    if case in ("hold", "one-encoder", "serial-error", "stall", "saturated"):
        require(final_state == 2 and final_fault == 0, f"{case} ended local balance")
        require(
            all(s["ccr3"] > 40 and s["ccr4"] > 40 for s in samples),
            f"{case} clamped or stopped sustained local output",
        )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image-dir",
        type=Path,
        default=ROOT / "target/firmware/stm32-yb-bst01/balance/hardware/direct",
    )
    parser.add_argument(
        "--compare-to", type=Path, help="optional baseline firmware directory"
    )
    parser.add_argument(
        "--readback",
        type=Path,
        help="verify the candidate factory.bin at the start of a saved flash readback",
    )
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--case", action="append", choices=CASES)
    parser.add_argument(
        "--expect", choices=("record", "legacy", "continuous"), default="record"
    )
    args = parser.parse_args()

    cases = tuple(args.case) if args.case else CASES
    require(len(set(cases)) == len(cases), "duplicate case")
    directories = [("baseline", args.compare_to)] if args.compare_to else []
    directories.append(("candidate", args.image_dir))
    report = {
        "scope": (
            "Actual STM32 ARM instructions with virtual MMIO, DMP, ADC, encoders, UART "
            "and RTOS exception frames. No physical timing/WCET, actuator, or device access."
        ),
        "expectation": args.expect,
        "runs": [],
    }
    args.report.parent.mkdir(parents=True, exist_ok=True)

    def save() -> None:
        args.report.write_text(json.dumps(report, indent=2) + "\n")

    errors = []
    for role, directory in directories:
        image = Image(directory)
        if role == "candidate" and args.readback:
            require(
                args.readback.read_bytes()[: len(image.binary)] == image.binary,
                "factory.bin differs from saved flash readback",
            )
        run = {
            "role": role,
            "directory": str(directory),
            "sha256": image.sha,
            "elf_sha256": image.elf_sha,
            "results": [],
        }
        report["runs"].append(run)
        for case in cases:
            try:
                result = run_case(directory, image, case)
            except (
                AssertionError,
                RuntimeError,
                UcError,
                ValueError,
                OSError,
                struct.error,
            ) as error:
                result = {"case": case, "execution_error": str(error)}
                errors.append(f"{role}/{case}: {error}")
            else:
                expectation = args.expect if role == "candidate" else "record"
                try:
                    check_expectation(result, expectation)
                except AssertionError as error:
                    result["expectation_error"] = str(error)
                    errors.append(f"{role}/{case}: {error}")
            run["results"].append(result)
            save()
            print(
                role,
                image.sha[:12],
                case,
                {
                    key: value
                    for key, value in result.items()
                    if key
                    in (
                        "motor_changes",
                        "last_telemetry",
                        "execution_error",
                        "expectation_error",
                        "hard_cutoff_latched",
                    )
                },
                flush=True,
            )

    report["errors"] = errors
    save()
    require(not errors, f"{len(errors)} failed cases; see {args.report}")


if __name__ == "__main__":
    main()
