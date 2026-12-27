#!/usr/bin/env python3
"""Round-trip and feature-selection tests for the embedded Web Console."""

import gzip
import itertools
import json
import re
import shutil
import struct
import subprocess
import unittest
import zlib
from html.parser import HTMLParser
from pathlib import Path

from generate import ASSETS, generate, render

ASSET_DIR = Path(__file__).resolve().parent
ARRAY = re.compile(
    r"static (UI_[A-Z]+_WORDS): \[u32; (\d+)\] = \[(.*?)\];\s*"
    r"pub static (UI_[A-Z_]+_GZ): FlashAsset = FlashAsset \{ words: &\1, byte_len: (\d+) \};",
    re.S,
)


def feature_sets():
    for mqtt, ota in itertools.product((False, True), repeat=2):
        yield {name for name, on in (("mqtt", mqtt), ("ota", ota)) if on}


class Page(HTMLParser):
    def __init__(self, markup: bytes):
        super().__init__()
        self.ids = []
        self.elements = {}
        self.links = []
        self.scripts = []
        self.in_script = False
        self.feed(markup.decode("utf-8"))

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if "id" in attrs:
            self.ids.append(attrs["id"])
            self.elements[attrs["id"]] = (tag, attrs)
        if "href" in attrs:
            self.links.append(attrs["href"])
        if tag == "script":
            self.in_script = True
            self.scripts.append("")

    def handle_endtag(self, tag):
        if tag == "script":
            self.in_script = False

    def handle_data(self, data):
        if self.in_script:
            self.scripts[-1] += data


def unpack_generated(source: str) -> dict[str, bytes]:
    members = {}
    for words_name, count, words, asset_name, byte_len in ARRAY.findall(source):
        parts = re.findall(r"0x[0-9A-F]{8}", words)
        assert len(parts) == int(count), words_name
        raw = b"".join(struct.pack("<I", int(word, 16)) for word in parts)
        size = int(byte_len)
        assert size <= len(raw) < size + 4
        assert raw[size:] == bytes(len(raw) - size)
        members[asset_name] = raw[:size]
    return members


