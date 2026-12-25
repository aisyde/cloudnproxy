// 唯一 SSE 出口：fetch + ReadableStream + TextDecoder，Bearer 走请求头。
import { backoffDelayMs } from './core.js';
import { getToken, clearToken, openEventStream } from './api.js';

export const KNOWN_EVENT_TYPES = new Set([
  'stats',
  'log',
  'benchmark-started',
  'benchmark-node-started',
  'benchmark-progress',
  'benchmark-done',
  'nodes-changed',
  'node-updated',
  'status-changed',
  'config-changed',
  'resync-required',
]);

export function isKnownEventType(type) {
  return KNOWN_EVENT_TYPES.has(type);
}

// 按 SSE 行规范解析：兼容 CRLF / CR / LF、跨 chunk 分割、多行 data 与注释 keepalive。
export function createSseParser(onFrame) {
  let buffer = '';
  let dataLines = [];

  const processLine = (rawLine) => {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line === '') {
      if (dataLines.length) {
        const raw = dataLines.join('\n');
        dataLines = [];
        try {
          const parsed = JSON.parse(raw);
          if (parsed && typeof parsed === 'object') onFrame(parsed, raw);
        } catch {
          // 非 JSON 帧忽略，不影响后续事件
        }
      }
      return;
    }
    if (line.startsWith(':')) return;
    const colon = line.indexOf(':');
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'data') dataLines.push(value);
  };

  return {
    feed(chunk) {
      if (!chunk) return;
      buffer += chunk;
      let idx;
      while ((idx = buffer.indexOf('\n')) !== -1) {
        const line = buffer.slice(0, idx);
        buffer = buffer.slice(idx + 1);
        processLine(line);
      }
      // 兼容仅使用 \r 的行分隔（保留末尾孤立 \r 等下一 chunk 判断是否为 \r\n）
      while (true) {
        const cr = buffer.indexOf('\r');
        if (cr === -1 || cr === buffer.length - 1) break;
        const line = buffer.slice(0, cr);
        buffer = buffer.slice(cr + 1);
        processLine(line);
      }
    },
    end() {
      if (buffer.length) {
        const last = buffer;
        buffer = '';
        processLine(last);
      }
      processLine('');
    },
  };
}

export function parseSseText(text) {
  const events = [];
  const parser = createSseParser((evt) => events.push(evt));
  parser.feed(text);
  parser.end();
  return events;
}

let activeInstance = null;

function defaultSleep(ms, signal) {
  return new Promise((resolve) => {
    if (signal?.aborted) { resolve(); return; }
    const timer = setTimeout(done, ms);
    const onAbort = () => done();
    function done() {
      clearTimeout(timer);
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

export class EventStreamManager {
  constructor(options = {}) {
    this.onEvent = options.onEvent || (() => {});
    this.onConnected = options.onConnected || null;
    this.onStatusChange = options.onStatusChange || (() => {});
    this.onUnauthorized = options.onUnauthorized || null;
    this.onPasswordChangeRequired = options.onPasswordChangeRequired || null;
    this.openStream = options.openStream || openEventStream;
    this.getToken = options.getToken || getToken;
    this.sleep = options.sleep || defaultSleep;
    this.random = options.random || Math.random;
    this.jitterRatio = options.jitterRatio ?? 0.2;
    this.maxAttempts = options.maxAttempts ?? Infinity;

    this.running = false;
    this.attempt = 0;
    this.attemptCtrl = null;
    this.reader = null;
    this.loopPromise = null;
    this.authNotified = false;
  }

  get isRunning() {
    return this.running;
  }

  start() {
    if (this.running) return this.loopPromise || Promise.resolve();
    if (activeInstance && activeInstance !== this) activeInstance.stop();
    activeInstance = this;
    this.running = true;
    this.authNotified = false;
    this.loopPromise = this.runLoop().finally(() => {
      this.running = false;
      if (activeInstance === this) activeInstance = null;
    });
    return this.loopPromise;
  }

  stop() {
    this.running = false;
    if (activeInstance === this) activeInstance = null;
    try { this.attemptCtrl?.abort(); } catch { /* 忽略 */ }
    const r = this.reader;
    this.reader = null;
    if (r) {
      try { const p = r.cancel(); if (p?.catch) p.catch(() => {}); } catch { /* 忽略 */ }
    }
  }

  setStatus(status, extra) {
    try { this.onStatusChange(status, extra); } catch { /* 忽略 */ }
  }

  async runLoop() {
    let attempts = 0;
    while (this.running) {
      this.setStatus('connecting', { attempt: attempts });
      this.attemptCtrl = new AbortController();
      try {
        const res = await this.openStream({ signal: this.attemptCtrl.signal });
        if (!this.running) {
          try { await res.body?.cancel?.(); } catch { /* 忽略 */ }
          break;
        }
        if (!res.body || typeof res.body.getReader !== 'function') {
          throw new Error('当前环境不支持流式读取');
        }
        attempts = 0;
        this.attempt = 0;
        this.setStatus('open');
        if (this.onConnected) await this.onConnected();
        if (!this.running) break;

        await this.consumeStream(res);
      } catch (err) {
        if (!this.running || this.attemptCtrl?.signal.aborted) break;
        if (this.handleAuthError(err)) break;
        this.setStatus('reconnecting', { error: err, delayMs: backoffDelayMs(attempts, this.jitterRatio, this.random) });
      }

      if (!this.running) break;
      const delayMs = backoffDelayMs(attempts, this.jitterRatio, this.random);
      attempts = Math.min(attempts + 1, this.maxAttempts);
      if (attempts > this.maxAttempts) { this.stop(); break; }
      await this.sleep(delayMs, this.attemptCtrl?.signal);
    }
    this.setStatus('closed');
  }

  handleAuthError(err) {
    if (!err) return false;
    if (err.status === 401 || err.code === 'unauthorized') {
      this.stop();
      clearToken();
      if (!this.authNotified) {
        this.authNotified = true;
        this.setStatus('unauthorized', { error: err });
        this.onUnauthorized?.(err);
      }
      return true;
    }
    if (err.status === 403 && err.code === 'password_change_required') {
      this.stop();
      if (!this.authNotified) {
        this.authNotified = true;
        this.setStatus('password-required', { error: err });
        this.onPasswordChangeRequired?.(err);
      }
      return true;
    }
    return false;
  }

  async consumeStream(res) {
    const reader = res.body.getReader();
    this.reader = reader;
    const decoder = new TextDecoder('utf-8');
    const parser = createSseParser((evt) => {
      if (!evt || typeof evt.type !== 'string' || !isKnownEventType(evt.type)) return;
      try { this.onEvent(evt); } catch { /* 单个事件异常不影响读取 */ }
    });

    try {
      while (this.running) {
        const { value, done } = await reader.read();
        if (done) break;
        if (value) parser.feed(decoder.decode(value, { stream: true }));
      }
      parser.feed(decoder.decode());
      parser.end();
    } catch (err) {
      if (this.handleAuthError(err)) return;
      if (!this.running) return;
      throw err;
    } finally {
      if (this.reader === reader) this.reader = null;
      try { reader.releaseLock?.(); } catch { /* 忽略 */ }
    }
  }
}

export const EventStream = EventStreamManager;
