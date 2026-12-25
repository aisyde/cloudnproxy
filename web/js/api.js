// 唯一 HTTP 出口：所有认证、业务 API 与 SSE 请求都复用这里的基地址、Bearer 与错误处理。
import {
  DEFAULT_API_BASE, TOKEN_STORAGE_KEY, API_BASE_STORAGE_KEY,
  normalizeApiBase, sanitizeConfigPatch,
} from './core.js';

const publicPaths = new Set(['/auth/state', '/auth/login']);

function storage() {
  try {
    return globalThis.localStorage || globalThis.window?.localStorage || null;
  } catch {
    return null;
  }
}

export function getToken() {
  return storage()?.getItem(TOKEN_STORAGE_KEY) || '';
}

export function setToken(token) {
  const s = storage();
  if (!s) return;
  if (token) s.setItem(TOKEN_STORAGE_KEY, String(token));
  else s.removeItem(TOKEN_STORAGE_KEY);
}

export function clearToken() {
  setToken('');
}

export function getApiBase() {
  const cfg = globalThis.window?.__CLOUDNPROXY_CONFIG__
    || globalThis.__CLOUDNPROXY_CONFIG__
    || {};
  return normalizeApiBase(storage()?.getItem(API_BASE_STORAGE_KEY) || cfg.api_base_url || DEFAULT_API_BASE);
}

export function setApiBase(value, { persist = true } = {}) {
  const next = normalizeApiBase(value);
  let previous = '';
  try { previous = getApiBase(); } catch { /* 无效旧配置也允许被新地址替换 */ }
  const cfg = globalThis.window?.__CLOUDNPROXY_CONFIG__
    || globalThis.__CLOUDNPROXY_CONFIG__
    || {};
  cfg.api_base_url = next;
  if (globalThis.window) globalThis.window.__CLOUDNPROXY_CONFIG__ = cfg;
  else globalThis.__CLOUDNPROXY_CONFIG__ = cfg;
  if (persist) {
    if (next === DEFAULT_API_BASE) storage()?.removeItem(API_BASE_STORAGE_KEY);
    else storage()?.setItem(API_BASE_STORAGE_KEY, next);
  }
  if (previous && previous !== next) clearToken();
  return next;
}

export function buildApiUrl(path = '', query, baseUrl) {
  const base = baseUrl === undefined ? getApiBase() : normalizeApiBase(baseUrl);
  const suffix = path.startsWith('/') ? path : `/${path}`;
  let url = `${base}${suffix}`;
  if (query && typeof query === 'object') {
    const pairs = [];
    for (const [k, v] of Object.entries(query)) {
      if (v === undefined || v === null || v === '') continue;
      pairs.push(`${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`);
    }
    if (pairs.length) url += (url.includes('?') ? '&' : '?') + pairs.join('&');
  }
  return url;
}

export class ApiError extends Error {
  constructor(message, { status = 0, code = '', title = '', detail = '', problem = null, retryAfter = null, cause = undefined } = {}) {
    super(message || detail || title || `HTTP ${status}`);
    this.name = 'ApiError';
    this.status = status;
    this.code = code || '';
    this.title = title || '';
    this.detail = detail || message || '';
    this.problem = problem;
    this.retryAfter = retryAfter;
    if (cause !== undefined) this.cause = cause;
  }
}

function fallbackCode(status) {
  switch (status) {
    case 400: return 'validation_failed';
    case 401: return 'unauthorized';
    case 403: return 'forbidden';
    case 404: return 'not_found';
    case 409: return 'conflict';
    case 413: return 'payload_too_large';
    case 429: return 'rate_limited';
    case 500: return 'internal_error';
    case 502: return 'upstream_failed';
    case 504: return 'upstream_timeout';
    default: return 'http_error';
  }
}

let authHandlers = {};
let extraAuthListeners = new Set();
const responseObservers = new Set();

export function setAuthHandlers(handlers = {}) {
  authHandlers = handlers || {};
}

