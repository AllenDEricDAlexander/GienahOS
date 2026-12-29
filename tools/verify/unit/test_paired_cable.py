"""The simulated UART must survive a one-sided restart in the middle of a frame."""

import contextlib
import select
import socket
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from tools.verify.qemu.paired_qemu import Cable
from tools.verify.qemu.panel_wire import ARM_SIDE, ESP_SIDE, HELLO, PING, Frame


class CableRestartTest(unittest.TestCase):
    def test_only_the_surviving_uart_keeps_its_partial_frame(self):
        with contextlib.ExitStack() as resources:
            directory = Path(resources.enter_context(tempfile.TemporaryDirectory()))

            def pair():
                guest, relay = socket.socketpair()
                resources.callback(guest.close)
                resources.callback(relay.close)
                guest.settimeout(2)
                return guest, relay

            panel, old_arm = pair()
            gateway, esp = pair()
            old = Cable(directory, {ARM_SIDE: old_arm, ESP_SIDE: esp})
            ping = Frame(PING, 2, 1, 5, b"abcd").encode()
            hello = Frame(HELLO, 3, 0, 1).encode()
            try:
                gateway.sendall(ping[:7])
                panel.sendall(hello[:6])
                # The first thread must have consumed both prefixes before
                # we tear down the panel. No delimiter has been sent yet.
                deadline = time.monotonic() + 2
                while select.select([esp, old_arm], [], [], 0)[0]:
                    old.check()
                    self.assertLess(time.monotonic(), deadline)
                    time.sleep(0.001)
            finally:
                old.close()

            fresh, new_arm = pair()
            new = Cable(directory, {ARM_SIDE: new_arm, ESP_SIDE: esp}, previous=old)
            try:
                gateway.sendall(ping[7:])
                fresh.sendall(hello)
                self.assertEqual(fresh.recv(len(ping), socket.MSG_WAITALL), ping)
                self.assertEqual(gateway.recv(len(hello), socket.MSG_WAITALL), hello)
            finally:
                new.close()
            self.assertCountEqual([row["kind"] for row in new.records], ["PING", "HELLO"])


if __name__ == "__main__":
    unittest.main()
