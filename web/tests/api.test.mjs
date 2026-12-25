import test from 'node:test';
import assert from 'node:assert/strict';

import api, { getToken, clearToken, setToken, setAuthHandlers, openEventStream, ApiError } from '../js/api.js';
import { TOKEN_STORAGE_KEY } from '../js/core.js';

function makeStorage() {
  const map = new Map();
  return {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(String(k), String(v)),
    removeItem: (k) => map.delete(k),
    clear: () => map.clear(),
  };
}

function jsonResponse(body, status = 200, extraHeaders = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/problem+json; charset=utf-8', ...extraHeaders },
  });
}

function setupEnv(t, baseUrl = '/api/v1') {
  const store = makeStorage();
  globalThis.localStorage = store;
  globalThis.window = {
    location: { origin: 'http://127.0.0.1:10110', protocol: 'http:' },
    __CLOUDNPROXY_CONFIG__: { api_base_url: baseUrl },
  };
  const calls = [];
  const originalFetch = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = originalFetch;
    delete globalThis.window;
    delete globalThis.localStorage;
    setAuthHandlers({});
  });
  return {
    store,
    calls,
    useFetch(fn) {
      globalThis.fetch = async (url, init = {}) => {
        const entry = { url: String(url), init, body: init.body ? JSON.parse(init.body) : undefined };
        calls.push(entry);
        return fn(url, init, entry);
      };
    },
  };
}

test('api_base_url 完整前缀用于登录与业务请求，Bearer 来自 localStorage', async (t) => {
  const env = setupEnv(t, 'https://api.example.com/api/v1/');
  env.useFetch(async (url, init) => {
    if (String(url).endsWith('/auth/login')) {
      return jsonResponse({ token: 'tok-1', username: 'admin', must_change_password: false, expires_in: 3600 });
    }
    return jsonResponse({ running: false, configured_node: '1.2.3.4:443', effective_node: null });
  });

  const login = await api.login('admin', 'secret-pass');
  assert.equal(login.token, 'tok-1');
  assert.equal(env.store.getItem(TOKEN_STORAGE_KEY), 'tok-1');
  assert.equal(env.calls[0].url, 'https://api.example.com/api/v1/auth/login');
  assert.equal(env.calls[0].init.headers.Authorization, undefined);
  assert.deepEqual(env.calls[0].body, { username: 'admin', password: 'secret-pass' });

  await api.getStatus();
  assert.equal(env.calls[1].url, 'https://api.example.com/api/v1/status');
  assert.equal(env.calls[1].init.headers.Authorization, 'Bearer tok-1');

  await api.changePassword('newPassw0rd!');
  assert.equal(env.calls[2].init.method, 'PUT');
  assert.deepEqual(env.calls[2].body, { new_password: 'newPassw0rd!' });
});

test('401 清理 token 并进入登录回调；登录端点 401 不触发全局跳转', async (t) => {
  const env = setupEnv(t);
  setToken('expired');
  let unauthCount = 0;
  setAuthHandlers({ onUnauthorized: () => { unauthCount += 1; } });
  env.useFetch(async () => jsonResponse({ code: 'unauthorized', title: '未认证', detail: '令牌已过期', status: 401 }, 401));

  await assert.rejects(() => api.getStatus(), (err) => {
    assert.ok(err instanceof ApiError);
    assert.equal(err.status, 401);
    assert.equal(err.code, 'unauthorized');
    return true;
  });
  assert.equal(getToken(), '');
  assert.equal(unauthCount, 1);

  env.useFetch(async () => jsonResponse({ code: 'invalid_credentials', title: '错误', detail: '密码错误', status: 401 }, 401));
  await assert.rejects(() => api.login('admin', 'wrong'), (err) => err.code === 'invalid_credentials');
  assert.equal(unauthCount, 1);
});

test('403 仅 password_change_required 进入改密，其他 403 不误判', async (t) => {
  const env = setupEnv(t);
  setToken('pending');
  let pwdCount = 0;
  setAuthHandlers({ onPasswordChangeRequired: () => { pwdCount += 1; } });
  env.useFetch(async () => jsonResponse({ code: 'forbidden', detail: '禁止访问', status: 403 }, 403));
  await assert.rejects(() => api.getNodes(), (err) => err.status === 403);
  assert.equal(pwdCount, 0);

  env.useFetch(async () => jsonResponse({ code: 'password_change_required', detail: '请改密', status: 403 }, 403));
  await assert.rejects(() => api.getConfig(), (err) => err.code === 'password_change_required');
  assert.equal(pwdCount, 1);
});

