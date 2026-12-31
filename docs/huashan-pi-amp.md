# Sophgo CV1812H (Huashan Pi) Asymmetric Dual-Core (AMP) Guide

This guide documents the **64-bit RISC-V (`RV64GC` / `riscv64gc-unknown-none-elf`) Asymmetric Multi-Processing (AMP)** port of **GienahOS** on the **Sophgo CV1812H (Huashan Pi)** SoC.

On Huashan Pi, GienahOS runs as a pure-Rust `no_std` Machine-Mode (`M-mode`) deterministic RTOS on the secondary **`XuanTie C906L @ 700 MHz`** core (`BLCP_2ND`) inside a reserved 2 MiB DDR3L physical carveout (`0x8FE0_0000..0x9000_0000`), while the primary **`XuanTie C906 @ 1.0 GHz`** core runs official Sophgo/Huashan Pi Linux with an `Sv39` MMU. The two cores exchange 8-byte `cmdqu_t` commands over the CV1812H hardware mailbox (`0x0190_0000`), preserving GienahOS's flat physical address space and 1000 Hz preemptive real-time guarantees without re-implementing Linux multimedia, NPU, or TCP/IP stacks in the RTOS.

## Table of Contents

- [Asymmetric Dual-Core (AMP) Architecture](#asymmetric-dual-core-amp-architecture)
- [Physical Memory Map & Peripheral Partitioning](#physical-memory-map--peripheral-partitioning)
- [RV64GC M-Mode Kernel Port & T-Head C906 Timer Quirks](#rv64gc-m-mode-kernel-port--t-head-c906-timer-quirks)
- [Inter-Core `rtos_cmdqu` Wire Protocol & `mbox` Shell](#inter-core-rtos_cmdqu-wire-protocol--mbox-shell)
- [Prerequisites](#prerequisites)
- [Build & Hardware-Free QEMU Verification](#build--hardware-free-qemu-verification)
- [Zero-Brick TF-Card `fip.bin` Packaging & Rollback Runbook](#zero-brick-tf-card-fipbin-packaging--rollback-runbook)
- [Troubleshooting & Recovery](#troubleshooting--recovery)

---

## Asymmetric Dual-Core (AMP) Architecture

```mermaid
flowchart TB
    subgraph SoC["Sophgo CV1812H SoC (Huashan Pi — 256 MiB DDR3L 0x8000_0000..0x9000_0000)"]
        subgraph Core0["Core 0: XuanTie C906B @ 1.0 GHz (CPU_LINUX = 1)"]
            Linux["Sophgo / Huashan Pi Linux (Sv39 MMU)<br/>/dev/cvi-rtos-cmdqu + optional server/iot"]
            LinuxIO["0.5 TOPS TPU | ISP / MIPI CSI & DSI | HDMI<br/>Wi-Fi / Ethernet | UART0 (0x0414_0000) | WDT0 (0x0301_0000)"]
        end

        subgraph IPC["Hardware Inter-Core IPC & Shared DRAM"]
            Mbox["CV1812H Hardware Mailbox @ 0x0190_0000<br/>8 x 64-bit MAILBOX_REG_BUFF @ 0x0190_0400 (PLIC IRQ 61)"]
            Carveout["BLCP_2ND Reserved DDR3L Carveout<br/>0x8FE0_0000..0x9000_0000 (Top 2 MiB)"]
        end

        subgraph Core1["Core 1: XuanTie C906L @ 700 MHz (CPU_RTOS = 2 / BLCP_2ND)"]
            RTOS["GienahOS RV64GC M-Mode RTOS (no_std, flat physical RAM)<br/>1000 Hz Preemptive Scheduler + Interactive Shell"]
            RTOSIO["CLINT (0x7400_0000, 25 MHz) | PLIC (0x7000_0000)<br/>UART1 (0x0415_0000, 40-pin) | WDT1 (0x0301_1000)<br/>DW_apb_gpio (0x0302_0000) | PWM0 (0x0306_0000) | SARADC (0x030F_0000)"]
        end
    end

    Linux --- LinuxIO
    RTOS --- RTOSIO
    Linux <-->|"8-byte cmdqu_t doorbell"| Mbox
    Mbox <-->|"IRQ 61 / poll"| RTOS
    RTOS ---|"Linked @ 0x8FE0_0000"| Carveout
```

### Core Responsibilities

| Property | Core 0 (`C906B` / `CPU_LINUX = 1`) | Core 1 (`C906L` / `BLCP_2ND` / `CPU_RTOS = 2`) |
| --- | --- | --- |
| **CPU & Clock** | XuanTie `C906 @ 1.0 GHz` (`RV64GC` + `Sv39` MMU) | XuanTie `C906L @ 700 MHz` (`RV64GC`, pure `M-mode`, no MMU) |
| **Operating System** | Official Sophgo / Huashan Pi Linux | **GienahOS** `no_std` 1000 Hz preemptive RTOS |
| **DRAM Allocation** | Lower `254 MiB` (`0x8000_0000..0x8FE0_0000`) managed by Linux | Top `2 MiB` (`0x8FE0_0000..0x9000_0000`, `BLCP_2ND_RUNADDR`) |
| **Boot Stage** | FSBL → OpenSBI → U-Boot → Linux kernel | FSBL loads `BLCP_2ND` (`cvirtos.bin`) from `fip.bin` to `0x8FE0_0000` and releases `C906L` reset |
| **Console UART** | `UART0 @ 0x0414_0000` (Linux boot & TTY console) | Dedicated `UART1 @ 0x0415_0000` (`115200 8N1` on 40-pin header) |
| **Watchdog** | `WDT0 @ 0x0301_0000` (`DW_apb_wdt`) | Dedicated `WDT1 @ 0x0301_1000` (`DW_apb_wdt`, Idle-aggregated) |
| **High-Level Subsystems** | `0.5 TOPS TPU`, ISP/MIPI CSI/DSI, HDMI, SD/eMMC, USB, Wi-Fi/Ethernet, optional [`server/iot`](../server/iot/backend/README.md) | Hard real-time control, deterministic GPIO/PWM/SARADC sampling, watchdog supervision, and `rtos_cmdqu` IPC |

> [!NOTE]
> **AMP Network Isolation**: Because Linux on Core 0 owns Wi-Fi, Ethernet, and the full TCP/IP stack (and can host `gienah-iot-server` locally), [`tools/build/firmware_profile.py`](../tools/build/firmware_profile.py) intentionally rejects `gienah-node` IoT network profiles (`web`, `mqtt`, `ota`) when `BOARD=cv1812h-huashan-pi`. Cross-core coordination flows through the hardware mailbox instead.

---

## Physical Memory Map & Peripheral Partitioning

All physical addresses are defined in [`rtos/hal/cv1812h/src/memmap.rs`](../rtos/hal/cv1812h/src/memmap.rs) and [`rtos/hal/cv1812h/src/peripherals.rs`](../rtos/hal/cv1812h/src/peripherals.rs):

| Region / Peripheral | CV1812H Physical Address | QEMU `riscv64` `virt` Equivalent | Owner & Notes |
| --- | --- | --- | --- |
| `DRAM_BASE` (256 MiB DDR3L) | `0x8000_0000..0x9000_0000` | `0x8000_0000` (`QEMU_VIRT_BASE`) | Shared SoC DRAM; QEMU links RTOS directly at `0x8000_0000` |
| `BLCP_2ND_RUNADDR` (2 MiB) | `0x8FE0_0000..0x9000_0000` | N/A (`0x8000_0000` in QEMU) | **GienahOS (`C906L`)** `.text`, `.rodata`, `.data`, `.bss`, 4 KiB ISR stack, and kernel heap |
| `MAILBOX_REG_BASE` | `0x0190_0000` | In-memory 8-slot `Simulated` backend | **Shared AMP IPC** doorbell, mask, status & clear registers |
| `MAILBOX_REG_BUFF` | `0x0190_0400` (`8 × 8 B`) | In-memory 8-slot `Simulated` backend | **Shared AMP IPC** 8-channel 64-bit `cmdqu_t` message slots (PLIC IRQ `61`) |
| `WDT0_BASE` (`DW_apb_wdt`) | `0x0301_0000` | Shadow counter | **Linux (`C906B`)** watchdog — untouched by GienahOS |
| `WDT1_BASE` (`DW_apb_wdt`) | `0x0301_1000` | Shadow counter (`Cv1812hWatchdog`) | **GienahOS (`C906L`)** hardware watchdog (`WDOG_CRR = 0x76`) |
| `GPIO0..GPIO3` (`DW_apb_gpio`) | `0x0302_0000..0x0302_3FFF` | Shadow `[u32; 4]` bitmasks | 4 banks × 32 pins (`0..127`), `0x1000` bank stride ([`gpio.rs`](../rtos/hal/cv1812h/src/gpio.rs)) |
| `PWM0_BASE` (4-ch PWM) | `0x0306_0000` | Shadow channel state (`Cv1812hPwm`) | Channels `0..3`, `100 MHz` reference clock |
| `SARADC_BASE` (12-bit ADC) | `0x030F_0000` | Simulated 12-bit samples (`Cv1812hSarAdc`) | Channels `0..3`, `0..=4095` raw (`3300 mV` full-scale) |
| `UART0_BASE` (`DW_apb_uart`) | `0x0414_0000` | `0x1000_0000` (`NS16550A`, `reg_shift = 0`) | **Linux (`C906B`)** primary console on physical hardware |
| `UART1_BASE` (`DW_apb_uart`) | `0x0415_0000` | Mapped to `UART0` stdio in QEMU | **GienahOS (`C906L`)** `115200 8N1` console (`reg_shift = 2`, `25 MHz` APB, divisor `14`) |
| `UART2..UART4` (`DW_apb_uart`) | `0x0416_0000`, `0x0417_0000`, `0x041C_0000` | N/A | Auxiliary APB / RTC-domain UART blocks |
| `PLIC_BASE` | `0x7000_0000` | `0x0C00_0000` (`QEMU_PLIC_BASE`) | M-mode context `2 * hart`; `MBOX_INT_C906_2ND = 61` |
| `CLINT_BASE` | `0x7400_0000` (`25 MHz`) | `0x0200_0000` (`10 MHz` SiFive CLINT) | M-mode software (`MSIP`) and timer (`MTIP`) interrupts |

---

## RV64GC M-Mode Kernel Port & T-Head C906 Timer Quirks

The 64-bit RISC-V portable layer in [`rtos/kernel/src/port/riscv64.rs`](../rtos/kernel/src/port/riscv64.rs) runs strictly in Machine Mode (`M-mode`) with the `lp64` integer ABI:

- **256-Byte Task Context Frame**: `Riscv64ContextFrame` (`#[repr(C, align(16))]`, `32 × u64`) saves all 30 general-purpose registers (`ra`, `gp`, `tp`, `t0..t6`, `s0..s11`, `a0..a7`) plus `mepc` and `mstatus` (`MPP = M-mode`, `MPIE = 1`).
- **Dedicated 4 KiB ISR Stack**: `_gienah_riscv64_isr_stack` isolates trap execution from task stacks and places a 16-byte (`4 × 0xA5A5_A5A5`) canary guard band at the bottom, checked on every trap dispatch. Nested traps detect when `sp` is already inside the ISR stack window so outer frames are never clobbered.
- **64-Bit Stack & Heap Defaults**: [`tools/build/firmware_profile.py`](../tools/build/firmware_profile.py) automatically scales default capacities for 64-bit pointer width on `cv1812h-huashan-pi` (`IDLE = 2048 B`, `os_shell = 4608 B`, default `heap_bytes = 32768 B`).
- **Synchronous & Asynchronous Context Switching**:
  - Task-level `yield_cpu()` executes an M-mode `ecall` (`mcause = 11`, advancing `mepc += 4`).
  - ISR or deferred preemption `request_yield()` latches `YIELD_PENDING` and asserts CLINT `msip[hart] = 1` (`IRQ_M_SOFT`, `mcause` interrupt code `3`).
- **T-Head `C906` CLINT Compliance (`thead,c906-clint`)**:
  - Unlike SiFive CLINT on QEMU `virt` (`0x0200_0000`, `10 MHz`, MMIO `mtime` at `+0xBFF8`), the T-Head `C906` CLINT at `0x7400_0000` (`25 MHz`, `25,000` ticks per 1 ms OS tick) exposes **no MMIO `mtime` register** and **prohibits 64-bit `sd` MMIO writes** (`clint,has-no-64bit-mmio`).
  - When `has_mmio_mtime = false` (`Cv1812hClock::C906L_700MHZ`), GienahOS reads the monotonic 64-bit counter via `csrr time` (`0xC01`) and updates `mtimecmp` (`+0x4000 + 8 * hart`) using an atomic glitch-free sequence of three 32-bit `sw` writes (`hi = 0xFFFF_FFFF` → `lo = next as u32` → `hi = (next >> 32) as u32`).

---

## Inter-Core `rtos_cmdqu` Wire Protocol & `mbox` Shell

[`rtos/hal/cv1812h/src/mailbox.rs`](../rtos/hal/cv1812h/src/mailbox.rs) implements [`CmdQuPacket`](../rtos/hal/cv1812h/src/mailbox.rs) and [`Cv1812hMailbox`](../rtos/hal/cv1812h/src/mailbox.rs) with binary wire compatibility for Sophgo's Linux `/dev/cvi-rtos-cmdqu` driver (`cvi_mailbox.h` / `rtos_cmdqu.h`).

### 8-Byte `cmdqu_t` (`CmdQuPacket`) Layout

Each of the 8 mailbox channels (`0..7`) occupies one little-endian 64-bit slot at `MAILBOX_REG_BUFF + channel * 8` (`0x0190_0400..0x0190_043F`):

| Byte Offset | Bit Range | Field | Type | Description |
| --- | --- | --- | --- | --- |
| `+0` | `[7:0]` | `ip_id` | `u8` | Subsystem / functional IP identifier (`0..=255`) |
| `+1` | `[14:8]` | `cmd_id` | `u7` (`0..=0x7F`) | 7-bit command ID (`> 0x7F` returns `HalError::InvalidChannel`) |
| `+1` | `[15]` | `block` | `bool` (`0x80`) | `1` when caller requests synchronous blocking completion |
| `+2` | `[23:16]` | `linux_valid` | `u8` | `1` when packet was originated by Linux (`CPU_LINUX = 1`), else `0` |
| `+3` | `[31:24]` | `rtos_valid` | `u8` | `1` when packet was originated by GienahOS (`CPU_RTOS = 2`), else `0` |
| `+4..+7` | `[63:32]` | `param_ptr` | `u32` | 32-bit physical DDR3L address or inline 32-bit scalar payload |

### Hardware Doorbell Handshake (`MAILBOX_REG_BASE = 0x0190_0000`)

- **RTOS → Linux (`Cv1812hMailbox::send_to_linux`)**:
  1. Scans channels `0..7` for a free slot whose bit is clear in `mbox_status` (`+0x70`), `cpu_mbox_en[1]` (`+0x04`), `cpu_mbox_int_raw[1]` (`+0x2C`), `cpu_mbox_en[2]` (`+0x08`), and `cpu_mbox_int_raw[2]` (`+0x3C`), and whose buffer valid bytes (`linux_valid`, `rtos_valid`) are both `0` (returns `HalError::Busy` if all 8 channels are occupied).
  2. Clears `1 << ch` in `cpu_mbox_en[CPU_RTOS]`, writes the 64-bit `CmdQuPacket` (`rtos_valid = 1`) to `MAILBOX_REG_BUFF[ch]`, and executes a `SeqCst` memory fence.
  3. Clears any stale latch in `cpu_mbox_int_clr[CPU_LINUX]` (`+0x20`), enables `1 << ch` in `cpu_mbox_en[CPU_LINUX]` (`+0x04`), and rings the hardware doorbell via `mbox_set` (`+0x60`).
- **Linux → RTOS (`Cv1812hMailbox::poll_from_linux` / PLIC IRQ `61`)**:
  1. Checks pending unmasked bits in `cpu_mbox_int_int[CPU_RTOS]` (`+0x38`) and `cpu_mbox_int_raw[CPU_RTOS]` (`+0x3C`).
  2. Reads the 64-bit `CmdQuPacket` from `MAILBOX_REG_BUFF[ch]`, zeroes the 64-bit slot first, executes a `SeqCst` fence, disables `1 << ch` in `cpu_mbox_en[CPU_RTOS]`, and acknowledges `cpu_mbox_int_clr[CPU_RTOS]` (`+0x30`).

### Interactive `mbox` Shell Commands

Registered by [`embedded/boards/riscv64/huashan-pi/src/bsp.rs`](../embedded/boards/riscv64/huashan-pi/src/bsp.rs), connect to GienahOS over `UART1` (`115200 8N1`) on physical hardware or stdio in `make qemu-huashan`:

| Shell Command | Arguments & Example | Purpose & Expected Output |
| --- | --- | --- |
| `mbox status` | `mbox status` (or `mbox`) | Print active backend (`hardware` vs. `simulated`), cumulative counters (`tx`, `rx`, `sim_injected`, `busy`), 16-slot PLIC ISR ring depth (`irq_queued`), and `last_rx` summary |
| `mbox send` | `mbox send <ip> <cmd_0_127> <param>`<br/>e.g. `mbox send 1 2 0x8fe10000` | Allocate a free channel (`0..7`), write an RTOS-originated `cmdqu_t` (`rtos_valid = 1`), and ring `CPU_LINUX` (`AMP TX ch=0 ip=1 cmd=2 param=0x8fe10000 ...`) |
| `mbox poll` | `mbox poll` | Drain both the 16-entry PLIC IRQ ring and pending `CPU_LINUX → CPU_RTOS` mailbox slots (`AMP RX count=...`) |
| `mbox sim-linux` | `mbox sim-linux <ip> <cmd_0_127> <param>`<br/>e.g. `mbox sim-linux 1 2 305419896` | *(QEMU `--features qemu` only)* Inject a synthetic Linux → RTOS request, poll it into `last_rx`, and verify round-trip RTOS → Linux ACK (`AMP RX->ACK ch=0 ip=1 cmd=2 param=0x12345678 (305419896)`) |

---

## Prerequisites

| Tool | Version | Purpose |
| --- | --- | --- |
| Rust (`rustup`) | `1.80.0+` (`stable`) | [`rust-toolchain.toml`](../rust-toolchain.toml) automatically includes `riscv64gc-unknown-none-elf` |
| Python | `3.11+` | Profile planner, ELF64 `BLCP_2ND` extractor, `fip.bin` packager, and QEMU test runner |
| GNU Make | `3.81+` | Root build, QEMU simulation, and FIP packaging targets in [`Makefile`](../Makefile) |
| QEMU (`qemu-system-riscv64`) | `8.0+` (`9.x` recommended) | Hardware-free `RV64GC` M-mode RTOS & simulated AMP mailbox verification |
| Sophgo `fiptool.py` *(Optional)* | `cvi_mmf_sdk` (`cv181x`) | Required only on the machine executing Mode A direct `fip.bin` repacking |

Ensure the RISC-V bare-metal target is installed:

```bash
rustup target add riscv64gc-unknown-none-elf
```

---

## Build & Hardware-Free QEMU Verification

### 1. Inspect the Firmware Profile & Memory Budget Plan

```bash
make plan BOARD=cv1812h-huashan-pi PROFILE=huashan-amp
# Or inspect the minimal generic RTOS shell profile:
make plan BOARD=cv1812h-huashan-pi PROFILE=core
```

Expected output from `make plan BOARD=cv1812h-huashan-pi PROFILE=huashan-amp` ([`huashan-amp.toml`](../embedded/firmware/core/profiles/huashan-amp.toml)):

```json
{
  "board": "cv1812h-huashan-pi",
  "profile": "huashan-amp",
  "qemu": false,
  "boot": "fip-blcp2nd",
  "rollback": false,
  "runtime": "rtos",
  "filesystem": "ram",
  "watchdog": true,
  "app": null,
  "services": [
    "shell"
  ],
  "drivers": [
    "c906-clint",
    "cvi-mailbox",
    "dw-apb-gpio",
    "dw-apb-uart",
    "dw-apb-wdt1"
  ],
  "features": [
    "demo",
    "fs",
    "shell",
    "watchdog"
  ],
  "max_tasks": 12,
  "max_timers": 6,
  "time_slice_ticks": 5,
  "heap_bytes": 32768,
  "task_slots_needed": 5,
  "task_stacks": {
    "IDLE": 2048,
    "os_shell": 4608,
    "worker_rx": 2560,
    "sensor_tx": 1536,
    "led_blinky": 1536
  },
  "heap_min_bytes": 12000
}
```

### 2. Build Physical `BLCP_2ND` Firmware Artifacts

```bash
# Build the dedicated Huashan Pi AMP profile (or PROFILE=core)
make build-huashan PROFILE=huashan-amp
make build-huashan PROFILE=core
```

Physical artifacts are written to `target/firmware/cv1812h-huashan-pi/<profile>/hardware/fip-blcp2nd/` (or `.../hardware/direct/` when `bootloader.enabled = false`):

| Artifact | Description |
| --- | --- |
| `cvirtos.bin` | Flat `BLCP_2ND` binary extracted from `PT_LOAD` segments by [`tools/image/cv1812h_rtos_image.py`](../tools/image/cv1812h_rtos_image.py); verified `e_entry == 0x8FE0_0000` and total footprint (including `.bss`) `<= 2 MiB` |
| `factory.bin` | Byte-identical `BLCP_2ND` binary image checked against `cvirtos.bin` and `firmware.elf` |
| `firmware.elf` | Linked little-endian RISC-V `ELF64` executable with symbols and section table |
| `manifest.json` | Build plan, ELF64 section sizes, static RAM bytes, SHA-256 digests, `blcp_2nd_runaddr` (`0x8fe00000`), and `fiptool_args` |

> [!WARNING]
> **Never deploy a `qemu/` ELF or binary onto physical Huashan Pi hardware.** QEMU images link at `0x8000_0000` (`QEMU_VIRT_BASE`) with `10 MHz` SiFive CLINT and simulated mailbox hooks, whereas physical `BLCP_2ND` images link at `0x8FE0_0000` with `25 MHz` T-Head C906 CLINT and hardware MMIO. [`tools/build/firmware.py`](../tools/build/firmware.py) strictly isolates `hardware/` and `qemu/` directories.

### 3. Run Interactive QEMU & Automated Regression Suites

Launch an interactive `RV64GC` M-mode RTOS shell in `qemu-system-riscv64` (`-M virt -cpu rv64 -smp 1 -bios none`):

```bash
make qemu-huashan PROFILE=huashan-amp
# Inside the GienahOS shell on PROFILE=huashan-amp, try:
#   help
#   sys
#   ps
#   free
#   stats
#   fs info
#   mbox status
#   mbox sim-linux 1 2 305419896
# (Use `make qemu-huashan PROFILE=core` to also run interactive `rt-test` preemption checks.)
```

Run the automated end-to-end QEMU and ELF64/FIP packaging test suites:

```bash
# Boots cv1812h-huashan-pi profiles in qemu-system-riscv64 and verifies preemption,
# mutex priority inheritance, watchdog heartbeats, stack margins, and AMP mailbox IPC
python3 tools/verify/qemu/test_qemu.py riscv64

# Validates ELF64 PT_LOAD extraction, 2 MiB .bss bounds, and Mode A/B FIP packaging
python3 -m unittest tools/verify/unit/test_cv1812h_rtos_image.py
```

---

## Zero-Brick TF-Card `fip.bin` Packaging & Rollback Runbook

**Target Environment Scope**: Physical Sophgo CV1812H (Huashan Pi) booting from a removable microSD / TF card (`FAT32` boot partition `mmc 0:1`).

On cold boot, Sophgo's First-Stage Bootloader (FSBL) reads `fip.bin` from the TF card's `FAT32` boot partition. When `fip.bin` contains a `BLCP_2ND` entry, FSBL copies `cvirtos.bin` into DDR3L at `BLCP_2ND_RUNADDR` (`0x8FE0_0000`) and releases `C906L` reset automatically before starting OpenSBI, U-Boot, and Linux on `C906B`. Because `fip.bin` is a regular file on a `FAT32` partition, **no onboard SPI NOR or eMMC erase is required**.

[`tools/flash/pack_cv1812h_fip.py`](../tools/flash/pack_cv1812h_fip.py) (invoked via `make pack-huashan-fip`) supports two safe packaging modes:

### Mode A: Atomic `fip.bin` Repacking (With Local Sophgo `fiptool.py`)

If you have Sophgo's `cvi_mmf_sdk` (`fsbl/plat/cv181x/fiptool.py`) and a copy of your board's working stock `fip.bin`:

```bash
make pack-huashan-fip PROFILE=huashan-amp \
    FIPTOOL=/path/to/cvi_mmf_sdk/fsbl/plat/cv181x/fiptool.py \
    BASE_FIP=/path/to/orig_fip.bin
```

- **Output**: `target/firmware/cv1812h-huashan-pi/huashan-amp/hardware/fip-blcp2nd/fip.bin` (override with `OUT_FIP=/custom/path/fip.bin`).
- **Built-in Safety Guards**: Validates `0 < cvirtos.bin <= 2 MiB` and 4-byte-aligned 32-bit `BLCP_2ND_RUNADDR` (`0x8fe00000`), refuses in-place overwrites where `OUT_FIP == BASE_FIP`, builds inside a temporary staging directory, and atomically moves the finished `fip.bin` into place only if `fiptool.py genfip` succeeds with non-empty output.

### Mode B: SDK-Free Staging Bundle or Dry-Run Preview (`--stage-dir` / `--print-commands`)

If Sophgo's SDK resides on another build host or you want a read-only preview first:

```bash
# Dry-run: build cvirtos.bin and print exact fiptool.py genfip + U-Boot commands (modifies no SDK/TF files)
make pack-huashan-fip PROFILE=huashan-amp

# Stage a self-contained deployment bundle (cvirtos.bin + fip-metadata.json + DEPLOY_HUASHAN_PI.txt)
make pack-huashan-fip PROFILE=huashan-amp STAGE_DIR=target/huashan-stage
```

On the machine with Sophgo `fiptool.py`, run the exact command recorded in `target/huashan-stage/DEPLOY_HUASHAN_PI.txt`:

```bash
python3 /path/to/cvi_mmf_sdk/fsbl/plat/cv181x/fiptool.py genfip \
    fip.bin \
    --OLD_FIP=/path/to/orig_fip.bin \
    --BLCP_2ND_RUNADDR=0x000000008fe00000 \
    --BLCP_2ND=target/huashan-stage/cvirtos.bin
```

### TF-Card Deployment & 5-Second Rollback Procedure

> [!IMPORTANT]
> **Mandatory Pre-Deployment Backup (`fip.bin` → `fip.bin.bak`)**: Always keep a copy of the working stock `fip.bin` as `fip.bin.bak` directly on the TF card's `FAT32` boot partition. Restoring stock boot behavior then takes 5 seconds on any computer without serial recovery tools.

1. **Back Up Stock `fip.bin`**: Power off Huashan Pi, mount the TF card `FAT32` boot partition on your workstation, and back up the original boot container:
   ```bash
   cp /Volumes/BOOT/fip.bin /Volumes/BOOT/fip.bin.bak
   ```
   *(Replace `/Volumes/BOOT` with your OS mount point, such as `/mnt/boot` or `/media/$USER/boot` on Linux.)*
2. **Copy Updated Artifacts**: Copy the newly packed `fip.bin` (and optionally `cvirtos.bin` for U-Boot inspection) to the `FAT32` boot partition, flush filesystem buffers, and safely eject:
   ```bash
   cp target/firmware/cv1812h-huashan-pi/huashan-amp/hardware/fip-blcp2nd/fip.bin /Volumes/BOOT/fip.bin
   cp target/firmware/cv1812h-huashan-pi/huashan-amp/hardware/fip-blcp2nd/cvirtos.bin /Volumes/BOOT/cvirtos.bin
   sync
   ```
3. **Connect Dual or Dedicated `3.3 V` UART**:
   - Attach a `3.3 V` USB-TTL adapter to Huashan Pi **`UART1`** on the 40-pin expansion header (`TX ↔ RX`, `RX ↔ TX`, `GND ↔ GND`, **`115200 8N1`**, no flow control) for the GienahOS RTOS shell.
   - Optionally attach a second `3.3 V` USB-TTL adapter to **`UART0`** (`115200 8N1`) to observe FSBL, U-Boot, and Linux boot logs simultaneously.
4. **Boot & Verify**: Insert the TF card and apply power. `UART1` prints the `GienahOS` startup banner and `gienah> ` prompt; run `sys`, `ps`, `free`, and `mbox status` to confirm `C906L` is live at `700 MHz` while Linux boots independently on `UART0`.
5. **Optional U-Boot TF-Card Inspection** (from the `UART0` U-Boot prompt before Linux boots):
   ```text
   fatls mmc 0:1
   fatload mmc 0:1 0x8fe00000 cvirtos.bin
   md.l 0x8fe00000 8
   ```
6. **Deterministic 5-Second Rollback**: To revert to stock firmware at any time—or if a custom `fip.bin` fails to boot—power off the board, insert the TF card into a card reader, restore the backup file, `sync`, and re-insert:
   ```bash
   mv /Volumes/BOOT/fip.bin.bak /Volumes/BOOT/fip.bin
   sync
   ```

---

## Troubleshooting & Recovery

### 1. Linux Boots on `UART0`, but Nothing Appears on `UART1`

- Confirm your USB-TTL adapter is `3.3 V` logic, wired to **`UART1`** on the 40-pin header (`TX` and `RX` crossed, common `GND`), and set to `115200 8N1` with hardware/software flow control disabled.
- Check that `fip.bin` was generated with `--BLCP_2ND_RUNADDR=0x000000008fe00000` and `--BLCP_2ND=.../hardware/fip-blcp2nd/cvirtos.bin` (never a `qemu/` ELF).
- Verify that your Linux device tree reserves the top 2 MiB of DDR3L (`0x8FE0_0000..0x9000_0000`) and leaves `UART1` (`0x0415_0000`) and `WDT1` (`0x0301_1000`) disabled or assigned to the RTOS domain so Linux does not re-mux or gate them after boot.

### 2. `cv1812h_rtos_image.py` Fails With `entry point ... must match` or `outside BLCP_2ND window`

- `cv1812h_rtos_image.py` rejects any ELF64 whose entry point `e_entry` differs from `0x8FE0_0000` or whose `PT_LOAD` segments (`p_paddr + p_memsz`, including `.bss`) exceed `0x8FE0_0000..0x9000_0000` (`2 MiB`).
- Ensure you are passing the `hardware/` ELF (`make build-huashan`), not a `qemu/` ELF linked at `0x8000_0000`, and reduce static buffers or `kernel.heap_bytes` if `.bss` overflows the 2 MiB carveout.

### 3. `make plan` Rejects `gienah-node`, `http-server`, or `mqtt-client` on `cv1812h-huashan-pi`

- This is expected architectural enforcement (`cv1812h-huashan-pi runs AMP RTOS on C906L; network services run on the Linux core`). Run TCP/IP, Wi-Fi/Ethernet, and [`server/iot`](../server/iot/backend/README.md) on Core 0 Linux and exchange real-time commands/telemetry with Core 1 GienahOS over the `rtos_cmdqu` hardware mailbox.

### 4. `mbox send` Reports `Busy` (`busy_errors > 0` in `mbox status`)

- All 8 hardware mailbox slots (`0..7` at `0x0190_0400`) currently hold unconsumed packets. Verify that the Linux `/dev/cvi-rtos-cmdqu` driver or user-space consumer is loaded and reading inbound RTOS packets on Core 0. In QEMU (`simulated` backend), `mbox status` and `mbox poll` inspect and drain simulated slots directly.
