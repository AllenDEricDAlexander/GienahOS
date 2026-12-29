import type { PanelIdentity } from './types';
import { sameSession } from './types';
import { fixed } from './presentation';

export interface PlotReading {
  value: number;
  min?: number;
  max?: number;
}

export interface PlotPoint {
  id: number;
  time: number;
  identity: PanelIdentity;
  gap: boolean;
  readings: (PlotReading | null)[];
}

export interface PlotSeries {
  label: string;
  color: string;
}

interface Props {
  points: PlotPoint[];
  series: PlotSeries[];
  gapAfterMs: number;
  minimumWindowMs: number;
  minimumRange: number;
  percentage?: boolean;
  emptyLabel: string;
  label: string;
  formatTime: (time: number) => string;
}

const width = 640;
const height = 160;

function segments(points: PlotPoint[], index: number, gapAfter: number,
  x: (time: number) => number, y: (value: number) => number) {
  const runs: [number, number][][] = [];
  let run: [number, number][] = [];
  for (let i = 0; i < points.length; i++) {
    const point = points[i];
    const prior = points[i - 1];
    const reading = point.readings[index];
    const gap = point.gap || (prior && (
      prior.gap || point.time - prior.time > gapAfter || !sameSession(prior.identity, point.identity)
    ));
    if (gap || !reading) {
      if (run.length) runs.push(run);
      run = [];
    }
    if (reading) run.push([x(point.time), y(reading.value)]);
  }
  if (run.length) runs.push(run);
  return runs;
}

/** Share axis and session-gap semantics between recent raw and minute history.
 * Aggregate observations may have an additional min/max range at each point.
 */
export function TelemetryPlot({
  points, series, gapAfterMs, minimumWindowMs, minimumRange,
  percentage, emptyLabel, label, formatTime,
}: Props) {
  const measured = points.flatMap(point => point.readings.flatMap(r =>
    r ? [r.min ?? r.value, r.max ?? r.value, r.value] : [],
  ));
  if (!measured.length) {
    return <div className="panel-chart" role="img" aria-label={label + ' 暂无有效历史数据'}>
      <div className="panel-chart-empty">{emptyLabel}</div>
    </div>;
  }
  const highObserved = Math.max(...measured);
  const lowObserved = Math.min(...measured);
  const observedRange = Math.max(minimumRange, highObserved - lowObserved);
  const step = Math.pow(10, Math.floor(Math.log10(observedRange))) / 2;
  const low = percentage ? 0 : Math.floor((lowObserved - observedRange * .08) / step) * step;
  const high = percentage ? 100 : Math.max(low + minimumRange, Math.ceil((highObserved + observedRange * .08) / step) * step);
  const end = points.at(-1)?.time ?? 0;
  const start = Math.min(points[0]?.time ?? end, end - minimumWindowMs);
  const window = Math.max(1, end - start);
  const y = (value: number) => Math.max(3, Math.min(height - 3, height * (high - value) / (high - low)));
  const x = (time: number) => 3 + (width - 6) * (time - start) / window;
  const ticks = Array.from({ length: 5 }, (_, i) => high - (high - low) * i / 4);

  return <>
    <div className="panel-chart" role="img" aria-label={label + ' 历史趋势，共 ' + points.length + ' 组记录'}>
      <div className="panel-y-axis">{ticks.map((tick, i) => <span key={i}>
        {fixed(tick, Number.isInteger(tick) ? 0 : observedRange < 1 ? 2 : 1)}
      </span>)}</div>
      <svg viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" aria-hidden="true">
        {ticks.map((_, i) => <line key={i} x1="0" x2={width} y1={i * (height - 1) / 4} y2={i * (height - 1) / 4}
          stroke="var(--panel-chart-grid)" strokeWidth="1" vectorEffect="non-scaling-stroke"/>)}
        {series.map((item, index) => <g key={item.label}>
          {points.map(point => {
            const value = point.readings[index];
            return value?.min != null && value.max != null && value.min !== value.max
              ? <line key={point.id} x1={x(point.time)} x2={x(point.time)}
                  y1={y(value.min)} y2={y(value.max)} stroke={item.color}
                  strokeOpacity=".45" strokeWidth="3" vectorEffect="non-scaling-stroke"/> : null;
          })}
          {segments(points, index, gapAfterMs, x, y).map((segment, i) => segment.length > 1
            ? <polyline key={i} fill="none" stroke={item.color} strokeWidth="2" strokeLinejoin="round"
                vectorEffect="non-scaling-stroke" points={segment.map(([px, py]) => px + ',' + py).join(' ')}/>
            : <circle key={i} fill={item.color} cx={segment[0][0]} cy={segment[0][1]} r="3"/>)}
        </g>)}
      </svg>
      <div className="panel-x-axis">{[start, start + window / 2, end].map((time, i) =>
        <span key={i}>{formatTime(time)}</span>)}</div>
    </div>
    <div className="panel-chart-legend">
      {series.map(item => <span key={item.label}><i style={{ background: item.color }}/>{item.label}</span>)}
    </div>
  </>;
}
