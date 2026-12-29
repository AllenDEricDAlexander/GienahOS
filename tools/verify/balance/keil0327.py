"""Offline execution of the original YB-BST01 0327 ARM firmware.

Unicorn executes the image's own Thumb instructions, including scatter-load,
MPU6050 initialization, quaternion decoding and SysTick. Only the external
MPU6050 bus and memory-mapped peripherals are modeled. The virtual timer
counts and FIFO bytes come from the caller, without physical device access.

Run with the local unicorn and pyelftools packages, e.g.
uv run --offline --with unicorn --with pyelftools python ...
"""

from __future__ import annotations

import struct
import sys
from dataclasses import dataclass
from hashlib import sha256
from io import BytesIO
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from elftools.elf.elffile import ELFFile
from unicorn import (
    UC_ARCH_ARM,
    UC_HOOK_CODE,
    UC_HOOK_MEM_READ,
    UC_HOOK_MEM_WRITE,
    UC_MODE_MCLASS,
    UC_MODE_THUMB,
    Uc,
)
from unicorn.arm_const import (
    UC_ARM_REG_LR,
    UC_ARM_REG_PC,
    UC_ARM_REG_R0,
    UC_ARM_REG_R1,
    UC_ARM_REG_R2,
    UC_ARM_REG_R3,
    UC_ARM_REG_SP,
    UC_CPU_ARM_CORTEX_M3,
)

ROM = 0x0800_0000
RAM = 0x2000_0000
GPIOA, GPIOB = 0x4001_0800, 0x4001_0C00
RCC = 0x4002_1000
TIM1, TIM2, TIM3, TIM4 = 0x4001_2C00, 0x4000_0000, 0x4000_0400, 0x4000_0800
RETURN_ADDRESS = ROM + 0xFFF0
AXF_SHA256 = "7c5adf693965bfa77b56a0ab00bdcef11699a05cd284f055e9df7ff91ae76b15"
HEX_SHA256 = "ee45849dddb859ef01e2448117c7f0a2a97fd7d0007bfe246a40c4eee4e9220b"
IMAGE_SHA256 = "5bc1980987d42dd4f00f2a5371a9fae38748222b20131338dfd1f1e79c7ffb66"
ARG_REGS = (UC_ARM_REG_R0, UC_ARM_REG_R1, UC_ARM_REG_R2, UC_ARM_REG_R3)


@dataclass(frozen=True)
class Tick:
    roll: float
    pitch: float
    gyro_x: int
    pwm: tuple[int, int]  # M1, M2 signed permille
    ccr: tuple[int, int]  # raw CH3, CH4 compares before equivalent duty clipping
    direction: int  # high PB12..15 output bits, including zero commands
    position: float
    velocity_pwm: float  # value calculated after the tick's motor update
    angle_pwm: float
    sonar: float
    stopflag: bool


def _hex_image(contents: bytes) -> tuple[int, bytes]:
    memory: dict[int, int] = {}
    base = 0
    eof = False
    for line in contents.decode("ascii").splitlines():
        if not line.startswith(":"):
            raise ValueError("invalid Intel HEX line")
        row = bytes.fromhex(line[1:])
        length, address, kind = row[0], int.from_bytes(row[1:3], "big"), row[3]
        data = row[4:-1]
        if length != len(data) or sum(row) % 256:
            raise ValueError("invalid Intel HEX record")
        if kind == 0:
            for i, value in enumerate(data):
                absolute = base + address + i
                if absolute in memory and memory[absolute] != value:
                    raise ValueError("conflicting Intel HEX records")
                memory[absolute] = value
        elif kind in (2, 4):
            base = int.from_bytes(data, "big") << (4 if kind == 2 else 16)
        elif kind == 1:
            eof = True
            break
        elif kind not in (3, 5):
            raise ValueError(f"unrecognized Intel HEX record type {kind}")
    if not memory or not eof:
        raise ValueError("incomplete official Intel HEX")
    start = min(memory)
    return start, bytes(memory[i] for i in range(start, max(memory) + 1))


