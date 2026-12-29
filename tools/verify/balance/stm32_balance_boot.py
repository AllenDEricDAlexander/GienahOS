#!/usr/bin/env python3
"""Boot the actual published YB-BST01 ARM image with an offline peripheral model.

    uv run --offline --with unicorn --with pyelftools python tools/verify/balance/stm32_balance_boot.py

The executable starts at its Reset vector and initializes its own memory,
peripherals and scheduler. MPU register accesses use the actual ARM I2C1
driver, and the virtual MPU produces hash-verified DMP memory and a synthetic
100 Hz FIFO. The Cortex-M hardware exception frame/entry/exit is modeled in
Python; the image's SVCall, PendSV, SysTick, HAL and task instructions execute
in Unicorn. This gives functional startup coverage, not cycle-level timing,
interrupt latency, electrical/I2C signaling, or physical stability evidence.
"""

from __future__ import annotations

import argparse
import json
import math
import struct
import sys
from hashlib import sha256
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from elftools.elf.elffile import ELFFile
from keil0327 import _VirtualMpu
from stm32_balance_pins import (
    ARR,
    CCR3,
    CCR4,
    CR1,
    GPIOB,
    MOTOR_IRQ,
    NVIC_ISER,
    NVIC_ISPR,
    PSC,
    RAM,
    RAM_SIZE,
    RCC,
    RETURN,
    ROM,
    TIM1,
    TIM2,
    Image,
    VirtualBoard,
    require,
)
from unicorn import UC_ERR_EXCEPTION, UC_HOOK_MEM_WRITE, UcError
from unicorn.arm_const import (
    UC_ARM_REG_BASEPRI,
    UC_ARM_REG_CONTROL,
    UC_ARM_REG_IPSR,
    UC_ARM_REG_LR,
    UC_ARM_REG_PC,
    UC_ARM_REG_PRIMASK,
    UC_ARM_REG_PSP,
    UC_ARM_REG_R0,
    UC_ARM_REG_R1,
    UC_ARM_REG_R2,
    UC_ARM_REG_R3,
    UC_ARM_REG_R12,
    UC_ARM_REG_SP,
    UC_ARM_REG_XPSR,
)

I2C = 0x40005400
I_CR1, I_DR, I_SR1, I_SR2 = I2C, I2C + 0x10, I2C + 0x14, I2C + 0x18
ADC = 0x40012400
UART1, UART3, IWDG = 0x40013800, 0x40004800, 0x40003000
SYST_CSR, SYST_RVR, SYST_CVR, ICSR, VTOR = (
    0xE000E010,
    0xE000E014,
    0xE000E018,
    0xE000ED04,
    0xE000ED08,
)
CPU_HZ = 72_000_000
DMP_CYCLES = CPU_HZ // 100
DMP_SHA = "fb8d068c8e452527d3e2872e2e6d278c171cf4c2ee3a056a547593e9c411caa1"
# Hardware-stacked register order; SP itself is inferred from PSP.
FRAME_REGS = (
    UC_ARM_REG_R0,
    UC_ARM_REG_R1,
    UC_ARM_REG_R2,
    UC_ARM_REG_R3,
    UC_ARM_REG_R12,
    UC_ARM_REG_LR,
    UC_ARM_REG_PC,
    UC_ARM_REG_XPSR,
)


class Mpu(_VirtualMpu):
    def __init__(self, roll: float) -> None:
        self.packet_at = None
        self.bias_outlier = False
        self.range_at = None
        self.regular_settle_ms = None
        half = math.radians(roll) / 2
        self.packet = struct.pack(
            ">4i8h",
            round(math.cos(half) * (1 << 30)),
            round(math.sin(half) * (1 << 30)),
            0,
            0,
            0,
            round(-math.sin(half * 2) * 16384),
            round(math.cos(half * 2) * 16384),
            0,
            0,
            0,
            0,
            0,
        )
        self.next_packet = None
        self.now = 0
        self.packets = 0
        self.read_packets = 0
        super().__init__()

    def reset(self) -> None:
        super().reset()
        self.next_packet = None

    def advance(self, now: int) -> None:
        self.now = now
        if self.next_packet is None:
            return
        while self.next_packet <= now:
            if len(self.fifo) + len(self.packet) > 1024:
                self.regs[0x3A] |= 0x10
            else:
                packet = (
                    self.packet_at(self.next_packet) if self.packet_at else self.packet
                )
                self.fifo.extend(packet)
                self.packets += 1
            self.next_packet += DMP_CYCLES

    def write(self, reg: int, data: bytes) -> None:
        super().write(reg, data)
        if reg == 0x1C and data == b"\x18":
            self.range_at = self.now
        if reg == 0x23 and data == b"\x78" and self.regs[0x1C] == 0x18:
            require(self.range_at is not None, "regular capture before range change")
            self.regular_settle_ms = (self.now - self.range_at) * 1000 / CPU_HZ
            if self.bias_outlier:
                # Deliberately leave one sample at the previous scale. Check
                # diagnostics and FIFO service after this USB boot, without
                # assuming what caused a particular physical self-test failure.
                self.fifo[:6] = struct.pack(">3h", 0, 8552, 13976)
        if reg == 0x6A:
            if self.regs[0x6A] & 0xC0 == 0xC0:
                self.next_packet = self.now + DMP_CYCLES
            else:
                self.next_packet = None


