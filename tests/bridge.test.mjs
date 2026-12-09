// bridge.js 的**行为**契约：`resolveInvoke()` 的两条回退路径 + 「都不可用」的失败路径。
//
// 为什么单独存在：`settings-page.test.mjs` 只断言「`export function X` 存在」与
// `invoke('open_log')` 这类字面量；真正决定设置页会不会**整体白屏**的是这里——
// `withGlobalTauri` 未启用（只有 `__TAURI_INTERNALS__`），一旦 Tauri 升级改了两者的形状，
// 所有导出函数都会在第一次调用时失败。本文件把「先试全局、再试内部、都没有就给 rejected
// Promise（而不是模块加载期抛错）」这三件事钉成行为断言。
//
// 跑法：`node --test --test-isolation=none tests/bridge.test.mjs`
// 不引 jsdom：只往 `globalThis.window` 上放最小假对象，并在每个用例后还原。
import test from 'node:test';
import assert from 'node:assert/strict';

const bridge = await import('../ui/settings/bridge.js');

/** 在给定的 `window` 形状下执行；结束后必定还原（同一进程里其它测试还要用 globalThis）。 */
async function withWindow(shape, run) {
  const had = Object.prototype.hasOwnProperty.call(globalThis, 'window');
  const prev = globalThis.window;
  try {
    if (shape === undefined) delete globalThis.window;
    else globalThis.window = shape;
    return await run();
  } finally {
    if (had) globalThis.window = prev;
    else delete globalThis.window;
  }
}

/** 记录调用的假 invoke。 */
function recorder(tag) {
  const calls = [];
  const fn = (cmd, args) => {
    calls.push([cmd, args]);
    return `${tag}:${cmd}`;
  };
  return { fn, calls };
}

test('路径一：有 window.__TAURI__.core.invoke 就用它，参数原样直通', async () => {
  const a = recorder('global');
  await withWindow({ __TAURI__: { core: { invoke: a.fn } } }, async () => {
    assert.equal(await bridge.invoke('get_config', { x: 1 }), 'global:get_config');
    assert.deepEqual(a.calls, [['get_config', { x: 1 }]]);
  });
});

test('路径一优先：两条路径都在时必须用 __TAURI__.core，不得落到 internals', async () => {
  const a = recorder('global');
  const b = recorder('internals');
  await withWindow({
    __TAURI__: { core: { invoke: a.fn } },
    __TAURI_INTERNALS__: { invoke: b.fn },
  }, async () => {
    assert.equal(await bridge.invoke('set_config', { patch: {} }), 'global:set_config');
    assert.deepEqual(a.calls, [['set_config', { patch: {} }]]);
    assert.deepEqual(b.calls, [], '有全局路径时不得同时调用内部路径（否则一次设置会写两遍）');
  });
});

test('路径二：只有 window.__TAURI_INTERNALS__.invoke 时回退到它（withGlobalTauri 未启用的真实形态）', async () => {
  const b = recorder('internals');
  await withWindow({ __TAURI_INTERNALS__: { invoke: b.fn } }, async () => {
    assert.equal(await bridge.invoke('reload_main', { url: null }), 'internals:reload_main');
    assert.deepEqual(b.calls, [['reload_main', { url: null }]]);
  });
});

test('路径二同样覆盖：__TAURI__ 存在但 core.invoke 不是函数（形状被改）时回退', async () => {
  const b = recorder('internals');
  await withWindow({
    __TAURI__: { core: { invoke: 'not-a-function' } },
    __TAURI_INTERNALS__: { invoke: b.fn },
  }, async () => {
    assert.equal(await bridge.invoke('open_log'), 'internals:open_log');
    assert.deepEqual(b.calls, [['open_log', undefined]]);
  });
});

test('路径三（都没有）：返回 rejected Promise，绝不模块加载期抛错、也不同步抛', async () => {
  for (const shape of [undefined, {}, { __TAURI__: {} }, { __TAURI__: { core: {} }, __TAURI_INTERNALS__: {} }]) {
    await withWindow(shape, async () => {
      let pending;
      // 同步不抛：调用方在 boot()/commit() 里直接调它，同步抛会穿透 .catch() 变成白屏
      assert.doesNotThrow(() => { pending = bridge.invoke('set_config'); });
      assert.ok(pending instanceof Promise, '必须返回 Promise（由调用方 catch 后显示到界面）');
      await assert.rejects(pending, (err) => {
        assert.ok(err instanceof Error);
        assert.match(err.message, /IPC 桥不可用/);
        assert.match(err.message, /set_config/, '错误信息必须带上命令名，排障时才知道是哪一条');
        assert.match(err.message, /__TAURI_INTERNALS__/, '必须点明缺的是哪条路径');
        return true;
      });
    });
  }
});