class AssetTests(unittest.TestCase):
    def test_round_trip_is_deterministic(self):
        for enabled in feature_sets():
            with self.subTest(enabled=enabled):
                source = generate(ASSET_DIR, enabled)
                self.assertEqual(source, generate(ASSET_DIR, enabled))
                self.assertEqual(source.count(".irom0.text"), 4)
                members = unpack_generated(source)
                self.assertEqual(len(members), 4)
                head_gz = members["UI_HEAD_GZ"]
                self.assertEqual(head_gz[:10], bytes.fromhex("1f8b08000000000002ff"))
                head_raw = render((ASSET_DIR / "head.html").read_bytes(), enabled)
                for filename, _, name in ASSETS:
                    if name == "UI_HEAD_GZ":
                        continue
                    body_raw = render((ASSET_DIR / filename).read_bytes(), enabled)
                    wire = head_gz + members[name]
                    # Verify both Python gzip and strict single-member zlib
                    # (matching Safari/CFNetwork, which stops at the first
                    # Z_STREAM_END) decode the full HTML document in one member.
                    document = gzip.decompress(wire)
                    self.assertEqual(document, head_raw + body_raw)
                    single = zlib.decompressobj(16 + zlib.MAX_WBITS)
                    single_doc = single.decompress(wire)
                    self.assertTrue(single.eof)
                    self.assertEqual(single.unused_data, b"")
                    self.assertEqual(single_doc, head_raw + body_raw)
                    self.assertTrue(document.startswith(b"<!doctype html>"))
                    self.assertTrue(document.endswith(b"</body></html>"))

    def test_page_controls_match_the_compiled_services(self):
        for enabled in feature_sets():
            with self.subTest(enabled=enabled):
                head, login, password, dashboard = [
                    render((ASSET_DIR / name).read_bytes(), enabled) for name, _, _ in ASSETS
                ]
                self.assertIn(b"<title>Gienah Node", head)
                for fragment in (login, password, dashboard):
                    self.assertIn(b"Gienah Node", fragment)
                self.assertIn(b"color-scheme:dark", head)
                login_page = Page(head + login)
                self.assertIn("loginForm", login_page.ids)
                self.assertIn("password", login_page.ids)
                self.assertIn("/api/login", login_page.scripts[0])
                password_page = Page(head + password)
                self.assertTrue({"pwdForm", "old", "newpass", "confirm"} <= set(password_page.ids))
                self.assertIn("/api/password", password_page.scripts[0])
                self.assertIn("X-CSRF-Token", password_page.scripts[0])

                page = Page(head + dashboard)
                required = {
                    "logout",
                    "wifiPill",
                    "count",
                    "localIp",
                    "uptime",
                    "ledBadge",
                    "ledOn",
                    "ledOff",
                    "ledSlow",
                    "ledFast",
                    "ledBreathe",
                    "ledSos",
                    "probeBadge",
                    "scanBtn",
                    "wifiForm",
                    "wifiSsid",
                    "wifiPassword",
                    "wifiPasswordHint",
                    "wifiSaveBtn",
                    "wifiMsg",
                    "flashInfo",
                    "fwInfo",
                }
                self.assertTrue(required <= set(page.ids))
                self.assertEqual(len(page.ids), len(set(page.ids)))
                self.assertIn("/change-password", page.links)
                script = page.scripts[0]
                self.assertIn("/api/status", script)
                self.assertIn("/api/led", script)
                self.assertIn("'/api/wifi'", script)
                self.assertIn("/api/wifi/scan", script)
                ssid_tag, ssid = page.elements["wifiSsid"]
                password_tag, password = page.elements["wifiPassword"]
                self.assertEqual((ssid_tag, password_tag), ("input", "input"))
                self.assertEqual(ssid["name"], "ssid")
                self.assertIn("required", ssid)
                self.assertEqual(ssid["maxlength"], "32")
                self.assertEqual(password["name"], "password")
                self.assertEqual(password["type"], "password")
                self.assertEqual(password["maxlength"], "64")
                self.assertEqual(password["aria-describedby"], "wifiPasswordHint")
                self.assertNotIn("required", password)
                self.assertNotIn("value", password)
                self.assertIn("/api/logout", script)
                self.assertIn("X-CSRF-Token", script)
                # Every literal DOM reference in the dashboard script has a
                # matching real element in this firmware's generated markup.
                self.assertTrue(set(re.findall(r"\$\('([^']+)'\)", script)) <= set(page.ids))

                if "mqtt" in enabled:
                    self.assertTrue(
                        {"mqttForm", "mqttHost", "mqttPort", "broker", "mqttPill"} <= set(page.ids)
                    )
                    self.assertIn("/api/mqtt", script)
                    self.assertIn(b"MQTT", login)
                else:
                    self.assertFalse(
                        {"mqttForm", "mqttHost", "mqttPort", "broker", "mqttPill"} & set(page.ids)
                    )
                    self.assertNotIn(b"mqtt", dashboard.lower())
                    self.assertNotIn(b"mqtt", login.lower())
                    self.assertNotIn(b"IOT-FULL", dashboard)
                if "ota" in enabled:
                    self.assertIn(b"OTA", dashboard)
                    self.assertIn("x.otaStatus", script)
                    self.assertIn("x.freeSketchSpace", script)
                    self.assertTrue(
                        {"otaFileForm", "otaFile", "otaUrlForm", "otaUrl", "otaBadge", "otaBar"}
                        <= set(page.ids)
                    )
                    self.assertIn("/api/ota/upload", script)
                    self.assertIn("'/api/ota'", script)
                else:
                    self.assertNotIn(b"OTA", dashboard)
                    self.assertNotIn("x.otaStatus", script)
                    self.assertNotIn("x.freeSketchSpace", script)
                    self.assertFalse(
                        {"otaFileForm", "otaUrlForm", "otaBadge", "otaBar"} & set(page.ids)
                    )
                    self.assertNotIn("/api/ota", script)

    def test_invalid_conditionals_reject_the_build(self):
        malformed = (
            b"<!-- @if web -->x<!-- @endif -->",
            b"<!-- @endif -->",
            b"<!-- @if mqtt -->x",
            b"/* @if ota */a/* @else */b/* @else */c/* @endif */",
            b"<!-- @els -->",
        )
        for source in malformed:
            with self.subTest(source=source):
                with self.assertRaises(ValueError):
                    render(source, set())
        nested = b"/* @if mqtt */A/* @if ota */B/* @else */C/* @endif *//* @else */D/* @endif */"
        self.assertEqual(render(nested, {"mqtt", "ota"}), b"AB")
        self.assertEqual(render(nested, {"mqtt"}), b"AC")
        self.assertEqual(render(nested, set()), b"D")

    @unittest.skipUnless(shutil.which("node"), "optional host JavaScript runtime")
    def test_dashboard_javascript_executes_for_all_variants(self):
        # Run the actual generated script under a minimal DOM. No browser,
        # network service, npm package or UI asset dependency is required.
        harness = """
const fs = require('fs');
const vm = require('vm');
const assert = require('assert');
const fixture = JSON.parse(fs.readFileSync(0, 'utf8'));
const errors = [];
const handlers = {};
const requests = [];
const wifiCalls = [];
let pendingWifi = null;
const elements = Object.fromEntries(fixture.ids.map(id => [id, {
    textContent: '', innerHTML: '', value: '', style: {}, disabled: false,
    classList: { add() {}, remove() {} },
    addEventListener(type, callback) { handlers[id + ':' + type] = callback; }
}]));
class FormData { }
const document = {
    cookie: 'GIENAH_CSRF=0123456789abcdef',
    activeElement: null,
    getElementById(id) { assert(id in elements, 'missing element: ' + id); return elements[id]; }
};
const state = {
    count: 2, ip: '192.168.4.1', uptimeMs: 1001, wifiConnected: true,
    rssi: -50, mqttConnected: true, mqttHost: '192.168.4.9', mqttPort: 1883,
    deviceId: 'test', bootId: 'b', freeHeap: 10240, maxFreeBlockSize: 8192,
    heapFragmentation: 20, sketchSize: 32768, freeSketchSpace: 65536,
    firmwareVersion: '2.0', firmwareTag: 'test', otaStatus: 'IDLE',
    wifiScanCount: 3, wifiProbeEnabled: true, wifiProbeInterval: 60,
    wifiScanning: false, ledState: 'OFF'
};
const sandbox = {
    document, FormData, URLSearchParams,
    location: { replace() {} },
    console: { warn(e) { errors.push(String(e)); } },
    setInterval() { return 1; },
    fetch: async (url, options) => {
        requests.push(url);
        if (url !== '/api/status')
            assert.strictEqual(options.headers['X-CSRF-Token'], '0123456789abcdef');
        if (url === '/api/wifi') {
            assert.strictEqual(options.method, 'POST');
            assert.strictEqual(options.credentials, 'same-origin');
            assert.strictEqual(options.headers['Content-Type'], 'application/x-www-form-urlencoded;charset=UTF-8');
            const body = new URLSearchParams(options.body);
            wifiCalls.push({ body: body.toString(), csrf: options.headers['X-CSRF-Token'] });
            assert.strictEqual(pendingWifi, null, 'only one request may be in flight');
            return new Promise((resolve, reject) => { pendingWifi = { resolve, reject }; });
        }
        const json = url === '/api/status' ? state : url === '/api/led' ? { ledState: 'ON' } : { ok: true };
        return { ok: true, status: 200, json: async () => json };
    }
};
const flush = () => new Promise(resolve => setImmediate(resolve));
(async () => {
    vm.runInNewContext(fixture.script, sandbox);
    await flush();
    assert.equal(errors.length, 0, errors.join(','));
    assert.equal(elements.localIp.textContent, '192.168.4.1');
    assert.equal(elements.probeCount.textContent, '3 个');
    assert.equal(elements.ledBadge.textContent, 'OFF');
    assert.equal(elements.flashInfo.textContent, fixture.ota ? '32 KB / 64 KB' : '32 KB');
    assert.equal(elements.fwInfo.textContent, fixture.ota ? '2.0 (test) · IDLE' : '2.0 (test)');
    await sandbox.setLed('ON');
    assert.equal(elements.ledBadge.textContent, 'ON');
    await sandbox.triggerScan();
    assert.equal(elements.scanBtn.disabled, false);
    assert(elements.probeMsg.textContent.includes('异步扫描已启动'));
    if (fixture.mqtt) {
        assert.equal(elements.broker.textContent, '192.168.4.9:1883');
        assert.equal(elements.mqttHost.value, '192.168.4.9');
        await handlers['mqttForm:submit']({ preventDefault() {}, target: elements.mqttForm });
        assert(requests.includes('/api/mqtt'));
    } else {
        assert(!('mqttForm:submit' in handlers));
        assert(!requests.includes('/api/mqtt'));
        assert(!elements.probeMsg.textContent.includes('MQTT'));
    }
    const submitWifi = () => handlers['wifiForm:submit']({ preventDefault() {}, target: elements.wifiForm });
    const wifiReply = (ok, json) => {
        assert(pendingWifi);
        const pending = pendingWifi;
        pendingWifi = null;
        pending.resolve({ ok, status: ok ? 200 : 400, json: async () => json });
    };

    // Reject an empty, oversized or control-character SSID.
    const invalidNames = ['', '网'.repeat(11), 'Wi' + String.fromCharCode(1) + 'Fi',
                          'Wi' + String.fromCharCode(0x85) + 'Fi'];
    for (const name of invalidNames) {
        elements.wifiSsid.value = name;
        await submitWifi();
        assert(elements.wifiMsg.textContent.includes('32'));
    }
    elements.wifiSsid.value = '家居 +Wi-Fi';
    // WPA2 passphrases must contain 8–63 printable ASCII characters; the
    // only valid 64-character form is a hexadecimal PSK.
    const invalidPasswords = ['1234567', '密'.repeat(8), 'g'.repeat(64),
                              'a'.repeat(65), 'abcdefgh' + String.fromCharCode(127),
                              'abcdefgh' + String.fromCharCode(10)];
    for (const password of invalidPasswords) {
        elements.wifiPassword.value = password;
        await submitWifi();
        assert(elements.wifiMsg.textContent.includes('8～63'));
        assert.strictEqual(elements.wifiPassword.value, password);
    }
    assert.strictEqual(wifiCalls.length, 0);
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);

    // The actual request preserves UTF-8, spaces and form-encoded symbols.
    const secret = 'safe +&=123';
    elements.wifiPassword.value = secret;
    const saving = submitWifi();
    assert.strictEqual(elements.wifiSaveBtn.disabled, true);
    assert.strictEqual(wifiCalls.length, 1);
    const form = new URLSearchParams(wifiCalls[0].body);
    assert.strictEqual(form.get('ssid'), '家居 +Wi-Fi');
    assert.strictEqual(form.get('password'), secret);
    assert.strictEqual(wifiCalls[0].csrf, '0123456789abcdef');
    assert(wifiCalls[0].body.includes('%2B%26%3D'));
    await submitWifi(); // a second submit while disabled must not fetch again
    assert.strictEqual(wifiCalls.length, 1);
    wifiReply(true, { ok: true });
    await saving;
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);
    assert.strictEqual(elements.wifiPassword.value, '');
    assert(elements.wifiMsg.textContent.includes('已保存') && elements.wifiMsg.textContent.includes('地址'));
    assert(!elements.wifiMsg.textContent.includes('已连接') && !elements.wifiMsg.textContent.includes(secret));
    assert(elements.wifiMsg.className.includes(' good'));

    // Open networks send the password key with an empty string; a server
    // failure must restore the submit button and show the server's error.
    elements.wifiSsid.value = 'Guest';
    const openSave = submitWifi();
    assert.strictEqual(elements.wifiSaveBtn.disabled, true);
    assert.strictEqual(new URLSearchParams(wifiCalls[1].body).get('password'), '');
    wifiReply(false, { error: '保存 Wi-Fi 配置失败' });
    await openSave;
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);
    assert.strictEqual(elements.wifiMsg.textContent, '保存 Wi-Fi 配置失败');
    assert(!elements.wifiMsg.className.includes(' good'));

    // Protect against an erroneous server response containing the password,
    // and against a disconnection before the device acknowledges the save.
    elements.wifiPassword.value = secret;
    const errorSave = submitWifi();
    wifiReply(true, { ok: false, error: 'bad ' + secret });
    await errorSave;
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);
    assert(!elements.wifiMsg.textContent.includes(secret));
    assert.strictEqual(elements.wifiPassword.value, secret);
    const disconnected = submitWifi();
    const pending = pendingWifi;
    pendingWifi = null;
    pending.reject(new Error('network error'));
    await disconnected;
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);
    assert(elements.wifiMsg.textContent.includes('未收到保存确认'));
    assert(!elements.wifiMsg.textContent.includes(secret));

    assert.strictEqual(elements.wifiPassword.value, secret);

    // Preserve the empty password as an explicit key when saving an open
    // network successfully.
    elements.wifiPassword.value = '';
    const openSuccess = submitWifi();
    assert.strictEqual(new URLSearchParams(wifiCalls[wifiCalls.length - 1].body).get('password'), '');
    wifiReply(true, { ok: true });
    await openSuccess;
    assert.strictEqual(elements.wifiSaveBtn.disabled, false);

    // Test the valid inclusive boundaries, including spaces, quote/backslash
    // (transport-specific rejection belongs to the backend), and 64 hex PSK.
    elements.wifiSsid.value = '网'.repeat(10) + 'ab'; // 32 UTF-8 bytes
    const validPasswords = ['abcd xyz', 'a'.repeat(62) + ' ', 'a1B2'.repeat(16),
                            'abc' + String.fromCharCode(34, 92) + 'xyz'];
    for (const password of validPasswords) {
        elements.wifiPassword.value = password;
        const boundary = submitWifi();
        assert(pendingWifi, 'valid WPA2 credentials should reach the backend');
        const boundaryBody = new URLSearchParams(wifiCalls[wifiCalls.length - 1].body);
        assert.strictEqual(boundaryBody.get('ssid'), elements.wifiSsid.value);
        assert.strictEqual(boundaryBody.get('password'), password);
        wifiReply(true, { ok: true });
        await boundary;
        assert.strictEqual(elements.wifiSaveBtn.disabled, false);
        assert.strictEqual(elements.wifiPassword.value, '');
    }

    await handlers['logout:click']();
    assert(requests.includes('/api/logout'));
    assert.equal(errors.length, 0, errors.join(','));
})().catch(error => { console.error(error); process.exitCode = 1; });
"""
        for enabled in feature_sets():
            with self.subTest(enabled=enabled):
                page = Page(
                    render((ASSET_DIR / "head.html").read_bytes(), enabled)
                    + render((ASSET_DIR / "dashboard.html").read_bytes(), enabled)
                )
                fixture = json.dumps(
                    {
                        "script": page.scripts[0],
                        "ids": page.ids,
                        "mqtt": "mqtt" in enabled,
                        "ota": "ota" in enabled,
                    }
                )
                result = subprocess.run(
                    ["node", "-e", harness],
                    input=fixture,
                    text=True,
                    capture_output=True,
                    timeout=10,
                )
                self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
