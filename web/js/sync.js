// 快照对齐与失效资源刷新：按资源变更序号丢弃过期响应并反复重取直至稳定。
import { api as defaultApi, onApiResponse } from './api.js';
import { state as defaultState } from './state.js';
import { mergeLogEntries, applyNodeUpdated, nodeKey, nodeResultPatch } from './core.js';

const TRACKED_RESOURCES = ['status', 'config', 'nodes', 'speedUrls', 'benchmark'];

export function bindGlobalRevisionTracking(apiModule = defaultApi, stateObj = defaultState) {
  return onApiResponse((data) => {
    if (!data || typeof data !== 'object') return;
    if (data.revision !== undefined) stateObj.advanceRevision(data.revision);
    if (data.nodes?.revision !== undefined) stateObj.advanceRevision(data.nodes.revision);
    if (data.config?.revision !== undefined) stateObj.advanceRevision(data.config.revision);
  });
}

let globalRevisionBound = false;
function ensureGlobalRevisionTracking() {
  if (!globalRevisionBound) {
    globalRevisionBound = true;
    bindGlobalRevisionTracking(defaultApi, defaultState);
  }
}

export class SyncController {
  constructor(options = {}) {
    this.api = options.api || defaultApi;
    this.state = options.state || defaultState;
    this.maxStableAttempts = options.maxStableAttempts ?? 50;
    this.coalesceMs = options.coalesceMs ?? 60;
    this.setTimer = options.setTimer || ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = options.clearTimer || ((id) => clearTimeout(id));

    this.seq = { status: 0, config: 0, nodes: 0, speedUrls: 0, benchmark: 0 };
    this.dirty = { status: true, config: true, nodes: true, speedUrls: true, benchmark: true };
    this.inFlight = {};
    this.timers = new Map();
    this.epoch = 1;
    this.logEpoch = 1;
    this.disposed = false;
    this.lastErrors = {};

    if (options.autoBindRevision !== false) ensureGlobalRevisionTracking();

    this.descriptors = {
      status: {
        fetch: () => this.api.getStatus(),
        commit: (v) => this.state.applyStatus(v),
      },
      config: {
        fetch: () => this.api.getConfig(),
        commit: (v) => this.state.applyConfigSnapshot(v),
      },
      nodes: {
        fetch: () => this.api.getNodes(),
        commit: (v) => this.state.applyNodeList(v),
      },
      speedUrls: {
        fetch: () => this.api.getSpeedUrls(),
        commit: (v) => this.state.applySpeedUrlList(v),
      },
      benchmark: {
        fetch: () => this.api.getLatestBenchmarkRun(),
        commit: (v) => {
          this.state.applyBenchmarkRun(v);
          if (v && v.status === 'running' && this.state.status) {
            this.state.status = { ...this.state.status, active_benchmark_id: v.run_id };
          }
        },
      },
    };
  }

  bumpSeq(name) {
    if (name in this.seq) this.seq[name] += 1;
  }

  invalidate(name) {
    if (!(name in this.seq)) return;
    this.bumpSeq(name);
    this.dirty[name] = true;
    this.scheduleRefresh([name]);
  }

  scheduleRefresh(names) {
    for (const name of Array.isArray(names) ? names : [names]) {
      if (!(name in this.seq) || this.disposed) continue;
      if (this.timers.has(name)) continue;
      const timer = this.setTimer(() => {
        this.timers.delete(name);
        if (this.disposed) return;
        this.fetchStable(name).catch(() => {});
      }, this.coalesceMs);
      this.timers.set(name, timer);
    }
  }

  cancelScheduled() {
    for (const id of this.timers.values()) this.clearTimer(id);
    this.timers.clear();
  }

  // 拉取单个资源：请求期间若收到相关事件导致序号变化，丢弃响应并重新拉取直到稳定。
  fetchStable(name) {
    if (!this.descriptors[name] || this.disposed) return Promise.resolve(null);
    if (this.inFlight[name]) return this.inFlight[name];
    const epochAtStart = this.epoch;

    const promise = (async () => {
      for (let attempt = 0; attempt < this.maxStableAttempts; attempt++) {
        if (this.disposed || epochAtStart !== this.epoch) return null;
        const startSeq = this.seq[name];
        this.dirty[name] = false;
        let data;
        try {
          data = await this.descriptors[name].fetch();
        } catch (err) {
          this.lastErrors[name] = err;
          this.dirty[name] = true;
          this.state.emit(name);
          // 认证类错误已由 api.js 统一跳转处理，停止本轮重取避免忙循环
          if (err?.status === 401 || (err?.status === 403 && err?.code === 'password_change_required')) return null;
          return null;
        }
        if (this.disposed || epochAtStart !== this.epoch) return null;
        if (this.seq[name] !== startSeq) continue; // 请求期间发生了相关变更，丢弃重取
        this.descriptors[name].commit(data);
        this.lastErrors[name] = null;
        this.state.emit(name);
        return data;
      }
      this.dirty[name] = true;
      this.scheduleRefresh([name]);
      return null;
    })().finally(() => {
      if (this.inFlight[name] === promise) delete this.inFlight[name];
    });

    this.inFlight[name] = promise;
    return promise;
  }

