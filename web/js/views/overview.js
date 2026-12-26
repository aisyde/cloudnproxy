import { $, el, setSwitch, fmtRate, fmtTotal, toast, describeError } from '../util.js';

export function createOverviewView(ctx) {
  const { state, sync, api } = ctx;
  let unsubscribe = null;
  let domAbort = null;
  let powerBusy = false;
  let egressBusy = false;

  async function loadInterfaces(showToast = false) {
    try {
      const res = await api.getInterfaces();
      state.interfaces = Array.isArray(res?.items) ? res.items : (Array.isArray(res) ? res : []);
      renderEgressOptions();
      if (showToast) toast('网卡列表已刷新');
    } catch (err) {
      if (showToast) toast('刷新网卡失败：' + describeError(err));
    }
  }

  function renderEgressOptions() {
    const sel = $('egressSel');
    if (!sel) return;
    const cur = state.config?.egress_interface ?? '';
    const prevFocus = document.activeElement === sel;
    const chainOn = Boolean(state.config?.chain_enabled && state.config?.chain_addr);
    const autoText = chainOn
      ? `自动（经链式代理 ${state.config.chain_addr}）`
      : '自动（物理网卡，绕过 TUN）';
    const opts = [
      el('option', { value: '', textContent: autoText }),
      el('option', { value: 'system', textContent: '跟随系统路由（可能被 TUN 接管）' }),
    ];
    const ids = new Set(['', 'system']);
    for (const item of state.interfaces || []) {
      const id = item?.id ?? item?.name;
      if (!item?.name || ids.has(id)) continue;
      ids.add(id);
      const kind = item.is_tun ? 'TUN' : (item.is_virtual ? '虚拟' : '物理');
      const extra = item.ipv4 ? `，${item.ipv4}` : '';
      const down = item.is_up ? '' : '，未启用';
      opts.push(el('option', {
        value: id,
        textContent: `${item.name}（${kind}${extra}${down}）`,
      }));
    }
    if (cur && !ids.has(cur)) {
      opts.push(el('option', { value: cur, textContent: `${cur}（未检测到）` }));
    }
    sel.replaceChildren(...opts);
    sel.value = cur;
    if (prevFocus) sel.focus();
  }

  async function changeEgress(iface) {
    if (egressBusy) return;
    egressBusy = true;
    const sel = $('egressSel');
    if (sel) sel.disabled = true;
    try {
      let base = state.formBaseRevision || state.config?.revision || 1;
      try {
        const updated = await api.patchConfig(base, { egress_interface: iface });
        sync.acceptConfig(updated);
      } catch (err) {
        if (err?.code === 'config_conflict') {
          const latest = await api.getConfig();
          state.applyConfigSnapshot(latest);
          const retried = await api.patchConfig(latest.revision, { egress_interface: iface });
          sync.acceptConfig(retried);
        } else {
          throw err;
        }
      }
      toast(iface ? `出站网卡已切换为 ${iface}（重启引擎生效）` : '出站网卡已恢复自动选择');
      await sync.fetchStable('status');
    } catch (err) {
      toast('切换出站网卡失败：' + describeError(err));
      renderEgressOptions();
    } finally {
      egressBusy = false;
      if (sel) sel.disabled = false;
      renderEgressOptions();
    }
  }

  async function togglePower() {
    if (powerBusy) return;
    const running = Boolean(state.engine?.running ?? state.status?.engine?.running);
    powerBusy = true;
    const sw = $('powerSw');
    if (sw) sw.disabled = true;
    try {
      const engine = running ? await api.stopProxy() : await api.startProxy();
      sync.acceptEngine(engine);
      toast(running ? '代理已停止' : '代理已启动');
      await sync.fetchStable('status');
    } catch (err) {
      toast((running ? '停止失败：' : '启动失败：') + describeError(err));
    } finally {
      powerBusy = false;
      if (sw) sw.disabled = false;
      renderStatus();
    }
  }

  function renderEgressInfo() {
    const box = $('heroEgress');
    if (!box) return;
    const egr = state.status?.egress || state.status?.engine?.egress;
    const nodes = [];
    if (state.config?.chain_enabled && state.config?.chain_addr) {
      nodes.push(el('span', { className: 'egress-ok', textContent: `链路：本机 → 链式代理 ${state.config.chain_addr} → T5 节点` }));
      box.replaceChildren(...nodes);
      return;
    }
    if (!egr || !egr.interface) {
      nodes.push(el('span', {
        className: 'dim',
        textContent: egr?.target ? `出站接口：未探测到（目标 ${egr.target}）` : '出站接口：未探测到',
      }));
    } else if (egr.via_tun) {
      nodes.push(el('span', { className: 'egress-warn', textContent: `⚠ 走 TUN（${egr.interface}）` }));
      nodes.push(el('span', {
        className: 'dim',
        textContent: egr.target ? ` · 到 ${egr.target} 的流量被代理软件接管，测速结果可能失真` : '',
      }));
    } else {
      nodes.push(el('span', { className: 'egress-ok', textContent: `✓ 直连（${egr.interface}）` }));
      nodes.push(el('span', {
        className: 'dim',
        textContent: egr.target ? ` · 到 ${egr.target} 的流量未经过 TUN` : '',
      }));
    }
    box.replaceChildren(...nodes);
  }

  function renderStatus() {
    const engine = state.engine || state.status?.engine || null;
    const running = Boolean(engine?.running);
    const addr = engine?.listen_addr || '';
    const configured = engine?.configured_node || state.config?.configured_node || state.nodes.configured_node || '';
    const effective = engine?.effective_node ?? (running ? state.nodes.effective_node : null);

    setSwitch($('powerSw'), running);
    $('heroDot')?.classList.toggle('off', !running);
    if ($('heroState')) $('heroState').textContent = running ? '运行中' : '已停止';
    if ($('heroMeta')) $('heroMeta').textContent = running && addr ? `本地 SOCKS5 ${addr}` : '本地 SOCKS5 未运行';
    if ($('heroNodes')) {
      $('heroNodes').textContent = `配置节点 ${configured || '—'} · 实际节点 ${effective || '—'}（隧道池 ${engine?.tunnel_pool_size ?? 0}）`;
    }

    const lastError = engine?.last_error || null;
    if ($('engineErrorBanner')) $('engineErrorBanner').hidden = !lastError;
    if ($('engineErrorText')) $('engineErrorText').textContent = lastError || '';

    $('sbDot')?.classList.toggle('off', !running);
    if ($('sbState')) $('sbState').textContent = running ? '运行中' : '已停止';
    if ($('sbNode')) {
      const chain = engine?.chain_addr && engine.chain_addr !== '直连' ? `（经 ${engine.chain_addr}）` : ' · 直连';
      $('sbNode').textContent = `节点 ${effective || configured || '—'}${chain}`;
    }

    if ($('chainLocal')) $('chainLocal').textContent = addr || '—';
    const chainAddr = engine?.chain_addr || (state.config?.chain_enabled ? state.config.chain_addr : '');
    const hasChain = Boolean(chainAddr);
    if ($('chainProxyBox')) $('chainProxyBox').hidden = !hasChain;
    if ($('chainArrow')) $('chainArrow').hidden = !hasChain;
    if ($('chainProxy')) $('chainProxy').textContent = hasChain ? chainAddr : '';
    if ($('chainNode')) $('chainNode').textContent = effective || configured || '—';
    if ($('chainNodeLabel')) $('chainNodeLabel').textContent = effective ? 'T5 节点（实际使用）' : 'T5 配置节点';

    if (state.config && !egressBusy) renderEgressOptions();
    renderEgressInfo();
  }

  function renderStats() {
    const s = state.stats || {};
    const [uv, uu] = fmtRate(s.up_bytes_per_second || 0);
    const [dv, du] = fmtRate(s.down_bytes_per_second || 0);
    const [tv, tu] = fmtTotal((Number(s.up_bytes) || 0) + (Number(s.down_bytes) || 0));
    if ($('stUpVal')) $('stUpVal').textContent = uv;
    if ($('stUpUnit')) $('stUpUnit').textContent = uu;
    if ($('stDownVal')) $('stDownVal').textContent = dv;
    if ($('stDownUnit')) $('stDownUnit').textContent = du;
    if ($('stConns')) $('stConns').textContent = String(s.conns ?? 0);
    if ($('stSessions')) $('stSessions').textContent = String(s.sessions ?? 0);
    if ($('stTotalVal')) $('stTotalVal').textContent = tv;
    if ($('stTotalUnit')) $('stTotalUnit').textContent = tu;
    if ($('sbConns')) $('sbConns').textContent = String(s.conns ?? 0);
    if ($('sbTotal')) $('sbTotal').textContent = `${tv} ${tu}`;
    if ($('sbSessions')) $('sbSessions').textContent = String(s.sessions ?? 0);
  }

  function drawChart() {
    const cv = $('chart');
    if (!cv || state.page !== 'overview') return;
    const w = cv.clientWidth || cv.parentElement?.clientWidth || 600;
    const h = 120;
    if (w <= 0) return;
    const dpr = globalThis.devicePixelRatio || 1;
    cv.width = Math.round(w * dpr);
    cv.height = Math.round(h * dpr);
    const ctx2d = cv.getContext('2d');
    if (!ctx2d) return;
    ctx2d.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx2d.clearRect(0, 0, w, h);

    const css = getComputedStyle(document.documentElement);
    const cGrid = css.getPropertyValue('--border').trim() || '#ddd';
    const cDown = css.getPropertyValue('--down').trim() || '#0f6cbd';
    const cUp = css.getPropertyValue('--up').trim() || '#c239b3';

    ctx2d.strokeStyle = cGrid;
    ctx2d.lineWidth = 1;
    for (let i = 1; i <= 4; i++) {
      const y = Math.round((h / 4) * i) + 0.5;
      ctx2d.beginPath();
      ctx2d.moveTo(0, y);
      ctx2d.lineTo(w, y);
      ctx2d.stroke();
    }

    const data = state.statsHist || [];
    if (data.length < 2) return;
    let peak = 64 * 1024;
    for (const d of data) peak = Math.max(peak, d.up || 0, d.down || 0);
    peak *= 1.15;
    const x = (i) => (i / (59)) * w;
    const y = (v) => h - (Math.min(v, peak) / peak) * (h - 6) - 3;

    const line = (color, getter, dash) => {
      ctx2d.beginPath();
      ctx2d.strokeStyle = color;
      ctx2d.lineWidth = 2;
      ctx2d.setLineDash(dash || []);
      data.forEach((d, i) => {
        const px = x(i + (60 - data.length));
        const py = y(getter(d));
        if (i === 0) ctx2d.moveTo(px, py); else ctx2d.lineTo(px, py);
      });
      ctx2d.stroke();
      ctx2d.setLineDash([]);
    };
    line(cDown, (d) => d.down);
    line(cUp, (d) => d.up, [4, 3]);
  }

  function onPageChange() {
    if (state.page === 'overview') {
      drawChart();
    }
  }

  function onRefreshIfClick() { loadInterfaces(true); }
  function onEgressChange(e) { changeEgress(e.target.value); }

  return {
    mount() {
      domAbort = new AbortController();
      const opts = { signal: domAbort.signal };
      $('powerSw')?.addEventListener('click', togglePower, opts);
      $('btnRefreshIf')?.addEventListener('click', onRefreshIfClick, opts);
      $('egressSel')?.addEventListener('change', onEgressChange, opts);
      window.addEventListener('resize', drawChart, opts);
      loadInterfaces(false);
      renderStatus();
      renderStats();
      drawChart();
      unsubscribe = state.subscribe((s, reason) => {
        if (['status', 'config', 'nodes', 'aligned', 'speedUrls'].includes(reason)) renderStatus();
        if (reason === 'stats' || reason === 'status' || reason === 'aligned') renderStats();
        if (reason === 'stats' || reason === 'theme') drawChart();
        if (reason === 'page') onPageChange();
      });
      return this.unmount;
    },

    unmount() {
      if (unsubscribe) { unsubscribe(); unsubscribe = null; }
      if (domAbort) { domAbort.abort(); domAbort = null; }
    },
  };
}

export function mountOverview(ctx) {
  const view = createOverviewView(ctx);
  view.mount();
  return view;
}
