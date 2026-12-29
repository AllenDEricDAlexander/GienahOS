"""Optional real-browser acceptance of the Server SPA and the Node Web UI."""

from __future__ import annotations

import os
import re
import sys
import urllib.parse
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
for _p in (str(ROOT), str(Path(__file__).resolve().parent)):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from tools.verify.qemu.panel_wire import ARM_SIDE, ESP_SIDE, SET, check


def verify_ui(r):
    from playwright.sync_api import expect, sync_playwright

    dest = r.directory / "browser"
    dest.mkdir(exist_ok=True)
    issues = []
    events = []
    screenshots = []

    def capture(tab, name):
        overflow = tab.evaluate("document.documentElement.scrollWidth - innerWidth")
        check(overflow <= 0, f"{name} exceeds viewport by {overflow}px")
        tab.screenshot(path=str(dest / (name + ".png")), full_page=True)
        screenshots.append(name)

    with sync_playwright() as pw:
        browser = pw.chromium.launch(
            channel=os.environ.get("GIENAH_TEST_BROWSER", "chrome") or None,
            headless=True,
        )

        def page(name):
            tab = browser.new_page(
                viewport={"width": 1440, "height": 960}, accept_downloads=True
            )
            tab.set_default_timeout(15000)
            tab.on("pageerror", lambda err: issues.append((name, str(err))))
            tab.on(
                "response",
                lambda resp: (
                    events.append(resp.url)
                    if resp.url.endswith("/api/events/stream") and resp.status == 200
                    else None
                ),
            )
            return tab

        web = page("node")
        spa = page("server")
        r.case("browser_login_and_real_samples")
        try:
            spa.goto(r.server.url)
            spa.locator("#password").fill(r.password)
            spa.get_by_role("button", name="登录管理控制台").click()
            current = spa.get_by_test_id("panel-current-brightness")
            apply = spa.get_by_test_id("panel-send-brightness")
            ack = spa.get_by_test_id("panel-command-status")
            expect(current).to_have_text("74%", timeout=14000)
            web.goto(r.node.url + "/login")
            web.locator("#password").fill(r.password)
            web.locator("#submitBtn").click()
            reading = web.locator("#panelReading")
            post = web.locator("#panelApply")
            expect(reading).to_have_text("74%", timeout=18000)
            expect(web.locator("#panelMcu")).to_contain_text(
                "—" if r.factory_qemu else "30.13"
            )
            expect(web.locator("#panelMpu")).to_contain_text(
                "—" if r.factory_qemu else "37.53"
            )
            expect(web.locator("#panelFrames")).not_to_have_text("—", timeout=12000)
            expect(web.locator("#wifiPill")).to_have_text("QEMU 有线")
            expect(web.locator("#panelWifi")).to_have_text("QEMU 有线网络")
            expect(web.locator("#rssiLabel")).to_have_text("不适用")
            check(events, "missing Server SSE connection")
            r.passed(sse=True)

            r.case("browser_server_to_panel_to_local_web")
            start = len(r.link.records)
            spa.locator("#panel-brightness").fill("68")
            before = r.api("panel")
            expected = {
                key: before[key] for key in ("gatewayBoot", "panelBoot", "session")
            }
            with spa.expect_request("**/panel/brightness") as request:
                apply.click()
            check(
                request.value.post_data_json["expectedIdentity"] == expected,
                "Server UI did not bind the displayed panel identity",
            )
            expect(current).to_have_text("68%", timeout=15000)
            expect(ack).to_have_text("已应用")
            expect(reading).to_have_text("68%", timeout=15000)
            check("brightness=68 " in r.shell("io"), "Server UI did not update panel")
            check(
                sum(e["kind_number"] == SET for e in r.link.records[start:]) == 1,
                "repeated Server UI control",
            )
            capture(spa, "server")
            r.passed(value=68)

            r.case("browser_gateway_to_panel_to_server")
            start = len(r.link.records)
            web.locator("#panelBrightness").fill("29")
            with web.expect_request("**/panel/brightness") as request:
                post.click()
            body = urllib.parse.parse_qs(request.value.post_data)
            check(
                all(body.get(k) == [str(v)] for k, v in expected.items()),
                "gateway UI did not bind the displayed panel identity",
            )
            expect(reading).to_have_text("29%", timeout=16000)
            expect(web.locator("#panelCommandActual")).to_have_text("29%")
            expect(web.locator("#panelCommandStatus")).to_have_text("已应用")
            expect(current).to_have_text("29%", timeout=15000)
            check(
                "brightness=29 " in r.shell("io"), "local browser did not update panel"
            )
            check(
                sum(e["kind_number"] == SET for e in r.link.records[start:]) == 1,
                "repeated local UI control",
            )
            capture(web, "gateway")
            web.locator("#panelDetails summary").click()
            expect(web.locator("#panelCounters")).to_contain_text("0")
            with web.expect_response("**/api/link/events/command/*") as trace:
                web.locator("#panelTrace").click()
            expect(web.locator("#panelLogHint")).to_contain_text("按命令 ID")
            check(trace.value.ok, "gateway trace query failed")
            expect(web.locator("#panelLogText")).to_have_value(re.compile("web-.+"))
            expect(web.locator("#panelEvents")).to_contain_text("RESULT")
            expect(spa.get_by_text("最近 Server 命令", exact=True)).to_be_visible()
            expect(spa.get_by_text(re.compile("当前采样已变化"))).to_be_visible()
            capture(web, "gateway-trace")
            web.locator("#panelLogReset").click()
            expect(web.locator("#panelLogText")).to_have_value("")
            r.passed(value=29)

            topology = spa.locator(".panel-topology")
            r.case("browser_network_loss_and_recovery")
            before = r.history_ready()["historyReplayed"]
            r.set_network(False)
            try:
                expect(apply).to_be_disabled(timeout=13000)
                expect(topology).to_contain_text("状态未知")
                expect(topology).not_to_contain_text("网关在线")
                expect(post).to_be_disabled(timeout=12000)
                expect(web.locator("#wifiPill")).to_have_text("网络未知", timeout=18000)
                expect(web.locator("#panelMqtt")).to_have_text("MQTT 未知")
                capture(spa, "server-report-timeout")
                capture(web, "gateway-unreachable")
            finally:
                r.set_network(True)
            expect(topology).to_contain_text("双向通信正常", timeout=20000)
            expect(web.locator("#panelMqtt")).to_have_text("MQTT 已连接", timeout=25000)
            expect(web.locator("#wifiPill")).to_have_text("QEMU 有线")
            expect(post).to_be_enabled(timeout=20000)
            expect(apply).to_be_enabled()
            expect(spa.locator(".history-card")).to_contain_text(
                "条补传采样", timeout=20000
            )
            replayed = r.history_ready(after=before)["historyReplayed"]
            r.passed(autoRefresh=True, recovered=replayed - before)

            r.case("browser_server_restart_retains_session_and_local_control")

            def during_restart(_node):
                expect(apply).to_be_disabled(timeout=14000)
                expect(topology).to_contain_text("状态未知")
                expect(web.locator("#panelMqtt")).to_have_text(
                    "MQTT 未连接", timeout=20000
                )
                expect(web.locator("#panelUart")).to_have_text("双向通信正常")
                expect(post).to_be_enabled()
                web.locator("#panelBrightness").fill("32")
                post.click()
                expect(reading).to_have_text("32%", timeout=18000)
                expect(web.locator("#panelCommandActual")).to_have_text("32%")
                capture(web, "gateway-local-only")
                capture(spa, "server-unavailable")

            r.restart_server(during_restart)
            expect(current).to_have_text("32%", timeout=18000)
            expect(apply).to_be_enabled(timeout=14000)
            expect(topology).to_contain_text("网关在线")
            expect(web.locator("#panelMqtt")).to_have_text("MQTT 已连接", timeout=18000)
            # Cutting UART during an outstanding replay would retire that
            # epoch. Verify the restart in isolation before the UART test.
            total = r.history_ready(after=replayed)["historyReplayed"]
            r.passed(loginRestored=True, localReadback=32, recovered=total - replayed)

            r.case("browser_offline_and_local_recovery")
            r.link.cut = {ARM_SIDE, ESP_SIDE}
            expect(apply).to_be_disabled(timeout=20000)
            expect(post).to_be_disabled(timeout=20000)
            expect(web.locator("#panelUart")).to_have_text("UART 失联", timeout=12000)
            expect(topology).to_contain_text("网关在线")
            expect(topology).to_contain_text("面板未连接")
            capture(spa, "server-offline")
            capture(web, "gateway-offline")
            check(
                "brightness=47 " in r.shell("io brightness 47"),
                "offline panel edit failed",
            )
            r.link.cut = set()
            expect(current).to_have_text("47%", timeout=18000)
            expect(reading).to_have_text("47%", timeout=15000)
            expect(post).to_be_enabled()
            expect(apply).to_be_enabled()
            r.passed(value=47)

            r.case("browser_unknown_result_trace_and_csv")
            r.link.drop_results = 3
            spa.locator("#panel-brightness").fill("53")
            apply.click()
            expect(current).to_have_text("53%", timeout=15000)
            expect(ack).to_have_text("结果未确认", timeout=15000)
            expect(
                spa.get_by_text("当前读数与目标一致，原回执仍未确认。")
            ).to_be_visible()
            capture(spa, "server-uncertain")
            spa.get_by_role("button", name="命令记录", exact=True).click()
            expect(spa.locator(".event-table tbody")).to_contain_text(
                "TIMEOUT", timeout=15000
            )
            cid = spa.get_by_label("命令 ID", exact=True).input_value()
            check(
                cid and cid == r.api("panel")["lastCommand"]["commandId"],
                "trace not scoped to selected command",
            )
            with spa.expect_download() as result:
                spa.get_by_role("button", name="导出当前页 CSV").first.click()
            exported = Path(result.value.path()).read_text(encoding="utf-8-sig")
            check(
                cid in exported and "TIMEOUT" in exported,
                "export did not include command",
            )
            check(r.password not in exported, "unexpected session data")
            (dest / "trace.csv").write_text(exported, encoding="utf-8-sig")
            capture(spa, "server-records")
            r.passed(commandId=cid, readback=53)

            r.case("browser_real_diagnostics_and_responsive_views")
            spa.get_by_role("button", name="通信诊断", exact=True).click()
            expect(spa.get_by_role("heading", name="端点通信计数")).to_be_visible()
            capture(spa, "server-link")
            spa.get_by_role("button", name="监测指标", exact=True).click()
            expect(spa.get_by_role("heading", name="STM32 · 系统运行")).to_be_visible()
            capture(spa, "server-sensors")
            spa.get_by_role("button", name="分钟历史", exact=True).click()
            expect(spa.locator(".minute-table-wrap tbody")).to_contain_text(
                "无有效读数" if r.factory_qemu else "30.13"
            )
            capture(spa, "server-minutes")
            spa.get_by_role("button", name="Wi-Fi 探针", exact=True).click()
            expect(spa.get_by_role("heading", name="QEMU 有线网络")).to_be_visible()
            spa.get_by_role("button", name="设备总览", exact=True).click()
            for width in (390, 320):
                for name, tab in (("server", spa), ("gateway", web)):
                    tab.set_viewport_size({"width": width, "height": 844})
                    tab.evaluate("window.scrollTo(0,0)")
                    tab.wait_for_timeout(200)
                    capture(tab, f"{name}-{width}")
            web.locator("#gatewayJump").click()
            expect(web.locator("#mqttHost")).to_have_value("10.0.2.2")
            expect(web.locator("#wifiForm")).to_be_hidden()
            await_status = "**/api/status"
            web.locator("#mqttHost").fill("10.0.2.99")
            web.locator("#mqttPort").focus()
            with web.expect_response(await_status):
                web.locator("#panelRefresh").click()
            expect(web.locator("#mqttHost")).to_have_value("10.0.2.99")
            check(
                web.evaluate("document.documentElement.scrollWidth <= innerWidth"),
                "gateway settings overflow on 320px displays",
            )
            check(not issues, f"browser page exceptions {issues}")
            r.passed(screenshots=screenshots, errors=issues)

            r.case("browser_expired_gateway_login_explains_reauthentication")
            # Another login replaces the single ESP session just as a reset
            # would. Only this temporary emulator and its credentials are used.
            r.node.request("/api/login", {"username": "admin", "password": r.password})
            expect(web.locator("#loginForm")).to_be_visible(timeout=20000)
            expect(web.locator(".subhead")).to_contain_text("重新登录")
            web.locator("#password").fill(r.password)
            web.locator("#submitBtn").click()
            expect(web.locator("#panelUart")).to_have_text(
                "双向通信正常", timeout=18000
            )
            check(not issues, f"gateway sign-in errors {issues}")
            r.passed()
        except Exception:
            for name, tab in (("server", spa), ("gateway", web)):
                if (
                    not tab.is_closed()
                    and tab.locator("input[type=password]:visible").count() == 0
                ):
                    tab.screenshot(path=str(dest / ("failure-" + name + ".png")))
            raise
        finally:
            browser.close()
