#!/usr/bin/env python3
"""Host-only oracle for the vendor YB-BST01 / BST Balance 0327 C controller.

The vendor sources are read from a local kit at build time, never vendored.
The active SysTick handler and its control functions are compiled unchanged
with small mocked GPIO/TIM peripherals.  No hardware or serial ports are used.

One OracleSample is a sample at a 5 ms control tick in *vendor coordinates*:
Roll/Pitch in degrees, FIFO gyro[0] in signed hardware LSB, TIM3/TIM4 raw
signed counter deltas (not M1/M2 forward-normalized), and the actual
BST_fBluetoothSpeed/DirectionNew globals.  The oracle begins at power-on
state, calls CarUpstandInit, and executes the vendor's motor update before
its every-eighth-tick velocity PI update.  A sample with reset=True starts
a fresh native process; reset_pid=True invokes the distinct vendor ResetPID.

Default ultrasonic='disabled' deliberately leaves the ultrasound term zero
for comparison against the no-sonar Gienah firmware. ultrasonic='factory'
models the vendor neutral CarStateOut between interrupts, Echo timing supplied
as TIM1 counts, and its actual chaoshengbo branch. With the module absent
(echo_ticks=0) it injects -300 into the velocity integrator every 40 ms while
neutral, even though the main loop clears the extra term between interrupts.

The results report the actual post-protection CCRs and PB12..15 levels;
m1_signed_permille = signed CH4 duty, m2_signed_permille = signed CH3 duty,
both clipped to 1000 like a 1000-count timer.  These are electrical pin
commands, independent of motor installation or user polarity settings.
"""

from __future__ import annotations

import argparse
import csv
import functools
import hashlib
import io
import json
import math
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Iterable, Mapping

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)
DEFAULT_VENDOR_ROOT = (
    Path.home()
    / "Downloads"
    / "亚博智能 STM32平衡小车20210913"
    / "1.平衡小车源码"
    / "STM32平衡车"
)

MACROS = (
    "CAR_ZERO_ANGLE",
    "CAR_POSITION_SET",
    "CAR_SPEED_SET",
    "CAR_POSITION_MAX",
    "CAR_POSITION_MIN",
    "MOTOR_OUT_DEAD_VAL",
    "MOTOR_OUT_MAX",
    "MOTOR_OUT_MIN",
)
CONTROL_FUNCTIONS = (
    "CarUpstandInit",
    "ResetPID",
    "AngleControl",
    "SetMotorVoltageAndDirection",
    "MotorOutput",
    "GetMotorPulse",
    "SpeedControl",
    "chaoshengbo",
)
SYSTICK_CALLS = (
    "GetMotorPulse",
    "AngleControl",
    "MotorOutput",
    "UltrasonicWave_StartMeasure",
    "chaoshengbo",
    "SpeedControl",
)
GAIN_SYMBOLS = (
    "BST_fCarAngle_P",
    "BST_fCarAngle_D",
    "BST_fCarSpeed_P",
    "BST_fCarSpeed_I",
)


@dataclass(frozen=True)
class OracleSample:
    roll_deg: float
    pitch_deg: float
    gyro_x_lsb: int
    tim3_delta: int
    tim4_delta: int
    bluetooth_speed: float = 0.0
    bluetooth_direction: float = 0.0
    reset: bool = False
    reset_pid: bool = False
    echo_ticks: int = 0

    def checked(self) -> OracleSample:
        for name, low, high in (
            ("roll_deg", -180.0, 180.0),
            ("pitch_deg", -90.0, 90.0),
            ("bluetooth_speed", -32768.0, 32767.0),
            ("bluetooth_direction", -32768.0, 32767.0),
        ):
            value = getattr(self, name)
            if not math.isfinite(value) or not low <= value <= high:
                raise ValueError(f"{name} outside [{low}, {high}]: {value!r}")
        for name in ("gyro_x_lsb", "tim3_delta", "tim4_delta"):
            value = getattr(self, name)
            if isinstance(value, bool) or not isinstance(value, int) or not -32768 <= value <= 32767:
                raise ValueError(f"{name} must be a signed 16-bit integer: {value!r}")
        if (
            isinstance(self.echo_ticks, bool)
            or not isinstance(self.echo_ticks, int)
            or not 0 <= self.echo_ticks <= 65535
        ):
            raise ValueError(f"echo_ticks must be a u16: {self.echo_ticks!r}")
        if type(self.reset) is not bool or type(self.reset_pid) is not bool:
            raise ValueError("reset and reset_pid must be booleans")
        return self


@dataclass(frozen=True)
class OracleStep:
    """Values sampled *after* a complete vendor SysTick.

    left_out and right_out retain the vendor's variable names: left means
    CH3/M2, right means CH4/M1. tim3_pulse and tim4_pulse reflect GetMotorPulse:
    respectively the signed TIM3 delta and the signed negated TIM4 delta.
    """

    tick: int
    angle_out: float
    speed_out_used: float
    speed_out_next: float
    speed_updated: bool
    filtered_speed: float
    position: float
    left_out: float
    right_out: float
    ccr3: int
    ccr4: int
    pb12_15: int
    m1_signed_permille: int
    m2_signed_permille: int
    stopflag: int
    kp: float
    kd: float
    vp: float
    vi: float
    ultrasonic_bias: float
    tim3_pulse: int
    tim4_pulse: int

    @classmethod
    def from_csv(cls, row: Mapping[str, str]) -> OracleStep:
        integer_fields = {
            "tick",
            "ccr3",
            "ccr4",
            "pb12_15",
            "m1_signed_permille",
            "m2_signed_permille",
            "stopflag",
            "tim3_pulse",
            "tim4_pulse",
        }
        values = {
            field: (
                bool(int(value))
                if field == "speed_updated"
                else int(value)
                if field in integer_fields
                else float(value)
            )
            for field, value in row.items()
        }
        return cls(**values)


