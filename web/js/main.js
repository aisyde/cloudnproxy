import '../runtime-config.js';

import api, { getToken, clearToken, getApiBase } from './api.js';
import {
  connectToBackend, restoreConnectionForm, useSameOrigin, validateAuthState,
} from './connection.js';
import { state, readStoredTheme } from './state.js';
import { SyncController } from './sync.js';
import { EventStreamManager } from './events.js';
import { validatePassword, CONNECTION_PROBE_TIMEOUT_MS } from './core.js';
import { $, toast, describeError } from './util.js';
import { createOverviewView } from './views/overview.js';
import { createNodesView } from './views/nodes.js';
import { createConnectionView } from './views/connection.js';
import { createLogsView } from './views/logs.js';
import { createSettingsView } from './views/settings.js';

const PAGES = new Set(['overview', 'nodes', 'conn', 'logs', 'settings']);

export function applyThemeToDocument(theme) {
  const t = theme === 'light' || theme === 'dark' ? theme : 'system';
  document.documentElement.setAttribute('data-theme', t);
}

export function initApp() {
  state.theme = readStoredTheme();
  applyThemeToDocument(state.theme);

  const session = {
    generation: 0,
    token: '',
    sync: null,
    events: null,
    views: [],
  };

  let loginRateTimer = null;
  let booting = false;
  let connecting = false;

  function gotoPage(page) {
    if (!PAGES.has(page)) return;
    state.page = page;
    syncPageClasses();
    state.emit('page');
  }

  // 只按 state.page 同步可见性，不改变路由，供会话初始化恢复当前页使用。
  // 任何状态/SSE/测速回调都不允许调用 gotoPage。
  function syncPageClasses() {
    const page = state.page;
    document.querySelectorAll('.nav[data-page]').forEach((n) => {
      n.classList.toggle('active', n.dataset.page === page);
    });
    document.querySelectorAll('.page').forEach((p) => {
      p.classList.toggle('show', p.id === `page-${page}`);
    });
  }

  function showGate(mode, message = '') {
    state.authMode = mode;
    if ($('authGate')) $('authGate').hidden = false;
    if ($('connectionForm')) $('connectionForm').hidden = mode !== 'connect';
    if ($('loginForm')) $('loginForm').hidden = mode !== 'login';
    if ($('pwdForm')) $('pwdForm').hidden = mode !== 'password';
    document.body.classList.add('gated');
    if (mode === 'connect') {
      if ($('connectionMsg')) $('connectionMsg').textContent = message;
    } else if (mode === 'login') {
      if ($('loginMsg') && message) $('loginMsg').textContent = message;
      else if ($('loginMsg') && message === '') $('loginMsg').textContent = '';
    } else if ($('pwdMsg')) {
      $('pwdMsg').textContent = message || '请设置 8–128 位、非纯数字的新密码';
    }
    setTimeout(() => {
      const target = mode === 'connect' ? $('backendAddress') : mode === 'login' ? $('loginUser') : $('pwdNew');
      target?.focus?.();
    }, 30);
  }

  function showConnection(message = '') {
    stopSession({ clearBusiness: true });
    showGate('connect', message || '自动连接失败，请检查地址、端口和 TLS 设置');
  }

  function applyAuthState(pub) {
    if (pub?.username && ($('loginUser')?.value === 'admin' || !$('loginUser')?.value)) {
      $('loginUser').value = pub.username;
    }
    if (pub?.version) {
      state.version = pub.version;
      if ($('verText')) $('verText').textContent = `v${pub.version}`;
      if ($('aboutVer')) $('aboutVer').textContent = `v${pub.version}（API v1）`;
    }
  }

  function enterBackend() {
    if (getToken()) startReadySession(true);
    else goLogin();
  }

  function hideGate() {
    if ($('authGate')) $('authGate').hidden = true;
    document.body.classList.remove('gated');
  }

  function updateSseIndicator(status, extra) {
    state.sseStatus = status;
    const map = {
      open: '实时连接：已连接',
      connecting: '实时连接：连接中…',
      reconnecting: '实时连接：重连中',
      closed: '实时连接：已断开',
      disconnected: '实时连接：未连接',
      unauthorized: '实时连接：认证失效',
      'password-required': '实时连接：需改密',
    };
    if ($('sseStateText')) $('sseStateText').textContent = map[status] || `实时连接：${status}`;
    if (status === 'reconnecting' && extra?.delayMs && $('sseStateText')) {
      $('sseStateText').textContent = `实时连接：${Math.ceil(extra.delayMs / 1000)}s 后重连`;
    }
  }

  function stopSession({ clearBusiness = true } = {}) {
    session.generation += 1;
    session.token = '';
    try { session.events?.stop(); } catch { /* 忽略 */ }
    try { session.sync?.dispose(); } catch { /* 忽略 */ }
    for (const v of session.views) {
      try { v?.unmount?.(); } catch { /* 忽略 */ }
    }
    session.views = [];
    session.events = null;
    session.sync = null;
    if (clearBusiness) state.resetBusinessState();
    updateSseIndicator('disconnected');
  }

  function goLogin(message = '') {
    clearToken();
    stopSession({ clearBusiness: true });
    if ($('loginPass')) $('loginPass').value = '';
    showGate('login', message);
  }

  function goPassword(message = '') {
    stopSession({ clearBusiness: true });
    if ($('pwdNew')) $('pwdNew').value = '';
    if ($('pwdConfirm')) $('pwdConfirm').value = '';
    showGate('password', message || '首次登录必须修改初始密码');
  }

  function startReadySession(forceRestart = false) {
    const token = getToken();
    if (!token) { goLogin(); return; }
    if (!forceRestart && session.sync && !session.sync.disposed && session.token === token && state.authMode === 'ready') {
      hideGate();
      return;
    }

    stopSession({ clearBusiness: true });
    const gen = session.generation;
    session.token = token;
    const sync = new SyncController({ api, state });
    const events = new EventStreamManager({
      onEvent: (evt) => {
        if (session.generation === gen) sync.handleEvent(evt);
      },
      onConnected: async () => {
        if (session.generation !== gen) return;
        updateSseIndicator('open');
        await sync.alignAll();
      },
      onStatusChange: (status, extra) => {
        if (session.generation === gen) updateSseIndicator(status, extra);
      },
      onUnauthorized: () => {
        if (session.generation === gen && state.authMode !== 'login') goLogin('登录已过期，请重新登录');
      },
      onPasswordChangeRequired: () => {
        if (session.generation === gen && state.authMode !== 'password') goPassword('请先修改密码后再继续');
      },
    });

    session.sync = sync;
    session.events = events;

    const ctx = { state, sync, api, actions: { gotoPage, logout: () => goLogin() } };
    const views = [
      createOverviewView(ctx),
      createNodesView(ctx),
      createConnectionView(ctx),
      createLogsView(ctx),
      createSettingsView(ctx),
    ];
    session.views = views;
    for (const v of views) v.mount();

    hideGate();
    state.authMode = 'ready';
    syncPageClasses();
    updateSseIndicator('connecting');
    void events.start();
    sync.alignAll().catch(() => {});
  }

  function logout() {
    goLogin('');
    toast('已退出登录并断开实时事件连接');
  }

  async function onLoginSubmit(e) {
    e.preventDefault();
    if (booting) return;
    clearTimeout(loginRateTimer);
    const btn = $('btnLoginSubmit');
    const username = ($('loginUser')?.value || '').trim();
    const password = $('loginPass')?.value || '';
    if (!username || !password) {
      if ($('loginMsg')) $('loginMsg').textContent = '请输入用户名和密码';
      return;
    }
    booting = true;
    if (btn) { btn.disabled = true; btn.textContent = '登录中…'; }
    if ($('loginMsg')) $('loginMsg').textContent = '';
    try {
      const res = await api.login(username, password);
      if ($('loginPass')) $('loginPass').value = '';
      if (res?.username) {
        state.username = res.username;
        if ($('loginUser')) $('loginUser').value = res.username;
      }
      if (res?.must_change_password) {
        goPassword('首次登录必须修改初始密码');
      } else {
        startReadySession(true);
      }
    } catch (err) {
      if ($('loginMsg')) {
        if (err.status === 429) {
          const sec = err.retryAfter ?? 0;
          $('loginMsg').textContent = sec > 0
            ? `登录尝试过于频繁，请 ${sec} 秒后再试`
            : (err.detail || '登录尝试过于频繁，请稍后再试');
          if (sec > 0 && btn) {
            const until = Date.now() + sec * 1000;
            const tick = () => {
              const left = Math.ceil((until - Date.now()) / 1000);
              if (left <= 0) {
                clearTimeout(loginRateTimer);
                loginRateTimer = null;
                btn.textContent = '登录';
                btn.disabled = false;
                return;
              }
              btn.disabled = true;
              btn.textContent = `锁定 ${left}s`;
              loginRateTimer = setTimeout(tick, 500);
            };
            tick();
          }
        } else if (err.status === 401 || err.code === 'invalid_credentials') {
          $('loginMsg').textContent = err.detail || '用户名或密码不正确';
        } else {
          $('loginMsg').textContent = describeError(err);
        }
      }
    } finally {
      booting = false;
      if (btn && !loginRateTimer) { btn.disabled = false; btn.textContent = '登录'; }
    }
  }

  async function onPasswordSubmit(e) {
    e.preventDefault();
    if (booting) return;
    const a = $('pwdNew')?.value || '';
    const b = $('pwdConfirm')?.value || '';
    const errText = validatePassword(a) || (a !== b ? '两次输入的密码不一致' : null);
    if (errText) { if ($('pwdMsg')) $('pwdMsg').textContent = errText; return; }

    booting = true;
    const btn = $('btnPwdSubmit');
    if (btn) { btn.disabled = true; btn.textContent = '保存中…'; }
    if ($('pwdMsg')) $('pwdMsg').textContent = '';
    try {
      await api.changePassword(a); // api 层替换为返回的新令牌（旧令牌已全部失效）
      if ($('pwdNew')) $('pwdNew').value = '';
      if ($('pwdConfirm')) $('pwdConfirm').value = '';
      startReadySession(true);
      toast('密码已更新，已重新建立会话');
    } catch (err) {
      if (err.status === 401) goLogin('登录已失效，请使用新密码重新登录');
      else if ($('pwdMsg')) $('pwdMsg').textContent = describeError(err);
    } finally {
      booting = false;
      if (btn) { btn.disabled = false; btn.textContent = '保存并继续'; }
    }
  }

  async function onConnectionSubmit(e) {
    e.preventDefault();
    if (connecting) return;
    connecting = true;
    const btn = $('btnBackendConnect');
    if (btn) { btn.disabled = true; btn.textContent = '检查中…'; }
    if ($('connectionMsg')) $('connectionMsg').textContent = '';
    try {
      const result = await connectToBackend(
        $('backendAddress')?.value || '',
        $('backendTls')?.value || 'auto',
      );
      applyAuthState(result.authState);
      enterBackend();
    } catch (err) {
      if ($('connectionMsg')) $('connectionMsg').textContent = describeError(err);
    } finally {
      connecting = false;
      if (btn) { btn.disabled = false; btn.textContent = '连接'; }
    }
  }

  async function probeCurrentBackend() {
    try {
      getApiBase();
      const pub = await api.getAuthState({ timeoutMs: CONNECTION_PROBE_TIMEOUT_MS });
      validateAuthState(pub);
      applyAuthState(pub);
      enterBackend();
    } catch (err) {
      showConnection(describeError(err));
    }
  }

  async function onSameOriginClick() {
    if (connecting) return;
    connecting = true;
    const btn = $('btnSameOrigin');
    if (btn) { btn.disabled = true; btn.textContent = '检查中…'; }
    try {
      useSameOrigin();
      await probeCurrentBackend();
    } finally {
      connecting = false;
      if (btn) { btn.disabled = false; btn.textContent = '重试同源连接'; }
    }
  }

  api.setAuthHandlers({
    onUnauthorized: () => {
      if (state.authMode !== 'login') goLogin('登录已过期，请重新登录');
    },
    onPasswordChangeRequired: () => {
      if (state.authMode !== 'password') goPassword('请先修改初始密码');
    },
  });

  document.querySelectorAll('.nav[data-page]').forEach((btn) => {
    btn.addEventListener('click', () => gotoPage(btn.dataset.page));
  });
  $('loginForm')?.addEventListener('submit', onLoginSubmit);
  $('pwdForm')?.addEventListener('submit', onPasswordSubmit);
  $('connectionForm')?.addEventListener('submit', onConnectionSubmit);
  $('btnSameOrigin')?.addEventListener('click', onSameOriginClick);
  $('btnPwdBack')?.addEventListener('click', () => goLogin());

  const savedConnection = restoreConnectionForm();
  if ($('backendAddress')) $('backendAddress').value = savedConnection.address;
  if ($('backendTls')) $('backendTls').value = savedConnection.tlsMode;

  window.addEventListener('beforeunload', () => stopSession({ clearBusiness: false }));
  window.addEventListener('pagehide', () => session.events?.stop());
  window.addEventListener('pageshow', (e) => {
    if (e.persisted && state.authMode === 'ready' && getToken()) startReadySession(true);
  });

  state.subscribe((s, reason) => {
    if (reason === 'status' || reason === 'aligned') {
      const rev = s.config?.revision;
      if ($('revText')) $('revText').textContent = `配置版本 ${rev ?? s.revision ?? '—'}`;
      if ($('aboutVer') && (s.status?.version || s.version)) {
        $('aboutVer').textContent = `v${s.status?.version || s.version}（API v1）`;
      }
      if ($('verText') && (s.status?.version || s.version)) {
        $('verText').textContent = `v${s.status?.version || s.version}`;
      }
    }
  });

  void probeCurrentBackend();
}

if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initApp, { once: true });
  } else {
    initApp();
  }
}