export function addAuthListener(fn) {
  extraAuthListeners.add(fn);
  return () => extraAuthListeners.delete(fn);
}

function notifyAuth(kind, err) {
  try { authHandlers[kind]?.(err); } catch { /* 回调错误不影响请求抛出 */ }
  for (const fn of extraAuthListeners) {
    try { fn(kind, err); } catch { /* 忽略单个监听器异常 */ }
  }
}

export function onApiResponse(fn) {
  responseObservers.add(fn);
  return () => responseObservers.delete(fn);
}

function notifyResponseObservers(data, meta) {
  for (const fn of responseObservers) {
    try { fn(data, meta); } catch { /* 忽略观察器异常 */ }
  }
}

export function makeAbortSignal(callerSignal, timeoutMs = 15000) {
  const ctrl = new AbortController();
  let timedOut = false;
  let timer = null;
  const onAbort = () => {
    try { ctrl.abort(callerSignal?.reason); } catch { ctrl.abort(); }
  };
  if (callerSignal) {
    if (callerSignal.aborted) onAbort();
    else callerSignal.addEventListener('abort', onAbort, { once: true });
  }
  if (timeoutMs && timeoutMs > 0) {
    timer = setTimeout(() => {
      timedOut = true;
      ctrl.abort();
    }, timeoutMs);
  }
  return {
    signal: ctrl.signal,
    wasTimedOut: () => timedOut,
    cleanup() {
      if (timer) clearTimeout(timer);
      if (callerSignal) callerSignal.removeEventListener('abort', onAbort);
    },
  };
}

export async function parseResponseBody(res) {
  if (res.status === 204 || res.status === 205) return { isJson: false, value: null, text: '' };
  const text = await res.text();
  const contentType = String(res.headers?.get?.('content-type') || '').toLowerCase();
  const trimmed = text.trim();
  if (!trimmed) return { isJson: false, value: null, text: '' };
  if (contentType.includes('json') || trimmed.startsWith('{') || trimmed.startsWith('[')) {
    try {
      return { isJson: true, value: JSON.parse(text), text };
    } catch {
      // 非合法 JSON，回退原文
    }
  }
  return { isJson: false, value: text, text };
}

export async function toApiError(res, parsed) {
  let problem = null;
  let code = '';
  let title = '';
  let detail = '';
  if (parsed?.isJson && parsed.value && typeof parsed.value === 'object') {
    problem = parsed.value;
    if (typeof problem.code === 'string') code = problem.code;
    if (typeof problem.title === 'string') title = problem.title;
    if (typeof problem.detail === 'string') detail = problem.detail;
    else if (typeof problem.error === 'string') detail = problem.error;
  } else if (typeof parsed?.text === 'string' && parsed.text.trim()) {
    detail = parsed.text.trim().slice(0, 300);
  }
  if (!code) code = fallbackCode(res.status);
  if (!detail) detail = title || res.statusText || `HTTP ${res.status}`;
  const retryAfterRaw = res.headers?.get?.('retry-after');
  const retryAfter = retryAfterRaw != null && retryAfterRaw !== '' ? Number(retryAfterRaw) : null;
  return new ApiError(detail, {
    status: res.status,
    code,
    title,
    detail,
    problem,
    retryAfter: Number.isFinite(retryAfter) ? retryAfter : null,
  });
}

async function handleHttpFailure(res, parsed, path, { allowAuthPrompt = true } = {}) {
  const err = await toApiError(res, parsed);
  if (res.status === 401) {
    if (path !== '/auth/login') {
      clearToken();
      if (allowAuthPrompt) notifyAuth('onUnauthorized', err);
    }
  } else if (res.status === 403 && err.code === 'password_change_required') {
    if (allowAuthPrompt) notifyAuth('onPasswordChangeRequired', err);
  }
  throw err;
}

