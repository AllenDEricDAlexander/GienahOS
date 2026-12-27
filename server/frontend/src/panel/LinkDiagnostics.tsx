import { useEffect, useMemo, useState } from 'react';
import type { LinkMetrics, LinkState } from './types';
import { sameSession } from './types';
import { bytes, clock, count, fixed, hexId } from './presentation';
import { Metric, Metrics, Pairs } from './PanelTelemetry';

interface LinkPoint {
  receivedAt: string;
  metrics: LinkMetrics | null;
  stale: boolean;
}

function rate(previous: LinkMetrics | null, current: LinkMetrics | null, field: 'rxBytes' | 'txBytes') {
  if (!previous || !current || !sameSession(previous, current)) return null;
  const ms = (current.gatewayTick - previous.gatewayTick) >>> 0;
  const delta = current[field] - previous[field];
  return ms > 0 && ms <= 10000 && delta >= 0 ? delta * 1000 / ms : null;
}

/** The API supplies cumulative counters. Compute only within a single session,
 * and break the trend on reconnect so counter reset cannot imply a negative rate. */
export function useLinkObservations(link: LinkState | null, stale: boolean): LinkPoint[] {
  const [points, setPoints] = useState<LinkPoint[]>([]);
  useEffect(() => {
    if (!link?.receivedAt) return;
    const point: LinkPoint = { receivedAt: link.receivedAt, metrics: link.metrics, stale };
    setPoints(previous => {
      const last = previous.at(-1);
      if (last?.receivedAt === point.receivedAt) {
        if (last.stale === point.stale) return previous;
        return [...previous.slice(0, -1), point];
      }
      return [...previous.slice(-119), point];
    });
  }, [link, stale]);
  return points;
}

function LinkTrace({ points, stale }: { points: LinkPoint[]; stale: boolean }) {
  const traces = useMemo(() => {
    const times = points.map(point => Date.parse(point.receivedAt));
    const first = times[0] ?? 0;
    const span = Math.max(1000, (times.at(-1) ?? first) - first);
    return ([
      { name: 'RTT', unit: 'ms', color: 'var(--panel-blue)', pick: (point: LinkPoint) => point.metrics?.rttMs ?? null },
      { name: 'RX 吞吐', unit: 'B/s', color: 'var(--panel-green)', pick: (point: LinkPoint, previous: LinkPoint | undefined) =>
        rate(previous?.stale ? null : previous?.metrics ?? null, point.metrics, 'rxBytes') },
      { name: 'TX 吞吐', unit: 'B/s', color: '#b2a9eb', pick: (point: LinkPoint, previous: LinkPoint | undefined) =>
        rate(previous?.stale ? null : previous?.metrics ?? null, point.metrics, 'txBytes') },
    ]).map(trace => {
      const values = points.map((point, index) => point.stale ? null : trace.pick(point, points[index - 1]));
      const valid = values.filter((value): value is number => value != null);
      const high = Math.max(0, ...valid);
      const segments: string[][] = [];
      let segment: string[] = [];
      for (let i = 0; i < points.length; i++) {
        const current = points[i].metrics;
        const previous = points[i - 1]?.metrics;
        const value = values[i];
        const gap = previous && current && (!sameSession(previous, current) || times[i] - times[i - 1] > 6000);
        if (gap || value == null) {
          if (segment.length) segments.push(segment);
          segment = [];
        }
        if (value != null) segment.push(
          (2 + (times[i] - first) / span * 316).toFixed(1) + ',' + (34 - value / Math.max(1, high) * 30).toFixed(1),
        );
      }
      if (segment.length) segments.push(segment);
      return { ...trace, latest: values.at(-1) ?? null, high, segments };
    });
  }, [points]);

  return <section className="panel-section">
    <div className="panel-section-heading">
      <div><h2>通信趋势</h2><p>当前浏览器会话中采集 · 最多 120 组</p></div>
      <span className={stale ? "panel-tone-warn" : "panel-last-updated"}>{stale ? "末次观测 · " : ""}{points.length} 组</span>
    </div>
    {traces.map(trace => <div className="link-trace" key={trace.name}>
      <div>
        <span>{trace.name}</span>
        <strong>{fixed(trace.latest, 1)} <small>{trace.unit}</small></strong>
      </div>
      <div className="link-trace-plot">
        {trace.segments.length ? <svg viewBox="0 0 320 38" preserveAspectRatio="none" role="img" aria-label={trace.name + ' 最近趋势'}>
          <path d="M0 35H320" stroke="var(--panel-chart-grid)"/>
          {trace.segments.map((segment, index) => segment.length === 1
            ? <circle key={index} cx={segment[0].split(',')[0]} cy={segment[0].split(',')[1]} fill={trace.color} r="2"/>
            : <polyline key={index} points={segment.join(' ')} stroke={trace.color} fill="none" strokeWidth="1.8"
                vectorEffect="non-scaling-stroke" strokeLinejoin="round"/>)}
        </svg> : <span>等待有效观测</span>}
      </div>
      <span className="link-trace-ceiling">{trace.segments.length ? '峰值 ' + fixed(trace.high) : '—'}</span>
    </div>)}
    <p className="panel-chart-note">吞吐量由同一会话内的字节计数计算；网关重启、掉线及采样间隔过长时断开。</p>
  </section>;
}