class I2c:
    """Register-level receive/transmit state, not wire-level ACK timing."""

    def __init__(self, mpu: Mpu) -> None:
        self.mpu = mpu
        self.reset()

    def reset(self) -> None:
        self.stage = "idle"
        self.busy = False
        self.addr_pending = False
        self.start = False
        self.pointer = None
        self.tx = bytearray()
        self.read_count = 0
        self.count_snapshot = 0

    def _flush(self) -> None:
        if self.tx:
            self.pointer = self.tx[0]
            if len(self.tx) > 1:
                self.mpu.write(self.pointer, bytes(self.tx[1:]))
            self.tx.clear()

    def control(self, value: int) -> None:
        if value & 0x8000:
            self.reset()
        elif value & 0x100:
            self._flush()
            self.stage = "address"
            self.start = self.busy = True
        elif value & 0x200:
            self._flush()
            self.busy = False
            # RX tail is still read after STOP was programmed.
            if self.stage == "write":
                self.stage = "idle"

    def send(self, value: int) -> None:
        if self.stage == "address":
            require(value in (0xD0, 0xD1), f"unexpected I2C address {value:#x}")
            self.start = False
            self.addr_pending = True
            self.stage = "read" if value & 1 else "write"
            self.read_count = 0
        else:
            require(
                self.stage == "write",
                f"I2C DR write outside transmit phase {self.stage}",
            )
            self.tx.append(value & 0xFF)

    def status1(self) -> int:
        if self.start:
            return 1
        if self.addr_pending:
            return 2
        if self.stage == "write":
            return 0x84
        if self.stage == "read":
            return 0x44
        return 0

    def status2(self) -> int:
        busy = int(self.busy)
        self.addr_pending = False
        return busy * 3 | (4 if self.stage == "write" and busy else 0)

    def receive(self) -> int:
        require(
            self.stage == "read" and self.pointer is not None,
            "I2C RX without selection",
        )
        pointer = self.pointer
        if pointer == 0x72:
            self.count_snapshot = len(self.mpu.fifo)
            value = self.count_snapshot >> 8
        elif pointer == 0x73:
            value = self.count_snapshot & 0xFF
        else:
            value = self.mpu.read(pointer, 1)[0]
        if pointer not in (0x6F, 0x74):
            self.pointer += 1
        self.read_count += 1
        if (
            pointer == 0x74
            and self.mpu.next_packet is not None
            and self.read_count == 32
        ):
            self.mpu.read_packets += 1
        return value


