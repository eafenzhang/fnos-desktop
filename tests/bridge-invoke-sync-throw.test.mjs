// `bridge.invoke` 的不变式（架构师裁定 2026-12-09）：**一定返回 Promise**。
//   · 宿主实现同步抛错时，不得把异常穿透给调用方（否则 `app.js` 的 boot 会白屏）；
//   · 异步 reject 必须原样透传同一个错误对象（调用方按 e.message 显示的错误文案不变）。
//
// 这两条锁独立成文件：本分支从 main 起，而 `tests/bridge.test.mjs` 目前只存在于
// docs 分支（尚未进 main），不复制别人的整份测试文件，避免同名路径冲突。
import test from 'node:test';
import assert from 'node:assert/strict';

const bridge = await import('../ui/settings/bridge.js');

/** 装一份假的宿主：`invoke` 的行为由每个用例决定（不碰真实 Tauri）。 */
function withWindow(impl) {
  globalThis.window = { __TAURI_INTERNALS__: { invoke: impl } };
  return () => { delete globalThis.window; };
}

test('invoke：宿主同步抛错也返回 rejected Promise，不穿透给调用方', async () => {
  const boom = new Error('sync boom');
  const restore = withWindow(() => { throw boom; });
  try {
    let p;
    assert.doesNotThrow(() => { p = bridge.invoke('sync_throw_cmd'); }, '同步异常不得穿透 invoke()');
    assert.ok(p instanceof Promise, '必须返回 Promise');
    await assert.rejects(p, (e) => e === boom, '必须是同一个错误对象');
  } finally {
    restore();
  }
});

test('invoke：异步 reject 原样透传（同一错误对象，不包装）', async () => {
  const boom = new Error('async boom');
  const restore = withWindow(() => Promise.reject(boom));
  try {
    await assert.rejects(bridge.invoke('async_reject_cmd'), (e) => e === boom, '不得包装错误对象');
  } finally {
    restore();
  }
});