export async function request(path, options = {}) {
  const {
    method = 'GET',
    body,
    query,
    headers = {},
    signal,
    timeoutMs = 15000,
    auth = true,
    rawResponse = false,
    baseUrl,
  } = options;

  const url = buildApiUrl(path, query, baseUrl);
  const hdrs = { Accept: 'application/json', ...headers };
  const token = auth ? getToken() : '';
  if (token) hdrs.Authorization = `Bearer ${token}`;

  let payload;
  if (body !== undefined) {
    if (typeof body === 'string' || body instanceof Uint8Array) payload = body;
    else {
      payload = JSON.stringify(body);
      if (!hdrs['Content-Type'] && !hdrs['content-type']) hdrs['Content-Type'] = 'application/json';
    }
  }

  const abort = makeAbortSignal(signal, timeoutMs);
  let res;
  try {
    res = await fetch(url, {
      method,
      headers: hdrs,
      body: payload,
      signal: abort.signal,
      credentials: 'omit',
    });
  } catch (cause) {
    abort.cleanup();
    if (signal?.aborted) {
      const e = new ApiError('请求已取消', { status: 0, code: 'aborted', cause });
      e.name = 'AbortError';
      throw e;
    }
    if (abort.wasTimedOut()) {
      throw new ApiError('请求超时，请稍后重试', { status: 0, code: 'request_timeout', cause });
    }
    throw new ApiError('无法连接服务器：' + (cause?.message || String(cause)), {
      status: 0,
      code: 'network_error',
      cause,
    });
  }

  if (!res.ok) {
    let parsed;
    try {
      parsed = await parseResponseBody(res);
    } catch (cause) {
      abort.cleanup();
      throw new ApiError('读取错误响应失败', { status: res.status, code: fallbackCode(res.status), cause });
    }
    abort.cleanup();
    return handleHttpFailure(res, parsed, path, { allowAuthPrompt: options.allowAuthPrompt !== false });
  }

  const parsed = await parseResponseBody(res);
  abort.cleanup();
  if (rawResponse) return { data: parsed.value, response: res };
  if (parsed.isJson && parsed.value !== null) {
    notifyResponseObservers(parsed.value, { path, method, status: res.status });
  }
  return parsed.value;
}

// SSE 专用原始流请求：同样复用基地址、Bearer 与 Problem Details 解析，不在 URL 放 token。
export async function openEventStream({ signal } = {}) {
  const url = buildApiUrl('/events');
  const hdrs = { Accept: 'text/event-stream' };
  const token = getToken();
  if (token) hdrs.Authorization = `Bearer ${token}`;
  let res;
  try {
    res = await fetch(url, { method: 'GET', headers: hdrs, signal, credentials: 'omit' });
  } catch (cause) {
    if (signal?.aborted) {
      const err = new ApiError('连接已中止', { status: 0, code: 'aborted', cause });
      err.name = 'AbortError';
      throw err;
    }
    throw new ApiError('无法建立实时事件连接：' + (cause?.message || String(cause)), {
      status: 0,
      code: 'network_error',
      cause,
    });
  }
  if (!res.ok) {
    const parsed = await parseResponseBody(res).catch(() => ({ isJson: false, value: null, text: '' }));
    await handleHttpFailure(res, parsed, '/events');
  }
  return res;
}

function targetArgs(ipOrObj, port) {
  if (ipOrObj && typeof ipOrObj === 'object') {
    const out = { ip: String(ipOrObj.ip) };
    out.port = Number(ipOrObj.port ?? 443);
    return out;
  }
  return { ip: String(ipOrObj), port: Number(port ?? 443) };
}

