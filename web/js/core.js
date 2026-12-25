// 纯函数与常量：不依赖 DOM，可在浏览器与 Node 测试中直接加载。

export const DEFAULT_API_BASE = '/api/v1';
export const TOKEN_STORAGE_KEY = 'cnp.token';
export const API_BASE_STORAGE_KEY = 'cnp.apiBase';
export const BACKEND_ADDRESS_STORAGE_KEY = 'cnp.backendAddress';
export const BACKEND_TLS_STORAGE_KEY = 'cnp.backendTls';
export const THEME_STORAGE_KEY = 'cnp.theme';
export const CONNECTION_PROBE_TIMEOUT_MS = 1000;

// ConfigView 中全部普通可写字段（17 个；不含只读字段、凭证、speed_urls、nodes）。
export const CONFIG_FIELDS = Object.freeze([
  'listen_host',
  'listen_port',
  'allow_lan',
  'resolve_domain',
  'auto_start',
  'fake_host',
  'max_conns',
  'chain_enabled',
  'chain_addr',
  'egress_interface',
  'connect_timeout_ms',
  'tcp_nodelay',
  'tunnel_pool',
  'auto_reconnect',
  'auto_switch',
  'log_level',
  'log_file',
]);

export const CONFIG_FIELD_SET = new Set(CONFIG_FIELDS);
export const INTEGER_CONFIG_FIELDS = new Set(['listen_port', 'max_conns', 'connect_timeout_ms']);
export const BOOLEAN_CONFIG_FIELDS = new Set([
  'allow_lan', 'auto_start', 'chain_enabled', 'tcp_nodelay',
  'tunnel_pool', 'auto_reconnect', 'auto_switch',
]);

export const LOG_LEVELS = Object.freeze({ TRACE: 0, DEBUG: 1, INFO: 2, WARN: 3, ERROR: 4 });
export const RECONNECT_BASES_MS = Object.freeze([1000, 2000, 4000, 8000, 15000, 30000]);
export const THEME_VALUES = new Set(['system', 'light', 'dark']);

export function normalizeApiBase(raw, pageOrigin) {
  let value = raw == null ? '' : String(raw).trim();
  if (!value) return DEFAULT_API_BASE;

  if (value.startsWith('/') && !value.startsWith('//')) {
    if (/[\\\u0000-\u001f\u007f\s]/.test(value)) {
      throw new Error('API 基地址包含非法字符');
    }
    if (value.includes('://')) {
      throw new Error('非法的相对 API 前缀');
    }
    return value.replace(/\/+$/, '') || '/';
  }

  if (value.startsWith('//') || /[\\\u0000-\u001f\u007f\s]/.test(value)) {
    throw new Error('非法的 API 基地址');
  }

  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(value)) {
    let url;
    try {
      url = new URL(value);
    } catch {
      throw new Error('API 基地址不是合法的 URL');
    }
    if (url.protocol !== 'http:' && url.protocol !== 'https:') {
      throw new Error('API 基地址仅允许 http/https 协议');
    }
    if (url.username || url.password) {
      throw new Error('API 基地址不得包含账号或密码');
    }
    const origin = pageOrigin ?? globalThis.window?.location?.origin ?? '';
    if (String(origin).startsWith('https://') && url.protocol !== 'https:') {
      throw new Error('HTTPS 页面不得调用明文 HTTP API');
    }
    url.search = '';
    url.hash = '';
    const pathname = url.pathname.replace(/\/+$/, '');
    return url.origin + pathname;
  }

  // 允许的相对前缀，例如 ./api/v1 或 api/v1（拒绝路径穿越与查询串注入）
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(value) || value.includes('..') || value.includes('?') || value.includes('#')) {
    throw new Error('非法的相对 API 前缀');
  }
  return value.replace(/\/+$/, '');
}

export function formatNodeAddress(ip, port = 443) {
  const host = String(ip ?? '');
  const p = Number(port ?? 443) || 443;
  if (host.includes(':') && !host.startsWith('[')) return `[${host}]:${p}`;
  return `${host}:${p}`;
}

export function nodeKey(nodeOrIp, port) {
  if (nodeOrIp && typeof nodeOrIp === 'object') {
    return `${nodeOrIp.ip}:${Number(nodeOrIp.port ?? 443)}`;
  }
  return `${nodeOrIp}:${Number(port ?? 443)}`;
}

export function isSameNode(a, b) {
  if (!a || !b) return false;
  return nodeKey(a) === nodeKey(b);
}

