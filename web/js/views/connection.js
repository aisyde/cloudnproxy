import { $, el, setSwitch, toast, describeError } from '../util.js';
import { CONFIG_FIELDS, INTEGER_CONFIG_FIELDS, sanitizeConfigPatch } from '../core.js';

function fieldLabel(key) {
  const labels = {
    listen_host: '监听地址', listen_port: '监听端口', allow_lan: '允许局域网接入',
    resolve_domain: '默认解析域名', auto_start: '自动运行代理', fake_host: 'FakeHost',
    max_conns: '最大并发连接', chain_enabled: '启用 Chain', chain_addr: 'Chain 地址',
    egress_interface: '出站网卡', connect_timeout_ms: '连接超时', tcp_nodelay: 'TCP_NODELAY',
    tunnel_pool: '隧道池', auto_reconnect: '断线自动重连', auto_switch: '自动故障切换',
    log_level: '日志级别', log_file: '日志文件',
  };
  return labels[key] || key;
}

function displayValue(v) {
  if (v === null || v === undefined || v === '') return '（空）';
  if (typeof v === 'boolean') return v ? '开启' : '关闭';
  return String(v);
}

export function createConnectionView(ctx) {
  const { state, sync, api } = ctx;
  let unsubscribe = null;
  let domAbort = null;
  let t5Mode = 'keep'; // keep | set | clear
  let saving = false;

  const boundElements = () => Array.from(document.querySelectorAll('#page-conn [data-bind]'));

  function readControl(elm, key) {
    if (elm.classList.contains('sw')) return elm.classList.contains('on');
    if (INTEGER_CONFIG_FIELDS.has(key)) {
      const v = String(elm.value).trim();
      return v === '' ? NaN : Number(v);
    }
    return elm.value;
  }

  function writeControl(elm, value) {
    if (elm.classList.contains('sw')) {
      setSwitch(elm, Boolean(value));
      return;
    }
    const next = value === undefined || value === null ? '' : String(value);
    if (elm.value !== next) elm.value = next;
  }

  function syncChainControl() {
    const sw = document.querySelector('#page-conn .sw[data-bind="chain_enabled"]');
    const chainInput = $('chainAddr');
    const enabled = sw ? sw.classList.contains('on') : Boolean(state.config?.chain_enabled);
    if (chainInput) chainInput.disabled = !enabled;
  }

  function renderForm() {
    const cfg = state.config;
    for (const elm of boundElements()) {
      const key = elm.dataset.bind;
      if (!cfg) continue;
      if (Object.prototype.hasOwnProperty.call(state.dirtyFields, key)) continue;
      writeControl(elm, cfg[key]);
    }
    syncChainControl();

    if ($('currentNode')) {
      $('currentNode').value = cfg?.configured_node || state.nodes.configured_node || '';
    }
    if ($('effectiveNodeHint')) {
      const eff = state.engine?.effective_node ?? state.nodes.effective_node;
      $('effectiveNodeHint').textContent = `实际使用节点 ${eff || '—'}${state.engine?.running ? '' : '（引擎未运行）'}`;
    }
    renderT5Status();
    renderConflictBox();
    renderActionBar();
  }

  function renderT5Status() {
    const status = $('t5AuthStatus');
    const input = $('t5AuthInput');
    const base = state.config
      ? (state.config.t5_auth_configured ? '服务端已保存凭证（不回显）' : '服务端未保存凭证')
      : '凭证状态加载中…';
    const suffix = t5Mode === 'set'
      ? ' · 本次将替换凭证'
      : t5Mode === 'clear'
        ? ' · 本次将清除凭证（保存后生效）'
        : ' · 留空保持不变';
    if (status) status.textContent = base + suffix;
    if (input) input.disabled = t5Mode === 'clear';
  }

  function renderActionBar() {
    const dirtyCount = Object.keys(state.dirtyFields).length;
    const t5Dirty = t5Mode !== 'keep';
    const hint = $('configDirtyHint');
    if (hint) {
      if (!state.config) hint.textContent = '正在加载配置…';
      else if (dirtyCount || t5Dirty) {
        const names = Object.keys(state.dirtyFields).map(fieldLabel).join('、');
        hint.textContent = `未保存修改 ${dirtyCount + (t5Dirty ? 1 : 0)} 项${names ? '：' + names : ''}${t5Dirty ? (names ? '、' : '') + 'T5Auth 凭证' : ''}（基准 revision ${state.formBaseRevision || state.config.revision}）`;
        if (dirtyCount && state.latestServerRevision > state.formBaseRevision) {
          hint.textContent += ` ⚠ 服务端配置已更新（最新 revision ${state.latestServerRevision}）；保存时如冲突将提示重新应用或放弃本地修改`;
        }
      } else {
        hint.textContent = `已与服务端同步（revision ${state.config.revision}，全局已知 ${state.revision}）`;
      }
    }
    const applyBtn = $('btnApply');
    if (applyBtn) {
      applyBtn.disabled = saving || !state.config || (dirtyCount === 0 && !t5Dirty);
      applyBtn.textContent = saving ? '正在保存…' : '保存更改';
    }
  }

  function renderConflictBox() {
    const box = $('configConflictBox');
    if (!box) return;
    const dirtyKeys = Object.keys(state.dirtyFields);
    const showKeys = Array.from(new Set([
      ...state.configConflicts,
      ...(state.conflictInfo ? dirtyKeys : []),
    ])).filter((k) => CONFIG_FIELDS.includes(k));
    const visible = Boolean(state.conflictInfo || showKeys.length > 0);
    box.hidden = !visible;
    if (!visible) return;

    const server = state.serverConfig || {};
    const baseRev = state.conflictInfo?.baseRevision ?? state.formBaseRevision ?? state.config?.revision ?? '—';
    const serverRev = state.conflictInfo?.serverRevision ?? state.latestServerRevision ?? server.revision;
    if ($('conflictTitle')) {
      $('conflictTitle').textContent = `配置版本冲突（服务端 revision ${serverRev}，本地提交基准 ${baseRev}）`;
    }
    const detail = $('conflictDetail');
    if (detail) {
      const list = el('ul');
      for (const key of showKeys) {
        const localVal = Object.prototype.hasOwnProperty.call(state.dirtyFields, key)
          ? state.dirtyFields[key]
          : state.config?.[key];
        list.appendChild(el('li', {
          textContent: `${fieldLabel(key)}（${key}）：服务端 ${displayValue(server[key])} / 本地 ${displayValue(localVal)}`,
        }));
      }
      const intro = showKeys.length
        ? '以下字段同时被远端与本地修改，你的输入已保留，未被覆盖：'
        : '配置版本已被其他请求推进，本地输入已保留。你可以放弃修改或基于最新版本重新提交。';
      detail.replaceChildren(el('div', { textContent: intro }), list);
    }
  }

  function validatePatch(patch) {
    if ('listen_port' in patch) {
      if (!Number.isInteger(patch.listen_port) || patch.listen_port < 1 || patch.listen_port > 65535) {
        return '监听端口必须是 1–65535 的整数';
      }
    }
    if ('max_conns' in patch && (!Number.isInteger(patch.max_conns) || patch.max_conns < 0)) {
      return '最大并发连接必须是大于等于 0 的整数';
    }
    if ('connect_timeout_ms' in patch && (!Number.isInteger(patch.connect_timeout_ms) || patch.connect_timeout_ms < 1)) {
      return '连接超时必须是大于等于 1 的整数毫秒';
    }
    const effectiveChainEnabled = Object.prototype.hasOwnProperty.call(patch, 'chain_enabled')
      ? patch.chain_enabled
      : Boolean(state.config?.chain_enabled);
    const effectiveChainAddr = Object.prototype.hasOwnProperty.call(patch, 'chain_addr')
      ? patch.chain_addr
      : (state.config?.chain_addr || '');
    if (effectiveChainEnabled && !String(effectiveChainAddr).trim()) {
      return '启用 Chain 一级代理时必须填写 Chain 地址';
    }
    if ('t5_auth' in patch && patch.t5_auth !== null && (typeof patch.t5_auth !== 'string' || !patch.t5_auth)) {
      return 'T5Auth 凭证必须为非空字符串（保持不变请留空）';
    }
    return null;
  }

  function collectCurrentPatch() {
    const dirty = {};
    for (const [k, v] of Object.entries(state.dirtyFields)) dirty[k] = v;
    const patch = sanitizeConfigPatch(dirty, { includeT5Auth: false });
    if (t5Mode === 'set') {
      const val = $('t5AuthInput')?.value ?? '';
      if (val.length > 0) patch.t5_auth = val;
    } else if (t5Mode === 'clear') {
      patch.t5_auth = null;
    }
    return patch;
  }

  async function submitPatch(patch, explicitBaseRevision) {
    if (saving) return false;
    const errMsg = validatePatch(patch);
    if (errMsg) { toast(errMsg); return false; }

    const baseRevision = explicitBaseRevision ?? (state.formBaseRevision || state.config?.revision || state.revision || 1);
    saving = true;
    renderActionBar();
    try {
      const updated = await api.patchConfig(baseRevision, patch);
      const submittedFields = Object.keys(patch).filter((k) => k !== 't5_auth');
      for (const f of submittedFields) delete state.dirtyFields[f];
      t5Mode = 'keep';
      if ($('t5AuthInput')) $('t5AuthInput').value = '';
      state.conflictInfo = null;
      sync.acceptConfig(updated);
      renderForm();
      toast('配置已保存并应用');
      return true;
    } catch (err) {
      if (err?.code === 'config_conflict') {
        try {
          const serverCfg = await api.getConfig();
          state.applyConfigSnapshot(serverCfg); // 保留全部 dirty 字段
          state.conflictInfo = {
            serverConfig: serverCfg,
            serverRevision: serverCfg.revision,
            baseRevision,
            fromHttp: true,
          };
          renderForm();
        } catch (fetchErr) {
          toast('读取最新配置失败：' + describeError(fetchErr));
        }
        toast('配置版本冲突：你的修改已保留，请选择重新应用或放弃本地修改', 4500);
      } else {
        toast('保存配置失败：' + describeError(err));
      }
      return false;
    } finally {
      saving = false;
      renderActionBar();
    }
  }

  async function applyChanges() {
    const patch = collectCurrentPatch();
    if (Object.keys(patch).length === 0) {
      toast('没有需要保存的修改');
      return;
    }
    await submitPatch(patch);
  }

  async function discardLocalEdits() {
    t5Mode = 'keep';
    if ($('t5AuthInput')) $('t5AuthInput').value = '';
    state.clearDirtyFields();
    try {
      await sync.fetchStable('config');
    } catch {
      // 使用已有服务端快照回显
    }
    renderForm();
    toast('已放弃未保存修改并加载服务端配置');
  }

  async function reapplyOnLatest() {
    if (saving) return;
    let serverCfg = state.conflictInfo?.serverConfig || state.serverConfig;
    try {
      serverCfg = await api.getConfig();
    } catch {
      // 使用已缓存的服务端配置
    }
    if (!serverCfg) return;
    state.applyConfigSnapshot(serverCfg); // 同步服务端 clean 字段并保留本地 dirty
    const serverRevision = serverCfg.revision;
    state.formBaseRevision = serverRevision;
    state.conflictInfo = null;
    state.configConflicts = [];
    renderForm();
    const patch = collectCurrentPatch();
    if (!Object.keys(patch).length) {
      toast('已加载服务端最新配置，当前没有需要重新提交的本地修改');
      return;
    }
    await submitPatch(patch, serverRevision);
  }

  function onControlEvent(e) {
    const target = e.target;
    if (!target || !target.dataset?.bind) return;
    const key = target.dataset.bind;
    if (!CONFIG_FIELDS.includes(key)) return;
    const value = readControl(target, key);
    state.setDirtyField(key, value);
    syncChainControl();
    renderActionBar();
  }

  return {
    mount() {
      domAbort = new AbortController();
      const opts = { signal: domAbort.signal };
      document.querySelector('#page-conn')?.addEventListener('input', onControlEvent, opts);
      document.querySelector('#page-conn')?.addEventListener('change', onControlEvent, opts);

      for (const elm of boundElements()) {
        if (!elm.classList.contains('sw')) continue;
        elm.addEventListener('click', () => {
          setSwitch(elm, !elm.classList.contains('on'));
          const key = elm.dataset.bind;
          state.setDirtyField(key, elm.classList.contains('on'));
          syncChainControl();
          renderActionBar();
        }, opts);
      }

      $('t5AuthInput')?.addEventListener('input', (e) => {
        t5Mode = e.target.value.length > 0 ? 'set' : 'keep';
        renderT5Status();
        renderActionBar();
      }, opts);
      $('btnClearT5Auth')?.addEventListener('click', () => {
        t5Mode = 'clear';
        if ($('t5AuthInput')) $('t5AuthInput').value = '';
        renderT5Status();
        renderActionBar();
      }, opts);
      $('btnUndoT5Auth')?.addEventListener('click', () => {
        t5Mode = 'keep';
        if ($('t5AuthInput')) $('t5AuthInput').value = '';
        renderT5Status();
        renderActionBar();
      }, opts);
      $('btnApply')?.addEventListener('click', applyChanges, opts);
      $('btnRevert')?.addEventListener('click', discardLocalEdits, opts);
      $('btnConflictDiscard')?.addEventListener('click', discardLocalEdits, opts);
      $('btnConflictReapply')?.addEventListener('click', reapplyOnLatest, opts);

      renderForm();
      if (!state.config) sync.fetchStable('config').catch(() => {});

      unsubscribe = state.subscribe((s, reason) => {
        if (reason === 'config' || reason === 'aligned' || reason === 'status') renderForm();
      });
      return this.unmount;
    },

    unmount() {
      if (unsubscribe) { unsubscribe(); unsubscribe = null; }
      if (domAbort) { domAbort.abort(); domAbort = null; }
      t5Mode = 'keep';
    },
  };
}

export function mountConnection(ctx) {
  const view = createConnectionView(ctx);
  view.mount();
  return view;
}
