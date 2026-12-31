#!/usr/bin/env python3
"""Build, check or run MCU firmware from a TOML profile. Python 3.11+."""

from __future__ import annotations

import argparse
import fcntl
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

_ROOT = Path(__file__).resolve().parents[2]
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from tools.build.firmware_profile import (
    BOARD_DIRS,
    BOARDS,
    ESP,
    HUASHAN_PI,
    PROFILES,
    RISCV64,
    RISCV64_PACKAGES,
    ROOT,
    SDK,
    STM32,
    STM32_CORE,
    STM32_PACKAGES,
    YB_BST01,
    Plan,
    load,
)
from tools.build.xtensa_release import build_release
from tools.image import cv1812h_rtos_image, esp8266_ab_image, stm32_boot_image
from tools.image.esp8266_elf2bin import verify_container_footer

OUTPUT = ROOT / "target" / "firmware"
CACHE = ROOT / "target" / "firmware-build"
ARTIFACTS = (
    "firmware.elf",
    "slot-b.elf",
    "bootloader.elf",
    "factory.bin",
    "factory.hex",
    "cvirtos.bin",
    "update.bin",
    "slot-a.bin",
    "slot-b.bin",
    "factory-journal.bin",
)


def startup_file(plan):
    if plan.boot == "xtensa-loader":
        return "bootloader.elf"
    if plan.qemu and plan.boot != "stm32-loader":
        return "firmware.elf"
    return "factory.bin"


THUMB = "thumbv7m-none-eabi"
RISCV64_TARGET = "riscv64gc-unknown-none-elf"
# The F103C8 shares 64 KiB between the loader, application and metadata.
STM32_RELEASE_ENV = {"CARGO_PROFILE_RELEASE_OPT_LEVEL": "z"}
XTENSA = "xtensa-esp8266-none-elf"
DEFAULT_FIRMWARE_VERSION = "2.0.0-gienah"


def validate_version(version: str | None) -> str | None:
    if version is None or version == "":
        return None
    if not (1 <= len(version) <= 23) or any(
        ord(ch) <= 0x20 or ord(ch) > 0x7E or ch in ('"', "\\") for ch in version
    ):
        raise ValueError(
            "Firmware version must be 1..23 printable ASCII characters without spaces, quotes or backslashes"
        )
    return version


def environment(plan, version: str | None = None):
    env = os.environ.copy()
    env.update(plan.limits())
    checked = validate_version(version)
    if checked:
        env["GIENAH_FIRMWARE_VERSION"] = checked
    else:
        env.pop("GIENAH_FIRMWARE_VERSION", None)
    if plan.board in STM32:
        env.update(STM32_RELEASE_ENV)
    elif plan.board not in RISCV64:
        candidates = [
            p
            for root in (Path.home() / "Library/Arduino15", Path.home() / ".arduino15")
            for p in root.glob("packages/esp8266/tools/xtensa-lx106-elf-gcc/*/bin")
        ]
        if candidates:
            env["PATH"] = str(sorted(candidates)[-1]) + os.pathsep + env["PATH"]
    return env


def elf_map(elf):
    """Recover allocatable section sizes from a linked little-endian ELF32 or ELF64."""
    image = elf.read_bytes()
    if image[:6] == b"\x7fELF\x01\x01":
        if len(image) < 52:
            raise ValueError("Truncated ELF32 header")
        (base,) = struct.unpack_from("<I", image, 32)
        step, count, strings = struct.unpack_from("<HHH", image, 46)
        if step != 40 or strings >= count or base + step * count > len(image):
            raise ValueError("Invalid ELF sections")
        names = struct.unpack_from("<I", image, base + step * strings + 16)[0]
        sizes = {}
        ram = 0
        for index in range(count):
            name, _, flags, addr, _, size = struct.unpack_from("<6I", image, base + step * index)
            if flags & 2 and size:
                label = image[names + name : image.index(b"\0", names + name)].decode("ascii")
                sizes[label] = size
                if 0x20000000 <= addr < 0x20010000 or 0x3FFE8000 <= addr < 0x3FFFC000:
                    ram += size
        return {"sections": sizes, "static_ram_bytes": ram}
    if image[:6] == b"\x7fELF\x02\x01":
        if len(image) < 64:
            raise ValueError("Truncated ELF64 header")
        (base,) = struct.unpack_from("<Q", image, 40)
        step, count, strings = struct.unpack_from("<HHH", image, 58)
        if step != 64 or strings >= count or base + step * count > len(image):
            raise ValueError("Invalid ELF sections")
        names = struct.unpack_from("<Q", image, base + step * strings + 24)[0]
        sizes = {}
        ram = 0
        for index in range(count):
            name, _, flags, _addr, _, size, *_ = struct.unpack_from(
                "<IIQQQQIIQQ", image, base + step * index
            )
            if (flags & 2) and size:
                label = image[names + name : image.index(b"\0", names + name)].decode("ascii")
                sizes[label] = size
                if flags & 1:
                    ram += size
        return {"sections": sizes, "static_ram_bytes": ram}
    raise ValueError("Expected a little-endian ELF32 or ELF64 image")


