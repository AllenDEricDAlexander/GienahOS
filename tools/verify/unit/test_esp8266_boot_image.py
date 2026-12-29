#!/usr/bin/env python3
"""Unit tests for direct and eboot-based Flash image layout."""

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.image import esp8266_elf2bin as image


class ImageTests(unittest.TestCase):
    def setUp(self):
        self.boot_entry = 0x4010F010
        self.boot_segments = [(0x4010F000, bytes(range(64))), (0x3FFF2000, b"eboot!!!")]
        self.app_entry = 0x40100020
        self.ram_segments = [(0x40100000, b"\xaa" * 72), (0x3FFE8000, b"\xbb" * 128)]
        self.irom = (0x40210000, b"\xcc" * 256)
        self.flash = ("dio", "40m", "4M")

    def pack(self):
        return image.build_eboot_image(
            self.boot_entry,
            self.boot_segments,
            self.app_entry,
            self.ram_segments,
            self.irom,
            *self.flash,
        )

    def test_factory_matches_loader_layout(self):
        body = self.pack()
        self.assertEqual(image.parse_rom_image(body, 0)[0], self.boot_entry)
        self.assertEqual(image.parse_rom_image(body, 0x1000)[0], self.app_entry)
        image.verify_eboot_image(body, self.app_entry, self.ram_segments, self.irom)
        self.assertEqual(body[0x10000:0x10100], self.irom[1])
        container = image.add_container_footer(body)
        image.verify_container_footer(container)
        self.assertEqual(container[:-16], body)
        with self.assertRaises(RuntimeError):
            image.verify_container_footer(container, sdk=True)

    def test_sdk_footer_keeps_original_body(self):
        body = self.pack()
        container = image.add_container_footer(body, sdk=True)
        image.verify_container_footer(container, sdk=True)
        self.assertEqual(container[:-16], body)
        with self.assertRaises(RuntimeError):
            image.verify_container_footer(container)

    def test_corruption_detected(self):
        body = self.pack()
        broken = bytearray(image.add_container_footer(body))
        broken[0x10000] ^= 1
        with self.assertRaises(RuntimeError):
            image.verify_container_footer(broken)
        with self.assertRaises(RuntimeError):
            image.parse_rom_image(body[:-5], 0x1000)

    def test_direct_remains_distinct_and_opt_in(self):
        direct = image.build_direct_image(
            self.app_entry,
            self.ram_segments,
            self.irom,
            *self.flash,
        )
        self.assertEqual(image.parse_rom_image(direct, 0)[0], self.app_entry)
        self.assertEqual(direct[0x10000:0x10100], self.irom[1])
        with self.assertRaises(RuntimeError):
            image.verify_container_footer(direct)

    def test_ram_overlap_and_wrong_irom_address_fail(self):
        with self.assertRaises(RuntimeError):
            image.build_eboot_image(
                self.boot_entry,
                self.boot_segments,
                self.app_entry,
                [(0x40100000, b"\x00" * 0x10000)],
                self.irom,
                *self.flash,
            )
        with self.assertRaises(RuntimeError):
            image.build_eboot_image(
                self.boot_entry,
                self.boot_segments,
                self.app_entry,
                self.ram_segments,
                (0x40201010, self.irom[1]),
                *self.flash,
            )


if __name__ == "__main__":
    unittest.main()
