import { useEffect, useRef, useState } from 'react';
import { ArrowRight, CircleCheck, Clock3, Send } from 'lucide-react';
import { ApiClientError, apiRequest } from '../api';
import type { Refresh } from '../useConsoleData';
import type { PanelCommand, PanelIdentity, PanelState } from './types';
import { isPending, sameSession } from './types';
import { clock, commandLabel } from './presentation';

function newest(a: PanelCommand | null, b: PanelCommand | null): PanelCommand | null {
  if (!a) return b;
  if (!b) return a;
  if (a.id !== b.id) return a.id > b.id ? a : b;

  // The server response can arrive after SSE has already confirmed the command.
  if (isPending(a) !== isPending(b)) return isPending(a) ? b : a;
  return Date.parse(a.updatedAt) >= Date.parse(b.updatedAt) ? a : b;
}

function isIdentityId(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value > 0 && value <= 0xffffffff;
}

function panelIdentity(panel: PanelState | null): PanelIdentity | null {
  if (!panel) return null;
  const { gatewayBoot, panelBoot, session } = panel;
  return isIdentityId(gatewayBoot) && isIdentityId(panelBoot) && isIdentityId(session)
    ? { gatewayBoot, panelBoot, session } : null;
}

interface BrightnessSelection {
  value: number;
  identity: PanelIdentity;
}

function CommandProgress({ command }: { command: PanelCommand | null }) {
  const status = command?.status;
  let phase = 0;
  if (command) {
    phase = status === 'APPLIED' ? 3 : (command.seq ?? 0) > 0 || status === 'SENT' ? 2 : 1;
  }
  const done = status === 'APPLIED';
  const pending = isPending(command);
  const stages = ['创建请求', '网关下发', 'UART 回执'];
  return <ol className="command-progress" aria-label="调光命令进度">
    {stages.map((stage, index) => {
      const complete = index < phase;
      const waiting = pending && index === phase;
      const uncertain = !pending && !done && command && index === phase;
      return <li key={stage} data-state={complete ? done ? 'confirmed' : 'complete' : waiting ? 'pending' : uncertain ? 'uncertain' : 'waiting'}>
        <span className="command-progress-line"/>
        <span>{stage}</span>
      </li>;
    })}
  </ol>;
}

interface Props {
  deviceId: string;
  csrfToken: string;
  panel: PanelState | null;
  canSend: boolean;
  unavailableReason: string;
  onHistory: (commandId?: string) => void;
  refresh: Refresh;
  onAuthError: (error: unknown) => void;
  now: number;
  records: PanelCommand[];
}

