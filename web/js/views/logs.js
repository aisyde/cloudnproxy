import { $, el, setSwitch, fmtClock, toast, describeError } from '../util.js';
import { filterLogs } from '../core.js';

function levelClass(level) {
  switch (String(level || '').toUpperCase()) {
    case 'ERROR': return 'e';
    case 'WARN': return 'w';
    case 'DEBUG': return 'd';
    default: return 'i';
  }
}

export function createLogsView(ctx) {
  const { state, sync } = ctx;
  let unsubscribe = null;
  let domAbort = null;
  let clearing = false;

  function render() {
    const level = $('logLevel')?.value || '';
    const q = $('logFilter')?.value || '';
    setSwitch($('logFollow'), state.logFollow);
    const box = $('logBox');
    if (!box) return;

    const lines = filterLogs(state.logs, { level, q }).slice(-1500);
    if (!lines.length) {
      box.replaceChildren(el('div', { className: 'dim', textContent: '（无匹配日志）' }));
      return;
    }
    const nodes = lines.map((l) => {
      const lv = String(l.level || 'INFO').toUpperCase();
      return el('div', {},
        el('span', { className: 't', textContent: fmtClock(l.timestamp), title: l.timestamp }),
        document.createTextNode(' '),
        el('span', { className: levelClass(lv), textContent: lv.padEnd(5, ' ') }),
        document.createTextNode(' ' + String(l.message ?? '')),
      );
    });
    box.replaceChildren(...nodes);
    if (state.logFollow) box.scrollTop = box.scrollHeight;
  }

  async function clearLogs() {
    if (clearing) return;
    clearing = true;
    const btn = $('btnClearLogs');
    if (btn) btn.disabled = true;
    try {
      await sync.clearLogs();
      render();
      toast('服务端内存日志与当前显示已清空（已有日志文件不受影响）');
    } catch (err) {
      toast('清空日志失败：' + describeError(err));
    } finally {
      clearing = false;
      if (btn) btn.disabled = false;
    }
  }

  return {
    mount() {
      domAbort = new AbortController();
      const opts = { signal: domAbort.signal };
      $('logLevel')?.addEventListener('change', render, opts);
      $('logFilter')?.addEventListener('input', render, opts);
      $('logFollow')?.addEventListener('click', () => {
        state.logFollow = !state.logFollow;
        setSwitch($('logFollow'), state.logFollow);
        if (state.logFollow) render();
      }, opts);
      $('btnClearLogs')?.addEventListener('click', clearLogs, opts);

      render();
      unsubscribe = state.subscribe((s, reason) => {
        if (reason === 'logs' || reason === 'aligned' || reason === 'page') {
          if (reason !== 'page' || s.page === 'logs') render();
        }
      });
      return this.unmount;
    },

    unmount() {
      if (unsubscribe) { unsubscribe(); unsubscribe = null; }
      if (domAbort) { domAbort.abort(); domAbort = null; }
    },
  };
}

export function mountLogs(ctx) {
  const view = createLogsView(ctx);
  view.mount();
  return view;
}