export const api = {
  request,
  setAuthHandlers,
  addAuthListener,
  onApiResponse,
  getToken,
  setToken,
  clearToken,
  getApiBase,
  setApiBase,
  buildApiUrl,
  getAuthState: (options = {}) => request('/auth/state', { auth: false, ...options }),

  login: async (username, password) => {
    const res = await request('/auth/login', {
      method: 'POST',
      body: { username, password },
      auth: false,
    });
    if (res?.token) setToken(res.token);
    return res;
  },

  changePassword: async (newPassword) => {
    const res = await request('/auth/password', {
      method: 'PUT',
      body: { new_password: newPassword },
    });
    if (res?.token) setToken(res.token);
    return res;
  },

  getStatus: () => request('/status'),
  getConfig: () => request('/config'),

  putConfig: (baseRevisionOrBody, configObj) => {
    const body = baseRevisionOrBody && typeof baseRevisionOrBody === 'object'
      ? baseRevisionOrBody
      : { base_revision: baseRevisionOrBody, config: configObj };
    return request('/config', {
      method: 'PUT',
      body: { base_revision: body.base_revision, config: sanitizeConfigPatch(body.config || {}) },
    });
  },

  patchConfig: (baseRevisionOrBody, patchObj) => {
    const body = baseRevisionOrBody && typeof baseRevisionOrBody === 'object'
      ? baseRevisionOrBody
      : { base_revision: baseRevisionOrBody, config: patchObj };
    return request('/config', {
      method: 'PATCH',
      body: { base_revision: body.base_revision, config: sanitizeConfigPatch(body.config || {}) },
    });
  },

  startProxy: () => request('/proxy/start', { method: 'POST' }),
  stopProxy: () => request('/proxy/stop', { method: 'POST' }),

  getNodes: () => request('/nodes'),
  resolveNodes: (domain) => {
    const d = typeof domain === 'string' ? domain.trim() : '';
    return request('/nodes/resolve', { method: 'POST', body: d ? { domain: d } : {} });
  },
  setCurrentNode: (ipOrObj, port) =>
    request('/nodes/current', { method: 'PUT', body: targetArgs(ipOrObj, port) }),

  benchmarkNode: (ipOrObj, port) =>
    request('/nodes/benchmark', { method: 'POST', body: targetArgs(ipOrObj, port), timeoutMs: 90000 }),

  createBenchmarkRun: (onlyMissing = false, autoPick = false) => {
    let om = onlyMissing;
    let ap = autoPick;
    if (onlyMissing && typeof onlyMissing === 'object' && 'auto_pick' in onlyMissing) {
      om = onlyMissing.only_missing;
      ap = onlyMissing.auto_pick;
    }
    return request('/benchmark-runs', {
      method: 'POST',
      body: { only_missing: om === true, auto_pick: ap === true },
    });
  },

  getLatestBenchmarkRun: async () => {
    try {
      return await request('/benchmark-runs/latest');
    } catch (err) {
      if (err?.status === 404 || err?.code === 'benchmark_not_found') return null;
      throw err;
    }
  },

  getBenchmarkRun: async (runId) => {
    try {
      return await request(`/benchmark-runs/${encodeURIComponent(runId)}`);
    } catch (err) {
      if (err?.status === 404 || err?.code === 'benchmark_not_found') return null;
      throw err;
    }
  },

  getSpeedUrls: () => request('/speed-urls'),
  setCurrentSpeedUrl: (urlOrObj) => {
    const url = urlOrObj && typeof urlOrObj === 'object' ? urlOrObj.url : urlOrObj;
    return request('/speed-urls/current', { method: 'PUT', body: { url: String(url ?? '') } });
  },
  deleteSpeedUrl: (url) =>
    request('/speed-urls', { method: 'DELETE', query: { url: String(url ?? '') } }),

  getInterfaces: () => request('/interfaces'),

  getLogs: ({ limit = 200, level, q } = {}) =>
    request('/logs', { query: { limit, level: level || undefined, q: q || undefined } }),
  clearLogs: () => request('/logs', { method: 'DELETE' }),

  checkUpdate: () => request('/update', { timeoutMs: 30000 }),
  resetSystem: () => request('/system/reset', { method: 'POST', body: { confirmation: 'RESET' } }),
};

export default api;