test('204、非 JSON 回退与 409 稳定 code', async (t) => {
  const env = setupEnv(t);
  setToken('tok');
  env.useFetch(async (url) => {
    if (String(url).endsWith('/logs') ) return new Response(null, { status: 204 });
    return new Response('Bad Gateway upstream exploded', { status: 502, statusText: 'Bad Gateway' });
  });
  assert.equal(await api.clearLogs(), null);
  assert.equal(env.calls[0].init.method, 'DELETE');

  await assert.rejects(() => api.checkUpdate(), (err) => err.status === 502 && err.code === 'upstream_failed' && err.message.includes('Bad Gateway'));

  env.useFetch(async () => jsonResponse({ code: 'config_conflict', detail: '版本不一致', status: 409 }, 409));
  await assert.rejects(() => api.patchConfig(3, { listen_port: 1080 }), (err) => err.code === 'config_conflict' && err.status === 409);

  env.useFetch(async () => jsonResponse({ code: 'benchmark_running', detail: '测速中', status: 409 }, 409));
  await assert.rejects(() => api.setCurrentNode('1.1.1.1', 443), (err) => err.code === 'benchmark_running');
});

test('全部 v1 端点路径、方法、请求体与编码符合契约', async (t) => {
  const env = setupEnv(t);
  setToken('tok');
  env.useFetch(async (url, init) => {
    if (init.method === 'DELETE' && String(url).includes('speed-urls')) {
      return jsonResponse({ current: 'https://a', items: ['https://a'], revision: 9 });
    }
    if (init.method === 'PUT' || init.method === 'PATCH' || init.method === 'POST') {
      return jsonResponse({ current: 'https://a', items: ['https://a'], revision: 9 });
    }
    return jsonResponse({ items: [] });
  });

  await api.patchConfig(7, { listen_port: 1080, speed_url: 'x', speed_urls: ['y'], nodes: [1], t5_auth: 'abc' });
  assert.equal(env.calls[0].url, '/api/v1/config');
  assert.equal(env.calls[0].init.method, 'PATCH');
  assert.deepEqual(env.calls[0].body, { base_revision: 7, config: { listen_port: 1080, t5_auth: 'abc' } });

  await api.putConfig(8, { listen_host: '127.0.0.1', speed_urls: ['bad'] });
  assert.equal(env.calls[1].init.method, 'PUT');
  assert.deepEqual(env.calls[1].body, { base_revision: 8, config: { listen_host: '127.0.0.1' } });

  await api.resolveNodes('');
  assert.deepEqual(env.calls[2].body, {});
  await api.resolveNodes('cloudnproxy.baidu.com');
  assert.deepEqual(env.calls[3].body, { domain: 'cloudnproxy.baidu.com' });

  await api.createBenchmarkRun(false, false);
  assert.deepEqual(env.calls[4].body, { only_missing: false, auto_pick: false });
  // 模拟把点击事件误传进来的场景，也不能把 Event 对象当 true
  await api.createBenchmarkRun({ type: 'click' }, undefined);
  assert.deepEqual(env.calls[5].body, { only_missing: false, auto_pick: false });
  await api.createBenchmarkRun(true, true);
  assert.deepEqual(env.calls[6].body, { only_missing: true, auto_pick: true });

  await api.setCurrentSpeedUrl('https://speed.example.com/10m');
  assert.equal(env.calls[7].url, '/api/v1/speed-urls/current');
  assert.equal(env.calls[7].init.method, 'PUT');
  assert.deepEqual(env.calls[7].body, { url: 'https://speed.example.com/10m' });

  const delUrl = 'https://speed.example.com/a b?q=1&x=2';
  await api.deleteSpeedUrl(delUrl);
  assert.equal(env.calls[8].url, `/api/v1/speed-urls?url=${encodeURIComponent(delUrl)}`);
  assert.equal(env.calls[8].init.method, 'DELETE');

  await api.resetSystem();
  assert.equal(env.calls[9].url, '/api/v1/system/reset');
  assert.deepEqual(env.calls[9].body, { confirmation: 'RESET' });

  await api.getLogs({ limit: 200, level: 'INFO', q: 'hello world' });
  assert.equal(env.calls[10].url, '/api/v1/logs?limit=200&level=INFO&q=hello%20world');
});

test('benchmark 404 归一为 null；openEventStream 不在 URL 携带 token', async (t) => {
  const env = setupEnv(t);
  setToken('jwt-secret-token');
  env.useFetch(async () => jsonResponse({ code: 'benchmark_not_found', detail: '无记录', status: 404 }, 404));
  assert.equal(await api.getLatestBenchmarkRun(), null);
  assert.equal(await api.getBenchmarkRun('abc'), null);

  let streamUrl = '';
  globalThis.fetch = async (url, init) => {
    streamUrl = String(url);
    assert.equal(init.headers.Authorization, 'Bearer jwt-secret-token');
    assert.equal(init.headers.Accept, 'text/event-stream');
    return new Response('data: {"type":"stats","payload":{}}\n\n', {
      status: 200,
      headers: { 'content-type': 'text/event-stream' },
    });
  };
  const res = await openEventStream({ signal: new AbortController().signal });
  assert.ok(res.ok);
  assert.ok(!streamUrl.includes('jwt-secret-token'));
  assert.equal(streamUrl, '/api/v1/events');
});

test('请求超时转换为 code=request_timeout', async (t) => {
  const env = setupEnv(t);
  setToken('tok');
  globalThis.fetch = (url, init) => new Promise((resolve, reject) => {
    init.signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')), { once: true });
  });
  await assert.rejects(() => api.request('/status', { timeoutMs: 20 }), (err) => err.code === 'request_timeout');
});
