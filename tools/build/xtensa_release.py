"""Build hardware profiles from a single, path-independent Cargo workspace.

The ESP toolchain uses Cargo.lock v3 and its own build-std setup. The main
workspace uses a newer lock format, so compiling either ESP board directly
would treat the shared libraries as external path dependencies. Cargo hashes
those absolute paths into crate IDs, changing the order of linked functions.
"""

from __future__ import annotations

import fcntl
import json
import subprocess
import tomllib
from pathlib import Path

PROJECT = Path(__file__).resolve().parents[2]
SHARED = (
    "rtos",
    "embedded/apps",
    "embedded/firmware",
    "embedded/examples",
)


def link_source(path: Path, src: Path):
    if path.is_symlink():
        if path.resolve() == src.resolve():
            return
        path.unlink()
    path.symlink_to(src, target_is_directory=src.is_dir())


def write_manifest(path: Path, data: bytes):
    if path.is_symlink():
        raise ValueError(f"Unexpected symlink for generated manifest: {path}")
    if not path.is_file() or path.read_bytes() != data:
        path.write_bytes(data)


def build_release(board: Path, command, env, cache: Path):
    """Project sources via symlinks. Cargo still owns all actual compilation."""
    # Move build profiles to the virtual root, where Cargo reads them. Reject
    # a future manifest layout change instead of losing package settings.
    original = (board / "Cargo.toml").read_text()
    package, separator, tail = original.partition("\n[profile.")
    profiles = separator + tail
    if not profiles or set(tomllib.loads(profiles)) != {"profile"}:
        raise ValueError("Expected Cargo profile sections at the end of the ESP board manifest")
    cache.mkdir(parents=True, exist_ok=True)
    # Keep the path (including remap flags) stable between profiles so
    # Cargo can reuse build-std. Never link the entire checkout or .env.
    with (cache / ".xtensa-workspace.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        ws = cache / "xtensa-src"
        member = board.resolve().relative_to(PROJECT)
        (ws / member).parent.mkdir(parents=True, exist_ok=True)
        (ws / member).mkdir(parents=True, exist_ok=True)
        write_manifest(ws / member / "Cargo.toml", package.encode())
        link_source(ws / member / "src", board / "src")
        (ws / "embedded/boards").mkdir(parents=True, exist_ok=True)
        link_source(
            ws / "embedded/boards/boot_check.rs",
            PROJECT / "embedded/boards/boot_check.rs",
        )
        for name in SHARED:
            (ws / name).parent.mkdir(parents=True, exist_ok=True)
            link_source(ws / name, PROJECT / name)
        write_manifest(ws / "Cargo.lock", (board / "Cargo.lock").read_bytes())
        root = (
            '[workspace]\nresolver = "2"\n'
            f'members = ["{member.as_posix()}"]\n'
            'exclude = ["rtos/bootloader/esp8266", "rtos/bootloader/stm32"]\n' + profiles
        )
        write_manifest(ws / "Cargo.toml", root.encode())

        # The last matching prefix wins. Keep machine-specific paths out of
        # Rust diagnostics stored in Flash. Target flags merge with the BSP
        # linker options, unlike an unconditional RUSTFLAGS override.
        rustup = Path(env.get("RUSTUP_HOME", Path.home() / ".rustup")).resolve()
        flags = [
            f"--remap-path-prefix={src}={dest}"
            for src, dest in [
                (Path.home(), "/build"),
                (rustup, "/rustup"),
                (PROJECT, "/gienah"),
                (ws, "/gienah"),
            ]
        ]
        options = [
            "--manifest-path",
            member / "Cargo.toml",
            "--config",
            board / ".cargo/config.toml",
            "--config",
            "target.xtensa-esp8266-none-elf.rustflags=" + json.dumps(flags, ensure_ascii=False),
        ]
        subprocess.run([*command, *options], cwd=ws, env=env, check=True)
