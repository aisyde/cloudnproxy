import test from 'node:test';
import assert from 'node:assert/strict';

import { createAppState } from '../js/state.js';

function cfg(overrides = {}) {
  return { listen_port: 10801, log_level: 'info', revision: 5, ...overrides };
}

test('配置到达 snapshot 时只更新 latestServerRevision，不改已编辑表单的 formBaseRevision', () => {
  const state = createAppState();
  state.applyConfigSnapshot(cfg());
  assert.equal(state.formBaseRevision, 5);
  assert.equal(state.latestServerRevision, 5);

  state.setDirtyField('listen_port', 10802);
  state.applyConfigSnapshot(cfg({ listen_port: 10882, revision: 7 }));
  assert.equal(state.formBaseRevision, 5, 'dirty 后服务端更新不得移动提交基准');
  assert.equal(state.latestServerRevision, 7);
  assert.equal(state.config.listen_port, 10802, '本地编辑值保持');
  assert.equal(state.serverConfig.listen_port, 10882);
});

test('非配置响应的全局 revision 不污染 formBaseRevision 与 latestServerRevision', () => {
  const state = createAppState();
  state.applyConfigSnapshot(cfg());
  state.advanceRevision(99);
  assert.equal(state.revision, 99);
  assert.equal(state.formBaseRevision, 5);
  assert.equal(state.latestServerRevision, 5);
});

test('clearDirtyFields 回到最新服务端基准', () => {
  const state = createAppState();
  state.applyConfigSnapshot(cfg());
  state.setDirtyField('listen_port', 10802);
  state.applyConfigSnapshot(cfg({ revision: 7 }));
  assert.equal(state.formBaseRevision, 5);
  state.clearDirtyFields();
  assert.equal(state.formBaseRevision, 7);
});