def run(cmd, env, cwd=ROOT):
    subprocess.run(cmd, env=env, cwd=cwd, check=True)


def source_paths(target, env):
    # Panic locations are stored in the image. On LX106 even string literals
    # consume DRAM. Merge with target rustflags so the linker script is kept.
    toolchain = ["+esp"] if target == XTENSA else []
    sysroot = Path(
        subprocess.check_output(
            ["rustc", *toolchain, "--print", "sysroot"], cwd=ROOT, env=env, text=True
        ).strip()
    )
    flags = [
        f"--remap-path-prefix={Path.home()}=/build",
        f"--remap-path-prefix={ROOT}=.",
        f"--remap-path-prefix={sysroot / 'lib/rustlib/src/rust/library'}=/rust",
    ]
    return ["--config", f"target.{target}.rustflags=" + json.dumps(flags, ensure_ascii=False)]


def build_esp(plan, env, cache, out):
    firmware = out / "firmware.elf"
    binary = out / "factory.bin"
    if plan.board == SDK:
        sdk_cmd = [
            sys.executable,
            ROOT / "tools/build/build_esp8266_onboard_wifi.py",
            "--no-credentials",
            "--features",
            ",".join(plan.features),
            "--target-dir",
            cache,
        ]
        if env.get("GIENAH_FIRMWARE_VERSION"):
            sdk_cmd.extend(["--version", env["GIENAH_FIRMWARE_VERSION"]])
        run(sdk_cmd, env)
        shutil.copyfile(cache / "sdk_build/gienah-esp8266-onboard-wifi.elf", firmware)
        shutil.copyfile(cache / "gienah-esp8266-onboard-wifi.bin", binary)
    else:
        cmd = [
            "cargo",
            "+esp",
            "build",
            "--release",
            "--locked",
            "--target-dir",
            cache,
            "--no-default-features",
            "--features",
            ",".join(plan.features),
        ]
        board = BOARD_DIRS[ESP]
        linked = cache / XTENSA / "release/gienah-board-esp8266"
        if plan.qemu:
            cmd.extend(source_paths(XTENSA, env))
            run(cmd, {**env, "GIENAH_BOOT_LABEL": "A"}, board)
        else:
            build_release(board, cmd, env, cache)
        shutil.copyfile(linked, firmware)
        if plan.boot == "xtensa-loader":
            run(cmd, {**env, "GIENAH_BOOT_LABEL": "B"}, board)
            shutil.copyfile(linked, out / "slot-b.elf")
            run(
                [
                    "cargo",
                    "+esp",
                    "build",
                    "--release",
                    "--locked",
                    "--target-dir",
                    cache / "loader",
                    "--manifest-path",
                    "firmware/Cargo.toml",
                    "--bin",
                    "gienah-boot-esp8266",
                ],
                env,
                ROOT / "rtos/bootloader/esp8266",
            )
            loader = out / "bootloader.elf"
            shutil.copyfile(cache / "loader" / XTENSA / "release/gienah-boot-esp8266", loader)
            readelf = shutil.which("xtensa-lx106-elf-readelf", path=env["PATH"])
            if not readelf:
                raise RuntimeError("Install the Xtensa LX106 GNU tools")
            esp8266_ab_image.build_slots(
                out, firmware, out / "slot-b.elf", str(Path(readelf).parent)
            )
            return loader
        if plan.qemu:
            return firmware
        run(
            [
                sys.executable,
                ROOT / "tools/image/esp8266_elf2bin.py",
                firmware,
                binary,
                "--mode",
                "direct" if plan.boot == "direct" else "factory",
            ],
            env,
        )
    if plan.boot == "eboot":
        verify_container_footer(binary.read_bytes(), sdk=plan.board == SDK)
        if plan.ota:
            # eboot uses a complete container in the download staging area.
            shutil.copyfile(binary, out / "update.bin")
    return binary


