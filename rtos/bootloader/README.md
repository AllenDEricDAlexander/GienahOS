# GienahOS MCU bootloaders

`common/` is a `no_std` library for image checksums, slot selection, trial confirmation, boot metadata journaling, and ESP8266 update-container validation.

`stm32/` contains the Cortex-M3 platform library. Its independent `firmware/` package builds the second-stage loader and the deliberately failing QEMU trial application. Keeping the loader linker script in that package lets the normal board application link its own vector table and memory region.

## ESP8266

The bare-metal NodeMCU firmware supports two explicit image layouts.

| Image | Contents | Boot path |
|---|---|---|
| Factory | eboot, application image, GNBE integrity footer | Chip ROM → Arduino eboot → GienahOS |
| OTA | Same complete image, checked against the 960 KiB staging limit | eboot copies the verified image to flash address zero |
| Direct | ROM-loadable GienahOS image | Chip ROM → GienahOS; eboot OTA is unavailable |

Factory and OTA packaging use the installed Arduino ESP8266 eboot. The application header begins at flash offset `0x1000`. Bare-metal code linked at `0x40210000` remains at physical flash offset `0x10000`; the packer explicitly accounts for the initial RAM segments and flash padding.

The SDK Wi-Fi firmware uses the SDK's own app layout and a distinct GNSE footer. Both image types carry a trailing 16-byte platform/version/length/CRC-32 record. Before creating the RTC copy command, the updater validates the staged image against its platform format, confirms the installed and staged eboot sectors are identical, checks all segment addresses and bounds, and verifies the complete body CRC-32.

The ESP8266 eboot operation overwrites the active application. It does not preserve the old application slot or guarantee recovery if power fails during that copy. The STM32 dual-slot journal below is a separate boot mechanism. CRC-32 checks accidental corruption; neither format implements secure boot, signature verification, or anti-rollback policy.

Package and verify a bare-metal release ELF with the current toolchain. The factory and OTA binary contents are identical when the image fits in the staging region.

```bash
python3 tools/image/esp8266_elf2bin.py <app.elf> <factory.bin> --mode factory --toolchain-bin <xtensa-bin>
python3 tools/image/esp8266_elf2bin.py <app.elf> <ota.bin> --mode ota --toolchain-bin <xtensa-bin>
cargo run -p gienah-bootloader --example verify_esp8266 -- baremetal <factory.bin> <ota.bin>
```

Use `--eboot-elf <eboot.elf>` to select a specific known bootloader artifact. If omitted, the packer discovers the locally installed Arduino ESP8266 toolchain. Use the `sdk` verifier selector for an SDK GNSE image.

## STM32F103C8 physical layout

The physical board has 64 KiB Flash and 20 KiB SRAM. Its existing RTOS application exceeds the practical space available for two equivalent application slots.

| Range | Role |
|---|---|
| `0x08000000..0x08002FFF` | Independent bootloader (12 KiB) |
| `0x08003000..0x0800F7FF` | Single application slot, including 32-byte trailer |
| `0x0800F800..0x0800FBFF` | First 1 KiB boot metadata page |
| `0x0800FC00..0x0800FFFF` | Second 1 KiB boot metadata page |

The application vector table starts at `0x08003000`. Link application Flash with length `0xC7E0` to leave space for the integrity trailer. The loader checks the complete payload, initial MSP and Thumb reset vector before transferring CPU ownership.

The physical loader uses the STM32 Flash controller for two independent journal pages. The inactive application slot is absent on this device, so physical rollback and dual-slot OTA are unavailable.

## STM32F103ZET6 physical layout