export function LinkDiagnostics({ link, points, stale, error }: {
  link: LinkState | null; points: LinkPoint[]; stale: boolean; error: string | null;
}) {
  const m = link?.metrics;
  const panel = m?.panel;
  return <div className="panel-stack">
    <section className="panel-section">
      <div className="panel-section-heading">
        <div><h2>UART 通信概况</h2><p>115200 8N1 · COBS / CRC16</p></div>
        <span className={stale ? 'panel-tone-warn' : 'panel-last-updated'}>{error ? '同步失败' : stale ? '末次上报' : clock(link?.receivedAt)}</span>
      </div>
      <Metrics label="串口异常计数">
        <Metric label="往返时间 / 峰值" value={m ? count(m.rttMs) + ' / ' + count(m.rttMaxMs) : '—'} unit="ms"/>
        <Metric label="CRC / 格式错" value={m ? count(m.crcErrors) + ' / ' + count(m.formatErrors) : '—'}/>
        <Metric label="重试 / 超时" value={m ? count(m.retries) + ' / ' + count(m.timeouts) : '—'}/>
        <Metric label="接收溢出" value={count(m?.rxOverflow)} hint={m ? '接收队列峰值 ' + count(m.rxHighWater) : undefined}/>
      </Metrics>
    </section>
    <div className="panel-two-col">
      <LinkTrace points={points} stale={stale}/>
      <section className="panel-section">
        <div className="panel-section-heading"><h2>{stale ? "末次会话" : "当前会话"}</h2></div>
        <Pairs rows={[
          ['网关 Boot ID', hexId(m?.gatewayBoot)],
          ['面板 Boot ID', hexId(m?.panelBoot)],
          ['会话编号', count(m?.session)],
          ['网关累计 RX 字节', bytes(m?.rxBytes)],
          ['网关累计 TX 字节', bytes(m?.txBytes)],
          ['网关断开次数', count(m?.disconnects)],
          ['网关日志丢弃数', count(m?.logDrops)],
          ...(m?.historyCapacity ? [
            ['待补估计 / 缓存容量', count(m.historyPending) + ' / ' + count(m.historyCapacity)],
            ['已补传采样', count(m.historyReplayed)],
            ['无法补传样本（估计）', <span className={(m.historyDropped ?? 0) > 0 ? 'panel-tone-warn' : undefined}>{count(m.historyDropped)}</span>],
          ] as [string, React.ReactNode][] : []),
        ]}/>
      </section>
    </div>
    <section className="panel-section">
      <div className="panel-section-heading">
        <div><h2>端点通信计数</h2><p>每列由对应 MCU 独立统计</p></div>
      </div>
      <div className="table-wrap panel-table-wrap">
        <table className="panel-table">
          <thead><tr><th scope="col">累计指标</th><th scope="col">ESP8266 网关</th><th scope="col">STM32 面板</th></tr></thead>
          <tbody>{([
            ['发送帧', m?.txFrames, panel?.txFrames],
            ['接收帧', m?.rxFrames, panel?.rxFrames],
            ['CRC 错误', m?.crcErrors, panel?.crcErrors],
            ['格式错误', m?.formatErrors, panel?.formatErrors],
            ['接收溢出', m?.rxOverflow, panel?.rxOverflow],
            ['旧帧拒绝', m?.stale, panel?.stale],
            ['命令重试', m?.retries, null],
            ['命令超时', m?.timeouts, null],
            ['收到重复命令', null, panel?.duplicates],
            ['应用命令', null, panel?.applied],
          ] as const).map(([label, gateway, local]) =>
            <tr key={label}><th scope="row">{label}</th><td>{count(gateway)}</td><td>{count(local)}</td></tr>)}</tbody>
        </table>
      </div>
    </section>
  </div>;
}
