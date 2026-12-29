import { useCallback, useEffect, useRef, useState } from 'react';
import { apiRequest, apiUrl, ApiClientError } from './api';
import type {
  CommandRecord, DeviceStatus, DiagnosticsSnapshot, EventRecord,
  FirmwareSummary, OtaJobView, StatsResponse, WifiProbeSnapshot,
} from './types';
import type {
  CursorPage, LinkEventRecord, LinkState, PanelCommand, PanelHistoryPoint, PanelState, VisionState,
} from './panel/types';

interface ResourceValues {
  presence: DeviceStatus[];
  stats: StatsResponse;
  status: DeviceStatus;
  commands: CommandRecord[];
  events: EventRecord[];
  diagnostics: DiagnosticsSnapshot;
  firmwares: FirmwareSummary[];
  otaJobs: OtaJobView[];
  wifi: WifiProbeSnapshot;
  panel: PanelState;
  history: CursorPage<PanelHistoryPoint>;
  link: LinkState;
  linkEvents: CursorPage<LinkEventRecord>;
  panelCommands: CursorPage<PanelCommand>;
  vision: VisionState;
}

export type ResourceKey = keyof ResourceValues;
export interface Resource<T> {
  value: T | null;
  /** Monotonic request start. Including response time gives a conservative freshness check. */
  fetchedAt: number | null;
  error: string | null;
}

export type Resources = { [K in ResourceKey]: Resource<ResourceValues[K]> };
export type Refresh = (keys?: readonly ResourceKey[]) => void;
type AuthError = (error: unknown) => void;

function paths(device: string): Record<ResourceKey, string> {
  const dev = encodeURIComponent(device);
  const base = '/api/devices/' + dev;
  return {
    presence: '/api/devices/presence',
    stats: '/api/stats',
    status: base + '/status',
    commands: base + '/commands',
    events: base + '/events',
    diagnostics: base + '/diagnostics',
    firmwares: '/api/ota/firmware',
    otaJobs: '/api/ota/jobs?deviceId=' + dev,
    wifi: '/api/wifi/' + dev,
    panel: base + '/panel',
    history: base + '/panel/history?limit=120',
    link: base + '/link',
    linkEvents: base + '/link/events?limit=100',
    panelCommands: base + '/panel/commands?limit=100',
    vision: base + '/panel/vision',
  };
}

const allKeys = Object.keys(paths('')) as ResourceKey[];

function initialResources(): Resources {
  const entry: Resource<never> = { value: null, fetchedAt: null, error: null };
  return {
    presence: entry, stats: entry, status: entry, commands: entry,
    events: entry, diagnostics: entry, firmwares: entry, otaJobs: entry,
    wifi: entry, panel: entry, history: entry, link: entry,
    linkEvents: entry, panelCommands: entry, vision: entry,
  };
}

const eventResources: Record<string, readonly ResourceKey[]> = {
  presence: ['status', 'presence', 'panel', 'link', 'vision'],
  status: ['status', 'presence', 'panel'],
  visits: ['stats'],
  command: ['commands'],
  ack: ['commands'],
  diagnostics: ['diagnostics', 'status'],
  ota: ['otaJobs', 'commands', 'status'],
  firmware: ['firmwares'],
  'wifi-scan': ['wifi', 'status'],
  events: ['events'],
  panel: ['panel', 'history'],
  'panel-history': ['history'],
  link: ['link'],
  'link-events': ['linkEvents'],
  'panel-command': ['panelCommands', 'panel'],
  vision: ['vision'],
};

function throttleMs(key: ResourceKey) {
  if (key === 'history') return 5000;
  if (key === 'linkEvents') return 1500;
  if (key === 'vision') return 220;
  return 450;
}

/**
 * Every resource has at most one request in flight and one trailing refresh.
 * SSE notifications identify changed resources, while ordinary polling handles
 * missed notifications, transport failures and the passage of stale time.
 * The caller mounts this hook in a device-keyed workspace to isolate selection.
 */
