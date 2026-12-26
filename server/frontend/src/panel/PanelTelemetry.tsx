import type { ReactNode } from 'react';
import { Cable, Cpu, Server, Wifi } from 'lucide-react';
import type { DeviceStatus, DiagnosticsSnapshot } from '../types';
import type { LinkMetrics, PanelAlarm, PanelSample, PanelState } from './types';
import { bytes, clock, count, fixed, hexId, modeName, sampleAge, temp } from './presentation';
import { fmtUptime } from '../api';

export type Tone = 'good' | 'warn' | 'bad' | 'neutral';

export function StatusText({ tone, children }: { tone: Tone; children: ReactNode }) {
  return <span className={'panel-state panel-tone-' + tone}>
    {children}
  </span>;
}

export function Metrics({ children, label }: { children: ReactNode; label?: string }) {
  return <div className="panel-metrics" aria-label={label}>{children}</div>;
}

export function Metric({ label, value, unit, hint }: {
  label: string; value: string | number; unit?: string; hint?: string;
}) {
  return <div className="panel-metric">
    <span>{label}</span>
    <strong>{value}{value !== '—' && unit && <small>{unit}</small>}</strong>
    {hint && <span className="panel-metric-hint">{hint}</span>}
  </div>;
}

export function Pairs({ rows }: { rows: [string, ReactNode][] }) {
  return <dl className="panel-pairs">
    {rows.map(([label, value]) => <div key={label}><dt>{label}</dt><dd>{value ?? '—'}</dd></div>)}
  </dl>;
}

export function ChainTopology({ panel, status, link, connected, apiHealthy, ageMs }: {
  panel: PanelState | null;
  status: DeviceStatus | null;
  link: LinkMetrics | null;
  connected: boolean;
  apiHealthy: boolean;
  ageMs: number | null;
}) {
  const gatewayOnline = apiHealthy && panel?.gatewayOnline === true;
  const simulatedEthernet = status?.runtimeMode === 'rtos/qemu';
  const uart: { tone: Tone; text: string } = connected ? { tone: 'good', text: '双向通信正常' } :
    !apiHealthy || !gatewayOnline ? { tone: 'neutral', text: '状态未知' } :
      panel?.stale ? { tone: 'warn', text: '数据陈旧' } : { tone: 'bad', text: '面板未连接' };

  return <section className="panel-section topology-section">
    <div className="panel-section-heading">
      <div><h2>端到端链路</h2><p>
        <span className="topology-desktop">115200 8N1 · COBS / CRC16 · MQTT 3.1.1</span>
        <span className="topology-mobile">{simulatedEthernet ? 'QEMU 有线网络 · MQTT' : 'UART 115200 · Wi-Fi / MQTT'}</span>
      </p></div>
      <span className={connected ? 'panel-last-updated' : 'panel-tone-warn'}>
        {connected ? '采样 ' + sampleAge(ageMs) : panel?.sample ? '保留末次采样' : '等待有效采样'}
      </span>
    </div>
    <div className="panel-topology" aria-label="STM32 到 ESP8266 到 Server 的设备通信链路">
      <div className="topology-node">
        <span className="topology-icon"><Cpu size={20}/></span>
        <div>
          <strong><span className="topology-desktop">STM32 面板</span><span className="topology-mobile">STM32</span></strong>
          <small>F103ZET6</small>
          <StatusText tone={connected ? 'good' : uart.tone}>{connected ? '采样在线' : gatewayOnline ? '暂不可达' : '状态未知'}</StatusText>
        </div>
      </div>
      <div className={'topology-hop panel-tone-' + uart.tone}>
        <span className="hop-name"><Cable size={13}/> UART</span>
        <span className="hop-flow" aria-hidden="true"><span>↔</span></span>
        <span className="topology-desktop">{uart.text}</span>
        <span className="topology-mobile">{connected ? '双向' : uart.tone === 'bad' ? '失联' : uart.tone === 'warn' ? '陈旧' : '未知'}</span>
      </div>
      <div className="topology-node">
        <span className="topology-icon">{simulatedEthernet ? <Cable size={20}/> : <Wifi size={20}/>}</span>
        <div>
          <strong><span className="topology-desktop">ESP8266 网关</span><span className="topology-mobile">ESP8266</span></strong>
          <small>{simulatedEthernet ? 'QEMU 有线网络' : status?.targetModel ?? '型号待上报'}</small>
          <StatusText tone={!apiHealthy ? 'neutral' : gatewayOnline ? 'good' : 'bad'}>
            {!apiHealthy ? '状态未知' : gatewayOnline ? '网关在线' : '网关不可达'}
          </StatusText>
        </div>
      </div>
      <div className={'topology-hop panel-tone-' + (!apiHealthy ? 'neutral' : gatewayOnline ? 'good' : 'bad')}>
        <span className="hop-name"><span className="topology-desktop">{simulatedEthernet ? <Cable size={14}/> : <Wifi size={14}/>} {simulatedEthernet ? 'TCP / MQTT' : 'Wi-Fi / MQTT'}</span><span className="topology-mobile">MQTT</span></span>
        <span className="hop-flow" aria-hidden="true"><span>↔</span></span>
        <span className="topology-desktop">{!apiHealthy ? '状态未知' : gatewayOnline ? '会话可达' : 'MQTT 会话不可达'}</span>
        <span className="topology-mobile">{!apiHealthy ? '未知' : gatewayOnline ? '已连' : '失联'}</span>
      </div>
      <div className="topology-node">
        <span className="topology-icon"><Server size={20}/></span>
        <div>
          <strong><span className="topology-desktop">Gienah Server</span><span className="topology-mobile">Server</span></strong>
          <small>内置 MQTT Broker</small>
          <StatusText tone={apiHealthy ? 'good' : 'bad'}>{apiHealthy ? '接口可达' : '同步失败'}</StatusText>
        </div>
      </div>
    </div>
    <Metrics label="现场实时指标">
      <Metric label="MCU 温度" value={temp(panel?.sample?.mcuCentiC)} unit="°C" hint="芯片内置温度"/>
      <Metric label="MPU6050 温度" value={temp(panel?.sample?.mpuCentiC)} unit="°C" hint="运动传感器温度"/>
      <Metric label="相对光照" value={panel?.sample?.lightPct ?? '—'} unit="%"
        hint={panel?.sample ? '点阵亮度 ' + panel.sample.brightness + '%' : '等待面板快照'}/>
      <Metric label="UART RTT" value={link?.rttMs ?? '—'} unit="ms"
        hint={link ? 'CRC ' + count(link.crcErrors) + ' · 重试 ' + count(link.retries) : '等待串口指标'}/>
    </Metrics>
    <p className="topology-mobile topology-counters">{link ? 'CRC ' + count(link.crcErrors) + ' · 重试 ' + count(link.retries) : '串口指标待上报'}</p>
  </section>;
}


