import { useState } from 'react';
import {
  Activity,
  Lightbulb,
  Power,
  RefreshCw,
  Server,
  ShieldAlert,
  Terminal,
} from 'lucide-react';
import { apiRequest, fmtKb, formatRuntimeLabel } from '../api';
import type {
  CommandRecord,
  DeviceStatus,
  DeviceVisitsResponse,
  EventRecord,
} from '../types';

interface ControlTabProps {
  deviceId: string;
  csrfToken: string;
  canSend: boolean;
  status: DeviceStatus | null;
  visits: DeviceVisitsResponse | null;
  commands: CommandRecord[];
  events: EventRecord[];
  onRefresh: () => void;
}

const LED_MODES = [
  { key: 'ON', label: '常亮' },
  { key: 'OFF', label: '关闭' },
  { key: 'SLOW_BLINK', label: '慢闪' },
  { key: 'FAST_BLINK', label: '快闪' },
  { key: 'BREATHE', label: '呼吸' },
  { key: 'SOS', label: 'SOS' },
] as const;

export function ControlTab({
  deviceId,
  csrfToken,
  canSend,
  status,
  visits,
  commands,
  events,
  onRefresh,
}: ControlTabProps) {
  const [feedback, setFeedback] = useState<{ text: string; ok: boolean } | null>(
    null,
  );
  const [busy, setBusy] = useState(false);

  const sendLed = async (action: string) => {
    setBusy(true);
    try {
      const rec = await apiRequest<CommandRecord>(
        `/api/devices/${encodeURIComponent(deviceId)}/led`,
        { method: 'POST', body: JSON.stringify({ action }) },
        csrfToken,
      );
      setFeedback({
        text: `灯效指令 ${rec.commandId} (${action}) 已发送`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setFeedback({
        text: err instanceof Error ? err.message : '指令下发失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  const runSelfTest = async () => {
    setBusy(true);
    try {
      const rec = await apiRequest<CommandRecord>(
        `/api/devices/${encodeURIComponent(deviceId)}/self-test`,
        { method: 'POST' },
        csrfToken,
      );
      setFeedback({
        text: `自检指令 ${rec.commandId} 已下发，请查看下方 ACK 与事件日志`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setFeedback({
        text: err instanceof Error ? err.message : '自检下发失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  const syncDiagnostics = async () => {
    setBusy(true);
    try {
      const rec = await apiRequest<CommandRecord>(
        `/api/devices/${encodeURIComponent(deviceId)}/diagnostics/refresh`,
        { method: 'POST' },
        csrfToken,
      );
      setFeedback({
        text: `已请求即时遥测快照 (${rec.commandId})`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setFeedback({
        text: err instanceof Error ? err.message : '诊断采集下发失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  const rebootDevice = async () => {
    if (!window.confirm(`确认要远程重启设备 ${deviceId} 吗？`)) return;
    setBusy(true);
    try {
      const rec = await apiRequest<CommandRecord>(
        `/api/devices/${encodeURIComponent(deviceId)}/reboot`,
        { method: 'POST' },
        csrfToken,
      );
      setFeedback({
        text: `重启指令 ${rec.commandId} 已发送，等待设备确认`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setFeedback({
        text: err instanceof Error ? err.message : '重启指令下发失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="grid">
      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <Lightbulb size={18} /> LED 灯效引擎
          </span>
          <span className="hinttag">{status?.ledState || '—'}</span>
        </div>
        <p className="subhead">
          {canSend ? '支持常亮、关闭、慢闪、快闪、呼吸与 SOS。' : '网关状态未确认，暂停远程操作。'}
        </p>
        <div className="btn-row">
          {LED_MODES.map((m) => (
            <button
              key={m.key}
              type="button"
              disabled={busy || !canSend}
              className={`button secondary ${status?.ledState === m.key ? 'active' : ''}`}
              onClick={() => sendLed(m.key)}
            >
              {m.label}
            </button>
          ))}
        </div>
        <div className="btn-row" style={{ marginTop: 16 }}>
          <button
            type="button"
            className="button"
            disabled={busy || !canSend}
            onClick={runSelfTest}
          >
            <ShieldAlert size={15} /> 设备自检
          </button>
          <button
            type="button"
            className="button secondary"
            disabled={busy || !canSend}
            onClick={syncDiagnostics}
          >
            <RefreshCw size={15} /> 刷新诊断
          </button>
          <button
            type="button"
            className="button danger"
            disabled={busy || !canSend}
            onClick={rebootDevice}
          >
            <Power size={15} /> 远程重启
          </button>
        </div>
        {feedback && (
          <div className={`message ${feedback.ok ? 'good' : ''}`}>
            {feedback.text}
          </div>
        )}
      </div>

      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <Server size={18} /> 设备运行状态
          </span>
          <span className="hinttag">{status?.firmwareTag || '—'}</span>
        </div>
        <div className="stat-row">
          <span className="key">设备 ID / 硬件型号</span>
          <span className="val">
            {status ? `${status.deviceId} (${status.targetModel})` : deviceId}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">运行架构 / 主频</span>
          <span className="val">
            {status
              ? `${formatRuntimeLabel(status.runtimeMode)}${
                  status.cpuFreqMHz ? ` @ ${status.cpuFreqMHz} MHz` : ''
                }`
              : '—'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">当前 Boot ID</span>
          <span className="val tiny">
            {status?.bootId || visits?.currentBootId || '—'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">当前会话 / 累计访问</span>
          <span className="val">
            {visits ? `${visits.sessionVisits} / ${visits.totalVisits}` : '—'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">可用 OTA 槽容量</span>
          <span className="val">
            {status?.freeSketchSpace ? fmtKb(status.freeSketchSpace, 0) : '—'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">最近上线时间</span>
          <span className="val tiny">
            {status?.lastOnlineAt
              ? new Date(status.lastOnlineAt).toLocaleString()
              : '—'}
          </span>
        </div>
      </div>

      <div className="card full">
        <div className="card-title">
          <span className="title-left">
            <Terminal size={18} /> 指令执行与 ACK 记录
          </span>
          <span className="hinttag">最近 20 条</span>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>Command ID</th>
                <th>类型</th>
                <th>动作</th>
                <th>执行状态</th>
                <th>实际 LED</th>
                <th>消息</th>
                <th>时间</th>
              </tr>
            </thead>
            <tbody>
              {commands.length === 0 ? (
                <tr>
                  <td colSpan={7} className="muted">
                    暂无指令记录
                  </td>
                </tr>
              ) : (
                commands.map((c) => (
                  <tr key={c.commandId}>
                    <td className="tiny">{c.commandId}</td>
                    <td>{c.type}</td>
                    <td>{c.action || '—'}</td>
                    <td>
                      <span
                        className={`pill ${c.status === 'FAILED' ? 'off' : c.status !== 'ACKED' && c.status !== 'SUCCESS' ? 'pending' : ''}`}
                      >
                        {c.status}
                      </span>
                    </td>
                    <td>{c.actualLedState || '—'}</td>
                    <td className="tiny">{c.message || '—'}</td>
                    <td className="tiny">
                      {new Date(c.issuedAt).toLocaleTimeString()}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>

      <div className="card full">
        <div className="card-title">
          <span className="title-left">
            <Activity size={18} /> 设备事件日志
          </span>
          <span className="hinttag">启动 / 重连 / 指令 / 自检 / OTA</span>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>级别</th>
                <th>分类</th>
                <th>固件版本</th>
                <th>内容</th>
                <th>时间</th>
              </tr>
            </thead>
            <tbody>
              {events.length === 0 ? (
                <tr>
                  <td colSpan={5} className="muted">
                    暂无事件日志
                  </td>
                </tr>
              ) : (
                events.map((ev, i) => (
                  <tr key={`${ev.recordedAt}-${i}`}>
                    <td>
                      <span
                        className={`pill ${
                          ev.level === 'WARN' || ev.level === 'ERROR' ? 'off' : ''
                        }`}
                      >
                        {ev.level}
                      </span>
                    </td>
                    <td>{ev.category}</td>
                    <td className="tiny">{ev.firmwareVersion || '—'}</td>
                    <td>{ev.message}</td>
                    <td className="tiny">
                      {new Date(ev.recordedAt).toLocaleTimeString()}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
