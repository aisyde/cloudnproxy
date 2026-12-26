// 页面状态容器：只缓存快照、表单编辑状态与视图选择，业务真相以服务端快照为准。
import { THEME_STORAGE_KEY, mergeConfigSnapshot } from './core.js';

export function readStoredTheme() {
  try {
    const t = globalThis.localStorage?.getItem(THEME_STORAGE_KEY);
    return t === 'light' || t === 'dark' || t === 'system' ? t : 'system';
  } catch {
    return 'system';
  }
}

export function storeTheme(theme) {
  try {
    globalThis.localStorage?.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // 存储不可用时仅本次会话生效
  }
}

export function createAppState() {
  const listeners = new Set();
  const state = {
    authMode: 'login', // login | password | ready
    username: 'admin',
    version: '',
    page: 'overview',
    theme: readStoredTheme(),
    sseStatus: 'disconnected',

    status: null,
    engine: null,
    stats: {
      up_bytes: 0,
      down_bytes: 0,
      conns: 0,
      sessions: 0,
      up_bytes_per_second: 0,
      down_bytes_per_second: 0,
    },
    statsHist: [],

    config: null,
    serverConfig: null,
    revision: 0,
    formBaseRevision: 0,
    latestServerRevision: 0,
    dirtyFields: {},
    configConflicts: [],
    conflictInfo: null,

    nodes: { items: [], configured_node: '', effective_node: null, revision: 0 },
    speedUrls: { current: '', items: [], revision: 0 },
    interfaces: [],
    logs: [],
    logFollow: true,

    benchmark: {
      run: null,
      currentNodeKey: '',
      localSingleKey: '',
      notice: '',
    },

    ui: {
      sortKey: 'speed',
      sortAsc: false,
      filterIsp: '',
      search: '',
    },

    subscribe(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },

    emit(reason = 'state') {
      for (const fn of Array.from(listeners)) {
        try { fn(state, reason); } catch (e) { globalThis.console?.error?.('state listener error', e); }
      }
    },

    advanceRevision(rev) {
      const n = Number(rev);
      if (Number.isInteger(n) && n > state.revision) {
        state.revision = n;
        return true;
      }
      return false;
    },

    applyConfigSnapshot(cfg, { forceClean = false } = {}) {
      if (!cfg || typeof cfg !== 'object') return;
      state.latestServerRevision = Math.max(state.latestServerRevision, Number(cfg.revision) || 0);
      state.advanceRevision(cfg.revision);
      if (forceClean) {
        state.dirtyFields = {};
        state.configConflicts = [];
        state.conflictInfo = null;
        state.serverConfig = { ...cfg };
        state.config = { ...cfg };
        state.formBaseRevision = Number(cfg.revision) || 0;
        return;
      }
      const dirty = { ...state.dirtyFields };
      for (const k of Object.keys(dirty)) {
        if (cfg[k] !== undefined && cfg[k] === dirty[k]) delete dirty[k];
      }
      state.dirtyFields = dirty;
      const { config, conflicts } = mergeConfigSnapshot(state.serverConfig || state.config || {}, cfg, dirty);
      state.serverConfig = { ...cfg };
      state.config = config;
      if (Object.keys(state.dirtyFields).length === 0) {
        state.formBaseRevision = state.latestServerRevision;
      }
      const set = new Set([...state.configConflicts, ...conflicts]);
      // 仅保留仍处于 dirty 且与服务端当前值不一致的冲突；本端刚提交的字段不再算冲突
      state.configConflicts = Array.from(set).filter((k) =>
        Object.prototype.hasOwnProperty.call(dirty, k) && dirty[k] !== cfg[k]);
    },

    setDirtyField(field, value) {
      if (Object.keys(state.dirtyFields).length === 0) {
        state.formBaseRevision = state.latestServerRevision || state.config?.revision || state.revision || 0;
      }
      if (state.config && field in state.config && state.serverConfig && value === state.serverConfig[field]) {
        delete state.dirtyFields[field];
        state.configConflicts = state.configConflicts.filter((k) => k !== field);
      } else {
        state.dirtyFields[field] = value;
      }
      if (state.config) state.config[field] = value;
      if (Object.keys(state.dirtyFields).length === 0) {
        state.formBaseRevision = state.latestServerRevision;
      }
    },

    clearDirtyFields() {
      state.dirtyFields = {};
      state.configConflicts = [];
      state.conflictInfo = null;
      state.formBaseRevision = state.latestServerRevision;
      if (state.serverConfig) {
        const revision = state.config?.revision;
        state.config = { ...state.serverConfig, revision: Math.max(revision || 0, state.serverConfig.revision || 0) };
      }
    },

    applyEngineStatus(engine) {
      if (!engine || typeof engine !== 'object') return;
      state.engine = { ...engine };
      if (state.status) state.status = { ...state.status, engine: state.engine };
      if (engine.configured_node !== undefined) state.nodes.configured_node = engine.configured_node || '';
      state.nodes.effective_node = engine.effective_node ?? null;
    },

    applyStatus(status) {
      if (!status || typeof status !== 'object') return;
      state.status = { ...status };
      if (status.engine) state.applyEngineStatus(status.engine);
      if (status.stats) {
        state.stats = {
          ...state.stats,
          ...status.stats,
          up_bytes_per_second: state.stats.up_bytes_per_second || 0,
          down_bytes_per_second: state.stats.down_bytes_per_second || 0,
        };
      }
    },

    applyStatsTick(tick) {
      if (!tick || typeof tick !== 'object') return;
      state.stats = { ...state.stats, ...tick };
      state.statsHist = [
        ...state.statsHist,
        { up: Number(tick.up_bytes_per_second) || 0, down: Number(tick.down_bytes_per_second) || 0 },
      ].slice(-60);
    },

    applyNodeList(nodeList) {
      if (!nodeList || typeof nodeList !== 'object') return;
      state.advanceRevision(nodeList.revision);
      state.nodes = {
        ...state.nodes,
        ...nodeList,
        items: Array.isArray(nodeList.items) ? nodeList.items.slice() : state.nodes.items,
      };
      if (state.config && nodeList.configured_node !== undefined) {
        state.config = { ...state.config, configured_node: nodeList.configured_node };
      }
    },

    applySpeedUrlList(list) {
      if (!list || typeof list !== 'object') return;
      state.advanceRevision(list.revision);
      state.speedUrls = { ...list, items: Array.isArray(list.items) ? list.items.slice() : [] };
    },

    applyBenchmarkRun(run) {
      state.benchmark.run = run || null;
      if (!run || run.status !== 'running') {
        state.benchmark.currentNodeKey = '';
      } else if (run.current_ip != null && run.current_port != null) {
        state.benchmark.currentNodeKey = `${run.current_ip}:${Number(run.current_port)}`;
      }
    },

    resetBusinessState() {
      state.status = null;
      state.engine = null;
      state.stats = { up_bytes: 0, down_bytes: 0, conns: 0, sessions: 0, up_bytes_per_second: 0, down_bytes_per_second: 0 };
      state.statsHist = [];
      state.config = null;
      state.serverConfig = null;
      state.revision = 0;
      state.formBaseRevision = 0;
      state.latestServerRevision = 0;
      state.dirtyFields = {};
      state.configConflicts = [];
      state.conflictInfo = null;
      state.nodes = { items: [], configured_node: '', effective_node: null, revision: 0 };
      state.speedUrls = { current: '', items: [], revision: 0 };
      state.interfaces = [];
      state.logs = [];
      state.benchmark = { run: null, currentNodeKey: '', localSingleKey: '', notice: '' };
    },
  };

  return state;
}

export const state = createAppState();
export default state;