def balance_dmp(env):
    # The sensor program belongs to the user's vendor bundle. Keep it out of
    # version control and out of the virtual board. Verify even a cached copy.
    from tools.build import prepare_balance_dmp as dmp
    selected = env.get("GIENAH_YB_DMP")
    path = Path(selected).expanduser() if selected else dmp.OUTPUT_DIR / "dmp-0327.bin"
    if not selected and not path.is_file():
        source = Path(env.get("GIENAH_BALANCE_VENDOR_ROOT", dmp.DEFAULT_SOURCE)).expanduser()
        if source.name == "User":
            source = source.parent
        if not source.is_dir():
            raise ValueError("Set GIENAH_BALANCE_VENDOR_ROOT to the original 0327 source project "
                             "or GIENAH_YB_DMP to the verified configured DMP binary")
        dmp.prepare(source.resolve(), "cc")
    if not path.is_file() or digest(path) != dmp.PATCHED_HASH:
        raise ValueError("Invalid 0327 DMP image. Re-run tools/build/prepare_balance_dmp.py")
    return path.resolve()


def build_arm(plan, env, cache, out):
    if plan.balance and not plan.qemu:
        env["GIENAH_YB_DMP"] = str(balance_dmp(env))
    package = STM32_PACKAGES[plan.board]
    platform = (
        "qemu-ze-single" if "qemu-single" in plan.features
        else "qemu" if plan.qemu else STM32[plan.board]
    )
    remap = source_paths(THUMB, env)

    def application(name, extra=()):
        features = ",".join((*plan.features, *extra))
        run(
            [
                "cargo",
                "build",
                "--release",
                "--locked",
                "--target",
                THUMB,
                "--target-dir",
                cache,
                "-p",
                package,
                "--no-default-features",
                "--features",
                features,
                *remap,
            ],
            env,
        )
        elf = out / name
        shutil.copyfile(cache / THUMB / "release" / package, elf)
        return elf

    primary = application("firmware.elf")
    binary = out / "factory.bin"
    if plan.boot == "direct":
        if plan.qemu:
            return primary
        layout = stm32_boot_image.LAYOUTS[platform]
        image = stm32_boot_image.read_elf_image(
            primary, layout["base"], layout["size"], layout["ram_end"]
        )
    else:
        loader = out / "bootloader.elf"
        args = [
            "cargo",
            "build",
            "--manifest-path",
            ROOT / "rtos/bootloader/stm32/firmware/Cargo.toml",
            "--locked",
            "--release",
            "--target",
            THUMB,
            "--target-dir",
            cache / "loader",
            "--bin",
            "gienah-boot-stm32",
            *remap,
        ]
        if plan.qemu:
            args.extend(["--features", "qemu-single" if platform == "qemu-ze-single" else "qemu"])
        elif plan.board == STM32_CORE:
            args.extend(["--features", platform])
        run(args, env)
        shutil.copyfile(cache / "loader" / THUMB / "release/gienah-boot-stm32", loader)
        second = application("slot-b.elf", ("slot-b",)) if plan.rollback else None
        image = stm32_boot_image.build_image(platform, loader, primary, second)
        if platform == "stm32f103ze":
            (out / "update.bin").write_bytes(stm32_boot_image.build_serial_update(primary))
    if plan.balance and image.count(Path(env["GIENAH_YB_DMP"]).read_bytes()) != 1:
        raise ValueError("balance image must contain exactly one verified 0327 DMP program")
    binary.write_bytes(image)
    if plan.board in (STM32_CORE, YB_BST01) and not plan.qemu:
        base = stm32_boot_image.LAYOUTS[platform]["base"]
        (out / "factory.hex").write_bytes(stm32_boot_image.intel_hex(base, image))
    return binary