  async refreshLogs() {
    if (this.disposed) return null;
    const epochAtStart = this.epoch;
    const logEpochAtStart = this.logEpoch;
    try {
      const res = await this.api.getLogs({ limit: 200 });
      if (this.disposed || epochAtStart !== this.epoch || logEpochAtStart !== this.logEpoch) return null;
      // 快照与请求期间追加的 SSE 日志合并去重，避免覆盖实时到达的日志
      this.state.logs = mergeLogEntries(this.state.logs, res?.items || [], 2000);
      this.state.emit('logs');
      return this.state.logs;
    } catch (err) {
      this.lastErrors.logs = err;
      return null;
    }
  }

  async clearLogs() {
    this.logEpoch += 1; // 仅使进行中的日志快照失效，不影响其他资源对齐
    const clearEpoch = this.logEpoch;
    this.state.logs = [];
    this.state.emit('logs');
    await this.api.clearLogs();
    if (this.logEpoch === clearEpoch) {
      this.state.logs = [];
      this.state.emit('logs');
    }
  }

  acceptNodeSelection(sel) {
    if (!sel || typeof sel !== 'object') return;
    this.bumpSeq('nodes');
    this.bumpSeq('config');
    this.state.advanceRevision(sel.revision);
    this.state.nodes = {
      ...this.state.nodes,
      configured_node: sel.configured_node ?? this.state.nodes.configured_node,
      effective_node: sel.effective_node ?? null,
    };
    if (this.state.config) {
      this.state.config = {
        ...this.state.config,
        configured_node: sel.configured_node ?? this.state.config.configured_node,
        revision: Math.max(this.state.config.revision || 0, sel.revision || 0),
      };
    }
    if (sel.engine) this.state.applyEngineStatus(sel.engine);
    this.state.emit('nodes');
    this.state.emit('status');
  }

  // 每次连接或重连后执行的全量快照对齐；任务 404 已由 api 层归一为 null。
  async alignAll() {
    this.cancelScheduled();
    for (const name of TRACKED_RESOURCES) this.dirty[name] = true;
    await Promise.all([
      ...TRACKED_RESOURCES.map((name) => this.fetchStable(name)),
      this.refreshLogs(),
    ]);
    this.state.emit('aligned');
  }

  // 用户直接操作接口返回的最新快照：推进序号使在途旧快照失效并立即应用。
  acceptConfig(cfg) {
    this.bumpSeq('config');
    this.state.applyConfigSnapshot(cfg);
    this.state.emit('config');
  }

  acceptNodes(nodeList) {
    this.bumpSeq('nodes');
    this.state.applyNodeList(nodeList);
    this.state.emit('nodes');
  }

  acceptSpeedUrls(list) {
    this.bumpSeq('speedUrls');
    this.state.applySpeedUrlList(list);
    this.state.emit('speedUrls');
  }

  acceptBenchmark(run) {
    this.bumpSeq('benchmark');
    this.state.applyBenchmarkRun(run);
    this.state.emit('benchmark');
  }

  acceptEngine(engine) {
    this.bumpSeq('status');
    this.state.applyEngineStatus(engine);
    this.state.emit('status');
  }

