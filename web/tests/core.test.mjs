import test from 'node:test';
import assert from 'node:assert/strict';

import {
  normalizeApiBase, formatNodeAddress, nodeKey, applyNodeUpdated, sortAndFilterNodes,
  sanitizeConfigPatch, mergeConfigSnapshot, mergeLogEntries, filterLogs, normalizeLogLine,
  backoffDelayMs, RECONNECT_BASES_MS, validatePassword, isValidSpeedUrl, nodeResultPatch,
} from '../js/core.js';

test('normalizeApiBase 规范化合法前缀并拒绝危险协议与非法地址', () => {
  assert.equal(normalizeApiBase(undefined), '/api/v1');
  assert.equal(normalizeApiBase(''), '/api/v1');
  assert.equal(normalizeApiBase('/api/v1/'), '/api/v1');
  assert.equal(normalizeApiBase('https://api.example.com/api/v1/'), 'https://api.example.com/api/v1');
  assert.equal(normalizeApiBase('https://api.example.com'), 'https://api.example.com');
  assert.equal(normalizeApiBase('./api/v1'), './api/v1');
  assert.throws(() => normalizeApiBase('javascript:alert(1)'));
  assert.throws(() => normalizeApiBase('data:text/html,hi'));
  assert.throws(() => normalizeApiBase('//evil.example/api/v1'));
  assert.throws(() => normalizeApiBase('/api\\evil'));
  assert.throws(() => normalizeApiBase('https://user:pass@api.example.com/api/v1'));
  assert.throws(() => normalizeApiBase('http://api.example.com/api/v1', 'https://console.example.com'));
  assert.equal(normalizeApiBase('http://127.0.0.1:10110/api/v1/', 'http://127.0.0.1:10110'), 'http://127.0.0.1:10110/api/v1');
});

test('节点地址格式化、IPv6 与 ip+port 唯一键精确更新', () => {
  assert.equal(formatNodeAddress('1.2.3.4', 443), '1.2.3.4:443');
  assert.equal(formatNodeAddress('2001:db8::1', 8443), '[2001:db8::1]:8443');
  assert.notEqual(nodeKey('1.1.1.1', 443), nodeKey('1.1.1.1', 8443));
  const items = [
    { ip: '1.1.1.1', port: 443, speed_mbps: 10 },
    { ip: '1.1.1.1', port: 8443, speed_mbps: 20 },
  ];
  const next = applyNodeUpdated(items, { ip: '1.1.1.1', port: 8443, speed_mbps: 99 });
  assert.equal(next.length, 2);
  assert.equal(next[0].speed_mbps, 10);
  assert.equal(next[1].speed_mbps, 99);
});

test('节点排序与过滤不把未测节点排到延迟最前', () => {
  const list = [
    { ip: 'b', latency_ms: null, speed_mbps: null, entry_isp: '联通' },
    { ip: 'a', latency_ms: 20, speed_mbps: 5, entry_isp: '电信' },
    { ip: 'c', latency_ms: 50, speed_mbps: 50, entry_isp: '电信' },
  ];
  const byLat = sortAndFilterNodes(list, { sortKey: 'latency', sortAsc: true });
  assert.deepEqual(byLat.map((n) => n.ip), ['a', 'c', 'b']);
  const bySpeed = sortAndFilterNodes(list, { sortKey: 'speed', sortAsc: false, isp: '电信' });
  assert.deepEqual(bySpeed.map((n) => n.ip), ['c', 'a']);
  assert.equal(sortAndFilterNodes(list, { search: 'b' }).length, 1);
});

test('配置 PATCH 过滤只写/非配置字段并正确处理 t5_auth 三态', () => {
  const patch = sanitizeConfigPatch({
    listen_port: '10808',
    allow_lan: true,
    speed_url: 'https://bad',
    speed_urls: ['https://bad'],
    nodes: [1],
    configured_node: '1.2.3.4:443',
    revision: 99,
    t5_auth_configured: true,
    null_field: null,
    t5_auth: 'secret-token',
  });
  assert.deepEqual(patch, { listen_port: 10808, allow_lan: true, t5_auth: 'secret-token' });
  assert.deepEqual(sanitizeConfigPatch({ t5_auth: null }), { t5_auth: null });
  assert.deepEqual(sanitizeConfigPatch({ t5_auth: '' }), {});
  assert.deepEqual(sanitizeConfigPatch({ t5_auth: null }), { t5_auth: null });
});

test('mergeConfigSnapshot 更新 clean 字段、保留 dirty 并标注重叠冲突', () => {
  const prevServer = { listen_port: 1080, max_conns: 10, fake_host: 'old' };
  const dirty = { listen_port: 9000 };
  const nextServer = { listen_port: 1081, max_conns: 20, fake_host: 'new', revision: 8, configured_node: '2.2.2.2:443' };
  const { config, conflicts } = mergeConfigSnapshot(prevServer, nextServer, dirty);
  assert.equal(config.listen_port, 9000);
  assert.equal(config.max_conns, 20);
  assert.equal(config.fake_host, 'new');
  assert.equal(config.configured_node, '2.2.2.2:443');
  assert.deepEqual(conflicts, ['listen_port']);

  const cleanOnly = mergeConfigSnapshot(prevServer, nextServer, {});
  assert.equal(cleanOnly.config.listen_port, 1081);
  assert.deepEqual(cleanOnly.conflicts, []);
});

