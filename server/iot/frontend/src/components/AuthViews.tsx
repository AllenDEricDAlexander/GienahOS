import React, { useState } from 'react';
import { KeyRound, Lock, ShieldCheck } from 'lucide-react';
import { apiRequest } from '../api';

interface LoginProps {
  onSuccess: (csrfToken: string, passwordChanged: boolean) => void;
}

export function LoginView({ onSuccess }: LoginProps) {
  const [username, setUsername] = useState('admin');
  const [password, setPassword] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setLoading(true);
    try {
      const res = await apiRequest<{
        ok: boolean;
        csrfToken: string;
        passwordChanged: boolean;
      }>('/api/auth/login', {
        method: 'POST',
        body: JSON.stringify({ username, password }),
      });
      onSuccess(res.csrfToken, res.passwordChanged);
    } catch (err) {
      setError(err instanceof Error ? err.message : '登录失败');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="auth-layout">
      <div className="auth">
        <div className="logo">
          <span className="logo-mark">◈</span>
          <span>
            GienahOS <span className="muted">/ Rust + React Console</span>
          </span>
        </div>
        <div className="eyebrow">
          <Lock size={13} /> AXUM · TOKIO · EMBEDDED MQTT 3.1.1
        </div>
        <h1>管理员登录</h1>
        <p className="subhead">
          登录后可实时监控 GienahOS 双堆内存与内核遥测、下发远程控制指令、管理 GNSE/GNBE 固件容器升级与 Wi-Fi 频谱分析。
        </p>
        <form onSubmit={handleSubmit}>
          <div className="field">
            <label htmlFor="username">账号</label>
            <input
              id="username"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              autoComplete="username"
              required
            />
          </div>
          <div className="field">
            <label htmlFor="password">密码</label>
            <input
              id="password"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="默认密码 123456（首次登录需修改）"
              autoComplete="current-password"
              required
            />
          </div>
          <button className="button block" type="submit" disabled={loading}>
            <KeyRound size={16} />
            {loading ? '正在验证…' : '登录管理控制台 →'}
          </button>
          {error && <div className="message">{error}</div>}
        </form>
      </div>
    </div>
  );
}

interface ChangePasswordProps {
  csrfToken: string;
  mandatory: boolean;
  onUpdated: () => void;
  onCancel?: () => void;
}

export function ChangePasswordView({
  csrfToken,
  mandatory,
  onUpdated,
  onCancel,
}: ChangePasswordProps) {
  const [oldPassword, setOldPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setLoading(true);
    try {
      await apiRequest(
        '/api/auth/password',
        {
          method: 'POST',
          body: JSON.stringify({ oldPassword, newPassword, confirmPassword }),
        },
        csrfToken,
      );
      onUpdated();
    } catch (err) {
      setError(err instanceof Error ? err.message : '保存失败');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="auth-layout">
      <div className="auth">
        <div className="logo">
          <span className="logo-mark">◈</span>
          <span>
            GienahOS <span className="muted">/ Security</span>
          </span>
        </div>
        <div className="eyebrow">
          <ShieldCheck size={13} /> PASSWORD UPDATE
        </div>
        <h1>设置管理员密码</h1>
        <p className="subhead">
          {mandatory
            ? '首次登录必须修改默认密码，完成后即可进入设备管理控制台。'
            : '更新服务端控制台管理员密码。'}
        </p>
        <div className="security-note">
          <span>✦</span>
          <span>
            新密码需 8～64 位，不能使用默认密码 123456。密码将以 4096 轮加盐迭代 SHA-256 哈希保存。
          </span>
        </div>
        <form onSubmit={handleSubmit}>
          <div className="field">
            <label htmlFor="oldPassword">当前密码</label>
            <input
              id="oldPassword"
              type="password"
              value={oldPassword}
              onChange={(e) => setOldPassword(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="newPassword">新密码</label>
            <input
              id="newPassword"
              type="password"
              minLength={8}
              maxLength={64}
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="confirmPassword">确认新密码</label>
            <input
              id="confirmPassword"
              type="password"
              minLength={8}
              maxLength={64}
              value={confirmPassword}
              onChange={(e) => setConfirmPassword(e.target.value)}
              required
            />
          </div>
          <button className="button block" type="submit" disabled={loading}>
            {loading ? '正在保存…' : '保存并进入控制台 →'}
          </button>
          {!mandatory && onCancel && (
            <button
              type="button"
              className="button secondary block"
              style={{ marginTop: 10 }}
              onClick={onCancel}
            >
              返回控制台
            </button>
          )}
          {error && <div className="message">{error}</div>}
        </form>
      </div>
    </div>
  );
}