  handleEvent(eventOrType, maybePayload) {
    const evt = typeof eventOrType === 'string'
      ? { type: eventOrType, payload: maybePayload }
      : eventOrType;
    if (!evt || typeof evt.type !== 'string') return;
    const p = evt.payload;

    switch (evt.type) {
      case 'stats':
        this.state.applyStatsTick(p);
        this.state.emit('stats');
        break;

      case 'log':
        if (p) {
          this.state.logs = mergeLogEntries(this.state.logs, [p], 2000);
          this.state.emit('logs');
        }
        break;

      case 'benchmark-started':
        this.bumpSeq('benchmark');
        if (p) {
          this.state.applyBenchmarkRun(p);
          if (this.state.status) this.state.status = { ...this.state.status, active_benchmark_id: p.run_id || this.state.status.active_benchmark_id };
        }
        this.scheduleRefresh(['benchmark']);
        this.state.emit('benchmark');
        break;

      case 'benchmark-node-started':
        this.bumpSeq('benchmark');
        if (p && p.ip != null) {
          const prevRun = this.state.benchmark.run;
          const run = {
            ...(prevRun || {}),
            run_id: p.run_id ?? prevRun?.run_id,
            kind: prevRun?.kind || 'batch',
            status: 'running',
            total: p.total ?? prevRun?.total ?? 0,
            current_ip: p.ip,
            current_port: p.port ?? 443,
          };
          this.state.benchmark.run = run;
          this.state.benchmark.currentNodeKey = nodeKey(p.ip, p.port ?? 443);
        }
        this.state.emit('benchmark');
        break;

      case 'benchmark-progress':
        this.bumpSeq('benchmark');
        this.bumpSeq('nodes');
        this.state.advanceRevision(p?.revision);
        if (p && p.ip != null) {
          this.state.benchmark.currentNodeKey = nodeKey(p.ip, p.port ?? 443);
          if (p.result) {
            const list = this.state.nodes.items;
            const key = nodeKey(p.ip, p.port ?? 443);
            const found = list.find((n) => nodeKey(n) === key);
            if (found) {
              const merged = { ...found, ...nodeResultPatch(p.result, found) };
              if (!found.measured_at || p.result.status !== 'failed') {
                merged.measured_at = new Date().toISOString();
              }
              this.state.nodes.items = applyNodeUpdated(list, merged);
            }
          }
        }
        this.scheduleRefresh(['benchmark', 'nodes']);
        this.state.emit('benchmark');
        break;

      case 'benchmark-done':
        this.bumpSeq('benchmark');
        this.bumpSeq('nodes');
        this.bumpSeq('status');
        this.state.applyBenchmarkRun(p || null);
        this.state.benchmark.currentNodeKey = '';
        if (this.state.status) this.state.status = { ...this.state.status, active_benchmark_id: null };
        this.scheduleRefresh(['benchmark', 'nodes', 'status']);
        this.state.emit('benchmark');
        break;

      case 'nodes-changed':
        this.bumpSeq('nodes');
        this.state.advanceRevision(p?.revision);
        if (p && Array.isArray(p.items)) {
          this.state.nodes = { ...this.state.nodes, items: p.items.slice(), revision: p.revision ?? this.state.nodes.revision };
        }
        this.scheduleRefresh(['nodes']);
        this.state.emit('nodes');
        break;

      case 'node-updated':
        this.bumpSeq('nodes');
        this.state.advanceRevision(p?.revision);
        if (p?.node) {
          this.state.nodes = { ...this.state.nodes, items: applyNodeUpdated(this.state.nodes.items, p.node) };
        }
        this.state.emit('nodes');
        break;

      case 'status-changed':
        this.bumpSeq('status');
        this.state.applyEngineStatus(p);
        this.scheduleRefresh(['status']);
        this.state.emit('status');
        break;

      case 'config-changed': {
        this.bumpSeq('config');
        this.state.advanceRevision(p?.revision);
        const fields = Array.isArray(p?.changed_fields) ? p.changed_fields : [];
        // 重叠与否由随后的 config 快照对比真实服务端值后判定，避免本端保存回声造成误报冲突
        if (fields.includes('speed_url') || fields.includes('speed_urls')) {
          this.bumpSeq('speedUrls');
          this.dirty.speedUrls = true;
          this.scheduleRefresh(['speedUrls']);
        }
        this.scheduleRefresh(['config']);
        this.state.emit('config');
        break;
      }

      case 'resync-required':
        this.alignAll().catch(() => {});
        break;

      default:
        // 未知事件忽略
        break;
    }
  }

  resetSession() {
    this.epoch += 1;
    this.logEpoch += 1;
    this.cancelScheduled();
    for (const k of TRACKED_RESOURCES) {
      this.seq[k] = 0;
      this.dirty[k] = true;
      this.lastErrors[k] = null;
    }
  }

  dispose() {
    this.disposed = true;
    this.resetSession();
  }
}

export function createSync(options = {}) {
  return new SyncController(options);
}
