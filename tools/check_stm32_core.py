#!/usr/bin/env python3
# /// script
# requires-python = ">=3.9"
# dependencies = ["pyserial==3.5"]
# ///
"""Inspect the V1.3 diagnostics firmware after a manual reset. Never flash."""

import argparse
import re
import time


def prompt(port, timeout):
    deadline = time.monotonic() + timeout
    data = bytearray()
    while time.monotonic() < deadline and len(data) < 8192:
        data.extend(port.read(128))
        if b"gienah> " in data or b"PANIC" in data:
            break
    text = data.decode("utf-8", errors="replace").replace("\r", "")
    print(text, end="", flush=True)
    if "gienah> " not in text or re.search(r"PANIC|HardFault|Stack overflow", text):
        raise ValueError("未正常进入 Shell，请检查复位、BOOT0、USB_TTL 和 JP3 跳帽")
    return text


def check_board(port):
    print("串口已打开，请松开 KEY0，在 30 秒内按一下 RESET。", flush=True)
    boot = prompt(port, 30)
    if (
        "Board: STM32F103ZET6 ALIENTEK Core Board V1.3" not in boot
        or "USART1 PA9(TX)/PA10(RX)" not in boot
        or "BOOT CONFIRMED" in boot
    ):
        raise ValueError("未识别到 V1.3 直启硬件镜像，已停止发送命令")

    def query(line):
        port.write((line + "\r\n").encode("ascii"))
        text = prompt(port, 4)
        if "GienahOS v" in text or "command discarded" in text:
            raise ValueError(f"执行 {line} 时发生复位或接收错误")
        return text

    def counters():
        values = []
        for command, pattern in (
            ("uptime", r"\((\d+) ticks\).*Context switches: (\d+)"),
            ("sys", r"Watchdog enabled=true clients=1 feeds=(\d+) expired=false"),
            ("stats", r"heartbeats=(\d+)s, packets=(\d+), led_toggles=(\d+)"),
        ):
            match = re.search(pattern, query(command))
            if not match:
                raise ValueError(f"{command} 输出异常，请确认已刷入 diagnostics")
            values.extend(map(int, match.groups()))
        return values

    issues = []
    if "IWDG configuration unverified" in boot:
        issues.append("独立看门狗分频或重载值未通过回读校验")
    if "Clock=HSE/PLL HCLK=72000000 PCLK1=36000000 PCLK2=72000000" not in boot:
        issues.append("未进入 72 MHz 外部时钟模式，请检查 X1 和供电")
    before = counters()
    tasks = query("ps")
    for name in ("IDLE", "os_shell", "led_blinky", "worker_rx", "sensor_tx"):
        if not re.search(rf"^\d+\s+{name}\s", tasks, re.MULTILINE):
            issues.append(f"缺少任务 {name}")
    if "failed=0" not in query("free"):
        issues.append("堆分配异常")
    if "FS Ram dirty=false" not in query("fs info"):
        issues.append("诊断版 RAM 文件卷状态异常")
    if "LED0(PB5)=blink LED1(PE5)=off KEY0(PE4)=up WK_UP(PA0)=up" not in query(
        "board keys"
    ):
        issues.append("检查 LED1 和两个按键的初始电平")
    parts = query("parts")
    if (
        not any(
            part in boot
            for part in (
                "W25Q128 JEDEC=EF4018 files=false",
                "GD25Q128 JEDEC=C84018 files=false",
            )
        )
        or "NOR 16777216B sector=4096B" not in parts
    ):
        issues.append("检查 SPI2 上的 W25Q128 或 GD25Q128")
    eeprom = query("board eeprom 0")
    if "24C02 ACK at 0x50" not in boot or not re.search(
        r"24C02\[0\]=0x[0-9A-F]{2}", eeprom
    ):
        issues.append("检查 PB6/PB7 上的 24C02")
    time.sleep(1.3)
    after = counters()
    for name, a, b in zip(
        ("tick", "任务切换", "喂狗", "心跳", "消息", "LED 翻转"), before, after
    ):
        if b <= a:
            issues.append(f"{name}计数未增长")
    if issues:
        raise ValueError("、".join(issues))
    print(
        "\n[PASS] 启动、时钟配置、任务、喂狗计数、RAM 卷、板载存储探测和按键初始状态正常。"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--port", required=True, help="CH340C 串口，如 /dev/cu.usbserial-123 或 COM3"
    )
    args = parser.parse_args()
    try:
        import serial
    except ImportError:
        parser.error("需要 pyserial，请用 uv run 运行该脚本或先安装 pyserial 3.5")
    try:
        with serial.Serial(baudrate=115200, timeout=0.08, write_timeout=1) as port:
            port.port = args.port
            port.dtr = False
            port.rts = False
            port.open()
            check_board(port)
    except (OSError, ValueError) as exc:
        parser.exit(1, f"\n[FAIL] {exc}\n")


if __name__ == "__main__":
    main()
