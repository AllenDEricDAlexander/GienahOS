import { useState } from 'react';
import { Cpu, Database, HardDrive, LineChart, RefreshCw } from 'lucide-react';
import { apiRequest, fmtKb, fmtUptime, formatRuntimeLabel } from '../api';
import type { CommandRecord, DiagnosticsSnapshot, OtaJobView } from '../types';

interface DiagnosticsTabProps {
  deviceId: string;
  csrfToken: string;
  snapshot: DiagnosticsSnapshot | null;
  latestOtaJob: OtaJobView | null;
  onRefresh: () => void;
}

export function DiagnosticsTab({
  deviceId,
  csrfToken,
  snapshot,
  latestOtaJob,
  onRefresh,
}: DiagnosticsTabProps) {
  const [msg, setMsg] = useState<{ text: string; ok: boolean } | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const requestFreshDiagnostics = async () => {
    setRefreshing(true);
    try {
      const rec = await apiRequest<CommandRecord>(
        `/api/devices/${encodeURIComponent(deviceId)}/diagnostics/refresh`,
        { method: 'POST' },
        csrfToken,
      );
      setMsg({
        text: `已向设备下发即时遥测采集指令 (${rec.commandId})`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '采集请求失败',
        ok: false,
      });
    } finally {
      setRefreshing(false);
    }
  };

  const d = snapshot?.current || {};
  const health = snapshot?.health;
  const hist = snapshot?.history || [];

  const freeHeap = d.freeHeap;
  const totalHeap = d.heapTotal;
  const freePct =
    totalHeap != null && totalHeap > 0 && freeHeap != null
      ? Math.max(0, Math.min(100, Math.round((freeHeap * 100) / totalHeap)))
      : null;

  const netParts: string[] = [];
  if (d.ip && d.ip !== '0.0.0.0') netParts.push(d.ip);
  if (d.runtimeMode === 'rtos/qemu') {
    netParts.push('QEMU 有线网络');
  } else {
    if (d.wifiSsid) netParts.push(d.wifiSsid);
    if (d.wifiChannel) netParts.push(`CH ${d.wifiChannel}`);
    if (d.rssi != null) netParts.push(`${d.rssi} dBm`);
  }

  let chartContent = null;
  if (hist.length > 1) {
    const vals = hist.flatMap((p) => [
      p.freeHeap || 0,
      p.minFreeHeap || p.freeHeap || 0,
    ]);
    const minH = Math.max(0, Math.min(...vals) - 1024);
    const maxH = Math.max(...vals) + 1024;
    const span = Math.max(1, maxH - minH);

    const buildPoints = (pick: (pt: (typeof hist)[number]) => number) =>
      hist
        .map((pt, idx) => {
          const x = (idx / (hist.length - 1)) * 372 + 14;
          const y = 134 - ((pick(pt) - minH) / span) * 112;
          return `${x.toFixed(1)},${y.toFixed(1)}`;
        })
        .join(' ');

    chartContent = (
      <>
        <text x="12" y="16" fill="#7584a2" fontSize="10">
          {fmtKb(maxH, 1)}
        </text>
        <text x="12" y="144" fill="#7584a2" fontSize="10">
          {fmtKb(minH, 1)}
        </text>
        <polyline
          fill="none"
          stroke="#43e3ae"
          strokeWidth="1.6"
          strokeDasharray="4 3"
          opacity="0.85"
          points={buildPoints((p) => p.minFreeHeap || p.freeHeap || 0)}
        />
        <polyline
          fill="none"
          stroke="#8b82ff"
          strokeWidth="2.5"
          points={buildPoints((p) => p.freeHeap || 0)}
        />
      </>
    );
  } else {
    chartContent = (
      <text
        x="200"
        y="78"
        fill="#7584a2"
        textAnchor="middle"
        fontSize="12"
      >
        收集内存曲线中（可点击右上角“立即采集诊断”）…
      </text>
    );
  }

  return (
    <div>
      <div className="diag-toolbar">
        <div>
          <span
            className={`hinttag ${
              health?.status === 'WARN' ? 'warn' : health ? 'good' : ''
            }`}
          >
            {health
              ? health.status === 'WARN'
                ? '注意水位'
                : '运行健康'
              : '等待上报'}
          </span>
          <span className="tiny muted" style={{ marginLeft: 10 }}>
            {health?.note || '连接 MQTT 后每 15 秒自动同步，并通过 SSE 实时推送'}
          </span>
        </div>
        <div style={{ display: 'flex', gap: 10, alignItems: 'center' }}>
          <span className="tiny muted">
            最近采集：
            <b>
              {snapshot?.reportedAt
                ? new Date(snapshot.reportedAt).toLocaleTimeString()
                : '—'}
            </b>
          </span>
          <button
            type="button"
            className="button sm"
            disabled={refreshing}
            onClick={requestFreshDiagnostics}
          >
            <RefreshCw size={13} />
            {refreshing ? '采集中…' : '立即采集诊断'}
          </button>
        </div>
      </div>

      {msg && (
        <div
          className={`message ${msg.ok ? 'good' : ''}`}
          style={{ marginBottom: 16 }}
        >
          {msg.text}
        </div>
      )}

      <div className="grid">
        <div className="card">
          <div className="card-title">
            <span className="title-left">
              <Cpu size={18} /> 芯片、时钟与网络链路
            </span>
            <span className="hinttag">{d.runtimeMode ? formatRuntimeLabel(d.runtimeMode) : '架构待上报'}</span>
          </div>
          <div className="stat-row">
            <span className="key">芯片 ID / 硬件平台</span>
            <span className="val">
              {d.chipId ? `${d.chipId} · ` : ''}
              {d.targetModel || '—'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">CPU 主频</span>
            <span className="val">{d.cpuFreqMHz != null ? d.cpuFreqMHz + ' MHz' : '—'}</span>
          </div>
          <div className="stat-row">
            <span className="key">局域网 IP / 网络链路</span>
            <span className="val tiny">
              {netParts.length > 0 ? netParts.join(' · ') : '—'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">运行时间 / 本地页面访问</span>
            <span className="val">
              {d.uptimeMs == null ? '—' : fmtUptime(d.uptimeMs)}
              {d.pageVisits != null ? ` · 本地访问 ${d.pageVisits} 次` : ''}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">最近重启原因</span>
            <span className="val tiny">{d.resetReason || '—'}</span>
          </div>
          <div className="stat-row">
            <span className="key">固件版本 / 构建时间</span>
            <span className="val tiny">
              {`${d.firmwareVersion || '—'} · ${d.buildTime || '—'}`}
            </span>
          </div>
        </div>

        <div className="card">
          <div className="card-title">
            <span className="title-left">
              <Database size={18} /> 双层内存与水位线诊断
            </span>
            <span className="hinttag">
              {d.heapSource === 'sdk-dram'
                ? 'SDK/lwIP DRAM 主堆'
                : d.heapSource === 'rtos-arena'
                  ? 'RTOS 内核主堆'
                  : '系统统一堆'}
            </span>
          </div>
          <div
            className="tiny muted"
            style={{ display: 'flex', justifyContent: 'space-between' }}
          >
            <span>主 DRAM 堆空闲比例</span>
            <b>
              {freePct != null && totalHeap != null && freeHeap != null
                ? `${freePct}% 空闲（已用 ${fmtKb(totalHeap - freeHeap, 1)}）`
                : `${fmtKb(freeHeap, 1)} 空闲`}
            </b>
          </div>
          <div className="meter">
            {freePct != null && <span style={{ width: `${freePct}%` }} />}
          </div>
          <div className="stat-row">
            <span className="key">主堆可用 / 总容量</span>
            <span className="val">
              {totalHeap != null && totalHeap > 0
                ? `${fmtKb(freeHeap, 1)} / ${fmtKb(totalHeap, 1)}`
                : fmtKb(freeHeap, 1)}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">最大连续块 / 碎片率</span>
            <span className="val">
              {`${fmtKb(d.maxFreeBlockSize, 1)} / 碎片 ${
                d.heapFragmentation ?? '—'
              }%`}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">历史最低水位 / 分配失败</span>
            <span className="val">
              {`${
                d.minFreeHeap != null ? fmtKb(d.minFreeHeap, 1) : '—'
              } / 失败 ${d.heapAllocFailures ?? '—'} 次`}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">Rust 内核静态池 (SYSTEM_HEAP)</span>
            <span className="val tiny">
              {d.kernelHeapTotal != null
                ? `${fmtKb(d.kernelHeapFree, 1)} / ${fmtKb(
                    d.kernelHeapTotal,
                    1,
                  )}（活跃对象 ${d.kernelActiveAllocs ?? '—'}）`
                : '未分离（单堆固件）'}
            </span>
          </div>
        </div>

        <div className="card">
          <div className="card-title">
            <span className="title-left">
              <HardDrive size={18} /> 内核调度、外设与 Flash 分区
            </span>
            <span className="hinttag">
              {d.mountedDevices != null
                ? `外设 ${d.onlineDevices ?? '—'}/${d.mountedDevices} 在线`
                : '标准外设'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">任务槽位 / 任务栈总占用</span>
            <span className="val">
              {d.maxTasks != null
                ? `${d.activeTasks ?? '—'} / ${d.maxTasks} 槽${
                    d.taskStackBytes
                      ? ` · 栈 ${fmtKb(d.taskStackBytes, 1)}`
                      : ' · SDK 回调驱动'
                  }`
                : '—'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">上下文切换 / 软件定时器</span>
            <span className="val">
              {d.contextSwitches != null || d.maxTimers != null
                ? `${d.contextSwitches?.toLocaleString() ?? '—'} 次切换 · 定时器 ${
                    d.activeTimers ?? '—'
                  }/${d.maxTimers ?? '—'}`
                : '—'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">空闲睡眠等待 / 看门狗喂狗</span>
            <span className="val">
              {d.idleWaits != null || d.watchdogFeeds != null
                ? `睡眠 ${d.idleWaits?.toLocaleString() ?? '—'} 次 · ${
                    d.runtimeMode === 'sdk' && !d.watchdogFeeds
                      ? 'SDK 托管 WDT'
                      : `喂狗 ${d.watchdogFeeds?.toLocaleString() ?? '—'} 次`
                  }`
                : '—'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">固件大小 / Flash 总量 / OTA 槽</span>
            <span className="val">
              {`${fmtKb(d.sketchSize, 0)} / ${d.flashSize == null ? '—' : (d.flashSize / 1024 / 1024).toFixed(1) + ' MB'} / ${fmtKb(d.freeSketchSpace, 0)}`}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">OTA 暂存偏移 / 当前状态</span>
            <span className="val tiny">
              {d.otaOffset != null
                ? `0x${Number(d.otaOffset).toString(16).toUpperCase()} · ${
                    d.otaStatus || 'IDLE'
                  }`
                : '动态紧邻布局 (eboot)'}
            </span>
          </div>
          <div className="stat-row">
            <span className="key">A/B 配置扇区 / 提交序号</span>
            <span className="val tiny">
              {d.configSector
                ? `乒乓扇区 ${d.configSector} · Seq #${d.configSeq ?? '—'}`
                : '—'}
            </span>
          </div>
        </div>

        <div className="card">
          <div className="card-title">
            <span className="title-left">
              <LineChart size={18} /> 主堆内存与最低水位趋势
            </span>
            <span className="hinttag">最近 30 次上报</span>
          </div>
          <svg
            viewBox="0 0 400 150"
            style={{
              width: '100%',
              height: 150,
              background: 'rgba(255,255,255,.02)',
              border: '1px solid var(--line)',
              borderRadius: 12,
            }}
          >
            {chartContent}
          </svg>
          <div className="chart-legend">
            <span>
              <i className="legend-dot" style={{ background: '#8b82ff' }} />
              当前 Free Heap
            </span>
            <span>
              <i className="legend-dot" style={{ background: '#43e3ae' }} />
              历史最低水位 (Min Free)
            </span>
          </div>
          <div className="stat-row" style={{ marginTop: 10 }}>
            <span className="key">最近一次服务端 OTA 验收</span>
            <span className="val">
              {latestOtaJob
                ? `${latestOtaJob.status} (${latestOtaJob.targetVersion})`
                : '—'}
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}