export function AlarmList({ alarms, stale, onOpen }: {
  alarms: PanelAlarm[]; stale: boolean; onOpen: (level?: string) => void;
}) {
  if (!alarms.length) {
    if (stale) return <div className="panel-alert-strip panel-tone-warn">当前状态无法确认，请检查通信日志。<button className="panel-text-button" type="button" onClick={() => onOpen()}>打开日志</button></div>;
    return null;
  }
  return <section className="panel-alert-list" aria-label="设备告警">
    {alarms.map(alarm => <div key={alarm.code} className={'panel-alert-strip panel-tone-' + (alarm.level === 'ERROR' ? 'bad' : 'warn')}>
      <span><strong>{alarm.level === 'ERROR' ? '故障' : '告警'}</strong> {alarm.message}</span>
      <button className="panel-text-button" type="button" onClick={() => onOpen(alarm.level)}>查看通信日志</button>
    </div>)}
  </section>;
}

export function Axes({ sample }: { sample: PanelSample | null | undefined }) {
  return <div className="panel-axes">
    {([
      { label: '三轴加速度', unit: 'g', values: sample?.accelMg, digits: 3 },
      { label: '三轴角速度', unit: '°/s', values: sample?.gyroMdps, digits: 2 },
    ] as const).map(vector => <div className="axis-group" key={vector.label}>
      <div>{vector.label} <small>（{vector.unit}）</small></div>
      <div className="axis-values">{['X', 'Y', 'Z'].map((axis, index) =>
        <div key={axis}><span>{axis}</span><strong>{fixed(vector.values?.[index] == null ? null : vector.values[index] / 1000, vector.digits)}</strong></div>)}</div>
    </div>)}
  </div>;
}

