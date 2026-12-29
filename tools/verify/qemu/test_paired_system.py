#!/usr/bin/env python3
"""End-to-end system regression. Uses two QEMUs, real TCP, MQTT and SQLite.

It never opens a physical port or writes a hardware image. See also the
lower-level, protocol-only fault matrix in test_panel_link_qemu.py.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import time
from collections import Counter
from datetime import datetime
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.verify.qemu.paired_qemu import EVIDENCE, System, prepare
from tools.verify.qemu.panel_wire import ARM_SIDE, ESP_SIDE, RESULT, SET, check


def applied_count(system):
    output = system.shell("link status")
    return int(re.search(r"\bapplied=(\d+)", output)[1])


def at_brightness(system, target):
    return system.wait(
        lambda: system.api("panel"),
        lambda s: s["online"] and s["sample"]["brightness"] == target,
    )


def remote(system, value, outcome="APPLIED", *, attempts=1):
    before = applied_count(system)
    offset = len(system.link.records)
    issued = system.api("panel/brightness", {"value": value}, expected=202)
    cid = issued["commandId"]
    check(issued["status"] == "PENDING", "downlink did not start pending")

    def finished(state):
        c = state["lastCommand"]
        return c and c["commandId"] == cid and c["status"] not in ("PENDING", "SENT")

    answer = system.wait(lambda: system.api("panel"), finished)["lastCommand"]
    check(answer["status"] == outcome, f"unexpected terminal status {answer}")
    check(
        answer["actualValue"] == (value if outcome == "APPLIED" else None),
        "unverified result was treated as applied",
    )
    state = at_brightness(system, value)
    check(applied_count(system) == before + 1, "one command must execute exactly once")
    check(
        f"brightness={value} " in system.shell("io"),
        "panel shell disagrees with readback",
    )
    rows = system.link.records[offset:]
    sets = [r for r in rows if r["kind_number"] == SET]
    check(len(sets) == attempts, f"expected {attempts} SETs, saw {len(sets)}")
    check(
        all(
            r["seq"] == answer["seq"]
            and r["session"] == state["session"]
            and int(r["payload"][:2], 16) == value
            for r in sets
        ),
        "command/sequence mismatch",
    )
    results = [r for r in rows if r["kind_number"] == RESULT]
    check(
        len(results) == len([r for r in sets if not r.get("fault")]),
        "unexpected number of replies",
    )
    check(
        all(r["payload"].startswith(f"00{value:02x}") for r in results),
        "panel reply bytes differ",
    )
    return {
        "commandId": cid,
        "seq": answer["seq"],
        "requested": value,
        "outcome": outcome,
        "sets": len(sets),
        "replies": len(results),
        "applied": 1,
        "readback": value,
    }


def local(node, value):
    issued = node.request("/api/panel/brightness", {"value": value}, expected=202)
    cid = issued["commandId"]
    deadline = time.monotonic() + 10
    while True:
        result = node.request("/api/panel/commands/" + cid)
        if result["status"] not in ("PENDING", "SENT"):
            break
        check(time.monotonic() < deadline, "local command not completed")
        time.sleep(0.1)
    check(
        result["source"] == "web"
        and result["status"] == "APPLIED"
        and result["actualValue"] == value,
        f"incorrect local result {result}",
    )
    return cid


def check_telemetry(r):
    r.case("measurements_to_mqtt_sqlite")
    # The UART can be ready before the first MPU6050 acquisition. Missing
    # axes stay null throughout this interval, never a synthetic zero.
    state = r.wait(
        lambda: r.api("panel"),
        lambda x: (
            x["online"]
            and (r.factory_qemu is not None or x["sample"]["accelMg"] is not None)
        ),
    )
    s = state["sample"]
    check(state["online"] and not state["stale"], "paired device stale")
    exact = {
        "lightPct": 71,
        "tasks": 8,
        "watchdog": True,
        "heapTotal": r.images[ARM_SIDE][0].heap_bytes,
        "mcuCentiC": 3013,
        "mpuCentiC": 3753,
        "accelMg": [500, -250, 1000],
        "gyroMdps": [10000, -5000, 2500],
    }
    if r.factory_qemu:
        # No TFT worker, ADC or MPU6050 on the memory-sized F100 model.
        exact.update(
            tasks=7,
            lightPct=None,
            mcuCentiC=None,
            mpuCentiC=None,
            accelMg=None,
            gyroMdps=None,
        )
    check(
        all(s[k] == v for k, v in exact.items()),
        f"unexpected emulated sensor snapshot: {s}",
    )
    panel = r.node.request("/api/panel")
    check(
        all(panel["sample"][k] == v for k, v in exact.items()),
        "local and remote sensor data disagree",
    )
    history = r.wait(
        lambda: r.api("panel/history?limit=4"), lambda h: len(h["items"]) >= 2
    )
    check(
        datetime.fromisoformat(history["items"][0]["sampledAt"])
        >= datetime.fromisoformat(history["items"][1]["sampledAt"]),
        "history not ordered by acquisition time",
    )
    link = r.wait(
        lambda: r.api("link"), lambda d: d["metrics"] and d["metrics"]["panel"]
    )
    check(link["metrics"]["panel"]["rxFrames"] > 0, "missing peer metrics")
    minutes = r.api("panel/history/minute?limit=60")["items"]
    light = [m["lightPct"] for m in minutes if m["sampleCount"]]
    if r.factory_qemu:
        check(light and all(x is None for x in light), "absent sensor was aggregated")
    else:
        check(any(x and x["avg"] == 71 for x in light), "missing light measurement")
    check("expired=false" in r.shell("sys"), "watchdog expired")
    r.passed(sample=s, metrics=link["metrics"], minuteRows=len(minutes))

    if r.factory_qemu:
        r.case("factory_boot_and_usart3")
        check("TFT offline" in r.shell("board lcd"), "unexpected TFT on F100")
        check("active=A" in r.shell("boot"), "loader did not confirm slot A")
        check("panel_link" in r.shell("ps"), "missing link task")
        check("clients=6" in r.shell("sys"), "unexpected watchdog client count")
        r.passed(panelBoot=r.panel_boot, tft=False)
        return

    r.case("tft_framebuffer_from_guest")
    r.shell("board lcd monitor")
    overview = r.capture("overview", "overview")
    online = r.capture("communication", "online")
    check(
        (r.directory / overview).read_bytes() != (r.directory / online).read_bytes(),
        "different pages produced identical pixels",
    )
    r.passed(screenshots=[overview, online])


def check_commands(r):
    r.case("protected_endpoints_and_range")
    offset = len(r.link.records)
    r.api("panel/brightness", {"value": 15}, csrf=False, expected=403)
    r.api("panel/brightness", {"value": 101}, expected=400)
    for bad in ("-1", "101", "5.9"):
        r.node.request("/api/panel/brightness", {"value": bad}, expected=400)
    check(
        not any(f["kind_number"] == SET for f in r.link.records[offset:]),
        "rejected input reached UART",
    )
    r.passed()

    r.case("server_uart_and_result")
    first = remote(r, 57)
    cid = first["commandId"]
    logs = r.wait(
        lambda: r.api("link/events?commandId=" + cid),
        lambda data: {"server", "panel", "gateway"}.issubset(
            {x["source"] for x in data["items"]}
        ),
    )
    check(
        all(x["commandId"] == cid for x in logs["items"]),
        "command filter leaked other records",
    )
    trace = r.node.request("/api/link/events/command/" + cid)
    check(
        trace["items"] and all(e["commandId"] == cid for e in trace["items"]),
        "local UART command trace is not scoped",
    )
    r.passed(**first, trace=logs["items"], screenshot=r.capture("lights", "lights"))

    r.case("web_to_uart_and_server_readback")
    cid = local(r.node, 42)
    at_brightness(r, 42)
    check("brightness=42 " in r.shell("io"), "wrong physical owner")
    r.wait(
        lambda: r.api("link/events?commandId=" + cid),
        lambda data: any(x["kind"] == "RESULT" for x in data["items"]),
    )
    first_page = r.node.request("/api/link/events")
    cursor = first_page["nextBefore"]
    check(cursor is not None, "insufficient local event history")
    second_page = r.node.request(f"/api/link/events/{cursor}")
    check(
        all(x["eventId"] < cursor for x in second_page["items"]), "invalid cursor page"
    )
    r.passed(commandId=cid, readback=42, events=first_page["items"])

    r.case("panel_to_both_consoles")
    check("brightness=31 " in r.shell("io brightness 31"), "local action not applied")
    at_brightness(r, 31)
    check(
        r.node.request("/api/panel")["sample"]["brightness"] == 31,
        "gateway stale after panel edit",
    )
    r.passed(readback=31)


def faults(r):
    r.case("bad_crc")
    r.link.corrupt_set = True
    reply = remote(r, 63, attempts=2)
    m = r.wait(
        lambda: r.api("link"),
        lambda d: d["metrics"]["panel"] and d["metrics"]["panel"]["crcErrors"] >= 1,
    )
    r.passed(**reply, crcErrors=m["metrics"]["panel"]["crcErrors"])

    r.case("lost_first_result")
    r.link.drop_results = 1
    reply = remote(r, 87, attempts=2)
    m = r.wait(
        lambda: r.api("link"),
        lambda d: d["metrics"]["panel"] and d["metrics"]["panel"]["duplicates"] >= 1,
    )
    r.passed(**reply, duplicates=m["metrics"]["panel"]["duplicates"])

    r.case("lost_all_results")
    r.link.drop_results = 3
    reply = remote(r, 38, "UNKNOWN", attempts=3)
    check(
        r.api("panel")["lastCommand"]["status"] == "UNKNOWN",
        "sample forged a command ACK",
    )
    r.passed(**reply)

    for side, blocked in (
        ("both", {ARM_SIDE, ESP_SIDE}),
        ("gateway_tx", {ESP_SIDE}),
        ("panel_tx", {ARM_SIDE}),
    ):
        r.case("uart_loss_" + side)
        session = r.api("panel")["session"]
        r.link.cut = blocked
        state = r.wait(
            lambda: r.api("panel"), lambda s: not s["online"] and s["stale"], 20
        )
        check(state["gatewayOnline"], "UART lost must not imply gateway disconnected")
        r.wait(lambda: r.shell("link status"), lambda s: "uart=offline" in s)
        if side == "both":
            r.capture("communication", "offline")
        offset = len(r.link.records)
        r.api("panel/brightness", {"value": 91}, expected=409)
        r.node.request("/api/panel/brightness", {"value": 91}, expected=503)
        r.shell("io brightness 45")
        check("brightness=45 " in r.shell("io"), "offline local control failed")
        r.link.cut = set()
        restored = at_brightness(r, 45)
        check(restored["session"] > session, "session not renewed")
        check(
            not any(e["kind_number"] == SET for e in r.link.records[offset:]),
            "offline control replayed",
        )
        r.passed(prior=session, renewed=restored["session"], offlineWriteBlocked=True)

    r.case("post_outage_control")
    r.passed(**remote(r, 64), screenshot=r.capture("communication", "recovered"))


def verify_replay(r, before, previous, online, *, expected=None):
    """Look for actual recovered measurements and a drained storage cursor."""
    check(
        all(before[k] == online[k] for k in ("panelBoot", "gatewayBoot", "session")),
        "a network failure reset one of the boards or the UART",
    )
    metrics = r.history_ready(after=previous)
    data = r.api("panel/history?limit=240")["items"]
    sample_times = [datetime.fromisoformat(p["sampledAt"]) for p in data]
    check(
        sample_times == sorted(sample_times, reverse=True),
        "history not in sample order",
    )
    recovered = [
        p
        for p in data
        if p["backfilled"]
        and p["session"] == before["session"]
        and before["sample"]["tickMs"]
        < p["sample"]["tickMs"]
        < online["sample"]["tickMs"]
    ]
    check(recovered, "no historical data in outage interval")
    check(
        len({p["sample"]["tickMs"] for p in recovered}) == len(recovered),
        "duplicate backfill",
    )
    check(
        all(p["sampledAt"] < p["receivedAt"] for p in recovered),
        "arrival used as sample time",
    )
    if expected is not None:
        check(
            any(p["sample"]["brightness"] == expected for p in recovered),
            "an offline-only panel reading was not recovered",
        )
    latest = r.api("panel")
    check(
        latest["online"] and latest["sample"]["tickMs"] >= online["sample"]["tickMs"],
        "history overwrote live data",
    )
    return {
        "recovered": len(recovered),
        "replayedTotal": metrics["historyReplayed"],
        "pending": metrics["historyPending"],
        "dropped": metrics["historyDropped"],
    }


def network_recovery(r, outage_seconds=0):
    r.case("network_loss_lost_history_reply_and_reconnect")
    previous = r.history_ready()["historyReplayed"]
    before = r.api("panel")
    offset = len(r.link.records)
    started = time.monotonic()
    r.set_network(False)
    try:
        r.wait(
            lambda: r.shell("link status"),
            lambda s: "uart=online wifi=offline mqtt=offline" in s,
        )
        check(
            "brightness=39 " in r.shell("io brightness 39"),
            "panel local write during network outage",
        )
        stale = r.wait(
            lambda: r.api("panel"), lambda s: s["stale"] and not s["online"], 16
        )
        check(
            stale["gatewayReportAgeMs"] is None or stale["gatewayReportAgeMs"] > 3000,
            "an expired report was treated as fresh",
        )
        r.api("panel/brightness", {"value": 92}, expected=409)
        # The factory test deliberately omits the 24C02. Verify that the
        # panel exposes the failed write rather than claiming it persisted.
        expected_store = "error" if r.factory_qemu else "saved"
        r.wait(
            lambda: r.shell("io status"),
            lambda s: f"brightness_store={expected_store}" in s,
            18,
        )
        offline = r.capture("communication", "network-down")
        if outage_seconds:
            # Measure duration on the panel, as two emulators do not run
            # at wall-clock speed. Use real decoded UART samples as a clock.
            def panel_elapsed():
                for frame in reversed(r.link.records[offset:]):
                    if frame["kind"] == "SAMPLE":
                        payload = bytes.fromhex(frame["payload"])
                        return (
                            int.from_bytes(payload[4:8], "little")
                            - before["sample"]["tickMs"]
                        )
                return 0

            r.wait(
                panel_elapsed,
                lambda ms: ms >= outage_seconds * 1000,
                4 * outage_seconds + 30,
            )
            check(
                "uart=online wifi=offline mqtt=offline" in r.shell("link status"),
                "panel lost UART while gateway was offline",
            )
        # Hold an offline-only level until at least two real UART samples
        # were produced, then restore the original level before reconnecting.
        r.wait(
            lambda: r.link.records[offset:],
            lambda rows: (
                sum(
                    e["kind"] == "SAMPLE" and e["payload"].startswith("27")
                    for e in rows
                )
                >= 3
            ),
            16,
        )
        r.shell("io brightness " + str(before["sample"]["brightness"]))
        r.wait(
            lambda: r.link.records[-8:],
            lambda rows: any(
                e["kind"] == "SAMPLE"
                and e["payload"].startswith(f"{before['sample']['brightness']:02x}")
                for e in rows
            ),
            10,
        )
        r.link.drop_history = 1
    finally:
        up = time.monotonic()
        r.set_network(True)
    online = r.wait(lambda: r.api("panel"), lambda s: s["online"], 20)
    recovery_ms = round((time.monotonic() - up) * 1000)
    check(
        online["sample"]["brightness"] == before["sample"]["brightness"],
        "stale brightness surfaced as live",
    )
    stats = verify_replay(r, before, previous, online, expected=39)
    if outage_seconds:
        check(
            stats["recovered"] >= outage_seconds - 2,
            "incomplete extended history replay",
        )
    check(r.link.drop_history == 0, "history reply loss not exercised")
    check(
        not any(e["kind_number"] == SET for e in r.link.records[offset:]),
        "offline command replayed on reconnect",
    )
    state = r.node.request("/api/status")
    check(
        state["mqttConnected"] and state["wifiConnected"],
        "guest network state not restored",
    )
    r.wait(
        lambda: r.shell("link status"),
        lambda s: "uart=online wifi=online mqtt=online" in s,
    )
    events = r.wait(
        lambda: r.api("link/events?limit=100")["items"],
        lambda rows: all(
            any(
                e["source"] == "gateway"
                and e["kind"] == k
                and e["gatewayTick"] >= before["gatewayTick"]
                for e in rows
            )
            for k in ["WIFI_DOWN", "MQTT_DOWN", "WIFI_UP", "MQTT_UP"]
        ),
        15,
    )
    ticks = {
        e["kind"]: e["gatewayTick"]
        for e in events
        if e["source"] == "gateway" and e["gatewayTick"] >= before["gatewayTick"]
    }
    # Both events use the gateway's clock. In this test the loopback broker
    # never went away, so an old retry timer or dead TCP handshake must not
    # consume a whole 2.5 s handshake interval after link-up.
    reconnect_ms = (ticks["MQTT_UP"] - ticks["WIFI_UP"]) & 0xFFFFFFFF
    check(reconnect_ms < 2500, f"MQTT stalled after link-up: {reconnect_ms} ms")
    r.passed(
        **stats,
        outageHostMs=round((up - started) * 1000),
        panelGapMs=online["sample"]["tickMs"] - before["sample"]["tickMs"],
        networkUpToMqttMs=reconnect_ms,
        hostLinkUpToLiveMs=recovery_ms,
        screenshot=offline,
    )


def server_recovery(r):
    r.case("mqtt_loss_local_web_and_persistence")
    previous = r.history_ready()["historyReplayed"]
    drops_before = r.node.request("/api/link")["logDrops"]
    before = r.api("panel")
    last_id = before["lastCommand"]["commandId"]
    offline_ids = []

    def while_down(node):
        deadline = time.monotonic() + 20
        while node.request("/api/status")["mqttConnected"]:
            check(time.monotonic() < deadline, "Node did not detect broker closure")
            time.sleep(0.25)
        # More than the eight command slots, fewer than the 32 event slots.
        # An overwritten command must remain traceable in both event streams.
        for value in range(44, 53):
            deadline = time.monotonic() + 16
            while node.request("/api/panel")["busy"]:
                check(time.monotonic() < deadline, "local controls remained locked")
                time.sleep(0.15)
            offline_ids.append(local(node, value))
        node.request("/api/panel/commands/" + offline_ids[0], expected=404)
        trace = node.request("/api/link/events/command/" + offline_ids[0])
        check(
            {"SET", "RESULT"}.issubset({e["kind"] for e in trace["items"]}),
            "early offline command lost its local trace",
        )
        deadline = time.monotonic() + 8
        while node.request("/api/panel")["sample"]["brightness"] != 52:
            check(time.monotonic() < deadline, "local readback failed with broker gone")
            time.sleep(0.15)

    r.restart_server(while_down)
    restored = r.wait(
        lambda: r.api("panel"),
        lambda s: s["online"] and s["sample"]["brightness"] == 52,
        timeout=45,
    )
    check(
        restored["lastCommand"]["commandId"] == last_id,
        "Server lost history on restart",
    )
    check(
        restored["session"] == before["session"],
        "a server restart must not invalidate the UART session",
    )
    # A gateway RESULT alone cannot prove the panel's own event survived
    # the burst. Require all three records for each original command ID.
    expected = {
        (cid, source, kind)
        for cid in offline_ids
        for source, kind in [
            ("gateway", "SET"),
            ("gateway", "RESULT"),
            ("panel", "SET"),
        ]
    }
    r.wait(
        lambda: r.api("link/events?limit=100")["items"],
        lambda rows: expected.issubset(
            {(e["commandId"], e["source"], e["kind"]) for e in rows}
        ),
        25,
    )
    drops = r.node.request("/api/link")["logDrops"] - drops_before
    check(drops == 0, f"lost {drops} communication events during local control")
    stats = verify_replay(r, before, previous, restored)
    r.passed(
        localReadback=52,
        previousCommandId=last_id,
        offlineCommands=offline_ids,
        offlineTraceEvents=len(expected),
        eventDrops=drops,
        loginRestored=True,
        **stats,
    )
    r.case("post_broker_recovery_control")
    r.passed(**remote(r, 74))


def panel_recovery(r):
    """Keep the same gateway, testing normal restart and lost backup power."""
    original = r.panel_boot
    boots = (
        ("restart", original + 1, 51),
        ("reused_boot_id", original, 46),
        ("same_boot_id", original, 48),
    )
    # The factory image derives its boot ID from a fixed emulated UID and
    # absent backup registers. It cannot use a loader-injected test ID.
    for name, boot, value in boots[-1:] if r.factory_qemu else boots:
        r.case("panel_" + name)
        before = r.api("panel")
        offset = len(r.link.records)
        r.restart_panel(boot)
        after = r.wait(
            lambda: r.api("panel"),
            lambda s, boot=boot, session=before["session"]: (
                s["online"] and s["panelBoot"] == boot and s["session"] > session
            ),
            20,
        )
        check(
            after["gatewayBoot"] == before["gatewayBoot"],
            "gateway restarted unexpectedly",
        )
        # Simulate a page that was displayed before the MCU was reset, but
        # whose HTTP request arrives only after the replacement is online.
        old = {key: before[key] for key in ("gatewayBoot", "panelBoot", "session")}
        r.api("panel/brightness", {"value": 99, "expectedIdentity": old}, expected=409)
        r.node.request("/api/panel/brightness", {"value": 99, **old}, expected=409)
        check(
            r.api("panel")["lastCommand"]["commandId"]
            == before["lastCommand"]["commandId"],
            "stale page created a new command",
        )
        check(
            not any(e["kind_number"] == SET for e in r.link.records[offset:]),
            "old command replayed when the panel restarted",
        )
        r.passed(
            panelBoot=boot,
            previousSession=before["session"],
            session=after["session"],
            staleHttpBlocked=True,
            **remote(r, value),
        )
    if not r.factory_qemu:
        r.shell("board lcd monitor")
        r.capture("communication", "restarted")


def check_vision(r):
    if r.factory_qemu:
        return
    r.case("openmv_vision_tft_esp8266_and_server_stream")
    before_beeps = int(re.search(r"\bbeep_edges=(\d+)", r.shell("panel status"))[1])
    check("sim=match 1" in r.shell("vision sim match 1"), "failed to start vision sim")

    # 1. Verify STM32 active buzzer short chime triggered on face match.
    after_beeps = r.wait(
        lambda: int(re.search(r"\bbeep_edges=(\d+)", r.shell("panel status"))[1]),
        lambda edges: edges >= before_beeps + 2,
        5,
    )

    # 2. Verify ESP8266 local embedded web endpoint /api/vision receives RGB332 strips.
    local_vis = r.wait(
        lambda: r.node.request("/api/vision"),
        lambda v: v["online"] and v["status"] == "MATCH" and v["uid"] == 1 and v["b64"] is not None,
        10,
    )
    check(len(local_vis["b64"]) == 640, f"unexpected strip b64 len: {len(local_vis['b64'])}")

    # 3. Verify PC Gienah IoT Server reassembles full 80x60 RGB332 frame over MQTT.
    srv_vis = r.wait(
        lambda: r.api("panel/vision"),
        lambda v: (
            v["online"]
            and v["status"] == "MATCH"
            and v["uid"] == 1
            and v["stripMask"] == 0x3FF
            and v["frameB64"] is not None
        ),
        16,
    )
    check(len(srv_vis["frameB64"]) == 6400, "expected full 4800B RGB332 frame base64")

    # 4. Verify remote scheduling (Server -> MQTT -> ESP8266 -> UART -> STM32 -> Vision).
    cmd_reply = r.api("panel/vision", {"action": "ENROLL", "uid": 2}, expected=202)
    check(cmd_reply["ok"] and cmd_reply["uid"] == 2, f"vision enroll rejected: {cmd_reply}")
    enrolled = r.wait(
        lambda: r.api("panel/vision"),
        lambda v: v["online"] and v["uid"] == 2 and v["db"] >= 2,
        10,
    )

    # 5. Capture actual 480x320 RGB565 TFT CAM page pixels to PNG.
    tft_png = r.capture("vision", "vision-cam")
    r.shell("vision sim off")
    r.passed(
        beepEdgesDelta=after_beeps - before_beeps,
        localStrip=local_vis["strip"],
        serverStripMask=enrolled["stripMask"],
        enrolledUid=enrolled["uid"],
        tftCapture=tft_png,
    )


def run(images, options):
    dest = options.output
    dest.mkdir(parents=True, exist_ok=True)
    system = System(images, dest, factory_qemu=options.stm32_factory_qemu)
    report = {
        "status": "FAIL",
        "scope": "QEMU Cortex-M3 + LX106 OpenCores Ethernet, loopback Axum/MQTT/SQLite",
        "panelImage": "factory.bin / USART3" if system.factory_qemu else "LM3S / PL011",
        "images": {
            side: hashlib.sha256(path.read_bytes()).hexdigest()
            for side, (_, path) in images.items()
        },
    }
    try:
        with system as r:
            r.login()
            r.connect()
            check_telemetry(r)
            check_commands(r)
            faults(r)
            panel_recovery(r)
            network_recovery(r, options.outage_seconds)
            server_recovery(r)
            check_vision(r)
            if options.browser:
                from tools.verify.qemu.paired_browser import verify_ui

                verify_ui(r)
            report["lastPanel"] = r.api("panel")
            report["lastMetrics"] = r.api("link")
            report["events"] = r.api("link/events?limit=200")["items"]
            report["history"] = r.api("panel/history?limit=200")["items"]
            report["minutes"] = r.api("panel/history/minute?limit=60")["items"]
            report["tasks"] = r.shell("ps")
            report["watchdog"] = r.shell("sys")
            check("expired=false" in report["watchdog"], "watchdog expired")
            report["heartbeats"] = r.shell("sys watchdog")
            report["periodic"] = r.shell("sys periodic")
            report["timers"] = r.shell("sys timers")
            check("Watchdog clients=6 expired=false" in report["heartbeats"], "heartbeat loss")
            check("panel_link age_ticks=" in report["heartbeats"], "missing link heartbeat")
            for name in ("panel_keys", "panel_signal", "panel_sense", "panel_io"):
                check(f"{name} runs=" in report["periodic"], f"missing {name} timing")
            check("max_late_ticks=" in report["timers"], "missing timer diagnostics")
        report["status"] = "PASS"
    except Exception as exc:
        report["error"] = str(exc)
        raise
    finally:
        records = system.link.records if hasattr(system, "link") else []
        report.update(
            stage=system.stage,
            cases=system.cases,
            elapsedSeconds=round(time.monotonic() - system.started, 3),
            frames=dict(Counter(row["kind"] for row in records)),
            faults=dict(Counter(row["fault"] for row in records if "fault" in row)),
        )
        (dest / "results.json").write_text(
            json.dumps(report, indent=2, ensure_ascii=False) + "\n"
        )
        print("[paired]", report["status"], dest / "results.json", flush=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument(
        "--browser",
        action="store_true",
        help="Also drive both real UIs with Python Playwright",
    )
    ap.add_argument(
        "--reuse",
        action="store_true",
        help="Verify existing QEMU images instead of rebuilding",
    )
    ap.add_argument("--output", type=Path)
    ap.add_argument(
        "--stm32-factory-qemu",
        type=Path,
        metavar="EXE",
        help="Run the existing STM32 factory.bin on the enlarged F100 QEMU with UID ROM",
    )
    ap.add_argument(
        "--outage-seconds",
        type=int,
        default=0,
        help="Hold the simulated network down for 0..95 seconds on the panel clock",
    )
    options = ap.parse_args()
    if not 0 <= options.outage_seconds <= 95:
        ap.error("--outage-seconds must be in 0..95")
    factory = options.stm32_factory_qemu is not None
    if options.output is None:
        options.output = (
            EVIDENCE.with_name("paired-qemu-factory") if factory else EVIDENCE
        )
    run(
        prepare(browser=options.browser, reuse=options.reuse, stm32_factory=factory),
        options,
    )


if __name__ == "__main__":
    main()
