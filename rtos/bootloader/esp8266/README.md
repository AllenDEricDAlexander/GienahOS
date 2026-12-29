# Xtensa LX106 second-stage bootloader for QEMU

This is an opt-in boot path for the QEMU `lx60-nommu` machine. It runs the same bare-metal GienahOS NodeMCU firmware that normally enters through its existing QEMU reset vector. The physical ESP8266 firmware continues to use eboot by default, including the existing SDK Wi-Fi build.

## Memory layout

The QEMU machine has much larger memory-backed address regions than the physical ESP8266. The second-stage loader uses those regions to keep its executable code and two candidate payloads isolated from the application's existing link addresses.

| Region | Address |
|---|---|
| Loader reset vector and executable code | `0x50000000` |
| Loader data and stack | `0x60000000..0x6000FFFF` |
| Immutable slot A | `0x61000000..0x611FFFFF` |
| Immutable slot B | `0x61200000..0x613FFFFF` |
| Two retained metadata pages (4 KiB each) | `0x62000000..0x62001FFF` |
| Validated slot handoff record | `0x62002000..0x6200201F` |
| Immutable initial metadata seed | `0x62100000..0x62101FFF` |

The application link addresses are unchanged.

- IRAM `.text` at `0x40100000`, containing the real GienahOS exception vectors and `_start`.
- DRAM `.data` at `0x3FFE8000`.
- IROM `.irom0.text` at `0x40210000`.

The packer extracts these three sections from each independently built QEMU ELF. It excludes the application's QEMU reset vector so the second-stage loader owns the reset address.

Each slot carries the common `GNBI` integrity header and a `GXLX` segment table. The common journal tracks the confirmed image and an optional one-attempt trial. Before copying a selected firmware, the loader checks its full payload CRC-32, exact segment addresses, non-overlapping byte ranges, length limits and entry point. It then verifies the copied bytes and records a handoff with the selected slot, image CRC, image length and journal sequence.

Application initialization still runs the existing `_start`, board init, HAL, OS services and scheduler. The firmware acknowledges a trial only after its own readiness checks and checks the handoff against the verified original slot and live IRAM/IROM code. The journal commit changes the active slot atomically at the record level.

## Reset and persistence

On the installed QEMU Xtensa device model, writing `0xDEAD` to FPGA register `0x9D020010` requests a system reset. The normal shell-controlled trial and reboot paths use this guest register.

The QEMU model does not emulate the physical ESP8266 Flash or its hardware watchdog. Slot payloads and the factory seed enter the emulated machine through generic loader devices. The two journal pages simulate erased/programmed bytes in reset-retained SRAM. A new QEMU process starts from the factory seed. Actual power loss across separate emulator processes is covered by the common journal's host-side NOR fault-injection tests.

The fault acceptance test builds a real RTOS image with deliberately insufficient startup heap. This candidate panics before confirmation. QMP requests an external system reset, after which the loader selects the previously confirmed slot and starts the real RTOS shell.

## Commands

Build and validate the full QEMU flow.

```bash
python3 tools/verify/qemu/test_esp8266_bootloader_qemu.py --offline
```

The test builds independent firmware artifacts in `target/esp-bootloader-test`, verifies A/B trial switching, confirmation and guest reboot, exercises a real startup failure and external-reset rollback, and verifies rejection of CRC corruption and an invalid segment destination. It also switches between a shell-only build and a full IoT service build, verifies the Web request flow and MQTT connection, and switches back to the shell-only build. The full IoT trial uses eight tasks and a 16 KiB heap to fit the existing LX106 DRAM linker budget.

To use prebuilt artifacts:

```bash
python3 tools/image/esp8266_ab_image.py \
  --loader <loader.elf> \
  --slot-a <rtos-a.elf> \
  --slot-b <rtos-b.elf> \
  --output-dir <output-dir> \
  --toolchain-bin <xtensa-bin>
```

The packer prints the complete QEMU launch command for those artifacts. It accepts only QEMU NodeMCU ELFs.

## Physical A/B considerations

A physical dual-slot implementation requires a separate, permanently reserved first-stage loader, independently verified application slots, persistent Flash journal pages and an authenticated or integrity-checked handoff. The second-stage and application startup code must preserve the selected XIP bank across initialization and later Flash operations.

The locally installed Arduino SDK's `mmu_iram.cpp` describes `Cache_Read_Enable(map,p,v)`. Its comments indicate that map values 0 and 1 appear to select even and odd 1 MiB Flash banks, while describing the ROM API as underdocumented and the second parameter's meaning as incomplete. The existing GienahOS physical startup currently hardcodes bank zero. A physical loader must therefore first validate the bank mapping, the loader's IRAM residency while changing cache mode, boot-time stack and data copy, and the chosen RTC or memory handoff. SDK RF/lwIP startup has additional cache-management behavior.

The QEMU memory-copy method cannot establish these hardware properties. The production defaults continue using the validated eboot image layout, and physical native A/B plus power-failure recovery remain hardware acceptance tasks. CRC-32 protects against accidental corruption and provides no cryptographic image authentication.
