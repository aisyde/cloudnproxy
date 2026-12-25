import test from 'node:test';
import assert from 'node:assert/strict';

import { parseBackendAddress, backendCandidates, connectToBackend, restoreConnectionForm, useSameOrigin } from '../js/connection.js';
import { getApiBase } from '../js/api.js';
import { API_BASE_STORAGE_KEY, BACKEND_TLS_STORAGE_KEY } from '../js/core.js';

function setup(t, protocol = 'http:') {
  const values = new Map();
  globalThis.localStorage = {
    getItem: (key) => values.get(key) || null,
    setItem: (key, value) => values.set(key, String(value)),
    removeItem: (key) => values.delete(key),
  };
  globalThis.window = {
    location: { protocol, origin: `${protocol}//127.0.0.1:10110` },
    __CLOUDNPROXY_CONFIG__: { api_base_url: '/api/v1' },
  };
  const originalFetch = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = originalFetch;
    delete globalThis.window;
    delete globalThis.localStorage;
  });
  return values;
}

function authResponse() {
  return new Response(JSON.stringify({ username: 'admin', version: '0.3.0', api_version: 'v1' }), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  });
}

test('后端地址接受 IP、域名、端口与方括号 IPv6，拒绝协议和路径', () => {
  assert.deepEqual(parseBackendAddress('127.0.0.1:10110'), { host: '127.0.0.1:10110', hostname: '127.0.0.1', port: 10110 });
  assert.deepEqual(parseBackendAddress('example.com'), { host: 'example.com', hostname: 'example.com', port: null });
  assert.equal(parseBackendAddress('[::1]:10110').host, '[::1]:10110');
  for (const bad of ['', 'http://example.com', 'example.com/api', 'user@example.com', '::1:10110', 'example.com:70000']) {
    assert.throws(() => parseBackendAddress(bad), undefined, bad);
  }
});

test('TLS 默认自适应，HTTPS 页面禁止 HTTP 回退', () => {
  assert.deepEqual(backendCandidates('example.com:10110', 'auto', 'http:'), [
    'https://example.com:10110/api/v1', 'http://example.com:10110/api/v1',
  ]);
  assert.deepEqual(backendCandidates('example.com', 'on', 'http:'), ['https://example.com/api/v1']);
  assert.deepEqual(backendCandidates('example.com', 'off', 'http:'), ['http://example.com/api/v1']);
  assert.deepEqual(backendCandidates('example.com', 'auto', 'https:'), ['https://example.com/api/v1']);
  assert.throws(() => backendCandidates('example.com', 'off', 'https:'), /HTTPS 页面/);
});

test('自适应 TLS 在网络失败后回退 HTTP，并持久化成功地址', async (t) => {
  const values = setup(t);
  const calls = [];
  globalThis.fetch = async (url) => {
    calls.push(String(url));
    if (String(url).startsWith('https:')) throw new TypeError('TLS unavailable');
    return authResponse();
  };
  const result = await connectToBackend('127.0.0.1:10110');
  assert.equal(result.apiBase, 'http://127.0.0.1:10110/api/v1');
  assert.deepEqual(calls, [
    'https://127.0.0.1:10110/api/v1/auth/state',
    'http://127.0.0.1:10110/api/v1/auth/state',
  ]);
  assert.equal(values.get(API_BASE_STORAGE_KEY), result.apiBase);
  assert.equal(values.get(BACKEND_TLS_STORAGE_KEY), 'auto');
  assert.equal(getApiBase(), result.apiBase);
  assert.equal(restoreConnectionForm().address, '127.0.0.1:10110');
  // 模拟刷新：runtime-config.js 恢复默认值，已成功保存的后端仍优先生效。
  globalThis.window.__CLOUDNPROXY_CONFIG__ = { api_base_url: '/api/v1' };
  assert.equal(getApiBase(), result.apiBase);
  useSameOrigin();
  assert.equal(getApiBase(), '/api/v1');
  assert.equal(values.has(API_BASE_STORAGE_KEY), false);
});

test('自适应连接的全部尝试共享不超过 1 秒的超时预算', async (t) => {
  setup(t);
  const aborts = [];
  globalThis.fetch = (url, init) => new Promise((resolve, reject) => {
    init.signal.addEventListener('abort', () => {
      aborts.push(String(url));
      reject(new DOMException('aborted', 'AbortError'));
    }, { once: true });
  });
  await assert.rejects(() => connectToBackend('example.com:10110', 'auto', { timeoutMs: 30 }));
  assert.equal(aborts.length, 2);
});

test('HTTPS 页面只发出 HTTPS 探测', async (t) => {
  setup(t, 'https:');
  const calls = [];
  globalThis.fetch = async (url) => { calls.push(String(url)); return authResponse(); };
  await connectToBackend('example.com:10110', 'auto');
  assert.deepEqual(calls, ['https://example.com:10110/api/v1/auth/state']);
});
