import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
  Activity, Cable, CloudUpload, Gauge, KeyRound, LayoutDashboard, LogOut,
  Radio, RefreshCw, Sliders, Terminal,
} from 'lucide-react';
import { ApiClientError, apiRequest } from './api';
import { ChangePasswordView, LoginView } from './components/AuthViews';
import { ControlTab } from './components/ControlTab';
import { DiagnosticsTab } from './components/DiagnosticsTab';
import { OtaTab } from './components/OtaTab';
import { WifiProbeTab } from './components/WifiProbeTab';
import { PanelDashboard, type PanelTab } from './panel/PanelDashboard';
import { useConsoleData } from './useConsoleData';
import { panelConnection } from './panel/connection';
import type { AuthMeResponse } from './types';
import './panel/panel.css';

type TabKey = PanelTab | 'control' | 'diag' | 'ota' | 'wifi';

const navGroups = [
  {
    title: '双板设备',
    items: [
      { key: 'overview', label: '设备总览', icon: LayoutDashboard },
      { key: 'sensors', label: '监测指标', icon: Gauge },
      { key: 'link', label: '通信诊断', icon: Cable },
      { key: 'logs', label: '通信日志', icon: Terminal },
    ],
  },
  {
    title: '网关管理',
    items: [
      { key: 'control', label: '远程管理', icon: Sliders },
      { key: 'diag', label: '内核诊断', icon: Activity },
      { key: 'wifi', label: 'Wi-Fi 探针', icon: Radio },
      { key: 'ota', label: '固件升级', icon: CloudUpload },
    ],
  },
] as const;

const headings: Record<TabKey, string> = {
  overview: '设备总览',
  sensors: 'STM32 监测指标',
  link: '双板通信诊断',
  logs: '通信与命令日志',
  control: 'ESP8266 远程管理',
  diag: 'ESP8266 内核诊断',
  wifi: 'Wi-Fi 探针',
  ota: 'ESP8266 固件升级',
};

interface DeviceConsoleProps {
  deviceId: string;
  activeTab: TabKey;
  onTab: (tab: TabKey) => void;
  onDevice: (id: string) => void;
  csrfToken: string;
  onAuthError: (error: unknown) => void;
  onPassword: () => void;
  onLogout: () => Promise<void>;
}

function DeviceConsole({
  deviceId, activeTab, onTab, onDevice, csrfToken, onAuthError, onPassword, onLogout,
}: DeviceConsoleProps) {
  const { resources: r, sseConnected, refresh } = useConsoleData(deviceId, onAuthError);
  const [logoutError, setLogoutError] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const logout = async () => {
    setLoggingOut(true);
    setLogoutError(false);
    try {
      await onLogout();
    } catch {
      setLogoutError(true);
    } finally {
      setLoggingOut(false);
    }
  };
  const [, tick] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => tick(value => value + 1), 500);
    return () => window.clearInterval(timer);
  }, []);
  const now = performance.now();
  const connection = panelConnection(r.panel, now);
  const apiUnavailable = !connection.apiHealthy && (r.panel.fetchedAt != null || !!r.panel.error);
  const streamLabel = apiUnavailable ? '同步异常' : !connection.apiHealthy ? '连接中' :
    sseConnected ? '实时同步' : '轮询同步';
  const titleRef = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    window.scrollTo(0, 0);
    titleRef.current?.focus({ preventScroll: true });
  }, [activeTab]);
  const ids = new Set<string>([deviceId, 'esp8266-001']);
  r.presence.value?.forEach(device => ids.add(device.deviceId));
  r.stats.value?.devices.forEach(device => ids.add(device.deviceId));
  const options = Array.from(ids).sort();
  const visits = r.stats.value?.devices.find(device => device.deviceId === deviceId) ?? null;

  return (
    <div className="console-shell">
      <header className="console-topbar">
        <div className="console-brand">
          <span className="logo-mark">◈</span>
          <span>Gienah<span className="brand-os">OS</span><span className="brand-caption">设备管理</span></span>
        </div>
        <div className="console-toolbar">
          <label className="console-device-selector">
            <span>当前设备</span>
            <select className="device-select" aria-label="当前设备" value={deviceId}
              onChange={e => onDevice(e.target.value)}>
              {options.map(id => <option key={id} value={id}>{id}</option>)}
            </select>
          </label>
          <span className="console-stream" data-connected={sseConnected && connection.apiHealthy} data-unavailable={apiUnavailable}
            title={apiUnavailable ? 'Server 接口同步失败或数据过期，等待重连' : sseConnected
              ? '浏览器正在接收服务器实时事件'
              : '实时事件未连接，正在使用 HTTP 轮询同步'}>
            <span className="stream-desktop">{streamLabel}</span>
            <span className="stream-mobile">{apiUnavailable ? '异常' : !connection.apiHealthy ? '连接中' : sseConnected ? '实时' : '轮询'}</span>
          </span>
          <button className="console-icon-button" title="修改密码" aria-label="修改密码" type="button" onClick={onPassword}>
            <KeyRound size={16}/>
          </button>
          <button className="console-icon-button" title="退出登录" aria-label="退出登录" type="button" disabled={loggingOut} onClick={logout}>
            <LogOut size={16}/>
          </button>
        </div>
      </header>

      <aside className="console-sidebar">
        <nav aria-label="设备管理">
          {navGroups.map(group => (
            <div className="console-nav-group" key={group.title}>
              <div className="console-nav-label">{group.title}</div>
              {group.items.map(({key, label, icon: Icon}) => (
                <button type="button" key={key}
                  className="console-nav-link" aria-current={activeTab === key ? 'page' : undefined}
                  onClick={() => onTab(key)}>
                  <Icon size={17} aria-hidden="true"/>
                  <span>{label}</span>
                </button>
              ))}
            </div>
          ))}
        </nav>
        <div className="console-sidebar-context">
          <span>选中设备</span>
          <strong>{deviceId}</strong>
          <span>{r.status.value?.targetModel ?? '硬件型号待上报'}</span>
          <span>{r.status.value?.firmwareVersion ?? '固件版本待上报'}</span>
        </div>
      </aside>

      <main className="console-main">
        {logoutError && <div className="panel-alert-strip panel-tone-bad" role="alert">
          服务器未确认退出，当前登录可能仍然有效。
          <button className="panel-text-button" type="button" onClick={logout}>重试退出</button>
        </div>}
        <header className="console-page-title">
          <div>
            <div className="console-breadcrumb">设备管理 <span>/</span> {deviceId}</div>
            <h1 ref={titleRef} tabIndex={-1}>{headings[activeTab]}</h1>
          </div>
          <button type="button" className="button secondary sm" onClick={() => refresh()}>
            <RefreshCw size={15} aria-hidden="true"/> 刷新数据
          </button>
        </header>
        <PanelDashboard
          activeTab={activeTab} deviceId={deviceId} csrfToken={csrfToken}
          resources={r} connection={connection} now={now} refresh={refresh} onTab={onTab} onAuthError={onAuthError}
        />
        {activeTab === 'control' && (
          <ControlTab deviceId={deviceId} csrfToken={csrfToken}
            status={r.status.error ? null : r.status.value}
            canSend={connection.apiHealthy && (r.panel.value?.supported !== true ||
              connection.gateway === 'online') && !r.status.error && r.status.value?.online === true}
            visits={visits} commands={r.commands.value ?? []}
            events={r.events.value ?? []} onRefresh={() => refresh()} />
        )}
        {activeTab === 'diag' && (
          <DiagnosticsTab deviceId={deviceId} csrfToken={csrfToken}
            snapshot={r.diagnostics.value} latestOtaJob={r.otaJobs.value?.[0] ?? null}
            onRefresh={() => refresh()} />
        )}
        {activeTab === 'ota' && (
          <OtaTab deviceId={deviceId} csrfToken={csrfToken}
            firmwares={r.firmwares.value ?? []} jobs={r.otaJobs.value ?? []}
            onRefresh={() => refresh()} />
        )}
        {activeTab === 'wifi' && (r.status.value?.runtimeMode === 'rtos/qemu'
          ? <section className="panel-section panel-onboarding">
              <h2>QEMU 有线网络</h2>
              <p>此网关使用虚拟以太网，无法扫描附近热点。接入 ESP8266 实板后可查看信号强度与信道分布。</p>
            </section>
          : <WifiProbeTab deviceId={deviceId} csrfToken={csrfToken}
              snapshot={r.wifi.value} onRefresh={() => refresh()} />
        )}
      </main>
    </div>
  );
}

