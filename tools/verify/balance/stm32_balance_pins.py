#!/usr/bin/env python3
"""Execute the published YB-BST01 hardware ELF against virtual STM32 GPIO/timers.

Run from the repository root:

    uv run --offline --with unicorn --with pyelftools python tools/verify/balance/stm32_balance_pins.py

Use --image-dir for a different hardware/direct release directory. The ELF's
Flash load bytes must reproduce factory.bin exactly. All tested motor
instructions come from that ELF. This is a peripheral register/ordering test,
not a simulation of the physical TB6612, encoder electronics, or real CPU cycles.
"""

from __future__ import annotations

import argparse
import json
import struct
import sys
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
    UC_ARM_REG_PRIMASK,
    UC_ARM_REG_R0,
    UC_ARM_REG_R1,
    UC_ARM_REG_R2,
    UC_ARM_REG_SP,
    UC_CPU_ARM_CORTEX_M3,
)

ROM, RAM, RAM_SIZE = 0x08000000, 0x20000000, 20 * 1024
TIM2, TIM3, TIM4, TIM1 = 0x40000000, 0x40000400, 0x40000800, 0x40012C00
GPIOA, GPIOB, GPIOC = 0x40010800, 0x40010C00, 0x40011000
RCC, AFIO, DWT = 0x40021000, 0x40010000, 0xE0001000
NVIC_ISER, NVIC_ISPR, NVIC_ICPR = 0xE000E100, 0xE000E200, 0xE000E280
MOTOR_IRQ = 1 << 25
RESET_STATE = 0x44444444
RETURN = ROM + 0x10000
DIRECTION_MASK, PWM_MASK = 0xF000, 0xC
CR1, DIER, SR, EGR, CCMR2, CCER, CNT, PSC, ARR = (
    0,
    0xC,
    0x10,
    0x14,
    0x1C,
    0x20,
    0x24,
    0x28,
    0x2C,
)
CCR3, CCR4 = 0x3C, 0x40


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise AssertionError(detail)


class Image:
    def __init__(self, directory: Path) -> None:
        elf_bytes = (directory / "firmware.elf").read_bytes()
        self.binary = (directory / "factory.bin").read_bytes()
        self.sha = sha256(self.binary).hexdigest()
        self.elf_sha = sha256(elf_bytes).hexdigest()
        elf = ELFFile(BytesIO(elf_bytes))
        require(elf.header.e_machine == "EM_ARM", "expected ARM ELF")
        self.segments = [s for s in elf.iter_segments() if s.header.p_type == "PT_LOAD"]
        # Recreate physical Flash bytes including gaps (erased Flash). Use
        # all file-backed load segments including the RAM data initializer.
        verified = bytearray(b"\xff" * len(self.binary))
        covered = bytearray(len(self.binary))
        rodata = elf.get_section_by_name(".rodata")
        text = elf.get_section_by_name(".text")
        # Thumb code may finish at 4 mod 8 before an 8-byte aligned
        # constant. Permit exactly that linker padding, still requiring
        # every byte there to match erased Flash in the generated binary.
        if text is not None and rodata is not None and rodata["sh_addralign"] == 8:
            end = text["sh_addr"] + text["sh_size"] - ROM
            if (
                0 < end <= len(covered) - 4
                and end % 8 == 4
                and rodata["sh_addr"] == ROM + end + 4
            ):
                covered[end : end + 4] = b"\x01" * 4
        for segment in self.segments:
            if segment["p_filesz"] == 0:
                continue
            begin = segment["p_paddr"] - ROM
            end = begin + segment["p_filesz"]
            require(0 <= begin < end <= len(self.binary), "segment outside factory.bin")
            require(not any(covered[begin:end]), "overlapping ELF Flash segments")
            verified[begin:end] = segment.data()
            covered[begin:end] = b"\x01" * (end - begin)
        require(
            bytes(verified) == self.binary,
            "factory.bin differs from the ELF's Flash load image",
        )
        require(
            len(self.binary) <= 65536 and all(covered), "unexpected gaps/Flash overflow"
        )
        self.symbols = {
            s.name: s.entry.st_value
            for s in elf.get_section_by_name(".symtab").iter_symbols()
            if s.name and s.entry.st_value
        }
        self.layouts = {}
        for unit in elf.get_dwarf_info().iter_CUs():
            for die in unit.iter_DIEs():
                name = die.attributes.get("DW_AT_name")
                if die.tag != "DW_TAG_structure_type" or name is None:
                    continue
                if name.value not in (b"MotorPair", b"MotorOutput"):
                    continue
                self.layouts[name.value.decode()] = (
                    die.attributes["DW_AT_byte_size"].value,
                    {
                        child.attributes["DW_AT_name"].value.decode(): child.attributes[
                            "DW_AT_data_member_location"
                        ].value
                        for child in die.iter_children()
                        if "DW_AT_data_member_location" in child.attributes
                    },
                )
        require("MotorPair" in self.layouts, "ELF is missing MotorPair DWARF layout")
        require(
            "MotorOutput" in self.layouts, "ELF is missing MotorOutput DWARF layout"
        )

    def symbol(self, fragment: str) -> int:
        matches = [
            value for name, value in self.symbols.items() if name.endswith(fragment)
        ]
        if not matches:
            matches = [
                value for name, value in self.symbols.items() if fragment in name
            ]
        require(len(matches) == 1, f"ELF symbol {fragment!r} is missing or ambiguous")
        return matches[0]


