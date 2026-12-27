import { memo, useMemo, useState } from 'react';
import { sameSession, type PanelHistoryPoint } from './types';
import { clock } from './presentation';
import { TelemetryPlot, type PlotPoint, type PlotSeries } from './TelemetryPlot';

type TrendKey = 'temperature' | 'light' | 'brightness';
interface Series extends PlotSeries {
  read: (point: PanelHistoryPoint) => number | null | undefined;
}
interface Trend {
  label: string;
  unit: string;
  series: Series[];
}

const trends: Record<TrendKey, Trend> = {
  temperature: {
    label: '双温度', unit: '°C',
    series: [
      { label: 'MCU', color: 'var(--panel-blue)', read: p => p.sample?.mcuCentiC == null ? null : p.sample.mcuCentiC / 100 },
      { label: 'MPU6050', color: 'var(--panel-green)', read: p => p.sample?.mpuCentiC == null ? null : p.sample.mpuCentiC / 100 },
    ],
  },
  light: {
    label: '光照', unit: '%',
    series: [{ label: '相对光照', color: 'var(--panel-green)', read: p => p.sample?.lightPct }],
  },
  brightness: {
    label: '点阵亮度', unit: '%',
    series: [{ label: '点阵设定值', color: 'var(--panel-blue)', read: p => p.sample?.brightness }],
  },
};

const timeOf = (point: PanelHistoryPoint) => Date.parse(point.sampledAt ?? point.receivedAt);

// An outage marker records a transport event, not a missing sensor value
// once samples immediately on both sides have actually been recovered.
function keepPoint(point: PanelHistoryPoint, index: number, page: PanelHistoryPoint[]) {
  if (!point.transportGap) return true;
  const a = page[index - 1], b = page[index + 1];
  if (!a?.sample || !b?.sample || !(a.backfilled || b.backfilled)) return true;
  return !sameSession(a, point) || !sameSession(b, point) ||
    !(Math.abs(timeOf(a) - timeOf(b)) <= 2000);
}

export const HistoryChart = memo(function HistoryChart({ history, error, updatedAt, stale }: {
  history: PanelHistoryPoint[];
  error: string | null;
  updatedAt: number | null;
  stale: boolean;
}) {
  const [kind, setKind] = useState<TrendKey>('temperature');
  const trend = trends[kind];
  const points = useMemo<PlotPoint[]>(() => history.filter(keepPoint).map(point => ({
    id: point.id, time: timeOf(point), identity: point, gap: !point.online,
    readings: trend.series.map(series => {
      const value = point.online ? series.read(point) : null;
      return value == null ? null : { value };
    }),
  })).filter(point => Number.isFinite(point.time))
    .sort((a, b) => a.time - b.time || a.id - b.id), [history, trend]);

  const backfilledCount = history.filter(point => point.backfilled && point.sample != null).length;

  return <section className="panel-section history-card">
    <div className="panel-section-heading">
      <div>
        <h2>传感器趋势</h2>
        <p>{points.length ? '最近 ' + points.length + ' 条采样 · ' + trend.unit : '历史采样 · ' + trend.unit}</p>
      </div>
      <div className="panel-segmented" aria-label="趋势指标">
        {(Object.keys(trends) as TrendKey[]).map(key => <button key={key} type="button"
          aria-pressed={key === kind} onClick={() => setKind(key)}>{trends[key].label}</button>)}
      </div>
    </div>
    <TelemetryPlot points={points} series={trend.series} gapAfterMs={4000}
      minimumWindowMs={2000} minimumRange={4} percentage={kind !== 'temperature'}
      label={trend.label} formatTime={time => clock(new Date(time).toISOString())}
      emptyLabel={error ? '历史数据同步失败' : updatedAt == null ? '正在读取历史采样' : '等待有效历史数据'}/>
    {(error || stale) && <p className="panel-tone-warn panel-chart-note">
      {error ? '同步中断，保留历史' : '采样已陈旧'}
    </p>}
    <p className="panel-chart-note">
      {points.length > 0 && points.length < 5
        ? '采样刚开始，单点表示一次读数。连续采样后显示趋势。'
        : '按采样时间绘制，缺采及会话切换处断开。'}
    </p>
    {backfilledCount > 0 && <p className="panel-chart-note">本页含 {backfilledCount} 条补传采样，时间根据面板运行时钟估算。</p>}
  </section>;
});