export function App() {
  const [booting, setBooting] = useState(true);
  const [authenticated, setAuthenticated] = useState(false);
  const [passwordChanged, setPasswordChanged] = useState(true);
  const [editingPassword, setEditingPassword] = useState(false);
  const [csrfToken, setCsrfToken] = useState('');
  const [activeTab, setActiveTab] = useState<TabKey>('overview');
  const [selectedDevice, setSelectedDevice] = useState('esp8266-001');

  useEffect(() => {
    let active = true;
    void apiRequest<AuthMeResponse>('/api/auth/me')
      .then(me => {
        if (!active) return;
        setAuthenticated(me.authenticated);
        setPasswordChanged(me.passwordChanged);
        setCsrfToken(me.csrfToken || '');
      })
      .catch(() => { if (active) setAuthenticated(false); })
      .finally(() => { if (active) setBooting(false); });
    return () => { active = false; };
  }, []);

  const handleAuthError = useCallback((error: unknown) => {
    if (!(error instanceof ApiClientError)) return;
    if (error.status === 401) {
      setAuthenticated(false);
      setCsrfToken('');
    } else if (error.status === 403 && error.message.includes('默认密码')) {
      setPasswordChanged(false);
    }
  }, []);

  const handleLogout = async () => {
    try {
      await apiRequest('/api/auth/logout', { method: 'POST' }, csrfToken);
    } catch (error) {
      if (!(error instanceof ApiClientError && error.status === 401)) throw error;
    }
    setAuthenticated(false);
    setCsrfToken('');
    setEditingPassword(false);
  };

  if (booting) {
    return <div className="auth-layout"><div className="muted">正在连接 GienahOS 控制台…</div></div>;
  }

  if (!authenticated) {
    return <LoginView onSuccess={(token, changed) => {
      setCsrfToken(token);
      setPasswordChanged(changed);
      setAuthenticated(true);
    }} />;
  }

  if (!passwordChanged || editingPassword) {
    return <ChangePasswordView csrfToken={csrfToken} mandatory={!passwordChanged}
      onUpdated={() => {
        setPasswordChanged(true);
        setEditingPassword(false);
      }}
      onCancel={passwordChanged ? () => setEditingPassword(false) : undefined}
    />;
  }

  // Per-device remount prevents a late refresh or command response from
  // populating a newly selected device with data belonging to the previous one.
  return <DeviceConsole key={selectedDevice} deviceId={selectedDevice} activeTab={activeTab}
    onTab={setActiveTab} onDevice={setSelectedDevice} csrfToken={csrfToken}
    onAuthError={handleAuthError} onPassword={() => setEditingPassword(true)} onLogout={handleLogout}
  />;
}
