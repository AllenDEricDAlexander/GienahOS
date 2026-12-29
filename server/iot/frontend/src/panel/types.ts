/** The paired device API uses ISO server timestamps and milliseconds from the MCUs. */
export interface PanelIdentity {
  gatewayBoot: number;
  panelBoot: number;
  session: number;
}

export interface PanelSample {
  brightness: number;
  lightPct: number | null;
  watchdog: boolean;
  tasks: number;
  tickMs: number;
  heapUsed: number;
  heapTotal: number;
  mcuCentiC: number | null;
  mpuCentiC: number | null;
  accelMg: [number, number, number] | null;
  gyroMdps: [number, number, number] | null;
  mode: number;
  lights: number;
  buzzer: boolean;
  knob: boolean;
}

export type PanelCommandStatus =
  | 'PENDING' | 'SENT' | 'APPLIED' | 'REJECTED' | 'BUSY'
  | 'OFFLINE' | 'UNKNOWN' | 'CONFLICT' | 'EXPIRED';

export interface PanelCommand extends PanelIdentity {
  id: number;
  commandId: string;
  deviceId: string;
  type: 'PANEL_BRIGHTNESS';
  requestedValue: number;
  seq: number | null;
  status: PanelCommandStatus;
  actualValue: number | null;
  message: string;
  issuedAt: string;
  updatedAt: string;
  ackedAt: string | null;
}

export interface PanelAlarm {
  code: string;
  level: 'WARN' | 'ERROR';
  message: string;
}

export interface PanelState {
  deviceId: string;
  supported: boolean;
  /** Current MQTT session presence. Does not imply recent telemetry. */
  gatewayOnline: boolean;
  gatewayReportAgeMs?: number | null;
  uartOnline?: boolean | null;
  online: boolean;
  stale: boolean;
  gatewayBoot: number | null;
  panelBoot: number | null;
  session: number | null;
  gatewayTick: number | null;
  receivedAt: string | null;
  lastSampleAt: string | null;
  sampleAgeMs: number | null;
  sample: PanelSample | null;
  lastCommand: PanelCommand | null;
  alarms: PanelAlarm[];
}

export interface PanelHistoryPoint extends PanelIdentity {
  id: number;
  receivedAt: string;
  /** Estimated acquisition timestamp (for offline replay) or live sample timestamp. */
  sampledAt?: string;
  backfilled?: boolean;
  transportGap?: boolean;
  gatewayTick: number;
  online: boolean;
  sample: PanelSample | null;
}

export interface PanelLinkCounters {
  rxFrames: number;
  txFrames: number;
  crcErrors: number;
  formatErrors: number;
  rxOverflow: number;
  duplicates: number;
  applied: number;
  stale: number;
}

export interface LinkMetrics extends PanelIdentity {
  deviceId: string;
  gatewayTick: number;
  rxFrames: number;
  txFrames: number;
  rxBytes: number;
  txBytes: number;
  crcErrors: number;
  formatErrors: number;
  rxOverflow: number;
  rxHighWater: number;
  retries: number;
  timeouts: number;
  stale: number;
  disconnects: number;
  rttMs: number | null;
  rttMaxMs: number | null;
  logDrops: number;
  historyPending?: number;
  historyCapacity?: number;
  historyDropped?: number;
  historyReplayed?: number;
  panel: PanelLinkCounters | null;
}

export interface LinkState {
  deviceId: string;
  supported: boolean;
  gatewayOnline: boolean;
  stale: boolean;
  receivedAt: string | null;
  metrics: LinkMetrics | null;
}

export interface LinkEventRecord extends PanelIdentity {
  id: number;
  deviceId: string;
  gatewayTick: number;
  eventId: number | null;
  source: string;
  direction: string;
  kind: string;
  level: string;
  seq: number | null;
  value: number | null;
  commandId: string | null;
  receivedAt: string;
}

export interface CursorPage<T> {
  items: T[];
  nextBefore: number | null;
}

export interface LogFilters {
  source: string;
  level: string;
  kind: string;
  commandId: string;
  direction: string;
}

export const emptyLogFilters: LogFilters = {
  source: '',
  level: '',
  kind: '',
  commandId: '',
  direction: '',
};

export function isPending(command: PanelCommand | null | undefined): boolean {
  return command?.status === 'PENDING' || command?.status === 'SENT';
}

export function sameSession(a: PanelIdentity, b: PanelIdentity): boolean {
  return a.gatewayBoot === b.gatewayBoot &&
    a.panelBoot === b.panelBoot && a.session === b.session;
}

export interface MetricSummary {
  count: number;
  min: number;
  max: number;
  avg: number;
}

export interface MinutePoint extends PanelIdentity {
  id: number;
  bucketStart: string;
  firstReceivedAt: string;
  lastReceivedAt: string;
  sampleCount: number;
  gapCount: number;
  watchdogFailures: number;
  brightness: MetricSummary | null;
  lightPct: MetricSummary | null;
  mcuCentiC: MetricSummary | null;
  mpuCentiC: MetricSummary | null;
  heapUsed: MetricSummary | null;
  heapTotal: MetricSummary | null;
  tasks: MetricSummary | null;
  accelMg: [MetricSummary, MetricSummary, MetricSummary] | null;
  gyroMdps: [MetricSummary, MetricSummary, MetricSummary] | null;
}

export interface VisionRecognitionItem {
  status: string;
  uid: number;
  dist: number;
  frame: number;
  at: string;
}

export interface VisionState {
  deviceId: string;
  supported: boolean;
  online: boolean;
  gatewayBoot: number | null;
  panelBoot: number | null;
  session: number | null;
  frame: number;
  mode: string;
  status: string;
  uid: number;
  step: number;
  db: number;
  fpsTenths: number;
  dist: number;
  box: [number, number, number, number] | null;
  stripMask: number;
  frameB64: string | null;
  receivedAt: string | null;
  recent: VisionRecognitionItem[];
}

export interface VisionCommandReply {
  ok: boolean;
  commandId: string;
  action: string;
  uid: number;
}