export function BrightnessControl({
  deviceId, csrfToken, panel, canSend, unavailableReason, onHistory, refresh,
  onAuthError, now, records,
}: Props) {
  const sample = panel?.sample;
  const actual = sample?.brightness ?? null;
  const identity = panelIdentity(panel);
  const [draft, setDraft] = useState<BrightnessSelection | null>(null);
  const [selectionRequired, setSelectionRequired] = useState(false);
  const [submitted, setSubmitted] = useState<PanelCommand | null>(null);
  const [attempt, setAttempt] = useState<BrightnessSelection | null>(null);
  const [failure, setFailure] = useState<{ message: string; uncertain: boolean } | null>(null);
  const [uncertainUntil, setUncertainUntil] = useState(0);
  const submittingRef = useRef(false);
  const latestSettled = useRef<number | null>(null);
  const latest = newest(newest(panel?.lastCommand ?? null, records[0] ?? null), submitted);
  const submitting = attempt !== null;
  const pending = submitting || isPending(latest) || now < uncertainUntil;
  const draftMismatch = draft !== null && (!identity || !sameSession(draft.identity, identity));
  const requiresSelection = selectionRequired || draftMismatch;
  const target = attempt?.value ?? (draftMismatch ? null : draft?.value) ?? actual;
  const locked = !canSend || !identity || actual == null || pending;
  const disabled = locked || requiresSelection;

  useEffect(() => {
    if (draftMismatch) {
      setDraft(null);
      setSelectionRequired(true);
    }
  }, [draftMismatch]);

  useEffect(() => {
    if (submitted && latest && latest.id === submitted.id && !isPending(latest) &&
      latestSettled.current !== latest.id) {
      latestSettled.current = latest.id;
      setDraft(current => current && sameSession(current.identity, submitted) &&
        current.value === submitted.requestedValue ? null : current);
    }
  }, [submitted, latest]);

  async function sendBrightness() {
    if (disabled || target == null || !identity || submittingRef.current) return;
    const selection = draft ?? { value: target, identity };
    submittingRef.current = true;
    setDraft(selection);
    setAttempt(selection);
    setFailure(null);
    const controller = new AbortController();
    const timeout = window.setTimeout(() => controller.abort(), 7000);
    try {
      const record = await apiRequest<PanelCommand>(
        `/api/devices/${encodeURIComponent(deviceId)}/panel/brightness`,
        {
          method: 'POST', signal: controller.signal,
          body: JSON.stringify({ value: selection.value, expectedIdentity: selection.identity }),
        },
        csrfToken,
      );
      if (!sameSession(record, selection.identity) || record.requestedValue !== selection.value) {
        throw new Error('亮度命令响应与请求不匹配');
      }
      setSubmitted(record);
    } catch (error) {
      onAuthError(error);
      const uncertain = !(error instanceof ApiClientError) || error.status >= 500;
      setFailure({
        uncertain,
        message: uncertain
          ? `${selection.value}% 亮度请求的提交结果未确认，正在同步命令记录。请先核对回执再重试。`
          : error.message,
      });
      if (uncertain) setUncertainUntil(performance.now() + 6000);
      else {
        setDraft(null);
        if (error.status === 409) setSelectionRequired(true);
      }
    } finally {
      window.clearTimeout(timeout);
      submittingRef.current = false;
      setAttempt(null);
      refresh(['panel', 'panelCommands', 'linkEvents']);
    }
  }

  const matchesUnconfirmed = latest?.status === 'UNKNOWN' && canSend && sample &&
    actual === latest.requestedValue && latest.gatewayBoot === panel?.gatewayBoot &&
    latest.panelBoot === panel?.panelBoot && latest.session === panel?.session;
  const commandSessionChanged = latest !== null && identity !== null && !sameSession(latest, identity);
  const currentChanged = latest?.status === 'APPLIED' && canSend && !commandSessionChanged &&
    latest.actualValue != null && actual != null && actual !== latest.actualValue;
  const tone = latest?.status === 'APPLIED' ? 'good' : isPending(latest) || latest?.status === 'UNKNOWN'
    ? 'warn' : latest ? 'bad' : 'neutral';

  return <section className="panel-section brightness-card">
    <div className="panel-section-heading">
      <div><h2>点阵亮度控制</h2><p>STM32 回报的设定值</p></div>
      <button className="panel-text-button" type="button" onClick={() => onHistory(latest?.commandId)}>
        命令记录 <ArrowRight size={14}/>
      </button>
    </div>
    <div className="brightness-reading">
      <div className="brightness-grid-symbol" aria-hidden="true">
        {Array.from({ length: 25 }, (_, index) => <span key={index} data-lit={
          Math.abs(index % 5 - 2) + Math.abs(Math.floor(index / 5) - 2) <= 3
        } style={{ opacity: 0.18 + (actual ?? 0) / 122 }}/>)}
      </div>
      <div className="brightness-current">
        <span>{canSend ? '最近采样亮度' : actual != null ? '末次采样亮度' : '等待面板采样'}</span>
        <strong data-testid="panel-current-brightness">{actual ?? '—'}<small>{actual != null ? '%' : ''}</small></strong>
        <span>{clock(panel?.lastSampleAt)}</span>
      </div>
    </div>
    <label className="brightness-target" htmlFor="panel-brightness">
      <span>目标亮度</span>
      <output htmlFor="panel-brightness">{target == null ? '—' : target + '%'}</output>
    </label>
    <input id="panel-brightness" type="range" min={0} max={100} step={1} value={target ?? 0}
      disabled={locked} onChange={event => {
        if (!identity || locked) return;
        setDraft({ value: Number(event.target.value), identity });
        setSelectionRequired(false);
      }}/>
    <div className="brightness-limits"><span>0%</span><span>100%</span></div>
    <div className="brightness-action">
      <span className="brightness-action-note">
        {!canSend ? unavailableReason : !identity ? '等待有效面板会话' : submitting ? '正在提交请求…'
          : pending ? '等待上次请求完成' : requiresSelection ? '请重新选择目标亮度' : '以面板回执确认执行'}
      </span>
      <button data-testid="panel-send-brightness" type="button" className="button panel-primary"
        disabled={disabled} onClick={() => void sendBrightness()}>
        <Send size={15}/> {submitting ? '提交中…' : pending ? '等待回执' : '应用亮度'}
      </button>
    </div>

    <div className="brightness-feedback" aria-live="polite">
      <div className="brightness-feedback-title">
        <h3>{isPending(latest) || submitting ? '当前 Server 命令' : '最近 Server 命令'}</h3>
        {!submitting && latest && <span className={'panel-tone-' + tone} data-testid="panel-command-status">
          {latest.status === 'APPLIED' ? <CircleCheck size={14}/> : isPending(latest) ? <Clock3 size={14}/> : null}
          {commandLabel(latest.status)}
        </span>}
      </div>
      {requiresSelection && <p className="command-failure panel-tone-warn">面板会话已变化或需重新确认，请重新选择目标亮度。</p>}
      {failure && <p className={'command-failure panel-tone-' + (failure.uncertain ? 'warn' : 'bad')}>{failure.message}</p>}
      {submitting ? <p>正在提交 {target}% 的亮度请求</p> : latest ? <>
        <div className="brightness-result">
          <span>目标 <b>{latest.requestedValue}%</b></span>
          <span>回执 <b>{latest.actualValue == null ? '—' : latest.actualValue + '%'}</b></span>
          <span>{clock(latest.updatedAt)}</span>
        </div>
        <button type="button" className="command-id-link" onClick={() => onHistory(latest.commandId)}
          title="定位此命令的通信记录">{latest.commandId}</button>
        {commandSessionChanged && <p className="panel-tone-warn">此命令属于先前的面板会话。</p>}
        {currentChanged && <p className="panel-tone-warn">当前采样已变化，此回执对应上次 Server 命令。</p>}
        {matchesUnconfirmed && <p className="panel-tone-warn">当前读数与目标一致，原回执仍未确认。</p>}
      </> : <p>暂无调光命令记录</p>}
      {!submitting && <CommandProgress command={latest}/>}
    </div>
  </section>;
}