test('日志规范化、timestamp+level+message 去重与大小写不敏感过滤', () => {
  assert.deepEqual(normalizeLogLine({ timestamp: '2026-12-25T08:00:00Z', level: 'warn', message: 'hi' }), {
    timestamp: '2026-12-25T08:00:00Z', level: 'WARN', message: 'hi',
  });
  const snap = [
    { timestamp: '2026-12-25T08:00:01Z', level: 'INFO', message: 'b' },
    { timestamp: '2026-12-25T08:00:00Z', level: 'ERROR', message: 'a' },
  ];
  const sse = [{ timestamp: '2026-12-25T08:00:01Z', level: 'info', message: 'b' }, { timestamp: '2026-12-25T08:00:02Z', level: 'WARN', message: 'c' }];
  const merged = mergeLogEntries(snap, sse, 2000);
  assert.equal(merged.length, 3);
  assert.equal(merged[0].message, 'a');
  assert.equal(filterLogs(merged, { level: 'warn' }).length, 1);
  assert.equal(filterLogs(merged, { level: 'info' })[0].message, 'b');
  assert.equal(filterLogs(merged, { q: 'A' }).length, 1);
});

test('重连退避序列为 1/2/4/8/15/30 秒并叠加非负抖动', () => {
  const expected = [1000, 2000, 4000, 8000, 15000, 30000, 30000];
  expected.forEach((base, i) => {
    assert.equal(backoffDelayMs(i, 0, () => 0), base);
    const jittered = backoffDelayMs(i, 0.2, () => 0.5);
    assert.ok(jittered >= base && jittered <= base * 1.2);
  });
  assert.deepEqual(RECONNECT_BASES_MS, [1000, 2000, 4000, 8000, 15000, 30000]);
});

test('密码与测速链接校验', () => {
  assert.ok(validatePassword('short'));
  assert.ok(validatePassword('12345678'));
  assert.ok(validatePassword('abcd1234') === null);
  assert.ok(isValidSpeedUrl('https://example.com/1.bin'));
  assert.equal(isValidSpeedUrl('ftp://example.com'), false);
  assert.equal(isValidSpeedUrl('https://example.com/' + 'a'.repeat(2050)), false);
  assert.equal(nodeResultPatch({ latency_ms: 5, speed_mbps: null }, { latency_ms: 1 }).speed_mbps, null);
});

test('validatePassword 按 Unicode 码点计 8–128 且只对原串 ASCII 纯数字拒绝', () => {
  // 5 个码点但 UTF-16 长度 9：必须拒绝
  assert.ok(validatePassword('😀😀😀😀a'));
  // 65 个 emoji：UTF-16 长度 130，但码点数 65：必须通过
  assert.equal(validatePassword('😀'.repeat(65)), null);
  assert.equal(validatePassword('😀'.repeat(128)), null);
  assert.ok(validatePassword('😀'.repeat(129)));
  // 空格 + 8 位数字：原串不是纯数字，本地不拦截（交后端判定）
  assert.equal(validatePassword(' 12345678'), null);
  assert.equal(validatePassword('12345678 '), null);
  assert.ok(validatePassword('12345678'));
  assert.equal(validatePassword('  abcdefg  '), null);
});

test('isValidSpeedUrl 精确 scheme、拒绝空白/控制符/认证信息并按字符计长', () => {
  assert.equal(isValidSpeedUrl('https://example.com/a?x=1'), true);
  assert.equal(isValidSpeedUrl('http://127.0.0.1:10110/speed'), true);
  assert.equal(isValidSpeedUrl('http://[2001:db8::1]:8080/file.bin'), true);
  assert.equal(isValidSpeedUrl('https://[::1]/ok'), true);

  assert.equal(isValidSpeedUrl('HTTPS://example.com/a'), false);
  assert.equal(isValidSpeedUrl('Http://example.com/a'), false);
  assert.equal(isValidSpeedUrl(' https://example.com/a'), false);
  assert.equal(isValidSpeedUrl('https://example.com/a '), false);
  assert.equal(isValidSpeedUrl('https://example.com/a b'), false);
  assert.equal(isValidSpeedUrl('https://example.com/a\tb'), false);
  assert.equal(isValidSpeedUrl('https://example.com/\u0007bell'), false);
  assert.equal(isValidSpeedUrl('https://example.com/\u007f'), false);
  assert.equal(isValidSpeedUrl('https://user@example.com/a'), false);
  assert.equal(isValidSpeedUrl('https://user:pass@example.com/a'), false);
  assert.equal(isValidSpeedUrl('https://'), false);
  assert.equal(isValidSpeedUrl('https://user@/path'), false);
  assert.equal(isValidSpeedUrl(''), false);
  assert.equal(isValidSpeedUrl(null), false);

  const prefix = 'https://example.com/';
  assert.equal(isValidSpeedUrl(prefix + 'a'.repeat(2048 - prefix.length)), true);
  assert.equal(isValidSpeedUrl(prefix + 'a'.repeat(2048 - prefix.length + 1)), false);
  // emoji 路径按码点数计 2048，即使 UTF-16 长度接近 4076 也通过；2049 码点拒绝
  assert.equal(isValidSpeedUrl(prefix + '😀'.repeat(2048 - prefix.length)), true);
  assert.equal(isValidSpeedUrl(prefix + '😀'.repeat(2048 - prefix.length + 1)), false);
});