export function nodeResultPatch(result, fallbackNode = {}) {
  const patch = {
    latency_ms: result?.latency_ms ?? null,
    speed_mbps: result?.speed_mbps ?? null,
  };
  for (const k of ['region', 'entry_isp', 'exit_ip', 'exit_region', 'exit_isp', 'exit_asn']) {
    if (result && result[k] !== undefined && result[k] !== null && result[k] !== '') {
      patch[k] = result[k];
    } else {
      patch[k] = fallbackNode[k] ?? '';
    }
  }
  if (result?.measured_at) {
    patch.measured_at = result.measured_at;
  } else if (fallbackNode.measured_at !== undefined) {
    patch.measured_at = fallbackNode.measured_at;
  }
  return patch;
}

export function applyNodeUpdated(items, node) {
  const list = Array.isArray(items) ? items.slice() : [];
  if (!node || node.ip == null) return list;
  const key = nodeKey(node);
  const idx = list.findIndex((item) => nodeKey(item) === key);
  if (idx >= 0) list[idx] = { ...list[idx], ...node };
  else list.push({ ...node });
  return list;
}

export function sortAndFilterNodes(items, options = {}) {
  const { sortKey = 'speed', sortAsc = false, isp = '', search = '' } = options || {};
  const kw = String(search || '').trim().toLowerCase();
  let list = (Array.isArray(items) ? items : []).slice();
  if (isp) {
    list = list.filter((n) => String(n.entry_isp || '').includes(isp) || String(n.exit_isp || '').includes(isp));
  }
  if (kw) {
    list = list.filter((n) =>
      [n.ip, n.region, n.entry_isp, n.exit_ip, n.exit_region, n.exit_isp, n.exit_asn]
        .some((v) => String(v || '').toLowerCase().includes(kw)));
  }
  const dir = sortAsc ? 1 : -1;
  list.sort((a, b) => {
    if (sortKey === 'latency') {
      if (a.latency_ms == null && b.latency_ms == null) return String(a.ip).localeCompare(String(b.ip));
      if (a.latency_ms == null) return 1;
      if (b.latency_ms == null) return -1;
      const cmp = (Number(a.latency_ms) - Number(b.latency_ms)) * (sortAsc ? 1 : -1);
      if (cmp !== 0) return cmp;
      return String(a.ip).localeCompare(String(b.ip));
    }
    const av = a.speed_mbps == null ? -1 : Number(a.speed_mbps);
    const bv = b.speed_mbps == null ? -1 : Number(b.speed_mbps);
    const cmp = (av - bv) * dir;
    if (cmp !== 0) return cmp;
    return String(a.ip).localeCompare(String(b.ip));
  });
  return list;
}

export function normalizeLogLevel(level) {
  const upper = String(level ?? 'INFO').toUpperCase();
  return Object.prototype.hasOwnProperty.call(LOG_LEVELS, upper) ? upper : 'INFO';
}

export function normalizeLogLine(line) {
  return {
    timestamp: String(line?.timestamp ?? line?.ts ?? ''),
    level: normalizeLogLevel(line?.level),
    message: String(line?.message ?? line?.msg ?? ''),
  };
}

export function logDedupeKey(line) {
  const l = normalizeLogLine(line);
  return `${l.timestamp}\u0000${l.level}\u0000${l.message}`;
}

export function mergeLogEntries(existing, incoming, limit = 2000) {
  const max = Math.max(1, Number(limit) || 2000);
  const seen = new Set();
  const out = [];
  const sources = [Array.isArray(incoming) ? incoming : [], Array.isArray(existing) ? existing : []];
  for (const source of sources) {
    for (const raw of source) {
      const line = normalizeLogLine(raw);
      const key = logDedupeKey(line);
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(line);
    }
  }
  out.sort((a, b) => {
    const ta = Date.parse(a.timestamp);
    const tb = Date.parse(b.timestamp);
    if (Number.isNaN(ta) || Number.isNaN(tb)) return a.timestamp.localeCompare(b.timestamp);
    return ta - tb;
  });
  return out.length > max ? out.slice(out.length - max) : out;
}

export function filterLogs(lines, { level = '', q = '' } = {}) {
  const lv = String(level || '').trim().toUpperCase();
  const kw = String(q || '').trim().toLowerCase();
  return (Array.isArray(lines) ? lines : []).filter((line) => {
    const normalizedLevel = String(line?.level || '').toUpperCase();
    if (lv && normalizedLevel !== lv) return false;
    if (kw && !String(line?.message ?? '').toLowerCase().includes(kw)) return false;
    return true;
  });
}

