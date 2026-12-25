// DOM 与格式化工具：动态文本一律走 textContent，不拼接 HTML。

export function $(id) {
  return document.getElementById(id);
}

export function clearNode(node) {
  if (node && typeof node.replaceChildren === 'function') node.replaceChildren();
}

export function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null) continue;
    if (k === 'class' || k === 'className') node.className = v;
    else if (k === 'text' || k === 'textContent') node.textContent = String(v);
    else if (k === 'dataset') {
      for (const [dk, dv] of Object.entries(v)) node.dataset[dk] = String(dv);
    } else if (k.startsWith('on') && typeof v === 'function') {
      node.addEventListener(k.slice(2).toLowerCase(), v);
    } else if (k in node && k !== 'list' && k !== 'form') {
      node[k] = v;
    } else {
      node.setAttribute(k, String(v));
    }
  }
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    if (child instanceof Node) node.appendChild(child);
    else node.appendChild(document.createTextNode(String(child)));
  }
  return node;
}

export function setSwitch(elm, on) {
  if (!elm) return;
  const active = Boolean(on);
  elm.classList.toggle('on', active);
  elm.setAttribute('aria-checked', active ? 'true' : 'false');
}

export function escapeHtml(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function fmtRate(bytesPerSec) {
  const n = Number(bytesPerSec) || 0;
  if (n >= 1073741824) return [(n / 1073741824).toFixed(2), 'GB/s'];
  if (n >= 1048576) return [(n / 1048576).toFixed(2), 'MB/s'];
  if (n >= 1024) return [(n / 1024).toFixed(1), 'KB/s'];
  return [String(Math.max(0, Math.round(n))), 'B/s'];
}

export function fmtTotal(bytes) {
  const n = Number(bytes) || 0;
  if (n >= 1073741824) return [(n / 1073741824).toFixed(2), 'GB'];
  if (n >= 1048576) return [(n / 1048576).toFixed(1), 'MB'];
  if (n >= 1024) return [(n / 1024).toFixed(1), 'KB'];
  return [String(Math.max(0, Math.round(n))), 'B'];
}

export function fmtClock(iso) {
  const d = iso ? new Date(iso) : new Date();
  if (Number.isNaN(d.getTime())) return String(iso || '');
  const p = (n) => String(n).padStart(2, '0');
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

export function fmtDateTime(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return String(iso);
  return d.toLocaleString();
}

let toastTimer = null;

export function toast(message, durationMs = 2800) {
  const target = $('toast');
  if (!target) return;
  target.textContent = String(message ?? '');
  target.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => target.classList.remove('show'), durationMs);
}

export function describeError(err) {
  if (!err) return '未知错误';
  if (err.code === 'benchmark_running') return '测速正在进行中，请等待当前测速结束';
  if (err.code === 'config_conflict') return '配置已被其他操作更新（版本冲突），请刷新后重试';
  if (err.code === 'no_nodes_to_benchmark') return '没有可测速的节点';
  if (err.code === 'invalid_speed_url') return '测速链接无效：需为小写 http/https、无空白或认证信息且不超过 2048 字符';
  if (err.code === 'speed_url_not_found') return '该测速链接已不存在';
  return err.detail || err.message || String(err);
}
