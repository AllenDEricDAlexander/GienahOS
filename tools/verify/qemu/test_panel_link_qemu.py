#!/usr/bin/env python3
"""Relay the binary UART between two actual QEMU GienahOS guests.

No physical ports, MQTT server or network access are used. Fault injection
operates on frames emitted by the guests, never on synthetic panel responses.
"""

from __future__ import annotations

import argparse
import json
import os
import selectors
import subprocess
import sys
import time
from collections import Counter, defaultdict, deque
from dataclasses import asdict, dataclass, replace
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.build.firmware import OUTPUT, build, qemu_command, startup_file, verify
from tools.build.firmware_profile import ESP, STM32_CORE, load
from tools.verify.qemu.panel_wire import (
    ARM_SIDE,
    BOOT,
    BOOT_IDS,
    COMMAND,
    COMMAND_RESULT,
    DEBUG_KINDS,
    ESP_SIDE,
    HELLO,
    HELLO_ACK,
    KIND_NAMES,
    MARKER,
    NORMAL_KINDS,
    PEER,
    PING,
    QUERY,
    RESULT,
    RESULT_NAMES,
    SAMPLE,
    SAMPLE_PACKET,
    SESSION_PAYLOAD_BYTES,
    SET,
    STAT_PACKET,
    STATS,
    Frame,
    check,
    codec_self_check,
    corrupt_crc,
)


@dataclass(frozen=True)
class Stats:
    online: int
    crc_errors: int
    bad_frames: int
    duplicate_cmd_count: int
    applied_count: int
    retries: int
    stale_count: int
    rx_samples: int
    tick: int


@dataclass(frozen=True)
class Received:
    side: str
    frame: Frame
    wire: bytes
    at: float


@dataclass
class Write:
    wire: bytes
    source: str
    action: str
    frame: Frame
    fragment: bool = False
    offset: int = 0


def link_plan(side):
    board, profile, output = (
        (STM32_CORE, "panel", "panel-link-test")
        if side == ARM_SIDE
        else (ESP, "lab", "lab-link-test")
    )
    plan = load(profile, board, True)
    stacks = {
        ("link_test" if name == "os_shell" else name): size
        for name, size in plan.task_stacks.items()
    }
    return replace(
        plan,
        profile=output,
        features=tuple(sorted((*plan.features, "qemu-link"))),
        task_stacks=stacks,
    )


class Guest:
    def __init__(self, side, boot, plan, image, directory, generation):
        self.side = side
        self.boot = boot
        self.ready = False
        self.buffer = bytearray()
        self.writes = deque()
        self.send_at = 0.0
        self.generation = generation
        stem = f"{side}-{generation}"
        self.stdout_log = (directory / f"{stem}.stdout.bin").open("wb")
        self.stderr_log = (directory / f"{stem}.stderr.log").open("wb")
        command = qemu_command(plan, image)
        # Use an un-multiplexed UART. A nographic monitor multiplexer would
        # interpret the byte 0x01 as a control sequence instead of UART data.
        at = command.index("-nographic")
        command[at : at + 1] = ["-display", "none", "-serial", "stdio"]
        try:
            self.process = subprocess.Popen(
                command,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=self.stderr_log,
                bufsize=0,
            )
            os.set_blocking(self.process.stdin.fileno(), False)
            os.set_blocking(self.process.stdout.fileno(), False)
        except BaseException:
            self.stdout_log.close()
            self.stderr_log.close()
            raise

    def close(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=2)
        self.process.stdin.close()
        self.process.stdout.close()
        self.stdout_log.close()
        self.stderr_log.close()


