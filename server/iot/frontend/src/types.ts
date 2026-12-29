export interface AuthMeResponse {
  authenticated: boolean;
  passwordChanged: boolean;
  csrfToken?: string;
}

export interface DeviceVisitsResponse {
  deviceId: string;
  currentBootId: string | null;
  sessionVisits: number;
  totalVisits: number;
  lastPath: string | null;
  lastSeen: string | null;
  bootCount: number;
}

export interface StatsResponse {
  totalVisits: number;
  deviceCount: number;
  devices: DeviceVisitsResponse[];
}

export interface DeviceStatus {
  deviceId: string;
  online: boolean;
  bootId: string | null;
  targetModel: string;
  firmwareVersion: string;
  firmwareTag: string;
  buildTime: string;
  runtimeMode: string | null;
  cpuFreqMHz: number | null;
  freeHeap: number | null;
  ledState: string;
  freeSketchSpace: number;
  rssi: number | null;
  lastOnlineAt: string | null;
  updatedAt: string;
}

export interface CommandRecord {
  commandId: string;
  deviceId: string;
  type: string;
  action: string;
  status: string;
  message: string | null;
  actualLedState: string | null;
  issuedAt: string;
  ackedAt: string | null;
}

export interface EventRecord {
  deviceId: string;
  firmwareVersion: string;
  level: string;
  category: string;
  message: string;
  uptimeMs: number;
  recordedAt: string;
}

export interface DiagnosticsMessage {
  deviceId?: string;
  bootId?: string;
  targetModel?: string;
  firmwareVersion?: string;
  firmwareTag?: string;
  buildTime?: string;
  chipId?: string;
  runtimeMode?: string;
  cpuFreqMHz?: number;
  heapSource?: string;
  heapTotal?: number;
  freeHeap?: number;
  minFreeHeap?: number;
  maxFreeBlockSize?: number;
  heapFragmentation?: number;
  heapAllocFailures?: number;
  kernelHeapTotal?: number;
  kernelHeapFree?: number;
  kernelActiveAllocs?: number;
  activeTasks?: number;
  maxTasks?: number;
  taskStackBytes?: number;
  contextSwitches?: number;
  activeTimers?: number;
  maxTimers?: number;
  watchdogFeeds?: number;
  idleWaits?: number;
  onlineDevices?: number;
  mountedDevices?: number;
  flashSize?: number;
  sketchSize?: number;
  freeSketchSpace?: number;
  otaOffset?: number;
  otaStatus?: string;
  configSeq?: number;
  configSector?: string;
  ip?: string;
  wifiSsid?: string;
  wifiChannel?: number;
  wifiScanCount?: number;
  pageVisits?: number;
  uptimeMs?: number;
  rssi?: number | null;
  ledState?: string;
  resetReason?: string;
}

export interface MetricPoint {
  timestamp: string;
  freeHeap: number;
  minFreeHeap: number;
  maxFreeBlockSize: number;
  heapTotal: number;
  heapFragmentation: number;
  rssi: number | null;
  contextSwitches: number;
  watchdogFeeds: number;
}

export interface HealthSummary {
  status: 'HEALTHY' | 'WARN' | string;
  heapUsedPct: number;
  note: string;
}

export interface DiagnosticsSnapshot {
  current: DiagnosticsMessage;
  history: MetricPoint[];
  health: HealthSummary;
  reportedAt: string;
}

export interface FirmwareSummary {
  id: string;
  version: string;
  targetModel: string;
  containerFormat: string;
  filename: string;
  size: number;
  sha256: string;
  notes: string;
  uploadedAt: string;
}

export interface OtaJobView {
  jobId: string;
  commandId: string;
  deviceId: string;
  firmwareId: string;
  sourceVersion: string | null;
  targetVersion: string;
  containerFormat: string;
  size: number;
  sha256: string;
  status: string;
  progress: number;
  message: string | null;
  updatedAt: string;
}

export interface WifiApItem {
  ssid: string | null;
  bssid: string | null;
  rssi: number | null;
  channel: number | null;
  encryption: string | null;
}

export interface RssiPoint {
  timestamp: string;
  rssi: number;
}

export interface WifiProbeSnapshot {
  deviceId: string;
  connectedSsid: string | null;
  connectedRssi: number | null;
  connectedChannel: number | null;
  totalFound: number;
  aps: WifiApItem[];
  channelDistribution: Record<string, number>;
  rssiHistory: RssiPoint[];
  scannedAt: string;
}