class BitBangI2c:
    """Wire-level open-drain I2C slave on PB8 (SCL) / PB9 (SDA)."""

    SCL = 1 << 8
    SDA = 1 << 9

    def __init__(self, mpu: Mpu) -> None:
        self.mpu = mpu
        self.host_scl = True
        self.host_sda = True
        self.slave_sda = True
        self.state = "idle"
        self.bit_idx = 0
        self.shift = 0
        self.is_read = False
        self.pointer: int | None = None
        self.tx = bytearray()
        self.cur_rx = 0xFF
        self.read_count = 0
        self.count_snapshot = 0

    def _flush(self) -> None:
        if self.tx:
            self.pointer = self.tx[0]
            if len(self.tx) > 1:
                self.mpu.write(self.pointer, bytes(self.tx[1:]))
            self.tx.clear()

    def _next_rx_byte(self) -> int:
        require(self.pointer is not None, "Bit-bang I2C RX without register pointer")
        pointer = self.pointer
        if pointer == 0x72:
            self.count_snapshot = len(self.mpu.fifo)
            value = self.count_snapshot >> 8
        elif pointer == 0x73:
            value = self.count_snapshot & 0xFF
        else:
            value = self.mpu.read(pointer, 1)[0]
        if pointer not in (0x6F, 0x74):
            self.pointer += 1
        self.read_count += 1
        if (
            pointer == 0x74
            and self.mpu.next_packet is not None
            and self.read_count == 32
        ):
            self.mpu.read_packets += 1
        return value

    def idr_bits(self, odr: int) -> int:
        wire_scl = (odr & self.SCL) != 0
        wire_sda = ((odr & self.SDA) != 0) and self.slave_sda
        out = odr & ~(self.SCL | self.SDA)
        if wire_scl:
            out |= self.SCL
        if wire_sda:
            out |= self.SDA
        return out

    def on_odr_change(self, new_odr: int, cycles: int) -> None:
        prev_scl = self.host_scl
        prev_sda = self.host_sda and self.slave_sda
        new_scl = (new_odr & self.SCL) != 0
        new_host_sda = (new_odr & self.SDA) != 0
        self.host_scl = new_scl
        self.host_sda = new_host_sda
        new_sda = new_host_sda and self.slave_sda

        # START / STOP occur while SCL remains high.
        if prev_scl and new_scl and prev_sda != new_sda:
            self.mpu.advance(cycles)
            self._flush()
            self.slave_sda = True
            if not new_sda:
                self.state = "addr"
                self.bit_idx = 0
                self.shift = 0
                self.read_count = 0
            else:
                self.state = "idle"
            return

        # Rising SCL edge: sample master-driven SDA.
        if not prev_scl and new_scl:
            if self.state in ("addr", "write"):
                self.shift = ((self.shift << 1) | int(new_sda)) & 0xFF
                self.bit_idx += 1
            elif self.state == "read_ack":
                if not new_sda:
                    self.mpu.advance(cycles)
                    self.cur_rx = self._next_rx_byte()
                    self.state = "read_prep"
                else:
                    self.state = "wait_stop"
            return

        # Falling SCL edge: update slave open-drain SDA for next bit or ACK.
        if prev_scl and not new_scl:
            if self.state == "addr" and self.bit_idx == 8:
                addr = self.shift >> 1
                self.is_read = bool(self.shift & 1)
                if addr == 0x68:
                    self.slave_sda = False
                    self.state = "addr_ack"
                else:
                    self.slave_sda = True
                    self.state = "wait_stop"
            elif self.state == "addr_ack":
                if self.is_read:
                    self.mpu.advance(cycles)
                    self.cur_rx = self._next_rx_byte()
                    self.slave_sda = bool(self.cur_rx & 0x80)
                    self.bit_idx = 1
                    self.state = "read"
                else:
                    self.slave_sda = True
                    self.bit_idx = 0
                    self.shift = 0
                    self.state = "write"
            elif self.state == "write" and self.bit_idx == 8:
                self.tx.append(self.shift)
                self.slave_sda = False
                self.state = "write_ack"
            elif self.state == "write_ack":
                self.slave_sda = True
                self.bit_idx = 0
                self.shift = 0
                self.state = "write"
            elif self.state == "read_prep":
                self.slave_sda = bool(self.cur_rx & 0x80)
                self.bit_idx = 1
                self.state = "read"
            elif self.state == "read":
                if self.bit_idx < 8:
                    self.slave_sda = bool((self.cur_rx >> (7 - self.bit_idx)) & 1)
                    self.bit_idx += 1
                else:
                    self.slave_sda = True
                    self.state = "read_ack"