class Relay:
    def __init__(self, images, directory, timeout, byte_interval):
        self.images = images
        self.directory = directory
        self.guests = {}
        self.generation = {side: 0 for side in PEER}
        self.selector = selectors.DefaultSelector()
        self.wire_log = (directory / "wire.jsonl").open("w", buffering=1)
        self.started = time.monotonic()
        self.deadline = self.started + timeout
        self.byte_interval = byte_interval
        self.received = []
        self.cases = []
        self.stage = "startup"
        self.blocked_sources = set()
        self.dropped_by_source = Counter()
        self.crc_seq = None
        self.fragment_seq = None
        self.drop_result_seq = None
        self.drop_all_results_seq = None
        self.query_seq = 0x7000
        self.command_seq = 0
        self.commands = []
        self.events = {}

    def log(self, action, source, target, wire=None, frame=None, **extra):
        row = dict(
            elapsed_ms=round((time.monotonic() - self.started) * 1000),
            stage=self.stage,
            action=action,
            source=source,
            target=target,
            **extra,
        )
        if wire is not None:
            row["wire_hex"] = wire.hex()
        if frame is not None:
            row.update(frame.fields())
        self.wire_log.write(json.dumps(row, sort_keys=True) + "\n")
        self.events[action] = self.events.get(action, 0) + 1

    def start(self, side, boot):
        self.generation[side] += 1
        plan, image = self.images[side]
        guest = Guest(side, boot, plan, image, self.directory, self.generation[side])
        self.guests[side] = guest
        self.selector.register(guest.process.stdout, selectors.EVENT_READ, guest)
        self.log("start_guest", "host", side, generation=guest.generation, boot=boot)
        self.wait(lambda: guest.ready, f"{side} start marker", seconds=25)
        self.inject(side, Frame(BOOT, boot, 0, 0))
        stat = self.stats(side)
        check(stat[0].src_boot == boot, f"{side} did not use specified boot ID")
        return stat[1]

    def stop(self, side):
        if side in self.guests:
            guest = self.guests.pop(side)
            self.selector.unregister(guest.process.stdout)
            self.log("stop_guest", "host", side, generation=guest.generation)
            guest.close()

    def close(self):
        try:
            for side in tuple(self.guests):
                self.stop(side)
        finally:
            self.selector.close()
            self.wire_log.close()

    def enqueue(self, side, wire, source, action, frame, fragment=False):
        guest = self.guests.get(side)
        if guest is None or not guest.ready:
            self.log("drop_no_peer", source, side, wire, frame, attempted_action=action)
            return
        # A prefix delimiter separates framed traffic from diagnostic console
        # noise, and the trailing delimiter is part of the original frame.
        guest.writes.append(Write(b"\0" + wire, source, action, frame, fragment))
        self.log("queue_" + action, source, side, wire, frame, fragment=fragment)
        if len(guest.writes) > 256:
            raise RuntimeError(f"write queue overflow for {side}")

    def inject(self, side, frame, action="inject"):
        self.enqueue(side, frame.encode(), "host", action, frame)

    def replay(self, side, old):
        self.enqueue(side, old.wire, "host", "replay", old.frame)

    def switch_link(self, enabled, source=None):
        affected = set(PEER) if source is None else {source}
        if enabled:
            self.blocked_sources.difference_update(affected)
        else:
            self.blocked_sources.update(affected)
            # A disconnected direction cannot deliver even its already queued
            # normal frames. Host queries remain independent; their leading
            # delimiter resynchronizes a partly delivered fragment if needed.
            for guest in self.guests.values():
                kept = deque()
                for pending in guest.writes:
                    if pending.source in affected and pending.frame.kind in NORMAL_KINDS:
                        self.dropped_by_source[pending.source] += 1
                        self.log(
                            "drop_queued_link_down",
                            pending.source,
                            guest.side,
                            pending.wire,
                            pending.frame,
                            already_delivered_bytes=pending.offset,
                        )
                    else:
                        kept.append(pending)
                guest.writes = kept
        self.log(
            "link_up" if enabled else "link_down",
            "host",
            "relay",
            affected_sources=sorted(affected),
        )

    def handle_frame(self, guest, wire):
        side = guest.side
        try:
            frame = Frame.decode(wire)
        except ValueError as error:
            # Existing product diagnostics may print on the UART. The guests
            # prefix each protocol frame with a delimiter so logs stay separate.
            try:
                text = wire[:-1].decode("utf-8")
            except UnicodeDecodeError:
                text = ""
            if text and all(c.isprintable() or c.isspace() for c in text):
                self.log("console_noise", side, "host", wire, message=text)
                return
            self.log("invalid_guest_frame", side, "host", wire, error=str(error))
            raise RuntimeError(f"invalid {side} frame {wire.hex()}: {error}") from error
        self.received.append(Received(side, frame, wire, time.monotonic()))
        self.log("guest_tx", side, "host", wire, frame)
        if frame.kind in DEBUG_KINDS:
            check(frame.kind in (STATS, COMMAND_RESULT), f"unexpected guest debug frame {frame}")
            return
        check(frame.kind in NORMAL_KINDS, f"unexpected guest frame {frame}")
        if frame.kind == HELLO:
            check(frame.dst_boot == 0 and not frame.payload, "invalid HELLO")
        else:
            check(
                len(frame.payload) == SESSION_PAYLOAD_BYTES[frame.kind],
                f"incorrect {KIND_NAMES[frame.kind]} payload length",
            )
            check(frame.session != 0, f"{KIND_NAMES[frame.kind]} has invalid zero session")
        peer = PEER[side]
        if side in self.blocked_sources:
            self.dropped_by_source[side] += 1
            self.log("drop_link_down", side, peer, wire, frame)
            return
        if frame.kind == SET and side == ESP_SIDE and frame.seq == self.crc_seq:
            self.crc_seq = None
            self.enqueue(peer, corrupt_crc(wire), side, "corrupt_crc", frame, True)
            return
        if frame.kind == RESULT and side == ARM_SIDE:
            if frame.seq == self.drop_result_seq:
                self.drop_result_seq = None
                self.log("drop_first_result", side, peer, wire, frame)
                return
            if frame.seq == self.drop_all_results_seq:
                self.log("drop_all_results", side, peer, wire, frame)
                return
        fragment = frame.kind == SET and frame.seq == self.fragment_seq
        if fragment:
            self.fragment_seq = None
        self.enqueue(peer, wire, side, "forward", frame, fragment)

    def read_guest(self, guest):
        chunk = os.read(guest.process.stdout.fileno(), 4096)
        if not chunk:
            raise RuntimeError(f"{guest.side} UART closed (exit={guest.process.poll()})")
        guest.stdout_log.write(chunk)
        guest.stdout_log.flush()
        guest.buffer.extend(chunk)
        if not guest.ready:
            at = guest.buffer.find(MARKER)
            if at < 0:
                check(len(guest.buffer) <= 128 * 1024, f"{guest.side} no boot marker")
                return
            del guest.buffer[: at + len(MARKER)]
            guest.ready = True
            self.log("ready", guest.side, "host", MARKER, generation=guest.generation)
        while (end := guest.buffer.find(0)) >= 0:
            wire = bytes(guest.buffer[: end + 1])
            del guest.buffer[: end + 1]
            if len(wire) > 1:
                self.handle_frame(guest, wire)
        check(len(guest.buffer) < 128 * 1024, f"{guest.side} output lacks delimiters")

    def pump(self, timeout):
        now = time.monotonic()
        check(now < self.deadline, f"overall QEMU test timeout during {self.stage}")
        wake = min(now + timeout, self.deadline)
        for guest in self.guests.values():
            if guest.process.poll() is not None:
                raise RuntimeError(f"{guest.side} exited with {guest.process.returncode}")
            if guest.writes:
                wake = min(wake, guest.send_at)
        for key, _ in self.selector.select(max(0.0, wake - now)):
            self.read_guest(key.data)
        now = time.monotonic()
        for guest in self.guests.values():
            if not guest.writes or guest.send_at > now:
                continue
            request = guest.writes[0]
            # A single byte per paced write protects the emulated small FIFOs,
            # and ensures frames travel as a UART stream rather than a callback.
            try:
                sent = os.write(
                    guest.process.stdin.fileno(), request.wire[request.offset : request.offset + 1]
                )
            except BlockingIOError:
                continue
            check(sent == 1, f"short UART write to {guest.side}")
            request.offset += sent
            delay = self.byte_interval
            if request.fragment and request.offset in (4, 9, 14):
                delay += 0.025
            guest.send_at = now + delay
            if request.offset == len(request.wire):
                guest.writes.popleft()
                self.log(
                    request.action,
                    request.source,
                    guest.side,
                    request.wire,
                    request.frame,
                    fragment=request.fragment,
                )

    def wait(self, predicate, reason, seconds=8):
        deadline = min(time.monotonic() + seconds, self.deadline)
        while True:
            value = predicate()
            if value:
                return value
            left = deadline - time.monotonic()
            if left <= 0:
                raise TimeoutError(f"waiting for {reason} during {self.stage}")
            self.pump(min(left, 0.020))

    def pause(self, seconds):
        end = time.monotonic() + seconds
        self.wait(lambda: time.monotonic() >= end, f"pause {seconds}s", seconds + 0.1)

    def find(self, start, side, kind, predicate=lambda _frame: True):
        return next(
            (
                r
                for r in self.received[start:]
                if r.side == side and r.frame.kind == kind and predicate(r.frame)
            ),
            None,
        )

    def expect(self, start, side, kind, predicate=lambda _frame: True, seconds=8):
        return self.wait(
            lambda: self.find(start, side, kind, predicate),
            f"{side} {KIND_NAMES[kind]}",
            seconds=seconds,
        )

    def stats(self, side):
        self.query_seq += 1
        seq = self.query_seq
        start = len(self.received)
        self.inject(side, Frame(QUERY, 0, 0, seq))
        reply = self.expect(start, side, STATS, lambda f: f.seq == seq).frame
        check(len(reply.payload) == STAT_PACKET.size, f"bad {side} STATS payload")
        check(reply.src_boot == self.guests[side].boot, f"unexpected {side} boot ID")
        stat = Stats(*STAT_PACKET.unpack(reply.payload))
        check(stat.online in (0, 1), "invalid online flag")
        return reply, stat

    def wait_online(self, side, expected):
        deadline = min(time.monotonic() + 10, self.deadline)
        while time.monotonic() < deadline:
            frame, stat = self.stats(side)
            if bool(stat.online) == expected:
                if expected:
                    check(
                        frame.dst_boot == self.guests[PEER[side]].boot,
                        f"{side} has wrong peer boot",
                    )
                return stat
            self.pause(0.08)
        raise TimeoutError(f"{side} did not become online={expected}")

    def confirmed_session(self, start, hello_from=None):
        """Observe the HELLO / ACK / PING / SAMPLE handshake on both real UARTs."""
        self.wait_online(ARM_SIDE, True)
        self.wait_online(ESP_SIDE, True)
        panel_boot = self.guests[ARM_SIDE].boot
        gateway_boot = self.guests[ESP_SIDE].boot

        def confirmed():
            for item in self.received[start:]:
                ack = item.frame
                if (
                    item.side != ARM_SIDE
                    or ack.kind != HELLO_ACK
                    or ack.src_boot != panel_boot
                    or ack.dst_boot != gateway_boot
                ):
                    continue
                # A healthy TX wire can deliver HELLO while the return wire
                # is still cut. Require the ACK, PING and sample after repair.
                hello = self.find(
                    start if hello_from is None else hello_from,
                    ESP_SIDE,
                    HELLO,
                    lambda f, ack=ack: f.seq == ack.seq and f.src_boot == gateway_boot,
                )
                ping = self.find(
                    start,
                    ESP_SIDE,
                    PING,
                    lambda f, ack=ack: (
                        f.seq == ack.seq
                        and f.session == ack.session
                        and f.src_boot == gateway_boot
                        and f.dst_boot == panel_boot
                    ),
                )
                sample = self.find(
                    start,
                    ARM_SIDE,
                    SAMPLE,
                    lambda f, ack=ack: (
                        f.seq == ack.seq
                        and f.session == ack.session
                        and f.src_boot == panel_boot
                        and f.dst_boot == gateway_boot
                    ),
                )
                if hello and ping and sample and hello.at <= item.at <= ping.at <= sample.at:
                    return ack.session
            return None

        return self.wait(confirmed, "complete four-frame HELLO handshake")

    def sample(self, start=0, brightness=None):
        def matches(frame):
            return (
                frame.src_boot == self.guests[ARM_SIDE].boot
                and frame.dst_boot == self.guests[ESP_SIDE].boot
                and len(frame.payload) == SAMPLE_PACKET.size + 4
                and (brightness is None or frame.payload[0] == brightness)
            )

        r = self.expect(start, ARM_SIDE, SAMPLE, matches)
        (
            value,
            light,
            watchdog,
            tasks,
            tick,
            heap_used,
            heap_total,
            mcu_temp,
            motion_temp,
            ax,
            ay,
            az,
            gx,
            gy,
            gz,
            mode,
            lights,
            buzzer,
            knob,
        ) = SAMPLE_PACKET.unpack_from(r.frame.payload)
        plan = self.images[ARM_SIDE][0]
        check(
            value <= 100 and watchdog == 1 and tasks == plan.task_slots_needed,
            f"invalid panel/watchdog/scheduler sample {r.frame.payload.hex()}",
        )
        check(
            heap_total == plan.heap_bytes and 0 < heap_used < heap_total,
            f"invalid panel heap sample {heap_used}/{heap_total}",
        )
        # The real guest reads the QEMU board's ADC and simulated MPU6050.
        # Their fixed fixtures resolve to these integer physical units.
        check(
            (light, mcu_temp, motion_temp) == (71, 3013, 3753),
            f"unexpected ADC and temperature samples {(light, mcu_temp, motion_temp)}",
        )
        check(
            (ax, ay, az, gx, gy, gz) == (500, -250, 1000, 10000, -5000, 2500),
            f"incorrect motion sample {(ax, ay, az, gx, gy, gz)}",
        )
        check(
            mode <= 4 and buzzer == 0 and knob == 0,
            f"invalid peripheral sample {(mode, lights, buzzer, knob)}",
        )
        return {
            "brightness": value,
            "light_pct": light,
            "watchdog": watchdog,
            "tasks": tasks,
            "tick": tick,
            "seq": r.frame.seq,
            "session": r.frame.session,
            "heap_used": heap_used,
            "heap_total": heap_total,
            "mcu_temp_centi_c": mcu_temp,
            "motion_temp_centi_c": motion_temp,
            "accel_mg": [ax, ay, az],
            "gyro_mdps": [gx, gy, gz],
            "mode": mode,
            "lights": lights,
            "buzzer": buzzer,
            "knob": knob,
        }

    def next_command(self):
        self.command_seq += 1
        return self.command_seq

    def command(self, seq, brightness):
        start = len(self.received)
        gateway_boot = self.guests[ESP_SIDE].boot
        started = time.monotonic()
        attempt = {
            "command_id": f"{gateway_boot:08x}:{seq:04x}",
            "gateway_boot": gateway_boot,
            "seq": seq,
            "requested": brightness,
            "case": self.stage,
            "final_status": "NO_RESULT",
        }
        self.commands.append(attempt)
        self.inject(ESP_SIDE, Frame(COMMAND, 0, 0, seq, bytes((brightness,))))
        completion = self.expect(start, ESP_SIDE, COMMAND_RESULT, lambda f: f.seq == seq)
        reply = completion.frame
        check(len(reply.payload) == 2, "invalid command-result payload")
        check(reply.src_boot == gateway_boot, "wrong command-result boot")
        code, reported = reply.payload
        check(code < len(RESULT_NAMES), f"unknown command result code {code}")
        attempt.update(
            final_status=RESULT_NAMES[code],
            result_code=code,
            reported_brightness=None if reported == 255 else reported,
            host_observed_ms=round((completion.at - started) * 1000),
        )
        first_set = self.find(start, ESP_SIDE, SET, lambda f: f.seq == seq)
        if first_set is not None:
            attempt["host_set_to_completion_ms"] = round((completion.at - first_set.at) * 1000)
        return start, tuple(reply.payload)

    def traffic_summary(self):
        # Count every emitted protocol frame once, including frames discarded
        # by fault injection. Forwarding is another observation of that frame.
        groups = defaultdict(Counter)
        kinds = defaultdict(Counter)
        set_counts = Counter()
        for item in self.received:
            frame = item.frame
            if frame.kind not in NORMAL_KINDS:
                continue
            key = item.side, frame.src_boot
            groups[key]["tx_frames"] += 1
            # Guest send() writes a leading delimiter plus COBS and trailing
            # delimiter. Exclude unrelated console bytes and test/debug frames.
            groups[key]["tx_wire_bytes"] += len(item.wire) + 1
            kinds[key][KIND_NAMES[frame.kind]] += 1
            if item.side == ESP_SIDE and frame.kind == SET:
                set_counts[(frame.src_boot, frame.seq)] += 1
        boots = [
            dict(side=side, boot=boot, **counts, by_kind=dict(kinds[(side, boot)]))
            for (side, boot), counts in sorted(groups.items())
        ]
        commands = [
            dict(attempt, set_frames=set_counts[(attempt["gateway_boot"], attempt["seq"])])
            for attempt in self.commands
        ]
        return {
            "counting": "guest_tx protocol frames once, including dropped transmissions; wire bytes include both delimiters",
            "timing": "host-observed elapsed QEMU relay time including byte pacing, not physical UART round-trip latency",
            "boots": boots,
            "commands": commands,
        }

    def matching(self, start, side, kind, seq):
        return [
            r
            for r in self.received[start:]
            if r.side == side and r.frame.kind == kind and r.frame.seq == seq
        ]

    def check_set(self, start, seq, brightness, desired_copies=None):
        frames = self.matching(start, ESP_SIDE, SET, seq)
        check(frames, f"ESP8266 did not send SET {seq}")
        if desired_copies is not None:
            check(
                len(frames) == desired_copies,
                f"SET {seq}: expected {desired_copies}, got {len(frames)}",
            )
        for item in frames:
            frame = item.frame
            check(
                frame.src_boot == self.guests[ESP_SIDE].boot
                and frame.dst_boot == self.guests[ARM_SIDE].boot
                and len(frame.payload) == SESSION_PAYLOAD_BYTES[SET]
                and frame.payload[0] == brightness
                and frame.session > 0,
                f"invalid SET {frame}",
            )
        return frames

    def passed(self, **details):
        self.cases.append(dict(case=self.stage, **details))
        print(f"[panel-link-qemu] PASS {self.stage}", flush=True)