def build_riscv64(plan, env, cache, out):
    package = RISCV64_PACKAGES[plan.board]
    remap = source_paths(RISCV64_TARGET, env)
    cmd = [
        "cargo",
        "build",
        "--release",
        "--locked",
        "--target",
        RISCV64_TARGET,
        "--target-dir",
        cache,
        "-p",
        package,
        "--no-default-features",
    ]
    if plan.features:
        cmd.extend(["--features", ",".join(plan.features)])
    cmd.extend(remap)
    run(cmd, env)
    primary = out / "firmware.elf"
    shutil.copyfile(cache / RISCV64_TARGET / "release" / package, primary)
    if plan.qemu:
        cv1812h_rtos_image.extract_blcp_2nd_binary(primary, cv1812h_rtos_image.QEMU_VIRT_BASE)
        return primary
    payload = cv1812h_rtos_image.extract_blcp_2nd_binary(primary)
    binary = out / "factory.bin"
    binary.write_bytes(payload)
    (out / "cvirtos.bin").write_bytes(payload)
    return binary


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def expected_artifacts(plan: Plan) -> set[str]:
    files = {"firmware.elf", startup_file(plan)}
    if plan.board in RISCV64 and not plan.qemu:
        files.add("cvirtos.bin")
    if plan.board in (STM32_CORE, YB_BST01) and not plan.qemu:
        files.add("factory.hex")
        if plan.boot == "stm32-loader":
            files.add("update.bin")
    if plan.boot in ("stm32-loader", "xtensa-loader"):
        files.add("bootloader.elf")
    if plan.rollback:
        files.add("slot-b.elf")
    if plan.boot == "xtensa-loader":
        files.update(("slot-a.bin", "slot-b.bin", "factory-journal.bin"))
    if plan.boot == "eboot" and plan.ota:
        files.add("update.bin")
    return files


