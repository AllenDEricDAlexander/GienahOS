import { useEffect, useRef, useState } from 'react';
import { Camera, Eye, Pause, Trash2, UserCheck, UserPlus } from 'lucide-react';
import { apiRequest, ApiClientError } from '../api';
import type { Refresh } from '../useConsoleData';
import { clock } from './presentation';
import type { PanelState, VisionCommandReply, VisionState } from './types';

interface Props {
  deviceId: string;
  csrfToken: string;
  panel: PanelState;
  vision: VisionState | null;
  canSend: boolean;
  unavailableReason: string | null;
  refresh: Refresh;
  onAuthError: (error: unknown) => void;
}

const B64_TABLE = (() => {
  const lut = new Int8Array(128).fill(-1);
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  for (let i = 0; i < 64; i++) lut[chars.charCodeAt(i)] = i;
  return lut;
})();

function decodeFrameB64(b64: string): Uint8Array | null {
  if (b64.length !== 6400) return null;
  const out = new Uint8Array(4800);
  let dst = 0;
  for (let i = 0; i < 6400; i += 4) {
    const a = B64_TABLE[b64.charCodeAt(i) & 127];
    const b = B64_TABLE[b64.charCodeAt(i + 1) & 127];
    const c = B64_TABLE[b64.charCodeAt(i + 2) & 127];
    const d = B64_TABLE[b64.charCodeAt(i + 3) & 127];
    if ((a | b | c | d) < 0) return null;
    out[dst++] = (a << 2) | (b >> 4);
    out[dst++] = ((b & 15) << 4) | (c >> 2);
    out[dst++] = ((c & 3) << 6) | d;
  }
  return out;
}

function statusText(v: VisionState | null): string {
  if (!v || !v.online) return '等待 OpenMV4 H7 视觉流';
  switch (v.status) {
    case 'MATCH':
      return `熟人匹配 · s${v.uid}`;
    case 'STRANGER':
      return '陌生人拒识';
    case 'DETECTED':
      return '检测到人脸';
    case 'ENROLL_STEP':
      return `正在录入 s${v.uid} (${v.step}/6)`;
    case 'ENROLL_DONE':
      return `录入完成 · s${v.uid}`;
    default:
      return '未检出人脸';
  }
}

