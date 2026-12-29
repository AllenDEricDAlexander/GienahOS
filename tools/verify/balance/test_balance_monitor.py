#!/usr/bin/env python3
"""Build and exercise the standalone monitor using offline frame streams only."""

import csv
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)
WORK = ROOT / "target" / "yb-continuous-monitor"
SWIFT = ROOT / "server" / "balance" / "macos" / "Sources" / "Balance"


def crc16(payload):
    crc = 0xFFFF
    for byte in payload:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ (0x1021 if crc & 0x8000 else 0)) & 0xFFFF
    return struct.pack("<H", crc)


def framed(payload):
    return bytes(payload) + crc16(payload)


def telemetry(token, state=2, fault=0):
    data = bytearray(38)
    data[:6] = bytes([0xA5, 0x5A, 1, 0x80, 8, 0x88])
    struct.pack_into(
        "<HBBH6h5hBBH",
        data,
        6,
        token,
        state,
        fault,
        11500,
        -120,
        -35,
        3,
        -4,
        0,
        0,
        1913,
        210,
        700,
        100,
        0,
        100,
        0x20,
        0,
    )
    return framed(data)


def marker(token, mode):
    data = bytearray(22)
    data[:4] = bytes([0xA5, 0x5A, 1, 0x83])
    struct.pack_into("<H", data, 6, token)
    data[11] = mode
    return framed(data)


def fault_sample(token, fault, index):
    data = bytearray(22)
    data[:6] = bytes([0xA5, 0x5A, 1, 0x85, fault, index])
    struct.pack_into("<H7h", data, 6, token, -5100, 120, -100, 2, -3, 1000, -1000)
    return framed(data)


def rows(path):
    with path.open(newline="") as stream:
        return list(csv.DictReader(stream))


def run(exe, *arguments):
    return subprocess.run(
        [str(exe), *map(str, arguments)],
        check=False,
        capture_output=True,
        text=True,
        timeout=15,
        cwd=ROOT,
    )


def main():
    WORK.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="offline-", dir=WORK) as directory:
        directory = Path(directory)
        exe = directory / "balance_monitor"
        subprocess.run(
            [
                "swiftc",
                "-parse-as-library",
                str(SWIFT / "Wire.swift"),
                str(SWIFT / "Link.swift"),
                str(Path(__file__).with_name("balance_monitor.swift")),
                "-o",
                str(exe),
            ],
            check=True,
            cwd=ROOT,
        )

        # Start mid-stream and split the first valid header across the
        # monitor's 4096-byte read boundary. Corrupted frames are skipped.
        bad = telemetry(65535)[:-1] + b"\xff"
        raw = (
            b"\0" * 4094
            + telemetry(65534)
            + marker(65534, 4)
            + bad
            + telemetry(65535, 3, 4)
            + marker(65535, 5)
            + telemetry(0, 3, 4)
            + fault_sample(0, 4, 0)
            + telemetry(1, 3, 4)
            + fault_sample(1, 4, 1)
            + telemetry(3, 3, 4)
            + fault_sample(3, 4, 0)
            + telemetry(4, 3, 7)
            + marker(4, 5)
            + fault_sample(4, 7, 0)
            + telemetry(5)
            + marker(5, 4)
            + telemetry(6, 3, 5)
            + marker(6, 2)
            + fault_sample(6, 4, 0)
        )
        fixture = directory / "source.bin"
        fixture.write_bytes(raw)
        out = directory / "capture"
        result = run(exe, "--replay", fixture, "--out", out)
        assert result.returncode == 0, result.stderr
        assert (out / "raw.bin").read_bytes() == raw
        ordinary = rows(out / "telemetry.csv")
        assert [int(row["token"]) for row in ordinary] == [
            65534,
            65535,
            0,
            1,
            3,
            4,
            5,
            6,
        ]
        assert [row["mode_marker"] for row in ordinary] == [
            "4",
            "5",
            "5",
            "5",
            "5",
            "5",
            "4",
            "2",
        ]
        assert [row["fault_event"] for row in ordinary] == [
            "",
            "1",
            "1",
            "1",
            "2",
            "3",
            "",
            "4",
        ]
        assert all(not row["arrival_s"] for row in ordinary)
        modes = rows(out / "modes.csv")
        assert [row["mode_marker"] for row in modes] == ["4", "5", "5", "4", "2"]
        faults = rows(out / "fault_samples.csv")
        assert len(faults) == 5
        assert [row["fault_event"] for row in faults] == ["1", "1", "2", "3", ""]
        assert [row["matches_ordinary"] for row in faults] == ["1", "1", "1", "1", "0"]
        assert faults[1]["sample_index"] == "1" and faults[1]["age_ms"] == "20"
        assert faults[0]["mode_marker"] == "5" and faults[0]["mode_token"] == "65535"
        assert (
            faults[0]["roll_cd"] == "-5100" and faults[0]["M2_pwm_permille"] == "-1000"
        )
        summary = (out / "summary.txt").read_text()
        for expected in (
            "end=replay_complete",
            "telemetry=8",
            "token_discontinuities=1",
            "fault_samples=5",
            "unmatched_fault_samples=1",
            "fault_events=4",
            "4:pose_limit=2",
            "7:sustained_saturation=1",
            "5:emergency_stop=1",
            "command_writes=0",
        ):
            assert expected in summary, summary

        # Existing captures are immutable; replay requires an ordinary
        # frame for a successful status, but still preserves unreadable data.
        assert run(exe, "--replay", fixture, "--out", out).returncode != 0
        assert (out / "raw.bin").read_bytes() == raw
        no_frame = directory / "no_frame.bin"
        no_frame.write_bytes(b"\x00\xa5\x5a")
        empty_result = run(exe, "--replay", no_frame)
        assert empty_result.returncode == 3, empty_result
        assert (
            directory / "no_frame.bin.monitor" / "raw.bin"
        ).read_bytes() == no_frame.read_bytes()

        # Incomplete live options are rejected before any discovery or
        # connection. The test never supplies a complete live request.
        assert run(exe, "--live").returncode == 2
        assert run(exe, "--replay", fixture, "--live").returncode == 2
        print(
            "balance_monitor offline: raw/CSV, modes, fault events, CRC, wrap/gap, output safeguards passed"
        )


if __name__ == "__main__":
    main()
