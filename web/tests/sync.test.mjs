import test from 'node:test';
import assert from 'node:assert/strict';

import { SyncController } from '../js/sync.js';
import { createAppState } from '../js/state.js';

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function baseConfig(overrides = {}) {
  return {
    listen_host: '127.0.0.1', listen_port: 10801, allow_lan: false, resolve_domain: 'example.com',
    auto_start: true, fake_host: 'h', t5_auth_configured: false, max_conns: 10, chain_enabled: false,
    chain_addr: '', egress_interface: '', connect_timeout_ms: 5000, tcp_nodelay: true, tunnel_pool: true,
    auto_reconnect: true, auto_switch: true, log_level: 'info', log_file: '',
    revision: 1, configured_node: '1.1.1.1:443',
    ...overrides,
  };
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

test('请求期间到达相关事件时丢弃过期快照并反复重取直到稳定', async (t) => {
  const state = createAppState();
  const pending = [];
  const fakeApi = {
    getConfig: () => { const d = deferred(); pending.push(d); return d.promise; },
  };
  const sync = new SyncController({ api: fakeApi, state, coalesceMs: 10000, autoBindRevision: false });
  t.after(() => sync.dispose());

  const firstFetch = sync.fetchStable('config');
  assert.equal(pending.length, 1);

  sync.handleEvent('config-changed', { revision: 2, changed_fields: ['listen_port'] });
  pending[0].resolve(baseConfig({ listen_port: 1111, revision: 1 }));
  await sleep(5);
  assert.equal(pending.length, 2, '序号变化后必须发起第二次请求');
  assert.equal(state.config, null, '第一次过期响应不得提交');

  // 第二次请求期间又来一次变更 -> 还要第三次
  sync.handleEvent('config-changed', { revision: 3, changed_fields: ['listen_port'] });
  pending[1].resolve(baseConfig({ listen_port: 2222, revision: 2 }));
  await sleep(5);
  assert.equal(pending.length, 3);
  assert.equal(state.config, null);

  pending[2].resolve(baseConfig({ listen_port: 3333, revision: 3 }));
  await firstFetch;
  assert.equal(state.config.listen_port, 3333);
  assert.equal(state.revision, 3);
});

test('config-changed 更新非 dirty 字段并保留 dirty；冲突字段被标记', async (t) => {
  const state = createAppState();
  const fakeApi = { getConfig: async () => baseConfig({ listen_port: 10802, max_conns: 50, revision: 5 }) };
  const sync = new SyncController({ api: fakeApi, state, coalesceMs: 10000, autoBindRevision: false });
  t.after(() => sync.dispose());

  state.applyConfigSnapshot(baseConfig());
  state.setDirtyField('listen_port', 9999);
  await sync.fetchStable('config');

  assert.equal(state.config.listen_port, 9999, 'dirty 端口不能被远端覆盖');
  assert.equal(state.config.max_conns, 50, 'clean 字段应更新');
  assert.ok(state.configConflicts.includes('listen_port'));
  assert.equal(state.revision, 5);
});

test('speed_url 与 speed_urls 的 config-changed 使 speed-urls 失效并拉取', async (t) => {
  const state = createAppState();
  let speedCalls = 0;
  const fakeApi = {
    getSpeedUrls: async () => { speedCalls += 1; return { current: 'https://a', items: ['https://a'], revision: 4 }; },
    getConfig: async () => baseConfig({ revision: 4 }),
  };
  const sync = new SyncController({ api: fakeApi, state, coalesceMs: 5, autoBindRevision: false });
  t.after(() => sync.dispose());

  sync.handleEvent('config-changed', { revision: 4, changed_fields: ['log_level'] });
  await sleep(25);
  assert.equal(speedCalls, 0);

  sync.handleEvent('config-changed', { revision: 4, changed_fields: ['speed_urls'] });
  await sleep(25);
  assert.equal(speedCalls, 1);
  assert.equal(state.speedUrls.current, 'https://a');

  sync.handleEvent('config-changed', { revision: 5, changed_fields: ['speed_url'] });
  await sleep(25);
  assert.equal(speedCalls, 2);
});

test('节点事件按 ip+port 精确合并并推进全局单调 revision', (t) => {
  const state = createAppState();
  const sync = new SyncController({ api: {}, state, coalesceMs: 10000, autoBindRevision: false });
  t.after(() => sync.dispose());

  state.nodes.items = [
    { ip: '1.1.1.1', port: 443, speed_mbps: 10 },
    { ip: '1.1.1.1', port: 8443, speed_mbps: 20 },
  ];
  sync.handleEvent('node-updated', { revision: 12, node: { ip: '1.1.1.1', port: 8443, speed_mbps: 88 } });
  assert.equal(state.nodes.items[0].speed_mbps, 10);
  assert.equal(state.nodes.items[1].speed_mbps, 88);
  assert.equal(state.revision, 12);

  sync.handleEvent('node-updated', { revision: 9, node: { ip: '1.1.1.1', port: 443, speed_mbps: 11 } });
  assert.equal(state.revision, 12, '低 revision 事件不得回退全局版本');
  assert.equal(state.nodes.items[0].speed_mbps, 11);

  sync.handleEvent('status-changed', { running: false, listen_addr: '127.0.0.1:10801', configured_node: '1.1.1.1:443', effective_node: null, chain_addr: '', tunnel_pool_size: 0, last_error: null });
  assert.equal(state.engine.running, false);
  assert.equal(state.engine.effective_node, null);

  assert.doesNotThrow(() => sync.handleEvent('tray-unknown-removed', {}));
});

test('日志快照与 SSE 追加按 key 去重合并，清空后旧快照不会复活', async (t) => {
  const state = createAppState();
  let logDeferred = deferred();
  let getCalls = 0;
  const fakeApi = {
    getLogs: () => { getCalls += 1; return logDeferred.promise; },
    clearLogs: async () => null,
  };
  const sync = new SyncController({ api: fakeApi, state, coalesceMs: 10, autoBindRevision: false });
  t.after(() => sync.dispose());

  const lineA = { timestamp: '2026-12-25T08:00:00Z', level: 'INFO', message: 'same' };
  const lineB = { timestamp: '2026-12-25T08:00:01Z', level: 'WARN', message: 'sse-only' };
  const p = sync.refreshLogs();
  sync.handleEvent('log', lineB);
  logDeferred.resolve({ items: [lineA] });
  await p;
  assert.equal(state.logs.length, 2);

  logDeferred = deferred();
  const staleSnap = logDeferred.promise;
  fakeApi.getLogs = () => staleSnap;
  const staleFetch = sync.refreshLogs();
  await sync.clearLogs();
  logDeferred.resolve({ items: [lineA] });
  await staleFetch;
  assert.equal(state.logs.length, 0, '清空后早于清空的快照不得恢复日志');
});

test('测速事件驱动 run 状态与 active 高亮；benchmark-done 保留终态与 error', async (t) => {
  const state = createAppState();
  const sync = new SyncController({ api: {}, state, coalesceMs: 10000, autoBindRevision: false });
  t.after(() => sync.dispose());

  const run = {
    run_id: 'r-1', kind: 'batch', status: 'running', total: 3, completed: 0, succeeded: 0, failed: 0,
    current_ip: '1.1.1.1', current_port: 443, only_missing: false, auto_pick: false, result: null,
    started_at: '2026-12-25T08:00:00Z', finished_at: null, error: null,
  };
  sync.handleEvent('benchmark-started', run);
  assert.equal(state.benchmark.run.status, 'running');
  assert.equal(state.benchmark.currentNodeKey, '1.1.1.1:443');

  sync.handleEvent('benchmark-node-started', { run_id: 'r-1', index: 1, total: 3, ip: '2.2.2.2', port: 443 });
  assert.equal(state.benchmark.currentNodeKey, '2.2.2.2:443');

  sync.handleEvent('benchmark-done', { ...run, status: 'failed', error: '结果保存失败', finished_at: '2026-12-25T08:00:10Z' });
  assert.equal(state.benchmark.run.status, 'failed');
  assert.equal(state.benchmark.run.error, '结果保存失败');
  assert.equal(state.benchmark.currentNodeKey, '');
});

test('全量对齐：任务无记录按 null 处理，接口快照全部写入状态', async () => {
  const state = createAppState();
  const fakeApi = {
    getStatus: async () => ({ version: '0.3.0', api_version: 'v1', engine: { running: true, configured_node: '1.1.1.1:443', effective_node: '1.1.1.1:443' }, stats: { up_bytes: 100, down_bytes: 200, conns: 2, sessions: 3 }, active_benchmark_id: null }),
    getConfig: async () => baseConfig(),
    getNodes: async () => ({ items: [{ ip: '1.1.1.1', port: 443 }], configured_node: '1.1.1.1:443', effective_node: '1.1.1.1:443', revision: 2 }),
    getSpeedUrls: async () => ({ current: 'https://a', items: ['https://a'], revision: 2 }),
    getLatestBenchmarkRun: async () => null,
    getLogs: async () => ({ items: [{ timestamp: '2026-12-25T08:00:00Z', level: 'INFO', message: 'boot' }] }),
  };
  const sync = new SyncController({ api: fakeApi, state, autoBindRevision: false });
  await sync.alignAll();
  assert.equal(state.engine.running, true);
  assert.equal(state.nodes.items.length, 1);
  assert.equal(state.speedUrls.current, 'https://a');
  assert.equal(state.benchmark.run, null);
  assert.equal(state.logs.length, 1);
  assert.equal(state.revision, 2);
  sync.dispose();
});
