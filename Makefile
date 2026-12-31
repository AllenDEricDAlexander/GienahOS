# GienahOS MCU RTOS | host checks, profile builds, image packaging and QEMU

ARDUINO_XTENSA_BIN := $(firstword $(wildcard $(HOME)/Library/Arduino15/packages/esp8266/tools/xtensa-lx106-elf-gcc/*/bin))
ifneq ($(ARDUINO_XTENSA_BIN),)
export PATH := $(ARDUINO_XTENSA_BIN):$(HOME)/.cargo/bin:$(PATH)
endif

ESP8266_ELF := embedded/boards/esp8266/nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266
ESP8266_BIN := embedded/boards/esp8266/nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266.bin
ESP8266_WIFI_BIN := embedded/boards/esp8266/onboard-wifi/target/gienah-esp8266-onboard-wifi.bin
PORT ?= auto
PROFILE ?= core
BOARD ?=
VERSION ?=
BOARD_OPT = $(if $(BOARD),--board "$(BOARD)")
VERSION_OPT = $(if $(VERSION),--version "$(VERSION)")
FIPTOOL ?=
BASE_FIP ?=
OUT_FIP ?= target/firmware/cv1812h-huashan-pi/$(PROFILE)/hardware/fip-blcp2nd/fip.bin
STAGE_DIR ?=
PYTHON ?= python3
FIRMWARE = $(PYTHON) tools/build/firmware.py
SELECT = --profile "$(PROFILE)" $(BOARD_OPT) $(VERSION_OPT)

.PHONY: test-panel-link test-paired test-paired-ui qemu-paired
.PHONY: all test build-esp8266 image-esp8266 image-esp8266-wifi probe-esp8266 \
        flash-esp8266 flash-esp8266-wifi flash-monitor-esp8266 flash-monitor-esp8266-wifi \
        monitor-esp8266 sync-env build-stm32 build-qemu-esp8266 build-qemu-stm32 \
        build-huashan build-qemu-huashan qemu-huashan pack-huashan-fip \
        qemu-esp8266 qemu-stm32 test-qemu test-runtime test-stress test-bootloader test-images check \
        profiles plan firmware flash qemu test-profile \
        server-iot-test server-iot-build server-iot-run server-balance-test server-balance-build \
        server-test server-build server-run web-dev web-build clean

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
	cargo test --locked --manifest-path rtos/bootloader/stm32/Cargo.toml -p gienah-bootloader-stm32 --features stm32f103ze
	cargo test --locked -p gienah-node
	@set -e; for features in web mqtt shell,ota web,mqtt,ota,shell web,mqtt,ota,sdk-hosted; do \
		cargo test --locked -p gienah-node --features "$$features"; \
	done
	cargo test --locked -p gienah-service --features shell,http-server,mqtt-client,ota,led-effect,wifi-scan,alloc,sdk-hosted
	cargo test --locked -p gienah-os --features sdk-hosted,iot
	cargo test --locked -p gienah-os --no-default-features
	cargo +stable test --locked --manifest-path rtos/bootloader/esp8266/Cargo.toml -p gienah-bootloader-esp8266
	cargo check --locked -p gienah-os-core --no-default-features
	@set -e; for features in iot-base web mqtt ota web,mqtt sdk-hosted,web sdk-hosted,mqtt; do \
		cargo check --locked -p gienah-os --no-default-features --features "$$features"; \
	done
	@set -e; for feature in shell http-server mqtt-client wifi-scan led-effect ota json crypto; do \
		cargo check --locked -p gienah-service --no-default-features --features "$$feature"; \
	done
	$(PYTHON) -B -m unittest discover -s embedded/apps/node/assets -p 'test_*.py'
	$(PYTHON) -m unittest discover -s tools/verify/unit -t . -p 'test_*.py'

test-images:
	$(PYTHON) tools/verify/qemu/test_images.py

check: test test-qemu test-images

build-esp8266:
	@if [ -f "$(HOME)/export-esp.sh" ]; then . "$(HOME)/export-esp.sh"; fi; \
	cd embedded/boards/esp8266/nodemcu && cargo +esp build --locked --release

image-esp8266: build-esp8266
	$(PYTHON) tools/image/esp8266_elf2bin.py "$(ESP8266_ELF)" "$(ESP8266_BIN)" --toolchain-bin "$(ARDUINO_XTENSA_BIN)"
	xtensa-lx106-elf-size -A "$(ESP8266_ELF)"

probe-esp8266:
	$(PYTHON) tools/flash/flash_esp8266.py probe

flash-esp8266: image-esp8266
	$(PYTHON) tools/flash/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)"

image-esp8266-wifi:
	$(PYTHON) tools/build/build_esp8266_onboard_wifi.py

flash-esp8266-wifi: image-esp8266-wifi
	$(PYTHON) tools/flash/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)"

flash-monitor-esp8266-wifi: image-esp8266-wifi
	$(PYTHON) tools/flash/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)" --monitor

flash-monitor-esp8266: image-esp8266
	$(PYTHON) tools/flash/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)" --monitor

monitor-esp8266:
	$(PYTHON) tools/flash/flash_esp8266.py monitor --port "$(PORT)"

sync-env:
	$(PYTHON) tools/flash/flash_esp8266.py provision --port "$(PORT)"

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

build-huashan:
	$(FIRMWARE) build --board cv1812h-huashan-pi --profile "$(PROFILE)" $(VERSION_OPT)

build-qemu-huashan:
	$(FIRMWARE) build --board cv1812h-huashan-pi --profile "$(PROFILE)" --qemu $(VERSION_OPT)

qemu-huashan:
	$(FIRMWARE) run --board cv1812h-huashan-pi --profile "$(PROFILE)" $(VERSION_OPT)

pack-huashan-fip: build-huashan
	@set -euo pipefail; \
	CVIRTOS="$$(ls target/firmware/cv1812h-huashan-pi/$(PROFILE)/hardware/*/cvirtos.bin | head -n 1)"; \
	if [ -n "$(FIPTOOL)" ] && [ -n "$(BASE_FIP)" ]; then \
		$(PYTHON) tools/flash/pack_cv1812h_fip.py --cvirtos "$$CVIRTOS" \
			--fiptool "$(FIPTOOL)" --base-fip "$(BASE_FIP)" --out "$(OUT_FIP)" \
			$(if $(STAGE_DIR),--stage-dir "$(STAGE_DIR)"); \
	elif [ -n "$(STAGE_DIR)" ]; then \
		$(PYTHON) tools/flash/pack_cv1812h_fip.py --cvirtos "$$CVIRTOS" --stage-dir "$(STAGE_DIR)"; \
	else \
		$(PYTHON) tools/flash/pack_cv1812h_fip.py --cvirtos "$$CVIRTOS" --print-commands; \
	fi

test-runtime:
	$(PYTHON) tools/verify/qemu/test_qemu.py

test-panel-link:
	$(PYTHON) -B tools/verify/qemu/test_panel_link_qemu.py

test-paired:
	$(PYTHON) -B tools/verify/qemu/test_paired_system.py

test-paired-ui:
	uv run --with playwright python -B tools/verify/qemu/test_paired_system.py --browser

qemu-paired:
	$(PYTHON) -B tools/verify/qemu/paired_qemu.py

test-stress:
	$(PYTHON) tools/verify/qemu/test_qemu_stress.py

test-bootloader:
	$(PYTHON) tools/verify/qemu/test_bootloader_qemu.py
	$(PYTHON) tools/verify/qemu/test_esp8266_bootloader_qemu.py

test-qemu: test-runtime test-bootloader

server-iot-test:
	cd server/iot/backend && cargo +stable test

server-iot-build:
	cd server/iot/frontend && npm run build
	cd server/iot/backend && cargo +stable build --release

server-iot-run:
	cd server/iot/backend && cargo +stable run --release

server-balance-test:
	swift test --package-path server/balance/macos --scratch-path target/balance-mac-swift

server-balance-build:
	bash server/balance/macos/build.sh

server-test: server-iot-test

server-build: server-iot-build

server-run: server-iot-run

web-dev:
	cd server/iot/frontend && npm run dev

web-build:
	cd server/iot/frontend && npm run build

clean:
	cargo clean
	cd embedded/boards/esp8266/nodemcu && cargo +esp clean
	cd embedded/boards/esp8266/onboard-wifi && cargo +esp clean
