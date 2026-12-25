# GienahOS 5-Layer Architecture Build, Flash & QEMU Emulation Makefile

ARDUINO_XTENSA_BIN := $(firstword $(wildcard $(HOME)/Library/Arduino15/packages/esp8266/tools/xtensa-lx106-elf-gcc/*/bin))
ifneq ($(ARDUINO_XTENSA_BIN),)
export PATH := $(ARDUINO_XTENSA_BIN):$(HOME)/.cargo/bin:$(PATH)
endif

ESP8266_ELF := boards/esp8266-nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266
ESP8266_BIN := boards/esp8266-nodemcu/target/xtensa-esp8266-none-elf/release/gienah-board-esp8266.bin
ESP8266_WIFI_BIN := boards/esp8266-onboard-wifi/target/gienah-esp8266-onboard-wifi.bin
STM32_ELF   := target/thumbv7m-none-eabi/release/gienah-board-stm32f103
PORT ?= auto

.PHONY: all test build-esp8266 image-esp8266 image-esp8266-wifi probe-esp8266 \
        flash-esp8266 flash-esp8266-wifi flash-monitor-esp8266 flash-monitor-esp8266-wifi \
        monitor-esp8266 build-stm32 build-qemu-esp8266 build-qemu-stm32 \
        qemu-esp8266 qemu-stm32 test-qemu clean

all: test image-esp8266 build-stm32

test:
	cargo test -p gienah-kernel
	cargo test -p gienah-os --features iot

build-esp8266:
	@if [ -f "$(HOME)/export-esp.sh" ]; then . "$(HOME)/export-esp.sh"; fi; \
	cd boards/esp8266-nodemcu && cargo +esp build --release

image-esp8266: build-esp8266
	python3 tools/esp8266_elf2bin.py "$(ESP8266_ELF)" "$(ESP8266_BIN)" --toolchain-bin "$(ARDUINO_XTENSA_BIN)"
	xtensa-lx106-elf-size -A "$(ESP8266_ELF)"

probe-esp8266:
	python3 tools/flash_esp8266.py probe

flash-esp8266: image-esp8266
	python3 tools/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)"

image-esp8266-wifi:
	python3 tools/build_esp8266_onboard_wifi.py

flash-esp8266-wifi: image-esp8266-wifi
	python3 tools/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)"

flash-monitor-esp8266-wifi: image-esp8266-wifi
	python3 tools/flash_esp8266.py flash "$(ESP8266_WIFI_BIN)" --port "$(PORT)" --monitor

flash-monitor-esp8266: image-esp8266
	python3 tools/flash_esp8266.py flash "$(ESP8266_BIN)" --port "$(PORT)" --monitor

monitor-esp8266:
	python3 tools/flash_esp8266.py monitor --port "$(PORT)"

build-stm32:
	cargo build -p gienah-board-stm32f103 --target thumbv7m-none-eabi --release

# ---- QEMU Full-System Emulation Targets (Xtensa LX106 & ARM Cortex-M3) ----

build-qemu-esp8266:
	@if [ -f "$(HOME)/export-esp.sh" ]; then . "$(HOME)/export-esp.sh"; fi; \
	cd boards/esp8266-nodemcu && cargo +esp build --release --features qemu

build-qemu-stm32:
	cargo build -p gienah-board-stm32f103 --target thumbv7m-none-eabi --release --features qemu

qemu-esp8266: build-qemu-esp8266
	qemu-system-xtensa -M lx60-nommu -cpu lx106 -nographic -monitor none -kernel "$(ESP8266_ELF)"

qemu-stm32: build-qemu-stm32
	qemu-system-arm -M lm3s6965evb -cpu cortex-m3 -nographic -monitor none -kernel "$(STM32_ELF)"

test-qemu: build-qemu-esp8266 build-qemu-stm32
	python3 tools/test_qemu.py
	@# Re-verify default physical-hardware builds stay intact after QEMU test!
	$(MAKE) image-esp8266 build-stm32

clean:
	cargo clean
	cd boards/esp8266-nodemcu && cargo +esp clean
