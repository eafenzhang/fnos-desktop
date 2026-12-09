# 裁定备忘：`bridge.js` 的 invoke 同步抛错（2026-12-09）

> 作者：架构师。性质：**裁定**（测试工程师提问，架构师拍板）。不是契约文档，是决策记录。
> 对象：`ui/settings/bridge.js:36` `return Promise.resolve(fn(cmd, args));`
> 提问人：测试工程师（本轮 bridge 行为测试时发现）。快照：0.5.2 / HEAD `c6cdf11`。

---

## 1. 问题

```js
export function invoke(cmd, args) {
  const fn = resolveInvoke();
  if (!fn) return Promise.reject(new Error('IPC 桥不可用：…'));   // 已处理"没有桥"
  return Promise.resolve(fn(cmd, args));                          // ← 若 fn 同步抛，异常同步穿透
}
```

`fn(cmd, args)` 在 `Promise.resolve(...)` 之前求值；若它**同步抛错**，`invoke()` 会同步抛，而不是返回 rejected Promise。

## 2. 真实 Tauri 行为（读码 + 版本事实）

- `tauri.conf.json` **没有** `withGlobalTauri`，所以设置窗里通常只有 `__TAURI_INTERNALS__`。
- Tauri 2.12 的 `__TAURI_INTERNALS__.invoke` 由 core 脚本定义，是 **async 函数** → 永远返回 Promise；命令不存在 / ACL 拒绝都表现为 **rejection**，不会同步抛。
- `__TAURI__.core.invoke`（仅 `withGlobalTauri` 时存在）同样是对同一实现的包装。
- 因此**同步抛只可能来自**：① 未来版本把 API 换成同步实现；② 非 Tauri 环境注入了会同步抛的 shim；③ `transformCallback` 类内部异常。

## 3. 影响面（为什么它是低风险，但不是零）

| 路径 | 同步抛会怎样 | 严重度 |
|---|---|---|
| 模块加载期 | **不会发生**——`resolveInvoke()` 返回 null 时已走 `Promise.reject`，且模块顶层不调 `invoke` | 无 |
| async 函数内 `await api.x()` | `throw` 在 async 函数体内 → 自动变成 rejection，`try/catch` 照常捕获 | 无 |
| 非 async 的事件回调里直接 `api.x().then(...)` | 同步抛会穿透到 `window.onerror`，`.then/.catch` 不执行；若按钮此前 `disabled = true`，可能永久卡住 | 低（当前多数调用点有 try/catch） |
| `Promise.all([api.a(), api.b()])` | 求值阶段就抛，整组不返回 | 低 |

**今天不是 bug**：Tauri 的 invoke 是 async 的，现状跑得通（193 项契约测试含 bridge 8 项）。

## 4. 裁定：**收**（包 try/catch 转 rejected Promise）

理由：

1. **把不变式补全**。`bridge.js:26` 的注释已经承诺"不在模块加载时抛，改为 rejected Promise，由调用方 catch"。但这条承诺只覆盖"没有桥"，不覆盖"桥抛错"。补上之后，`invoke()` 的契约可以写成一句**无条件**的话：**它永远不同步抛**。
2. **成本 3 行、零行为变化**。正常路径仍返回同一个 Promise（`Promise.resolve(p)` 返回 `p` 本身）；错误对象原样传递，不吞栈、不改文案。
3. **可锁**。这是那种"未来升级 Tauri 才会踩、踩了极难查（按钮卡死 / 白屏）"的边界，正好适合一条行为锁。

**精确改法**（只改 `bridge.js:36` 一处）：

```js
return (() => {
  try { return Promise.resolve(fn(cmd, args)); }
  catch (e) { return Promise.reject(e); }
})();
```

**要加的锁**（`tests/bridge.test.mjs`，现有 8 项之外新增 2 项）：

1. 给 `__TAURI_INTERNALS__.invoke` 换成**同步抛**的假函数 → `invoke()` 本身不抛、返回 thenable，且 rejection 与原错误**同一个对象**（`assert.rejects` + 身份比较）。
2. 回归：异步 reject 仍原样透传（现有断言，不要改）。

## 5. 不做

- 不加超时 / 重试 / 自动重连（会把"桥坏了"变成"偶发变慢"，更难排障）。
- 不改错误文案（`IPC 桥不可用：…` 已被测试锁住）。
- 不改 `resolveInvoke()` 的优先级（先 `__TAURI__` 后 `__TAURI_INTERNALS__`，已被 4 条测试钉住）。
- 不加全局 `unhandledrejection` 兜底（那是设置页 boot 的展示策略，另立一轮）。

## 6. 优先级与归属

**P2 / 前端开发 / 独立小 PR**：与"文档事实对齐"不混在一个提交里（后者只动文本，这条动 JS，评审口径不同）。合并前必须：`node --test --test-isolation=none` 全绿（193 → 195），`bridge.test.mjs` 新增 2 项通过。
