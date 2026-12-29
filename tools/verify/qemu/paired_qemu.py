"""Isolated paired test environment. Never opens a physical port.

QEMU user networking forwards the gateway's HTTP listener to loopback.
The LX106 firmware connects to the real local MQTT broker using TCP. The
relay only transports UART frames. It cannot synthesize commands or replies.
"""

from __future__ import annotations

import argparse
import contextlib
import gzip
import http.client
import json
import os
import re
import secrets
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from http.cookies import SimpleCookie
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.build.firmware import OUTPUT, build, qemu_command, startup_file, verify
from tools.build.firmware_profile import load
from tools.verify.qemu.panel_capture import wait_capture
from tools.verify.qemu.panel_wire import (
    ARM_SIDE,
    ESP_SIDE,
    HISTORY_REPLY,
    PEER,
    RESULT,
    SET,
    Frame,
    check,
    corrupt_crc,
)

SERVER = ROOT / "server/iot/backend"
FRONTEND = ROOT / "server/iot/frontend"
EVIDENCE = OUTPUT.parent / "paired-qemu"
HOST = "127.0.0.1"


def build_qemu(reuse=False, *, stm32_factory=False):
    images = {}
    for key, name in ((ARM_SIDE, "panel-paired"), (ESP_SIDE, "node-gateway")):
        if key == ARM_SIDE and stm32_factory:
            # Only open an already built, verified image. This path never
            # calls a hardware builder, flasher or serial port.
            plan = load(name)
            check(plan.paired and "usart3" in plan.drivers, "expected a USART3 panel")
            image = (
                OUTPUT / plan.board / name / "hardware" / plan.boot / startup_file(plan)
            )
            verify(plan, image)
            images[key] = (plan, image)
            continue
        plan = load(name, qemu=True)
        check(
            plan.qemu and plan.paired and "qemu-link" not in plan.features,
            "invalid test plan",
        )
        image = (
            OUTPUT / plan.board / name / "qemu" / plan.boot / startup_file(plan)
            if reuse
            else build(plan)
        )
        verify(plan, image)
        images[key] = (plan, image)
    return images


def prepare(*, browser, reuse=False, stm32_factory=False):
    subprocess.run(["cargo", "build", "--locked"], cwd=SERVER, check=True)
    if browser:
        subprocess.run(["npm", "run", "build"], cwd=FRONTEND, check=True)
    return build_qemu(reuse, stm32_factory=stm32_factory)


def free_port():
    with socket.socket() as sock:
        sock.bind((HOST, 0))
        return sock.getsockname()[1]


def stop(child):
    if child.poll() is None:
        child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=3)
    for pipe in (child.stdin, child.stdout, child.stderr):
        if pipe:
            pipe.close()


