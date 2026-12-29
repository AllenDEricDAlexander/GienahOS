"""Read-only USB_TTL acceptance checks for both ZET6 direct images."""

import io
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.flash import check_stm32_core


class Console:
    """Only allow inspection commands, including on the SOS-capable board."""

    def __init__(self, panel=True, tft=True, stalled=False, alarm=False):
        self.panel, self.tft = panel, tft
        self.stalled, self.alarm = stalled, alarm
        self.frozen_motion = False
        self.buffer = "external"
        self.panel_medium = "Flash"
        self.view = "monitor"
        self.sample = 0
        model = "Puzhong F103-Z400" if panel else "ALIENTEK Core Board V1.3"
        self.response = (
            f"Board: STM32F103ZET6 {model}\nUSART1 PA9(TX)/PA10(RX)\n"
            "Clock=HSE/PLL HCLK=72000000 PCLK1=36000000 PCLK2=72000000\n"
            f"24C02 ACK at 0x50\nGD25Q128 JEDEC=C84018 files={str(panel).lower()}\n"
        )
        if panel:
            self.response += "Gienah Panel | KEY0 next\n"
        self.response += "TFT 480x320 RGB565" if tft else "TFT offline"

    def read(self, count):
        result, self.response = self.response[:count], self.response[count:]
        if not self.response:
            result += "\ngienah> "
        return result.encode()

    def write(self, data):
        command = data.decode().strip()
        if command == "uptime":
            self.sample += 1
        n = self.sample
        tasks = ["IDLE", "os_shell"]
        if self.panel:
            tasks.extend(("panel_keys", "panel_signal", "panel_sense", "panel_io"))
            beep = "on" if self.alarm else "off"
            stats = (
                f"mode=SLOW led=on beep={beep} pressed=0x0 events=0 switches=0 "
                f"led_edges={n} beep_edges=0\n"
            )
            stats += (
                f"backlight=on MADCTL=0xe0 fx=on frames={1 if self.stalled else n}"
                if self.tft
                else "TFT offline"
            )
            stats += f"\nsamples={0 if self.frozen_motion else n} light_samples={n}"
        else:
            tasks.extend(("worker_rx", "sensor_tx", "led_blinky"))
            stats = f"heartbeats={n}s, packets={n}, led_toggles={n}"
        if self.tft:
            tasks.append("tft_anim")
        owner = "panel" if self.panel else "blink"
        self.response = {
            "uptime": f"({n} ticks) Context switches: {n}",
            "sys": f"Watchdog enabled=true clients={5 if self.panel else 1} feeds={n} expired=false",
            "stats": stats,
            "ps": "\n".join(f"{i} {name} Ready" for i, name in enumerate(tasks)),
            "free": "failed=0",
            "fs info": f"FS {self.panel_medium} dirty=false" if self.panel else "FS Ram dirty=false",
            "board keys": f"LED0(PB5)={owner} LED1(PE5)=off KEY0(PE4)=up WK_UP(PA0)=up"
            + (" KEY1(PE3)=up KEY2(PE2)=up" if self.panel else ""),
            "parts": "NOR 16777216B sector=4096B" + (" log=0xfee000+65536 files=0xffe000,0xfff000" if self.panel else ""),
            "board eeprom 0": "24C02[0]=0x3F",
            "board lcd": f"view={self.view} theme=dark buffer={self.buffer}",
            "io config status": "config store=empty",
            "board sram": "FSMC NE3 SRAM total=1048576",
        }[command]


class Acceptance(unittest.TestCase):
    def inspect(self, console):
        with patch.object(check_stm32_core.time, "sleep"), redirect_stdout(io.StringIO()) as log:
            check_stm32_core.check_board(console)
        return log.getvalue()

    def test_direct_profiles_with_and_without_tft(self):
        for panel in (True, False):
            for tft in (True, False):
                with self.subTest(panel=panel, tft=tft):
                    log = self.inspect(Console(panel, tft))
                    self.assertIn("[PASS]", log)
                    self.assertEqual("动画帧 计数递增" in log, panel and tft)

    def test_detect_frozen_display_and_unexpected_buzzer(self):
        with self.assertRaisesRegex(ValueError, "动画帧计数未增长"):
            self.inspect(Console(stalled=True))
        with self.assertRaisesRegex(ValueError, "静音"):
            self.inspect(Console(alarm=True))

    def test_panel_requires_persistent_storage_and_an_external_tile(self):
        console = Console()
        console.panel_medium = "Ram"
        with self.assertRaisesRegex(ValueError, "Flash 文件卷"):
            self.inspect(console)
        console = Console()
        console.buffer = "internal"
        with self.assertRaisesRegex(ValueError, "外部绘图缓冲"):
            self.inspect(console)

    def test_sensor_stall_and_unfinished_boot(self):
        console = Console()
        console.frozen_motion = True
        with self.assertRaisesRegex(ValueError, "MPU6050 采样计数未增长"):
            self.inspect(console)
        console = Console()
        console.view = "splash"
        with self.assertRaisesRegex(ValueError, "未进入状态页"):
            self.inspect(console)

    def test_refuse_other_firmware_before_sending_anything(self):
        port = Console()
        port.response += "\nBOOT CONFIRMED A"
        with self.assertRaisesRegex(ValueError, "停止发送命令"):
            self.inspect(port)
        self.assertEqual(port.sample, 0)