test('invoke 的返回值统一包成 Promise（宿主返回同步值时也一样）', async () => {
  await withWindow({ __TAURI__: { core: { invoke: () => 42 } } }, async () => {
    const p = bridge.invoke('get_page_state');
    assert.ok(p instanceof Promise);
    assert.equal(await p, 42);
  });
});

test('宿主 invoke 返回 rejected Promise 时原样透传（错误不被吞、不被改写）', async () => {
  const boom = new Error('ACL 拒绝：allow-set-config 未授予');
  await withWindow({ __TAURI__: { core: { invoke: () => Promise.reject(boom) } } }, async () => {
    await assert.rejects(bridge.invoke('set_config'), (err) => {
      assert.equal(err, boom, '必须是同一个错误对象（堆栈指向宿主侧，不再套一层）');
      return true;
    });
  });
});

test('逐个导出函数 → 精确命令名与参数形状（Tauri 升级后第一时间能看出哪条断了）', async () => {
  const a = recorder('cmd');
  const cases = [
    ['getConfig', [], 'get_config', undefined],
    ['setConfig', [{ shell: { injectEnabled: true } }], 'set_config', { patch: { shell: { injectEnabled: true } } }],
    ['reloadMain', [undefined], 'reload_main', { url: null }],
    ['reloadMain', ['https://nas.example/'], 'reload_main', { url: 'https://nas.example/' }],
    ['openConfigDir', [], 'open_config_dir', undefined],
    ['openCompliance', ['license'], 'open_compliance', { kind: 'license' }],
    ['openCompliance', ['notice'], 'open_compliance', { kind: 'notice' }],
    ['resetConfig', ['general'], 'reset_config', { scope: 'general' }],
    ['openUrl', ['https://github.com/eafenzhang/fnos-desktop'], 'open_url', { url: 'https://github.com/eafenzhang/fnos-desktop' }],
    ['getPageState', [], 'get_page_state', undefined],
    ['getPageReport', [], 'get_page_report', undefined],
    // camelCase：Rust 的 `data_base64` 在 JS 侧必须写成 `dataBase64`
    ['importWallpaper', ['login.png', 'QUJD'], 'import_wallpaper', { name: 'login.png', dataBase64: 'QUJD' }],
    ['getLocalStore', [], 'get_local_store', undefined],
    ['setLocalStore', [{ updateCheckState: '{"a":1}' }], 'set_local_store', { patch: { updateCheckState: '{"a":1}' } }],
    ['requestAppItems', [], 'request_app_items', undefined],
    ['openLog', [], 'open_log', undefined],
    ['restartApp', [], 'restart_app', undefined],
    ['testConnection', ['https://192.168.1.10:5666'], 'test_connection', { url: 'https://192.168.1.10:5666' }],
    ['exportDiagnostics', [], 'export_diagnostics', undefined],
    ['getUpdateState', [], 'get_update_state', undefined],
    ['startUpdateCheck', [], 'start_update_check', undefined],
    ['installUpdate', [], 'install_update', undefined],
  ];
  await withWindow({ __TAURI__: { core: { invoke: a.fn } } }, async () => {
    for (const [fnName, args, cmd, expectedArgs] of cases) {
      assert.equal(typeof bridge[fnName], 'function', `bridge 必须导出 ${fnName}`);
      await bridge[fnName](...args);
      const [gotCmd, gotArgs] = a.calls[a.calls.length - 1];
      assert.equal(gotCmd, cmd, `${fnName} 应调用 ${cmd}`);
      if (expectedArgs === undefined) {
        assert.equal(gotArgs, undefined, `${fnName} 不带参数时不得传空对象`);
      } else {
        assert.deepEqual(gotArgs, expectedArgs, `${fnName} 的参数形状不对`);
      }
    }
    assert.equal(a.calls.length, cases.length, '每次导出调用必须恰好一次 IPC');
  });
});
