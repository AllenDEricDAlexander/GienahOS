const API_BASE = (import.meta.env.VITE_API_BASE_URL || '').replace(/\/$/, '');

export class ApiClientError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

export function apiUrl(path: string): string {
  return `${API_BASE}${path}`;
}

export async function apiRequest<T>(
  path: string,
  options: RequestInit = {},
  csrfToken?: string,
): Promise<T> {
  const headers = new Headers(options.headers || {});
  const method = (options.method || 'GET').toUpperCase();
  if (method !== 'GET' && method !== 'HEAD' && csrfToken) {
    headers.set('X-CSRF-Token', csrfToken);
  }
  if (
    options.body &&
    !(options.body instanceof FormData) &&
    !headers.has('Content-Type')
  ) {
    headers.set('Content-Type', 'application/json');
  }

  const resp = await fetch(apiUrl(path), {
    ...options,
    method,
    headers,
    credentials: 'include',
    cache: 'no-store',
  });

  if (!resp.ok) {
    const errBody = await resp.json().catch(() => ({}));
    throw new ApiClientError(
      resp.status,
      errBody.error || `请求失败 (HTTP ${resp.status})`,
    );
  }
  return resp.json() as Promise<T>;
}

export function fmtKb(bytes: number | null | undefined, digits = 1): string {
  if (bytes == null || Number.isNaN(bytes)) return '—';
  return `${(bytes / 1024).toFixed(digits)} KB`;
}

export function fmtUptime(ms: number | null | undefined): string {
  const s = Math.floor((ms || 0) / 1000);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
}

export function formatRuntimeLabel(mode: string | null | undefined): string {
  if (!mode) return 'Legacy / Official SDK';
  const m = mode.toLowerCase();
  if (m === 'sdk') return 'GienahOS SDK-Hosted (lwIP2)';
  if (m === 'rtos') return 'GienahOS Native RTOS';
  return mode;
}
