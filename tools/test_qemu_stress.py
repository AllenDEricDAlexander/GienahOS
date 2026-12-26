#!/usr/bin/env python3
"""Run repeated in-guest workload and resource checks. No physical hardware."""

import argparse
import json
import re

from firmware_profile import ARM, ESP, STM32_CORE, load
from test_qemu import Session, check

from firmware import OUTPUT, build, startup_file, verify

CASES = {
    "esp-core": (ESP, "core"),
    "arm-core": (ARM, "core"),
    "stm32-core": (STM32_CORE, "core"),
    "stm32-files": (STM32_CORE, "files"),
    "files": (ESP, "files"),
    "lab": (ESP, "lab"),
}


def budget(session):
    line = session.cmd("free", "failed=0", "fragmentation=0%")
    found = re.search(r"Heap: used=(\d+) B, free=(\d+) B", line)
    check(found, line)
    return (int(found[1]), int(found[2]))


def exercise(s, profile):
    intro = s.read()
    check("GienahOS v" in intro, intro)
    initial = budget(s)
    start = s.clock()
    summary = dict(board=s.plan.board, profile=profile, initial_heap=initial)
    if profile == "core":
        ticks = []
        for i in range(100):
            line = s.cmd("rt-test", "RT PASS", "mutex=10 flags=2 reaped=5 idle=ok heap=restored")
            sample = re.search(r"RT PASS ticks=(\d+) spins=(\d+)", line)
            check(sample and int(sample[1]) >= 25 and int(sample[2]) > 0, line)
            ticks.append(int(sample[1]))
            if (i + 1) % 10 == 0:
                s.cmd("free", "Tasks=2/6", f"reaped={(i + 1) * 5}", "active_allocs=1", "failed=0")
                s.cmd("sys", "expired=false")
        summary.update(rounds=100, reaped=500, min_tick=min(ticks), max_tick=max(ticks))
    elif profile == "files":
        for i in range(100):
            payload = f"record_{i:03d}_" + ("abcd" * 20)
            s.cmd(f"fs write /test {payload}", f"Wrote {len(payload)} B (Flash)")
            s.cmd("fs unmount", "Unmounted")
            s.cmd("fs mount", "Mounted Flash")
            s.cmd("fs cat /test", f"\n{payload}\n")
            if (i + 1) % 10 == 0:
                s.cmd("sys", "expired=false")
        summary.update(rounds=100, bytes_per_file=len(payload))
    elif profile == "lab":
        s.cmd("sim-iot web-flow", "login=200 pwd=200 mqtt_cfg=200 dash=200")
        s.until("iot status", r"MQTT +: connected=true")
        n = 0
        while True:
            n += 1
            s.cmd("iot visit", f"count={n + 1}")
            mode = ("SLOW_BLINK", "FAST_BLINK", "SOS", "BREATHE")[n % 4]
            s.cmd(f"iot led {mode}", f"mode => {mode}")
            if n % 5 == 1:
                s.cmd("iot scan", "scan scheduled")
                s.until("iot status", r"APs=3\b")
            s.cmd("iot status", f"visits={n + 1} pwd_changed=true", "connected=true broker=")
            s.cmd("sim-iot counts", "listen80=1 MQTT connects=1")
            if n % 10 == 0:
                s.cmd("sys", "expired=false")
                s.cmd("button", "FLASH=up")
                check(budget(s) == initial, "heap drift during IoT workload")
                if s.clock()[0] - start[0] >= 90000:
                    break
            check(n < 1000, "simulated time not progressing")
        s.cmd("stats", "Unknown command")
        s.cmd("iot selftest", "SELF_TEST [PASS]")
        summary.update(visits=n + 1, rounds=n, mqtt_connects=1)
    else:
        raise ValueError(profile)
    final = s.clock()
    check(final[0] > start[0] and final[1] > start[1], "scheduler stopped")
    check(budget(s) == initial, "changed heap use")
    s.cmd("sys", "expired=false")
    tasks = s.cmd("ps", "IDLE", "os_shell")
    margins = [int(x) for x in re.findall(r" (\d+)/\d+ B", tasks)]
    check(len(margins) == len(s.plan.task_stacks) and min(margins) >= 128, tasks)
    summary.update(
        ticks=final[0] - start[0],
        switches=final[1] - start[1],
        min_stack=min(margins),
        commands=s.count,
    )
    return summary


def run_case(board, profile, reuse):
    plan = load(profile, board, True)
    image = (
        OUTPUT / board / profile / "qemu" / plan.boot / startup_file(plan) if reuse else build(plan)
    )
    verify(plan, image)
    report = OUTPUT / "stress"
    report.mkdir(exist_ok=True)
    stem = board + "-" + profile
    result = report / (stem + ".json")
    result.unlink(missing_ok=True)
    with Session(plan, image, report / (stem + ".log")) as session:
        summary = exercise(session, profile)
    result.write_text(json.dumps(summary, indent=2) + "\n")
    print("[stress] PASS", summary, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cases", nargs="*", help=", ".join(CASES) + " (default all)")
    parser.add_argument("--reuse", action="store_true", help="Verify and use existing QEMU builds")
    args = parser.parse_args()
    for name in args.cases or CASES:
        if name not in CASES:
            parser.error("Unknown case: " + name)
        run_case(*CASES[name], args.reuse)
