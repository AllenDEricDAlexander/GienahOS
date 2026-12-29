"""Exercise the complete host chunking protocol without a physical TF card."""
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.flash import panel_tf


class Card:
    def __init__(self):
        self.data = None
        self.commands = []

    def __call__(self, command):
        self.commands.append(command)
        prefix, op, name, *args = command.split()
        assert (prefix, name) == ("tf", "PIC.RGB")
        if op == "create":
            if self.data is not None:
                return "TF FAT error: FileAlreadyExists"
            self.data = bytearray()
            return "TF created PIC.RGB bytes=0"
        if op == "append":
            block = bytes.fromhex(args[1])
            assert int(args[0]) == len(self.data) and 1 <= len(block) <= 40
            self.data.extend(block)
            return f"TF appended PIC.RGB bytes={len(self.data)}"
        if op == "stat":
            return f"PIC.RGB {len(self.data)} bytes"
        if op == "read":
            offset, count = map(int, args)
            assert 1 <= count <= 128
            block = self.data[offset:offset + count]
            return f"TF data offset={offset} bytes={len(block)} hex={block.hex()}"
        raise AssertionError(command)


class SerialPort:
    def __init__(self, answer):
        self.answer = answer
        self.commands = []

    def write(self, wire):
        line = wire.decode().rstrip()
        self.commands.append(line)
        self.pending = wire + self.answer(line).encode() + b"\r\n" + panel_tf.PROMPT
        return len(wire)

    def read_until(self, prompt, size):
        assert prompt == b"gienah> "
        # Deliver a partial line per read, like a port that times out
        # before the entire reply is transmitted.
        block = self.pending[:min(size, 7)]
        self.pending = self.pending[len(block):]
        return block


class Transfer(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.src = Path(folder.name) / "pic.rgb"
        self.dest = Path(folder.name) / "copy.rgb"
        self.src.write_bytes(bytes(range(256)) * 3 + b"\0\xff")
        self.card = Card()

    def test_serial_echo_split_prompt_and_reset(self):
        port = SerialPort(lambda _: "PANIC.BMP 731 bytes")
        self.assertEqual(panel_tf.size(lambda c: panel_tf.request(port, c), "PANIC.BMP"), 731)
        port = SerialPort(lambda _: "GienahOS v0.3.0")
        with self.assertRaisesRegex(OSError, "restarted"):
            panel_tf.request(port, "tf info")

    def test_no_card_prevents_file_operations(self):
        responses = {"": "GienahOS v0.3.0", "panel status": "mode=SLOW", "tf info": "TF probe failed: BusNack"}
        port = SerialPort(responses.__getitem__)
        with self.assertRaisesRegex(ValueError, "BusNack"):
            panel_tf.connect(port)
        self.assertEqual(port.commands, list(responses))

    def test_round_trip_and_exclusive_creation(self):
        n = panel_tf.upload(self.card, self.src, "pic.rgb", False)
        self.assertEqual(n, self.src.stat().st_size)
        self.assertEqual(panel_tf.download(self.card, "PIC.RGB", self.dest), n)
        self.assertEqual(self.dest.read_bytes(), self.src.read_bytes())
        with self.assertRaises(FileExistsError):
            panel_tf.download(self.card, "PIC.RGB", self.dest)
        with self.assertRaisesRegex(ValueError, "FileAlreadyExists"):
            panel_tf.upload(self.card, self.src, "PIC.RGB", False)

    def test_resume_compares_prefix_before_writing(self):
        self.card.data = bytearray(self.src.read_bytes()[:137])
        self.card.data[128] ^= 1
        with self.assertRaisesRegex(ValueError, "differ"):
            panel_tf.upload(self.card, self.src, "pic.rgb", True)
        self.assertFalse(any("append" in c for c in self.card.commands))
        self.card.data[128] ^= 1
        panel_tf.upload(self.card, self.src, "pic.rgb", True)
        self.assertEqual(self.card.data, self.src.read_bytes())

    def test_reject_bad_names_and_short_reads(self):
        for invalid in ("../f", "a b", "a.exe.exe", "pic\r", "123456789"):
            with self.assertRaises(ValueError):
                panel_tf.upload(self.card, self.src, invalid, False)
        self.assertFalse(self.card.commands)
        self.card.data = bytearray(self.src.read_bytes())
        def short(command):
            return self.card(command)[:-2] if "read" in command else self.card(command)
        with self.assertRaisesRegex(ValueError, "Invalid block"):
            panel_tf.download(short, "PIC.RGB", self.dest)
        self.assertFalse(self.dest.exists())
