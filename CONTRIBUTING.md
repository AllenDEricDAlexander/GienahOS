# Contributing to GienahOS

Thank you for your interest in contributing to **GienahOS**! Whether you are fixing a bug, adding an MCU driver, improving real-time determinism, or refining documentation, this guide covers the repository invariants, local setup, verification suites, and Pull Request workflow.

## Table of Contents

- [Ways to Contribute](#ways-to-contribute)
- [Architecture & Dependency Rules](#architecture--dependency-rules)
- [Development Environment Setup](#development-environment-setup)
- [Coding Standards](#coding-standards)
- [Verification Matrix](#verification-matrix)
- [Commit & Pull Request Guidelines](#commit--pull-request-guidelines)
- [License](#license)

---

## Ways to Contribute

We welcome Issues and Pull Requests for:

- **Bug Reports**: Include the target `BOARD`, `PROFILE`, host OS, Rust/QEMU toolchain versions, expected behavior, and serial/QEMU logs.
- **RTOS & HAL Enhancements**: Deterministic scheduler primitives, peripheral drivers, Cortex-M3 / Xtensa LX106 HAL improvements, and bootloader hardening.
- **Firmware Profiles & Companion Apps**: Improvements to `Gienah Panel`, `Gienah Node`, `Gienah Balance`, `server/iot`, and `server/balance/macos`.
- **Verification & Documentation**: Host unit tests, QEMU fault-injection scenarios, hardware validation notes, and bilingual documentation (`README.md` and `README.zh-CN.md`).

> [!IMPORTANT]
> For security vulnerabilities, do **not** open a public issue. Follow [SECURITY.md](SECURITY.md) instead.

---

## Architecture & Dependency Rules

GienahOS enforces strict unidirectional layering across its four top-level directories (`rtos/`, `embedded/`, `server/`, `tools/`). Automated composition tests (`tools/verify/unit/test_composition.py`) verify these rules on every test run:

1. **Strict Layer Direction**:
   - `rtos/kernel` and `rtos/hal` must never depend on services, applications, or board crates.
   - `rtos/services` must never depend on product applications (`embedded/apps/*`), and applications must never depend on firmware or board crates (`embedded/firmware/*`, `embedded/boards/*`).
2. **Single-Application Firmware Invariant**:
   - Each production firmware image links **at most one** product crate from `embedded/apps/` (`gienah-panel`, `gienah-node`, or `gienah-balance`), or `app = null` for system-only `core` / `diagnostics` / `files` profiles.
   - Diagnostic telemetry demos (`embedded/examples/telemetry`) must never be linked into production application images.
3. **MSRV Compatibility (`1.80.0`)**:
   - Shared `no_std` crates in `rtos/` and `embedded/` are cross-compiled with both stable Rust and the pinned Xtensa `esp` toolchain (`Rust 1.80.0.0`). Keep `msrv = "1.80.0"` (`clippy.toml`) intact—avoid standard/core APIs stabilized after Rust 1.80 in shared `no_std` crates.
4. **Hardware vs. QEMU Separation**:
   - Simulation mocks (`rtos/sim`) and `qemu` Cargo features must remain gated out of physical `hardware/` build artifacts. Never weaken linker Flash/RAM capacity checks or profile heap/pin budget checks (`tools/build/firmware_profile.py`).

---

## Development Environment Setup

### 1. Required Host Tools (Host Tests & STM32 Builds)

- **OS**: macOS 14+ or Linux
- **Rust**: `rustup` with `stable` channel (`rust-toolchain.toml` automatically adds `thumbv7m-none-eabi`)
- **Python**: `3.11+`
- **Build Tools**: GNU Make, C compiler (`clang` or `gcc` with ASan/UBSan support for SDK C-bridge tests)

```bash
git clone https://github.com/AllenDEricDAlexander/GienahOS.git
cd GienahOS
rustup target add thumbv7m-none-eabi
```

### 2. Optional Toolchains (ESP8266, QEMU, Web & macOS Remote)

Install the subsets relevant to your changes:

- **QEMU System Emulation**: `qemu-system-arm` (Cortex-M3) and `qemu-system-xtensa` (Xtensa LX106).
- **ESP8266 Firmware**:
  - Rust `esp` toolchain (`1.80.0.0`) with `rust-src` (exported via `~/export-esp.sh` or `rustup` `+esp`).
  - Arduino ESP8266 `3.x` platform installed under `~/Library/Arduino15` (macOS) or `~/.arduino15` (Linux), providing `xtensa-lx106-elf-gcc` and `eboot.elf`.
- **IoT Web Console & Asset Tests**: Node.js `20+` and `npm` (`cd server/iot/frontend && npm ci`), plus `uv` for optional Playwright UI checks.
- **Balance macOS Remote**: macOS 14+ with Xcode or Command Line Tools (`Swift 5.9+`).

---

## Coding Standards

- **Rust**:
  - Format code with `rustfmt` (`cargo fmt --check`) and address `cargo clippy` warnings cleanly.
  - In `no_std` crates, avoid panicking paths on untrusted external input (UART frames, FAT sectors, Flash journals, HTTP requests, MQTT packets, Bluetooth frames). Return typed `Result` errors and handle buffer exhaustion deterministically.
  - Document every `unsafe` block with the hardware, ISR, or aliasing invariant that makes it sound, and never block inside ISRs, critical sections, or suspended scheduler blocks.
- **Python (`tools/`)**:
  - Keep scripts compatible with Python `3.11+` standard library (`tomllib`, `unittest`, `pathlib`) unless explicitly invoked via `uv run --with ...`.
- **Documentation Sync**:
  - Whenever you change CLI flags, firmware profile keys, default ports, environment variables, flash layouts, or shell commands, update the relevant module guide and **both** [README.md](README.md) and [README.zh-CN.md](README.zh-CN.md).

---

## Verification Matrix

Run the checks matching the scope of your changes before opening a Pull Request:

```bash
# 1. Host Rust unit tests, feature-matrix checks, JS asset tests & Python unit/composition tests
make test

# 2. Build & run a specific board/profile in QEMU
make test-profile BOARD=stm32-bluepill PROFILE=core
make test-profile BOARD=stm32f103-core PROFILE=panel
make test-profile PROFILE=balance

# 3. Full QEMU runtime & dual-architecture bootloader fault-injection suites
make test-qemu

# 4. Hardware image packaging & simulated chunked OTA verification (no physical board required)
make test-images

# 5. Paired STM32 + ESP8266 + IoT Server integration tests
make test-panel-link
make test-paired

# 6. Companion host applications
make server-iot-test
make server-balance-test   # macOS only

# 7. Complete pre-release regression gate (test + test-qemu + test-images)
make check
```

If a change touches scheduler preemption, heap recycling, or Flash micro-filesystem wear/remount paths, also run `make test-stress`.

---

## Commit & Pull Request Guidelines

### Commit Messages

Follow [Conventional Commits](https://www.conventionalcommits.org/) with a concise component scope matching the repository history:

```text
<type>(<scope>): <imperative summary>
```

Common types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `chore`.  
Common scopes: `kernel`, `os-core`, `stm32-hal`, `esp8266`, `drivers`, `services`, `bootloader`, `panel`, `node`, `balance`, `yb-bst01`, `server`, `tools`, `workspace`, `docs`.

Examples:

- `feat(kernel): implement Cortex-M3 BASEPRI priority masking and deterministic RTOS guards`
- `fix(drivers): add handheld-tolerant gyro-only DMP startup bias calibration`
- `docs(readme): add bilingual en-US/zh-CN documentation and security policy`

### Pull Request Checklist

- [ ] Scope is focused and respects the `rtos` -> `embedded` -> `server` layering invariants.
- [ ] New behavior or bug fix includes deterministic unit tests or QEMU regression coverage.
- [ ] `make test` passes (and `make test-qemu` / `make test-images` for runtime, profile, or bootloader changes).
- [ ] No local `.env` credentials, proprietary binary dumps, or build artifacts are committed.
- [ ] [README.md](README.md), [README.zh-CN.md](README.zh-CN.md), and sub-module docs are updated in sync with user-visible changes.
- [ ] Hardware test status is explicitly stated in the PR description (e.g., *verified on QEMU + STM32F103ZET6 hardware* vs. *verified on QEMU only*).

---

## License

By contributing to GienahOS, you agree that your contributions will be licensed under the [MIT License](LICENSE).
