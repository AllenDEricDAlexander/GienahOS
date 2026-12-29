"""Verify Cortex-M3 factory packaging with synthetic ARM ELF load segments."""

import pathlib
import struct
import sys
import tempfile
import unittest
import zlib

ROOT = pathlib.Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.build.firmware_profile import ARM, STM32_CORE, STM32_PACKAGES
from tools.flash.run_stm32 import direct_chip
from tools.image.stm32_boot_image import (
    LAYOUTS,
    TRAILER_BYTES,
    build_image,
    build_serial_update,
    intel_hex,
    read_serial_update,
)


class Stm32ImageTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        self.layout = LAYOUTS["stm32f103ze"]
        self.loader, self.loader_bytes = self.elf("loader", self.layout["base"])
        self.application, self.app_bytes = self.elf("app", self.layout["slot_a"][0])

    def elf(self, name, base, stack=None, size=64):
        # Minimal executable ELF with one Flash PT_LOAD and a Thumb vector.
        stack = self.layout["ram_end"] if stack is None else stack
        reset = base + 9
        payload = struct.pack("<II", stack, reset) + b"\x03" * (size - 8)
        header = struct.pack(
            "<16sHHIIIIIHHHHHH",
            b"\x7fELF\x01\x01\x01",
            2,
            40,
            1,
            reset,
            52,
            0,
            0,
            52,
            32,
            1,
            0,
            0,
            0,
        )
        program = struct.pack("<IIIIIIII", 1, 84, base, base, size, size, 5, 4)
        path = self.root / f"{name}.elf"
        path.write_bytes(header + program + payload)
        return path, payload

    def pack(self, loader=None, app=None, slot_b=None, trial_b=False):
        return build_image(
            "stm32f103ze",
            loader or self.loader,
            app or self.application,
            slot_b,
            trial_b,
        )

    def test_ze_factory_layout_and_journal_seed(self):
        body = self.pack()
        self.assertEqual(len(body), 0x80000)
        self.assertEqual(body[:64], self.loader_bytes)
        self.assertEqual(body[0x4000:0x4040], self.app_bytes)
        self.assertEqual(body[64:0x4000], b"\xff" * (0x4000 - 64))

        trailer = body[0x7F000 - TRAILER_BYTES : 0x7F000]
        magic, version, base, size, crc, _, _, header_crc = struct.unpack("<4sIIIIIII", trailer)
        self.assertEqual(
            (magic, version, base, size, crc),
            (b"GNBI", 1, 0x08004000, len(self.app_bytes), zlib.crc32(self.app_bytes)),
        )
        self.assertEqual(header_crc, zlib.crc32(trailer[:-4]))

        journal = body[0x7F000 : 0x7F000 + TRAILER_BYTES]
        self.assertEqual(journal[:4], b"GNBJ")
        self.assertEqual(journal[8:12], bytes([0, 0xFF, 0, 1]))
        self.assertEqual(struct.unpack_from("<I", journal, 12)[0], crc)
        self.assertEqual(struct.unpack_from("<I", journal, 28)[0], zlib.crc32(journal[:28]))
        self.assertEqual(body[0x7F000 + TRAILER_BYTES :], b"\xff" * (0x1000 - TRAILER_BYTES))
        self.assertEqual(body[0x7F800:], b"\xff" * 2048)

    def test_physical_layouts_have_independent_erase_pages(self):
        for platform in ("stm32f103c8", "stm32f103ze"):
            with self.subTest(platform=platform):
                layout = LAYOUTS[platform]
                slot_base, slot_size = layout["slot_a"]
                page_bytes = layout["page_bytes"]
                self.assertEqual(slot_base, layout["base"] + layout["loader_size"])
                self.assertEqual(slot_base + slot_size, layout["metadata"])
                self.assertEqual(layout["metadata"] % page_bytes, 0)
                self.assertEqual(
                    layout["metadata"] + 2 * page_bytes,
                    layout["base"] + layout["size"],
                )
                self.assertIsNone(layout["slot_b"])

    def test_intel_hex_keeps_absolute_addresses_across_64k_boundaries(self):
        for image in (self.pack(), bytes(range(23))):
            address = 0x08000000
            records = intel_hex(address, image).splitlines()
            self.assertEqual(records[0], b":020000040800F2")
            self.assertEqual(records[-1], b":00000001FF")
            recovered = bytearray()
            for line in records[:-1]:
                self.assertEqual(line[:1], b":")
                record = bytes.fromhex(line[1:].decode("ascii"))
                self.assertEqual(sum(record) % 256, 0)
                self.assertEqual(len(record), record[0] + 5)
                if record[3] == 4:
                    upper = int.from_bytes(record[4:-1], "big") << 16
                else:
                    self.assertEqual(record[3], 0)
                    self.assertEqual(
                        upper + int.from_bytes(record[1:3], "big"), address + len(recovered)
                    )
                    recovered.extend(record[4:-1])
            self.assertEqual(recovered, image)

    def test_ze_app_cannot_overwrite_trailer_or_metadata(self):
        slot_base, slot_size = self.layout["slot_a"]
        app, _ = self.elf("too-long", slot_base, size=slot_size - TRAILER_BYTES + 1)
        with self.assertRaisesRegex(ValueError, "outside application Flash/RAM"):
            self.pack(app=app)

    def test_ze_app_fits_at_exact_limit(self):
        slot_base, slot_size = self.layout["slot_a"]
        app, payload = self.elf("full-slot", slot_base, size=slot_size - TRAILER_BYTES)
        result = self.pack(app=app)
        self.assertEqual(result[0x4000 : 0x7F000 - TRAILER_BYTES], payload)
        self.assertEqual(result[0x7F000 - TRAILER_BYTES : 0x7F000 - TRAILER_BYTES + 4], b"GNBI")

    def test_ze_rejects_wrong_loader_and_stack(self):
        wrong_loader, _ = self.elf("loader-c8", self.layout["base"], stack=0x20005000)
        with self.assertRaisesRegex(ValueError, "64 KiB SRAM"):
            self.pack(loader=wrong_loader)
        wrong_app, _ = self.elf("wrong-stack", self.layout["slot_a"][0], stack=0x20010008)
        with self.assertRaisesRegex(ValueError, "Invalid vector table"):
            self.pack(app=wrong_app)

    def test_ze_rejects_other_app_layouts_and_slot_b(self):
        wrong_app, _ = self.elf("app-c8", 0x08003000, stack=0x20005000)
        with self.assertRaisesRegex(ValueError, "outside application Flash/RAM"):
            self.pack(app=wrong_app)
        with self.assertRaisesRegex(ValueError, "only one application slot"):
            self.pack(slot_b=self.application)
        with self.assertRaisesRegex(ValueError, "Trial requires"):
            self.pack(trial_b=True)

    def test_cargo_runner_selects_only_direct_physical_images(self):
        # Exercise selection only. Never invoke the programmer during tests.
        for board, platform in ((ARM, "stm32f103c8"), (STM32_CORE, "stm32f103ze")):
            layout = LAYOUTS[platform]
            target = self.root / STM32_PACKAGES[board]
            for base in (layout["base"], layout["slot_a"][0], 0):
                elf, _ = self.elf("run", base, stack=layout["ram_end"])
                target.write_bytes(elf.read_bytes())
                if base == layout["base"]:
                    self.assertEqual(direct_chip(target), platform.upper())
                else:
                    with self.assertRaises(ValueError):
                        direct_chip(target)
        wrong, _ = self.elf("wrong", 0x08000000, stack=0x20005000)
        target.write_bytes(wrong.read_bytes())
        with self.assertRaises(ValueError):
            direct_chip(target)

    def test_c8_layout_still_packs_single_slot(self):
        layout = LAYOUTS["stm32f103c8"]
        loader, _ = self.elf("c8-loader", layout["base"], stack=layout["ram_end"])
        app, payload = self.elf("c8-app", layout["slot_a"][0], stack=layout["ram_end"])
        body = build_image("stm32f103c8", loader, app)
        self.assertEqual(len(body), 0x10000)
        self.assertEqual(body[0x3000 : 0x3000 + len(payload)], payload)
        self.assertEqual(body[0xF800:0xF804], b"GNBJ")
        with self.assertRaisesRegex(ValueError, "Invalid vector table"):
            build_image("stm32f103c8", self.loader, app)

    def test_qemu_layout_still_packs_two_slots(self):
        layout = LAYOUTS["qemu"]
        loader, _ = self.elf("qemu-loader", layout["base"], stack=layout["ram_end"])
        slot_a, _ = self.elf("qemu-a", layout["slot_a"][0], stack=layout["ram_end"])
        slot_b, _ = self.elf("qemu-b", layout["slot_b"][0], stack=layout["ram_end"])
        body = build_image("qemu", loader, slot_a, slot_b, trial_b=True)
        self.assertEqual(len(body), 0x40000)
        self.assertEqual(body[0x3F800:0x3F804], b"GNBJ")
        self.assertEqual(body[0x3F808:0x3F80C], bytes([0, 1, 0, 1]))

    def test_qemu_panel_single_layout_uses_full_available_flash(self):
        layout = LAYOUTS["qemu-ze-single"]
        loader, _ = self.elf("qemu-loader", layout["base"], stack=layout["ram_end"])
        slot_a, payload = self.elf(
            "qemu-a", layout["slot_a"][0], stack=layout["ram_end"],
            size=layout["slot_a"][1] - TRAILER_BYTES,
        )
        body = build_image("qemu-ze-single", loader, slot_a)
        self.assertEqual(len(body), 0x40000)
        self.assertEqual(body[0x4000:0x3F800-TRAILER_BYTES], payload)
        self.assertEqual(body[0x3F800-TRAILER_BYTES:0x3F800-TRAILER_BYTES+4], b"GNBI")
        self.assertEqual(body[0x3F800:0x3F804], b"GNBJ")

    def test_serial_update_matches_factory_and_rejects_tampering(self):
        body = self.pack()
        package = build_serial_update(self.application)
        header, payload = read_serial_update(package)
        self.assertEqual(payload, self.app_bytes)
        self.assertEqual(header, body[0x7F000-TRAILER_BYTES:0x7F000])
        for offset in (12, TRAILER_BYTES + 9):
            broken = bytearray(package)
            broken[offset] ^= 1
            with self.assertRaises(ValueError):
                read_serial_update(broken)
        for wrong in (package[:-1], package + b"x", body):
            with self.assertRaises(ValueError):
                read_serial_update(wrong)


if __name__ == "__main__":
    unittest.main()
