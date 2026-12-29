#!/usr/bin/env python3
# /// script
# requires-python = ">=3.9"
# dependencies = ["pyserial==3.5"]
# ///
"""Inspect ZET6 diagnostics or panel firmware after a reset. Never flash or sound the buzzer."""

import argparse
import re
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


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
        raise ValueError("未正常进入 Shell，请检查复位、BOOT0、USB_TTL 和串口跳帽")
    return text


def check_board(port):
    print("串口已打开，请松开所有按键，在 30 秒内按一下 RESET。", flush=True)
    boot = prompt(port, 30)
    panel = "Board: STM32F103ZET6 Puzhong F103-Z400" in boot and "Gienah Panel |" in boot
    diagnostics = "Board: STM32F103ZET6 ALIENTEK Core Board V1.3" in boot
    if (
        not (panel or diagnostics)
        or "USART1 PA9(TX)/PA10(RX)" not in boot
        or "BOOT CONFIRMED" in boot
    ):
        raise ValueError("未识别到 ZET6 diagnostics 或 panel 直启硬件镜像，已停止发送命令")
    tft = "TFT 480x320 RGB565" in boot

    def query(line):
        port.write((line + "\r\n").encode("ascii"))
        text = prompt(port, 4)
        if "GienahOS v" in text or "command discarded" in text:
            raise ValueError(f"执行 {line} 时发生复位或接收错误")
        return text

    def counters():
        values = {}
        clients = 5 if panel else 1
        for command, pattern, labels in (
            ("uptime", r"\((\d+) ticks\).*Context switches: (\d+)", ("tick", "任务切换")),
            ("sys", rf"Watchdog enabled=true clients={clients} feeds=(\d+) expired=false", ("喂狗",)),
        ):
            match = re.search(pattern, query(command))
            if not match:
                raise ValueError(f"{command} 输出异常")
            values.update(zip(labels, map(int, match.groups())))
        stats = query("stats")
        if panel:
            match = re.search(
                r"mode=SLOW led=(?:on|off) beep=off pressed=0x0 events=0 switches=0 "
                r"led_edges=(\d+) beep_edges=0\b",
                stats,
            )
            if not match:
                raise ValueError("请检查 panel 默认慢闪、蜂鸣器静音和按键释放状态")
            values["LED 翻转"] = int(match[1])
            sensors = re.search(r"\bsamples=(\d+) light_samples=(\d+)", stats)
            if not sensors:
                raise ValueError("缺少 MPU6050 或光敏采样计数")
            values["MPU6050 采样"], values["光敏采样"] = map(int, sensors.groups())
            if tft:
                frame = re.search(r"backlight=on MADCTL=0xe0 fx=on frames=(\d+)", stats)
                if not frame:
                    raise ValueError("TFT 动画未运行")
                values["动画帧"] = int(frame[1])
            elif "TFT offline" not in stats:
                raise ValueError("无法识别 TFT 状态")
        else:
            match = re.search(r"heartbeats=(\d+)s, packets=(\d+), led_toggles=(\d+)", stats)
            if not match:
                raise ValueError("stats 输出异常，请确认已刷入 diagnostics")
            values.update(zip(("心跳", "消息", "LED 翻转"), map(int, match.groups())))
        return values

    issues = []
    if "IWDG configuration unverified" in boot:
        issues.append("独立看门狗分频或重载值未通过回读校验")
    if "Clock=HSE/PLL HCLK=72000000 PCLK1=36000000 PCLK2=72000000" not in boot:
        issues.append("未进入 72 MHz 外部时钟模式，请检查 X1 和供电")
    before = counters()
    tasks = query("ps")
    workers = (
        ("panel_keys", "panel_signal", "panel_sense", "panel_io")
        if panel
        else ("led_blinky", "worker_rx", "sensor_tx")
    )
    if tft:
        workers += ("tft_anim",)
    for name in ("IDLE", "os_shell", *workers):
        if not re.search(rf"^\d+\s+{name}\s", tasks, re.MULTILINE):
            issues.append(f"缺少任务 {name}")
    if "failed=0" not in query("free"):
        issues.append("堆分配异常")
    medium = "Flash" if panel else "Ram"
    if f"FS {medium} dirty=false" not in query("fs info"):
        issues.append(f"{medium} 文件卷状态异常")
    if panel:
        if "FSMC NE3 SRAM total=1048576" not in query("board sram"):
            issues.append("外部 SRAM 内存池未就绪")
        if "config store=" not in query("io config status"):
            issues.append("面板偏好读取失败")
    owner = "panel" if panel else "blink"
    expected = f"LED0(PB5)={owner} LED1(PE5)=off KEY0(PE4)=up WK_UP(PA0)=up"
    if panel:
        expected += " KEY1(PE3)=up KEY2(PE2)=up"
    if expected not in query("board keys"):
        issues.append("检查 LED1 和按键的初始电平")
    parts = query("parts")
    files = "true" if panel else "false"
    if (
        not any(
            part in boot
            for part in (
                f"W25Q128 JEDEC=EF4018 files={files}",
                f"GD25Q128 JEDEC=C84018 files={files}",
            )
        )
        or "NOR 16777216B sector=4096B" not in parts
        or (panel and ("files=0xffe000,0xfff000" not in parts or "log=0xfee000+65536" not in parts))
    ):
        issues.append("检查 SPI2 上的 W25Q128 或 GD25Q128")
    eeprom = query("board eeprom 0")
    if "24C02 ACK at 0x50" not in boot or not re.search(
        r"24C02\[0\]=0x[0-9A-F]{2}", eeprom
    ):
        issues.append("检查 PB6/PB7 上的 24C02")
    time.sleep(1.3)
    after = counters()
    for name, value in before.items():
        if after[name] <= value:
            issues.append(f"{name}计数未增长")
    if panel and tft:
        # Wait for the boot console and splash to give way to the live page.
        for _ in range(24):
            lcd = query("board lcd")
            if re.search(r"view=monitor theme=(?:dark|light)\b", lcd):
                if "buffer=external" not in lcd:
                    issues.append("TFT 未使用外部绘图缓冲")
                break
            time.sleep(0.25)
        else:
            issues.append("启动画面未进入状态页")
    if issues:
        raise ValueError("、".join(issues))
    print(f"\n[PASS] {', '.join(after)} 计数递增，启动、时钟、任务、{medium} 卷、存储和按键状态正常。")
    if panel and not tft:
        print("TFT 离线，已跳过动画帧检查。")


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
