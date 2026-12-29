#!/usr/bin/env python3
"""Build and exercise the STM32 bootloader using actual Cortex-M3 QEMU reset paths.

The normal pair contains two independently linked GienahOS RTOS applications.
A separate B image deliberately hangs before confirmation so QEMU's hardware
watchdog demonstrates rollback. A corruption test exercises the loader's CRC
validation. The physical single-slot STM32 image is built but never flashed.
"""

import argparse
import os
import pathlib
import select
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.build.firmware import STM32_RELEASE_ENV
from tools.image.stm32_boot_image import LAYOUTS, build_image

BOOT_MANIFEST = ROOT / "rtos/bootloader/stm32/firmware/Cargo.toml"
TARGET = "thumbv7m-none-eabi"


def build(target_dir, name, *, features=(), boot_firmware=False, offline=False, skip=False):
    output = target_dir / name
    if boot_firmware:
        manifest = BOOT_MANIFEST
        binary = "gienah-boot-sample" if name == "failed-b" else "gienah-boot-stm32"
        package = None
    else:
        manifest = ROOT / "Cargo.toml"
        binary = "gienah-board-stm32f103"
        package = binary

    elf = output / TARGET / "release" / binary
    if not skip:
        command = [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--manifest-path",
            str(manifest),
            "--target",
            TARGET,
            "--target-dir",
            str(output),
            "--bin",
            binary,
            "--no-default-features",
        ]
        if package:
            command += ["-p", package]
        if features:
            command += ["--features", ",".join(features)]
        if offline:
            command.append("--offline")
        # Pack the physical image with the same size optimization as the
        # firmware builder, retaining this test's default task/timer quotas.
        env = None if "qemu" in features else {**os.environ, **STM32_RELEASE_ENV}
        subprocess.run(command, cwd=ROOT, check=True, env=env)

    if not elf.is_file():
        raise FileNotFoundError(elf)
    return elf


