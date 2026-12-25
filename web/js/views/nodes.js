import { $, el, toast, describeError } from '../util.js';
import { formatNodeAddress, nodeKey, isValidSpeedUrl, sortAndFilterNodes, isBenchmarkRunning } from '../core.js';

export function createNodesView(ctx) {
  const { state, sync, api } = ctx;
  let unsubscribe = null;
  let domAbort = null;
  let pollTimer = null;
  let domainDirty = false;
  let resolving = false;
  let batchSubmitting = false;

  function currentNodeLabel() {
    return state.nodes.configured_node || state.engine?.configured_node || state.config?.configured_node || '';
  }

  async function resolveDomain() {
    if (resolving) return;
    const domain = ($('domainInput')?.value || '').trim();
    resolving = true;
    const btn = $('btnResolve');
    if (btn) { btn.disabled = true; btn.textContent = '正在解析…'; }
    try {
      const res = await api.resolveNodes(domain || undefined);
      if (res?.nodes) sync.acceptNodes(res.nodes);
      domainDirty = false;
      const totalLib = res?.nodes?.items?.length ?? state.nodes.items.length;
      if ((res?.resolved_count ?? 0) === 0) {
        toast(`域名 ${res?.domain || domain} 本次未解析到新记录，已保留现有节点库（共 ${totalLib} 个节点）`, 4200);
      } else {
        toast(`解析 ${res.domain || domain} 完成：本次 ${res.resolved_count} 个节点，节点库共 ${totalLib} 个`);
      }
      await Promise.all([sync.fetchStable('status'), sync.fetchStable('config')]);
    } catch (err) {
      toast('解析失败：' + describeError(err));
    } finally {
      resolving = false;
      if (btn) { btn.disabled = false; btn.textContent = '⟳ 解析域名'; }
    }
  }

  async function selectSpeedUrl(url) {
    if (!url) return;
    try {
      const list = await api.setCurrentSpeedUrl(url);
      sync.acceptSpeedUrls(list);
      toast('已切换测速链接');
    } catch (err) {
      toast('切换测速链接失败：' + describeError(err));
      renderSpeedUrls();
    }
  }

  async function addSpeedUrl() {
    const input = $('speedUrlInput');
    const url = input?.value || '';
    if (!isValidSpeedUrl(url)) {
      toast('链接需为小写 http/https、无空白或认证信息且不超过 2048 字符');
      return;
    }
    try {
      const list = await api.setCurrentSpeedUrl(url);
      sync.acceptSpeedUrls(list);
      if (input) input.value = '';
      toast('已添加并设为当前测速链接');
    } catch (err) {
      toast('添加测速链接失败：' + describeError(err));
    }
  }

  async function removeSpeedUrl() {
    const url = $('speedUrlSel')?.value || '';
    if (!url) { toast('没有可删除的测速链接'); return; }
    try {
      const list = await api.deleteSpeedUrl(url);
      sync.acceptSpeedUrls(list);
      toast('已删除测速链接');
    } catch (err) {
      toast('删除测速链接失败：' + describeError(err));
    }
  }

  async function startBatch(autoPick) {
    if (isBenchmarkRunning(state) || batchSubmitting || state.benchmark.localSingleKey) {
      toast('测速正在进行中，请等待本轮结束');
      return;
    }
    const auto = autoPick === true;
    const onlyMissing = $('onlyMissingChk')?.checked === true;
    batchSubmitting = true;
    renderBenchmarkPanel();
    try {
      const run = await api.createBenchmarkRun(onlyMissing, auto);
      sync.acceptBenchmark(run);
      toast(auto
        ? `已开始批量测速，完成后将自动选优（${onlyMissing ? '仅未测节点' : '全部节点'}）`
        : `已开始批量测速（${onlyMissing ? '仅未测节点' : '全部节点'}，不自动选优）`);
    } catch (err) {
      if (err?.code === 'benchmark_running') {
        await Promise.all([sync.fetchStable('benchmark'), sync.fetchStable('status')]);
        toast('已有测速任务正在运行，已同步当前任务进度');
      } else {
        toast('无法开始批量测速：' + describeError(err));
      }
    } finally {
      batchSubmitting = false;
      renderBenchmarkPanel();
      renderNodes();
    }
  }

  async function benchOne(ip, port) {
    if (isBenchmarkRunning(state) || state.benchmark.localSingleKey || batchSubmitting) {
      toast('测速正在进行中，请稍后再试');
      return;
    }
    state.benchmark.localSingleKey = nodeKey(ip, port);
    state.benchmark.notice = `正在测速 ${formatNodeAddress(ip, port)}（最长约一分钟）…`;
    renderBenchmarkPanel();
    renderNodes();
    try {
      const r = await api.benchmarkNode(ip, port);
      if (r?.status === 'failed') {
        toast(`${formatNodeAddress(ip, port)} 测速未连通：${r.error || '无数据'}`, 4200);
      } else if (r?.speed_mbps != null) {
        toast(`${formatNodeAddress(ip, port)} → ${Number(r.speed_mbps).toFixed(2)} Mbps / ${r.latency_ms ?? '—'} ms`, 3500);
      } else {
        toast(`${formatNodeAddress(ip, port)} 测速已完成`);
      }
    } catch (err) {
      if (err?.code === 'benchmark_running') {
        toast('已有测速任务正在运行，已同步任务状态');
        await Promise.all([sync.fetchStable('benchmark'), sync.fetchStable('status')]);
      } else if (err?.code === 'request_timeout') {
        toast('单节点测速请求超时；可稍后查看任务结果');
      } else {
        toast('单节点测速失败：' + describeError(err));
      }
    } finally {
      state.benchmark.localSingleKey = '';
      state.benchmark.notice = '';
      await Promise.all([sync.fetchStable('nodes'), sync.fetchStable('benchmark'), sync.fetchStable('config')]);
      renderBenchmarkPanel();
      renderNodes();
    }
  }

  async function selectNode(ip, port) {
    try {
      const sel = await api.setCurrentNode(ip, port);
      sync.acceptNodeSelection(sel);
      toast(`已设置配置节点 ${formatNodeAddress(ip, port)}${state.engine?.running ? '，并已热切换' : '（引擎停止，下次启动生效）'}`);
      await Promise.all([sync.fetchStable('nodes'), sync.fetchStable('status')]);
    } catch (err) {
      toast('切换节点失败：' + describeError(err));
    }
  }

  function renderSpeedUrls() {
    const sel = $('speedUrlSel');
    if (!sel) return;
    const current = state.speedUrls.current || '';
    const items = Array.isArray(state.speedUrls.items) ? state.speedUrls.items.slice() : [];
    if (current && !items.includes(current)) items.unshift(current);
    const opts = items.length
      ? items.map((u) => el('option', {
        value: u,
        title: u,
        textContent: u.length > 58 ? u.slice(0, 55) + '…' : u,
      }))
      : [el('option', { value: '', textContent: '（加载中）' })];
    sel.replaceChildren(...opts);
    sel.value = current || (items[0] || '');
  }

  function renderBenchmarkPanel() {
    const running = isBenchmarkRunning(state) || Boolean(state.benchmark.localSingleKey) || batchSubmitting;
    const btnAll = $('btnBenchAll');
    const btnAuto = $('btnBenchAuto');
    if (btnAll) btnAll.disabled = running;
    if (btnAuto) btnAuto.disabled = running;

    const panel = $('benchPanel');
    if (!panel) return;
    const run = state.benchmark.run;
    const singleKey = state.benchmark.localSingleKey;

    if (!run && !singleKey && !state.benchmark.notice) {
      panel.hidden = true;
      return;
    }
    panel.hidden = false;
    panel.classList.toggle('active', running);

    const summaryEl = $('benchSummary');
    const detailEl = $('benchDetail');
    const progress = $('benchProgress');
    const notice = $('benchNotice');

    if (singleKey && (!run || run.status !== 'running')) {
      if (summaryEl) summaryEl.textContent = '单节点测速中';
      if (detailEl) detailEl.textContent = singleKey;
      if (progress) progress.hidden = true;
      if (notice) notice.textContent = state.benchmark.notice || '请求最长等待约一分钟，完成后自动恢复节点与任务状态。';
      return;
    }

    if (!run) {
      if (summaryEl) summaryEl.textContent = batchSubmitting ? '正在创建测速任务…' : '测速';
      if (detailEl) detailEl.textContent = '';
      if (progress) progress.hidden = true;
      if (notice) notice.textContent = state.benchmark.notice || '';
      return;
    }

    const kindText = run.kind === 'single' ? '单节点测速' : '批量测速';
    const total = Number(run.total) || 0;
    const completed = Number(run.completed) || 0;
    if (progress) {
      progress.hidden = false;
      progress.max = Math.max(1, total);
      progress.value = Math.min(completed, Math.max(1, total));
    }

    if (run.status === 'running') {
      if (summaryEl) summaryEl.textContent = `${kindText}进行中`;
      if (detailEl) detailEl.textContent = `${completed}/${total} · 成功 ${run.succeeded ?? 0} · 失败 ${run.failed ?? 0}`;
      let msg = run.current_ip != null ? `当前节点：${formatNodeAddress(run.current_ip, run.current_port ?? 443)}` : '正在准备测速…';
      if (run.auto_pick) msg += ' · 完成后自动选优并保存配置节点';
      if (state.status?.active_benchmark_id) msg += ` · 任务 ${state.status.active_benchmark_id}`;
      if (notice) notice.textContent = msg;
    } else if (run.status === 'failed') {
      if (summaryEl) summaryEl.textContent = `${kindText}任务失败`;
      if (detailEl) detailEl.textContent = `${completed}/${total}`;
      if (notice) notice.textContent = `任务异常终止：${run.error || '未知错误'}`;
    } else {
      const singleResult = run.kind === 'single' ? run.result : null;
      if (summaryEl) summaryEl.textContent = singleResult
        ? (singleResult.status === 'failed' ? '单节点测速完成（未连通）' : '单节点测速成功')
        : `${kindText}已结束`;
      if (detailEl) detailEl.textContent = `共 ${total} · 成功 ${run.succeeded ?? 0} · 失败 ${run.failed ?? 0}`;
      if (progress) { progress.hidden = true; }
      let msg = singleResult
        ? (singleResult.status === 'failed'
          ? `结果：失败（${singleResult.error || '节点不可达或无数据'}）`
          : `结果：${singleResult.speed_mbps ?? '—'} Mbps / ${singleResult.latency_ms ?? '—'} ms`)
        : (run.auto_pick ? '全部测速及自动选优流程已结束，节点结果已保存。' : '全部测速已结束，节点结果已保存。');
      if (run.error) msg += ` · ${run.error}`;
      if (notice) notice.textContent = msg;
    }
  }

  function renderNodes() {
    const items = state.nodes.items || [];
    if ($('navNodeCount')) $('navNodeCount').textContent = String(items.length);
    const body = $('nodeBody');
    if (!body) return;

    const list = sortAndFilterNodes(items, {
      sortKey: state.ui.sortKey,
      sortAsc: state.ui.sortAsc,
      isp: state.ui.filterIsp,
      search: state.ui.search,
    });

    document.querySelectorAll('th.sortable').forEach((th) => {
      const active = th.dataset.sort === state.ui.sortKey;
      th.classList.toggle('sorted', active);
      const ind = th.querySelector('.ind');
      if (ind) ind.textContent = active ? (state.ui.sortAsc ? '▲' : '▼') : '↕';
    });

    const configured = currentNodeLabel();
    const effective = state.engine?.effective_node ?? state.nodes.effective_node ?? '';
    const running = isBenchmarkRunning(state) || Boolean(state.benchmark.localSingleKey) || batchSubmitting;
    const curBenchKey = state.benchmark.currentNodeKey || state.benchmark.localSingleKey;

    if (!list.length) {
      const td = el('td', {
        colspan: 9,
        className: 'empty',
        textContent: items.length ? '当前筛选条件下无匹配节点' : '尚无节点，请输入域名并点击「解析域名」',
      });
      body.replaceChildren(el('tr', {}, td));
      if ($('nodeFoot')) $('nodeFoot').textContent = `节点库共 ${items.length} 个节点 · 配置节点 ${configured || '—'}`;
      return;
    }

    const rows = list.map((n) => {
      const key = nodeKey(n);
      const addr = formatNodeAddress(n.ip, n.port);
      const isConfigured = addr === configured || key === configured;
      const isEffective = addr === effective || key === effective;
      const isBench = Boolean(curBenchKey) && key === curBenchKey;
      const ipCell = el('td', { className: 'num' },
        el('div', {}, n.ip),
        el('span', { className: 'cell-sub' }, `:${n.port}${isEffective ? ' · 实际' : ''}`),
      );
      const benchBtn = el('button', {
        className: 'btn sm',
        type: 'button',
        disabled: running,
        onClick: () => benchOne(n.ip, n.port),
        textContent: isBench ? '测速中…' : '测速',
      });
      const useBtn = el('button', {
        className: 'btn sm',
        type: 'button',
        disabled: isConfigured || running,
        onClick: () => selectNode(n.ip, n.port),
        textContent: isConfigured ? '当前配置' : '设为当前',
      });
      return el('tr', { className: `${isConfigured ? 'cur' : ''}${isBench ? ' bench' : ''}`.trim() },
        ipCell,
        el('td', { textContent: n.region || '—' }),
        el('td', { textContent: n.entry_isp || '—' }),
        el('td', { className: 'num', textContent: n.exit_ip || '—' }),
        el('td', { textContent: n.exit_region || '—' }),
        el('td', { textContent: [n.exit_isp, n.exit_asn].filter(Boolean).join(' · ') || '—' }),
        el('td', { className: 'num', textContent: n.latency_ms == null ? '—' : `${n.latency_ms} ms` }),
        el('td', { className: 'num', textContent: n.speed_mbps == null ? '—' : `${Number(n.speed_mbps).toFixed(1)} Mbps` }),
        el('td', {}, el('div', { className: 'cell-actions' }, benchBtn, useBtn)),
      );
    });
    body.replaceChildren(...rows);

    const measured = items.filter((n) => n.speed_mbps != null || n.latency_ms != null).length;
    if ($('nodeFoot')) {
      $('nodeFoot').textContent = `共 ${items.length} 个节点（显示 ${list.length}） · ${measured} 个已测 · 配置节点 ${configured || '—'} · 实际节点 ${effective || '—'}`;
    }
  }

  return {
    startBatch,
    mount() {
      domAbort = new AbortController();
      const opts = { signal: domAbort.signal };
      $('btnResolve')?.addEventListener('click', resolveDomain, opts);
      $('speedUrlSel')?.addEventListener('change', (e) => selectSpeedUrl(e.target.value), opts);
      $('btnAddSpeedUrl')?.addEventListener('click', addSpeedUrl, opts);
      $('btnDelSpeedUrl')?.addEventListener('click', removeSpeedUrl, opts);
      $('filterIsp')?.addEventListener('change', (e) => { state.ui.filterIsp = e.target.value; renderNodes(); }, opts);
      $('nodeSearch')?.addEventListener('input', (e) => { state.ui.search = e.target.value; renderNodes(); }, opts);
      $('domainInput')?.addEventListener('input', () => { domainDirty = true; }, opts);
      $('btnBenchAll')?.addEventListener('click', () => startBatch(false), opts);
      $('btnBenchAuto')?.addEventListener('click', () => startBatch(true), opts);
      document.querySelectorAll('th.sortable').forEach((th) => {
        th.addEventListener('click', () => {
          const key = th.dataset.sort;
          if (state.ui.sortKey === key) state.ui.sortAsc = !state.ui.sortAsc;
          else { state.ui.sortKey = key; state.ui.sortAsc = key !== 'latency'; }
          renderNodes();
        }, opts);
      });

      if (!domainDirty && state.config && $('domainInput')) {
        $('domainInput').value = state.config.resolve_domain || '';
      }
      renderSpeedUrls();
      renderBenchmarkPanel();
      renderNodes();

      unsubscribe = state.subscribe((s, reason) => {
        if ((reason === 'config' || reason === 'aligned') && !domainDirty && s.config && $('domainInput')) {
          $('domainInput').value = s.config.resolve_domain || '';
        }
        if (reason === 'speedUrls' || reason === 'aligned') renderSpeedUrls();
        if (['nodes', 'status', 'config', 'benchmark', 'aligned'].includes(reason)) {
          renderNodes();
          renderBenchmarkPanel();
        }
      });

      // 运行期间低频兜底刷新任务快照，确保刷新页面或无 SSE 时也能恢复终态
      pollTimer = setInterval(() => {
        if (state.authMode !== 'ready') return;
        if (state.benchmark.run?.status === 'running' || state.status?.active_benchmark_id) {
          sync.fetchStable('benchmark').catch(() => {});
        }
      }, 2500);

      return this.unmount;
    },

    unmount() {
      if (unsubscribe) { unsubscribe(); unsubscribe = null; }
      if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
      if (domAbort) { domAbort.abort(); domAbort = null; }
    },
  };
}

export function mountNodes(ctx) {
  const view = createNodesView(ctx);
  view.mount();
  return view;
}
