import { $, setSwitch, toast, describeError, fmtDateTime } from '../util.js';
import { THEME_VALUES } from '../core.js';
import { storeTheme } from '../state.js';

export function createSettingsView(ctx) {
  const { state, sync, api, actions } = ctx;
  let unsubscribe = null;
  let domAbort = null;
  let autoStartBusy = false;
  let resetting = false;
  let updateBusy = false;

  function applyTheme(theme) {
    const t = THEME_VALUES.has(theme) ? theme : 'system';
    document.documentElement.setAttribute('data-theme', t);
    storeTheme(t);
    if ($('themeSel')) $('themeSel').value = t;
    state.theme = t;
    state.emit('theme');
  }

  function renderAutoStart() {
    const sw = $('swAutoStart');
    if (!sw) return;
    setSwitch(sw, Boolean(state.config?.auto_start));
    sw.disabled = autoStartBusy || !state.config;
  }

  async function toggleAutoStart() {
    if (autoStartBusy || !state.config) return;
    const want = !Boolean(state.config.auto_start);
    autoStartBusy = true;
    renderAutoStart();
    try {
      let updated;
      try {
        updated = await api.patchConfig(state.revision || state.config.revision, { auto_start: want });
      } catch (err) {
        if (err?.code === 'config_conflict') {
          const latest = await api.getConfig();
          state.applyConfigSnapshot(latest);
          updated = await api.patchConfig(latest.revision, { auto_start: want });
        } else {
          throw err;
        }
      }
      sync.acceptConfig(updated);
      toast(want ? '已开启：进程启动时自动运行代理（下次进程启动生效）' : '已关闭进程启动时自动运行代理');
    } catch (err) {
      toast('设置失败：' + describeError(err));
    } finally {
      autoStartBusy = false;
      renderAutoStart();
    }
  }

  function renderVersion() {
    const ver = state.status?.version || state.version || '';
    if ($('aboutVer')) $('aboutVer').textContent = ver ? `v${ver}（API v1）` : '—';
    if ($('verText')) $('verText').textContent = ver ? `v${ver}` : 'v…';
  }

  async function checkUpdate() {
    if (updateBusy) return;
    updateBusy = true;
    const btn = $('btnCheckUpdate');
    if (btn) { btn.disabled = true; btn.textContent = '检查中…'; }
    if ($('updateDesc')) $('updateDesc').textContent = '正在查询 GitHub Release…';
    try {
      const info = await api.checkUpdate();
      if (state.status?.version) $('aboutVer').textContent = `v${state.status.version}（API v1）`;
      if ($('updateDesc')) {
        const curText = info?.current || (state.status?.version ? `v${state.status.version}` : '');
        $('updateDesc').textContent = info?.has_update
          ? `发现新版本 ${info.latest}（当前 ${curText}）`
          : `当前已是最新版本（${curText}）`;
      }
      if ($('updateLinkRow')) $('updateLinkRow').hidden = !info?.has_update && !info?.url;
      const link = $('updateLink');
      if (link) {
        const fallback = 'https://github.com/aisyde/cloudnproxy/releases';
        let href = fallback;
        try {
          const u = new URL(String(info?.url || ''), fallback);
          if (u.protocol === 'https:' || u.protocol === 'http:') href = u.href;
        } catch { /* 使用默认安全地址 */ }
        link.setAttribute('href', href);
        link.setAttribute('target', '_blank');
        link.setAttribute('rel', 'noopener noreferrer');
      }
      if ($('updatePublished')) {
        $('updatePublished').textContent = info?.published_at ? `发布于 ${fmtDateTime(info.published_at)}` : '';
      }
      if ($('updateNotesWrap')) $('updateNotesWrap').hidden = !info?.notes;
      if ($('updateNotes')) $('updateNotes').textContent = String(info?.notes ?? '');
    } catch (err) {
      if ($('updateDesc')) $('updateDesc').textContent = '更新检查失败：' + describeError(err);
      if ($('updateNotesWrap')) $('updateNotesWrap').hidden = true;
    } finally {
      updateBusy = false;
      if (btn) { btn.disabled = false; btn.textContent = '检查更新'; }
    }
  }

  async function resetData() {
    if (resetting) return;
    const ok = globalThis.confirm
      ? globalThis.confirm('确定重置业务数据吗？业务配置、节点与测速链接将恢复默认，引擎停止且内存日志清空；Web 监听与登录认证保留。')
      : true;
    if (!ok) return;
    resetting = true;
    const btn = $('btnReset');
    if (btn) { btn.disabled = true; btn.textContent = '重置中…'; }
    try {
      const res = await api.resetSystem();
      state.clearDirtyFields();
      state.logs = [];
      state.benchmark = { run: null, currentNodeKey: '', localSingleKey: '', notice: '' };
      if (res?.engine) sync.acceptEngine(res.engine);
      if (res?.config) sync.acceptConfig(res.config);
      await sync.alignAll();
      toast('业务数据已重置，认证与 Web 设置保持不变');
    } catch (err) {
      toast('重置失败：' + describeError(err));
    } finally {
      resetting = false;
      if (btn) { btn.disabled = false; btn.textContent = '重置…'; }
    }
  }

  return {
    applyTheme,
    mount() {
      domAbort = new AbortController();
      const opts = { signal: domAbort.signal };
      $('swAutoStart')?.addEventListener('click', toggleAutoStart, opts);
      $('themeSel')?.addEventListener('change', (e) => applyTheme(e.target.value), opts);
      $('btnReset')?.addEventListener('click', resetData, opts);
      $('btnCheckUpdate')?.addEventListener('click', checkUpdate, opts);
      $('btnLogout')?.addEventListener('click', () => actions?.logout?.(), opts);

      applyTheme(state.theme);
      renderAutoStart();
      renderVersion();

      unsubscribe = state.subscribe((s, reason) => {
        if (reason === 'config' || reason === 'aligned' || reason === 'status') renderAutoStart();
        if (reason === 'status' || reason === 'aligned' || reason === 'version') renderVersion();
      });
      return this.unmount;
    },

    unmount() {
      if (unsubscribe) { unsubscribe(); unsubscribe = null; }
      if (domAbort) { domAbort.abort(); domAbort = null; }
    },
  };
}

export function mountSettings(ctx) {
  const view = createSettingsView(ctx);
  view.mount();
  return view;
}
