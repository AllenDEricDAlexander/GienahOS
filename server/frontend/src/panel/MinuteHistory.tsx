import { useEffect, useMemo, useState } from 'react';
import { ChevronLeft, ChevronRight, RefreshCw } from 'lucide-react';
import { apiRequest } from '../api';
import type { CursorPage, MetricSummary, MinutePoint } from './types';
import { count, dateTime, fixed, hexId } from './presentation';
import { TelemetryPlot, type PlotPoint, type PlotSeries } from './TelemetryPlot';

type TrendKey = 'temperature' | 'light' | 'brightness' | 'heap' | 'tasks' | 'accel' | 'gyro';
interface Series extends PlotSeries {
  read: (point: MinutePoint) => MetricSummary | null | undefined;
  divisor: number;
  digits: number;
}
interface Trend {
  label: string;
  unit: string;
  series: Series[];
  minimumRange: number;
  percentage?: boolean;
}
const colors = ['var(--panel-blue)', 'var(--panel-green)', '#b6a9ed'];
function series(label: string, read: Series['read'], divisor = 1, digits = 1, color = colors[0]): Series {
  return { label, color, read, divisor, digits };
}
const trends: Record<TrendKey, Trend> = {
  temperature: {
    label: '双温度', unit: '°C', minimumRange: 2,
    series: [
      series('MCU', p => p.mcuCentiC, 100, 2),
      series('MPU6050', p => p.mpuCentiC, 100, 2, colors[1]),
    ],
  },
  light: { label: '光照', unit: '%', minimumRange: 100, percentage: true, series: [series('相对光照', p => p.lightPct)] },
  brightness: { label: '点阵亮度', unit: '%', minimumRange: 100, percentage: true, series: [series('亮度设定', p => p.brightness)] },
  heap: {
    label: '堆内存', unit: 'KiB', minimumRange: 2,
    series: [series('已使用', p => p.heapUsed, 1024, 2), series('总容量', p => p.heapTotal, 1024, 2, colors[1])],
  },
  tasks: { label: '任务数', unit: '个', minimumRange: 2, series: [series('任务数', p => p.tasks)] },
  accel: {
    label: '加速度', unit: 'g', minimumRange: .1,
    series: ['X','Y','Z'].map((axis, i) => series(axis, p => p.accelMg?.[i], 1000, 3, colors[i])),
  },
  gyro: {
    label: '角速度', unit: '°/s', minimumRange: 2,
    series: ['X','Y','Z'].map((axis, i) => series(axis, p => p.gyroMdps?.[i], 1000, 2, colors[i])),
  },
};

interface LoadedPage {
  cursor: number | null;
  value: CursorPage<MinutePoint> | null;
  loading: boolean;
  error: string | null;
}
const empty: MinutePoint[] = [];