def exercise_link_loss(relay, source, current_brightness, recovered_brightness, stale_set=None):
    before_sample = relay.sample(len(relay.received), current_brightness)
    before_applied = relay.stats(ARM_SIDE)[1].applied_count
    drop_start = relay.dropped_by_source.copy()
    fault_at = len(relay.received)
    relay.switch_link(False, source)
    gateway_offline = relay.wait_online(ESP_SIDE, False)
    panel_offline = relay.wait_online(ARM_SIDE, False)
    check(relay.stats(ESP_SIDE)[1].online == 0, "gateway did not remain offline")
    seq = relay.next_command()
    start, reply = relay.command(seq, 80)
    check(reply[0] == 3, "offline command did not report unavailable")
    relay.pause(0.45)
    check(not relay.matching(start, ESP_SIDE, SET, seq), "gateway sent offline control")
    check(
        relay.stats(ARM_SIDE)[1].applied_count == before_applied, "panel changed during link loss"
    )
    dropped = {side: relay.dropped_by_source[side] - drop_start[side] for side in PEER}
    # Panel TX is response-driven. If both wires are cut there may be no
    # outstanding request, hence no panel response to drop.
    if source is None:
        check(dropped[ESP_SIDE] > 0, f"bidirectional cut lost no probes {dropped}")
    else:
        check(
            dropped[source] > 0 and dropped[PEER[source]] == 0,
            f"incorrect directional fault injection {dropped}",
        )
    reconnect_at = len(relay.received)
    relay.switch_link(True, source)
    session = relay.confirmed_session(reconnect_at, hello_from=fault_at)
    check(session != before_sample["session"], "reconnection reused a previous session ID")
    relay.sample(len(relay.received), current_brightness)

    details = {
        "dropped_by_source": dropped,
        "gateway_offline_tick": gateway_offline.tick,
        "panel_offline_tick": panel_offline.tick,
        "previous_session": before_sample["session"],
        "recovered_session": session,
    }
    if stale_set is not None:
        old = stale_set.frame
        check(
            old.src_boot == relay.guests[ESP_SIDE].boot
            and old.dst_boot == relay.guests[ARM_SIDE].boot
            and old.session == before_sample["session"]
            and old.payload[0] != current_brightness,
            "stale test needs old session, matching boots and different brightness",
        )
        before_stale = relay.stats(ARM_SIDE)[1]
        relay.replay(ARM_SIDE, stale_set)
        relay.pause(0.20)
        after_stale = relay.stats(ARM_SIDE)[1]
        check(
            after_stale.stale_count == before_stale.stale_count + 1,
            "same-boot stale-session command was not rejected",
        )
        check(
            after_stale.applied_count == before_stale.applied_count,
            "same-boot stale-session command was applied",
        )
        relay.sample(len(relay.received), current_brightness)
        details["old_session_replay_rejected"] = True

    recovered_seq = relay.next_command()
    recovered_start, reply = relay.command(recovered_seq, recovered_brightness)
    check(reply == (0, recovered_brightness), "control did not recover after reconnection")
    frame = relay.check_set(recovered_start, recovered_seq, recovered_brightness)[0]
    check(frame.frame.session == session, "recovered command used wrong session")
    relay.sample(len(relay.received), recovered_brightness)
    check(not relay.matching(start, ESP_SIDE, SET, seq), "offline command was replayed on recovery")
    check(
        relay.stats(ARM_SIDE)[1].applied_count == before_applied + 1,
        "panel applied incorrect number of commands on recovery",
    )
    relay.passed(result=list(reply), **details)
    return frame