class QemuSession:
    def __init__(self, image, log_file):
        self.process = subprocess.Popen(
            [
                "qemu-system-arm",
                "-M",
                "lm3s6965evb",
                "-cpu",
                "cortex-m3",
                "-nographic",
                "-monitor",
                "none",
                "-kernel",
                str(image),
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        self.pending = bytearray()
        self.transcript = bytearray()
        self.log_file = log_file

    def read(self, timeout):
        assert self.process.stdout
        ready, _, _ = select.select([self.process.stdout], [], [], timeout)
        if not ready:
            return False
        data = os.read(self.process.stdout.fileno(), 4096)
        if not data:
            if self.process.poll() is not None:
                raise RuntimeError("QEMU exited before verification")
            return False
        self.pending.extend(data)
        self.transcript.extend(data)
        return True

    def expect(self, token, timeout=12.0):
        marker = token.encode()
        deadline = time.monotonic() + timeout
        while True:
            index = self.pending.find(marker)
            if index >= 0:
                del self.pending[: index + len(marker)]
                return
            if time.monotonic() >= deadline:
                raise AssertionError(
                    f"Missing {token!r}\n{self.transcript.decode(errors='replace')}"
                )
            self.read(min(0.1, max(0, deadline - time.monotonic())))

    def command(self, command):
        assert self.process.stdin
        for byte in (command + "\n").encode():
            self.process.stdin.write(bytes([byte]))
            self.process.stdin.flush()
            time.sleep(0.004)

    def observe(self, seconds):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            self.read(min(0.1, max(0, deadline - time.monotonic())))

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
            self.log_file.write_bytes(self.transcript)
            print(self.transcript.decode(errors="replace"), end="")
        if kind is None:
            for token in (b"PANIC", b"HardFault", b"qemu: fatal"):
                if token in self.transcript:
                    raise AssertionError(f"Unexpected {token!r} in {self.log_file}")
        return False


def boot_shell(session, marker):
    session.expect(marker)
    session.expect("GienahOS")
    session.expect("gienah> ")


def shell_state(session, slot):
    session.command("boot")
    session.expect(f"Boot active={slot} crc=")
    session.expect("trial=false")
    session.expect("gienah> ")


def write_image(target_dir, name, data):
    path = target_dir / name
    path.write_bytes(data)
    return path


def test_rtosswitch(target_dir, loader, a, b):
    image = write_image(target_dir, "rtos-switch.bin", build_image("qemu", loader, a, b))
    print("\n=== Real RTOS A -> trial B -> confirm B -> reboot -> trial A ===")
    with QemuSession(image, target_dir / "rtos-switch.log") as session:
        boot_shell(session, "BOOT CONFIRMED A")
        shell_state(session, "A")
        session.command("boot trial")
        boot_shell(session, "BOOT TRIAL B")
        session.expect("RTOS trial confirmed")
        shell_state(session, "B")

        # Wait longer than the unconfirmed-trial watchdog's two expirations.
        # A confirmed application must remain running without an automatic reset.
        before = session.transcript.count(b"Gienah bootloader")
        session.observe(4.5)
        assert session.transcript.count(b"Gienah bootloader") == before
        shell_state(session, "B")

        session.command("boot reboot")
        boot_shell(session, "BOOT CONFIRMED B")
        shell_state(session, "B")
        session.command("boot trial")
        boot_shell(session, "BOOT TRIAL A")
        session.expect("RTOS trial confirmed")
        shell_state(session, "A")
        session.command("boot reboot")
        boot_shell(session, "BOOT CONFIRMED A")
        shell_state(session, "A")


def test_watchdog_rollback(target_dir, loader, a, failed_b):
    image = write_image(
        target_dir,
        "watchdog-rollback.bin",
        build_image(
            "qemu",
            loader,
            a,
            failed_b,
            trial_b=True,
        ),
    )
    print("\n=== Watchdog reset of unconfirmed B -> real RTOS A rollback ===")
    with QemuSession(image, target_dir / "watchdog-rollback.log") as session:
        session.expect("BOOT TRIAL B")
        session.expect("APP B HANGING WITHOUT CONFIRM")
        boot_shell(session, "BOOT ROLLBACK A")
        shell_state(session, "A")
        session.command("boot reboot")
        boot_shell(session, "BOOT CONFIRMED A")
        shell_state(session, "A")


def test_trial_without_os_watchdog(target_dir, loader, a, b):
    image = write_image(
        target_dir,
        "trial-without-os-watchdog.bin",
        build_image(
            "qemu",
            loader,
            a,
            b,
            trial_b=True,
        ),
    )
    print("\n=== Verified trial remains bootable when optional OS watchdog is disabled ===")
    with QemuSession(image, target_dir / "trial-without-os-watchdog.log") as session:
        boot_shell(session, "BOOT TRIAL B")
        session.expect("RTOS trial confirmed")
        shell_state(session, "B")
        before = session.transcript.count(b"Gienah bootloader")
        session.observe(4.5)
        assert session.transcript.count(b"Gienah bootloader") == before
        shell_state(session, "B")
        session.command("boot reboot")
        boot_shell(session, "BOOT CONFIRMED B")
        shell_state(session, "B")


def test_crc_corruption(target_dir, loader, a, b):
    data = bytearray(build_image("qemu", loader, a, b, trial_b=True))
    data[LAYOUTS["qemu"]["slot_b"][0] + 32] ^= 1
    image = write_image(target_dir, "corrupt-trial.bin", data)
    print("\n=== Corrupt trial image is rejected before execution ===")
    with QemuSession(image, target_dir / "corrupt-trial.log") as session:
        boot_shell(session, "BOOT ROLLBACK A")
        shell_state(session, "A")
        assert b"BOOT TRIAL B" not in session.transcript

    data[LAYOUTS["qemu"]["slot_a"][0] + 32] ^= 1
    image = write_image(target_dir, "corrupt-active.bin", data)
    print("\n=== Invalid active image enters bootloader recovery ===")
    with QemuSession(image, target_dir / "corrupt-active.log") as session:
        session.expect("BOOT RECOVERY NO_VALID_IMAGE")
        session.observe(0.25)
        assert b"GienahOS v" not in session.transcript
        assert b"BOOT TRIAL" not in session.transcript


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=pathlib.Path, default=ROOT / "target/bootloader-test")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument(
        "--skip-build", action="store_true", help="Reuse the previously built ELF paths"
    )
    parser.add_argument("--skip-physical", action="store_true")
    args = parser.parse_args()
    target_dir = args.target_dir.resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    options = dict(offline=args.offline, skip=args.skip_build)
    loader = build(target_dir, "qemu-loader", boot_firmware=True, features=["qemu"], **options)
    feature_set = ["qemu", "bootloader", "shell", "watchdog"]
    a = build(target_dir, "rtos-a", features=feature_set, **options)
    b = build(target_dir, "rtos-b", features=[*feature_set, "slot-b"], **options)
    b_without_watchdog = build(
        target_dir,
        "rtos-b-no-watchdog",
        features=["qemu", "bootloader", "shell", "slot-b"],
        **options,
    )
    failed_b = build(
        target_dir, "failed-b", boot_firmware=True, features=["sample-fail"], **options
    )

    test_rtosswitch(target_dir, loader, a, b)
    test_watchdog_rollback(target_dir, loader, a, failed_b)
    test_trial_without_os_watchdog(target_dir, loader, a, b_without_watchdog)
    test_crc_corruption(target_dir, loader, a, b)

    if not args.skip_physical:
        print("\n=== Physical STM32F103C8 single-slot build and pack ===")
        physical_loader = build(target_dir, "physical-loader", boot_firmware=True, **options)
        physical_app = build(
            target_dir, "physical-a", features=["bootloader", "shell", "watchdog"], **options
        )
        write_image(
            target_dir,
            "stm32f103c8-factory.bin",
            build_image("stm32f103c8", physical_loader, physical_app),
        )

    print(
        f"\nPASS: real RTOS A/B trial/confirmation/reboot, watchdog rollback, corrupt image recovery. Logs: {target_dir}"
    )


if __name__ == "__main__":
    main()