export function PanelResources({ sample, panel, stale }: {
  sample: PanelSample | null | undefined;
  panel: PanelState | null;
  stale: boolean;
}) {
  const heapPct = sample && sample.heapTotal > 0 && sample.heapUsed <= sample.heapTotal
    ? sample.heapUsed / sample.heapTotal * 100 : null;
  return <section className="panel-section">
    <div className="panel-section-heading">
      <div><h2>STM32 · 系统运行</h2><p>RTOS 面板</p></div>
      {stale && <span className="panel-tone-warn">末次采样</span>}
    </div>
    <div className="panel-memory">
      <div><span>动态堆已用</span><strong>{bytes(sample?.heapUsed)} <small>/ {bytes(sample?.heapTotal)}</small></strong></div>
      <div className="panel-memory-track" role="meter" aria-label="动态堆使用比例"
        aria-valuemin={0} aria-valuemax={100} aria-valuenow={heapPct == null ? undefined : Math.round(heapPct)}>
        {heapPct != null && <span style={{ width: heapPct + '%' }}/>}
      </div>
    </div>
    <Pairs rows={[
      ['任务数', count(sample?.tasks)],
      ['看门狗', sample ? <StatusText tone={sample.watchdog ? 'good' : 'bad'}>{sample.watchdog ? '正常' : '异常'}</StatusText> : '—'],
      ['运行时间', sample ? fmtUptime(sample.tickMs) : '—'],
      ['面板 Boot ID', hexId(panel?.panelBoot)],
      ['会话编号', count(panel?.session)],
      ['最后采样', clock(panel?.lastSampleAt)],
    ]}/>
  </section>;
}

export function GatewayResources({ status, diag, online }: {
  status: DeviceStatus | null; diag: DiagnosticsSnapshot | null; online: boolean;
}) {
  const d = diag?.current;
  const simulatedEthernet = (status?.runtimeMode ?? d?.runtimeMode) === 'rtos/qemu';
  return <section className="panel-section">
    <div className="panel-section-heading">
      <div><h2>ESP8266 · 系统运行</h2><p>{status?.runtimeMode ? status.runtimeMode.toUpperCase() : d?.targetModel ?? '等待网关遥测'}</p></div>
      <StatusText tone={online ? 'good' : 'neutral'}>{online ? '网关在线' : '末次上报'}</StatusText>
    </div>
    <Metrics label="网关资源">
      <Metric label="可用堆" value={bytes(d?.freeHeap ?? status?.freeHeap)}/>
      {simulatedEthernet
        ? <Metric label="QEMU 网络" value="有线" hint="RSSI 不适用"/>
        : <Metric label="Wi-Fi RSSI" value={d?.rssi ?? status?.rssi ?? '—'} unit="dBm"/>}
    </Metrics>
    <Pairs rows={[
      ['CPU 主频', d?.cpuFreqMHz || status?.cpuFreqMHz ? (d?.cpuFreqMHz ?? status?.cpuFreqMHz) + ' MHz' : '—'],
      ['最低可用堆', bytes(d?.minFreeHeap)],
      ['最大连续块', bytes(d?.maxFreeBlockSize)],
      ['堆分配失败', count(d?.heapAllocFailures)],
      [simulatedEthernet ? '仿真有线 IP' : '局域网 IP / 频道', d?.ip ? d.ip + (!simulatedEthernet && d.wifiChannel ? ' · CH ' + d.wifiChannel : '') : '—'],
      ['固件版本', status?.firmwareVersion ?? d?.firmwareVersion ?? '—'],
      ['遥测接收时间', clock(diag?.reportedAt ?? status?.updatedAt)],
    ]}/>
  </section>;
}

export function PeripheralSnapshot({ sample }: { sample: PanelSample | null | undefined }) {
  return <section className="panel-section">
    <div className="panel-section-heading"><h2>面板外设</h2></div>
    <Pairs rows={[
      ['点阵亮度设定值', sample ? sample.brightness + '%' : '—'],
      ['灯效模式', modeName(sample)],
      ['八灯状态', sample ? <span className="panel-lamps" aria-label={sample.lights.toString(2).padStart(8, '0')}>
        {Array.from({length: 8}, (_, i) => <i key={i} data-on={(sample.lights & (1 << i)) !== 0}/>)}</span> : '—'],
      ['蜂鸣器', sample ? sample.buzzer ? '开启' : '静音' : '—'],
      ['旋钮联动', sample ? sample.knob ? '启用' : '关闭' : '—'],
    ]}/>
    <Axes sample={sample}/>
  </section>;
}
