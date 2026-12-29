// Run the generated console scripts against fake DOM and controlled monotonic
// time. The actual polling, state transitions and renderers remain production
// code. The VM has no external network, browser or real device.
const fs = require('node:fs');
const vm = require('node:vm');
const assert = require('node:assert/strict');
const fixture = JSON.parse(fs.readFileSync(0, 'utf8'));

class Element {
    constructor(tag = '') {
        this.tag = tag;
        this.textContent = '';
        this.innerHTML = '';
        this.className = '';
        this.classList = { add() {}, remove() {} };
        this.dataset = {};
        this.style = {};
        this.children = [];
        this.rows = [];
        this.cells = [];
        this.hidden = false;
        this.disabled = false;
        this.value = '';
        this.events = {};
        this.attributes = {};
    }
    append(child) { this.children.push(child); }
    insertRow() { const row = new Element('tr'); this.rows.push(row); return row; }
    insertCell() { const cell = new Element('td'); this.cells.push(cell); return cell; }
    replaceChildren() { this.children = []; this.rows = []; }
    querySelectorAll(selector) {
        return selector === 'i:nth-child(odd)' ? this.children.filter((_, i) => i % 2 === 0) : this.children;
    }
    get firstElementChild() { return this.children[0]; }
    setAttribute(key, value) { this.attributes[key] = value; }
    removeAttribute(key) { delete this.attributes[key]; }
    addEventListener(type, handler) { this.events[type] = handler; }
    closest() { return null; }
}
const elements = Object.fromEntries(fixture.ids.map(id => [id, new Element()]));
elements.panelMemory.append(new Element('span'));
for (let i = 0; i < 8; i++) elements.panelLamps.append(new Element('i'));
for (let i = 0; i < 3; i++) elements.panelProgress.append(new Element('li'));

const listeners = {};
const document = {
    readyState: 'loading',
    hidden: false,
    activeElement: null,
    cookie: 'GIENAH_CSRF=localtest',
    querySelector() { return null; },
    createElement(tag) { return new Element(tag); },
    getElementById(id) { return elements[id] ?? null; },
    addEventListener(type, handler) { listeners[type] = handler; },
};

let tick = 100;
const status = {
    count: 1, ip: '192.0.2.1', uptimeMs: 4500, wifiConnected: true,
    rssi: -53, mqttEnabled: true, mqttConnected: true,
    mqttHost: '192.0.2.2', mqttPort: 1883, deviceId: 'test', bootId: 'b',
    freeHeap: 8192, maxFreeBlockSize: 4096, heapFragmentation: 10,
    sketchSize: 32768, freeSketchSpace: 65536, firmwareTag: 'test',
    wifiScanCount: 0, wifiProbeEnabled: true, wifiProbeInterval: 60,
    wifiScanning: false, ledState: 'OFF', otaEnabled: true, otaStatus: 'IDLE',
};
const identity = { gatewayBoot: 123, panelBoot: 456, session: 9 };
let panel = {
    ...identity, online: true, busy: false, sampleAgeMs: 50,
    sample: { brightness: 88, watchdog: true, heapUsed: 2, heapTotal: 4,
        tickMs: 1000, tasks: 4, lights: 1 },
};
const link = {
    ...identity, gatewayTick: 1000, rxBytes: 34, txBytes: 56, rxFrames: 7, txFrames: 8,
    historyPending: 12, historyCapacity: 180, historyReplayed: 7, historyDropped: 2,
};
const vision = {
    ...identity, online: true, frame: 12, mode: 'RECOG', status: 'MATCH',
    uid: 1, step: 0, db: 2, fps: 185, dist: 6420, box: [20, 12, 28, 34],
    strip: 0, b64: 'A'.repeat(640),
};
const errors = [];
let statusFail = false;
const sandbox = {
    console: { warn(error) { errors.push(String(error)); } },
    document, performance: { now: () => tick }, URLSearchParams, AbortController,
    FormData: class {}, location: { replace(path) { throw Error('Unexpected redirect to '+path); } },
    addEventListener() {}, setTimeout() { return 1; }, clearTimeout() {}, setInterval() { return 1; },
    async fetch(path) {
        if (path === '/api/status' && statusFail) throw Error('HTTP unreachable');
        const response = {
            '/api/status': status,
            '/api/panel': panel,
            '/api/link': link,
            '/api/vision': vision,
        }[path];
        assert(response, 'unexpected fetch ' + path);
        return { ok:true, status:200, json:async () => structuredClone(response) };
    },
};
sandbox.window = sandbox;

// Insert the test driver into the IIFE without modifying the shipped asset.
const script = fixture.scripts[0].replace(/\}\)\(\);\s*$/, 'globalThis.driver={render,pollPanel,pollMetrics,pollVision};\n})();');
assert.notEqual(script, fixture.scripts[0]);
vm.runInNewContext(script, sandbox);
vm.runInNewContext(fixture.scripts[1], sandbox);
listeners.DOMContentLoaded();

