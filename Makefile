# GienahOS MCU RTOS | host checks, profile builds, image packaging and QEMU

ARDUINO_XTENSA_BIN := $(firstword $(wildcard $(HOME)/Library/Arduino15/packages/esp8266/tools/xtensa-lx106-elf-gcc/*/bin))
ifneq ($(ARDUINO_XTENSA_BIN),)
export PATH := $(ARDUINO_XTENSA_BIN):$(HOME)/.cargo/bin:$(PATH)
endif

ESP8266_ELF := boards/esp8266-nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266
ESP8266_BIN := boards/esp8266-nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266.bin
ESP8266_WIFI_BIN := boards/esp8266-onboard-wifi/target/gienah-esp8266-onboard-wifi.bin
PORT ?= auto
PROFILE ?= core
BOARD ?=
VERSION ?=
BOARD_OPT = $(if $(BOARD),--board "$(BOARD)")
VERSION_OPT = $(if $(VERSION),--version "$(VERSION)")
PYTHON ?= python3
FIRMWARE = $(PYTHON) tools/firmware.py
SELECT = --profile "$(PROFILE)" $(BOARD_OPT) $(VERSION_OPT)

.PHONY: test-panel-link test-paired test-paired-ui qemu-paired
.PHONY: all test build-esp8266 image-esp8266 image-esp8266-wifi probe-esp8266 \
        flash-esp8266 flash-esp8266-wifi flash-monitor-esp8266 flash-monitor-esp8266-wifi \
        monitor-esp8266 sync-env build-stm32 build-qemu-esp8266 build-qemu-stm32 \
        qemu-esp8266 qemu-stm32 test-qemu test-runtime test-stress test-bootloader test-images check \
        profiles plan firmware flash qemu test-profile server-test server-build server-run web-dev web-build clean

all: test image-esp8266 build-stm32

profiles:
	$(FIRMWARE) list

plan:
	$(FIRMWARE) plan $(SELECT)

firmware:
	$(FIRMWARE) build $(SELECT)

flash:
	$(FIRMWARE) flash $(SELECT) --port "$(PORT)"

qemu:
	$(FIRMWARE) run $(SELECT)

test-profile:
	$(FIRMWARE) test $(SELECT)

test:
	cargo test --locked --features gienah-os/iot,gienah-os/fs
	cargo test --locked -p gienah-bootloader --features crc32-table
	cargo test --locked -p gienah-os-core --features large-files
	cargo test --locked -p gienah-os --features large-files --test files
	cargo test --locked -p gienah-fat
	cargo test --locked -p gienah-stm32f1-hal --features high
	cargo test --locked -p gienah-service --features tft-display --test tft_display
	cargo test --locked -p gienah-service --features tft-monitor --lib tft::monitor
	cargo test --locked -p gienah-panel
	cargo test --locked -p gienah-panel --features panel-link
	cargo test --locked -p gienah-service --features panel-link --lib
	cargo test --locked -p gienah-node --features web,mqtt,ota,panel-link,sdk-hosted
	cargo test --locked --manifest-path bootloader/stm32/Cargo.toml -p gienah-bootloader-stm32 --features stm32f103ze
	cargo test --locked -p gienah-node
	@set -e; for features in web mqtt shell,ota web,mqtt,ota,shell web,mqtt,ota,sdk-hosted; do \
		cargo test --locked -p gienah-node --features "$$features"; \
	done
	cargo test --locked -p gienah-service --features shell,http-server,mqtt-client,ota,led-effect,wifi-scan,alloc,sdk-hosted
	cargo test --locked -p gienah-os --features sdk-hosted,iot
	cargo test --locked -p gienah-os --no-default-features
	cargo +stable test --locked --manifest-path bootloader/esp8266/Cargo.toml -p gienah-bootloader-esp8266
	cargo check --locked -p gienah-os-core --no-default-features
	@set -e; for features in iot-base web mqtt ota web,mqtt sdk-hosted,web sdk-hosted,mqtt; do \
		cargo check --locked -p gienah-os --no-default-features --features "$$features"; \
	done
	@set -e; for feature in shell http-server mqtt-client wifi-scan led-effect ota json crypto; do \
		cargo check --locked -p gienah-service --no-default-features --features "$$feature"; \
	done
	$(PYTHON) -B -m unittest discover -s app/gienah-node/assets -p 'test_*.py'
	$(PYTHON) -m unittest discover -s tools -p 'test_*.py'

test-images:
	$(PYTHON) tools/test_images.py

check: test test-qemu test-images

build-esp8266:
	@if [ -f "$(HOME)/export-esp.sh" ]; then . "$(HOME)/export-esp.sh"; fi; \
	cd boards/esp8266-nodemcu && cargo +esp build --locked --release

image-esp8266: build-esp8266
	$(PYTHON) tools/esp8266_elf2bin.py "$(ESP8266_ELF)" "$(ESP8266_BIN)" --toolchain-bin "$(ARDUINO_XTENSA_BIN)"
	xtensa-lx106-elf-size -A "$(ESP8266_ELF)"

probe-esp8266:
	$(PYTHON) tools/flash_esp8266.py probe

flash-esp8266: image-esp8266
	$(PYTHON) tools/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)"

image-esp8266-wifi:
	$(PYTHON) tools/build_esp8266_onboard_wifi.py

flash-esp8266-wifi: image-esp8266-wifi
	$(PYTHON) tools/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)"

flash-monitor-esp8266-wifi: image-esp8266-wifi
	$(PYTHON) tools/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)" --monitor

flash-monitor-esp8266: image-esp8266
	$(PYTHON) tools/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)" --monitor

monitor-esp8266:
	$(PYTHON) tools/flash_esp8266.py monitor --port "$(PORT)"

sync-env:
	$(PYTHON) tools/flash_esp8266.py provision --port "$(PORT)"

build-stm32:
	cargo build --locked -p gienah-board-stm32f103 --target thumbv7m-none-eabi --release

# Dedicated cache and output folders keep QEMU and physical boards separate.
build-qemu-esp8266:
	$(FIRMWARE) build --board esp8266-nodemcu --profile lab --qemu

build-qemu-stm32:
	$(FIRMWARE) build --board stm32-bluepill --profile diagnostics --qemu

qemu-esp8266:
	$(FIRMWARE) run --board esp8266-nodemcu --profile lab

qemu-stm32:
	$(FIRMWARE) run --board stm32-bluepill --profile diagnostics

test-runtime:
	$(PYTHON) tools/test_qemu.py

test-panel-link:
	$(PYTHON) -B tools/test_panel_link_qemu.py

test-paired:
	$(PYTHON) -B tools/test_paired_system.py

test-paired-ui:
	uv run --with playwright python -B tools/test_paired_system.py --browser

qemu-paired:
	$(PYTHON) -B tools/paired_qemu.py

test-stress:
	$(PYTHON) tools/test_qemu_stress.py

test-bootloader:
	$(PYTHON) tools/test_bootloader_qemu.py
	$(PYTHON) tools/test_esp8266_bootloader_qemu.py

test-qemu: test-runtime test-bootloader

server-test:
	cd server/backend && cargo +stable test

server-build:
	cd server/frontend && npm run build
	cd server/backend && cargo +stable build --release

server-run:
	cd server/backend && cargo +stable run --release

web-dev:
	cd server/frontend && npm run dev

web-build:
	cd server/frontend && npm run build

clean:
	cargo clean
	cd boards/esp8266-nodemcu && cargo +esp clean
	cd boards/esp8266-onboard-wifi && cargo +esp clean
