import { useEffect, useState } from 'react';
import { Cable, RefreshCw, Radio } from 'lucide-react';
import type { Refresh, Resources } from '../useConsoleData';
import { BrightnessControl } from './BrightnessControl';
import { HistoryChart } from './HistoryChart';
import { MinuteHistory } from './MinuteHistory';
import { LinkDiagnostics, useLinkObservations } from './LinkDiagnostics';
import { PanelRecords, RecentLinkEvents } from './PanelRecords';
import {
  AlarmList, Axes, ChainTopology, GatewayResources, Metric, Metrics,
  PanelResources, PeripheralSnapshot,
} from './PanelTelemetry';
import { clock, temp } from './presentation';
import { emptyLogFilters, type LogFilters, type PanelHistoryPoint, type LinkEventRecord, type PanelCommand } from './types';

export type PanelTab = 'overview' | 'sensors' | 'link' | 'logs';

interface Props {
  activeTab: string;
  deviceId: string;
  csrfToken: string;
  resources: Resources;
  refresh: Refresh;
  onTab: (tab: PanelTab | 'control') => void;
  onAuthError: (error: unknown) => void;
}

function useMonotonicClock(enabled: boolean) {
  const [, tick] = useState(0);
  useEffect(() => {
    if (!enabled) return;
    const timer = window.setInterval(() => tick(value => value + 1), 500);
    return () => window.clearInterval(timer);
  }, [enabled]);
  return performance.now();
}

const noHistory: PanelHistoryPoint[] = [];
const noEvents: LinkEventRecord[] = [];
const noCommands: PanelCommand[] = [];