def find_vendor_root(vendor_root: Path | str | None = None) -> Path:
    root = Path(
        vendor_root or os.environ.get("GIENAH_BALANCE_VENDOR_ROOT") or DEFAULT_VENDOR_ROOT
    ).expanduser()
    if root.name == "User":
        root = root.parent
    required = ("upstandingcar.c", "upstandingcar.h", "motor.c", "stm32f10x_it.c")
    if not all((root / "User" / name).is_file() for name in required):
        raise FileNotFoundError(
            f"No vendor User sources at {root}. "
            "Set GIENAH_BALANCE_VENDOR_ROOT to the original STM32平衡车 project."
        )
    return root.resolve()


def _code_only(text: str) -> str:
    # Keep string and char literals intact and preserve line boundaries and
    # preprocessor directives. A commented-out alternate handler is not code.
    token = re.compile(r'''//[^\n]*|/\*[\s\S]*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*' ''', re.X)
    return token.sub(
        lambda m: "".join("\n" if c == "\n" else " " for c in m[0])
        if m[0].startswith(("//", "/*"))
        else m[0],
        text,
    )


def _function(
    code: str, name: str, *, active_systick: bool = False, return_type: str = "void"
) -> str:
    pattern = re.compile(
        rf"(?m)^[ \t]*(?:static\s+)?{re.escape(return_type)}\s+{re.escape(name)}\s*\([^;{{}}]*\)\s*\{{"
    )
    matches = list(pattern.finditer(code))
    if active_systick:
        # This vendor file has two active/inactive definitions. Require the
        # Keil-selected #if 1 arm explicitly instead of silently selecting
        # the first textual definition from an arbitrary revision.
        matches = [
            m for m in matches
            if re.search(r"(?m)^\s*#if\s+1\s*\n[\t ]*$", code[: m.start()])
        ]
    if len(matches) != 1:
        raise ValueError(f"Expected one selected definition for {name}, found {len(matches)}")
    match = matches[0]
    start = match.start()
    brace = match.end() - 1
    depth = 0
    for i in range(brace, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return code[start : i + 1].strip() + "\n"
    raise ValueError(f"Unclosed C function {name}")


def _call_order(code: str, names: tuple[str, ...]) -> None:
    positions = []
    for name in names:
        match = re.search(rf"\b{name}\s*\(", code)
        if not match:
            raise ValueError(f"Expected {name} call in vendor SysTick")
        positions.append(match.start())
    if positions != sorted(positions):
        raise ValueError("Vendor SysTick call order is different from the 0327 reference")


def _source_model(root: Path) -> tuple[str, int, dict[str, object]]:
    raw = {
        name: (root / "User" / name).read_bytes()
        for name in ("upstandingcar.c", "upstandingcar.h", "motor.c", "stm32f10x_it.c")
    }
    source = {name: _code_only(data.decode("gb18030")) for name, data in raw.items()}
    ctrl, header, motor, irq = (
        source[name] for name in ("upstandingcar.c", "upstandingcar.h", "motor.c", "stm32f10x_it.c")
    )
    macros: list[str] = []
    for name in MACROS:
        match = re.search(rf"(?m)^\s*#define\s+{name}\s+[^\n]+", header)
        if not match:
            raise ValueError(f"Vendor header no longer defines {name}")
        macros.append(match[0].strip())

    start = re.search(r"(?m)^\s*u8\s+newLineReceived\s*=", ctrl)
    end = re.search(r"(?m)^\s*void\s+SendAutoUp\(void\)\s*;", ctrl)
    if start is None or end is None or end.start() < start.start():
        raise ValueError("Cannot locate the vendor globals")
    globals_c = ctrl[start.start() : end.start()]
    functions = {name: _function(ctrl, name) for name in CONTROL_FUNCTIONS}
    # Preserve the vendor's signed-float-cast domain. C's float->i16
    # conversion is undefined once the truncated integer cannot fit. Guard
    # the very values the extracted MotorOutput would cast, without changing
    # the in-range execution or inventing a Keil overflow policy.
    expressions = []
    for name in ("BST_fLeftMotorOut", "BST_fRightMotorOut"):
        found = re.search(rf"\b{name}\s*=\s*([^;]+);", functions["MotorOutput"])
        if found is None:
            raise ValueError(f"Cannot locate {name} in MotorOutput")
        expressions.append(found[1].strip())
    systick = _function(irq, "SysTick_Handler", active_systick=True)
    _call_order(systick, SYSTICK_CALLS)
    speed_count = re.search(r"BST_u8SpeedControlCount\s*>=\s*8\b", systick)
    if speed_count is None:
        raise ValueError("Vendor reference velocity loop does not use eight ticks")
    timer = _function(motor, "TIM2_Mode_Config")
    period = re.search(r"TIM_TimeBaseStructure\.TIM_Period\s*=\s*(\d+)\s*;", timer)
    prescaler = re.search(r"TIM_TimeBaseStructure\.TIM_Prescaler\s*=\s*0\s*;", timer)
    if (
        period is None
        or prescaler is None
        or "TIM_OCMode_PWM1" not in timer
        or "TIM_OCPolarity_High" not in timer
        or "TIM_OC3Init" not in timer
        or "TIM_OC4Init" not in timer
    ):
        raise ValueError("Unexpected TIM2 PWM mode or pin mapping in vendor source")
    pwm_period = int(period[1]) + 1
    if pwm_period != 1000:
        raise ValueError(f"Vendor reference does not use 1000 PWM counts: {pwm_period}")

    # Avoid embedding or redistributing the whole project. Only selected
    # constants, the file's variable declarations and control routines enter
    # the generated native translation unit under target/yb-oracle.
    native = "\n".join(
        [
            C_SHIM,
            f"#define PWM_PERIOD {pwm_period}",
            *macros,
            globals_c,
            *functions.values(),
            f"""
static void guarded_motor_output(void) {{
    float left = {expressions[0]};
    float right = {expressions[1]};
    if (!isfinite(left) || !isfinite(right)
        || left <= -32769.0f || left >= 32768.0f
        || right <= -32769.0f || right >= 32768.0f) {{
        fprintf(stderr, "vendor float-to-s16 overflow before MotorOutput: %g %g\\n",
                (double)left, (double)right);
        exit(3);
    }}
    MotorOutput();
}}
#define MotorOutput guarded_motor_output
""",
            systick,
            "#undef MotorOutput",
            C_MAIN,
        ]
    )
    metadata: dict[str, object] = {
        "vendor_root": str(root),
        "sources_sha256": {
            name: hashlib.sha256(data).hexdigest() for name, data in sorted(raw.items())
        },
        "pwm_period_counts": pwm_period,
        "control_tick_ms": 5,
        "velocity_ticks": 8,
    }
    gains = {}
    for name in GAIN_SYMBOLS:
        found = re.search(rf"\bfloat\s+{name}\s*=\s*([-+0-9.eE]+)\s*;", globals_c)
        if found is None:
            raise ValueError(f"Cannot locate vendor initialized gain {name}")
        # Match the binary32 produced by the actual C definition.
        gains[name] = struct.unpack("<f", struct.pack("<f", float(found[1])))[0]
    metadata["default_gains"] = gains
    reset = re.search(r"\bconst\s+double\s+PID_Original\[4\]\s*=\s*\{([^}]+)\}", globals_c)
    if reset is None:
        raise ValueError("Cannot locate the vendor ResetPID coefficients")
    reset_values = [float(value.strip()) for value in reset[1].split(",")]
    if len(reset_values) != len(GAIN_SYMBOLS):
        raise ValueError("Unexpected number of vendor ResetPID coefficients")
    metadata["reset_pid_gains"] = dict(zip(GAIN_SYMBOLS, reset_values))
    return native, pwm_period, metadata


C_SHIM = r"""
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <math.h>
#include <float.h>
#include <limits.h>

_Static_assert(CHAR_BIT == 8 && sizeof(short) == 2 && sizeof(int) == 4,
               "Vendor requires 8-bit bytes, 16-bit short, 32-bit int");
_Static_assert(FLT_RADIX == 2 && FLT_MANT_DIG == 24 && DBL_MANT_DIG == 53,
               "Vendor arithmetic requires IEEE binary32/binary64");

/* POSIX math.h exports Bessel y1, unlike the vendor Keil headers. */
#define y1 vendor_parameter_y1

typedef uint8_t u8;
typedef uint16_t u16;
typedef int16_t s16;
typedef int32_t s32;
enum { GPIOB, GPIOC };
enum { TIM1 = 1, TIM2, TIM3, TIM4 };
enum {
    GPIO_Pin_12 = 1U << 12, GPIO_Pin_13 = 1U << 13,
    GPIO_Pin_14 = 1U << 14, GPIO_Pin_15 = 1U << 15
};

static float Roll, Pitch;
static short gyro[3], accel[3];
static unsigned gpio_port[2] = {0xf000U, 0};
static uint16_t timer_count[5];
static uint16_t ccr3, ccr4;

static void GPIO_SetBits(unsigned port, unsigned pins) {
    gpio_port[port] |= pins;
}
static void GPIO_ResetBits(unsigned port, unsigned pins) {
    gpio_port[port] &= ~pins;
}
static uint16_t TIM_GetCounter(unsigned timer) {
    return timer_count[timer];
}
static void TIM_SetCounter(unsigned timer, uint16_t count) {
    timer_count[timer] = count;
}
static void TIM_SetCompare3(unsigned timer, uint16_t val) {
    (void)timer; ccr3 = val;
}
static void TIM_SetCompare4(unsigned timer, uint16_t val) {
    (void)timer; ccr4 = val;
}
/* Echo timer counts are the deterministic input supplied by the caller.
 * GPIO+interrupt pulse timing has no role in this host control oracle. */
static void UltrasonicWave_StartMeasure(void) {}
"""


C_MAIN = r"""
static int signed_duty(uint16_t ccr, unsigned positive_pin) {
    unsigned count = ccr < PWM_PERIOD ? ccr : PWM_PERIOD;
    int duty = (int)(count * 1000U / PWM_PERIOD);
    return gpio_port[GPIOB] & positive_pin ? duty : -duty;
}

int main(void) {
    float roll, pitch, speed, direction;
    int gx, delta3, delta4;
    unsigned reset_pid, echo, factory_sonar;
    unsigned tick = 0;
    CarUpstandInit();
    puts("tick,angle_out,speed_out_used,speed_out_next,speed_updated,filtered_speed,"
         "position,left_out,right_out,ccr3,ccr4,pb12_15,m1_signed_permille,"
         "m2_signed_permille,stopflag,kp,kd,vp,vi,ultrasonic_bias,tim3_pulse,tim4_pulse");
    while (1) {
        int n = scanf("%f %f %d %d %d %f %f %u %u %u",
                      &roll, &pitch, &gx, &delta3, &delta4, &speed, &direction,
                      &reset_pid, &echo, &factory_sonar);
        if (n == EOF) return 0;
        if (n != 10) {
            fprintf(stderr, "malformed oracle input record\n");
            return 2;
        }
        Roll = roll;
        Pitch = pitch;
        gyro[0] = (short)gx;
        timer_count[TIM3] = (u16)delta3;
        timer_count[TIM4] = (u16)delta4;
        timer_count[TIM1] = (u16)echo;
        BST_fBluetoothSpeed = speed;
        BST_fBluetoothDirectionNew = direction;
        if (reset_pid) ResetPID();
        /* Direct command globals represent the post-main-loop state.
         * Stock STOP clears its extra term; stock moving commands suppress
         * new ultrasound processing. The no-sonar target forces zero. */
        if (!factory_sonar) {
            fchaoshengbo = 0;
            chaoflag = 1;
        } else if (speed == 0 && direction == 0) {
            fchaoshengbo = 0;
            chaoflag = 0;
        } else {
            chaoflag = 1;
        }
        float used = BST_fSpeedControlOutNew;
        unsigned speed_updated = BST_u8SpeedControlCount == 7;
        SysTick_Handler();
        ++tick;
        printf("%u,%.17g,%.17g,%.17g,%u,%.17g,%.17g,%.17g,%.17g,%u,%u,%u,%d,%d,%d,"
               "%.17g,%.17g,%.17g,%.17g,%.17g,%d,%d\n",
               tick, (double)BST_fAngleControlOut, (double)used,
               (double)BST_fSpeedControlOutNew, speed_updated,
               (double)BST_fCarSpeedOld, (double)BST_fCarPosition,
               (double)BST_fLeftMotorOut, (double)BST_fRightMotorOut,
               (unsigned)ccr3, (unsigned)ccr4, gpio_port[GPIOB] & 0xf000U,
               signed_duty(ccr4, GPIO_Pin_12), signed_duty(ccr3, GPIO_Pin_15),
               stopflag, (double)BST_fCarAngle_P, (double)BST_fCarAngle_D,
               (double)BST_fCarSpeed_P, (double)BST_fCarSpeed_I,
               (double)fchaoshengbo, (int)BST_s16LeftMotorPulse, (int)BST_s16RightMotorPulse);
    }
}
"""


def _keil_decompress1(data: bytes, size: int) -> bytes:
    """Decode ARMCC __decompress1 scatterloading for the 0327 AXF.

    The 0327 binary uses an initial 120-byte RLE/LZ-compressed RW section
    expanded to 532 bytes. The format is confirmed from its decompressor
    disassembly: low 3 bits encode literal count+1 (or extra byte), high
    nibble encodes run length (or extra byte), bit 3 selects backward-copy
    run length+2 instead of zero fill. Overlapping back-references are valid.
    """
    cursor = 0
    out = bytearray()

    def take() -> int:
        nonlocal cursor
        if cursor >= len(data):
            raise ValueError("Truncated ARMCC decompressor stream")
        value = data[cursor]
        cursor += 1
        return value

    while len(out) < size:
        header = take()
        literal = header & 7 or take()
        run = header >> 4 or take()
        if literal == 0:
            raise ValueError("Invalid ARMCC literal length")
        literal -= 1
        if cursor + literal > len(data):
            raise ValueError("Truncated ARMCC literal")
        out.extend(data[cursor : cursor + literal])
        cursor += literal
        if header & 8:
            back = take()
            if back == 0 or back > len(out):
                raise ValueError("Invalid ARMCC back-reference")
            for _ in range(run + 2):
                out.append(out[-back])
        else:
            out.extend(bytes(run))
        if len(out) > size:
            raise ValueError("ARMCC stream expands past its region size")
    return bytes(out)


def _read_elf_symbols(path: Path, names: tuple[str, ...]) -> dict[str, bytes]:
    """Read initialized ELF32 little-endian data, including packed ARMCC RW."""
    blob = path.read_bytes()
    if blob[:6] != b"\x7fELF\x01\x01":
        raise ValueError(f"Expected a little-endian ELF32 AXF: {path}")
    phoff, shoff = struct.unpack_from("<II", blob, 28)
    phsize, phcount, shsize, count = struct.unpack_from("<4H", blob, 42)
    if shsize != 40 or shoff + shsize * count > len(blob):
        raise ValueError(f"Invalid AXF section headers: {path}")
    if phsize != 32 or phoff + phsize * phcount > len(blob):
        raise ValueError(f"Invalid AXF program headers: {path}")
    sections = [
        struct.unpack_from("<10I", blob, shoff + i * shsize) for i in range(count)
    ]
    segments = [
        struct.unpack_from("<8I", blob, phoff + i * phsize) for i in range(phcount)
    ]
    symbols: dict[str, tuple[int, int, int]] = {}
    for table in sections:
        if table[1] != 2:  # SHT_SYMTAB
            continue
        _, _, _, _, off, size, strings, _, _, entsize = table
        if not 0 <= strings < count or entsize != 16 or off + size > len(blob):
            raise ValueError(f"Invalid AXF symbol table: {path}")
        st = sections[strings]
        string_data = blob[st[4] : st[4] + st[5]]
        for cursor in range(off, off + size, entsize):
            name_off, value, symbol_size, _, _, index = struct.unpack_from("<IIIBBH", blob, cursor)
            end = string_data.find(b"\0", name_off)
            if end < 0:
                raise ValueError("Invalid AXF symbol name")
            name = string_data[name_off:end].decode("ascii", errors="replace")
            if name and 0 < index < count:
                symbols[name] = (value, symbol_size, index)

    def section_bytes(value: int, length: int) -> bytes | None:
        for section in sections:
            addr, offset, size = section[3:6]
            displacement = value - addr
            if section[1] == 1 and section[2] & 2 and 0 <= displacement <= size - length:
                return blob[offset + displacement : offset + displacement + length]
        return None

    packed_regions: list[tuple[int, bytes]] = []
    markers = ("Region$$Table$$Base", "Region$$Table$$Limit", "__decompress1")
    if all(name in symbols for name in markers):
        base, limit, handler = (symbols[name][0] for name in markers)
        regions = section_bytes(base, limit - base)
        if regions is None or len(regions) % 16:
            raise ValueError("Invalid ARMCC scatterloading region table")
        for src, dest, size, function in struct.iter_unpack("<4I", regions):
            if function & ~1 != handler & ~1:
                continue
            # The packed bytes use a flash load address even though the
            # section table assigns the RW region its RAM execute address.
            for kind, off, _, load_addr, file_size, _, _, _ in segments:
                delta = src - load_addr
                if kind == 1 and 0 <= delta < file_size and off + file_size <= len(blob):
                    payload = blob[off + delta : off + file_size]
                    packed_regions.append((dest, _keil_decompress1(payload, size)))
                    break
            else:
                raise ValueError("ARMCC compressed region payload is missing")

    result = {}
    for name in names:
        if name not in symbols:
            continue
        value, size, index = symbols[name]
        # Prefer the recovered RAM region even when a symbol happened to
        # lie inside the smaller compressed section's address range.
        for addr, data in packed_regions:
            if 0 <= value - addr <= len(data) - size:
                result[name] = data[value - addr : value - addr + size]
                break
        else:
            section = sections[index]
            addr, offset, section_size = section[3:6]
            displacement = value - addr
            if section[1] != 1 or not 0 <= displacement <= section_size - size:
                raise ValueError(f"AXF symbol {name} outside its initialized section")
            result[name] = blob[offset + displacement : offset + displacement + size]
    return result


def _verify_hex_matches_axf(root: Path, axf: Path, metadata: dict[str, object]) -> None:
    path = root / "Output" / "BST Balance 0327.hex"
    if not path.is_file():
        metadata["hex_check"] = "Vendor HEX missing"
        return
    actual: dict[int, int] = {}
    upper = 0
    eof = False
    for number, line in enumerate(path.read_text(encoding="ascii").splitlines(), 1):
        if not line.startswith(":") or eof:
            raise ValueError(f"Invalid vendor HEX record {number}")
        record = bytes.fromhex(line[1:])
        if len(record) < 5 or len(record) != record[0] + 5 or sum(record) % 256:
            raise ValueError(f"Invalid vendor HEX checksum or length on record {number}")
        _, high, low, kind, *tail = record
        addr = high << 8 | low
        data = bytes(tail[:-1])
        if kind == 0:
            for index, byte in enumerate(data):
                physical = upper + addr + index
                if physical in actual:
                    raise ValueError(f"Overlapping vendor HEX data at {physical:#x}")
                actual[physical] = byte
        elif kind == 1 and not data and addr == 0:
            eof = True
        elif kind == 4 and len(data) == 2 and addr == 0:
            upper = int.from_bytes(data, "big") << 16
        elif kind == 2 and len(data) == 2 and addr == 0:
            upper = int.from_bytes(data, "big") << 4
        elif kind in (3, 5) and len(data) == 4 and addr == 0:
            # Start-address records do not contain programmed flash bytes.
            continue
        else:
            raise ValueError(f"Unsupported vendor HEX record {number}: {kind}")
    if not eof or not actual:
        raise ValueError("Vendor HEX has no complete data image")

    blob = axf.read_bytes()
    (phoff,) = struct.unpack_from("<I", blob, 28)
    phsize, phcount = struct.unpack_from("<HH", blob, 42)
    if phsize != 32 or phoff + phsize * phcount > len(blob):
        raise ValueError("Invalid AXF program headers")
    expected: dict[int, int] = {}
    for i in range(phcount):
        kind, offset, _, load, size, _, _, _ = struct.unpack_from("<8I", blob, phoff + i * phsize)
        if kind != 1:
            continue
        if offset + size > len(blob):
            raise ValueError("Truncated AXF loadable segment")
        expected.update((load + index, byte) for index, byte in enumerate(blob[offset : offset + size]))
    if expected != actual:
        raise ValueError("Vendor HEX programmable bytes disagree with AXF loadable segments")
    metadata["hex_sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
    metadata["hex_check"] = "Intel HEX checksums, EOF and loaded flash bytes match AXF"
    metadata["hex_loaded_bytes"] = len(actual)


def _verify_axf(root: Path, metadata: dict[str, object]) -> None:
    axf = root / "Output" / "BST Balance 0327.axf"
    if not axf.is_file():
        metadata["axf_check"] = "AXF missing; source-only reference"
        return
    found = _read_elf_symbols(axf, GAIN_SYMBOLS + ("PID_Original",))
    if set(found) != set(GAIN_SYMBOLS) | {"PID_Original"}:
        raise ValueError("Vendor AXF is missing initialized gain symbols")
    actual = {name: struct.unpack("<f", found[name])[0] for name in GAIN_SYMBOLS}
    if actual != metadata["default_gains"]:
        raise ValueError(f"Vendor AXF gains differ from sources: {actual}")
    reset = struct.unpack("<4d", found["PID_Original"])
    metadata["axf_sha256"] = hashlib.sha256(axf.read_bytes()).hexdigest()
    actual_reset = dict(zip(GAIN_SYMBOLS, reset))
    if actual_reset != metadata["reset_pid_gains"]:
        raise ValueError(f"Vendor AXF ResetPID gains differ from sources: {actual_reset}")
    metadata["axf_check"] = "Initial and ResetPID gain constants match source (including unpacked ARMCC RW)"
    _verify_hex_matches_axf(root, axf, metadata)
    objdump = shutil.which("llvm-objdump")
    if objdump is None:
        brew = Path("/opt/homebrew/opt/llvm/bin/llvm-objdump")
        if brew.is_file():
            objdump = str(brew)
    if objdump is None:
        metadata["axf_check"] += "; llvm-objdump unavailable, call order checked in source"
        return
    disasm = subprocess.run(
        [objdump, "-d", "--triple=thumbv7m-none-eabi", "--disassemble-symbols=SysTick_Handler", str(axf)],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    positions = [disasm.find(f"<{name}>") for name in SYSTICK_CALLS]
    if any(p < 0 for p in positions) or positions != sorted(positions):
        raise ValueError("Vendor AXF SysTick calls differ from the selected C definition")
    metadata["axf_check"] += "; SysTick call order matches AXF disassembly"


class BalanceOracle:
    """Compile and batch-run the local vendor controller with the host C compiler."""

    def __init__(
        self,
        vendor_root: Path | str | None = None,
        build_dir: Path | str | None = None,
        *,
        ultrasonic: str = "disabled",
        cc: str = "clang",
    ):
        if ultrasonic not in ("disabled", "factory"):
            raise ValueError("ultrasonic must be 'disabled' or 'factory'")
        self.ultrasonic = ultrasonic
        root = find_vendor_root(vendor_root)
        native, _, self.metadata = _source_model(root)
        _verify_axf(root, self.metadata)
        self.metadata["ultrasonic"] = ultrasonic

        folder = Path(build_dir or ROOT / "target" / "yb-oracle").resolve()
        folder.mkdir(parents=True, exist_ok=True)
        # Different invocations may run in parallel. Each generated source
        # has its own output directory; no vendor files are modified.
        self.build_path = Path(tempfile.mkdtemp(prefix="oracle-", dir=folder))
        c_file = self.build_path / "reference.c"
        self.executable = self.build_path / "reference"
        c_file.write_text(native, encoding="utf-8")
        result = subprocess.run(
            [
                cc,
                "-std=c11",
                "-O0",
                "-ffp-contract=off",
                "-fno-fast-math",
                str(c_file),
                "-o",
                str(self.executable),
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            raise RuntimeError(f"Host vendor oracle did not compile:\n{result.stderr}")

    def _segment(self, samples: list[OracleSample]) -> list[OracleStep]:
        if not samples:
            return []
        def line(s: OracleSample) -> str:
            return (
                f"{s.roll_deg:.17g} {s.pitch_deg:.17g} {s.gyro_x_lsb} "
                f"{s.tim3_delta} {s.tim4_delta} {s.bluetooth_speed:.17g} "
                f"{s.bluetooth_direction:.17g} {int(s.reset_pid)} {s.echo_ticks} "
                f"{int(self.ultrasonic == 'factory')}\n"
            )

        result = subprocess.run(
            [str(self.executable)],
            input="".join(line(sample) for sample in samples),
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            completed_rows = max(0, len(result.stdout.splitlines()) - 1)
            raise RuntimeError(
                f"Vendor oracle stopped at segment sample {completed_rows + 1}: "
                f"{result.stderr.strip()}"
            )
        steps = [OracleStep.from_csv(row) for row in csv.DictReader(io.StringIO(result.stdout))]
        if len(steps) != len(samples):
            raise RuntimeError("Host vendor oracle returned the wrong number of samples")
        return steps

    def run(
        self, samples: Iterable[OracleSample | Mapping[str, object]]
    ) -> list[OracleStep]:
        """A run starts fresh. In-stream reset=True also starts a fresh MCU model."""
        output: list[OracleStep] = []
        segment: list[OracleSample] = []
        for item in samples:
            sample = item if isinstance(item, OracleSample) else OracleSample(**item)
            sample.checked()
            if sample.reset and segment:
                output.extend(self._segment(segment))
                segment.clear()
            segment.append(sample)
        output.extend(self._segment(segment))
        return output


def run_oracle(
    samples: Iterable[OracleSample | Mapping[str, object]], **kwargs: object
) -> list[OracleStep]:
    """Convenience for a single batch; reuse BalanceOracle for multiple runs."""
    return BalanceOracle(**kwargs).run(samples)



# The packet layout, quaternion normalization check and Pose formulas are
# tied to this identified 0327 vendor revision. Do not silently test an
# edited SDK or a different MotionDriver build as if it were this firmware.
POSE_SOURCE_HASHES = {
    "User/MPU6050.c": "a254c25217a489df818f91f34085637aaf3bbcbab8abaecfe0e3fb587c7b27a8",
    "User/mpu6050.h": "ec201650f340ad2214f8e90ee9aa881820762ca5bcf63ce54da0d01b3b62e234",
    "MPU6050/inv_mpu_dmp_motion_driver.c": "be026e218714619f285b70d5c11c2aa1afa72d6c3ebb69eecd5d14b3dc92367b",
    "MPU6050/inv_mpu_dmp_motion_driver.h": "fdbe32a2c6a0b6d61da074431329a2b4405bbc9c8863a3f533d2c70c3239b0c9",
    "MPU6050/inv_mpu.h": "6457dfb409da3bea8a7b37b7765dda5053b7e5c472ee3ea289687e0cbf680867",
}
POSE_PACKET_SIZE = 32


def _macro_definitions(code: str, names: Iterable[str]) -> list[str]:
    """Extract exact #defines, including C multiline continuations."""
    lines = code.splitlines()
    result = []
    for name in names:
        pattern = re.compile(rf"^[ \t]*#define\s+{re.escape(name)}\b")
        matches = [i for i, line in enumerate(lines) if pattern.match(line)]
        if len(matches) != 1:
            raise ValueError(f"Expected one vendor macro {name}, found {len(matches)}")
        i = matches[0]
        definition = [lines[i].strip()]
        while definition[-1].rstrip().endswith("\\"):
            i += 1
            if i == len(lines):
                raise ValueError(f"Unclosed vendor macro {name}")
            definition.append(lines[i].strip())
        result.append("\n".join(definition))
    return result


def _arm32_long(code: str) -> str:
    """Use target-width types instead of native LP64/LLP64 host long."""
    code = re.sub(r"\bunsigned\s+long\b", "uint32_t", code)
    return re.sub(r"\blong\b", "int32_t", code)


def _pose_source(root: Path) -> str:
    source = {}
    for name, expected in POSE_SOURCE_HASHES.items():
        path = root / name
        data = path.read_bytes()
        actual = hashlib.sha256(data).hexdigest()
        if actual != expected:
            raise ValueError(f"0327 pose source hash mismatch for {name}: {actual} (expected {expected})")
        source[name] = _code_only(data.decode("gb18030"))

    user = source["User/MPU6050.c"]
    sensor_header = source["User/mpu6050.h"]
    motion = source["MPU6050/inv_mpu_dmp_motion_driver.c"]
    motion_header = source["MPU6050/inv_mpu_dmp_motion_driver.h"]
    mpu_header = source["MPU6050/inv_mpu.h"]

    macros = _macro_definitions(mpu_header, ("INV_X_GYRO", "INV_Y_GYRO", "INV_Z_GYRO",
                                            "INV_XYZ_GYRO", "INV_XYZ_ACCEL"))
    macros += _macro_definitions(motion_header, (
        "DMP_FEATURE_TAP", "DMP_FEATURE_ANDROID_ORIENT", "DMP_FEATURE_LP_QUAT",
        "DMP_FEATURE_PEDOMETER", "DMP_FEATURE_6X_LP_QUAT", "DMP_FEATURE_GYRO_CAL",
        "DMP_FEATURE_SEND_RAW_ACCEL", "DMP_FEATURE_SEND_RAW_GYRO",
        "DMP_FEATURE_SEND_CAL_GYRO", "INV_WXYZ_QUAT",
    ))
    macros += _macro_definitions(motion, (
        "INT_SRC_TAP", "INT_SRC_ANDROID_ORIENT", "DMP_FEATURE_SEND_ANY_GYRO",
        "MAX_PACKET_LENGTH", "FIFO_CORRUPTION_CHECK", "QUAT_ERROR_THRESH",
        "QUAT_MAG_SQ_NORMALIZED", "QUAT_MAG_SQ_MIN", "QUAT_MAG_SQ_MAX",
    ))
    macros += _macro_definitions(sensor_header, ("q30",))

    dmp_struct = re.search(r"(?ms)^\s*struct dmp_s\s*\{.*?^\s*\};", motion)
    if dmp_struct is None:
        raise ValueError("Cannot locate vendor DMP struct")
    pose_globals = re.search(r"(?ms)^\s*float\s+q0\s*=.*?\blong\s+quat\[4\];", user)
    if pose_globals is None:
        raise ValueError("Cannot locate vendor Pose globals")
    init = _function(user, "MPU6050_Init")
    mask = re.search(r"\bdmp_enable_feature\s*\(([^()]+)\)", init)
    if mask is None:
        raise ValueError("Cannot locate actual enabled DMP features")
    enable = _function(motion, "dmp_enable_feature", return_type="int")
    # The remaining enable_feature code configures sensor registers and the
    # DMP program, which the supplied complete packet replaces. Its actual
    # feature_mask and packet_length assignments determine decode behavior.
    config = re.search(r"(?s)dmp\.feature_mask\s*=\s*mask\s*\|\s*DMP_FEATURE_PEDOMETER;.*?(?=\s*return 0;)", enable)
    if config is None:
        raise ValueError("Cannot locate vendor packet length setup")
    configure = (
        "static void configure_packet(void) {\n"
        f"    unsigned short mask = {mask[1].strip()};\n"
        + config[0]
        + "\n}\n"
    )
    gesture = _function(motion, "decode_gesture", return_type="int")
    fifo = _arm32_long(_function(motion, "dmp_read_fifo", return_type="int"))
    # For negative Q30 words, the vendor casts to a 32-bit signed long
    # before shifting the high byte. The ARM machine instructions pack the
    # bits without overflowing an arithmetic value. Spell only those byte
    # casts unsigned to avoid the C signed-left-shift overflow rule, then
    # assign the resulting bit pattern to the signed int32_t quaternion.
    fifo, casts = re.subn(r"\(int32_t\)(?=fifo_data\[)", "(uint32_t)", fifo)
    if casts != 12:
        raise ValueError(f"Unexpected vendor quaternion byte-packing expression count: {casts}")
    pose = _function(user, "MPU6050_Pose")
    return "\n".join(
        [
            POSE_C_HEADER,
            *macros,
            dmp_struct[0],
            "static struct dmp_s dmp = {0};\n",
            _arm32_long(pose_globals[0]),
            POSE_C_HARDWARE,
            configure,
            gesture,
            fifo,
            pose,
            POSE_C_MAIN,
        ]
    )


POSE_C_HEADER = r"""
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <float.h>
#include <limits.h>
#include <math.h>

_Static_assert(CHAR_BIT == 8 && sizeof(short) == 2 && sizeof(int) == 4,
               "Vendor requires 8-bit bytes and a 32-bit ARM int");
_Static_assert(FLT_RADIX == 2 && FLT_MANT_DIG == 24 && DBL_MANT_DIG == 53,
               "Vendor requires IEEE binary32/binary64");
_Static_assert((int32_t)UINT32_C(0xffffffff) == -1 && (INT32_C(-1) >> 1) == -1,
               "Requires target-compatible two's complement and arithmetic right shift");
"""


POSE_C_HARDWARE = r"""
static unsigned char input_packet[MAX_PACKET_LENGTH];

static int mpu_read_fifo_stream(unsigned short length, unsigned char *data,
                                unsigned char *more) {
    if (length != MAX_PACKET_LENGTH) return -1;
    memcpy(data, input_packet, length);
    *more = 0;
    return 0;
}

static int mpu_reset_fifo(void) {
    return 0;
}

static void get_ms(uint32_t *timestamp) {
    *timestamp += 10;
}
"""


POSE_C_MAIN = r"""
int main(void) {
    unsigned packet_number = 0;
    configure_packet();
    if (dmp.packet_length != 32 || dmp.packet_length != MAX_PACKET_LENGTH) {
        fprintf(stderr, "unexpected vendor packet length %u\n", (unsigned)dmp.packet_length);
        return 2;
    }
    while (1) {
        size_t got = fread(input_packet, 1, dmp.packet_length, stdin);
        if (got == 0 && feof(stdin)) return 0;
        ++packet_number;
        if (got != dmp.packet_length) {
            fprintf(stderr, "truncated FIFO packet %u\n", packet_number);
            return 3;
        }
        MPU6050_Pose();
        if ((sensors & (INV_XYZ_GYRO | INV_XYZ_ACCEL | INV_WXYZ_QUAT))
                != (INV_XYZ_GYRO | INV_XYZ_ACCEL | INV_WXYZ_QUAT)) {
            fprintf(stderr, "invalid vendor quaternion in FIFO packet %u\n", packet_number);
            return 3;
        }
        if (!isfinite(Roll) || !isfinite(Pitch)) {
            fprintf(stderr, "non-finite vendor pose in FIFO packet %u\n", packet_number);
            return 3;
        }
        // Original Pose stores to binary32 globals after calling double
        // asin/atan2. 17 digits preserve the lifted float exactly in Python.
        printf("%.17g %.17g %d\n", (double)Roll, (double)Pitch, (int)gyro[0]);
    }
}
"""


@functools.lru_cache(maxsize=4)
def _pose_executable(native: str) -> Path:
    """Keep the small reference executable reusable across QEMU batches."""
    folder = ROOT / "target" / "yb-oracle"
    folder.mkdir(parents=True, exist_ok=True)
    build_path = Path(tempfile.mkdtemp(prefix="pose-", dir=folder))
    c_file = build_path / "pose_reference.c"
    executable = build_path / "pose_reference"
    c_file.write_text(native, encoding="utf-8")
    result = subprocess.run(
        [
            "clang", "-std=c11", "-O0", "-fwrapv", "-ffp-contract=off",
            "-fno-fast-math", str(c_file), "-lm", "-o", str(executable),
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(f"Host vendor pose oracle did not compile:\n{result.stderr}")
    return executable


def reference_poses(
    packets: Iterable[bytes], vendor_root: Path | str | None = None
) -> list[tuple[float, float, int]]:
    """Decode original 32-byte DMP FIFO frames and run vendor MPU6050_Pose.

    Results are original Roll/Pitch in degrees (binary32 rounded just as
    the vendor stores them), and original signed gyro[0] FIFO LSB. This
    function checks the exact 0327 sources, runs the original packet decode
    and pose functions with mock FIFO hardware, and uses native double
    libm for asin/atan2. A few floating-point ULPs of host-vs-Keil libm
    differences are permitted by callers, not by gyro-word comparisons.

    Only complete, valid frames are accepted. A rejected quaternion or a
    non-finite Pose raises ValueError with the 1-based packet number rather
    than returning an earlier pose from the vendor globals.
    """
    batch = []
    for number, packet in enumerate(packets, 1):
        if not isinstance(packet, (bytes, bytearray, memoryview)) or len(packet) != POSE_PACKET_SIZE:
            raise ValueError(f"FIFO packet {number} must contain exactly {POSE_PACKET_SIZE} bytes")
        batch.append(bytes(packet))
    native = _pose_source(find_vendor_root(vendor_root))
    if not batch:
        return []
    executable = _pose_executable(native)
    if not executable.is_file():
        _pose_executable.cache_clear()
        executable = _pose_executable(native)
    result = subprocess.run(
        [str(executable)], input=b"".join(batch), capture_output=True, check=False
    )
    if result.returncode != 0:
        message = result.stderr.decode("ascii", errors="replace").strip()
        if result.returncode == 3:
            raise ValueError(message)
        raise RuntimeError(f"Vendor pose reference failed with status {result.returncode}: {message}")
    rows = result.stdout.decode("ascii").splitlines()
    if len(rows) != len(batch):
        raise RuntimeError("Vendor pose reference returned the wrong number of frames")
    poses = []
    for line in rows:
        roll, pitch, gyro = line.split()
        poses.append((float(roll), float(pitch), int(gyro)))
    return poses


def _main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vendor-root", type=Path)
    parser.add_argument("--build-dir", type=Path)
    parser.add_argument("--ultrasonic", choices=("disabled", "factory"), default="disabled")
    parser.add_argument("--cc", default="clang")
    parser.add_argument("--metadata", action="store_true", help="print source/AXF provenance instead of processing stdin")
    args = parser.parse_args()
    oracle = BalanceOracle(
        args.vendor_root, args.build_dir, ultrasonic=args.ultrasonic, cc=args.cc
    )
    if args.metadata:
        print(json.dumps(oracle.metadata, ensure_ascii=False, indent=2))
    else:
        samples = (json.loads(line) for line in sys.stdin if line.strip())
        for step in oracle.run(samples):
            print(json.dumps(asdict(step), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(_main())