def _load_firmware(root: Path) -> tuple[bytes, dict[str, int]]:
    output = Path(root) / "Output"
    axf = (output / "BST Balance 0327.axf").read_bytes()
    hex_data = (output / "BST Balance 0327.hex").read_bytes()
    if (
        sha256(axf).hexdigest() != AXF_SHA256
        or sha256(hex_data).hexdigest() != HEX_SHA256
    ):
        raise ValueError("official 0327 AXF or HEX hash mismatch")
    elf = ELFFile(BytesIO(axf))
    segments = [s for s in elf.iter_segments() if s.header.p_type == "PT_LOAD"]
    if len(segments) != 1 or elf.header.e_machine != "EM_ARM":
        raise ValueError("expected the single official ARM load segment")
    segment = segments[0]
    image = segment.data()
    if (
        _hex_image(hex_data) != (ROM, image)
        or segment.header.p_paddr != ROM
        or sha256(image).hexdigest() != IMAGE_SHA256
    ):
        raise ValueError("AXF load segment does not match the official HEX")
    symbols = {
        symbol.name: symbol.entry.st_value
        for symbol in elf.get_section_by_name(".symtab").iter_symbols()
        if symbol.name
    }
    return image, symbols


class _VirtualMpu:
    """The external I2C device, including DMP banks and FIFO semantics."""

    def __init__(self) -> None:
        self.reset()

    def reset(self) -> None:
        self.regs = bytearray(128)
        self.memory = bytearray(12 * 256)
        self.fifo = bytearray()
        # A full-sensitivity MPU6050 (revision 2) and a reproducible factory
        # self-test response. Without stimulus response the official driver
        # does not write device-specific offsets, just as the captured
        # Gienah hardware boot reported bias=false.
        self.regs[0x09] = 1
        self.regs[0x75] = 0x68
        self.regs[0x6B] = 0x40
        self.regs[0x0D:0x10] = bytes((1, 1, 1))
        self.regs[0x10] = 0x15

    def _memory_offset(self, length: int) -> int:
        offset = self.regs[0x6D] * 256 + self.regs[0x6E]
        if self.regs[0x6E] + length > 256 or offset + length > len(self.memory):
            raise ValueError("MPU6050 DMP bank boundary crossed")
        return offset

    def _advance_memory(self, length: int) -> None:
        self.regs[0x6E] = (self.regs[0x6E] + length) & 0xFF

    def write(self, reg: int, data: bytes) -> None:
        if not data or reg + len(data) > len(self.regs):
            raise ValueError("bad MPU6050 register write")
        if reg == 0x6F:
            start = self._memory_offset(len(data))
            self.memory[start : start + len(data)] = data
            self._advance_memory(len(data))
        elif reg == 0x6B and data[0] == 0x80:
            self.reset()
        else:
            self.regs[reg : reg + len(data)] = data
            if reg == 0x6A and data[0] & 0x0C:
                self.regs[0x6A] &= 0xF0
                self.fifo.clear()
            if reg == 0x23 and data[0] == 0x78 and self.regs[0x1B] != 0x18:
                # 50 raw 1 kHz accel/gyro samples for the original self-test,
                # with no simulated excitation response. Normal DMP packets
                # are injected explicitly by tick(), never fabricated here.
                self.fifo[:] = struct.pack(">6h", 0, 1069, 1747, -199, 0, 0) * 50

    def read(self, reg: int, length: int) -> bytes:
        if length <= 0 or (reg not in (0x6F, 0x74) and reg + length > len(self.regs)):
            raise ValueError("bad MPU6050 register read")
        if reg == 0x6F:
            start = self._memory_offset(length)
            data = bytes(self.memory[start : start + length])
            self._advance_memory(length)
            return data
        if reg == 0x72 and length == 2:
            return len(self.fifo).to_bytes(2, "big")
        if reg == 0x74:
            if length > len(self.fifo):
                raise ValueError("MPU6050 FIFO read would underrun")
            data = bytes(self.fifo[:length])
            del self.fifo[:length]
            return data
        return bytes(self.regs[reg : reg + length])


