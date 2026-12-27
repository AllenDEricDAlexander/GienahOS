import type { ReactNode } from 'react';
import { Cable, Cpu, Server, Wifi } from 'lucide-react';
import type { DeviceStatus, DiagnosticsSnapshot } from '../types';
import type { LinkMetrics, PanelAlarm, PanelSample, PanelState } from './types';
import { bytes, clock, count, fixed, hexId, modeName, sampleAge, temp } from './presentation';
import { fmtUptime } from '../api';
import { type GatewayState, type PanelConnection } from './connection';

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

const gatewayLabels: Record<GatewayState, { tone: Tone; text: string; hop: string; short: string }> = {
  unknown: { tone: 'neutral', text: '状态未知', hop: '状态未知', short: '未知' },
  offline: { tone: 'bad', text: '网关不可达', hop: 'MQTT 会话不可达', short: '失联' },
  waiting: { tone: 'warn', text: '等待上报', hop: 'MQTT 已连接，等待上报', short: '待上报' },
  stale: { tone: 'warn', text: '上报超时', hop: 'MQTT 会话待确认', short: '待确认' },
  online: { tone: 'good', text: '网关在线', hop: '会话可达', short: '已连' },
};

const uartLabels: Record<PanelConnection['uart'], { tone: Tone; text: string; node: string; short: string }> = {
  unknown: { tone: 'neutral', text: '状态未知', node: '状态未知', short: '未知' },
  offline: { tone: 'bad', text: '面板未连接', node: '面板未连接', short: '失联' },
  stale: { tone: 'warn', text: '数据陈旧', node: '采样陈旧', short: '陈旧' },
  online: { tone: 'good', text: '双向通信正常', node: '采样在线', short: '双向' },
};

