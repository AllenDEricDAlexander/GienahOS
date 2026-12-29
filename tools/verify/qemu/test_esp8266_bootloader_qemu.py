#!/usr/bin/env python3
"""Verify the independent LX106 loader and real GienahOS A/B firmware in QEMU.

Normal trial and explicit reboot use the QEMU FPGA's guest reset register.
The lx60-nommu machine has no physical ESP8266 watchdog model; the failed-trial
test uses QMP system_reset after observing the actual RTOS startup panic.
"""

import argparse
import glob
import json
import os
import pathlib
import select
import socket
import struct
import subprocess
import sys
import time
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.image.esp8266_ab_image import IMAGE_HEADER_BYTES, build_slots, qemu_command
from tools.image.stm32_boot_image import journal_record

BOARD_DIR = ROOT / "embedded/boards/esp8266/nodemcu"
LOADER_DIR = ROOT / "rtos/bootloader/esp8266"
TARGET = "xtensa-esp8266-none-elf"


def discover_toolchain(requested):
    if requested:
        return str(pathlib.Path(requested).resolve())
    candidates = []
    for root in ("~/Library/Arduino15", "~/.arduino15"):
        candidates.extend(
            glob.glob(
                os.path.expanduser(
                    root + "/packages/esp8266/tools/xtensa-lx106-elf-gcc/*/bin",
                )
            )
        )
    if not candidates:
        raise RuntimeError("Xtensa toolchain not found; pass --toolchain-bin")
    return sorted(candidates)[-1]


def build(
    target_dir,
    name,
    gcc_bin,
    *,
    tasks=8,
    heap=24576,
    loader=False,
    offline=False,
    skip=False,
    features=None,
):
    task_target = target_dir / name
    binary = "gienah-boot-esp8266" if loader else "gienah-board-esp8266"
    elf = task_target / TARGET / "release" / binary
    if not skip:
        cwd = LOADER_DIR if loader else BOARD_DIR
        command = [
            "cargo",
            "+esp",
            "build",
            "--release",
            "--locked",
            "--target-dir",
            str(task_target),
            "--bin",
            binary,
        ]
        if loader:
            command += ["--manifest-path", "firmware/Cargo.toml"]
        else:
            command += [
                "--no-default-features",
                "--features",
                ",".join(features or ("qemu", "bootloader", "shell", "watchdog")),
            ]
        if offline:
            command.append("--offline")
        env = os.environ.copy()
        env["PATH"] = os.pathsep.join((gcc_bin, env["PATH"]))
        env["GIENAH_MAX_TASKS"] = str(tasks)
        env["GIENAH_HEAP_BYTES"] = str(heap)
        subprocess.run(command, cwd=cwd, env=env, check=True)
    if not elf.is_file():
        raise FileNotFoundError(elf)
    return elf


class Guest:
    def __init__(self, loader, files, log, *, qmp=False):
        self.qmp_path = log.parent / f"qmp-{os.getpid()}.sock" if qmp else None
        self.log = log
        self.process = subprocess.Popen(
            qemu_command(loader, files, self.qmp_path),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        self.pending = bytearray()
        self.transcript = bytearray()

    def read(self, timeout):
        assert self.process.stdout
        ready, _, _ = select.select([self.process.stdout], [], [], timeout)
        if not ready:
            return
        data = os.read(self.process.stdout.fileno(), 4096)
        if not data:
            if self.process.poll() is not None:
                raise RuntimeError("QEMU exited unexpectedly")
            return
        self.pending.extend(data)
        self.transcript.extend(data)

    def expect(self, token, timeout=12.0):
        marker = token.encode()
        deadline = time.monotonic() + timeout
        while True:
            pos = self.pending.find(marker)
            if pos >= 0:
                end = pos + len(marker)
                result = bytes(self.pending[:end])
                del self.pending[:end]
                return result
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise AssertionError(
                    f"Missing {token!r}\n{self.transcript.decode(errors='replace')}"
                )
            self.read(min(0.1, remaining))

    def command(self, command):
        assert self.process.stdin
        for byte in (command + "\n").encode():
            self.process.stdin.write(bytes([byte]))
            self.process.stdin.flush()
            time.sleep(0.004)

    def external_reset(self):
        if self.qmp_path is None:
            raise RuntimeError("QMP is unavailable in this guest session")
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(3)
            client.connect(str(self.qmp_path))
            stream = client.makefile("rb")
            greeting = json.loads(stream.readline())
            if "QMP" not in greeting:
                raise RuntimeError("Invalid QMP greeting")
            for command in ("qmp_capabilities", "system_reset"):
                client.sendall((json.dumps({"execute": command}) + "\n").encode())
                while True:
                    response = json.loads(stream.readline())
                    if "return" in response:
                        break
                    if "error" in response:
                        raise RuntimeError(response)

    def __enter__(self):
        return self

    def __exit__(self, kind, value, traceback):
        try:
            self.process.terminate()
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=3)
        finally:
            if self.qmp_path is not None and self.qmp_path.exists():
                self.qmp_path.unlink()
            self.log.write_bytes(self.transcript)
            print(self.transcript.decode(errors="replace"), end="")
        return False