function formatMinute(time: number) {
  return new Date(time).toLocaleString('zh-CN', { month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', hour12:false });
}

function MetricCell({ point, config }: { point: MinutePoint; config: Series }) {
  const stats = config.read(point);
  const valid = stats != null && stats.count > 0;
  const print = (value: number) => fixed(value / config.divisor, config.digits);
  return <td className="minute-stat">
    <strong>{valid ? print(stats.avg) : '—'}</strong>
    <small>{valid ? print(stats.min) + ' ～ ' + print(stats.max) : '无有效读数'}</small>
    <small>n={valid ? count(stats.count) : '0'} · 缺测 {count(Math.max(0, point.sampleCount - (stats?.count ?? 0)))}</small>
  </td>;
}

/** Requested only when the operator opens historical mode or changes page.
 * High-frequency telemetry notifications never trigger minute-history reads.
 */
export function MinuteHistory({ deviceId, onAuthError }: {
  deviceId: string;
  onAuthError: (error: unknown) => void;
}) {
  const [kind, setKind] = useState<TrendKey>('temperature');
  const [cursors, setCursors] = useState<(number | null)[]>([null]);
  const [reload, setReload] = useState(0);
  const [result, setResult] = useState<LoadedPage | null>(null);
  const cursor = cursors.at(-1) ?? null;
  useEffect(() => {
    let active = true;
    const controller = new AbortController();
    const timer = window.setTimeout(() => controller.abort(), 8000);
    setResult(previous => ({
      cursor, value: previous?.cursor === cursor ? previous.value : null, loading: true, error: null,
    }));
    const path = '/api/devices/' + encodeURIComponent(deviceId) + '/panel/history/minute?limit=60' +
      (cursor == null ? '' : '&before=' + cursor);
    void apiRequest<CursorPage<MinutePoint>>(path, { signal: controller.signal })
      .then(value => {
        if (active) setResult({ cursor, value, loading: false, error: null });
      })
      .catch(error => {
        if (!active) return;
        onAuthError(error);
        setResult(previous => ({
          cursor, value: previous?.cursor === cursor ? previous.value : null,
          loading: false, error: error instanceof Error ? error.message : '无法获取分钟历史',
        }));
      })
      .finally(() => window.clearTimeout(timer));
    return () => {
      active = false;
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [deviceId, cursor, reload, onAuthError]);

  const page = result?.cursor === cursor ? result : null;
  const history = page?.value?.items ?? empty;
  const loading = page == null || page.loading;
  const trend = trends[kind];
  const points = useMemo<PlotPoint[]>(() => history.map(point => ({
    id: point.id, time: Date.parse(point.bucketStart), identity: point, gap: point.gapCount > 0 || point.sampleCount === 0,
    readings: trend.series.map(config => {
      const statistic = config.read(point);
      return statistic && statistic.count > 0 ? {
        value: statistic.avg / config.divisor, min: statistic.min / config.divisor, max: statistic.max / config.divisor,
      } : null;
    }),
  })).filter(p => Number.isFinite(p.time)).sort((a,b) => a.time - b.time || a.id - b.id), [history, trend]);
  const sampleCount = history.reduce((sum, point) => sum + point.sampleCount, 0);
  const gaps = history.reduce((sum, point) => sum + point.gapCount, 0);
  const watchdogs = history.reduce((sum, point) => sum + point.watchdogFailures, 0);
  const next = page?.value?.nextBefore;

  return <section className="panel-section minute-history" aria-label="分钟历史">
    <div className="panel-section-heading">
      <div><h2>分钟历史</h2><p>按采样时间和会话聚合 · 最长保留 30 天 · 当前页最多 60 组</p></div>
      <button type="button" className="button secondary sm" disabled={loading}
        onClick={() => setReload(value => value + 1)}><RefreshCw size={14}/>刷新历史</button>
    </div>
    <div className="minute-toolbar">
      <div className="panel-segmented" aria-label="分钟历史指标">
        {(Object.keys(trends) as TrendKey[]).map(key => <button key={key} type="button"
          aria-pressed={kind === key} onClick={() => setKind(key)}>{trends[key].label}</button>)}
      </div>
      <span className="panel-last-updated">{trend.unit} · 均值 / 极值</span>
    </div>
    <TelemetryPlot points={points} series={trend.series} gapAfterMs={60000}
      minimumWindowMs={120000} minimumRange={trend.minimumRange} percentage={trend.percentage}
      label={trend.label + '分钟聚合'} formatTime={formatMinute}
      emptyLabel={loading ? '正在读取分钟历史' : page?.error ? '无法读取分钟历史' : '当前页无有效分钟采样'}/>
    <p className="panel-chart-note">曲线显示均值，竖线显示当分钟极值。补传样本按估算采样时间归入对应分钟。缺测间隔、断采或启动会话变化时不连线。</p>
    {page?.error && <p className="panel-tone-bad" role="alert">{page.error} · 保留已读取记录</p>}
    <div className="minute-summary">
      <span>本页采样 <b>{count(sampleCount)}</b></span>
      <span title="服务器记录的断采事件数，不代表断线秒数">断采记录 <b className={gaps ? 'panel-tone-warn' : ''}>{count(gaps)}</b></span>
      <span>看门狗异常采样 <b className={watchdogs ? 'panel-tone-bad' : ''}>{count(watchdogs)}</b></span>
    </div>
    <div className="table-wrap panel-table-wrap minute-table-wrap" tabIndex={0} aria-label="分钟历史明细，可滚动查看">
      <table className="panel-table minute-table">
        <thead><tr>
          <th scope="col">分钟（本地时间）</th><th scope="col">启动与会话</th><th scope="col">采样 / 断采</th>
          {trend.series.map(config => <th scope="col" key={config.label}>{config.label}<small>均值 · 最小 ～ 最大 ({trend.unit})</small></th>)}
        </tr></thead>
        <tbody>
          {!history.length && <tr><td className="panel-empty" colSpan={3 + trend.series.length}>{loading ? '正在读取记录' : '暂无分钟记录'}</td></tr>}
          {history.map(point => <tr key={point.id} className={point.gapCount ? 'minute-gap-row' : undefined}>
            <td className="panel-mono" title={dateTime(point.firstReceivedAt) + ' ～ ' + dateTime(point.lastReceivedAt)}>
              {formatMinute(Date.parse(point.bucketStart))}
            </td>
            <td className="panel-mono"><span>{hexId(point.gatewayBoot)} / {hexId(point.panelBoot)}</span><small>会话 {point.session || '—'}</small></td>
            <td>{count(point.sampleCount)} / <span className={point.gapCount ? 'panel-tone-warn' : ''}>{count(point.gapCount)}</span></td>
            {trend.series.map(config => <MetricCell key={config.label} point={point} config={config}/>)}
          </tr>)}
        </tbody>
      </table>
    </div>
    <div className="panel-pagination">
      <span>第 {cursors.length} 页 · {history.length} 组{loading ? ' · 加载中' : ''}</span>
      <div>
        <button type="button" className="button secondary sm" disabled={cursors.length <= 1 || loading}
          onClick={() => setCursors(previous => previous.slice(0,-1))}><ChevronLeft size={15}/>更新页</button>
        <button type="button" className="button secondary sm" disabled={next == null || loading}
          onClick={() => next != null && setCursors(previous => [...previous,next])}>更早页<ChevronRight size={15}/></button>
      </div>
    </div>
  </section>;
}
