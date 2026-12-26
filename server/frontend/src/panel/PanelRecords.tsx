import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, Download, Search, X } from 'lucide-react';
import { apiRequest } from '../api';
import type { Resource } from '../useConsoleData';
import type { CursorPage, LinkEventRecord, LogFilters, PanelCommand } from './types';
import { emptyLogFilters, isPending } from './types';
import { clock, commandLabel, count, dateTime, hexId } from './presentation';

interface PageState<T> {
  path: string;
  value: CursorPage<T> | null;
  error: string | null;
  loading: boolean;
}

/** Filtered pages are requested independently of the live, unfiltered page.
 * Any request for the previous query is cancelled when a filter or cursor changes. */
function useRemotePage<T>(path: string | null, base: Resource<CursorPage<T>>,
  live: boolean, onAuthError: (error: unknown) => void) {
  const [result, setResult] = useState<PageState<T> | null>(null);
  const requestRef = useRef<() => void>(() => {});
  const lastRevision = useRef(base.fetchedAt);

  useEffect(() => {
    if (!path) return;
    let closed = false;
    let inFlight = false;
    let queued = false;
    let controller: AbortController | null = null;

    function request() {
      if (!path || closed) return;
      if (inFlight) {
        queued = true;
        return;
      }
      inFlight = true;
      const current = new AbortController();
      controller = current;
      const timeout = window.setTimeout(() => current.abort(), 8000);
      setResult(previous => ({
        path, value: previous?.path === path ? previous.value : null,
        error: null, loading: true,
      }));
      void apiRequest<CursorPage<T>>(path, { signal: current.signal })
        .then(value => { if (!closed) setResult({ path, value, error: null, loading: false }); })
        .catch(error => {
          if (closed) return;
          onAuthError(error);
          setResult(previous => ({
            path, value: previous?.path === path ? previous.value : null,
            error: error instanceof Error ? error.message : '记录同步失败', loading: false,
          }));
        })
        .finally(() => {
          window.clearTimeout(timeout);
          inFlight = false;
          if (queued && !closed) {
            queued = false;
            request();
          }
        });
    }

    requestRef.current = request;
    request();
    return () => {
      closed = true;
      requestRef.current = () => {};
      controller?.abort();
    };
  }, [path, onAuthError]);

  useEffect(() => {
    if (path && live && lastRevision.current !== base.fetchedAt) requestRef.current();
    lastRevision.current = base.fetchedAt;
  }, [base.fetchedAt, live, path]);

  if (!path) {
    return { value: base.value, error: base.error, loading: base.fetchedAt == null && base.error == null };
  }
  return result?.path === path ? result : { value: null, error: null, loading: true };
}