export function backoffDelayMs(attempt, jitterRatio = 0.2, random = Math.random) {
  const idx = Math.max(0, Math.min(RECONNECT_BASES_MS.length - 1, Number(attempt) || 0));
  const base = RECONNECT_BASES_MS[idx];
  const r = Math.min(1, Math.max(0, Number(random()) || 0));
  return Math.round(base + base * jitterRatio * r);
}

export function sanitizeConfigPatch(patch = {}, { includeT5Auth = true } = {}) {
  const out = {};
  if (!patch || typeof patch !== 'object') return out;
  for (const key of Object.keys(patch)) {
    if (!CONFIG_FIELD_SET.has(key)) continue;
    const val = patch[key];
    if (val === undefined || val === null) continue;
    if (INTEGER_CONFIG_FIELDS.has(key)) {
      const num = Number(val);
      if (!Number.isFinite(num)) continue;
      out[key] = Math.trunc(num);
    } else if (BOOLEAN_CONFIG_FIELDS.has(key)) {
      out[key] = Boolean(val);
    } else {
      out[key] = String(val);
    }
  }
  if (includeT5Auth && Object.prototype.hasOwnProperty.call(patch, 't5_auth')) {
    if (patch.t5_auth === null) out.t5_auth = null;
    else if (typeof patch.t5_auth === 'string' && patch.t5_auth.length > 0) out.t5_auth = patch.t5_auth;
  }
  return out;
}

export function pickConfigViewFields(config = {}) {
  const out = {};
  for (const key of CONFIG_FIELDS) {
    if (config && Object.prototype.hasOwnProperty.call(config, key)) out[key] = config[key];
  }
  return out;
}

// 合并服务端配置快照：clean 字段更新，dirty 字段保留本地输入，重叠修改记入 conflicts。
export function mergeConfigSnapshot(prevConfig, nextConfig, dirtyMap = {}) {
  const prev = prevConfig || {};
  const next = nextConfig || {};
  const dirtyKeys = dirtyMap instanceof Set
    ? Array.from(dirtyMap)
    : Object.keys(dirtyMap || {});
  const dirty = new Set(dirtyKeys);
  const dirtyValues = {};
  for (const k of dirty) {
    if (!(dirtyMap instanceof Set)) dirtyValues[k] = dirtyMap[k];
  }

  const merged = { ...next };
  const conflicts = [];
  for (const key of CONFIG_FIELDS) {
    if (!dirty.has(key)) continue;
    const localValue = dirtyValues[key] !== undefined ? dirtyValues[key] : prev[key];
    merged[key] = localValue;
    const baseVal = prev?.[key];
    const remoteVal = next[key];
    if (remoteVal !== undefined && !valuesEqual(remoteVal, localValue) &&
        (baseVal === undefined || !valuesEqual(remoteVal, baseVal))) {
      conflicts.push(key);
    }
  }
  if (next.revision !== undefined) merged.revision = next.revision;
  if (next.configured_node !== undefined) merged.configured_node = next.configured_node;
  if (next.t5_auth_configured !== undefined) merged.t5_auth_configured = next.t5_auth_configured;
  return { config: merged, conflicts };
}

export function valuesEqual(a, b) {
  return a === b;
}

export function isValidSpeedUrl(url) {
  if (typeof url !== 'string') return false;
  const s = url;
  if (!s || (!s.startsWith('http://') && !s.startsWith('https://'))) return false;
  if (/[\s\u0000-\u001f\u007f]/.test(s)) return false;
  if ([...s].length > 2048) return false;
  try {
    const u = new URL(s);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return false;
    if (u.username || u.password || !u.hostname) return false;
    return true;
  } catch {
    return false;
  }
}

export function validatePassword(password) {
  if (typeof password !== 'string') return '请输入新密码';
  const charLen = [...password].length;
  if (charLen < 8 || charLen > 128) return '密码长度必须为 8–128 位';
  if (/^[0-9]+$/.test(password)) return '密码不能为纯数字';
  return null;
}

export function isBenchmarkRunning(state) {
  const run = state?.benchmark?.run;
  if (run && run.status === 'running') return true;
  return Boolean(state?.status?.active_benchmark_id);
}

export function safeHttpUrl(url, fallback = '') {
  try {
    const u = new URL(String(url || ''), 'https://github.com');
    if (u.protocol === 'https:' || u.protocol === 'http:') return u.href;
  } catch {
    // 忽略非法地址
  }
  return fallback;
}