def build(plan: Plan, version: str | None = None):
    checked_version = validate_version(version)
    mode = "qemu" if plan.qemu else "hardware"
    cache = CACHE / plan.board / mode
    out = OUTPUT / plan.board / plan.profile / mode / plan.boot
    cache.mkdir(parents=True, exist_ok=True)
    out.parent.mkdir(parents=True, exist_ok=True)
    # Cargo's build lock does not cover the subsequent copies, linker steps or
    # packaging. Serialize those per cache while leaving other boards independent.
    with (
        (cache / ".build.lock").open("a") as lock,
        tempfile.TemporaryDirectory(dir=out.parent) as temp,
    ):
        fcntl.flock(lock, fcntl.LOCK_EX)
        work = Path(temp)
        env = environment(plan, checked_version)
        builder = (
            build_arm
            if plan.board in STM32
            else build_riscv64
            if plan.board in RISCV64
            else build_esp
        )
        image = builder(plan, env, cache, work)
        stats = elf_map(work / "firmware.elf")
        if not image.stat().st_size:
            raise ValueError("Empty firmware image")
        extra_meta = (
            {"firmware_version": checked_version or DEFAULT_FIRMWARE_VERSION}
            if plan.iot
            else {}
        )
        if plan.board in RISCV64 and not plan.qemu:
            extra_meta.update(
                cv1812h_rtos_image.fip_metadata((work / "cvirtos.bin").read_bytes())
            )
        if plan.board in STM32 and not plan.qemu:
            platform = STM32[plan.board]
            layout = stm32_boot_image.LAYOUTS[platform]
            extra_meta.update(
                chip=platform.upper(),
                flash_address=f"0x{layout['base']:08x}",
                flash_bytes=layout["size"],
                sram_bytes=layout["ram_end"] - 0x20000000,
            )
        if plan.balance:
            extra_meta.update(balance_control="0327-continuous", physical_pickup=True, fault_history_ms=480, motor_order=["right", "left"],
                              auto_balance="first-dmp-frame-on-battery-power-on",
                              direction_flags="0x08", control_period_ms=5, speed_period_ms=40)
            if not plan.qemu:
                extra_meta["dmp_sha256"] = digest(Path(env["GIENAH_YB_DMP"]))
        manifest = dict(
            plan.manifest(),
            **extra_meta,
            **stats,
            image=image.name,
            files={
                p.name: {"bytes": p.stat().st_size, "sha256": digest(p)}
                for p in sorted(work.iterdir())
            },
        )
        (work / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        # Verify the complete new set before replacing the last successful build.
        verify(plan, image)
        out.mkdir(exist_ok=True)
        # Invalidate an older manifest before touching any artifact.
        (out / "manifest.json").unlink(missing_ok=True)
        for name in ARTIFACTS:
            if (work / name).exists():
                (work / name).replace(out / name)
            else:
                (out / name).unlink(missing_ok=True)
        (work / "manifest.json").replace(out / "manifest.json")
    print(
        f"[built] {plan.board}/{plan.profile}/{mode} {plan.boot} | "
        f"static RAM {stats['static_ram_bytes']} B | {out / image.name}",
        flush=True,
    )
    return out / image.name


def verify(plan, image):
    meta = json.loads((image.parent / "manifest.json").read_text())
    if not isinstance(meta, dict) or not isinstance(meta.get("files"), dict):
        raise ValueError("Malformed firmware manifest")
    if "apps" in meta or any(
        k not in meta or meta[k] != v for k, v in json.loads(json.dumps(plan.manifest())).items()
    ):
        raise ValueError("Artifacts do not match the requested board/profile")
    if (
        meta.get("image") != image.name
        or image.name != startup_file(plan)
        or image.name not in meta["files"]
    ):
        raise ValueError("Unexpected startup artifact")
    if set(meta["files"]) != expected_artifacts(plan):
        raise ValueError("Incomplete or unexpected artifact set for this profile")
    for name, expected in meta["files"].items():
        if not isinstance(expected, dict) or Path(name).name != name or name not in ARTIFACTS:
            raise ValueError("Unexpected artifact in manifest")
        path = image.parent / name
        if (
            not path.is_file()
            or path.is_symlink()
            or path.stat().st_size == 0
            or path.stat().st_size != expected.get("bytes")
            or digest(path) != expected.get("sha256")
        ):
            raise ValueError(f"Stale or corrupted firmware artifact: {name}")
    if plan.boot == "eboot":
        verify_container_footer(image.read_bytes(), sdk=plan.board == SDK)
        if plan.ota and meta["files"]["update.bin"] != meta["files"]["factory.bin"]:
            raise ValueError("eboot OTA package differs from the factory image")
    if plan.board in RISCV64:
        if plan.qemu:
            if any(
                (image.parent / name).exists() or (image.parent / name).is_symlink()
                for name in ARTIFACTS
                if name != "firmware.elf"
            ):
                raise ValueError("Unexpected hardware artifact beside CV1812H QEMU ELF")
            cv1812h_rtos_image.extract_blcp_2nd_binary(image, cv1812h_rtos_image.QEMU_VIRT_BASE)
        else:
            payload = cv1812h_rtos_image.extract_blcp_2nd_binary(image.parent / "firmware.elf")
            if (
                image.read_bytes() != payload
                or (image.parent / "cvirtos.bin").read_bytes() != payload
            ):
                raise ValueError("CV1812H BLCP_2ND image does not match the hardware ELF")
    if plan.board == YB_BST01:
        if plan.qemu:
            if any(
                (image.parent / name).exists() or (image.parent / name).is_symlink()
                for name in ARTIFACTS
                if name != "firmware.elf"
            ):
                raise ValueError("Unexpected hardware or loader artifact beside YB-BST01 QEMU ELF")
            # The direct LM3S ELF has its vector table at address 0 and uses
            # the full 64 KiB SRAM of lm3s6965evb. Never package it as an STM32
            # factory image or accept an ELF built for physical peripherals.
            payload = stm32_boot_image.read_elf_image(image, 0, 256 * 1024, 0x20010000)
            if struct.unpack_from("<I", payload)[0] != 0x20010000:
                raise ValueError("YB-BST01 QEMU ELF has an incorrect initial MSP")
        else:
            layout = stm32_boot_image.LAYOUTS[STM32[plan.board]]
            base = layout["base"]
            payload = stm32_boot_image.read_elf_image(
                image.parent / "firmware.elf", base, layout["size"], layout["ram_end"]
            )
            if struct.unpack_from("<I", payload)[0] != layout["ram_end"]:
                raise ValueError("YB-BST01 hardware ELF has an incorrect initial MSP")
            if image.read_bytes() != payload:
                raise ValueError("YB-BST01 factory image does not match the hardware ELF")
            if (image.parent / "factory.hex").read_bytes() != stm32_boot_image.intel_hex(base, payload):
                raise ValueError("YB-BST01 HEX does not match the direct-boot image")
    if plan.board == STM32_CORE and not plan.qemu and plan.boot == "stm32-loader":
        header, payload = stm32_boot_image.read_serial_update(
            (image.parent / "update.bin").read_bytes()
        )
        layout = stm32_boot_image.LAYOUTS["stm32f103ze"]
        offset = layout["loader_size"]
        trailer = offset + layout["slot_a"][1] - stm32_boot_image.TRAILER_BYTES
        factory = image.read_bytes()
        if (
            factory[offset : offset + len(payload)] != payload
            or factory[trailer : trailer + len(header)] != header
        ):
            raise ValueError("Serial update package differs from the factory application")


def qemu_command(plan, image):
    if not plan.qemu or plan.board not in (ESP, *STM32, *RISCV64):
        raise ValueError("Use a native QEMU profile")
    if plan.board in RISCV64:
        return [
            "qemu-system-riscv64",
            "-M",
            "virt",
            "-cpu",
            "rv64",
            "-smp",
            "1",
            "-bios",
            "none",
            "-nographic",
            "-monitor",
            "none",
            "-kernel",
            str(image),
        ]
    if plan.boot == "xtensa-loader":
        slots = [
            image.parent / name for name in ("slot-a.bin", "slot-b.bin", "factory-journal.bin")
        ]
        return esp8266_ab_image.qemu_command(image, slots)
    command = (
        ["qemu-system-arm", "-M", "lm3s6965evb", "-cpu", "cortex-m3"]
        if plan.board in STM32
        else ["qemu-system-xtensa", "-M", "lx60-nommu", "-cpu", "lx106"]
    )
    if plan.balance:
        return command + [
            "-display", "none", "-monitor", "none", "-serial", "stdio", "-kernel", str(image)
        ]
    return command + ["-nographic", "-monitor", "none", "-kernel", str(image)]


def run_balance_test(plan, image):
    if not plan.balance or not plan.qemu:
        raise ValueError("The balance replay requires a YB-BST01 QEMU profile")
    verify(plan, image)
    subprocess.run(
        [sys.executable, ROOT / "tools/verify/balance/test_balance_qemu.py", "--image", image.resolve()],
        cwd=ROOT,
        check=True,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["list", "plan", "build", "run", "test", "flash"])
    parser.add_argument("--board", choices=BOARDS)
    parser.add_argument("--profile", default="core", help="Built-in name or TOML file")
    parser.add_argument("--qemu", action="store_true", help="Build for QEMU instead of hardware")
    parser.add_argument("--version", default="", help="Firmware version tag (1..23 ASCII chars)")
    parser.add_argument("--port", default="auto", help="ESP serial port for explicit flash")
    args = parser.parse_args()
    checked_version = validate_version(args.version)
    if args.action == "list":
        for name, path in PROFILES.items():
            print(f"{name:16} {path.relative_to(ROOT)}")
        return
    plan = load(args.profile, args.board, args.qemu or args.action in {"test", "run"})
    if args.action == "plan":
        manifest = plan.manifest()
        if plan.iot and checked_version:
            manifest["firmware_version"] = checked_version
        print(json.dumps(manifest, indent=2))
        return
    if args.action == "flash" and (plan.qemu or plan.board in STM32):
        raise ValueError(
            "Serial flash supports physical ESP8266 only. Use factory.bin with a suitable STM32 programmer."
        )
    if plan.paired and args.action in {"test", "run"}:
        if args.profile not in {"node-gateway", "panel-paired"}:
            raise ValueError("The two-guest QEMU harness requires the built-in paired profiles")
        entry = "test_paired_system.py" if args.action == "test" else "paired_qemu.py"
        subprocess.run([sys.executable, ROOT / "tools/verify/qemu" / entry], check=True)
        return
    if args.action == "test" and not (plan.shell or plan.web or plan.balance):
        raise ValueError("The test suite requires a shell, a headless web listener or a balance profile")
    image = build(plan, checked_version)
    verify(plan, image)
    if args.action == "run":
        subprocess.run(qemu_command(plan, image), check=True)
    elif args.action == "test":
        if plan.balance:
            run_balance_test(plan, image)
        else:
            from tools.verify.qemu.test_qemu import test_plan

            test_plan(plan, image)
    elif args.action == "flash":
        if plan.board in RISCV64:
            subprocess.run(
                [
                    sys.executable,
                    ROOT / "tools/flash/pack_cv1812h_fip.py",
                    "--cvirtos",
                    image.parent / "cvirtos.bin",
                    "--print-commands",
                ],
                check=True,
            )
        else:
            subprocess.run(
                [
                    sys.executable,
                    ROOT / "tools/flash/flash_esp8266.py",
                    "flash",
                    image,
                    "--port",
                    args.port,
                ],
                check=True,
            )


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