const value = id => elements[id].textContent;
const apply = elements.panelApply;
const mqtt = elements.mqttPill;
(async () => {
    assert.equal(value('wifiPill'), '网络未知');
    assert(apply.disabled);

    await sandbox.load();
    await sandbox.driver.pollPanel();
    await sandbox.driver.pollVision();
    sandbox.driver.render();
    assert.equal(value('panelVisionBadge'), '已识别 s1');
    assert.equal(value('panelVisionSummary'), '熟人匹配 · s1');
    assert.equal(errors.length,0,errors.join('; '));
    assert.equal(value('wifiPill'), 'Wi-Fi 在线');
    assert.equal(value('panelWifi'), 'Wi-Fi 已连接');
    assert.equal(value('panelMqtt'), 'MQTT 已连接');
    assert(mqtt.innerHTML.includes('已连接'));
    assert.equal(value('panelUart'), '双向通信正常');
    assert(!apply.disabled);

    // Server-only outage preserves local brightness control and fresh UART.
    status.mqttConnected = false;
    await sandbox.load();
    assert.equal(value('panelMqtt'), 'MQTT 未连接');
    assert(mqtt.innerHTML.includes('未连接'));
    assert.equal(value('wifiPill'), 'Wi-Fi 在线');
    assert(!apply.disabled);
    assert(value('panelWarning').includes('UART 本地控制可用'));

    // Status fetch failure immediately invalidates the Wi-Fi/MQTT labels;
    // only a good panel response can still support local control.
    statusFail = true;
    await sandbox.load();
    assert.equal(errors.length, 1);
    assert.equal(value('wifiPill'), '网络未知');
    assert.equal(value('panelWifi'), '网络未知');
    assert.equal(value('panelMqtt'), 'MQTT 未知');
    assert(mqtt.innerHTML.includes('状态未知'));
    assert(!apply.disabled);
    tick += 4001;
    sandbox.driver.render();
    assert.equal(value('panelUart'), '同步未知');
    assert.equal(value('panelReadingLabel'), '末次采样亮度');
    assert(apply.disabled);

    // Restore HTTP but wait for a new UART response before allowing control.
    statusFail = false;
    status.mqttConnected = true;
    await sandbox.load();
    assert.equal(value('wifiPill'), 'Wi-Fi 在线');
    assert(apply.disabled);
    await sandbox.driver.pollPanel();
    sandbox.driver.render();
    assert.equal(value('panelUart'), '双向通信正常');
    assert(!apply.disabled);

    // A freshly received, explicitly offline UART report is distinct from
    // stale or unavailable HTTP, which is displayed as unknown.
    panel = { ...identity, online:false, busy:false };
    await sandbox.driver.pollPanel();
    sandbox.driver.render();
    assert.equal(value('panelNode'),'面板未连接');
    assert.equal(value('panelUart'),'UART 失联');
    assert.equal(value('panelGateway'),'本地接口可达');
    assert(apply.disabled);

    panel = { ...identity, online:true, busy:false, sampleAgeMs:50,
        sample:{ brightness:88, watchdog:true, heapUsed:1, heapTotal:4,tickMs:5000,tasks:4,lights:1 } };
    await sandbox.driver.pollPanel();
    await sandbox.driver.pollMetrics();
    sandbox.driver.render();
    assert.equal(elements.panelHistoryCache.hidden,false);
    assert.equal(value('panelHistoryPending'),'12 / 180');
    assert.equal(value('panelHistoryReplayed'),'7');
    assert.equal(value('panelHistoryDropped'),'2');
    assert(!apply.disabled);

    // Returning to a background tab cannot approve a cached command.
    document.hidden = true;
    listeners.visibilitychange();
    document.hidden = false;
    listeners.visibilitychange();
    assert.equal(value('wifiPill'), '网络未知');
    assert(apply.disabled);
    await sandbox.load();
    await sandbox.driver.pollPanel();
    await sandbox.driver.pollVision();
    sandbox.driver.render();
    assert.equal(value('panelVisionBadge'), '已识别 s1');
    assert.equal(value('panelVisionSummary'), '熟人匹配 · s1');
    assert(!apply.disabled);

    // Even with an HTTP result outstanding, age-based rendering expires a
    // status previously considered online. No fetch reorders the cached data.
    tick += 10001;
    sandbox.driver.render();
    assert.equal(value('wifiPill'), '网络未知');
    assert.equal(value('panelMqtt'), 'MQTT 未知');
    assert(apply.disabled);
})().catch(error => { console.error(error);process.exitCode = 1; });
