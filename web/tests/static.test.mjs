import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, existsSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const webDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function walk(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, out);
    else out.push(full);
  }
  return out;
}

test('index.html 只通过 type=module 引用 main.js 且无内联脚本，引用的本地静态文件存在', () => {
  const html = readFileSync(path.join(webDir, 'index.html'), 'utf8');
  const scripts = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)];
  assert.ok(scripts.length >= 1);
  for (const [, attrs, body] of scripts) {
    assert.match(attrs, /type=["']module["']/);
    assert.match(attrs, /src=["'][^"']+["']/);
    assert.equal(body.trim(), '', '不允许内联脚本');
  }
  assert.doesNotMatch(html, /onclick\s*=/i);

  const refs = [...html.matchAll(/(?:src|href)=["'](\.\/[^"']+)["']/g)].map((m) => m[1]);
  for (const ref of refs) {
    if (ref === 'data:,') continue;
    assert.ok(existsSync(path.join(webDir, ref)), `缺少引用文件 ${ref}`);
  }

  const mainSrc = readFileSync(path.join(webDir, 'js/main.js'), 'utf8');
  assert.match(mainSrc, /runtime-config\.js/);
  const runtime = readFileSync(path.join(webDir, 'runtime-config.js'), 'utf8');
  assert.match(runtime, /window\.__CLOUDNPROXY_CONFIG__\s*=\s*\{\s*api_base_url:\s*"\/api\/v1"\s*\}/);
});

test('web/js 无 Tauri、旧 RPC/事件、原生 EventSource、token 查询参数或 innerHTML 写入', () => {
  const files = walk(path.join(webDir, 'js')).filter((f) => f.endsWith('.js'));
  assert.ok(files.length >= 12);
  for (const file of files) {
    const src = readFileSync(file, 'utf8');
    const rel = path.relative(webDir, file);
    assert.doesNotMatch(src, /__TAURI__|isTauri|\/api\/rpc/, `${rel} 含旧通道引用`);
    assert.doesNotMatch(src, /new\s+EventSource|EventSource\s*\(/, `${rel} 使用了原生 EventSource`);
    assert.doesNotMatch(src, /\.innerHTML\s*=/, `${rel} 使用了 innerHTML 赋值`);
    assert.doesNotMatch(src, /\/api\/events['"`]/, `${rel} 引用了旧 SSE 端点`);
    assert.doesNotMatch(src, /config_path|autostart|start_minimized|close_to_tray/, `${rel} 残留桌面配置字段`);
  }
});

test('全部所需模块文件存在且节点全部测速包装为显式 auto_pick=false', () => {
  const required = [
    'js/api.js', 'js/connection.js', 'js/events.js', 'js/sync.js', 'js/state.js', 'js/util.js', 'js/main.js', 'js/core.js',
    'js/views/overview.js', 'js/views/nodes.js', 'js/views/connection.js', 'js/views/logs.js', 'js/views/settings.js',
    'css/style.css', 'runtime-config.js', 'index.html',
  ];
  for (const rel of required) assert.ok(existsSync(path.join(webDir, rel)), `缺少 ${rel}`);

  const html = readFileSync(path.join(webDir, 'index.html'), 'utf8');
  assert.match(html, /id="connectionForm"[^>]*hidden/);
  assert.match(html, /id="backendAddress"/);
  assert.match(html, /<option value="auto">自适应 TLS（默认）<\/option>/);
  assert.match(html, /<option value="on">/);
  assert.match(html, /<option value="off">/);

  const nodesSrc = readFileSync(path.join(webDir, 'js/views/nodes.js'), 'utf8');
  assert.match(nodesSrc, /addEventListener\('click',\s*\(\)\s*=>\s*startBatch\(false\)/);
  assert.match(nodesSrc, /addEventListener\('click',\s*\(\)\s*=>\s*startBatch\(true\)/);
});