class BootBoard(VirtualBoard):
    def __init__(
        self,
        image: Image,
        directory: Path,
        roll: float,
        reset_flags: int,
        battery_raw: int,
        drop_after_ms: int | None,
    ) -> None:
        super().__init__(image)
        self.uc.mem_map(0, 0x10000)
        self.uc.mem_write(0, image.binary)
        self.uc.reg_write(UC_ARM_REG_SP, self.get(ROM))
        self.put(RCC + 0x24, reset_flags)
        self.battery_raw = battery_raw
        self.drop_after_ms = drop_after_ms
        self.drop_occurred = False
        self.mpu = Mpu(roll)
        self.i2c = I2c(self.mpu)
        self.bitbang_i2c = BitBangI2c(self.mpu)
        self.console = bytearray()
        self.bluetooth = bytearray()
        self.uart3_ready = 0
        self.watchdog_keys: list[int] = []
        self.watchdog_feeds: list[int] = []
        self.watchdog_started = None
        self.epoch = None
        self.adc_reads = 0
        self.pwm_update = 0
        self.cutoff_due = None
        self.motor_samples = []
        self.apply_entry = image.symbol("9MotorPair12apply_output") & ~1
        self.apply_return = None
        self.imu_entries = 0
        self.switches = 0
        self.ticks = 0
        self.exception = 0
        self.pend_sv = False
        self.next_tick = None
        self.event = None
        self.scheduler_ready = False
        self.task_entries = {
            image.symbol("3bsp12control_task") & ~1: "control",
            image.symbol("3bsp8imu_task") & ~1: "imu",
        }
        self.fatal = image.symbol("10fatal_stop") & ~1
        self.irq_addresses = {
            11: image.symbol("SVCall") & ~1,
            14: image.symbol("PendSV") & ~1,
            15: image.symbol("SysTick") & ~1,
            16 + 25: image.symbol("TIM1_UP") & ~1,
            16 + 39: image.symbol("USART3") & ~1,
        }
        # SVC, BX LR, WFI identified by instruction encoding to avoid
        # hardcoded addresses. Only executed addresses trigger an event.
        self.svc = set()
        self.bx_lr = set()
        self.wfi = set()
        self.yield_hint = set()
        self.delay_ranges = []
        with (directory / "firmware.elf").open("rb") as binary:
            elf = ELFFile(binary)
            for section in elf.iter_sections():
                if section["sh_flags"] & 4 == 0:
                    continue
                contents = section.data()
                for offset in range(0, len(contents) - 1, 2):
                    instruction = contents[offset : offset + 2]
                    for opcode, addresses in (
                        (b"\x00\xdf", self.svc),
                        (b"\x70\x47", self.bx_lr),
                        (b"\x30\xbf", self.wfi),
                        (b"\x10\xbf", self.yield_hint),
                    ):
                        if instruction == opcode:
                            addresses.add(section["sh_addr"] + offset)
            for symbol in elf.get_section_by_name(".symtab").iter_symbols():
                if (
                    "Sensor5start0" in symbol.name
                    and symbol.name.startswith("_RNCNvMNt")
                    and symbol.entry.st_size
                ):
                    begin = symbol.entry.st_value & ~1
                    self.delay_ranges.append((begin, begin + symbol.entry.st_size))
        self.uc.hook_add(
            UC_HOOK_MEM_WRITE, self._systick_write, begin=SYST_CSR, end=SYST_CVR + 3
        )
        self.uc.hook_add(
            UC_HOOK_MEM_WRITE, self._systick_write, begin=ICSR, end=ICSR + 3
        )

    def _stop(self, event: str) -> None:
        self.event = event
        self.uc.emu_stop()

    def _systick_write(self, _uc, _access, address, _size, value, _data) -> None:
        if address == SYST_CSR:
            self.next_tick = (
                self.cycles + self.get(SYST_RVR) + 1 if value & 3 == 3 else None
            )
        elif address == SYST_CVR and self.next_tick is not None:
            self.next_tick = self.cycles + self.get(SYST_RVR) + 1
        elif address == ICSR:
            if value & (1 << 28):
                self.pend_sv = True
            if value & (1 << 27):
                self.pend_sv = False

    def _instruction(self, uc, address, _size, _data) -> None:
        self.cycles += 3
        if self.cycles >= self.pwm_update:
            self.pwm_update = self.cycles + 1000
            if self.get(TIM2 + CR1) & 1:
                self.active = [self.get(TIM2 + CCR4), self.get(TIM2 + CCR3)]
        # A virtual delay loop uses fewer interpreted busy-wait instructions.
        if not self.scheduler_ready and any(
            begin <= address < end for begin, end in self.delay_ranges
        ):
            self.cycles += 60
        if address == self.fatal:
            self._stop("fatal")
            return
        if address in self.svc:
            self._stop("svc")
            return
        if address in self.yield_hint:
            # Cortex-M architectural YIELD hint: no architectural state
            # changes. Unicorn may report it as unsupported.
            self._stop("yield")
            return
        if self.exception:
            if address in self.bx_lr and uc.reg_read(UC_ARM_REG_LR) >= 0xFFFFFFF0:
                self._stop("return")
            return
        if self.task_entries.get(address) == "imu":
            self.imu_entries += 1
        if not self.scheduler_ready:
            return
        if address == self.apply_entry:
            self.apply_return = uc.reg_read(UC_ARM_REG_LR) & ~1
        elif address == self.apply_return:
            state = self.state()
            self.motor_samples.append(
                {
                    "tick": self.ticks,
                    "ccr3": state["ccr3"],
                    "ccr4": state["ccr4"],
                    "direction": state["direction"],
                    "accepted": bool(uc.reg_read(UC_ARM_REG_R0)),
                }
            )
            self.apply_return = None
        if (
            self.drop_after_ms is not None
            and not self.drop_occurred
            and self.ticks >= self.drop_after_ms
        ):
            self.mpu.next_packet = None
            self.drop_occurred = True
        if uc.reg_read(UC_ARM_REG_PRIMASK) & 1:
            return
        basepri = uc.reg_read(UC_ARM_REG_BASEPRI) & 0xFF
        # The independent deadline is evaluated before low-priority RTOS
        # events. Timer expiration is supported even if the task never
        # touches TIM1 again. TIM1_UP runs at priority 0x10 and is never
        # masked by kernel BASEPRI (0x40) critical sections.
        if self.cutoff_due is not None and self.cycles >= self.cutoff_due:
            self._refresh_deadline()
            self.cutoff_due = None
        if not (0 < basepri <= 0x10) and (
            self.get(NVIC_ISPR) & MOTOR_IRQ and self.get(NVIC_ISER) & MOTOR_IRQ
        ):
            self._stop("cutoff")
            return
        if not (0 < basepri <= 0xFF):
            if self.next_tick is not None and self.cycles >= self.next_tick:
                self._stop("tick")
                return
            if self.pend_sv:
                self._stop("pendsv")
                return
        # TXE-driven Bluetooth output (priority 0x80). It is empty once TXEIE is disabled.
        tx_enabled = (
            self.get(UART3 + 0x0C) & 0x80 != 0
            and self.get(NVIC_ISER + 4) & (1 << 7) != 0
        )
        if not (0 < basepri <= 0x80) and tx_enabled and self.cycles >= self.uart3_ready:
            self._stop("uart3")
            return
        if basepri == 0 and address in self.wfi and self.next_tick is not None:
            event_time = self.next_tick
            if tx_enabled:
                event_time = min(event_time, self.uart3_ready)
            self.cycles = max(self.cycles, event_time)
            self._stop("wfi")

    def _read(self, uc, access, address, size, value, data) -> None:
        if address in (I_CR1, I_SR1, I_SR2, I_DR):
            if address == I_CR1:
                self.put(address, self.get(address) & ~0x300)
            elif address == I_SR1:
                self.put(address, self.i2c.status1())
            elif address == I_SR2:
                self.put(address, self.i2c.status2())
            else:
                self.mpu.advance(self.cycles)
                self.put(address, self.i2c.receive())
                self.cycles += CPU_HZ * 9 // 400_000
        elif address == GPIOB + 8:
            self.put(address, self.bitbang_i2c.idr_bits(self.get(GPIOB + 0xC)))
        elif address == ADC + 8:
            self.put(address, self.get(address) & ~0xC)
        elif address == ADC + 0x4C:
            self.put(address, self.battery_raw)
            self.adc_reads += 1
        elif address == UART3:
            self.put(address, 0xC0 if self.cycles >= self.uart3_ready else 0)
        elif address == RCC + 0x24 and self.get(address) & (1 << 24):
            self.put(address, 0)  # RMVF clears latched reset causes
        else:
            super()._read(uc, access, address, size, value, data)

    def _write(self, uc, access, address, size, value, data) -> None:
        if address == I_CR1:
            self.mpu.advance(self.cycles)
            self.i2c.control(value)
        elif address == I_DR:
            self.i2c.send(value)
            self.cycles += CPU_HZ * 9 // 400_000
        elif address == RCC + 0x10 and value & (1 << 21):
            self.i2c.reset()
            self.uc.mem_write(I2C, bytes(0x24))
            super()._write(uc, access, address, size, value, data)
        elif address == UART1 + 4:
            self.console.append(value & 0xFF)
            self.cycles += CPU_HZ * 10 // 115200
        elif address == UART3 + 4:
            require(self.cycles >= self.uart3_ready, "UART3 wrote before virtual TXE")
            self.bluetooth.append(value & 0xFF)
            # One outstanding character; serial timing modeled at 9600 baud.
            self.uart3_ready = self.cycles + CPU_HZ * 10 // 9600
        elif address == ADC + 8:
            if value & 1 and self.get(address) & 1 and not value & 0xC:
                self.put(ADC, self.get(ADC) | 2)
        elif address == IWDG:
            key = value & 0xFFFF
            self.watchdog_keys.append(key)
            if key == 0xCCCC:
                self.watchdog_started = self.cycles
            elif key == 0xAAAA:
                self.watchdog_feeds.append(self.cycles)
        else:
            super()._write(uc, access, address, size, value, data)
            if address in (GPIOB + 0x0C, GPIOB + 0x10, GPIOB + 0x14):
                if address == GPIOB + 0x14:
                    self.put(GPIOB + 0x0C, self.get(GPIOB + 0x0C) & ~(value & 0xFFFF))
                # Only engage open-drain PB8/PB9 I2C slave when PB8/PB9 are open-drain outputs.
                if (self.get(GPIOB + 4) & 0xFF) == 0x66:
                    self.bitbang_i2c.on_odr_change(self.get(GPIOB + 0x0C), self.cycles)
            if address == TIM1 + CR1:
                self.cutoff_due = (
                    self.timer_started
                    + (self.get(TIM1 + PSC) + 1) * (self.get(TIM1 + ARR) + 1)
                    if self.timer_started is not None
                    else None
                )

    def _enter(self, number: int, *, first: bool = False) -> None:
        uc = self.uc
        require(self.exception == 0, "nested IRQ is outside this model")
        if not first:
            # Make the hardware exception frame with the instruction resume
            # location and stack-alignment indicator from the actual CPU.
            psp = uc.reg_read(UC_ARM_REG_PSP)
            require(RAM < psp <= RAM + RAM_SIZE, f"invalid task PSP {psp:#x}")
            frame = [uc.reg_read(reg) for reg in FRAME_REGS]
            align = psp & 4
            frame[7] |= 0x01000000
            frame[7] = (frame[7] & ~(1 << 9)) | (int(bool(align)) << 9)
            psp -= 32 + align
            uc.mem_write(psp, struct.pack("<8I", *frame))
            uc.reg_write(UC_ARM_REG_PSP, psp)
        self.exception = number
        uc.reg_write(UC_ARM_REG_IPSR, number)
        uc.reg_write(UC_ARM_REG_LR, 0xFFFFFFFD)
        uc.reg_write(UC_ARM_REG_PC, self.irq_addresses[number] | 1)
        if number == 15:
            self.ticks += 1
            self.next_tick += self.get(SYST_RVR) + 1
        elif number == 14:
            self.pend_sv = False
            self.switches += 1
        elif number == 16 + 25:
            self.put(NVIC_ISPR, self.get(NVIC_ISPR) & ~MOTOR_IRQ)

    def _return(self) -> None:
        uc = self.uc
        require(
            uc.reg_read(UC_ARM_REG_LR) == 0xFFFFFFFD
            or uc.reg_read(UC_ARM_REG_PC) == 0xFFFFFFFC,
            "unexpected EXC_RETURN",
        )
        psp = uc.reg_read(UC_ARM_REG_PSP)
        frame = struct.unpack("<8I", uc.mem_read(psp, 32))
        require(frame[7] & 0x01000000, "exception frame lacks Thumb bit")
        require(
            ROM <= (frame[6] & ~1) < ROM + len(self.image.binary),
            f"invalid restored task PC {frame[6]:#x}",
        )
        uc.reg_write(UC_ARM_REG_PSP, psp + 32 + (4 if frame[7] & (1 << 9) else 0))
        uc.reg_write(UC_ARM_REG_CONTROL, 2)
        uc.reg_write(UC_ARM_REG_IPSR, 0)
        for reg, value in zip(FRAME_REGS, frame):
            if reg == UC_ARM_REG_PC:
                uc.reg_write(reg, value | 1)
            elif reg == UC_ARM_REG_XPSR:
                uc.reg_write(reg, value & ~0x1FF)
            else:
                uc.reg_write(reg, value)
        self.exception = 0

    def execute(self, milliseconds: int) -> None:
        self.uc.reg_write(UC_ARM_REG_PC, self.get(ROM + 4) | 1)
        for _ in range(20000 + milliseconds * 16):
            self.event = None
            pc = self.uc.reg_read(UC_ARM_REG_PC)
            try:
                self.uc.emu_start(
                    pc | 1,
                    RETURN,
                    count=20_000_000 if not self.scheduler_ready else 500_000,
                )
            except UcError as error:
                # A normal compiler epilogue may POP EXC_RETURN directly
                # into PC rather than BX LR. Unicorn stops at the special
                # address; the modeled hardware then unstacks the frame.
                if (
                    error.errno == UC_ERR_EXCEPTION
                    and self.exception
                    and self.uc.reg_read(UC_ARM_REG_PC) == 0xFFFFFFFC
                ):
                    self.event = "return"
                else:
                    raise RuntimeError(
                        f"ARM execution PC={self.uc.reg_read(UC_ARM_REG_PC):#x} "
                        f"LR={self.uc.reg_read(UC_ARM_REG_LR):#x} "
                        f"exception={self.exception} PSP={self.uc.reg_read(UC_ARM_REG_PSP):#x}"
                    ) from error
            event = self.event
            require(
                event is not None,
                f"execution stalled PC={self.uc.reg_read(UC_ARM_REG_PC):#x}",
            )
            if event == "svc":
                require(not self.scheduler_ready, "unexpected second SVC")
                self.scheduler_ready = True
                self.epoch = self.cycles
                self._enter(11, first=True)
            elif event == "return":
                self._return()
            elif event == "tick":
                if self.ticks >= milliseconds:
                    return
                if self.watchdog_started is not None:
                    last = (
                        self.watchdog_feeds[-1]
                        if self.watchdog_feeds
                        else self.watchdog_started
                    )
                    require(
                        self.cycles - last < CPU_HZ * 240 // 1000,
                        "nominal virtual IWDG deadline elapsed",
                    )
                self._enter(15)
            elif event == "pendsv":
                self._enter(14)
            elif event == "cutoff":
                self._enter(16 + 25)
            elif event == "uart3":
                self._enter(16 + 39)
            elif event in ("wfi", "yield"):
                self.uc.reg_write(
                    UC_ARM_REG_PC, self.uc.reg_read(UC_ARM_REG_PC) + 2 | 1
                )
            else:
                raise AssertionError(
                    f"image reached {event}; PC={self.uc.reg_read(UC_ARM_REG_PC):#x}"
                )
        raise AssertionError("event bound exhausted")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image-dir",
        type=Path,
        default=ROOT / "target/firmware/stm32-yb-bst01/balance/hardware/direct",
    )
    parser.add_argument("--milliseconds", type=int, default=30)
    parser.add_argument(
        "--bias-outlier",
        action="store_true",
        help="inject one wrong-scale accelerometer sample during the regular self-test",
    )
    parser.add_argument("--roll", type=float, default=1)
    parser.add_argument("--reset", choices=("por", "pin", "iwdg"), default="por")
    parser.add_argument(
        "--battery-raw",
        type=int,
        default=3300,
        help="ADC1 sample, default simulates 10.718 V",
    )
    parser.add_argument(
        "--drop-after-ms",
        type=int,
        help="stop generating DMP frames after this RTOS tick",
    )
    args = parser.parse_args()
    require(1 <= args.milliseconds <= 2000, "milliseconds must be 1..2000")
    require(
        math.isfinite(args.roll) and abs(args.roll) <= 180,
        "roll must be finite and within ±180",
    )
    require(0 <= args.battery_raw <= 4095, "ADC sample out of range")
    require(
        args.drop_after_ms is None or 0 <= args.drop_after_ms < args.milliseconds,
        "drop-after-ms must be during the simulated RTOS execution",
    )
    vm_mv = (args.battery_raw * 13300 + 2047) // 4095
    flags = {"por": 1 << 27, "pin": 1 << 26, "iwdg": 1 << 29}[args.reset]
    board = BootBoard(
        Image(args.image_dir),
        args.image_dir,
        args.roll,
        flags,
        args.battery_raw,
        args.drop_after_ms,
    )
    board.mpu.bias_outlier = args.bias_outlier
    try:
        board.execute(args.milliseconds)
    finally:
        # Keep actual serial and sensor/output evidence even if startup fails.
        changes = [
            sample
            for index, sample in enumerate(board.motor_samples)
            if not index
            or any(
                sample[key] != board.motor_samples[index - 1][key]
                for key in ("ccr3", "ccr4", "direction", "accepted")
            )
        ]
        print(
            json.dumps(
                {
                    "sha256": board.image.sha,
                    "simulated_vm_mv": vm_mv,
                    "reset": args.reset,
                    "roll_deg": args.roll,
                    "drop_after_ms": args.drop_after_ms,
                    "bias_outlier": args.bias_outlier,
                    "regular_settle_ms": board.mpu.regular_settle_ms,
                    "uart1": board.console.decode("ascii", errors="replace"),
                    "dmp_sha256": sha256(board.mpu.memory[:3062]).hexdigest(),
                    "dmp_packets_generated": board.mpu.packets,
                    "dmp_packets_read": board.mpu.read_packets,
                    "imu_task_entries": board.imu_entries,
                    "adc_reads": board.adc_reads,
                    "scheduler_started": board.scheduler_ready,
                    "systick": board.ticks,
                    "pendsv": board.switches,
                    "watchdog_keys": board.watchdog_keys,
                    "watchdog_feed_ms": [
                        round((stamp - board.epoch) * 1000 / CPU_HZ, 2)
                        for stamp in board.watchdog_feeds
                    ]
                    if board.epoch is not None
                    else [],
                    "uart3_bytes": len(board.bluetooth),
                    "completed_motor_outputs": len(board.motor_samples),
                    "motor_changes": changes,
                    "first_motor_outputs": board.motor_samples[:8],
                    "last_motor_outputs": board.motor_samples[-8:],
                    "motor": board.state(),
                    "tripped": board.tripped(),
                    "scope": "Production ARM code, virtual MMIO/cycles, ideal I2C ACK/status, "
                    "modeled exception frames and no nested interrupts; physical timing is unmeasured.",
                },
                indent=2,
            )
        )
    require(
        board.scheduler_ready and board.ticks >= args.milliseconds,
        "scheduler not exercised",
    )
    if args.bias_outlier:
        require(
            board.mpu.regular_settle_ms is not None
            and board.mpu.regular_settle_ms >= 20,
            "missing pre-FIFO settling interval",
        )
        for field in (
            b"stage=1 reason=8 FIFO=600/0",
            b"bad=1 first=0 last=0",
            b"Initial IMU online=true | DMP bias=false | gyro=false",
        ):
            require(
                field in board.console, "outlier not reported or FIFO startup failed"
            )
    require(
        board.adc_reads > 0 and board.imu_entries > 0, "both real tasks must execute"
    )
    require(
        sha256(board.mpu.memory[:3062]).hexdigest() == DMP_SHA, "unexpected DMP image"
    )
    if args.milliseconds >= 30 and args.drop_after_ms is None:
        require(board.mpu.read_packets >= 3, "DMP not consumed after startup")
    require(
        0xCCCC in board.watchdog_keys and 0xAAAA in board.watchdog_keys,
        "watchdog not started/fed",
    )
    if args.milliseconds >= 300:
        require(len(board.watchdog_feeds) > 1, "watchdog never fed after startup")
    require(not board.tripped(), "unexpected motor deadline trip")
    require(
        [sample["tick"] for sample in board.motor_samples]
        == list(range(0, args.milliseconds + 1, 5)),
        "control loop missed or duplicated a 5 ms release",
    )
    if args.reset == "iwdg" or not (10200 <= vm_mv <= 13350) or abs(args.roll) > 50:
        require(
            all(
                sample["ccr3"] == sample["ccr4"] == sample["direction"] == 0
                for sample in board.motor_samples
            ),
            "nonzero output during prohibited startup",
        )
    elif args.drop_after_ms is None and args.roll in (0, 1, -1, 2, -2):
        angle = abs(args.roll)
        kp_eff = 191.3
        v_scale = max(0.90, min(1.10, 11350.0 / vm_mv))
        expected = int(angle * kp_eff * v_scale)
        direction = 0x9000 if args.roll >= 0 else 0x6000
        require(
            all(
                abs(sample["ccr3"] - expected) <= 2
                and sample["ccr3"] == sample["ccr4"]
                and sample["direction"] == direction
                for sample in board.motor_samples
            ),
            f"wrong sustained closed-loop motor output (expected ~{expected})",
        )
    elif args.drop_after_ms is None and abs(args.roll) == 31.46:
        direction = 0x9000 if args.roll >= 0 else 0x6000
        require(
            all(
                sample["ccr3"] == sample["ccr4"] == 1000
                and sample["direction"] == direction
                for sample in board.motor_samples
            ),
            "sustained large tilt inside ±50° stopped driving",
        )
    if args.drop_after_ms is not None and args.milliseconds >= args.drop_after_ms + 40:
        require(
            all(
                sample["ccr3"] == sample["ccr4"] == sample["direction"] == 0
                for sample in board.motor_samples
                if sample["tick"] >= args.drop_after_ms + 40
            ),
            "DMP freshness fault allowed continued output",
        )


if __name__ == "__main__":
    main()
