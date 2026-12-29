#!/usr/bin/env python3
"""Prepare a local, verified YB-BST01 0327 DMP image for development.

The manufacturer-supplied sources are compiled locally against a register and
memory simulator. No physical I2C device is opened and no bias self-test runs.
The extracted bytes and build scratch files belong under ignored target/ only.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

PROJECT_ROOT = Path(__file__).resolve().parents[2]
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))
DEFAULT_SOURCE = (
    Path.home()
    / "Downloads/亚博智能 STM32平衡小车20210913/1.平衡小车源码/STM32平衡车"
)
OUTPUT_DIR = PROJECT_ROOT / "target/yb-dmp"
SOURCE_HASHES = {
    "MPU6050/inv_mpu_dmp_motion_driver.c": "be026e218714619f285b70d5c11c2aa1afa72d6c3ebb69eecd5d14b3dc92367b",
    "MPU6050/inv_mpu_dmp_motion_driver.h": "fdbe32a2c6a0b6d61da074431329a2b4405bbc9c8863a3f533d2c70c3239b0c9",
    "MPU6050/inv_mpu.h": "6457dfb409da3bea8a7b37b7765dda5053b7e5c472ee3ea289687e0cbf680867",
    "MPU6050/dmpKey.h": "db5c13a463c86bec6f6d41ec9ab554e1ebdc7847c0d13f8033310afd5b497eb5",
    "MPU6050/dmpmap.h": "6f569724060bf9d6635d60540b6acef92bdfa3f85b73bf2d9ea1038a3e37fcd4",
    "MPU6050/inv_mpu.c": "c1ec0bf7b0e87b6db2b588a082b4e2ebb2e0178b3de48c1b2b622f82ca4345ec",
    "User/MPU6050.c": "a254c25217a489df818f91f34085637aaf3bbcbab8abaecfe0e3fb587c7b27a8",
    "Output/BST Balance 0327.hex": "ee45849dddb859ef01e2448117c7f0a2a97fd7d0007bfe246a40c4eee4e9220b",
}
RAW_HASH = "0058cbb783c93063c86edada212261037ecc2d216ca28aba05cb6b6b2136dcc3"
PATCHED_HASH = "fb8d068c8e452527d3e2872e2e6d278c171cf4c2ee3a056a547593e9c411caa1"
# The simulator's only dependencies on target-specific hardware headers.
HEADERS = {
    "stm32f10x.h": "#include <stdint.h>\n",
    "I2C.h": (
        "#include <stdint.h>\n"
        "int8_t i2cwrite(uint8_t, uint8_t, uint8_t, uint8_t *);\n"
        "int8_t i2cread(uint8_t, uint8_t, uint8_t, uint8_t *);\n"
    ),
    "delay.h": "#include <stdint.h>\nvoid delay_ms(uint32_t);\nvoid get_ms(unsigned long *);\n",
    "Time.h": "",
    "usart.h": "void PrintChar(char *);\n",
}

# Include the hash-locked DMP C inside the harness so its internal packet
# length can be checked. Compile inv_mpu.c separately: the official register
# configuration/firmware loader executes unchanged against the mock I2C bus.
HARNESS = r'''
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "I2C.h"
#include "inv_mpu_dmp_motion_driver.c"

static uint8_t registers[128], memory[12 * 256];
static unsigned patched_writes, upload_writes, upload_readbacks;
static unsigned long milliseconds;
static int loaded;

static void reset(void) {
    memset(registers, 0, sizeof(registers));
    registers[0x09] = 1;  // Simulated product revision 2: full accelerometer sensitivity.
    registers[0x75] = 0x68;
    registers[0x6b] = 0x40;
    memset(memory, 0, sizeof(memory));
}

static unsigned memory_offset(void) {
    return ((unsigned)registers[0x6d] << 8) | registers[0x6e];
}

static void check_transfer(uint8_t addr, uint8_t reg, uint8_t len, uint8_t *data) {
    assert(addr == 0x68 && len && data);
    assert((unsigned)reg + len <= sizeof(registers) || reg == 0x6f);
    if (reg == 0x6f) {
        assert(memory_offset() + len <= DMP_CODE_SIZE);
        assert((unsigned)registers[0x6e] + len <= 256);
    }
}

int8_t i2cwrite(uint8_t addr, uint8_t reg, uint8_t len, uint8_t *data) {
    check_transfer(addr, reg, len, data);
    if (reg == 0x6f) {
        memcpy(memory + memory_offset(), data, len);
        if (loaded) {
            ++patched_writes;
            printf("PATCH %04X %u\n", memory_offset(), len);
        } else {
            ++upload_writes;
        }
        registers[0x6e] += len;
    } else {
        if (reg != 0x6d) {
            printf("WRITE %02X", reg);
            for (unsigned i = 0; i < len; ++i) printf(" %02X", data[i]);
            putchar('\n');
        }
        if (reg == 0x6b && data[0] == 0x80) reset();
        else memcpy(registers + reg, data, len);
        // Hardware clears reset bits after completing the requested reset.
        if (reg == 0x6a) registers[reg] &= 0xf0;
    }
    return 0;
}

int8_t i2cread(uint8_t addr, uint8_t reg, uint8_t len, uint8_t *data) {
    check_transfer(addr, reg, len, data);
    if (reg == 0x6f) {
        memcpy(data, memory + memory_offset(), len);
        registers[0x6e] += len;
        if (!loaded) ++upload_readbacks;
    } else {
        memcpy(data, registers + reg, len);
    }
    return 0;
}

void delay_ms(uint32_t ms) { milliseconds += ms; printf("DELAY %u\n", ms); }
void get_ms(unsigned long *ms) { *ms = milliseconds; }
void PrintChar(char *s) { fprintf(stderr, "unexpected manufacturer diagnostic: %s\n", s); abort(); }

static void emit_image(const char *path) {
    FILE *file = fopen(path, "wb");
    assert(file);
    assert(fwrite(memory, 1, DMP_CODE_SIZE, file) == DMP_CODE_SIZE);
    assert(fclose(file) == 0);
}

int main(int argc, char **argv) {
    assert(argc == 3);
    // Matrix/feature expression extracted from the hash-locked User/MPU6050.c.
    signed char orientation[9] = {ORIENTATION};
    unsigned short mask = FEATURE_MASK;

    assert(mpu_init() == 0);
    assert(mpu_set_sensors(INV_XYZ_GYRO | INV_XYZ_ACCEL) == 0);
    assert(mpu_configure_fifo(INV_XYZ_GYRO | INV_XYZ_ACCEL) == 0);
    assert(mpu_set_sample_rate(DEFAULT_MPU_HZ) == 0);
    assert(dmp_load_motion_driver_firmware() == 0);
    assert(upload_writes == (DMP_CODE_SIZE + 15) / 16);
    assert(upload_readbacks == upload_writes);
    assert(!memcmp(memory, dmp_memory, DMP_CODE_SIZE));
    emit_image(argv[1]);
    loaded = 1;
    assert(dmp_set_orientation(inv_orientation_matrix_to_scalar(orientation)) == 0);
    assert(dmp_enable_feature(mask) == 0);
    assert(dmp_set_fifo_rate(DEFAULT_MPU_HZ) == 0);
    assert(dmp.orient == 0xac && dmp.feature_mask == 0x17b);
    assert(sStartAddress == 0x400 && dmp.packet_length == 32 && dmp.fifo_rate == 100);
    assert(patched_writes > 0 && memcmp(memory, dmp_memory, DMP_CODE_SIZE));
    // run_self_test() intentionally omitted: its result is device-specific.
    emit_image(argv[2]);
    puts("STAGE DMP_ENABLE");
    assert(mpu_set_dmp_state(1) == 0);
    assert(registers[0x19] == 4 && registers[0x1a] == 2);
    assert(registers[0x1b] == 0x18 && registers[0x1c] == 0);
    assert(registers[0x6b] == 1 && registers[0x6c] == 0);
    assert(registers[0x37] == 0x80 && registers[0x38] == 2);
    assert(registers[0x70] == 4 && registers[0x71] == 0);
    assert(registers[0x6a] == 0xc0 && registers[0x23] == 0);
    printf("INFO %u %u %u %u %u %u %u %u\n",
           DMP_CODE_SIZE, sStartAddress, DMP_SAMPLE_RATE, dmp.fifo_rate,
           dmp.packet_length, dmp.orient, dmp.feature_mask, patched_writes);
    return 0;
}
'''


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def verify_sources(source: Path) -> None:
    for relative, expected in SOURCE_HASHES.items():
        actual = sha256((source / relative).read_bytes())
        if actual != expected:
            raise ValueError(f"source hash mismatch: {relative}\nexpected {expected}\nactual {actual}")


def official_image(path: Path) -> tuple[int, bytes]:
    """Read the hash-locked official Intel HEX without any device access."""
    memory: dict[int, int] = {}
    base = 0
    for line in path.read_text().splitlines():
        record = bytes.fromhex(line[1:])
        length, address, kind = record[0], int.from_bytes(record[1:3], "big"), record[3]
        data = record[4:-1]
        if not line.startswith(":") or length != len(data) or sum(record) % 256:
            raise ValueError("invalid official Intel HEX record")
        if kind == 0:
            memory.update((base + address + i, value) for i, value in enumerate(data))
        elif kind in (2, 4):
            base = int.from_bytes(data, "big") << (4 if kind == 2 else 16)
        elif kind == 1:
            break
    start = min(memory)
    return start, bytes(memory.get(i, 0xff) for i in range(start, max(memory) + 1))


def prepare(source: Path, compiler: str) -> dict:
    verify_sources(source)
    config = (source / "User/MPU6050.c").read_bytes().decode("gb18030")
    orientation = re.search(r"gyro_orientation\[9\]\s*=\s*\{([^}]+)}", config).group(1)
    feature_mask = re.search(r"dmp_enable_feature\(([^)]+)\)", config).group(1)
    harness = HARNESS.replace("ORIENTATION", orientation).replace("FEATURE_MASK", feature_mask)
    OUTPUT_DIR.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="host-c-", dir=OUTPUT_DIR) as scratch:
        scratch = Path(scratch)
        for name, header in HEADERS.items():
            (scratch / name).write_text(header)
        (scratch / "replay.c").write_text(harness)
        driver = source / "MPU6050"
        executable = scratch / "replay"
        subprocess.run(
            [compiler, "-std=c99", "-O0", "-I", str(scratch), "-I", str(driver),
             str(scratch / "replay.c"), str(driver / "inv_mpu.c"),
             "-lm", "-o", str(executable)],
            check=True,
        )
        raw_file, patched_file = scratch / "raw.bin", scratch / "patched.bin"
        result = subprocess.run(
            [str(executable), str(raw_file), str(patched_file)],
            text=True, capture_output=True, check=True,
        )
        raw, patched = raw_file.read_bytes(), patched_file.read_bytes()
        if len(raw) != 3062 or len(patched) != len(raw) or sha256(raw) != RAW_HASH:
            raise ValueError("unexpected manufacturer DMP image")
        base, official = official_image(source / "Output/BST Balance 0327.hex")
        if official.count(raw) != 1 or base + official.find(raw) != 0x080097c8:
            raise ValueError("original DMP image does not match official 0327 HEX")
        info = next(line for line in result.stdout.splitlines() if line.startswith("INFO "))
        size, start, sample, fifo, packet, orient, mask, writes = map(int, info.split()[1:])
        changes = sum(a != b for a, b in zip(raw, patched))
        if writes != 28 or changes != 53 or sha256(patched) != PATCHED_HASH:
            raise ValueError("unexpected configured DMP image or patch sequence")
        metadata = {
            "source_hashes": SOURCE_HASHES,
            "raw_sha256": sha256(raw), "patched_sha256": sha256(patched),
            "official_raw_flash_address": hex(base + official.find(raw)),
            "size": size, "start_address": hex(start), "sample_hz": sample,
            "fifo_hz": fifo, "packet_bytes": packet, "orientation": hex(orient),
            "feature_mask_including_pedometer": hex(mask),
            "patch_writes": writes, "changed_bytes": changes,
            "self_test": "device-specific on STM32 at reset, never baked into this image",
            "register_trace": "dmp-0327-registers.txt",
        }
        (OUTPUT_DIR / "dmp-0327.bin").write_bytes(patched)
        (OUTPUT_DIR / "dmp-0327-registers.txt").write_text(result.stdout)
        (OUTPUT_DIR / "dmp-0327.json").write_text(json.dumps(metadata, indent=2) + "\n")
        return metadata


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=DEFAULT_SOURCE)
    parser.add_argument("--cc", default="cc", help="local host C compiler")
    args = parser.parse_args()
    metadata = prepare(args.source.resolve(), args.cc)
    print(json.dumps(metadata, indent=2))
    print(OUTPUT_DIR / "dmp-0327.bin")


if __name__ == "__main__":
    main()
