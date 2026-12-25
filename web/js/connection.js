// 后端地址解析、TLS 候选生成与限时探测；不依赖 DOM。
import {
  API_BASE_STORAGE_KEY, BACKEND_ADDRESS_STORAGE_KEY, BACKEND_TLS_STORAGE_KEY,
  CONNECTION_PROBE_TIMEOUT_MS, DEFAULT_API_BASE,
} from './core.js';
import { request, setApiBase } from './api.js';

export const TLS_MODES = Object.freeze(['auto', 'on', 'off']);

function storage() {
  try { return globalThis.localStorage || globalThis.window?.localStorage || null; } catch { return null; }
}

export function parseBackendAddress(raw) {
  const value = String(raw ?? '').trim();
  if (!value) throw new Error('请输入 t5d 的 IP 或域名');
  if (value.length > 253 || /[\s\u0000-\u001f\u007f]/.test(value)) {
    throw new Error('后端地址包含空白或非法字符');
  }
  if (value.includes('://') || /[/?#@]/.test(value)) {
    throw new Error('只填写 ip:port、domain:port 或 domain，不要填写协议和路径');
  }
  if (value.includes(':') && !value.startsWith('[') && value.split(':').length > 2) {
    throw new Error('IPv6 地址请使用 [地址]:端口 格式');
  }

  let url;
  try { url = new URL(`http://${value}`); } catch { throw new Error('后端 IP、域名或端口不合法'); }
  if (!url.hostname || url.username || url.password || url.pathname !== '/' || url.search || url.hash) {
    throw new Error('后端 IP、域名或端口不合法');
  }
  if (url.port && (Number(url.port) < 1 || Number(url.port) > 65535)) {
    throw new Error('端口必须在 1–65535 之间');
  }
  return { host: url.host, hostname: url.hostname, port: url.port ? Number(url.port) : null };
}

export function backendCandidates(rawAddress, tlsMode = 'auto', pageProtocol) {
  if (!TLS_MODES.includes(tlsMode)) throw new Error('TLS 模式必须是 auto、on 或 off');
  const protocol = pageProtocol ?? globalThis.window?.location?.protocol ?? 'http:';
  const { host, port } = parseBackendAddress(rawAddress);
  const securePage = protocol === 'https:';
  if (securePage && tlsMode === 'off') throw new Error('HTTPS 页面不能连接明文 HTTP 后端');

  const schemes = tlsMode === 'on' ? ['https:']
    : tlsMode === 'off' ? ['http:']
      : securePage ? ['https:'] : ['https:', 'http:'];
  return schemes.map((scheme) => {
    const defaultPort = scheme === 'https:' ? 443 : 80;
    const authority = port === null || port === defaultPort ? host : `${host.replace(/:\d+$/, '')}:${port}`;
    return `${scheme}//${authority}/api/v1`;
  });
}

export function validateAuthState(value) {
  if (!value || typeof value !== 'object' || value.api_version !== 'v1' || typeof value.username !== 'string') {
    throw new Error('该地址未返回兼容的 CloudNProxy v1 认证状态');
  }
  return value;
}

export async function connectToBackend(rawAddress, tlsMode = 'auto', options = {}) {
  const timeoutMs = Math.min(CONNECTION_PROBE_TIMEOUT_MS, Math.max(1, Number(options.timeoutMs) || CONNECTION_PROBE_TIMEOUT_MS));
  const candidates = backendCandidates(rawAddress, tlsMode, options.pageProtocol);
  const deadline = Date.now() + timeoutMs;
  let lastError;

  for (let i = 0; i < candidates.length; i += 1) {
    const remaining = deadline - Date.now();
    if (remaining <= 0) break;
    // 自适应模式为 HTTP 回退保留时间，避免一次 TLS 黑洞耗尽整个预算。
    const attemptTimeout = Math.max(1, Math.ceil(remaining / (candidates.length - i)));
    try {
      const authState = await request('/auth/state', {
        auth: false,
        baseUrl: candidates[i],
        timeoutMs: attemptTimeout,
        allowAuthPrompt: false,
      });
      validateAuthState(authState);
      const apiBase = setApiBase(candidates[i]);
      const s = storage();
      s?.setItem(BACKEND_ADDRESS_STORAGE_KEY, String(rawAddress).trim());
      s?.setItem(BACKEND_TLS_STORAGE_KEY, tlsMode);
      return { apiBase, authState };
    } catch (err) {
      lastError = err;
      // 服务器已明确响应时不再更换协议；仅在 TLS/网络/超时失败时尝试 HTTP。
      if (err?.status) break;
    }
  }
  throw lastError || new Error('连接检查超过 1 秒，未找到可用后端');
}

export function restoreConnectionForm() {
  const s = storage();
  const tls = s?.getItem(BACKEND_TLS_STORAGE_KEY) || 'auto';
  return {
    address: s?.getItem(BACKEND_ADDRESS_STORAGE_KEY) || '',
    tlsMode: TLS_MODES.includes(tls) ? tls : 'auto',
  };
}

export function useSameOrigin() {
  const s = storage();
  s?.removeItem(BACKEND_ADDRESS_STORAGE_KEY);
  s?.removeItem(BACKEND_TLS_STORAGE_KEY);
  s?.removeItem(API_BASE_STORAGE_KEY);
  return setApiBase(DEFAULT_API_BASE, { persist: false });
}
