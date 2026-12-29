import React, { useRef, useState } from 'react';
import { CheckCircle2, CloudUpload, Package, Rocket, Trash2 } from 'lucide-react';
import { apiRequest, fmtKb } from '../api';
import type { FirmwareSummary, OtaJobView } from '../types';

interface OtaTabProps {
  deviceId: string;
  csrfToken: string;
  firmwares: FirmwareSummary[];
  jobs: OtaJobView[];
  onRefresh: () => void;
}

export function OtaTab({
  deviceId,
  csrfToken,
  firmwares,
  jobs,
  onRefresh,
}: OtaTabProps) {
  const fileRef = useRef<HTMLInputElement | null>(null);
  const [version, setVersion] = useState('2.0.0-gienah');
  const [targetModel, setTargetModel] = useState('NodeMCU-ESP8266-12E');
  const [notes, setNotes] = useState('');
  const [uploading, setUploading] = useState(false);
  const [msg, setMsg] = useState<{ text: string; ok: boolean } | null>(null);

  const latestJob = jobs[0] || null;

  const handleUpload = async (e: React.FormEvent) => {
    e.preventDefault();
    const file = fileRef.current?.files?.[0];
    if (!file) {
      setMsg({ text: '请选择 .bin 固件文件', ok: false });
      return;
    }
    setUploading(true);
    setMsg(null);
    try {
      const fd = new FormData();
      fd.append('file', file);
      fd.append('version', version);
      fd.append('targetModel', targetModel);
      fd.append('notes', notes);
      const res = await apiRequest<FirmwareSummary>(
        '/api/ota/firmware',
        { method: 'POST', body: fd },
        csrfToken,
      );
      setMsg({
        text: `固件 ${res.version} [${res.containerFormat}] 校验通过并入库 (${fmtKb(res.size, 1)})`,
        ok: true,
      });
      if (fileRef.current) fileRef.current.value = '';
      setNotes('');
      onRefresh();
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '上传失败',
        ok: false,
      });
    } finally {
      setUploading(false);
    }
  };

  const handlePushUpgrade = async (fw: FirmwareSummary) => {
    if (
      !window.confirm(
        `确认向 ${deviceId} 推送 OTA 固件 ${fw.version} [${fw.containerFormat}] 吗？升级期间将暂停 Wi-Fi 扫描并自动重启。`,
      )
    ) {
      return;
    }
    try {
      const job = await apiRequest<OtaJobView>(
        `/api/ota/devices/${encodeURIComponent(deviceId)}/upgrade`,
        { method: 'POST', body: JSON.stringify({ firmwareId: fw.id }) },
        csrfToken,
      );
      setMsg({
        text: `已下发 OTA 升级任务 ${job.jobId} (${job.sourceVersion || '?'} → ${job.targetVersion})`,
        ok: true,
      });
      onRefresh();
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '推送升级失败',
        ok: false,
      });
    }
  };

  const handleDelete = async (firmwareId: string) => {
    try {
      await apiRequest(
        `/api/ota/firmware/${encodeURIComponent(firmwareId)}`,
        { method: 'DELETE' },
        csrfToken,
      );
      onRefresh();
    } catch (err) {
      setMsg({
        text: err instanceof Error ? err.message : '删除失败',
        ok: false,
      });
    }
  };

  return (
    <div className="grid">
      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <CloudUpload size={18} /> 上传新固件 (.bin)
          </span>
          <span className="hinttag">GNSE / GNBE / CRC-32</span>
        </div>
        <form onSubmit={handleUpload}>
          <div className="field">
            <label htmlFor="fwFile">
              选择固件镜像（GienahOS update.bin 或兼容 0xE9 .bin）
            </label>
            <input id="fwFile" ref={fileRef} type="file" accept=".bin" required />
          </div>
          <div className="field">
            <label htmlFor="fwVersion">
              固件版本号（需与固件 FIRMWARE_VERSION 一致）
            </label>
            <input
              id="fwVersion"
              value={version}
              onChange={(e) => setVersion(e.target.value)}
              placeholder="例如 2.0.0-gienah"
              required
            />
          </div>
          <div className="field">
            <label htmlFor="fwModel">目标设备型号</label>
            <input
              id="fwModel"
              value={targetModel}
              onChange={(e) => setTargetModel(e.target.value)}
              required
            />
          </div>
          <div className="field">
            <label htmlFor="fwNotes">版本说明</label>
            <input
              id="fwNotes"
              value={notes}
              onChange={(e) => setNotes(e.target.value)}
              placeholder="例如：GienahOS 双堆遥测与 OTA 容器升级"
            />
          </div>
          <button className="button block" type="submit" disabled={uploading}>
            <CloudUpload size={16} />
            {uploading ? '正在校验与上传…' : '校验并上传固件到服务端 →'}
          </button>
          {msg && (
            <div className={`message ${msg.ok ? 'good' : ''}`}>{msg.text}</div>
          )}
        </form>
      </div>

      <div className="card">
        <div className="card-title">
          <span className="title-left">
            <CheckCircle2 size={18} /> 升级任务进度
          </span>
          <span className="hinttag">{latestJob?.status || 'IDLE'}</span>
        </div>
        <p className="subhead">
          {latestJob?.message ||
            'Rust 后端自动校验 GNSE (SDK 模式) / GNBE (裸机 RTOS 模式) 容器 CRC-32 与运行架构匹配性。'}
        </p>
        <div className="progress-bar" style={{ marginTop: 14 }}>
          <span style={{ width: `${latestJob?.progress || 0}%` }} />
        </div>
        <div className="stat-row" style={{ marginTop: 12 }}>
          <span className="key">当前进度</span>
          <span className="val">{`${latestJob?.progress || 0}%`}</span>
        </div>
        <div className="stat-row">
          <span className="key">目标版本 / 容器格式</span>
          <span className="val">
            {latestJob
              ? `${latestJob.targetVersion} (${latestJob.containerFormat})`
              : '—'}
          </span>
        </div>
        <div className="stat-row">
          <span className="key">任务 ID</span>
          <span className="val tiny">{latestJob?.jobId || '—'}</span>
        </div>
      </div>

      <div className="card full">
        <div className="card-title">
          <span className="title-left">
            <Package size={18} /> 固件仓库列表
          </span>
          <span className="hinttag">单次令牌鉴权 · x-MD5 完整性校验</span>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>版本</th>
                <th>容器</th>
                <th>文件名</th>
                <th>大小</th>
                <th>SHA-256</th>
                <th>说明</th>
                <th>操作</th>
              </tr>
            </thead>
            <tbody>
              {firmwares.length === 0 ? (
                <tr>
                  <td colSpan={7} className="muted">
                    暂无上传固件
                  </td>
                </tr>
              ) : (
                firmwares.map((fw) => (
                  <tr key={fw.id}>
                    <td>
                      <b>{fw.version}</b>
                    </td>
                    <td>
                      <span
                        className={`hinttag ${
                          fw.containerFormat === 'RAW-E9' ? '' : 'good'
                        }`}
                      >
                        {fw.containerFormat}
                      </span>
                    </td>
                    <td>{fw.filename}</td>
                    <td>{fmtKb(fw.size, 1)}</td>
                    <td className="tiny">{fw.sha256.slice(0, 12)}…</td>
                    <td className="tiny">{fw.notes || fw.targetModel}</td>
                    <td style={{ display: 'flex', gap: 8 }}>
                      <button
                        type="button"
                        className="button sm"
                        onClick={() => handlePushUpgrade(fw)}
                      >
                        <Rocket size={13} /> 推送升级
                      </button>
                      <button
                        type="button"
                        className="button sm danger"
                        onClick={() => handleDelete(fw.id)}
                      >
                        <Trash2 size={13} /> 删除
                      </button>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>

      <div className="card full">
        <div className="card-title">
          <span>OTA 升级任务历史与验收结果</span>
          <span className="hinttag">eboot 重启后版本号比对验收</span>
        </div>
        <div className="table-wrap">
          <table>
            <thead>
              <tr>
                <th>任务 ID</th>
                <th>源版本 → 目标版本</th>
                <th>容器</th>
                <th>进度</th>
                <th>状态</th>
                <th>验收说明</th>
                <th>更新时间</th>
              </tr>
            </thead>
            <tbody>
              {jobs.length === 0 ? (
                <tr>
                  <td colSpan={7} className="muted">
                    暂无升级记录
                  </td>
                </tr>
              ) : (
                jobs.map((j) => (
                  <tr key={j.jobId}>
                    <td className="tiny">{j.jobId}</td>
                    <td>
                      {j.sourceVersion || '?'} → <b>{j.targetVersion}</b>
                    </td>
                    <td>
                      <span className="hinttag">{j.containerFormat}</span>
                    </td>
                    <td>{j.progress}%</td>
                    <td>
                      <span
                        className={`pill ${j.status === 'FAILED' ? 'off' : ''}`}
                      >
                        {j.status}
                      </span>
                    </td>
                    <td className="tiny">{j.message || '—'}</td>
                    <td className="tiny">
                      {new Date(j.updatedAt).toLocaleTimeString()}
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