def slot_crc(path):
    return struct.unpack_from("<I", path.read_bytes(), 16)[0]


def boot_shell(guest, decision):
    guest.expect(decision)
    guest.expect("GienahOS")
    guest.expect("Tensilica Xtensa LX106")
    guest.expect("gienah> ")


def shell_state(guest, slot, crc):
    guest.command("boot")
    guest.expect(f"Boot active={slot} crc={crc:08x} trial=false")
    guest.expect("gienah> ")


def check_no_fault(guest):
    for token in (b"PANIC", b"FAULT", b"qemu: fatal"):
        if token in guest.transcript:
            raise AssertionError(f"Unexpected {token!r} in {guest.log}")


def test_switch(target_dir, loader, a, b, gcc_bin):
    path = target_dir / "switch"
    files = build_slots(path, a, b, gcc_bin)
    a_crc, b_crc = slot_crc(files[0]), slot_crc(files[1])
    assert a_crc != b_crc, "TEST must use independent firmware builds"
    print("\n=== Real LX106 A -> trial B -> confirmation -> reboot -> trial A ===")
    with Guest(loader, files, path / "guest.log") as guest:
        boot_shell(guest, "BOOT CONFIRMED A")
        shell_state(guest, "A", a_crc)
        guest.command("boot trial")
        boot_shell(guest, "BOOT TRIAL B")
        guest.expect("RTOS trial confirmed")
        shell_state(guest, "B", b_crc)
        guest.command("boot reboot")
        boot_shell(guest, "BOOT CONFIRMED B")
        shell_state(guest, "B", b_crc)
        guest.command("boot trial")
        boot_shell(guest, "BOOT TRIAL A")
        guest.expect("RTOS trial confirmed")
        shell_state(guest, "A", a_crc)
        guest.command("boot reboot")
        boot_shell(guest, "BOOT CONFIRMED A")
        shell_state(guest, "A", a_crc)
        check_no_fault(guest)


def test_failure(target_dir, loader, a, bad, gcc_bin):
    path = target_dir / "fault"
    files = build_slots(path, a, bad, gcc_bin, trial_b=True)
    a_crc = slot_crc(files[0])
    print("\n=== Real RTOS startup failure B and external reset to confirmed A ===")
    with Guest(loader, files, path / "guest.log", qmp=True) as guest:
        guest.expect("BOOT TRIAL B")
        guest.expect("ESP8266 PANIC")
        guest.expect("start shell: OutOfMemory")
        assert b"RTOS trial confirmed" not in guest.transcript
        guest.external_reset()
        boot_shell(guest, "BOOT ROLLBACK A")
        shell_state(guest, "A", a_crc)
        guest.command("boot reboot")
        boot_shell(guest, "BOOT CONFIRMED A")
        shell_state(guest, "A", a_crc)


def test_iot_switch(target_dir, loader, a, b, gcc_bin):
    path = target_dir / "iot-switch"
    files = build_slots(path, a, b, gcc_bin)
    a_crc, b_crc = slot_crc(files[0]), slot_crc(files[1])
    print("\n=== Shell-only A -> full IoT B -> working Web/MQTT -> shell-only A ===")
    with Guest(loader, files, path / "guest.log") as guest:
        boot_shell(guest, "BOOT CONFIRMED A")
        guest.command("sys")
        guest.expect("Runtime=rtos web=false mqtt=false ota=false")
        guest.expect("gienah> ")

        guest.command("boot trial")
        boot_shell(guest, "BOOT TRIAL B")
        guest.expect("RTOS trial confirmed")
        shell_state(guest, "B", b_crc)
        guest.command("sys")
        guest.expect("Runtime=rtos web=true mqtt=true ota=true")
        guest.expect("gienah> ")
        guest.command("iot status")
        guest.expect("Services: web=true mqtt=true ota=true")
        guest.expect("gienah> ")

        # This flow goes through the actual Web service and message broker
        # state machine on the QEMU virtual network adapter.
        guest.command("sim-iot web-flow")
        guest.expect("login=200 pwd=200", timeout=15)
        guest.expect("mqtt_cfg=200")
        guest.expect("dash=200(")
        guest.expect("gienah> ")
        deadline = time.monotonic() + 10
        while True:
            guest.command("sim-iot counts")
            output = guest.expect("gienah> ")
            if b"listen80=1 MQTT connects=1" in output:
                break
            if time.monotonic() >= deadline:
                raise AssertionError("IoT services did not make Web/MQTT progress")
            time.sleep(0.1)
        guest.command("iot status")
        guest.expect("connected=true broker='192.168.9.10:1883'")
        guest.expect("gienah> ")

        guest.command("boot trial")
        boot_shell(guest, "BOOT TRIAL A")
        guest.expect("RTOS trial confirmed")
        shell_state(guest, "A", a_crc)
        guest.command("sys")
        guest.expect("Runtime=rtos web=false mqtt=false ota=false")
        guest.expect("gienah> ")
        check_no_fault(guest)


