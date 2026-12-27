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
from pathlib import Path

from paired_qemu import EVIDENCE, PANEL_PROFILES, System, prepare
from panel_wire import ARM_SIDE, ESP_SIDE, RESULT, SET, check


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
        lambda x: x["online"] and x["sample"]["accelMg"] is not None,
    )
    s = state["sample"]
    check(state["online"] and not state["stale"], "paired device stale")
    exact = {
        "lightPct": 71,
        "tasks": 8,
        "watchdog": True,
        "heapTotal": 16384,
        "mcuCentiC": 3013,
        "mpuCentiC": 3753,
        "accelMg": [500, -250, 1000],
        "gyroMdps": [10000, -5000, 2500],
    }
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
    check(history["items"][0]["id"] > history["items"][1]["id"], "history not ordered")
    link = r.wait(
        lambda: r.api("link"), lambda d: d["metrics"] and d["metrics"]["panel"]
    )
    check(link["metrics"]["panel"]["rxFrames"] > 0, "missing peer metrics")
    minutes = r.api("panel/history/minute?limit=60")["items"]
    check(
        any(m["sampleCount"] and m["lightPct"]["avg"] == 71 for m in minutes),
        "minute history is missing the measured light level",
    )
    check("expired=false" in r.shell("sys"), "watchdog expired")
    r.passed(sample=s, metrics=link["metrics"], minuteRows=len(minutes))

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


def server_recovery(r):
    r.case("mqtt_loss_local_web_and_persistence")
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
    r.wait(
        lambda: r.api("link/events?commandId=" + offline_ids[0]),
        lambda data: {"SET", "RESULT"}.issubset({e["kind"] for e in data["items"]}),
        25,
    )
    r.passed(localReadback=52, previousCommandId=last_id, offlineCommands=offline_ids)
    r.case("post_broker_recovery_control")
    r.passed(**remote(r, 74))


def panel_recovery(r):
    """Keep the same gateway, testing normal restart and lost backup power."""
    original = r.panel_boot
    for name, boot, value in (
        ("restart", original + 1, 51),
        ("reused_boot_id", original, 46),
        ("same_boot_id", original, 48),
    ):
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
    r.shell("board lcd monitor")
    r.capture("communication", "restarted")


def run(images, options):
    dest = options.output
    dest.mkdir(parents=True, exist_ok=True)
    system = System(images, dest)
    report = {
        "status": "FAIL",
        "scope": "QEMU Cortex-M3 + LX106 OpenCores Ethernet, loopback Axum/MQTT/SQLite",
        "profiles": {side: plan.profile for side, (plan, _) in images.items()},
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
            server_recovery(r)
            if options.browser:
                from paired_browser import verify_ui

                verify_ui(r)
            report["lastPanel"] = r.api("panel")
            report["lastMetrics"] = r.api("link")
            report["events"] = r.api("link/events?limit=200")["items"]
            report["history"] = r.api("panel/history?limit=200")["items"]
            report["minutes"] = r.api("panel/history/minute?limit=60")["items"]
            report["tasks"] = r.shell("ps")
            report["watchdog"] = r.shell("sys")
            check("expired=false" in report["watchdog"], "watchdog expired")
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
    ap.add_argument("--panel-profile", choices=PANEL_PROFILES, default=PANEL_PROFILES[0])
    ap.add_argument("--output", type=Path, default=EVIDENCE)
    options = ap.parse_args()
    images = prepare(browser=options.browser, reuse=options.reuse, panel_profile=options.panel_profile)
    run(images, options)


if __name__ == "__main__":
    main()