export function ChainTopology({ panel, status, link, connection }: {
  panel: PanelState | null;
  status: DeviceStatus | null;
  link: LinkMetrics | null;
  connection: PanelConnection;
}) {
  const connected = connection.uart === 'online';
  const gateway = gatewayLabels[connection.gateway];
  const uart = uartLabels[connection.uart];
  const simulatedEthernet = status?.runtimeMode === 'rtos/qemu';
  return <section className="panel-section topology-section">
    <div className="panel-section-heading">
      <div><h2>端到端链路</h2><p>
        <span className="topology-desktop">115200 8N1 · COBS / CRC16 · MQTT 3.1.1</span>
        <span className="topology-mobile">{simulatedEthernet ? 'QEMU 有线网络 · MQTT' : 'UART 115200 · Wi-Fi / MQTT'}</span>
      </p></div>
      <span className={connected ? 'panel-last-updated' : 'panel-tone-warn'}>
        {connected ? '采样 ' + sampleAge(connection.ageMs) : panel?.sample ? '保留末次采样' : '等待有效采样'}
      </span>
    </div>
    <div className="panel-topology" aria-label="STM32 到 ESP8266 到 Server 的设备通信链路">
      <div className="topology-node">
        <span className="topology-icon"><Cpu size={20}/></span>
        <div>
          <strong><span className="topology-desktop">STM32 面板</span><span className="topology-mobile">STM32</span></strong>
          <small>F103ZET6</small>
          <StatusText tone={uart.tone}>{uart.node}</StatusText>
        </div>
      </div>
      <div className={'topology-hop panel-tone-' + uart.tone}>
        <span className="hop-name"><Cable size={13}/> UART</span>
        <span className="hop-flow" aria-hidden="true"><span>↔</span></span>
        <span className="topology-desktop">{uart.text}</span>
        <span className="topology-mobile">{uart.short}</span>
      </div>
      <div className="topology-node">
        <span className="topology-icon">{simulatedEthernet ? <Cable size={20}/> : <Wifi size={20}/>}</span>
        <div>
          <strong><span className="topology-desktop">ESP8266 网关</span><span className="topology-mobile">ESP8266</span></strong>
          <small>{simulatedEthernet ? 'QEMU 有线网络' : status?.targetModel ?? '型号待上报'}</small>
          <StatusText tone={gateway.tone}>{gateway.text}</StatusText>
        </div>
      </div>
      <div className={'topology-hop panel-tone-' + gateway.tone}>
        <span className="hop-name"><span className="topology-desktop">{simulatedEthernet ? <Cable size={14}/> : <Wifi size={14}/>} {simulatedEthernet ? 'TCP / MQTT' : 'Wi-Fi / MQTT'}</span><span className="topology-mobile">MQTT</span></span>
        <span className="hop-flow" aria-hidden="true"><span>↔</span></span>
        <span className="topology-desktop">{gateway.hop}</span>
        <span className="topology-mobile">{gateway.short}</span>
      </div>
      <div className="topology-node">
        <span className="topology-icon"><Server size={20}/></span>
        <div>
          <strong><span className="topology-desktop">Gienah Server</span><span className="topology-mobile">Server</span></strong>
          <small>内置 MQTT Broker</small>
          <StatusText tone={connection.apiHealthy ? 'good' : 'neutral'}>{connection.apiHealthy ? '接口可达' : '同步异常'}</StatusText>
        </div>
      </div>
    </div>
    <Metrics label={connected ? "现场实时指标" : "末次采样指标"}>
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


export function AlarmList({ alarms, connection, onOpen }: {
  alarms: PanelAlarm[]; connection: PanelConnection; onOpen: (level?: string) => void;
}) {
  const messages: { text: string; tone: Tone }[] = [];
  if (!connection.apiHealthy) messages.push({ text: '服务器数据同步异常，设备状态暂时未知。', tone: 'warn' });
  else if (connection.gateway === 'offline') messages.push({ text: '网关 MQTT 会话已断开，无法确认 UART 状态。', tone: 'bad' });
  else if (connection.gateway === 'stale') messages.push({ text: '网关上报已超时，MQTT 会话和 UART 状态待确认。', tone: 'warn' });
  else if (connection.gateway === 'waiting') messages.push({ text: 'MQTT 会话已建立，正在等待网关最新上报。', tone: 'warn' });
  else if (connection.uart === 'offline') messages.push({ text: '网关在线，STM32 串口失联。', tone: 'bad' });
  else if (connection.uart !== 'online') messages.push({ text: '网关在线，面板采样过期或未知。', tone: 'warn' });

  // The topology and alarms share the same freshness decision. Drop older
  // connectivity alarms from the last successful response so they cannot
  // contradict the current connection status after a local timeout.
  const remaining = alarms.filter(alarm => !['GATEWAY_OFFLINE', 'GATEWAY_REPORT_PENDING', 'GATEWAY_REPORT_STALE', 'PANEL_UNREACHABLE'].includes(alarm.code));
  const historical = !connection.apiHealthy || connection.gateway !== 'online';
  if (!messages.length && !remaining.length) return null;
  return <section className="panel-alert-list" aria-label="设备告警">
    {messages.map(message => <div key={message.text} role="status" className={'panel-alert-strip panel-tone-' + message.tone}>
      <span>{message.text}</span>
      <button className="panel-text-button" type="button" onClick={() => onOpen()}>查看通信日志</button>
    </div>)}
    {remaining.map(alarm => <div key={alarm.code} className={'panel-alert-strip panel-tone-' +
      (historical ? 'neutral' : alarm.level === 'ERROR' ? 'bad' : 'warn')}>
      <span><strong>{historical ? '末次告警' : alarm.level === 'ERROR' ? '故障' : '告警'}</strong> {alarm.message}</span>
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
      ['看门狗', sample ? <StatusText tone={stale ? 'warn' : sample.watchdog ? 'good' : 'bad'}>{(sample.watchdog ? '正常' : '异常') + (stale ? '（末次）' : '')}</StatusText> : '—'],
      ['运行时间', sample ? fmtUptime(sample.tickMs) : '—'],
      ['面板 Boot ID', hexId(panel?.panelBoot)],
      ['会话编号', count(panel?.session)],
      ['最后采样', clock(panel?.lastSampleAt)],
    ]}/>
  </section>;
}

export function GatewayResources({ status, diag, state }: {
  status: DeviceStatus | null; diag: DiagnosticsSnapshot | null; state: GatewayState;
}) {
  const d = diag?.current;
  const gateway = gatewayLabels[state];
  const simulatedEthernet = (status?.runtimeMode ?? d?.runtimeMode) === 'rtos/qemu';
  return <section className="panel-section">
    <div className="panel-section-heading">
      <div><h2>ESP8266 · 系统运行</h2><p>{status?.runtimeMode ? status.runtimeMode.toUpperCase() : d?.targetModel ?? '等待网关遥测'}</p></div>
      <StatusText tone={gateway.tone}>{gateway.text}</StatusText>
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

export function PeripheralSnapshot({ sample, stale }: { sample: PanelSample | null | undefined; stale: boolean }) {
  return <section className="panel-section">
    <div className="panel-section-heading"><h2>面板外设</h2>{stale && sample && <span className="panel-tone-warn">末次采样</span>}</div>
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