def reject_bad_slot(target_dir, loader, a, b, gcc_bin, malformed):
    name = "bad-layout-b" if malformed else "corrupt-b"
    path = target_dir / name
    files = build_slots(path, a, b, gcc_bin, trial_b=True)
    a_crc = slot_crc(files[0])
    candidate = bytearray(files[1].read_bytes())
    if malformed:
        # Change the first segment destination to the loader reset region,
        # then recompute all CRCs. The structural address check must reject
        # this otherwise CRC-valid trial before copying any bytes.
        struct.pack_into("<I", candidate, IMAGE_HEADER_BYTES + 16, 0x50000000)
        candidate_crc = zlib.crc32(candidate[IMAGE_HEADER_BYTES:])
        struct.pack_into("<I", candidate, 16, candidate_crc)
        struct.pack_into("<I", candidate, 28, zlib.crc32(candidate[:28]))
        seed = bytearray(files[2].read_bytes())
        seed[:IMAGE_HEADER_BYTES] = journal_record(a_crc, candidate_crc)
        files[2].write_bytes(seed)
    else:
        candidate[IMAGE_HEADER_BYTES + 64] ^= 1
    files[1].write_bytes(candidate)

    print(f"\n=== Reject {name} before execution ===")
    with Guest(loader, files, path / "guest.log") as guest:
        boot_shell(guest, "BOOT ROLLBACK A")
        shell_state(guest, "A", a_crc)
        assert b"BOOT TRIAL B" not in guest.transcript
        check_no_fault(guest)


def test_corrupt_active(target_dir, loader, a, b, gcc_bin):
    path = target_dir / "corrupt-active"
    files = build_slots(path, a, b, gcc_bin)
    image = bytearray(files[0].read_bytes())
    image[IMAGE_HEADER_BYTES + 64] ^= 1
    files[0].write_bytes(image)
    print("\n=== Invalid active image enters recovery ===")
    with Guest(loader, files, path / "guest.log") as guest:
        guest.expect("BOOT RECOVERY NO_VALID_IMAGE")
        assert b"GienahOS v" not in guest.transcript


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--toolchain-bin")
    parser.add_argument(
        "--target-dir", type=pathlib.Path, default=ROOT / "target/esp-bootloader-test"
    )
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument(
        "--skip-iot", action="store_true", help="Run the core loader scenarios only"
    )
    args = parser.parse_args()

    gcc_bin = discover_toolchain(args.toolchain_bin)
    target_dir = args.target_dir.resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    options = dict(offline=args.offline, skip=args.skip_build)
    loader = build(target_dir, "loader", gcc_bin, loader=True, **options)
    a = build(target_dir, "rtos-a", gcc_bin, tasks=8, **options)
    b = build(target_dir, "rtos-b", gcc_bin, tasks=10, **options)
    bad = build(target_dir, "fault-b", gcc_bin, tasks=8, heap=1024, **options)
    if not args.skip_iot:
        # The complete service set and boot readiness task must fit the real
        # LX106 DRAM linker's limit. Keep a concrete tested resource profile.
        iot_b = build(
            target_dir,
            "iot-b",
            gcc_bin,
            tasks=8,
            heap=16384,
            features=("qemu", "bootloader", "shell", "watchdog", "iot"),
            **options,
        )

    test_switch(target_dir, loader, a, b, gcc_bin)
    test_failure(target_dir, loader, a, bad, gcc_bin)
    reject_bad_slot(target_dir, loader, a, b, gcc_bin, malformed=False)
    reject_bad_slot(target_dir, loader, a, b, gcc_bin, malformed=True)
    test_corrupt_active(target_dir, loader, a, b, gcc_bin)
    if not args.skip_iot:
        test_iot_switch(target_dir, loader, a, iot_b, gcc_bin)

    print(
        f"\nPASS: real LX106 RTOS A/B, guest reboot, external-reset rollback, image validation and recovery. Logs: {target_dir}"
    )


if __name__ == "__main__":
    main()