The STM32F103ZE has 512 KiB internal Flash and 64 KiB internal SRAM ([ST datasheet](https://www.st.com/resource/en/datasheet/stm32f103ze.pdf)). Its high-density Flash erase pages are 2 KiB ([PM0075, Table 4](https://www.st.com/resource/en/programming_manual/pm0075-stm32f10xxx-flash-memory-programming-stmicroelectronics.pdf)). The core board uses the following layout.

| Range | Role |
|---|---|
| `0x08000000..0x08003FFF` | Independent bootloader (16 KiB) |
| `0x08004000..0x0807EFFF` | Single application slot (492 KiB, including a 32-byte trailer) |
| `0x0807F000..0x0807F7FF` | First 2 KiB boot metadata page |
| `0x0807F800..0x0807FFFF` | Second 2 KiB boot metadata page |

`make firmware BOARD=stm32f103-core PROFILE=core` selects the `stm32f103ze` feature in both the loader and the application's boot library. The application vector table starts at `0x08004000` with Flash length `0x7AFE0` and SRAM ending at `0x20010000`. The complete factory image is 512 KiB and must be programmed from `0x08000000`. The loader finishes sending its USART1 output before entering the application's reset vector, which can configure the clock.

The ZE loader uses a 1 KiB CRC32 table to shorten whole-image validation at the 8 MHz reset clock. The ZE layout uses internal Flash for the single-slot boot and its journal. Physical dual-slot trial/rollback support remains unavailable. The `qemu` feature retains the LM3S layout, including when combined with `stm32f103ze`.

### ZE panel serial upgrade and recovery

`panel` continues to build a directly linked application. Select `panel-boot` to
install the independent loader and a slot-linked panel application.

```bash
make firmware BOARD=stm32f103-core PROFILE=panel-boot
make test-profile BOARD=stm32f103-core PROFILE=panel-boot
```

Program `target/firmware/stm32f103-core/panel-boot/hardware/stm32-loader/factory.hex`
or `factory.bin` at `0x08000000` for initial installation. Reset normally with
BOOT0 low. For later upgrades, close the serial monitor and use the compact
`update.bin` from the same profile.

```bash
uv run tools/flash/stm32_serial_update.py \
    target/firmware/stm32f103-core/panel-boot/hardware/stm32-loader/update.bin \
    --port /dev/cu.usbserial-140
```

The host tool verifies the update package before connecting. Use the serial
port corresponding to your board, then reset the board after the script starts
waiting. The loader opens a 1.5 second window at 115200 8N1 and waits indefinitely
if the internal application or boot journal fails validation. USART1 uses
PA9/PA10 and the panel's normal USB-TTL connection.

The protocol uses a `GNUP` handshake, a checked 32-byte image header and sequential
2 KiB page frames containing a page index and CRC32. The sender waits for an
acknowledgement after each frame while the internal Flash controller writes it.
Address bounds derive from the fixed linked slot. The loader invalidates the
old trailer before the first application page write, checks the programmed
whole-image CRC, commits the new trailer and journal, acknowledges the commit
and resets. External NOR and EEPROM are untouched during the update.

If the transfer or power fails after writing begins, the sole application slot
may be invalid. Reset and send the complete package again. An invalid image
stays in serial recovery. The startup window also allows replacement of a valid
image. The serial protocol checks accidental corruption
with CRC32 and provides no image authentication or automatic rollback.
QEMU checks the panel's actual boot handoff using a larger single-slot LM3S
layout. It lacks the real STM32 Flash erase/program controller. Host recovery
tests exercise normal writes, invalid frames, interrupted writes and retries.

## Cortex-M3 QEMU layout

| Range | Role |
|---|---|
| `0x00000000..0x00003FFF` | Bootloader |
| `0x00004000..0x0001FFFF` | Slot A |
| `0x00020000..0x0003BFFF` | Slot B |
| `0x0003F800..0x0003FFFF` | Immutable factory journal seed |
| `0x2000F800..0x2000FFFF` | QEMU reset-retained metadata SRAM |

Both application slots have capacity `0x1BFE0` bytes excluding the trailer. Both linkers exclude the metadata SRAM from ordinary application RAM. QEMU's LM3S machine exposes its application Flash as ROM and does not implement a Flash erase/program controller. The journal backend therefore uses retained SRAM with explicit erase and program semantics. It preserves committed records across the tested CPU/watchdog resets. A new QEMU process starts from the immutable factory seed; it does not preserve previous runs' metadata.

The `qemu-single` feature used by `panel-boot` merges the simulation's application
space into a single slot at `0x00004000..0x0003F7FF`, leaving the same journal seed
and retained SRAM reservation. Its payload capacity is `0x3B7E0` bytes.
The normal QEMU dual-slot profiles retain their original layout.

The trial workflow is:

1. Validate both application images and load the newest intact boot journal record.
2. Schedule a trial by updating the journal with the inactive slot's validated CRC.
3. Before handing off to an unconfirmed trial, persist its attempted flag and start the hardware watchdog.
4. Run the application's actual Reset entry and wait for its readiness checks. The application explicitly confirms itself through the platform library.
5. Publish confirmation to the inactive metadata page. A partially written record cannot displace the preceding valid record.
6. An unconfirmed trial that resets, expires its watchdog, or fails validation rolls back to the previously confirmed image.

The LM3S watchdog cannot be disabled once armed. The application may only feed this boot watchdog through `service_watchdog()` after the durable confirmation record has been written. Calls made by an unconfirmed application do not access the hardware watchdog.

## Verification

```bash
cargo test -p gienah-bootloader
cargo test --manifest-path rtos/bootloader/stm32/Cargo.toml --features stm32f103ze --lib
python3 -m unittest discover -s tools/verify/unit -t . -p 'test_stm32_serial_update.py'
python3 -m unittest discover -s tools/verify/unit -t . -p 'test_esp8266_boot_image.py'
python3 tools/verify/qemu/test_bootloader_qemu.py
```

The Cortex-M3 integration script builds independently linked real RTOS A and B applications, exercises their shell-controlled trial selection and reboot behavior, and waits beyond the trial watchdog timeout after a confirmed boot. It verifies watchdog rollback using a failing application and verifies corrupted image handling. It also builds and packages a physical STM32 single-slot firmware without burning it to hardware.

Host tests interrupt every byte of journal erase/program operations during trial and confirmation updates. This validates the journal recovery algorithm independently of the QEMU reset-retained SRAM backend. Real Flash interruption and ESP8266 eboot startup require physical-device testing.
