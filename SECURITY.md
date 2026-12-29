# Security Policy

## Supported Components

GienahOS is an actively developed embedded RTOS and full-stack firmware repository. Security fixes are applied to the `main` branch across the following components:

| Component | Path | Status |
| --- | --- | --- |
| RTOS Kernel, HAL, Drivers & Services | `rtos/` | Supported (`main`) |
| Bootloaders & Update Containers | `rtos/bootloader/`, `tools/image/` | Supported (`main`) |
| MCU Firmware & Product Applications | `embedded/` | Supported (`main`) |
| IoT Control Backend & Web Console | `server/iot/` | Supported (`main`) |
| Balance macOS Bluetooth Remote | `server/balance/macos/` | Supported (`main`) |
| Build, Flash & Verification Tooling | `tools/` | Supported (`main`) |

## Architectural Security Boundaries

Before deploying GienahOS on physical hardware or networks, review the current trust model and design boundaries:

1. **Integrity vs. Cryptographic Authentication (Bootloader & OTA)**
   - Bootloaders (`stm32-loader`, `eboot` containers `GNBE`/`GNSE`, and serial recovery `GNUP`) verify **accidental corruption** using CRC-32, MD5, and build-manifest SHA-256 digests.
   - Secure Boot, cryptographic firmware signature verification, hardware anti-rollback counters, and encrypted flash storage are **not yet implemented**. Anyone with physical UART/SWD access or network OTA access can stage unsigned images.
2. **Network Transport & Device Provisioning (`Gienah Node` & `Gienah IoT Server`)**
   - Embedded Web consoles communicate over plaintext **HTTP**, and MQTT telemetry/commands run over plaintext **TCP** without TLS or mutual device certificates.
   - Unprovisioned web-enabled ESP8266 nodes open an unencrypted setup access point (`ESP8266-IoT-Setup`, default `http://192.168.4.1/login`) intended strictly for isolated bench/LAN provisioning.
   - The first login requires changing the bootstrap administrator password. Always override `GIENAH_DEFAULT_PASSWORD` and restrict `GIENAH_HTTP_ADDR` / `GIENAH_MQTT_ADDR` via firewall or reverse-proxy TLS before exposing `server/iot/backend` beyond localhost or a trusted lab VLAN.
3. **Credential Hygiene in Firmware Images**
   - Profile-based builds (`make firmware PROFILE=...`) use an isolated workspace and never read `.env` or embed host Wi-Fi credentials.
   - Legacy convenience targets (`make image-esp8266-wifi`, `make flash-esp8266-wifi`) inject local `.env` Wi-Fi settings into the binary; **never publish or distribute binaries produced by those legacy targets**.
   - While the interactive RTOS `iot wifi` shell command masks password echo, UART serial lines transmit cleartext characters.
4. **Physical & Kinetic Safety (`Gienah Balance`)**
   - On `stm32-yb-bst01`, 3S battery cold-boot engages closed-loop motor torque on the first valid DMP attitude frame without waiting for Bluetooth connection.
   - Bluetooth commands (`E-Stop`, `Disarm`, focus-loss zeroing) are best-effort wireless messages and **must not** be relied upon as a primary safety cutoff. Always maintain physical tip-over stops and cut hardware battery power before picking up or servicing the chassis.

## What Qualifies as a Security Vulnerability

Please report issues within the implemented trust boundaries, including:

- Memory corruption, buffer overflows, unsound `unsafe` blocks, or privilege/lock bypasses in `rtos/` (`no_std` kernel, scheduler, allocators, drivers, FAT/micro-FS parsers, HTTP/MQTT/panel-link protocol parsers, or bootloaders).
- Authentication bypass, session fixation, CSRF bypass, SQL injection, path traversal, or unauthorized MQTT command injection in `server/iot/backend` or `embedded/apps/node`.
- Host command injection or arbitrary file overwrite in `tools/` or `server/`.

Issues that merely restate documented non-goals above (for example, lack of TLS on ESP8266 HTTP/MQTT or absence of Asymmetric Secure Boot) are tracked as roadmap enhancements rather than undisclosed vulnerabilities, unless accompanied by a bypass of an existing check.

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub Issues, Discussions, or Pull Requests.**

Use one of the following private channels instead:

1. **GitHub Private Vulnerability Reporting (Preferred)**: Submit an advisory via the repository's [Security Advisories](https://github.com/AllenDEricDAlexander/GienahOS/security/advisories/new) page.
2. **Email**: Contact the maintainer directly at `mqa010225@gmail.com` with `[SECURITY] GienahOS` in the subject line.

### What to Include

To help us triage and reproduce the issue quickly, please provide:

- Affected component(s), board/profile (`BOARD`, `PROFILE`), and commit SHA.
- A clear description of the vulnerability, root cause, and impact (e.g., remote crash, memory corruption, auth bypass).
- Minimal reproduction steps, QEMU command, packet capture, or proof-of-concept test case.
- Suggested mitigation or patch, if available.

### Response Timeline

- **Acknowledgement**: Within **72 hours** of receipt.
- **Triage & Remediation Plan**: Within **7 days** after reproducing the issue.
- **Coordinated Disclosure**: Once a fix is verified and merged (or mitigations are documented), we will coordinate public disclosure and credit the reporter unless anonymity is requested.