export function VisionCard({
  deviceId,
  csrfToken,
  panel,
  vision,
  canSend,
  unavailableReason,
  refresh,
  onAuthError,
}: Props) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [selectedUid, setSelectedUid] = useState<number>(1);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<string>('');

  useEffect(() => {
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext('2d');
    if (!ctx) return;

    const pixels = vision?.frameB64 ? decodeFrameB64(vision.frameB64) : null;
    if (!vision?.online || !pixels) {
      ctx.fillStyle = '#08121f';
      ctx.fillRect(0, 0, 320, 240);
      ctx.strokeStyle = '#1f354d';
      ctx.beginPath();
      ctx.moveTo(160, 0);
      ctx.lineTo(160, 240);
      ctx.moveTo(0, 120);
      ctx.lineTo(320, 120);
      ctx.stroke();
      ctx.fillStyle = '#92a8c0';
      ctx.font = '13px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.fillText(
        vision?.online ? '等待 RGB332 彩色条带同步…' : 'OpenMV4 H7 离线或处于休眠',
        160,
        124,
      );
      return;
    }

    const img = ctx.createImageData(320, 240);
    const dst = img.data;
    for (let y = 0; y < 60; y++) {
      for (let x = 0; x < 80; x++) {
        const px = pixels[y * 80 + x];
        const r = Math.round(((px >> 5) & 7) * (255 / 7));
        const g = Math.round(((px >> 2) & 7) * (255 / 7));
        const b = Math.round((px & 3) * (255 / 3));
        for (let dy = 0; dy < 4; dy++) {
          let base = ((y * 4 + dy) * 320 + x * 4) * 4;
          for (let dx = 0; dx < 4; dx++) {
            dst[base] = r;
            dst[base + 1] = g;
            dst[base + 2] = b;
            dst[base + 3] = 255;
            base += 4;
          }
        }
      }
    }
    ctx.putImageData(img, 0, 0);

    if (vision.box && vision.box.length === 4) {
      const [bx, by, bw, bh] = vision.box.map(n => n * 4);
      const color =
        vision.status === 'MATCH'
          ? '#4ce8cd'
          : vision.status === 'STRANGER'
            ? '#ff706e'
            : '#f3c477';
      ctx.strokeStyle = color;
      ctx.lineWidth = 2;
      ctx.strokeRect(bx, by, bw, bh);
      const label =
        vision.status === 'MATCH'
          ? `s${vision.uid} (${vision.dist})`
          : vision.status === 'STRANGER'
            ? `陌生人 (${vision.dist})`
            : vision.status;
      ctx.fillStyle = 'rgba(8, 18, 31, 0.82)';
      ctx.fillRect(bx, Math.max(0, by - 20), Math.min(160, label.length * 9 + 14), 18);
      ctx.fillStyle = color;
      ctx.font = '12px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'left';
      ctx.fillText(label, bx + 5, Math.max(13, by - 7));
    }
  }, [vision]);

  async function sendCommand(action: string, uid = 0) {
    if (!canSend || busy) return;
    setBusy(true);
    setFeedback('');
    try {
      const expectedIdentity =
        panel.gatewayBoot && panel.panelBoot && panel.session
          ? {
              gatewayBoot: panel.gatewayBoot,
              panelBoot: panel.panelBoot,
              session: panel.session,
            }
          : undefined;
      const reply = await apiRequest<VisionCommandReply>(
        `/api/devices/${encodeURIComponent(deviceId)}/panel/vision`,
        {
          method: 'POST',
          body: JSON.stringify({ action, uid, expectedIdentity }),
        },
        csrfToken,
      );
      setFeedback(
        `已下发 ${reply.action}${reply.uid ? ` (s${reply.uid})` : ''} · ${reply.commandId}`,
      );
      refresh(['vision', 'linkEvents']);
    } catch (error) {
      onAuthError(error);
      setFeedback(
        error instanceof ApiClientError ? error.message : '视觉调度请求发送失败',
      );
    } finally {
      setBusy(false);
    }
  }

  const active = vision?.online === true;
  const controlsEnabled = canSend && !busy;

  return (
    <section className="panel-section vision-card" aria-label="OpenMV 视觉协处理器">
      <div className="panel-section-heading">
        <div>
          <h2>OpenMV4 H7 视觉协处理器 · 实时彩色画面</h2>
          <p>
            OV7725 RGB332 80×60 · Haar + LBP 人脸识别调度
            {vision?.receivedAt ? ` · 更新 ${clock(vision.receivedAt)}` : ''}
          </p>
        </div>
        <span
          className={
            'panel-tone-' +
            (!active ? 'warn' : vision?.status === 'STRANGER' ? 'bad' : 'good')
          }
        >
          {!active
            ? '协处理器离线'
            : vision.status === 'MATCH'
              ? `已识别 s${vision.uid}`
              : `${vision.mode} 在线`}
        </span>
      </div>

      <div className="vision-layout">
        <div className="vision-canvas-frame">
          <canvas
            ref={canvasRef}
            width={320}
            height={240}
            aria-label="OpenMV 实时彩色画面"
          />
        </div>

        <div className="vision-sidebar">
          <div className="vision-kv-grid">
            <div>
              <span>识别状态</span>
              <strong>{statusText(vision)}</strong>
            </div>
            <div>
              <span>工作模式 / 帧号</span>
              <strong>{active ? `${vision.mode} · #${vision.frame}` : '—'}</strong>
            </div>
            <div>
              <span>LBP 特征距离</span>
              <strong>{active && vision.dist > 0 ? vision.dist : '—'}</strong>
            </div>
            <div>
              <span>帧率 / 底库人数</span>
              <strong>
                {active
                  ? `${(vision.fpsTenths / 10).toFixed(1)} FPS · ${vision.db} 人`
                  : '—'}
              </strong>
            </div>
          </div>

          <div className="vision-actions">
            <button
              className="button panel-primary"
              type="button"
              disabled={!controlsEnabled}
              onClick={() => void sendCommand('RECOG')}
            >
              <UserCheck size={14} /> 人脸识别
            </button>
            <button
              className="button secondary"
              type="button"
              disabled={!controlsEnabled}
              onClick={() => void sendCommand('DETECT')}
            >
              <Eye size={14} /> 仅检测
            </button>
            <button
              className="button secondary"
              type="button"
              disabled={!controlsEnabled}
              onClick={() => void sendCommand('IDLE')}
            >
              <Pause size={14} /> 休眠
            </button>
          </div>

          <div className="vision-enroll-row">
            <select
              className="device-select"
              aria-label="目标用户编号"
              value={selectedUid}
              onChange={e => setSelectedUid(Number(e.target.value))}
              disabled={!controlsEnabled}
            >
              {[1, 2, 3, 4, 5, 6].map(n => (
                <option key={n} value={n}>
                  用户 s{n}
                </option>
              ))}
            </select>
            <button
              className="button secondary"
              type="button"
              disabled={!controlsEnabled}
              onClick={() => void sendCommand('ENROLL', selectedUid)}
            >
              <UserPlus size={14} /> 远程录入
            </button>
            <button
              className="button secondary"
              type="button"
              disabled={!controlsEnabled}
              onClick={() => void sendCommand('CLEAR', selectedUid)}
            >
              <Trash2 size={14} /> 清除模板
            </button>
          </div>

          <p className="vision-hint">
            {feedback ||
              unavailableReason ||
              (active
                ? `已拼接条带掩码 0x${vision.stripMask.toString(16).toUpperCase()}`
                : '通过 STM32 USART2 (230400) + USART3 (panel-link) 同步')}
          </p>

          {vision?.recent && vision.recent.length > 0 && (
            <div className="vision-recent">
              <span>
                <Camera size={13} /> 近期识别记录
              </span>
              <div className="vision-badges">
                {vision.recent.slice(0, 4).map((item, idx) => (
                  <code key={`${item.frame}-${idx}`}>
                    {item.status === 'MATCH'
                      ? `s${item.uid} (${item.dist})`
                      : item.status === 'ENROLL_DONE'
                        ? `录入 s${item.uid}`
                        : `陌生 (${item.dist})`}{' '}
                    · {clock(item.at)}
                  </code>
                ))}
              </div>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
