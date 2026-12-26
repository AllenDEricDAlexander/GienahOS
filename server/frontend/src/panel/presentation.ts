import type { PanelCommandStatus, PanelSample } from './types';

const numbers = new Intl.NumberFormat('zh-CN');

export function count(value: number | null | undefined): string {
  return value == null ? '—' : numbers.format(value);
}

export function fixed(value: number | null | undefined, digits = 1): string {
  return value == null ? '—' : value.toFixed(digits);
}

export function temp(centiC: number | null | undefined): string {
  return centiC == null ? '—' : (centiC / 100).toFixed(2);
}

export function bytes(value: number | null | undefined): string {
  if (value == null) return '—';
  if (value < 1024) return value + ' B';
  if (value < 1024 * 1024) return (value / 1024).toFixed(1) + ' KiB';
  return (value / 1024 / 1024).toFixed(1) + ' MiB';
}

export function hexId(value: number | null | undefined): string {
  return value == null || value === 0 ? '—' : '0x' + value.toString(16).toUpperCase().padStart(8, '0');
}

export function clock(value: string | null | undefined): string {
  return value ? new Date(value).toLocaleTimeString('zh-CN', { hour12: false }) : '—';
}

export function dateTime(value: string | null | undefined): string {
  return value ? new Date(value).toLocaleString('zh-CN', { hour12: false }) : '—';
}

export function sampleAge(ms: number | null): string {
  if (ms == null) return '等待采样';
  return ms < 1000 ? '刚刚' : ms < 60_000 ? Math.floor(ms / 1000) + ' 秒前' : Math.floor(ms / 60_000) + ' 分钟前';
}

export function modeName(sample: PanelSample | null | undefined) {
  return sample ? (['关闭', '常亮', '流水', '呼吸', '图案'][sample.mode] ?? '未知') : '—';
}

export function commandLabel(status: PanelCommandStatus) {
  const labels: Record<PanelCommandStatus, string> = {
    PENDING: '等待网关', SENT: '等待面板回执', APPLIED: '已应用',
    REJECTED: '面板拒绝', BUSY: '设备忙', OFFLINE: '链路离线',
    UNKNOWN: '结果未确认', CONFLICT: '会话冲突', EXPIRED: '请求已过期',
  };
  return labels[status] ?? status;
}
