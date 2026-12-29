import { useState } from 'react';
import { BarChart3, Radio, Settings2, Wifi } from 'lucide-react';
import { apiRequest } from '../api';
import type { WifiProbeSnapshot } from '../types';

interface WifiProbeTabProps {
  deviceId: string;
  csrfToken: string;
  snapshot: WifiProbeSnapshot | null;
  onRefresh: () => void;
}

export function WifiProbeTab({
  deviceId,
  csrfToken,
  snapshot,
  onRefresh,
}: WifiProbeTabProps) {
  const [enabled, setEnabled] = useState(true);
  const [intervalSec, setIntervalSec] = useState(60);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ text: string; ok: boolean } | null>(null);

  const triggerScan = async () => {
    setBusy(true);
    try {
      await apiRequest(
        `/api/wifi/${encodeURIComponent(deviceId)}/scan`,
        { method: 'POST' },
        csrfToken,
      );
      setMsg({ text: '已下发异步扫描指令，结果即将通过 SSE 实时更新', ok: true });
      setTimeout(onRefresh, 1800);
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '触发扫描失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  const saveConfig = async () => {
    setBusy(true);
    try {
      await apiRequest(
        `/api/wifi/${encodeURIComponent(deviceId)}/config`,
        {
          method: 'POST',
          body: JSON.stringify({ enabled, intervalSec }),
        },
        csrfToken,
      );
      setMsg({
        text: `扫描配置已下发 (${enabled ? `${intervalSec}s` : '已暂停'})`,
        ok: true,
      });
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '更新扫描配置失败',
        ok: false,
      });
    } finally {
      setBusy(false);
    }
  };

  const dist = snapshot?.channelDistribution || {};
  const channels = Array.from({ length: 13 }, (_, i) => i + 1);
  const maxCount = Math.max(1, ...channels.map((ch) => dist[String(ch)] || 0));

  const hist = snapshot?.rssiHistory || [];
  let rssiSvg = null;
  if (hist.length > 1) {
    const pts = hist
      .map((p, idx) => {
        const x = (idx / (hist.length - 1)) * 380 + 10;
        const clamped = Math.max(-100, Math.min(-30, p.rssi));
        const y = 90 - ((clamped + 100) / 70) * 80;
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(' ');
    rssiSvg = (
      <polyline fill="none" stroke="#43e3ae" strokeWidth="2.5" points={pts} />
    );
  } else {
    rssiSvg = (
      <text x="200" y="54" fill="#7584a2" textAnchor="middle" fontSize="12">
        收集信号趋势数据中…
      </text>
    );
  }

  const aps = snapshot?.aps || [];

  return (
    <div className="grid">
      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <Wifi size={18} /> 已连接 Wi-Fi 信号趋势
          </span>
          <span className="hinttag">
            {snapshot?.scannedAt
              ? new Date(snapshot.scannedAt).toLocaleTimeString()
              : '未上报'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">当前 SSID</span>
          <span className="val">{snapshot?.connectedSsid || '—'}</span>
        </div>
        <div className="stat-row">
          <span className="key">实时 RSSI / 频道</span>
          <span className="val">
            {snapshot?.connectedRssi != null
              ? `${snapshot.connectedRssi} dBm`
              : '—'}
            {snapshot?.connectedChannel
              ? ` · CH ${snapshot.connectedChannel}`
              : ''}
          </span>
        </div>
        <div style={{ marginTop: 14 }}>
          <svg
            viewBox="0 0 400 100"
            style={{
              width: '100%',
              height: 100,
              background: 'rgba(255,255,255,.02)',
              border: '1px solid var(--line)',
              borderRadius: 12,
            }}
          >
            {rssiSvg}
          </svg>
        </div>

        <div
          className="btn-row"
          style={{ gridTemplateColumns: '1fr 1fr', marginTop: 16 }}
        >
          <button
            type="button"
            className="button"
            disabled={busy}
            onClick={triggerScan}
          >
            <Radio size={15} /> 立即扫描周边热点
          </button>
          <button
            type="button"
            className="button secondary"
            disabled={busy}
            onClick={saveConfig}
          >
            <Settings2 size={15} /> 更新周期扫描配置
          </button>
        </div>
        <div
          className="field"
          style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 12 }}
        >
          <div>
            <label htmlFor="probeEnabled">周期扫描</label>
            <select
              id="probeEnabled"
              value={enabled ? 'true' : 'false'}
              onChange={(e) => setEnabled(e.target.value === 'true')}
            >
              <option value="true">开启</option>
              <option value="false">暂停</option>
            </select>
          </div>
          <div>
            <label htmlFor="probeInterval">间隔（秒）</label>
            <input
              id="probeInterval"
              type="number"
              min={15}
              max={3600}
              value={intervalSec}
              onChange={(e) =>
                setIntervalSec(Number.parseInt(e.target.value || '60', 10))
              }
            />
          </div>
        </div>
        {msg && (
          <div className={`message ${msg.ok ? 'good' : ''}`}>{msg.text}</div>
        )}
      </div>

      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <BarChart3 size={18} /> 2.4GHz 频道分布 (CH 1～13)
          </span>
          <span className="hinttag">{`${snapshot?.totalFound ?? '—'} 个热点`}</span>
        </div>
        <div className="bars">
          {channels.map((ch) => {
            const count = dist[String(ch)] || 0;
            const height = Math.max(4, Math.round((count / maxCount) * 82));
            return (
              <div key={ch} className="bar-col">
                <span className="tiny muted">{count || ''}</span>
                <div className="bar-fill" style={{ height: `${height}px` }} />
                <span className="tiny muted">{ch}</span>
              </div>
            );
          })}
        </div>
      </div>

      <div className="card full">
        <div className="card-title">
          <span>周边可见 Wi-Fi 热点列表</span>
          <span className="hinttag">异步扫描 · 零堆驻留</span>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>SSID</th>
                <th>BSSID (MAC)</th>
                <th>信号强度 (RSSI)</th>
                <th>频道</th>
                <th>加密方式</th>
              </tr>
            </thead>
            <tbody>
              {aps.length === 0 ? (
                <tr>
                  <td colSpan={5} className="muted">
                    等待设备上报扫描数据...
                  </td>
                </tr>
              ) : (
                aps.map((ap, i) => (
                  <tr key={`${ap.bssid}-${i}`}>
                    <td>
                      <b>{ap.ssid || '<隐藏网络>'}</b>
                    </td>
                    <td className="tiny">{ap.bssid || '—'}</td>
                    <td>{ap.rssi != null ? `${ap.rssi} dBm` : '—'}</td>
                    <td>{ap.channel != null ? `CH ${ap.channel}` : '—'}</td>
                    <td>
                      <span className="hinttag">
                        {ap.encryption || 'UNKNOWN'}
                      </span>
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