class Keil0327:
    """Execute the hash-locked original ARM image against virtual inputs."""

    def __init__(self, root: Path, echo_ticks: int = 20) -> None:
        if not 0 <= echo_ticks <= 5000:
            raise ValueError("echo_ticks must fit the factory TIM1 period")
        self.echo_ticks = echo_ticks
        image, self.symbols = _load_firmware(root)
        self.imu = _VirtualMpu()
        self.messages: list[str] = []
        self.uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        self.uc.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M3)
        for address, size in (
            (0, 0x10000),
            (ROM, 0x10000),
            (RAM, 0x5000),
            (0x40000000, 0x26000),
            (0xE000E000, 0x1000),
        ):
            self.uc.mem_map(address, size)
        self.uc.mem_write(0, image)
        self.uc.mem_write(ROM, image)
        self._put(RCC, 3)  # reset HSI enabled/ready
        for port in (GPIOA, GPIOB, 0x40011000):
            self._put(port, 0x44444444)
            self._put(port + 4, 0x44444444)

        self._io_functions = {
            self.symbols[name] & ~1: name
            for name in ("i2cwrite", "i2cread", "delay_ms", "PrintChar")
        }
        for address in self._io_functions:
            self.uc.hook_add(
                UC_HOOK_CODE, self._external_call, begin=address, end=address
            )
        self.uc.hook_add(UC_HOOK_MEM_READ, self._clock_read, begin=RCC, end=RCC + 7)
        for port in (GPIOA, GPIOB, 0x40011000):
            self.uc.hook_add(
                UC_HOOK_MEM_WRITE,
                self._gpio_write,
                begin=port + 0x10,
                end=port + 0x17,
            )
        for timer in (TIM2, TIM3, TIM4):
            self.uc.hook_add(
                UC_HOOK_MEM_READ,
                self._timer_read,
                begin=timer + 0x20,
                end=timer + 0x21,
            )
        self.uc.reg_write(UC_ARM_REG_SP, self._num(ROM))
        self._run(self.symbols["__main"], self.symbols["main"] & ~1)
        # Execute the board's actual initialization functions on the modeled
        # MMIO. ADC/USART are irrelevant to neutral motor output; the print
        # calls above simply collect the factory MPU initialization messages.
        for name, args in (
            ("SystemInit", ()),
            ("Timerx_Init", (5000, 7199)),
            ("UltrasonicWave_Configuration", ()),
            ("TIM2_PWM_Init", ()),
            ("MOTOR_GPIO_Config", ()),
            ("TIM3_Encoder_Init", ()),
            ("TIM4_Encoder_Init", ()),
            ("i2cInit", ()),
            ("MPU6050_Init", ()),
            ("SysTick_Init", ()),
            ("CarUpstandInit", ()),
        ):
            self._call(name, *args)
        if self.imu.regs[0x6A] & 0xC0 != 0xC0 or self.imu.regs[0x70:0x72] != bytes(
            (4, 0)
        ):
            raise RuntimeError("original firmware did not start the virtual DMP")
        # The mock self-test intentionally failed, so this must be identical
        # to the separately extracted pre-calibration official DMP image.
        digest = sha256(self.imu.memory[:3062]).hexdigest()
        if digest != "fb8d068c8e452527d3e2872e2e6d278c171cf4c2ee3a056a547593e9c411caa1":
            raise RuntimeError(
                f"virtual DMP setup produced an unexpected image: {digest}"
            )

    def _address(self, key: str | int) -> int:
        return self.symbols[key] if isinstance(key, str) else key

    def _num(self, key: str | int, form: str = "I"):
        fmt = "<" + form
        return struct.unpack(
            fmt, self.uc.mem_read(self._address(key), struct.calcsize(fmt))
        )[0]

    def _put(self, key: str | int, value, form: str = "I") -> None:
        self.uc.mem_write(self._address(key), struct.pack("<" + form, value))

    def _run(self, address: int, until: int) -> None:
        self.uc.emu_start(address | 1, until, count=2_000_000)
        if self.uc.reg_read(UC_ARM_REG_PC) != until:
            raise RuntimeError(f"ARM execution did not return: 0x{address:x}")

    def _call(self, name: str, *args: int) -> int:
        for reg, value in zip(ARG_REGS, args):
            self.uc.reg_write(reg, value)
        self.uc.reg_write(UC_ARM_REG_LR, RETURN_ADDRESS | 1)
        self._run(self.symbols[name], RETURN_ADDRESS)
        return self.uc.reg_read(UC_ARM_REG_R0)

    def _external_call(self, uc: Uc, address: int, _size: int, _data) -> None:
        name = self._io_functions[address]
        r0, r1, r2, r3 = (uc.reg_read(reg) for reg in ARG_REGS)
        if name in ("i2cwrite", "i2cread"):
            if r0 != 0x68:
                raise RuntimeError(f"unexpected I2C slave 0x{r0:x}")
            if name == "i2cwrite":
                self.imu.write(r1, bytes(uc.mem_read(r3, r2)))
            else:
                uc.mem_write(r3, self.imu.read(r1, r2))
            uc.reg_write(UC_ARM_REG_R0, 0)  # vendor I2C.h: TRUE == 0
        elif name == "PrintChar":
            out = bytearray()
            for offset in range(256):
                value = uc.mem_read(r0 + offset, 1)[0]
                if value == 0:
                    break
                out.append(value)
            self.messages.append(out.decode("ascii", errors="replace"))
        # delay_ms is virtual. FIFO filling during self-test is handled by
        # the MPU model and no host wall-clock delay is incurred.
        uc.reg_write(UC_ARM_REG_PC, uc.reg_read(UC_ARM_REG_LR))

    def _clock_read(self, _uc, _access, address: int, _size, _value, _data) -> None:
        if address == RCC:
            value = self._num(RCC)
            for on, ready in ((0, 1), (16, 17), (24, 25)):
                value = (value & ~(1 << ready)) | (((value >> on) & 1) << ready)
            self._put(RCC, value)
        elif address == RCC + 4:
            value = self._num(address)
            self._put(address, (value & ~0xC) | ((value & 3) << 2))

    def _gpio_write(self, _uc, _access, address: int, _size, value: int, _data) -> None:
        port = address & ~0x3FF
        odr = self._num(port + 0x0C)
        if address == port + 0x10:  # BSRR
            odr = (odr & ~(value >> 16)) | (value & 0xFFFF)
        else:  # BRR
            odr &= ~(value & 0xFFFF)
        self._put(port + 0x0C, odr)

    def _timer_read(self, _uc, _access, address: int, _size, _value, _data) -> None:
        # General-purpose F103 timers have only CCxE and CCxP defined.
        # The official encoder initializer writes reserved CCxNP bits as
        # well, but RM0008 specifies that those bits read as zero.
        if address & 0x3FF == 0x20:
            self._put(address, self._num(address, "H") & 0x3333, "H")

    @staticmethod
    def _signed_duty(compare: int, direction: int, positive: int, negative: int) -> int:
        if compare == 0:
            return 0
        pins = direction & (positive | negative)
        magnitude = min(compare, 1000)  # ARR=999, PWM mode 1
        if pins == positive:
            return magnitude
        if pins == negative:
            return -magnitude
        raise RuntimeError("nonzero PWM without a valid bridge direction")

    def tick(self, packet: bytes | None, tim3_delta: int, tim4_delta: int) -> Tick:
        if not -32768 <= tim3_delta <= 32767 or not -32768 <= tim4_delta <= 32767:
            raise ValueError("raw timer delta is outside signed 16-bit range")
        if packet is not None:
            if len(packet) != 32:
                raise ValueError("an original DMP packet has 32 bytes")
            if self.imu.fifo:
                raise RuntimeError("a previous virtual FIFO sample was not consumed")
            self.imu.fifo.extend(packet)
        self._call("MPU6050_Pose")
        self._call("CarStateOut")
        self._put(TIM1 + 0x24, self.echo_ticks)
        self._put(TIM3 + 0x24, tim3_delta & 0xFFFF)
        self._put(TIM4 + 0x24, tim4_delta & 0xFFFF)
        self._call("SysTick_Handler")

        ch3 = self._num(TIM2 + 0x3C, "H")
        ch4 = self._num(TIM2 + 0x40, "H")
        direction = self._num(GPIOB + 0x0C) & 0xF000
        return Tick(
            roll=self._num("Roll", "f"),
            pitch=self._num("Pitch", "f"),
            gyro_x=self._num("gyro", "h"),
            pwm=(
                self._signed_duty(ch4, direction, 1 << 12, 1 << 13),
                self._signed_duty(ch3, direction, 1 << 15, 1 << 14),
            ),
            ccr=(ch3, ch4),
            direction=direction,
            position=self._num("BST_fCarPosition", "f"),
            velocity_pwm=self._num("BST_fSpeedControlOutNew", "f"),
            angle_pwm=self._num("BST_fAngleControlOut", "f"),
            sonar=self._num("fchaoshengbo", "f"),
            stopflag=bool(self._num("stopflag")),
        )
