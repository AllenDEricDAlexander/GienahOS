import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Activity,
  CloudUpload,
  KeyRound,
  LogOut,
  Radio,
  Sliders,
} from 'lucide-react';
import { ApiClientError, apiRequest, apiUrl, fmtKb } from './api';
import { ChangePasswordView, LoginView } from './components/AuthViews';
import { ControlTab } from './components/ControlTab';
import { DiagnosticsTab } from './components/DiagnosticsTab';
import { OtaTab } from './components/OtaTab';
import { WifiProbeTab } from './components/WifiProbeTab';
import type {
  AuthMeResponse,
  CommandRecord,
  DeviceStatus,
  DiagnosticsSnapshot,
  EventRecord,
  FirmwareSummary,
  OtaJobView,
  StatsResponse,
  WifiProbeSnapshot,
} from './types';

type TabKey = 'control' | 'diag' | 'ota' | 'wifi';

export function App() {
  const [booting, setBooting] = useState(true);
  const [authenticated, setAuthenticated] = useState(false);
  const [passwordChanged, setPasswordChanged] = useState(true);
  const [editingPassword, setEditingPassword] = useState(false);
  const [csrfToken, setCsrfToken] = useState('');

  const [activeTab, setActiveTab] = useState<TabKey>('control');
  const [selectedDevice, setSelectedDevice] = useState('esp8266-001');
  const [sseConnected, setSseConnected] = useState(false);

  const [presenceList, setPresenceList] = useState<DeviceStatus[]>([]);
  const [stats, setStats] = useState<StatsResponse | null>(null);
  const [deviceStatus, setDeviceStatus] = useState<DeviceStatus | null>(null);
  const [commands, setCommands] = useState<CommandRecord[]>([]);
  const [events, setEvents] = useState<EventRecord[]>([]);
  const [diagnostics, setDiagnostics] = useState<DiagnosticsSnapshot | null>(
    null,
  );
  const [firmwares, setFirmwares] = useState<FirmwareSummary[]>([]);
  const [otaJobs, setOtaJobs] = useState<OtaJobView[]>([]);
  const [wifiProbe, setWifiProbe] = useState<WifiProbeSnapshot | null>(null);

  const checkSession = useCallback(async () => {
    try {
      const me = await apiRequest<AuthMeResponse>('/api/auth/me');
      setAuthenticated(me.authenticated);
      setPasswordChanged(me.passwordChanged);
      setCsrfToken(me.csrfToken || '');
    } catch {
      setAuthenticated(false);
    } finally {
      setBooting(false);
    }
  }, []);

  useEffect(() => {
    void checkSession();
  }, [checkSession]);

  const handleAuthError = useCallback((err: unknown) => {
    if (err instanceof ApiClientError) {
      if (err.status === 401) {
        setAuthenticated(false);
      } else if (err.status === 403 && err.message.includes('默认密码')) {
        setPasswordChanged(false);
      }
    }
  }, []);

  const refreshData = useCallback(async () => {
    if (!authenticated || !passwordChanged) return;
    const enc = encodeURIComponent(selectedDevice);

    const safeGet = async <T,>(path: string): Promise<T | null> => {
      try {
        return await apiRequest<T>(path);
      } catch (err) {
        handleAuthError(err);
        return null;
      }
    };

    const [
      presAll,
      statsRes,
      stRes,
      cmdRes,
      evtRes,
      diagRes,
      fwRes,
      jobsRes,
      wifiRes,
    ] = await Promise.all([
      safeGet<DeviceStatus[]>('/api/devices/presence'),
      safeGet<StatsResponse>('/api/stats'),
      safeGet<DeviceStatus>(`/api/devices/${enc}/status`),
      safeGet<CommandRecord[]>(`/api/devices/${enc}/commands`),
      safeGet<EventRecord[]>(`/api/devices/${enc}/events`),
      safeGet<DiagnosticsSnapshot>(`/api/devices/${enc}/diagnostics`),
      safeGet<FirmwareSummary[]>('/api/ota/firmware'),
      safeGet<OtaJobView[]>(`/api/ota/jobs?deviceId=${enc}`),
      safeGet<WifiProbeSnapshot>(`/api/wifi/${enc}`),
    ]);

    if (presAll) setPresenceList(presAll);
    if (statsRes) setStats(statsRes);
    setDeviceStatus(stRes);
    if (cmdRes) setCommands(cmdRes);
    if (evtRes) setEvents(evtRes);
    setDiagnostics(diagRes);
    if (fwRes) setFirmwares(fwRes);
    if (jobsRes) setOtaJobs(jobsRes);
    setWifiProbe(wifiRes);
  }, [authenticated, passwordChanged, selectedDevice, handleAuthError]);

  // Initial load + 4s fallback poll + real-time Server-Sent Events (SSE) subscription!
  useEffect(() => {
    if (!authenticated || !passwordChanged) return;
    void refreshData();
    const timer = window.setInterval(() => {
      void refreshData();
    }, 4000);

    const es = new EventSource(apiUrl('/api/events/stream'), {
      withCredentials: true,
    });
    es.onopen = () => setSseConnected(true);
    es.onerror = () => setSseConnected(false);
    es.addEventListener('iot-update', () => {
      void refreshData();
    });

    return () => {
      window.clearInterval(timer);
      es.close();
      setSseConnected(false);
    };
  }, [authenticated, passwordChanged, refreshData]);

  const deviceOptions = useMemo(() => {
    const ids = new Set<string>(['esp8266-001']);
    presenceList.forEach((p) => ids.add(p.deviceId));
    (stats?.devices || []).forEach((d) => ids.add(d.deviceId));
    return Array.from(ids).sort();
  }, [presenceList, stats]);

  const currentVisits = useMemo(
    () =>
      (stats?.devices || []).find((d) => d.deviceId === selectedDevice) || null,
    [stats, selectedDevice],
  );

  const handleLogout = async () => {
    try {
      await apiRequest('/api/auth/logout', { method: 'POST' }, csrfToken);
    } finally {
      setAuthenticated(false);
      setCsrfToken('');
      setEditingPassword(false);
    }
  };

  if (booting) {
    return (
      <div className="auth-layout">
        <div className="muted">正在连接 GienahOS Rust 控制台服务…</div>
      </div>
    );
  }

  if (!authenticated) {
    return (
      <LoginView
        onSuccess={(token, changed) => {
          setCsrfToken(token);
          setPasswordChanged(changed);
          setAuthenticated(true);
        }}
      />
    );
  }

  if (!passwordChanged || editingPassword) {
    return (
      <ChangePasswordView
        csrfToken={csrfToken}
        mandatory={!passwordChanged}
        onUpdated={() => {
          setPasswordChanged(true);
          setEditingPassword(false);
        }}
        onCancel={
          passwordChanged ? () => setEditingPassword(false) : undefined
        }
      />
    );
  }

  const online = Boolean(deviceStatus?.online);
  const freeHeapBytes =
    diagnostics?.current.freeHeap ?? deviceStatus?.freeHeap ?? null;
  const runtimeMode =
    deviceStatus?.runtimeMode ?? diagnostics?.current.runtimeMode ?? null;

  return (
    <div className="container">
      <header className="topbar">
        <div className="logo">
          <span className="logo-mark">◈</span>
          <span>
            GienahOS{' '}
            <span className="muted">/ Rust Axum · React Console</span>
          </span>
        </div>
        <div className="toplinks">
          <span className={`pill ${online ? '' : 'off'}`}>
            {online ? '设备在线' : '设备离线'}
          </span>
          <span
            className="hinttag"
            title="Axum Server-Sent Events 实时推送链路"
          >
            {sseConnected ? 'SSE 实时流' : '轮询同步'}
          </span>
          <select
            className="device-select"
            value={selectedDevice}
            onChange={(e) => setSelectedDevice(e.target.value)}
          >
            {deviceOptions.map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
          <button
            type="button"
            className="ghost-btn"
            onClick={() => setEditingPassword(true)}
          >
            <KeyRound size={14} /> 修改密码
          </button>
          <button type="button" className="ghost-btn" onClick={handleLogout}>
            <LogOut size={14} /> 退出登录
          </button>
        </div>
      </header>

      <div className="eyebrow">
        GIENAHOS RUST MICROKERNEL · AXUM + TOKIO + EMBEDDED MQTT 3.1.1 · REACT
      </div>
      <h1 className="headline">物联网设备控制与内核诊断中心</h1>
      <p className="subhead">
        全栈 Rust 异步后端与内置 MQTT Broker · 前后端分离 React 实时面板 · 双堆内存与内核遥测 · GNSE/GNBE 固件容器升级
      </p>

      <section className="statusgrid">
        <div className="mini">
          <div className="tiny muted">全局累计访问</div>
          <div className="num accent">{stats?.totalVisits ?? 0}</div>
        </div>
        <div className="mini">
          <div className="tiny muted">固件版本 / 架构</div>
          <div className="num">
            {deviceStatus?.firmwareVersion || '—'}
            {runtimeMode ? ` (${runtimeMode.toUpperCase()})` : ''}
          </div>
        </div>
        <div className="mini">
          <div className="tiny muted">主堆可用内存</div>
          <div className="num">
            {freeHeapBytes != null ? fmtKb(freeHeapBytes, 1) : '—'}
          </div>
        </div>
        <div className="mini">
          <div className="tiny muted">板载 LED / Wi-Fi RSSI</div>
          <div className="num">
            {`${deviceStatus?.ledState || 'OFF'} · ${
              deviceStatus?.rssi != null ? `${deviceStatus.rssi} dBm` : '—'
            }`}
          </div>
        </div>
      </section>

      <nav className="tabs">
        <button
          type="button"
          className={`tab-btn ${activeTab === 'control' ? 'active' : ''}`}
          onClick={() => setActiveTab('control')}
        >
          <Sliders size={15} /> 灯效与远程管理
        </button>
        <button
          type="button"
          className={`tab-btn ${activeTab === 'diag' ? 'active' : ''}`}
          onClick={() => setActiveTab('diag')}
        >
          <Activity size={15} /> 设备诊断中心
        </button>
        <button
          type="button"
          className={`tab-btn ${activeTab === 'ota' ? 'active' : ''}`}
          onClick={() => setActiveTab('ota')}
        >
          <CloudUpload size={15} /> OTA 升级验收
        </button>
        <button
          type="button"
          className={`tab-btn ${activeTab === 'wifi' ? 'active' : ''}`}
          onClick={() => setActiveTab('wifi')}
        >
          <Radio size={15} /> Wi-Fi 探针
        </button>
      </nav>

      {activeTab === 'control' && (
        <ControlTab
          deviceId={selectedDevice}
          csrfToken={csrfToken}
          status={deviceStatus}
          visits={currentVisits}
          commands={commands}
          events={events}
          onRefresh={() => void refreshData()}
        />
      )}

      {activeTab === 'diag' && (
        <DiagnosticsTab
          deviceId={selectedDevice}
          csrfToken={csrfToken}
          snapshot={diagnostics}
          latestOtaJob={otaJobs[0] || null}
          onRefresh={() => void refreshData()}
        />
      )}

      {activeTab === 'ota' && (
        <OtaTab
          deviceId={selectedDevice}
          csrfToken={csrfToken}
          firmwares={firmwares}
          jobs={otaJobs}
          onRefresh={() => void refreshData()}
        />
      )}

      {activeTab === 'wifi' && (
        <WifiProbeTab
          deviceId={selectedDevice}
          csrfToken={csrfToken}
          snapshot={wifiProbe}
          onRefresh={() => void refreshData()}
        />
      )}
    </div>
  );
}
