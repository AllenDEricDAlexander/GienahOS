import assert from 'node:assert/strict';
import test from 'node:test';
import fs from 'node:fs';
import vm from 'node:vm';
import ts from 'typescript';

// Transpile the production helper using the frontend's own toolchain. No
// browser, dev server or additional test dependency is needed.
const source = fs.readFileSync(new URL('../src/panel/connection.ts', import.meta.url), 'utf8');
const compiled = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
}).outputText;
const sandbox = { exports: {} };
vm.runInNewContext(compiled, sandbox);
const { panelConnection, controlUnavailable } = sandbox.exports;

const sample = { brightness: 88 };
const panel = {
  supported: true, gatewayOnline: true, gatewayReportAgeMs: 100,
  uartOnline: true, online: true, sampleAgeMs: 150, sample,
  gatewayBoot: 1, panelBoot: 2, session: 3,
};

function classify(patch, options = {}) {
  return panelConnection({
    value: { ...panel, ...patch }, error: options.error ?? null,
    fetchedAt: options.fetchedAt === undefined ? 2000 : options.fetchedAt,
  }, options.now ?? 2100);
}

test('fresh MQTT report and STM32 sample enable remote control', () => {
  const state = classify({});
  assert.equal(state.apiHealthy, true);
  assert.equal(state.gateway, 'online');
  assert.equal(state.uart, 'online');
  assert.equal(state.ageMs, 250);
});

test('MQTT presence with expired reports is not a live gateway', () => {
  const state = classify({ gatewayReportAgeMs: 3900 }, { now: 2101 });
  assert.equal(state.gateway, 'stale');
  assert.equal(state.uart, 'unknown');
  assert.equal(controlUnavailable(state), '网关上报超时');
});

test('explicit UART offline can coexist with a fresh gateway report', () => {
  const state = classify({ uartOnline: false, online: false, sampleAgeMs: 16000 });
  assert.equal(state.gateway, 'online');
  assert.equal(state.uart, 'offline');
  assert.equal(controlUnavailable(state), '面板未连接');
});

test('fresh gateway with aged panel sample reports stale sample only', () => {
  const state = classify({ sampleAgeMs: 3999 });
  assert.equal(state.gateway, 'online');
  assert.equal(state.uart, 'stale');
});

test('new MQTT connection awaits its first report', () => {
  const state = classify({ gatewayReportAgeMs: null, uartOnline: null, online: false });
  assert.equal(state.gateway, 'waiting');
  assert.equal(state.uart, 'unknown');
});

test('known MQTT disconnect and browser API failure have different states', () => {
  assert.equal(classify({ gatewayOnline: false }).gateway, 'offline');
  for (const options of [{ error: 'failed' }, { fetchedAt: 1000, now: 6000 }, { fetchedAt: null }]) {
    const state = classify({}, options);
    assert.equal(state.apiHealthy, false);
    assert.equal(state.gateway, 'unknown');
    assert.equal(state.uart, 'unknown');
  }
  assert.equal(classify({}).uart, 'online', 'fresh response restores control eligibility');
});

test('older API falls back only on positive proof of a fresh panel sample', () => {
  const old = { gatewayReportAgeMs: undefined, uartOnline: undefined };
  assert.equal(classify(old).gateway, 'online');
  assert.equal(classify(old).uart, 'online');
  assert.equal(classify({ ...old, online:false, sampleAgeMs:3000 }).gateway, 'waiting');
});