class Http:
    """Small stateful client, with CSRF and explicit POST (never auto-retried)."""

    def __init__(self, port, *, form=False):
        self.port = port
        self.url = f"http://{HOST}:{port}"
        self.cookies = {}
        self.csrf = ""
        self.form = form

    def request(self, path, data=None, *, expected=200, csrf=True, html=False):
        headers = {"Accept-Encoding": "gzip", "Connection": "close"}
        if self.cookies:
            headers["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        if data is not None:
            headers["Content-Type"] = (
                "application/x-www-form-urlencoded" if self.form else "application/json"
            )
            if self.csrf and csrf:
                headers["X-CSRF-Token"] = self.csrf
            data = urllib.parse.urlencode(data) if self.form else json.dumps(data)
        conn = http.client.HTTPConnection(HOST, self.port, timeout=6)
        try:
            conn.request("GET" if data is None else "POST", path, data, headers)
            resp = conn.getresponse()
            payload = resp.read()
            if resp.getheader("Content-Encoding") == "gzip":
                payload = gzip.decompress(payload)
            for name, value in resp.getheaders():
                if name.lower() == "set-cookie":
                    for k, m in SimpleCookie(value).items():
                        self.cookies[k] = m.value
            self.csrf = resp.getheader("X-CSRF-Token", self.csrf)
            check(
                resp.status == expected,
                f"{path} expected {expected} got {resp.status} ({len(payload)} bytes)",
            )
            if html:
                return payload.decode()
            obj = json.loads(payload)
            if isinstance(obj, dict) and obj.get("csrfToken"):
                self.csrf = obj["csrfToken"]
            return obj
        finally:
            conn.close()


class Cable:
    """Observe real UART emissions and inject one named fault at a time."""

    def __init__(self, directory, streams, previous=None):
        self.streams = streams
        self.started = previous.started if previous else time.monotonic()
        self.directory = directory
        self.stop_event = threading.Event()
        self.stage = previous.stage if previous else "boot"
        self.cut = set()
        self.drop_results = 0
        self.drop_history = 0
        self.corrupt_set = False
        self.records = previous.records if previous else []
        self.mode = "a" if previous else "w"
        # The previous worker is joined before switching guests. A live
        # UART can still be halfway through a COBS frame. Its suffix will
        # arrive on the same socket. A newly booted UART starts empty.
        self.partial = {
            side: previous.partial[side]
            if previous is not None and previous.streams[side] is stream
            else bytearray()
            for side, stream in streams.items()
        }
        self.failure = None
        self.worker = threading.Thread(target=self._run, name="uart-relay", daemon=True)
        self.worker.start()

    def check(self):
        if self.failure:
            raise RuntimeError("UART relay failed") from self.failure
        if not self.stop_event.is_set() and not self.worker.is_alive():
            raise RuntimeError("UART relay exited unexpectedly")

    def close(self):
        self.stop_event.set()
        self.worker.join(timeout=4)
        check(not self.worker.is_alive(), "UART relay did not stop")
        self.check()

    def _run(self):
        try:
            with (
                (self.directory / "wire.jsonl").open(
                    self.mode, encoding="utf-8"
                ) as wire,
                (self.directory / "gateway.log").open(self.mode + "b") as log,
            ):
                while not self.stop_event.is_set():
                    readable = select.select(list(self.streams.values()), [], [], 0.05)[
                        0
                    ]
                    for side, stream in self.streams.items():
                        if stream not in readable:
                            continue
                        data = stream.recv(4096)
                        if not data:
                            raise EOFError(f"{side} closed its UART")
                        buf = self.partial[side]
                        buf.extend(data)
                        if b"PANIC" in buf or b"FAULT" in buf:
                            log.write(buf)
                            raise RuntimeError(f"{side} fault, see gateway.log")
                        while 0 in buf:
                            end = buf.index(0) + 1
                            raw = bytes(buf[:end])
                            del buf[:end]
                            if len(raw) == 1:
                                # Forward resync delimiters as bytes, not frames.
                                if side not in self.cut:
                                    self.streams[PEER[side]].sendall(raw)
                                continue
                            try:
                                frame = Frame.decode(raw)
                            except ValueError:
                                if (
                                    side == ESP_SIDE
                                    and raw[:-1].isascii()
                                    and b"\n" in raw
                                ):
                                    log.write(raw[:-1])
                                    log.flush()
                                    continue
                                raise
                            self._transfer(wire, side, frame, raw)
                        check(len(buf) <= 8192, "unterminated UART capture")
        except (OSError, ValueError, EOFError, AssertionError, RuntimeError) as exc:
            if not self.stop_event.is_set():
                self.failure = exc

    def _transfer(self, out, side, frame, raw):
        other = PEER[side]
        event = {
            "elapsed_ms": round((time.monotonic() - self.started) * 1000),
            "stage": self.stage,
            "source": side,
            "target": other,
            "action": "guest_tx",
            "wire_hex": raw.hex(),
            **frame.fields(),
        }
        transmit = raw
        if side in self.cut:
            event["fault"] = "drop_link_down"
            transmit = None
        elif frame.kind == RESULT and self.drop_results:
            self.drop_results -= 1
            event["fault"] = "drop_result"
            transmit = None
        elif frame.kind == HISTORY_REPLY and self.drop_history:
            self.drop_history -= 1
            event["fault"] = "drop_history"
            transmit = None
        elif frame.kind == SET and self.corrupt_set:
            self.corrupt_set = False
            event["fault"] = "corrupt_crc"
            transmit = corrupt_crc(raw)
            event["injected_hex"] = transmit.hex()
        self.records.append(event)
        out.write(json.dumps(event, separators=(",", ":")) + "\n")
        out.flush()
        if transmit is not None:
            self.streams[other].sendall(transmit)


class System:
    """Context manager owning just the two child emulators and a throwaway Server."""

    def __init__(self, images, directory=EVIDENCE, *, factory_qemu=None):
        self.images = images
        self.factory_qemu = factory_qemu
        check(
            images[ARM_SIDE][0].qemu == (factory_qemu is None), "mismatched panel model"
        )
        self.directory = directory
        self.directory.mkdir(exist_ok=True, parents=True)
        self.resources = contextlib.ExitStack()
        self.guest = {}
        self.starts = {side: 0 for side in PEER}
        self.password = "Pair-" + secrets.token_hex(9)
        self.device_id = ""
        self.stage = "init"
        self.cases = []
        self.started = time.monotonic()

    def __enter__(self):
        try:
            self.temp = Path(
                self.resources.enter_context(
                    tempfile.TemporaryDirectory(prefix="gq-", dir="/tmp")
                )
            )
            self.server_start()
            self.node = Http(free_port(), form=True)
            self.panel_boot = 0x1030A001
            self.shell_log = self.resources.enter_context(
                (self.directory / "panel.log").open("wb")
            )
            streams = {side: self.start_guest(side) for side in (ARM_SIDE, ESP_SIDE)}
            self.link = Cable(self.directory, streams)
            self.resources.callback(self.link.close)
            banner = self.shell_read()
            if self.factory_qemu:
                check(
                    "BOOT CONFIRMED A" in banner and "STM32F103ZET6" in banner,
                    "paired hardware image did not boot",
                )
                boot = re.search(
                    r"panel_boot=0x([0-9A-Fa-f]+)", self.shell("link status")
                )
                check(boot, "missing panel boot ID")
                self.panel_boot = int(boot[1], 16)
            return self
        except BaseException:
            self.resources.close()
            raise

    def __exit__(self, *exc):
        self.resources.close()

    def server_start(self):
        old_port = getattr(self, "mqtt_port", 0)
        http_port = self.server.port if old_port else 0
        log = self.directory / ("restart.log" if old_port else "server.log")
        env = {
            **os.environ,
            "GIENAH_HTTP_ADDR": f"{HOST}:{http_port}",
            "GIENAH_MQTT_ADDR": f"{HOST}:{old_port}",
            "GIENAH_AUTH_STORE": str(self.temp / "auth.json"),
            "GIENAH_PANEL_STORE": str(self.temp / "panel.sqlite"),
            "GIENAH_FRONTEND_DIST": str(FRONTEND / "dist"),
            "GIENAH_ADMIN_USER": "admin",
            "GIENAH_DEFAULT_PASSWORD": "123456",
            "RUST_LOG": "gienah_iot_server=info",
        }
        with log.open("wb") as out:
            proc = subprocess.Popen(
                [SERVER / "target/debug/gienah-iot-server"],
                cwd=self.temp,
                env=env,
                stdout=out,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
        self.resources.callback(stop, proc)
        self.server_proc = proc
        until = time.monotonic() + 10
        while time.monotonic() < until and proc.poll() is None:
            ready = re.search(
                rb"Ready .*?http://127\.0\.0\.1:(\d+).*?tcp://127\.0\.0\.1:(\d+)",
                log.read_bytes(),
            )
            if ready:
                self.server = Http(int(ready[1]))
                self.mqtt_port = int(ready[2])
                return
            time.sleep(0.04)
        raise RuntimeError(f"Server startup failed: {log}")

    def start_guest(self, side):
        n = self.starts[side]
        self.starts[side] += 1
        suffix = f"-{n}" if n else ""
        path = self.temp / f"{side}{suffix}.sock"
        cmd = self.guest_command(side, path, suffix)
        with (
            socket.socket(socket.AF_UNIX) as listener,
            (self.directory / f"{side}{suffix}.stderr.log").open("wb") as log,
        ):
            listener.bind(str(path))
            listener.listen(1)
            listener.settimeout(10)
            redirect = subprocess.PIPE if side == ARM_SIDE else subprocess.DEVNULL
            guest = subprocess.Popen(
                cmd,
                stdin=redirect,
                stdout=redirect,
                stderr=log,
                bufsize=0,
                start_new_session=True,
            )
            self.resources.callback(stop, guest)
            self.guest[side] = guest
            stream, _ = listener.accept()
        self.resources.callback(stream.close)
        stream.settimeout(2)
        return stream

    def guest_command(self, side, path, suffix):
        plan, image = self.images[side]
        if side == ARM_SIDE and self.factory_qemu:
            # The factory image runs its own bootloader and IRQ handlers.
            # USART1 is the shell, USART2 is unused and USART3 is the cable.
            return [
                self.factory_qemu,
                "-M",
                "stm32vldiscovery",
                "-display",
                "none",
                "-monitor",
                "none",
                "-no-reboot",
                "-kernel",
                str(image),
                "-serial",
                "stdio",
                "-serial",
                "null",
                "-serial",
                f"unix:{path}",
            ]
        cmd = qemu_command(plan, image)
        at = cmd.index("-nographic")
        cmd[at : at + 1] = ["-display", "none"]
        if side == ARM_SIDE:
            symbols = subprocess.check_output(["nm", str(image)], text=True)
            sym = re.search(r"(?m)^([0-9a-fA-F]+) \w GIENAH_PANEL_BOOT_ID$", symbols)
            check(sym, "missing emulated backup-domain symbol")
            cmd += [
                "-serial",
                "stdio",
                "-device",
                f"loader,addr=0x{sym[1]},data={self.panel_boot},data-len=4",
            ]
        else:
            self.qmp_path = self.temp / "network.qmp"
            cmd += [
                "-nic",
                f"user,id=panelnet,model=open_eth,mac=52:54:00:12:34:56,hostfwd=tcp:{HOST}:{self.node.port}-10.0.2.15:80",
                "-qmp",
                f"unix:{self.qmp_path},server=on,wait=off",
            ]
        cmd += ["-serial", f"unix:{path}"]
        if side == ARM_SIDE:
            # UART0 is the shell. UART1 is the board-to-board cable. Only
            # UART2 carries lossless pixels from the actual TFT draw task.
            self.tft_wire = self.directory / f"tft-wire{suffix}.bin"
            cmd += ["-serial", f"file:{self.tft_wire}"]
        return cmd

    def restart_panel(self, boot_id):
        """Power-cycle only the Cortex-M3, preserving the live LX106 and TCP session."""
        last = self.link
        last.close()
        last.streams[ARM_SIDE].close()
        stop(self.guest[ARM_SIDE])
        self.panel_boot = boot_id
        streams = {
            ARM_SIDE: self.start_guest(ARM_SIDE),
            ESP_SIDE: last.streams[ESP_SIDE],
        }
        self.link = Cable(self.directory, streams, previous=last)
        self.resources.callback(self.link.close)
        self.shell_read()

    def set_network(self, up):
        """Only change this LX106 guest's virtual NIC. No host Wi-Fi access."""
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(3)
            client.connect(str(self.qmp_path))
            with client.makefile("rb") as stream:
                check("QMP" in json.loads(stream.readline()), "missing QMP greeting")
                for cmd in (
                    {"execute": "qmp_capabilities"},
                    {
                        "execute": "set_link",
                        "arguments": {"name": "panelnet", "up": up},
                    },
                ):
                    client.sendall((json.dumps(cmd) + "\n").encode())
                    while True:
                        event = json.loads(stream.readline())
                        if "return" in event:
                            break
                        check("error" not in event, f"QMP link change failed: {event}")

    def restart_server(self, local_control):
        # Re-use the login and verify its original cookie/CSRF still work.
        session = self.server
        stop(self.server_proc)
        try:
            local_control(self.node)
        finally:
            self.server_start()
        self.server.cookies = session.cookies.copy()
        self.server.csrf = session.csrf
        me = self.server.request("/api/auth/me")
        check(
            me["authenticated"] and me["csrfToken"] == session.csrf,
            "Server restart invalidated or replaced an unexpired login",
        )
        self.check()

    def check(self):
        self.link.check()
        check(self.server_proc.poll() is None, "Server exited")
        for side, guest in self.guest.items():
            check(guest.poll() is None, f"{side} exited")

    def shell_read(self):
        proc = self.guest[ARM_SIDE]
        data = bytearray()
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            self.check()
            if not select.select([proc.stdout], [], [], 0.1)[0]:
                continue
            chunk = os.read(proc.stdout.fileno(), 8192)
            self.shell_log.write(chunk)
            self.shell_log.flush()
            data.extend(chunk)
            check(
                not any(s in data for s in (b"PANIC", b"HardFault", b"Stack overflow")),
                "panel kernel fault",
            )
            if b"gienah> " in data:
                return data.decode(errors="replace")
        raise TimeoutError("missing panel shell prompt: " + repr(data[-300:]))

    def shell(self, command):
        proc = self.guest[ARM_SIDE]
        for b in (command + "\n").encode():
            proc.stdin.write(bytes([b]))
            time.sleep(0.002)
        return self.shell_read()

    def capture(self, page, name):
        if self.factory_qemu:
            return None  # stm32vldiscovery has no TFT or capture UART
        check(f"page={page} " in self.shell(f"io page {page}"), "wrong TFT page")
        offset = self.tft_wire.stat().st_size
        # The display task may still own the LCD while painting a page
        # transition. Only retry a rejected (never armed) capture.
        response = self.wait(
            lambda: self.shell("board lcd capture"),
            lambda text: "TFT capture error: Busy" not in text,
            4,
        )
        match = re.search(r"TFT capture=(\d+)", response)
        check(match, f"TFT capture refused: {response}")
        png = self.directory / f"tft-{name}.png"
        wait_capture(self.tft_wire, int(match[1]), png, offset=offset)
        return png.name

    def case(self, name):
        self.check()
        self.link.stage = self.stage = name
        print("[paired] run", name, flush=True)

    def passed(self, **details):
        self.check()
        self.cases.append({"case": self.stage, **details})
        print("[paired] PASS", self.stage, flush=True)

    def wait(self, fetch, predicate, timeout=12):
        deadline = time.monotonic() + timeout
        while True:
            self.check()
            last = fetch()
            if predicate(last):
                return last
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f"{self.stage} condition failed, last result {str(last)[:800]}"
                )
            time.sleep(0.12)

    def api(self, suffix, *args, **kwargs):
        return self.server.request(
            f"/api/devices/{self.device_id}/" + suffix, *args, **kwargs
        )

    def history_ready(self, after=None):
        """Do not start another fault until this outage's replay is acknowledged."""
        metrics = self.wait(
            lambda: self.api("link"),
            lambda report: (
                not report["stale"]
                and (m := report["metrics"])
                and m["historyCapacity"] == 120
                and m["historyPending"] == 0
                and (after is None or m["historyReplayed"] > after)
            ),
            55 if after is not None else 16,
        )["metrics"]
        check(
            metrics["historyDropped"] == 0, "unexpected lost sample in isolated outage"
        )
        return metrics

    def login(self):
        self.case("first_login_and_csrf")
        self.server.request(
            "/api/auth/login", {"username": "admin", "password": "123456"}
        )
        self.server.request(
            "/api/auth/password",
            {
                "oldPassword": "123456",
                "newPassword": self.password,
                "confirmPassword": self.password,
            },
        )
        self.server.request(
            "/api/auth/login", {"username": "admin", "password": self.password}
        )
        # Give the password derivation and QEMU listener time to initialize.
        deadline = time.monotonic() + 15
        while True:
            self.check()
            try:
                login = self.node.request("/login", html=True)
                break
            except (OSError, http.client.HTTPException):
                if time.monotonic() >= deadline:
                    raise
        check('id="loginForm"' in login, "invalid Node login page")
        self.node.request("/api/panel", expected=401)
        self.node.request("/api/login", {"username": "admin", "password": "123456"})
        self.node.request("/api/panel", expected=403)
        self.node.request(
            "/api/password",
            {"old": "123456", "newpass": self.password, "confirm": self.password},
        )
        self.node.request(
            "/api/panel/brightness", {"value": "31"}, expected=403, csrf=False
        )
        st = self.node.request("/api/status")
        check(
            st["networkType"] == "qemu-ethernet" and st["rssi"] is None,
            "QEMU Ethernet must not report wireless signal strength",
        )
        self.device_id = st["deviceId"]
        self.passed(device=self.device_id, login_bytes=len(login.encode()))

    def connect(self):
        self.case("node_provision_and_mqtt")
        self.node.request("/api/mqtt", {"host": "10.0.2.2", "port": self.mqtt_port})
        state = self.wait(lambda: self.api("panel"), lambda s: s["online"], 20)
        check(state["panelBoot"] == self.panel_boot, "wrong panel id")
        self.wait(
            lambda: self.node.request("/api/status"), lambda st: st["mqttConnected"]
        )
        self.wait(
            lambda: self.shell("link status"), lambda s: "wifi=online mqtt=online" in s
        )
        self.passed(gatewayBoot=state["gatewayBoot"], session=state["session"])


def preview():
    parser = argparse.ArgumentParser(
        description="Interactive localhost-only paired QEMU demo"
    )
    parser.add_argument(
        "--reuse", action="store_true", help="Verify and reuse existing QEMU images"
    )
    args = parser.parse_args()
    with System(prepare(browser=True, reuse=args.reuse), EVIDENCE / "preview") as r:
        r.login()
        r.connect()
        print(f"Server  {r.server.url}\nGateway {r.node.url}/login")
        print(f"Temporary login  admin  {r.password}\nCtrl+C to stop", flush=True)
        try:
            while True:
                r.check()
                time.sleep(0.5)
        except KeyboardInterrupt:
            print("Stopping the paired QEMU demo")


if __name__ == "__main__":
    preview()