export function useConsoleData(deviceId: string, onAuthError: AuthError) {
  const [resources, setResources] = useState(initialResources);
  const [sseConnected, setSseConnected] = useState(false);
  const scheduleRef = useRef<Refresh>(() => {});
  const refresh = useCallback<Refresh>((keys) => scheduleRef.current(keys), []);

  useEffect(() => {
    const endpoints = paths(deviceId);
    const queued = new Set<ResourceKey>();
    const active = new Map<ResourceKey, AbortController>();
    const startedAt = new Map<ResourceKey, number>();
    let closed = false;
    let streamReady = false;
    let timer: number | undefined;

    function setValue<K extends ResourceKey>(key: K, value: ResourceValues[K] | null, error: string | null, time: number) {
      if (closed) return;
      setResources(previous => ({
        ...previous,
        [key]: error
          ? { ...previous[key], error }
          : { value, fetchedAt: time, error: null },
      }));
    }

    function launch<K extends ResourceKey>(key: K) {
      const controller = new AbortController();
      const time = performance.now();
      startedAt.set(key, time);
      active.set(key, controller);
      const deadline = window.setTimeout(() => controller.abort(), 8000);
      void apiRequest<ResourceValues[K]>(endpoints[key], { signal: controller.signal })
        .then(value => setValue(key, value, null, time))
        .catch(error => {
          if (closed) return;
          // Legacy diagnostics and Wi-Fi snapshots may simply not exist yet.
          if (error instanceof ApiClientError && error.status === 404 &&
              (key === 'diagnostics' || key === 'wifi' || key === 'status')) {
            setValue(key, null, null, time);
          } else {
            onAuthError(error);
            setValue(key, null, error instanceof ApiClientError ? error.message : '同步失败，等待重连', time);
          }
        })
        .finally(() => {
          window.clearTimeout(deadline);
          active.delete(key);
          if (!closed) flush();
        });
    }

    function flush() {
      window.clearTimeout(timer);
      timer = undefined;
      const now = performance.now();
      let next = Infinity;
      for (const key of queued) {
        if (active.has(key)) continue;
        const due = (startedAt.get(key) ?? -Infinity) + throttleMs(key);
        if (due <= now) {
          queued.delete(key);
          launch(key);
        } else {
          next = Math.min(next, due);
        }
      }
      if (Number.isFinite(next)) {
        timer = window.setTimeout(flush, Math.ceil(next - now));
      }
    }

    const schedule: Refresh = (keys = allKeys) => {
      if (closed) return;
      keys.forEach(key => queued.add(key));
      flush();
    };
    scheduleRef.current = schedule;
    schedule();

    const es = new EventSource(apiUrl('/api/events/stream'), { withCredentials: true });
    es.onopen = () => {
      streamReady = true;
      setSseConnected(true);
      schedule();
    };
    es.onerror = () => {
      streamReady = false;
      setSseConnected(false);
    };
    es.addEventListener('iot-update', (event: MessageEvent<string>) => {
      try {
        const data: { kind?: string; deviceId?: string | null } = JSON.parse(event.data);
        if (!data.kind) return;
        const keys = eventResources[data.kind];
        if (!keys) return;
        if (data.deviceId && data.deviceId !== deviceId) {
          // Maintain discoverability without requesting the other device's details.
          schedule(keys.filter(key => key === 'presence' || key === 'stats'));
        } else {
          schedule(keys);
        }
      } catch {
        // An incomplete notification cannot affect device identity or state.
      }
    });

    const fastPoll = window.setInterval(() => {
      schedule(streamReady ? ['panel', 'link'] :
        ['panel', 'link', 'status', 'presence', 'panelCommands']);
    }, 2000);
    const slowPoll = window.setInterval(() => {
      // Reconcile logs/history if the SSE stream overflowed or reconnected.
      schedule(streamReady
        ? ['history', 'linkEvents', 'panelCommands', 'status', 'presence']
        : allKeys);
    }, 10000);

    return () => {
      closed = true;
      scheduleRef.current = () => {};
      window.clearTimeout(timer);
      window.clearInterval(fastPoll);
      window.clearInterval(slowPoll);
      es.close();
      active.forEach(controller => controller.abort());
    };
  }, [deviceId, onAuthError]);

  return { resources, sseConnected, refresh };
}