class VirtualBoard:
    def __init__(self, image: Image, *, timer_works: bool = True) -> None:
        self.image = image
        self.uc = Uc(UC_ARCH_ARM, UC_MODE_THUMB | UC_MODE_MCLASS)
        self.uc.ctl_set_cpu_model(UC_CPU_ARM_CORTEX_M3)
        for address, length in (
            (ROM, 0x11000),
            (RAM, RAM_SIZE),
            (0x40000000, 0x26000),
            (0xE0001000, 0x1000),
            (0xE000E000, 0x1000),
        ):
            self.uc.mem_map(address, length)
        self.uc.mem_write(ROM, image.binary)
        # The common cortex_m_rt reset copies .data and zeros .bss. Start
        # at the production board run() with those load segments initialized.
        for segment in image.segments:
            if RAM <= segment["p_vaddr"] < RAM + RAM_SIZE and segment["p_filesz"]:
                self.uc.mem_write(segment["p_vaddr"], segment.data())
        self.uc.reg_write(UC_ARM_REG_SP, RAM + RAM_SIZE)
        self.put(RCC, 3)  # HSI on/ready
        self.put(RCC + 0x24, 0x08000000)  # POR/PDR
        for port in (GPIOA, GPIOB, GPIOC):
            self.put(port, RESET_STATE)
            self.put(port + 4, RESET_STATE)
        self.put(0x40013800, 0xC0)  # USART1 TXE/TC; discard diagnostic bytes
        self.put(0x40004800, 0xC0)  # USART3 TXE/TC
        self.cycles = 0
        self.timer_started: int | None = None
        self.timer_works = timer_works
        self.booting = False
        self.boot_done = False
        self.trace: list[tuple[int, int]] = []
        self.active = [0, 0]  # active PWM1 compares in physical M1/M2 order
        self.trip_at_disarm = False
        self.uc.hook_add(UC_HOOK_CODE, self._instruction)
        self.uc.hook_add(UC_HOOK_MEM_READ, self._read, begin=0x40000000, end=0x40025FFF)
        self.uc.hook_add(
            UC_HOOK_MEM_WRITE, self._write, begin=0x40000000, end=0x40025FFF
        )
        self.uc.hook_add(UC_HOOK_MEM_READ, self._read, begin=DWT, end=DWT + 0xFFF)
        self.uc.hook_add(
            UC_HOOK_MEM_WRITE, self._write, begin=NVIC_ISER, end=NVIC_ICPR + 0x40
        )
        # Test objects occupy currently unused stack-area RAM. No firmware
        # source or executable bytes are replaced by modeled code.
        self.pair = RAM + RAM_SIZE - 0x1000
        self.output = self.pair + 64
        for segment in image.segments:
            if RAM <= segment["p_vaddr"] < RAM + RAM_SIZE:
                require(
                    segment["p_vaddr"] + segment["p_memsz"] <= self.pair,
                    "test object would overlap firmware static RAM",
                )
        self.trip = image.symbol("motor7TRIPPED")

    def get(self, address: int) -> int:
        return int.from_bytes(self.uc.mem_read(address, 4), "little")

    def put(self, address: int, value: int) -> None:
        self.uc.mem_write(address, struct.pack("<I", value & 0xFFFFFFFF))

    def _instruction(self, _uc, _address, _size, _data) -> None:
        # A coherent virtual CPU/TIM1 clock, not measured Cortex-M3 cycle
        # timing. One instruction advances three virtual clock cycles.
        self.cycles += 3

    def _refresh_deadline(self) -> None:
        if self.timer_started is None or not self.timer_works:
            return
        duration = (self.get(TIM1 + PSC) + 1) * (self.get(TIM1 + ARR) + 1)
        if self.cycles - self.timer_started >= duration:
            self.timer_started = None
            self.put(TIM1 + SR, self.get(TIM1 + SR) | 1)
            self.put(TIM1 + CR1, self.get(TIM1 + CR1) & ~1)
            if self.get(TIM1 + DIER) & 1:
                self.put(NVIC_ISPR, self.get(NVIC_ISPR) | MOTOR_IRQ)

    def _read(self, _uc, _access, address, _size, _value, _data) -> None:
        if address == DWT + 4:
            self.put(address, self.cycles)
        elif address == RCC:
            value = self.get(address)
            for on, ready in ((0, 1), (16, 17), (24, 25)):
                value = (value & ~(1 << ready)) | (((value >> on) & 1) << ready)
            self.put(address, value)
        elif address == RCC + 4:
            value = self.get(address)
            self.put(address, (value & ~0xC) | ((value & 3) << 2))
        elif TIM1 <= address < TIM1 + 0x100:
            self._refresh_deadline()

    def _write(self, _uc, _access, address, _size, value, _data) -> None:
        if TIM1 <= address < TIM1 + 0x100:
            self._refresh_deadline()
            if address == TIM1 + CR1:
                if self.trip_at_disarm and value == 12:
                    self.trip_at_disarm = False
                    self.put(TIM1 + SR, self.get(TIM1 + SR) | 1)
                    if self.get(TIM1 + DIER) & 1:
                        self.put(NVIC_ISPR, self.get(NVIC_ISPR) | MOTOR_IRQ)
                self.timer_started = self.cycles if value & 1 else None
            elif address == TIM1 + EGR and value & 1 and not self.get(TIM1 + CR1) & 4:
                self.put(TIM1 + SR, self.get(TIM1 + SR) | 1)
            self.trace.append((address, value))
        elif address in (RCC + 0x10, RCC + 0x0C):
            # Reset peripherals on the respective APB reset bits.
            timers = (
                ((TIM2, 1), (TIM3, 2), (TIM4, 4))
                if address == RCC + 0x10
                else ((TIM1, 1 << 11),)
            )
            for timer, mask in timers:
                if value & mask:
                    self.uc.mem_write(timer, bytes(0x80))
        elif address == TIM2 + EGR and value & 1:
            self.active = [self.get(TIM2 + CCR4), self.get(TIM2 + CCR3)]
            self.trace.append((address, value))
        elif address in (TIM2 + CCR3, TIM2 + CCR4, TIM2 + CCER, TIM2 + CR1):
            self.trace.append((address, value))
        elif address == GPIOB + 0x10:
            old = self.get(GPIOB + 0xC)
            new = (old & ~(value >> 16)) | (value & 0xFFFF)
            if self.get(TIM2 + CCER) & 0x1100:
                for index, mask in enumerate((0x3000, 0xC000)):
                    if (old ^ new) & mask:
                        require(
                            self.active[index] == 0,
                            "direction changed while prior compare was still active",
                        )
            self.put(GPIOB + 0xC, new)
            self.trace.append((address, value))
        elif address in (GPIOA + 0x10, GPIOC + 0x10):
            old = self.get(address - 4)
            self.put(address - 4, (old & ~(value >> 16)) | (value & 0xFFFF))
        elif address == NVIC_ICPR:
            self.put(NVIC_ISPR, self.get(NVIC_ISPR) & ~value)
        elif self.booting and address == TIM4 + CR1 and value & 1:
            self.boot_done = True
            self.uc.emu_stop()

    def boot(self) -> None:
        self.booting = True
        self.uc.emu_start(self.image.symbol("3bsp3run") | 1, RETURN, count=4_000_000)
        self.booting = False
        require(
            self.boot_done,
            f"BSP did not complete encoders (PC={self.uc.reg_read(UC_ARM_REG_PC):#x})",
        )
        # Some emulators stop a memory-hooked write before committing it.
        # The final TIM4 CR1 is checked below, not repaired in the model.
        self.uc.reg_write(UC_ARM_REG_SP, RAM + RAM_SIZE)
        self.uc.mem_write(self.pair, bytes(self.image.layouts["MotorPair"][0]))
        self.uc.mem_write(self.output, bytes(self.image.layouts["MotorOutput"][0]))

    def call(self, fragment: str, *args: int) -> int:
        for register, arg in zip((UC_ARM_REG_R0, UC_ARM_REG_R1, UC_ARM_REG_R2), args):
            self.uc.reg_write(register, arg)
        self.uc.reg_write(UC_ARM_REG_LR, RETURN | 1)
        self.uc.emu_start(self.image.symbol(fragment) | 1, RETURN, count=100_000)
        require(self.uc.reg_read(UC_ARM_REG_PC) == RETURN, f"{fragment} did not return")
        return self.uc.reg_read(UC_ARM_REG_R0)

    def apply(self, values: tuple[int, int], *, balance: bool) -> bool:
        # Rust's target ABI passes the two i16 values packed into r1. The
        # production apply_balance is inlined; execute the exact shared map
        # function with its compile-time zero-direction value, then the
        # exact apply_output. Fault/jog uses the public emitted apply symbol.
        packed = int.from_bytes(struct.pack("<hh", *values), "little")
        self.trace.clear()
        if balance:
            self.call("MotorOutput19with_zero_direction", self.output, packed, 1)
            accepted = self.call("9MotorPair12apply_output", self.pair, self.output)
        else:
            accepted = self.call("9MotorPair5apply", self.pair, packed)
        require(accepted in (0, 1), f"unexpected bool return {accepted}")
        require(
            self.uc.reg_read(UC_ARM_REG_PRIMASK) == 0, "apply failed to restore PRIMASK"
        )
        # Simulate the next natural TIM2 update transferring the preload.
        self.active = [self.get(TIM2 + CCR4), self.get(TIM2 + CCR3)]
        return bool(accepted)

    def tripped(self) -> bool:
        return bool(self.uc.mem_read(self.trip, 1)[0])

    def state(self) -> dict[str, int]:
        return {
            "direction": self.get(GPIOB + 0xC) & DIRECTION_MASK,
            "ccr3": self.get(TIM2 + CCR3),
            "ccr4": self.get(TIM2 + CCR4),
            "pwm_enable": self.get(TIM2 + CCER),
            "pwm_timer": self.get(TIM2 + CR1),
            "deadline_mode": self.get(TIM1 + CR1),
            "deadline_irq": self.get(TIM1 + DIER),
            "deadline_status": self.get(TIM1 + SR),
            "pwm_gpio": self.get(GPIOA) & 0xFF00,
            "direction_gpio": self.get(GPIOB + 4) & 0xFFFF0000,
        }

    def verify_boot(self, working: bool) -> None:
        require(
            self.get(TIM2 + PSC) == 0 and self.get(TIM2 + ARR) == 999,
            "wrong PWM period",
        )
        require(self.get(TIM2 + CCMR2) == 0x6868, "wrong PWM mode/preload")
        require(
            self.get(TIM1 + PSC) == 71 and self.get(TIM1 + ARR) == 11999,
            "wrong independent deadline",
        )
        require(
            self.get(NVIC_ISER) & MOTOR_IRQ != 0
            if working
            else self.get(NVIC_ISER) & MOTOR_IRQ == 0,
            "wrong TIM1 interrupt enable",
        )
        require(self.get(AFIO + 4) & 0x300 == 0, "TIM2 unexpectedly remapped")
        for timer in (TIM3, TIM4):
            require(
                self.get(timer + 0x18) == 0x0161 and self.get(timer + CCER) == 0x21,
                "encoder config mismatch",
            )
            require(
                self.get(timer + 8) == 3 and self.get(timer + ARR) == 0xFFFF,
                "encoder mode/period mismatch",
            )
            require(self.get(timer + CR1) == 1, "encoder counter disabled")
        state = self.state()
        require(
            state["ccr3"] == state["ccr4"] == state["direction"] == 0,
            "startup unexpectedly energizes outputs",
        )
        require(
            state["deadline_irq"] == state["deadline_status"] == 0,
            "startup leaves active deadline",
        )
        require(
            state["pwm_enable"] == (0x1100 if working else 0),
            "wrong startup PWM enable",
        )
        require(
            state["pwm_timer"] == (0x81 if working else 0),
            "wrong startup PWM timer state",
        )
        require(
            state["pwm_gpio"] == (0xBB00 if working else 0x2200),
            "wrong startup PWM GPIO modes",
        )
        require(
            state["direction_gpio"] == (0x33330000 if working else 0x22220000),
            "wrong startup direction GPIO modes",
        )

    def verify_output(self, values: tuple[int, int], *, balance: bool) -> None:
        require(self.apply(values, balance=balance), f"apply rejected {values}")
        expected = 0
        for value, positive, negative in zip(
            values, (0x1000, 0x8000), (0x2000, 0x4000)
        ):
            expected |= (
                positive
                if value > 0 or (balance and value == 0)
                else negative
                if value < 0
                else 0
            )
        state = self.state()
        require(
            state["direction"] == expected, f"direction mismatch for {values}: {state}"
        )
        require(
            (state["ccr4"], state["ccr3"]) == tuple(min(abs(v), 1000) for v in values),
            f"PWM/channel mismatch for {values}: {state}",
        )
        require(
            state["deadline_mode"] == (13 if any(values) else 12),
            "deadline CEN mode mismatch",
        )
        require(
            state["deadline_irq"] == int(any(values)) and state["deadline_status"] == 0,
            "deadline IRQ/status mismatch",
        )
        require(
            state["pwm_enable"] == 0x1100 and state["pwm_timer"] == 0x81,
            "normal output disabled PWM",
        )
        if any(values):
            timer_start = max(
                i for i, w in enumerate(self.trace) if w == (TIM1 + CR1, 13)
            )
            for i, (address, value) in enumerate(self.trace):
                if address in (TIM2 + CCR3, TIM2 + CCR4) and value:
                    require(
                        i > timer_start,
                        "nonzero compare written before deadline was armed",
                    )

    def verify_hard_stop(self) -> None:
        state = self.state()
        for name in (
            "direction",
            "ccr3",
            "ccr4",
            "pwm_enable",
            "pwm_timer",
            "deadline_mode",
            "deadline_irq",
            "deadline_status",
        ):
            require(state[name] == 0, f"fault failed to clear {name}: {state}")
        require(
            state["pwm_gpio"] == 0x2200 and state["direction_gpio"] == 0x22220000,
            "fault failed to route PWM/direction to safe GPIO",
        )
        require(self.get(GPIOA + 0xC) & PWM_MASK == 0, "fault PWM GPIO latch not low")
        require(self.tripped(), "fault failed to latch")