export function PanelDashboard({ activeTab, deviceId, csrfToken, resources: r, refresh, onTab, onAuthError }: Props) {
  const now = useMonotonicClock(activeTab === 'overview' || activeTab === 'sensors' || activeTab === 'link');
  const [historyMode, setHistoryMode] = useState<'raw' | 'minute'>('raw');
  const [filters, setFilters] = useState<LogFilters>({...emptyLogFilters});
  const points = useLinkObservations(r.link.value);
  const panel = r.panel.value;
  const sample = panel?.sample;
  const age = panel?.sampleAgeMs == null || r.panel.fetchedAt == null ? null :
    panel.sampleAgeMs + Math.max(0, now - r.panel.fetchedAt);
  const apiHealthy = r.panel.fetchedAt != null && !r.panel.error && now - r.panel.fetchedAt < 5000;
  const connected = apiHealthy && panel?.online === true && sample != null && age != null && age <= 4000;
  const metricsStale = !!r.link.error || r.link.value?.stale !== false ||
    r.link.value?.gatewayOnline !== true || r.link.fetchedAt == null || now - r.link.fetchedAt > 6000;
  const unavailableReason = !apiHealthy ? '服务器数据同步异常' : !panel?.gatewayOnline
    ? '网关不可达' : !panel?.online ? '面板未连接或采样陈旧' : '面板数据已过期';

  function openLogs(next: Partial<LogFilters> = {}) {
    setFilters({...emptyLogFilters, ...next});
    onTab('logs');
  }

  if (!['overview', 'sensors', 'link', 'logs'].includes(activeTab)) return null;

  if (!panel || (!panel.supported && activeTab !== 'logs')) {
    const received = r.panel.fetchedAt != null;
    return <section className="panel-section panel-onboarding">
      <span className="panel-onboarding-icon"><Cable size={28}/></span>
      <h2>{r.panel.error ? '双板数据暂时不可用' : received ? '尚未收到 STM32 面板数据' : '正在读取双板状态'}</h2>
      <p>{r.panel.error ? '服务器同步失败，已禁用面板控制。' : received ? '此设备可继续通过 ESP8266 网关管理，面板连接后此处将显示遥测数据。' : '等待读取设备连接与采样状态。'}</p>
      <div>
        <button className="button secondary" type="button" onClick={() => refresh(['panel','link','panelCommands','history','linkEvents'])}>
          <RefreshCw size={15}/>刷新双板状态
        </button>
        <button className="button panel-primary" type="button" onClick={() => onTab('control')}>
          <Radio size={15}/>进入网关管理
        </button>
      </div>
    </section>;
  }

  const alerts = <AlarmList alarms={panel.alarms ?? []} stale={!connected} onOpen={level => openLogs({level: level ?? ''})}/>;

  const chart = <HistoryChart history={r.history.value?.items ?? noHistory} error={r.history.error}
    updatedAt={r.history.fetchedAt} stale={!connected}/>;

  if (activeTab === 'overview') return <div className="panel-stack">
    <ChainTopology panel={panel} status={r.status.value}
      link={metricsStale ? null : r.link.value?.metrics ?? null} connected={connected}
      apiHealthy={apiHealthy} ageMs={age}/>
    {alerts}
    <div className="panel-two-col panel-overview-grid">
      <div className="panel-stack">
        {chart}
        <section className="panel-section compact-motion">
          <div className="panel-section-heading">
            <h2>六轴姿态数据</h2>
            <button className="panel-text-button" type="button" onClick={() => onTab('sensors')}>全部监测指标</button>
          </div>
          <Axes sample={sample}/>
        </section>
      </div>
      <BrightnessControl deviceId={deviceId} csrfToken={csrfToken} panel={panel}
        canSend={connected} unavailableReason={unavailableReason} onHistory={commandId => openLogs({commandId: commandId ?? ''})}
        refresh={refresh} onAuthError={onAuthError} now={now} records={r.panelCommands.value?.items ?? noCommands}/>
    </div>
    <RecentLinkEvents events={r.linkEvents.value?.items ?? noEvents} onOpen={() => openLogs()}/>
  </div>;

  if (activeTab === 'sensors') return <div className="panel-stack">
    <section className="panel-section">
      <div className="panel-section-heading">
        <div><h2>面板采样</h2><p>接收时间 {clock(panel.lastSampleAt)}</p></div>
        <span className={'panel-tone-' + (connected ? 'good' : 'warn')}>{connected ? '实时' : '末次数据'}</span>
      </div>
      <Metrics>
        <Metric label="MCU 温度" value={temp(sample?.mcuCentiC)} unit="°C"/>
        <Metric label="MPU6050 温度" value={temp(sample?.mpuCentiC)} unit="°C"/>
        <Metric label="相对光照" value={sample?.lightPct ?? '—'} unit="%"/>
        <Metric label="点阵亮度" value={sample?.brightness ?? '—'} unit="%"/>
      </Metrics>
    </section>
    {alerts}
    <div className="panel-history-mode">
      <div className="panel-segmented" aria-label="历史聚合粒度">
        <button type="button" aria-pressed={historyMode === 'raw'} onClick={() => setHistoryMode('raw')}>实时采样</button>
        <button type="button" aria-pressed={historyMode === 'minute'} onClick={() => setHistoryMode('minute')}>分钟历史</button>
      </div>
      <span className="panel-last-updated">{historyMode === 'minute' ? '按需读取，支持历史翻页' : '近期原始采样自动同步'}</span>
    </div>
    {historyMode === 'minute' ? <MinuteHistory deviceId={deviceId} onAuthError={onAuthError}/> :
      <div className="panel-two-col">{chart}<PeripheralSnapshot sample={sample}/></div>}
    {historyMode === 'minute' && <PeripheralSnapshot sample={sample}/>}
    <div className="panel-two-col">
      <PanelResources sample={sample} panel={panel} stale={!connected}/>
      <GatewayResources status={r.status.value} diag={r.diagnostics.value} online={apiHealthy && panel.gatewayOnline}/>
    </div>
  </div>;

  if (activeTab === 'link') return <div className="panel-stack">
    {alerts}
    <LinkDiagnostics link={r.link.value} points={points} stale={metricsStale} error={r.link.error}/>
  </div>;

  return <PanelRecords deviceId={deviceId}
    events={r.linkEvents} commands={r.panelCommands} filters={filters}
    onFilters={setFilters} onAuthError={onAuthError}/>;
}