def exercise(relay):
    # A single programming cable means the operator must also be able to
    # start the panel by itself, then power down before programming the node.
    relay.stage = "panel_only_cold_boot"
    panel = relay.start(ARM_SIDE, BOOT_IDS[ARM_SIDE] - 1)
    check(not panel.online, "standalone panel reported a peer")
    relay.pause(0.65)
    later = relay.stats(ARM_SIDE)[1]
    check(
        not later.online and later.tick > panel.tick and later.applied_count == 0,
        "standalone panel stalled or acted without a gateway",
    )
    relay.stop(ARM_SIDE)
    relay.passed(first_tick=panel.tick, later_tick=later.tick)

    relay.stage = "single_endpoint_then_handshake"
    initial_esp = relay.start(ESP_SIDE, BOOT_IDS[ESP_SIDE])
    check(not initial_esp.online, "gateway online without panel")
    relay.expect(0, ESP_SIDE, HELLO)
    seq = relay.next_command()
    offline_seq = seq
    offline_start, reply = relay.command(offline_seq, 44)
    check(
        reply[0] == 3 and not relay.matching(offline_start, ESP_SIDE, SET, offline_seq),
        "gateway did not reject offline command",
    )
    begin = len(relay.received)
    relay.start(ARM_SIDE, BOOT_IDS[ARM_SIDE])
    session = relay.confirmed_session(begin)
    first = relay.sample(len(relay.received))
    esp_before = relay.stats(ESP_SIDE)[1]
    next_at = len(relay.received)
    second = relay.sample(next_at)
    esp_after = relay.stats(ESP_SIDE)[1]
    relay.expect(begin, ESP_SIDE, PING)
    check(
        second["tick"] != first["tick"] and esp_after.rx_samples > esp_before.rx_samples,
        "samples were not consumed by gateway or panel tick stalled",
    )
    check(
        not relay.matching(offline_start, ESP_SIDE, SET, offline_seq),
        "offline request was executed on reconnection",
    )
    check(first["session"] == second["session"] == session, "sample session changed")
    relay.passed(session=session, first=first, second=second, rx_samples=esp_after.rx_samples)

    relay.stage = "fragmented_command"
    before = relay.stats(ARM_SIDE)[1]
    seq = relay.next_command()
    relay.fragment_seq = seq
    start, reply = relay.command(seq, 42)
    check(reply == (0, 42), f"wrong fragmented command result {reply}")
    relay.check_set(start, seq, 42)
    relay.expect(start, ARM_SIDE, RESULT, lambda f: f.seq == seq and f.payload[:2] == b"\0\x2a")
    observed = relay.sample(len(relay.received), 42)
    after = relay.stats(ARM_SIDE)[1]
    check(after.applied_count == before.applied_count + 1, "fragmented command applied incorrectly")
    check(relay.fragment_seq is None, "fragmentation was not injected")
    relay.passed(applied=after.applied_count, sample=observed)

    relay.stage = "crc_rejection_and_retry"
    panel_before = relay.stats(ARM_SIDE)[1]
    gateway_before = relay.stats(ESP_SIDE)[1]
    seq = relay.next_command()
    relay.crc_seq = seq
    start, reply = relay.command(seq, 61)
    check(reply == (0, 61), f"wrong command result after CRC fault {reply}")
    sets = relay.check_set(start, seq, 61, desired_copies=2)
    check(sets[0].wire == sets[1].wire, "CRC retry changed command frame")
    relay.sample(len(relay.received), 61)
    panel_after = relay.stats(ARM_SIDE)[1]
    gateway_after = relay.stats(ESP_SIDE)[1]
    check(panel_after.crc_errors == panel_before.crc_errors + 1, "panel did not count CRC failure")
    check(
        panel_after.applied_count == panel_before.applied_count + 1,
        "CRC fault executed bad command",
    )
    check(gateway_after.retries == gateway_before.retries + 1, "retry count after CRC fault")
    check(
        relay.crc_seq is None and relay.events.get("corrupt_crc") == 1,
        "CRC fault did not traverse UART",
    )
    relay.passed(panel=asdict(panel_after), gateway=asdict(gateway_after))

    relay.stage = "lost_result_deduplicated"
    panel_before = relay.stats(ARM_SIDE)[1]
    gateway_before = relay.stats(ESP_SIDE)[1]
    seq = relay.next_command()
    relay.drop_result_seq = seq
    start, reply = relay.command(seq, 73)
    check(reply == (0, 73), f"wrong result after lost ACK {reply}")
    previous_session_set = relay.check_set(start, seq, 73, desired_copies=2)[0]
    results = relay.matching(start, ARM_SIDE, RESULT, seq)
    check(
        len(results) == 2
        and results[0].frame.payload == results[1].frame.payload
        and results[0].frame.payload[:2] == b"\0I",
        "panel did not repeat cached result",
    )
    panel_after = relay.stats(ARM_SIDE)[1]
    gateway_after = relay.stats(ESP_SIDE)[1]
    check(
        panel_after.applied_count == panel_before.applied_count + 1, "duplicate changed panel twice"
    )
    check(
        panel_after.duplicate_cmd_count == panel_before.duplicate_cmd_count + 1,
        "duplicate was not recognized",
    )
    check(gateway_after.retries == gateway_before.retries + 1, "gateway retry count after loss")
    check(
        relay.drop_result_seq is None and relay.events.get("drop_first_result") == 1,
        "first RESULT was not dropped",
    )
    relay.passed(panel=asdict(panel_after), gateway=asdict(gateway_after))

    relay.stage = "invalid_brightness"
    before = relay.stats(ARM_SIDE)[1]
    seq = relay.next_command()
    start, reply = relay.command(seq, 101)
    check(reply[0] == 1, f"invalid brightness accepted: {reply}")
    relay.check_set(start, seq, 101, desired_copies=1)
    result = relay.expect(start, ARM_SIDE, RESULT, lambda f: f.seq == seq)
    check(
        result.frame.payload[:2] == bytes((1, 73)),
        "panel rejection did not return current brightness",
    )
    relay.sample(len(relay.received), 73)
    after = relay.stats(ARM_SIDE)[1]
    check(after.applied_count == before.applied_count, "invalid value mutated panel")
    relay.passed(result=list(reply), applied=after.applied_count)

    relay.stage = "retry_exhaustion"
    panel_before = relay.stats(ARM_SIDE)[1]
    gateway_before = relay.stats(ESP_SIDE)[1]
    seq = relay.next_command()
    relay.drop_all_results_seq = seq
    start, reply = relay.command(seq, 57)
    relay.drop_all_results_seq = None
    check(reply[0] == 4, f"missing results were not reported as timeout: {reply}")
    relay.check_set(start, seq, 57, desired_copies=3)
    check(
        len(relay.matching(start, ARM_SIDE, RESULT, seq)) == 3,
        "panel did not return a result for each retry",
    )
    panel_after = relay.stats(ARM_SIDE)[1]
    gateway_after = relay.stats(ESP_SIDE)[1]
    check(
        panel_after.applied_count == panel_before.applied_count + 1
        and panel_after.duplicate_cmd_count == panel_before.duplicate_cmd_count + 2,
        "timeout retries caused duplicate side effects",
    )
    check(
        gateway_after.retries == gateway_before.retries + 2
        and relay.events.get("drop_all_results") == 3,
        "unexpected retry budget",
    )
    relay.sample(len(relay.received), 57)
    relay.passed(panel=asdict(panel_after), gateway=asdict(gateway_after))

    relay.stage = "link_loss_and_recovery"
    exercise_link_loss(relay, None, 57, 68, stale_set=previous_session_set)

    relay.stage = "gateway_to_panel_loss"
    exercise_link_loss(relay, ESP_SIDE, 68, 69)

    relay.stage = "panel_to_gateway_loss"
    old_arm_target = exercise_link_loss(relay, ARM_SIDE, 69, 70)

    relay.stage = "panel_restart_and_stale_destination"
    relay.stop(ARM_SIDE)
    relay.wait_online(ESP_SIDE, False)
    new_arm_boot = BOOT_IDS[ARM_SIDE] + 1
    reconnect_at = len(relay.received)
    relay.start(ARM_SIDE, new_arm_boot)
    relay.confirmed_session(reconnect_at)
    baseline = relay.sample(len(relay.received))
    panel_before = relay.stats(ARM_SIDE)[1]
    relay.replay(ARM_SIDE, old_arm_target)
    relay.pause(0.20)
    panel_after = relay.stats(ARM_SIDE)[1]
    check(
        panel_after.stale_count > panel_before.stale_count,
        "old panel destination boot not rejected",
    )
    check(
        panel_after.applied_count == panel_before.applied_count,
        "replayed frame changed restarted panel",
    )
    relay.sample(len(relay.received), baseline["brightness"])
    seq = relay.next_command()
    start, reply = relay.command(seq, 31)
    check(reply == (0, 31), "new panel session not usable")
    old_gateway_source = relay.check_set(start, seq, 31)[0]
    relay.sample(len(relay.received), 31)
    seq = relay.next_command()
    start, reply = relay.command(seq, 36)
    check(reply == (0, 36), "second command in restarted panel session failed")
    relay.check_set(start, seq, 36, desired_copies=1)
    relay.sample(len(relay.received), 36)
    relay.passed(new_boot=new_arm_boot, stale=panel_after.stale_count)

    relay.stage = "gateway_restart_and_stale_source"
    relay.stop(ESP_SIDE)
    relay.wait_online(ARM_SIDE, False)
    new_esp_boot = BOOT_IDS[ESP_SIDE] + 1
    reconnect_at = len(relay.received)
    relay.start(ESP_SIDE, new_esp_boot)
    relay.confirmed_session(reconnect_at)
    panel_before = relay.stats(ARM_SIDE)[1]
    relay.replay(ARM_SIDE, old_gateway_source)
    relay.pause(0.20)
    panel_after = relay.stats(ARM_SIDE)[1]
    check(
        panel_after.stale_count > panel_before.stale_count, "old gateway source boot not rejected"
    )
    check(panel_after.applied_count == panel_before.applied_count, "stale gateway frame applied")
    relay.sample(len(relay.received), 36)
    # Command IDs belong to a boot session, so the new gateway can reuse ID 1.
    relay.command_seq = 0
    seq = relay.next_command()
    start, reply = relay.command(seq, 84)
    check(reply == (0, 84), "new gateway session not usable")
    relay.check_set(start, seq, 84, desired_copies=1)
    first = relay.sample(len(relay.received), 84)
    gateway_before = relay.stats(ESP_SIDE)[1]
    second = relay.sample(len(relay.received), 84)
    panel_final = relay.stats(ARM_SIDE)[1]
    gateway_final = relay.stats(ESP_SIDE)[1]
    check(
        first["tick"] != second["tick"] and gateway_final.rx_samples > gateway_before.rx_samples,
        "monitoring did not resume after gateway reboot",
    )
    relay.passed(
        new_boot=new_esp_boot,
        stale=panel_after.stale_count,
        sample=second,
        panel=asdict(panel_final),
        gateway=asdict(gateway_final),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--reuse", action="store_true", help="verify and reuse existing QEMU builds"
    )
    parser.add_argument(
        "--timeout", type=float, default=120, help="overall QEMU run deadline in seconds"
    )
    parser.add_argument(
        "--byte-interval",
        type=float,
        default=0.002,
        help="seconds between UART input bytes (default 0.002)",
    )
    args = parser.parse_args()
    if args.timeout <= 0 or args.byte_interval <= 0:
        parser.error("timeout and byte interval must be positive")
    codec_self_check()
    directory = OUTPUT.parent / "panel-link-qemu"
    directory.mkdir(parents=True, exist_ok=True)
    report = directory / "results.json"
    summary = {"status": "FAIL", "scope": "two actual QEMU guests, no physical hardware"}
    relay = None
    try:
        images = {}
        for side in (ARM_SIDE, ESP_SIDE):
            plan = link_plan(side)
            image = (
                OUTPUT / plan.board / plan.profile / "qemu" / plan.boot / startup_file(plan)
                if args.reuse
                else build(plan)
            )
            verify(plan, image)
            images[side] = plan, image
        summary["images"] = {side: str(image) for side, (_, image) in images.items()}
        relay = Relay(images, directory, args.timeout, args.byte_interval)
        exercise(relay)
        summary["status"] = "PASS"
    except BaseException as error:
        summary["error"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        try:
            if relay is not None:
                summary.update(
                    cases=relay.cases,
                    stage=relay.stage,
                    elapsed_seconds=round(time.monotonic() - relay.started, 3),
                    wire_events=relay.events,
                    protocol_traffic=relay.traffic_summary(),
                )
                relay.close()
        finally:
            report.write_text(json.dumps(summary, indent=2) + "\n")
            print(f"[panel-link-qemu] {summary['status']} {report}", flush=True)


if __name__ == "__main__":
    main()
