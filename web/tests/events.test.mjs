import test from 'node:test';
import assert from 'node:assert/strict';

import { createSseParser, parseSseText, EventStreamManager } from '../js/events.js';

const tick = (ms = 10) => new Promise((r) => setTimeout(r, ms));

function sseStreamResponse(chunks) {
  const enc = new TextEncoder();
  const body = new ReadableStream({
    start(controller) {
      for (const c of chunks) controller.enqueue(enc.encode(c));
      controller.close();
    },
  });
  return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
}

test('SSE 解析器兼容 CRLF/LF、跨 chunk 边界、多行 data 与 keepalive 注释', () => {
  const received = [];
  const parser = createSseParser((evt) => received.push(evt));
  const full = ': keepalive\r\n\r\ndata: {"type":"stats",\r\ndata: "payload":{"x":1}}\r\n\r\n' +
    'data: {"type":"log","payload":{"level":"info","message":"多行\\n内容"}}\r\n\r\n' +
    ': another comment\n\ndata: {bad json}\n\n';
  for (let i = 0; i < full.length; i += 3) parser.feed(full.slice(i, i + 3));
  parser.end();

  assert.equal(received.length, 2);
  assert.equal(received[0].type, 'stats');
  assert.equal(received[0].payload.x, 1);
  assert.equal(received[1].type, 'log');
  assert.equal(received[1].payload.message, '多行\n内容');
});

test('parseSseText 解析多事件并忽略非业务注释帧', () => {
  const events = parseSseText('data: {"type":"a","payload":1}\n\n: keepalive\n\ndata: {"type":"b","payload":{"y":2}}\n\n');
  assert.equal(events.length, 2);
  assert.equal(events[1].payload.y, 2);
});

test('SSE 管理器：每实例最多一条连接，新连接启动会停止旧管理器', async () => {
  const signals = [];
  const openStream = ({ signal }) => {
    signals.push(signal);
    const stream = new ReadableStream({ start() {} });
    return Promise.resolve(new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } }));
  };
  const first = new EventStreamManager({ openStream, onConnected: async () => {}, sleep: async () => {} });
  const second = new EventStreamManager({ openStream, onConnected: async () => {}, sleep: async () => {} });
  const p1 = first.start();
  await tick();
  assert.equal(first.isRunning, true);
  const p2 = second.start();
  await tick();
  assert.equal(first.isRunning, false);
  assert.equal(signals[0].aborted, true);
  assert.equal(second.isRunning, true);
  second.stop();
  assert.equal(signals[1].aborted, true);
  await Promise.all([p1, p2]);
});

test('stop() 通过 AbortController 与 reader.cancel 真正中断挂起的读取', async () => {
  let abortedSignal = false;
  let cancelled = false;
  const stream = new ReadableStream({
    pull() { return new Promise(() => {}); },
    cancel() { cancelled = true; },
  });
  const openStream = ({ signal }) => {
    signal.addEventListener('abort', () => { abortedSignal = true; }, { once: true });
    return Promise.resolve(new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } }));
  };
  const mgr = new EventStreamManager({ openStream });
  const done = mgr.start();
  await tick();
  mgr.stop();
  await Promise.race([done, tick(200).then(() => { throw new Error('stop 未能中断 SSE 循环'); })]);
  assert.equal(abortedSignal, true);
  assert.equal(cancelled, true);
});

test('重连后触发 onConnected 全量对齐，忽略未知事件并采用退避', async () => {
  let openCalls = 0;
  const sleeps = [];
  const seen = [];
  let connectedCount = 0;
  const openStream = async () => {
    openCalls += 1;
    if (openCalls === 1) throw new Error('network down');
    if (openCalls >= 3) {
      mgr.stop();
      return sseStreamResponse([]);
    }
    return sseStreamResponse([
      'data: {"type":"stats","payload":{"up_bytes_per_second":1}}\n\n',
      'data: {"type":"unknown-future","payload":{}}\n\n',
    ]);
  };
  const mgr = new EventStreamManager({
    openStream,
    onConnected: async () => { connectedCount += 1; },
    onEvent: (evt) => seen.push(evt.type),
    sleep: async (ms) => { sleeps.push(ms); },
    random: () => 0,
  });
  await mgr.start();
  assert.equal(connectedCount, 1);
  assert.deepEqual(seen, ['stats']);
  assert.ok(sleeps[0] >= 1000);
});

test('SSE 401 停止循环并清理令牌，403 password_change_required 进入改密', async () => {
  const store = new Map([['cnp.token', 'expired-jwt']]);
  globalThis.localStorage = { getItem: (k) => store.get(k) || null, removeItem: (k) => store.delete(k), setItem: (k, v) => store.set(k, v) };
  try {
    let unauth = 0;
    const m401 = new EventStreamManager({
      openStream: async () => { const e = new Error('unauth'); e.status = 401; e.code = 'unauthorized'; throw e; },
      onUnauthorized: () => { unauth += 1; },
    });
    await m401.start();
    assert.equal(unauth, 1);
    assert.equal(store.has('cnp.token'), false);
    assert.equal(m401.isRunning, false);

    store.set('cnp.token', 'pending-jwt');
    let pwd = 0;
    const m403 = new EventStreamManager({
      openStream: async () => { const e = new Error('pwd'); e.status = 403; e.code = 'password_change_required'; throw e; },
      onPasswordChangeRequired: () => { pwd += 1; },
    });
    await m403.start();
    assert.equal(pwd, 1);
    assert.equal(store.get('cnp.token'), 'pending-jwt');
  } finally {
    delete globalThis.localStorage;
  }
});
