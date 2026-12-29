#!/usr/bin/env python3
"""
Build & Link GienahOS Onboard-Wi-Fi Firmware for ESP8266 NodeMCU (`ESP-12F`).

1. Parses root `.env` (`WIFI-NAME` / `WIFI-PWD` and optional `MQTT-HOST` / auto-detected Mac LAN IP)
   and injects them via Cargo environment variables (never hardcoded into tracked source files!).
2. Compiles pure-Rust `boards/esp8266-onboard-wifi` (`gienah-os` + `esp8266-hal` + `gienah-kernel`)
   into `libgienah_esp8266_onboard_wifi.a` via `cargo +esp`.
3. Compiles `csrc/sdk_bridge.c` and links against local `NONOSDK22x_190703` + `liblwip2-1460-feat.a`,
   mapping all Rust code into `.irom0.text` (960 KiB Flash XIP), and packages `eboot.elf` + app into
   `boards/esp8266-onboard-wifi/target/gienah-esp8266-onboard-wifi.bin`.
"""

import argparse
import glob
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.image.esp8266_elf2bin import add_container_footer, verify_container_footer

ROOT_DIR = str(ROOT)
BOARD_DIR = str(ROOT / "embedded" / "boards" / "esp8266" / "onboard-wifi")


def parse_dotenv(dotenv_path: str) -> dict:
    vals = {}
    if not os.path.isfile(dotenv_path):
        return vals
    with open(dotenv_path, "r", encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#") or "=" not in line:
                continue
            k, v = line.split("=", 1)
            k = k.strip()
            v = v.strip()
            if len(v) >= 2 and ((v[0] == '"' and v[-1] == '"') or (v[0] == "'" and v[-1] == "'")):
                v = v[1:-1]
            vals[k] = v
    return vals


def detect_mac_lan_ip() -> str:
    for iface in ("en0", "en1"):
        try:
            ip = subprocess.check_output(
                ["ipconfig", "getifaddr", iface], text=True, stderr=subprocess.DEVNULL
            ).strip()
            if ip and not ip.startswith("127."):
                return ip
        except Exception:
            pass
    return ""


def discover_arduino_esp8266_platform():
    home = os.path.expanduser("~")
    pkg_Candidates = sorted(
        glob.glob(os.path.join(home, "Library/Arduino15/packages/esp8266/hardware/esp8266/*"))
        + glob.glob(os.path.join(home, ".arduino15/packages/esp8266/hardware/esp8266/*")),
        reverse=True,
    )
    gcc_Candidates = sorted(
        glob.glob(
            os.path.join(home, "Library/Arduino15/packages/esp8266/tools/xtensa-lx106-elf-gcc/*")
        )
        + glob.glob(os.path.join(home, ".arduino15/packages/esp8266/tools/xtensa-lx106-elf-gcc/*")),
        reverse=True,
    )
    if not pkg_Candidates or not gcc_Candidates:
        raise RuntimeError(
            "Local Arduino ESP8266 3.x SDK/toolchain not found in ~/Library/Arduino15/packages/esp8266"
        )
    return pkg_Candidates[0], gcc_Candidates[0]


def main() -> int:
    parser = argparse.ArgumentParser(description="Link GienahOS against the ESP8266 NONOS SDK")
    parser.add_argument("--features", help="Explicit comma-separated features, omitting defaults")
    parser.add_argument("--version", default="", help="Override compiled Gienah Node firmware version")
    parser.add_argument(
        "--no-credentials",
        action="store_true",
        help="Ignore .env, host network and build-time credentials",
    )
    parser.add_argument("--target-dir", type=Path, default=Path(BOARD_DIR) / "target")
    args = parser.parse_args()
    dest = args.target_dir.resolve()
    out_dir = dest / "sdk_build"
    out_elf = out_dir / "gienah-esp8266-onboard-wifi.elf"
    out_bin = dest / "gienah-esp8266-onboard-wifi.bin"
    out_dir.mkdir(parents=True, exist_ok=True)
    platform_dir, gcc_root = discover_arduino_esp8266_platform()
    gcc_bin = os.path.join(gcc_root, "bin")
    gcc = os.path.join(gcc_bin, "xtensa-lx106-elf-gcc")
    size_tool = os.path.join(gcc_bin, "xtensa-lx106-elf-size")
    sdk_dir = os.path.join(platform_dir, "tools", "sdk")
    sdk_variant = "NONOSDK22x_190703"

    dotenv = {} if args.no_credentials else parse_dotenv(os.path.join(ROOT_DIR, ".env"))
    options = {} if args.no_credentials else os.environ
    wifi_ssid = (
        options.get("GIENAH_WIFI_SSID")
        or dotenv.get("WIFI-NAME")
        or dotenv.get("WIFI_NAME")
        or dotenv.get("WIFI_SSID")
        or ""
    )
    wifi_pwd = (
        options.get("GIENAH_WIFI_PWD")
        or dotenv.get("WIFI-PWD")
        or dotenv.get("WIFI_PWD")
        or dotenv.get("WIFI_PASS")
        or ""
    )
    raw_mqtt_host = (
        options.get("GIENAH_MQTT_HOST")
        or dotenv.get("SERVER-IP")
        or dotenv.get("SERVER_IP")
        or dotenv.get("MQTT-HOST")
        or dotenv.get("MQTT_HOST")
        or ""
    )
    if args.no_credentials:
        mqtt_host = ""
    elif not raw_mqtt_host or raw_mqtt_host.lower() == "auto":
        mqtt_host = detect_mac_lan_ip()
    else:
        mqtt_host = raw_mqtt_host
    mqtt_port = (
        options.get("GIENAH_MQTT_PORT")
        or dotenv.get("SERVER-PORT")
        or dotenv.get("SERVER_PORT")
        or dotenv.get("MQTT-PORT")
        or dotenv.get("MQTT_PORT")
        or "1883"
    )

    print(
        "[Onboard-WiFi Build] Defaults:",
        "unprovisioned" if args.no_credentials else "local configuration",
    )
    # Pass build arguments directly, without interpolating paths or features in shell source.
    cargo = ["cargo", "+esp", "build", "--release", "--locked", "--target-dir", str(dest)]
    if args.features is not None:
        cargo.append("--no-default-features")
        if args.features:
            cargo.extend(["--features", args.features])
    env = os.environ.copy()
    # The NONOS SDK owns scheduling. Keep compatibility tables small and
    # reserve DRAM for Wi-Fi/lwIP when using the direct legacy build.
    env.setdefault("GIENAH_MAX_TASKS", "4")
    env.setdefault("GIENAH_MAX_TIMERS", "4")
    env["GIENAH_WIFI_SSID"] = wifi_ssid
    env["GIENAH_WIFI_PWD"] = wifi_pwd
    env["GIENAH_MQTT_HOST"] = mqtt_host
    env["GIENAH_MQTT_PORT"] = str(mqtt_port)
    fw_version = args.version.strip() or ("" if args.no_credentials else env.get("GIENAH_FIRMWARE_VERSION", "").strip())
    if fw_version:
        env["GIENAH_FIRMWARE_VERSION"] = fw_version
    else:
        env.pop("GIENAH_FIRMWARE_VERSION", None)
    env["PATH"] = os.pathsep.join((gcc_bin, os.path.expanduser("~/.cargo/bin"), env["PATH"]))
    if args.no_credentials:
        from tools.build.xtensa_release import build_release

        build_release(Path(BOARD_DIR).resolve(), cargo, env, dest)
    else:
        subprocess.check_call(cargo, cwd=BOARD_DIR, env=env)

    rust_archive = os.path.join(
        dest,
        "xtensa-esp8266-none-elf",
        "release",
        "libgienah_esp8266_onboard_wifi.a",
    )
    if not os.path.isfile(rust_archive):
        raise RuntimeError(f"Expected Rust staticlib not found: {rust_archive}")

    # 2. Preprocess `eagle.flash.4m.ld` + `eagle.app.v6.common.ld.h` (placing Rust archive in `.irom0.text`!)
    mmu_flags = ["-DMMU_IRAM_SIZE=0x8000", "-DMMU_ICACHE_SIZE=0x8000", "-DVTABLES_IN_FLASH"]
    flash_ld_src = os.path.join(sdk_dir, "ld", "eagle.flash.4m.ld")
    common_ld_src = os.path.join(sdk_dir, "ld", "eagle.app.v6.common.ld.h")
    local_flash_ld = os.path.join(out_dir, "local.eagle.flash.ld")
    local_common_ld = os.path.join(out_dir, "local.eagle.app.v6.common.ld")

    subprocess.check_call(
        [gcc, "-CC", "-E", "-P", *mmu_flags, "-x", "c", flash_ld_src, "-o", local_flash_ld]
    )
    subprocess.check_call(
        [
            gcc,
            "-CC",
            "-E",
            "-P",
            *mmu_flags,
            f"-I{os.path.join(sdk_dir, 'ld')}",
            common_ld_src,
            "-o",
            local_common_ld,
        ]
    )

    with open(local_common_ld, "r", encoding="utf-8") as f:
        common_txt = f.read()
    rust_irom_rule = (
        "    *libgienah_esp8266_onboard_wifi.a:("
        "EXCLUDE_FILE (*compiler_builtins*) .literal "
        "EXCLUDE_FILE (*compiler_builtins*) .text "
        "EXCLUDE_FILE (*compiler_builtins*) .literal.* "
        "EXCLUDE_FILE (*compiler_builtins*) .text.*)\n"
    )
    anchor = "*libwpa2.a:(.literal.* .text.*)"
    if anchor not in common_txt:
        raise RuntimeError(
            "Could not find `.irom0.text` archive placement anchor in eagle.app.v6.common.ld"
        )
    common_txt = common_txt.replace(anchor, anchor + "\n" + rust_irom_rule, 1)
    # Fix relative ROM linker include path when linking from `out_dir`
    rom_ld_abs = os.path.join(sdk_dir, "ld", "eagle.rom.addr.v6.ld")
    common_txt = common_txt.replace(
        'INCLUDE "../ld/eagle.rom.addr.v6.ld"', f'INCLUDE "{rom_ld_abs}"'
    )
    with open(local_common_ld, "w", encoding="utf-8") as f:
        f.write(common_txt)

    # 3. Compile the SDK Wi-Fi adapter and its optional panel UART transport.
    bridge_objects = []
    sources = ["sdk_bridge.c"]
    if "panel-link" in (args.features or "").replace(",", " ").split():
        sources.append("panel_uart.c")
    cflags = [
        gcc,
        "-c",
        "-std=gnu17",
        "-Os",
        "-g",
        "-Wpointer-arith",
        "-Wl,-EL",
        "-fno-inline-functions",
        "-nostdlib",
        "-mlongcalls",
        "-mtext-section-literals",
        "-falign-functions=4",
        "-ffunction-sections",
        "-fdata-sections",
        "-fno-exceptions",
        f"-D{sdk_variant}=1",
        "-DNONOSDK22x=1",
        "-DF_CPU=80000000L",
        "-DF_CRYSTAL=26000000",
        "-DLWIP_OPEN_SRC",
        "-DTCP_MSS=536",
        "-DLWIP_FEATURES=1",
        "-DLWIP_IPV6=0",
        "-DARDUINO=10819",
        *mmu_flags,
        f"-I{os.path.join(BOARD_DIR, 'csrc')}",
        f"-I{os.path.join(sdk_dir, 'include')}",
        f"-I{os.path.join(sdk_dir, 'lwip2', 'include')}",
    ]
    if args.no_credentials:
        cflags.insert(1, f"-ffile-prefix-map={Path(ROOT_DIR).resolve()}=/gienah")
        cflags.insert(1, f"-ffile-prefix-map={Path.home()}=/build")
    for source in sources:
        source_path = os.path.join(BOARD_DIR, "csrc", source)
        object_path = os.path.join(out_dir, f"{source}.o")
        subprocess.check_call([*cflags, source_path, "-o", object_path])
        bridge_objects.append(object_path)

    # 4. Link final ELF (`sdk_bridge.c.o` + `libgienah_esp8266_onboard_wifi.a` + NONOS SDK RF/lwIP2)
    libc_lib = os.path.join(gcc_root, "xtensa-lx106-elf", "lib")
    link_cmd = [
        gcc,
        "-g",
        "-Os",
        "-nostdlib",
        "-Wl,--no-check-sections",
        "-u",
        "app_entry",
        "-Wl,-static",
        f"-L{os.path.join(sdk_dir, 'lib')}",
        f"-L{os.path.join(sdk_dir, 'lib', sdk_variant)}",
        f"-L{out_dir}",
        f"-L{libc_lib}",
        f"-T{local_flash_ld}",
        "-Wl,--gc-sections",
        "-Wl,-wrap,system_restart_local",
        "-Wl,-wrap,spi_flash_read",
        "-o",
        out_elf,
        "-Wl,--start-group",
        "-lgcc",
        "-lc",
        "-lm",
        *bridge_objects,
        "-lhal",
        "-lphy",
        "-lpp",
        "-lnet80211",
        "-llwip2-536-feat",
        "-lwpa",
        "-lcrypto",
        "-lmain",
        "-lwps",
        "-lespnow",
        "-lsmartconfig",
        "-lairkiss",
        "-lwpa2",
        rust_archive,
        "-Wl,--end-group",
    ]
    subprocess.check_call(link_cmd)
    subprocess.check_call([size_tool, "-A", out_elf])

    # 5. Package bootable 4 MB DIO image (`eboot.elf` + app segments) via SDK `elf2bin.py`
    elf2bin_py = os.path.join(platform_dir, "tools", "elf2bin.py")
    eboot_elf = os.path.join(platform_dir, "bootloaders", "eboot", "eboot.elf")
    subprocess.check_call(
        [
            sys.executable,
            elf2bin_py,
            "--eboot",
            eboot_elf,
            "--app",
            out_elf,
            "--flash_mode",
            "dio",
            "--flash_freq",
            "40",
            "--flash_size",
            "4M",
            "--path",
            gcc_bin,
            "--out",
            out_bin,
        ]
    )
    # Keep Arduino's inner image intact. The OTA handoff rejects bare
    # images even if a user provided an otherwise valid checksum.
    image = add_container_footer(out_bin.read_bytes(), sdk=True)
    verify_container_footer(image, sdk=True)
    if len(image) > 960 * 1024:
        raise RuntimeError("SDK image exceeds staging capacity")
    out_bin.write_bytes(image)
    print(
        f"[Onboard-WiFi Build] SUCCESS -> {out_bin} ({os.path.getsize(out_bin) / 1024.0:.1f} KiB)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