def check(image: Image) -> dict:
    board = VirtualBoard(image)
    board.boot()
    board.verify_boot(True)
    startup = board.state()
    # Exercise same-sign, opposite-sign, zero component, simultaneous
    # reversal, signed saturation, and switching balance/stop semantics.
    cases = [
        ((0, 0), True),
        ((120, -320), True),
        ((240, -100), True),
        ((-240, 320), True),
        ((-32768, 32767), True),
        ((0, 500), True),
        ((-400, 0), True),
        ((0, 0), True),
        ((0, 0), False),
        ((240, 0), False),
        ((0, -240), False),
        ((0, 0), False),
    ]
    for values, balance in cases:
        board.verify_output(values, balance=balance)
    # A stale UIF without interrupt authority, and an enabled IRQ before
    # UIF arrives, must not latch a fault.
    board.put(TIM1 + SR, 1)
    board.call("TIM1_UP")
    require(not board.tripped(), "disarmed IRQ latched an emergency")
    board.verify_output((120, 120), balance=True)
    board.call("TIM1_UP")
    require(not board.tripped(), "armed but unexpired IRQ latched an emergency")
    board.cycles += 12000 * 72
    board._refresh_deadline()
    require(
        board.get(TIM1 + SR) & 1 and not board.get(TIM1 + CR1) & 1,
        "modeled timer did not expire",
    )
    require(
        board.get(NVIC_ISPR) & MOTOR_IRQ != 0, "modeled TIM1 update did not pend IRQ"
    )
    # Invoke the actual ISR entry point, dropping simulated exception
    # delivery complexity but preserving the firmware's IRQ instructions.
    board.call("TIM1_UP")
    board.verify_hard_stop()
    require(
        not board.apply((50, 50), balance=True), "latched trip accepted nonzero balance"
    )
    board.verify_hard_stop()

    reset = VirtualBoard(image)
    reset.boot()
    reset.verify_output((200, -300), balance=True)
    reset.call("motor14emergency_stop")
    reset.verify_hard_stop()

    pending = VirtualBoard(image)
    pending.boot()
    pending.verify_output((200, -300), balance=True)
    pending.cycles += 12000 * 72
    pending._refresh_deadline()
    require(
        not pending.apply((300, 300), balance=True),
        "expired cutoff was silently refreshed",
    )
    pending.verify_hard_stop()

    crossing = VirtualBoard(image)
    crossing.boot()
    crossing.verify_output((200, -300), balance=True)
    crossing.trip_at_disarm = True
    require(
        not crossing.apply((300, -400), balance=True),
        "expiry while stopping deadline lost",
    )
    crossing.verify_hard_stop()

    stopping = VirtualBoard(image)
    stopping.boot()
    stopping.verify_output((-200, 300), balance=True)
    stopping.trip_at_disarm = True
    require(
        not stopping.apply((0, 0), balance=True),
        "expiry during normal zero transition lost",
    )
    stopping.verify_hard_stop()

    failed = VirtualBoard(image, timer_works=False)
    failed.boot()
    failed.verify_boot(False)
    return {
        "factory_sha256": image.sha,
        "elf_sha256": image.elf_sha,
        "factory_bytes": len(image.binary),
        "startup": startup,
        "outputs_checked": len(cases),
        "checks": [
            "BSP startup",
            "encoder configuration",
            "normal mapped duty",
            "preload before direction change",
            "deadline before nonzero compare",
            "disarmed/unexpired IRQ",
            "cutoff ISR",
            "latched cutoff",
            "emergency_stop",
            "pending expiry during apply",
            "expiry during deadline disarm",
            "expiry during zero transition",
            "failed cutoff self-test",
        ],
        "scope": "Production ARM instructions, virtual MMIO and virtual DWT/TIM1 clock; "
        "IRQ entry called explicitly; physical timing/electrical outputs unmeasured.",
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--image-dir",
        type=Path,
        default=ROOT / "target/firmware/stm32-yb-bst01/balance/hardware/direct",
    )
    args = parser.parse_args()
    print(json.dumps(check(Image(args.image_dir)), indent=2))


if __name__ == "__main__":
    main()