function fieldText(value: unknown): string {
  if (value == null) return '';
  let string = String(value);
  // Spreadsheet formulas in device-generated text are treated as plain text.
  if (typeof value === 'string' && /^[\t\r\n ]*[=+\-@]/.test(string)) string = "'" + string;
  return '"' + string.replace(/"/g, '""') + '"';
}

function downloadCsv(filename: string, rows: unknown[][]) {
  const content = '\ufeff' + rows.map(row => row.map(fieldText).join(',')).join('\r\n');
  const url = URL.createObjectURL(new Blob([content], { type: 'text/csv;charset=utf-8' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function sourceName(source: string) {
  return ({ gateway: 'ESP8266', panel: 'STM32', server: 'Server' } as Record<string, string>)[source] ?? source;
}

function dirName(direction: string) {
  return ({ tx: '发送', rx: '接收', local: '本地' } as Record<string, string>)[direction] ?? direction;
}

function eventTone(level: string) {
  return level === 'ERROR' ? 'bad' : level === 'WARN' ? 'warn' : 'neutral';
}

const eventLabels: Record<string, string> = {
  HELLO: '握手请求', HELLO_ACK: '握手应答', ONLINE: '链路恢复', OFFLINE: '链路离线',
  UART_ONLINE: 'UART 已连接', UART_OFFLINE: 'UART 已离线', TELEMETRY_STALE: '面板采样超时',
  SET: '亮度下发', RESULT: '收到面板回执', RETRY: '命令重试', TIMEOUT: '回执超时',
  CRC: 'CRC 校验错误', FORMAT: '帧格式错误', OVERFLOW: '接收溢出', STALE: '旧帧拒绝',
  DUPLICATE: '重复命令已识别', TX_BUSY: '串口发送繁忙',
  MQTT_UP: 'MQTT 会话连接', MQTT_DOWN: 'MQTT 会话断开',
  WIFI_UP: '网关网络已连接', WIFI_DOWN: '网关网络断开',
  COMMAND_REQUEST: 'Server 创建命令', PENDING: '命令等待下发',
  SENT: '网关已发送 UART', APPLIED: '面板执行已确认',
  REJECTED: '命令拒绝', BUSY: '设备忙', CONFLICT: '命令或会话冲突', EXPIRED: '命令过期',
  COMMAND_UNKNOWN: '命令结果未确认', UNKNOWN: '命令结果未确认',
};

function eventLabel(event: LinkEventRecord): string {
  if (event.kind === 'SET' && event.source === 'panel') return '面板亮度已设置';
  if (event.kind === 'OFFLINE' && event.commandId) return '离线命令被拒绝';
  return eventLabels[event.kind] ?? '其他通信事件';
}

function CommandId({ id, onClick }: { id: string; onClick: () => void }) {
  const short = id.length > 17 ? id.slice(0,8) + '…' + id.slice(-4) : id;
  return <button type="button" className="command-id-link" onClick={onClick}
    aria-label={'追踪命令 ' + id} title={id + ' · 点击追踪'}>
    <span className="command-id-desktop">{id}</span>
    <span className="command-id-mobile">{short} <span className="command-id-action">追踪</span></span>
  </button>;
}

export function RecentLinkEvents({ events, onOpen }: { events: LinkEventRecord[]; onOpen: () => void }) {
  return <section className="panel-section recent-events-section">
    <div className="panel-section-heading">
      <h2>最近通信事件</h2>
      <button className="panel-text-button" type="button" onClick={onOpen}>全部通信日志 <ChevronRight size={15}/></button>
    </div>
    {!events.length ? <div className="panel-empty">等待通信事件上报</div> :
      <div className="panel-recent-events">{events.slice(0, 5).map(event => <div key={event.id}>
        <span className={'panel-tone-' + eventTone(event.level)}>{clock(event.receivedAt)}</span>
        <span><strong>{eventLabel(event)}</strong><small>{sourceName(event.source)} · {dirName(event.direction)}</small></span>
        <code>{event.kind}</code>
        <span className="event-seq">{event.seq == null ? '—' : '#' + event.seq}</span>
      </div>)}</div>}
  </section>;
}

function Pager({ page, hasNext, loading, onBack, onNext }: {
  page: number; hasNext: boolean; loading: boolean; onBack: () => void; onNext: () => void;
}) {
  return <div className="panel-pagination">
    <span>第 {page} 页{page > 1 ? ' · 历史快照' : ' · 最近记录'}</span>
    <div>
      <button className="button secondary sm" type="button" disabled={page === 1 || loading} onClick={onBack}><ChevronLeft size={15}/>上一页</button>
      <button className="button secondary sm" type="button" disabled={!hasNext || loading} onClick={onNext}>下一页<ChevronRight size={15}/></button>
    </div>
  </div>;
}

function useCursor() {
  const [stack, setStack] = useState<(number | null)[]>([null]);
  return {
    before: stack.at(-1) ?? null,
    page: stack.length,
    back: () => setStack(previous => previous.length > 1 ? previous.slice(0, -1) : previous),
    next: (cursor: number) => setStack(previous => previous.at(-1) === cursor ? previous : [...previous, cursor]),
    reset: () => setStack([null]),
  };
}

function EventDetail({ event, onClose }: { event: LinkEventRecord; onClose: () => void }) {
  return <div className="panel-event-detail">
    <div className="panel-section-heading">
      <h3>{eventLabel(event)} · <code>{event.kind}</code> · #{event.id}</h3>
      <button type="button" className="console-icon-button" aria-label="关闭事件详情" onClick={onClose}><X size={16}/></button>
    </div>
    <dl className="event-detail-fields">
      <div><dt>接收时间</dt><dd>{dateTime(event.receivedAt)}</dd></div>
      <div><dt>网关 Tick</dt><dd>{count(event.gatewayTick)} ms</dd></div>
      <div><dt>网关 Boot ID</dt><dd>{hexId(event.gatewayBoot)}</dd></div>
      <div><dt>面板 Boot ID</dt><dd>{hexId(event.panelBoot)}</dd></div>
      <div><dt>会话 / 事件序号</dt><dd>{count(event.session)} / {count(event.eventId)}</dd></div>
      <div><dt>帧序号 / 值</dt><dd>{count(event.seq)} / {count(event.value)}</dd></div>
      <div><dt>命令 ID</dt><dd>{event.commandId ?? '—'}</dd></div>
    </dl>
  </div>;
}

interface Props {
  deviceId: string;
  events: Resource<CursorPage<LinkEventRecord>>;
  commands: Resource<CursorPage<PanelCommand>>;
  filters: LogFilters;
  onFilters: (filters: LogFilters) => void;
  onAuthError: (error: unknown) => void;
}

export function PanelRecords({ deviceId, events, commands, filters, onFilters, onAuthError }: Props) {
  const [draft, setDraft] = useState(filters);
  const [eventCursor, setEventCursor] = useState<{ search: string; values: (number | null)[] }>({search: '', values: [null]});
  const [detailId, setDetailId] = useState<number | null>(null);
  const commandCursor = useCursor();
  const eventSection = useRef<HTMLElement>(null);
  const eventHeading = useRef<HTMLHeadingElement>(null);
  const commandInput = useRef<HTMLInputElement>(null);
  const base = '/api/devices/' + encodeURIComponent(deviceId);
  const filterQuery = useMemo(() => {
    const params = new URLSearchParams();
    Object.entries(filters).forEach(([key, value]) => {
      if (value.trim()) params.set(key, value.trim());
    });
    return params.toString();
  }, [filters]);
  const eventStack = eventCursor.search === filterQuery ? eventCursor.values : [null];
  const eventBefore = eventStack.at(-1) ?? null;
  const eventPath = filterQuery || eventBefore != null
    ? base + '/link/events?limit=100' + (filterQuery ? '&' + filterQuery : '') + (eventBefore != null ? '&before=' + eventBefore : '')
    : null;
  const commandPath = commandCursor.before == null ? null :
    base + '/panel/commands?limit=100&before=' + commandCursor.before;
  const eventPage = useRemotePage(eventPath, events, eventBefore == null, onAuthError);
  const commandPage = useRemotePage(commandPath, commands, false, onAuthError);
  const eventRows = eventPage.value?.items ?? [];
  const commandRows = commandPage.value?.items ?? [];
  const detail = eventRows.find(row => row.id === detailId);

  useEffect(() => {
    setDraft(filters);
    setDetailId(null);
  }, [filters]);

  function apply(newFilters: LogFilters) {
    setEventCursor({ search: '', values: [null] });
    setDetailId(null);
    onFilters(newFilters);
  }

  function traceCommand(commandId: string) {
    apply({ ...emptyLogFilters, commandId });
    eventSection.current?.scrollIntoView({ block: 'start', behavior: 'instant' });
    eventHeading.current?.focus({ preventScroll: true });
  }

  function exportEvents() {
    downloadCsv('gienah-' + deviceId.replace(/[^a-zA-Z0-9_-]/g, '_') + '-link-events.csv', [
      ['deviceId', 'receivedAt', 'gatewayBoot', 'panelBoot', 'session', 'gatewayTick', 'eventId', 'source', 'direction', 'kind', 'level', 'seq', 'value', 'commandId'],
      ...eventRows.map(e => [e.deviceId, e.receivedAt, e.gatewayBoot, e.panelBoot, e.session,
        e.gatewayTick, e.eventId, e.source, e.direction, e.kind, e.level, e.seq, e.value, e.commandId]),
    ]);
  }

  function exportCommands() {
    downloadCsv('gienah-' + deviceId.replace(/[^a-zA-Z0-9_-]/g, '_') + '-commands.csv', [
      ['deviceId', 'commandId', 'requestedValue', 'actualValue', 'status', 'message', 'issuedAt', 'updatedAt', 'ackedAt', 'gatewayBoot', 'panelBoot', 'session', 'seq'],
      ...commandRows.map(c => [c.deviceId, c.commandId, c.requestedValue, c.actualValue, c.status, c.message,
        c.issuedAt, c.updatedAt, c.ackedAt, c.gatewayBoot, c.panelBoot, c.session, c.seq]),
    ]);
  }

  return <div className="panel-stack">
    <section className="panel-section" ref={eventSection}>
      <div className="panel-section-heading">
        <div><h2 ref={eventHeading} tabIndex={-1}>通信日志</h2><p>按服务器接收时间倒序</p></div>
        <button type="button" className="button secondary sm" disabled={!eventRows.length} onClick={exportEvents}>
          <Download size={15}/>导出当前页 CSV
        </button>
      </div>
      <form className="panel-log-filters" onSubmit={event => { event.preventDefault(); apply(draft); }}>
        <label>来源<select aria-label="来源" value={draft.source} onChange={e => setDraft({...draft, source: e.target.value})}>
          <option value="">全部端点</option><option value="gateway">ESP8266</option><option value="panel">STM32</option><option value="server">Server</option>
        </select></label>
        <label>级别<select aria-label="级别" value={draft.level} onChange={e => setDraft({...draft, level: e.target.value})}>
          <option value="">全部</option><option value="INFO">INFO</option><option value="WARN">WARN</option><option value="ERROR">ERROR</option>
        </select></label>
        <label>方向<select aria-label="方向" value={draft.direction} onChange={e => setDraft({...draft, direction: e.target.value})}>
          <option value="">双向 / 本地</option><option value="tx">发送</option><option value="rx">接收</option><option value="local">本地</option>
        </select></label>
        <label>事件类型<input aria-label="事件类型" placeholder="例如 CRC" value={draft.kind} onChange={e => setDraft({...draft, kind: e.target.value.toUpperCase()})}/></label>
        <label>命令 ID<input ref={commandInput} aria-label="命令 ID" title={draft.commandId || undefined} placeholder="完整 Command ID" value={draft.commandId} onChange={e => setDraft({...draft, commandId: e.target.value})}/></label>
        <div className="panel-filter-actions">
          <button type="submit" className="button panel-primary sm"><Search size={14}/>筛选</button>
          <button type="button" className="button secondary sm" onClick={() => apply({...emptyLogFilters})}>重置</button>
        </div>
      </form>
      {filters.commandId && <div className="panel-command-filter-value">
        <code>{filters.commandId}</code>
        <button type="button" className="panel-text-button" onClick={() => { commandInput.current?.focus(); commandInput.current?.select(); }}>选择完整 ID</button>
      </div>}
      <div className="panel-record-meta">
        <span>{filterQuery ? '已筛选' : '全部事件'} · {eventRows.length} 条</span>
        {eventPage.loading && <span>同步中…</span>}
        {eventPage.error && <span className="panel-tone-bad" role="alert">{eventPage.error} · 保留已加载记录</span>}
      </div>
      <div className="table-scroll-hint">横向滑动查看命令 ID 与详情</div>
      <div className="table-wrap panel-table-wrap" tabIndex={0} aria-label="通信事件表，可横向滚动">
        <table className="panel-table event-table">
          <thead><tr>{['接收时间', '级别', '端点 / 方向', '事件', '序号', '值', '命令 ID', '详情'].map(label => <th scope="col" key={label}>{label}</th>)}</tr></thead>
          <tbody>
            {!eventRows.length && <tr><td colSpan={8} className="panel-empty">{eventPage.loading ? '正在读取通信事件' : eventPage.error ? '无法读取通信日志' : '暂无符合条件的通信日志'}</td></tr>}
            {eventRows.map(event => <tr key={event.id} data-level={event.level}>
              <td title={dateTime(event.receivedAt)} className="panel-mono">{clock(event.receivedAt)}</td>
              <td><span className={'panel-tone-' + eventTone(event.level)}>{event.level}</span></td>
              <td>{sourceName(event.source)} <span className="muted">{dirName(event.direction)}</span></td>
              <td className="event-kind"><strong>{eventLabel(event)}</strong><code>{event.kind}</code></td>
              <td className="panel-mono">{count(event.seq)}</td><td>{count(event.value)}</td>
              <td>{event.commandId ? <CommandId id={event.commandId} onClick={() => traceCommand(event.commandId!)}/> : '—'}</td>
              <td><button type="button" className="panel-text-button" aria-expanded={detailId === event.id}
                onClick={() => setDetailId(detailId === event.id ? null : event.id)}>详情</button></td>
            </tr>)}
          </tbody>
        </table>
      </div>
      {detail && <EventDetail event={detail} onClose={() => setDetailId(null)}/>}
      <Pager page={eventStack.length} hasNext={eventPage.value?.nextBefore != null} loading={eventPage.loading}
        onBack={() => {
          setDetailId(null);
          setEventCursor({ search: filterQuery, values: eventStack.slice(0, -1) });
        }}
        onNext={() => {
          if (eventPage.value?.nextBefore == null) return;
          setDetailId(null);
          setEventCursor({ search: filterQuery, values: [...eventStack, eventPage.value.nextBefore] });
        }}/>
    </section>

    <section className="panel-section">
      <div className="panel-section-heading">
        <div><h2>Server 调光指令</h2><p>根据命令 ID 查询 UART 发送与回执</p></div>
        <button type="button" className="button secondary sm" disabled={!commandRows.length} onClick={exportCommands}><Download size={15}/>导出当前页 CSV</button>
      </div>
      {commandPage.error && <p className="panel-tone-bad" role="alert">{commandPage.error}</p>}
      <div className="table-scroll-hint">点击命令 ID 追踪并查看完整编号 · 横向滑动查看回执</div>
      <div className="table-wrap panel-table-wrap" tabIndex={0} aria-label="调光指令表，可横向滚动">
        <table className="panel-table">
          <thead><tr>{['下发时间', '命令 ID', '目标', '回执值', '状态', '回执耗时', '追踪'].map(label => <th scope="col" key={label}>{label}</th>)}</tr></thead>
          <tbody>
            {!commandRows.length && <tr><td colSpan={7} className="panel-empty">{commandPage.loading ? '正在读取命令记录' : commandPage.error ? '无法读取命令记录' : '暂无 Server 调光指令'}</td></tr>}
            {commandRows.map(command => {
              const tone = command.status === 'APPLIED' ? 'good' : isPending(command) || command.status === 'UNKNOWN' ? 'warn' : 'bad';
              const elapsed = command.ackedAt ? Date.parse(command.ackedAt) - Date.parse(command.issuedAt) : null;
              return <tr key={command.id}>
                <td title={dateTime(command.issuedAt)} className="panel-mono">{clock(command.issuedAt)}</td>
                <td><CommandId id={command.commandId} onClick={() => traceCommand(command.commandId)}/></td>
                <td>{command.requestedValue}%</td>
                <td>{command.actualValue == null ? '—' : command.actualValue + '%'}</td>
                <td className="event-kind"><strong className={'panel-tone-' + tone} title={command.message}>{commandLabel(command.status)}</strong><code>{command.status}</code></td>
                <td>{elapsed != null && elapsed >= 0 ? count(elapsed) + ' ms' : '—'}</td>
                <td><button type="button" className="panel-text-button" onClick={() => traceCommand(command.commandId)}>通信日志</button></td>
              </tr>;
            })}
          </tbody>
        </table>
      </div>
      <Pager page={commandCursor.page} hasNext={commandPage.value?.nextBefore != null} loading={commandPage.loading}
        onBack={commandCursor.back} onNext={() => {
          if (commandPage.value?.nextBefore != null) commandCursor.next(commandPage.value.nextBefore);
        }}/>
    </section>
  </div>;
}
