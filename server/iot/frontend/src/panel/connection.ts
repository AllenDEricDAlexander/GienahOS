import type { Resource } from '../useConsoleData';
import type { PanelState } from './types';

const API_FRESH_MS = 5000;
const REPORT_FRESH_MS = 4000;

export type GatewayState = 'unknown' | 'offline' | 'waiting' | 'stale' | 'online';
type UartState = 'unknown' | 'offline' | 'stale' | 'online';

export interface PanelConnection {
  apiHealthy: boolean;
  gateway: GatewayState;
  uart: UartState;
  ageMs: number | null;
}

/**
 * MQTT presence alone cannot prove that a gateway is still reporting. A
 * current-connection report and a fresh STM32 sample are independent clocks.
 * The elapsed HTTP request time is counted conservatively, without comparing
 * browser and Server wall clocks.
 */
export function panelConnection(resource: Resource<PanelState>, now: number): PanelConnection {
  const panel = resource.value;
  const elapsed = resource.fetchedAt == null ? null : Math.max(0, now - resource.fetchedAt);
  const ageMs = panel?.sampleAgeMs == null || elapsed == null ? null : panel.sampleAgeMs + elapsed;
  const apiHealthy = !!panel && !resource.error && elapsed != null && elapsed < API_FRESH_MS;
  const result: PanelConnection = { apiHealthy, gateway: 'unknown', uart: 'unknown', ageMs };
  if (!apiHealthy || !panel || elapsed == null) return result;
  if (!panel.gatewayOnline) return { ...result, gateway: 'offline' };

  // Older API versions lack a report age. A fresh valid sample is still
  // sufficient positive proof. Otherwise wait for the updated API/report.
  const reportAge = panel.gatewayReportAgeMs === undefined && panel.online
    ? panel.sampleAgeMs : panel.gatewayReportAgeMs;
  if (reportAge == null) return { ...result, gateway: 'waiting' };
  if (reportAge + elapsed > REPORT_FRESH_MS) return { ...result, gateway: 'stale' };

  if (panel.uartOnline === false) return { ...result, gateway: 'online', uart: 'offline' };
  const uart = panel.online && panel.sample != null && ageMs != null && ageMs <= REPORT_FRESH_MS
    ? 'online' : panel.uartOnline === true ? 'stale' : 'unknown';
  return { ...result, gateway: 'online', uart };
}

export function controlUnavailable(state: PanelConnection): string {
  if (!state.apiHealthy) return '服务器数据同步异常';
  switch (state.gateway) {
    case 'offline': return '网关不可达';
    case 'waiting': return '等待网关上报';
    case 'stale': return '网关上报超时';
    default: return state.uart === 'offline' ? '面板未连接' : '面板采样已过期或未知';
  }
}
