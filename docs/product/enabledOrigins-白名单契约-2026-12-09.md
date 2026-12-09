# `mods.enabledOrigins` 白名单 UI 契约（2026-12-09）

> 作者：架构师。性质：**契约**（定形状与交互序列，不写实现）。
> 读者：前端（要做「白名单列表」UI）、后端（下一轮决定是否补 host 形状校验）、测试（锁怎么写）。
> 快照：0.5.2 / HEAD `c6cdf11`，行号按 LF。**本轮不改代码**。

---

## 0. 结论

- `enabledOrigins` 是**唯一事实来源**；没有第二份白名单，也没有"按站点开关"的持久化副本。
- `set_config` 的合并语义决定了**所有写操作都必须发完整数组**：对象是深合并，**数组是整体替换**（`commands.rs:728-741` 的 `(b, p) => *b = p`）。
- `nasUrl` 的 origin 会在每次 `normalize()` 被**自动并入**（`config.rs:1108-1120`），所以它在列表里是**不可删**的；`homeUrl` 的 origin 不进列表但闸门放行（`commands.rs:2141`）——两者都属于"强制放行"。
- **代价必须写进 UI**：任何白名单改动都会改 `shell_origins` → `needsReload` → 重建主窗口 → **当前所有标签页关闭、回到桌面根**（`commands.rs:4252-4273` 只建 main + titlebar，不恢复会话）。
- 非法输入**前端必须挡**：宿主只做 trim/小写/去重（`config.rs:1033-1045`），而闸门会对条目重新 `Url::parse` 取 origin（`commands.rs:2146-2149`）。所以 `javascript:` / `file:` / 解析失败**存得进去、永不命中**（静默）；带路径/端口/大小写反而会被规范化后命中。唯一必须拦的"会生效但有害"输入是**带 userinfo 的 URL**（凭据会明文写进 `config.json`）。
- 本轮不做：host 侧形状校验、删除确认弹窗、批量导入。

---

## 1. 数据形状

```jsonc
// config.json
{ "mods": { "enabledOrigins": ["https://nas.local:5666", "https://app.example.com"] } }
```

- 元素是 **origin**（`scheme://host[:port]`），不是 URL：**不含路径、查询、片段、userinfo、尾斜杠**。
- `scheme` 只允许 `http` / `https`（`originOf` 为 `javascript:` / `file:` / `data:` 返回空串）。
- 存储形态：小写 `scheme` + 小写 host（`config.rs:1038` 强制 `to_ascii_lowercase`）；默认端口（`:80`/`:443`）由 `Url::origin()` 剥掉（`config.rs:441-449`）。
- 宿主每次保存都会**再 normalize 一遍**并把结果回给设置页（`set_config` 返回 `ConfigView`）——**显示值必须取返回值，不要用本地数组回显**。

---

## 2. 写入语义：为什么只能「整数组替换」

`commands.rs:728-741`：

```rust
match (base, patch) {
    (Value::Object(b), Value::Object(p)) => { … 递归，`null` 删键 … }
    (b, p) => *b = p,          // ← 数组走这里：整体替换
}
```

推论（这是本契约最容易被写错的地方）：

| 意图 | **正确**调用形状 | 错误写法与后果 |
|---|---|---|
| 新增一条 | `set_config({ mods: { enabledOrigins: [...current, o] } })` | 只传 `[o]` → 覆盖成一条，其余全丢 |
| 删除一条 | `...current.filter(x => x !== o)` 后整数组写回 | 传 `null` → **删掉整个键**，回到默认 `[]` |
| 清空 | `set_config({ mods: { enabledOrigins: [] } })` | 传 `{}` 或省略 → 什么都不改（对象深合并会保留旧值） |
| 改大小写 | 不需要：宿主会小写化；重复写同一 origin 会被去重 | — |

> 清空后**不是真空**：若 `nasUrl` 有效，`normalize` 会立刻把它的 origin 加回来（§3）。

---

## 3. 与 `nasUrl` / `homeUrl` 的关系

| 来源 | 是否在列表里 | 能否关 | 依据 |
|---|---|---|---|
| `nasUrl` 的 origin | **会**（每次保存自动并入，幂等） | **不能** | `config.rs:1108-1120`；`any(|o| o.eq_ignore_ascii_case(&origin))` 去重 |
| `homeUrl` 的 origin（默认 `https://fnos.net`） | **不会**（不进配置） | **不能** | `commands.rs:2141` 在 `shell_origins` 里另行加入 |
| 用户在列表/开关里加的其他 origin | 会 | 能 | 本契约 |

**因此列表 UI 必须**：
1. 渲染 `enabledOrigins` 的每一项；
2. 额外渲染两行"强制放行"（`nasUrl` / `homeUrl` 的 origin，若不在数组里），标记 `forced`，**无删除按钮**；
3. 删除一个 forced origin 的请求直接拒绝（不调 `set_config`），并说明"由桌面地址/官网入口自带放行"。

现成判据可复用：`settings-page.js:674 configForcedOrigins(config)` 已把 `nasUrl` + `homeUrl` 两个 origin 算成强制集合，`renderSiteToggle`（`770-790`）已按它置灰。

---

## 4. 删掉「当前正在访问的 origin」会发生什么（必须写进 UI）

时序（读码，**未实机验证**）：

1. `set_config` → `payload_changed` 为真（`shell_origins` 变了，`commands.rs:782-786`）→ 返回 `needsReload: true`；
2. 设置页 `commitPatch` 调 `reloadMain(null)`（`settings-page.js:509-516`）；
3. `recreate_main_window` 销毁主窗口并按 `resolve_main_url`（`nasUrl` → `homeUrl` → 默认）重建（`commands.rs:4252-4264`）——**所有 `tab-N` / `popup-*` 随父窗口销毁，不恢复会话**；重建后的主标签落在桌面地址/官网，不是原来的应用页；
4. 被删 origin 的两个分支：
   - 若它只是某个**应用标签**的 origin：标签直接消失，重建后回到桌面根，不会看到"未注入"的页面（用户感知是"标签没了"）；
   - 若它是**主标签**当前页的 origin（例如用户手填过一个非 `nasUrl` 的地址并在主标签访问）：重建后主标签回到 `resolve_main_url` 的结果；只有当下一次导航回该 origin 时，才会表现为 `recognized === false`（未注入）；
5. 恢复路径：`#siteToggle` 读的是 `get_page_state.origin`（不依赖注入），用户可一键加回；或手工在列表里重新添加。

**UI 必须做到**：
- 第一次执行白名单写操作（含 toggle）前，给一次**明确提示**：「会重建主窗口，当前标签页将关闭」。这是现有行为，但现在没有任何提示——用户会以为只是"关掉一个站点"。
- 批量编辑（列表里连删几条）不要逐条提交：先本地编辑，最后一次 `set_config` + 一次重建（否则每删一条重建一次，标签页被反复关闭）。
- 若被删的 origin 正好是当前页且 `forced === false`，提交后展示"已移除；主窗口已重建（标签页已关闭）"，不要谎报失败，也不要暗示"只影响这一个站点"。

---

## 5. 非法输入：拒绝条件表

宿主现状（`config.rs:1013-1045` + `812-839`）：trim → 小写 → 去重 → 去空；**类型不符才丢**（非字符串元素、非数组整段），不校验形状。
但闸门侧 `shell_origins`（`commands.rs:2146-2149`）会对每个条目 `Url::parse` 后取 `origin()`，所以**带路径/查询/端口/大小写都会被规范化掉**，`https://host/app?x` 与 `https://host` 等价。真正会静默失效的只有两类：**解析失败**（`not a url`）与**非 http(s) scheme**（`origin()` 为 opaque，序列化成 `"null"`，永不等于页面 `location.origin`）。

| 输入 | 宿主结果 | 闸门效果 | 契约要求 |
|---|---|---|---|
| `javascript:alert(1)` | 原样存（小写） | `origin()` 为 opaque → `"null"`，永不命中 | **UI 拒绝**（`originOf` 返回 `""`） |
| `file:///C:/x` / `data:text/html,…` | 原样存 | 同上，永不命中 | **UI 拒绝** |
| `not a url` | 原样存 | `Url::parse` 失败 → `shell_origins` 跳过，永不命中 | **UI 拒绝** |
| `https://u:p@host/` | 原样存（**凭据明文进 config.json**） | `origin()` 剥掉 userinfo → `https://host`，**会命中** | **UI 拒绝**（不把凭据落盘；不是因为它不生效） |
| `https://host/app/x?y#z` | 原样存 | 规范化成 `https://host`，**会命中** | UI 归一成 origin 再存（接受，不拒绝） |
| `HTTPS://NAS.LOCAL:5666` | 小写成 `https://nas.local:5666` | 命中 | 接受（宿主已处理） |
| `https://host:443` | `originOf` → `https://host` | 命中 | 接受（默认端口剥掉） |
| 空串 / 纯空白 | 丢弃 | — | UI 不提交（no-op） |

**前端唯一的合法入口**是 `settings-page.js:659 originOf(raw)`：它返回 `""` 表示非法。契约要求：

```js
// 建议新增（纯函数，供列表与 toggle 共用）
export function normalizeOriginInput(raw) {
  const o = originOf(raw);          // 已有：非 http(s)/无 host → ''
  if (!o) return { ok: false, reason: 'not-http-origin' };
  if (/^[a-z]+:\/\/[^/@]*@/i.test(String(raw).trim())) return { ok: false, reason: 'has-userinfo' };
  return { ok: true, origin: o };
}
```

**host 侧建议（下一轮，非本轮）**：在 `Config::normalize` 里对 `enabled_origins` 加一道 `origin_of(&o) == Some(o)` 过滤，非法项丢弃并 `flog!` 一条。这样"手改 config.json 塞垃圾"也会被收口。本轮**只写契约不实现**，因为要动 P0 附近的归一化。

---

## 6. 两套入口怎么不打架

现状只有一个入口：`#siteToggle`（`settings-page.js:792 toggleSiteInjection`）。新列表是第二个入口。契约：

**唯一写入口**：

```js
async function commitOrigins(next) {            // 两个入口都只能走这里
  if (!Array.isArray(next)) return false;
  const deduped = [...new Set(next.map(s => String(s).trim().toLowerCase()).filter(Boolean))];
  const res = await api.setConfig({ mods: { enabledOrigins: deduped } });  // 整数组
  if (res && res.config) adoptConfig(res.config);   // ← 显示值 = 生效值（含宿主去重/小写化结果）
  renderOriginsList(); renderSiteToggle();          // ← 两个 UI 一起重画
  return true;
}
```

**四条不打架规则**：

1. **单一来源**：两个入口都读 `state.config.mods.enabledOrigins`（最近一次 `adoptConfig` 的结果），不维护第二份本地数组。
2. **整数组写**：永远发完整数组（§2），不做"增量补丁"。
3. **写完必 adopt**：宿主会再去重/小写化/并入 nasUrl origin，不 adopt 就会显示一份"和磁盘不一样"的列表。
4. **互斥渲染**：`renderSiteToggle()` 必须由列表操作触发（反之亦然），并且 `toggle.disabled = !origin || forced`（现有逻辑）继续生效——列表里删掉当前 origin 后，toggle 要立刻变成 off。

**并发**：设置窗是单窗口、操作是 `await` 串行，last-write-wins 可接受。但列表的"删除"若做成"点一下就发一条"，连续快点会各发一次整数组（基于同一份陈旧 `state`）→ 可能丢更新。契约要求：**编辑期用本地 draft + 一次「保存」**，或每次操作后等 `adoptConfig` 完成再允许下一次（按钮 `disabled` 直到 resolve）。

---

## 7. 最小字段集与交互序列

**持久化字段**：只有 `mods.enabledOrigins: string[]`。**不新增任何配置键**。

**派生态（不落盘）**：每行 `{ origin, forced: boolean, active: boolean }`；`active = origin === originOf(get_page_state().origin)`。

| 交互 | 序列 |
|---|---|
| 添加 | 输入 → `normalizeOriginInput` → 非法：行内错误、**不调 `set_config`** → 合法：`next = [...origins, o]` → `commitOrigins(next)` → adopt → 重画 |
| 删除 | 行上 `forced` ? 提示"强制放行，不能删除"（不调 IPC） : `next = origins.filter(x => x !== o)` → `commitOrigins(next)` → 若 `needsReload` 且是当前页 → 提示"页面已回到未注入状态" |
| 清空 | `commitOrigins([])` → 结果里仍会看到 nasUrl 的 origin（宿主并入），UI 必须如实显示而不是报错 |
| toggle | 走现有 `toggleSiteInjection`，内部改为 `commitOrigins(toggleOrigin(origins, siteOrigin, on))` |
| 首次提示 | 任一次写操作前显示一次"会重建主窗口、关闭标签页"（可用 `local-store.json` 记 `originsReloadHintSeen`，避免每次都弹） |

---

## 8. 怎么测

**纯函数（Node，无需 DOM）**：

- `originOf`：6 类非法输入返回 `""`；大小写/默认端口/尾斜杠归一（已有 4 条，可扩充）。
- `normalizeOriginInput`：`has-userinfo` / `not-http-origin` 两个拒绝原因各 1 条；带路径输入归一成 origin 1 条。
- `toggleOrigin`：大小写不敏感去重、空 origin no-op（已有）。
- 去重：`['HTTPS://A','https://a']` → `['https://a']`（模拟宿主 normalize 后）。

**行为锁（Node）**：

1. 删除当前非强制 origin → `set_config` 收到的是**完整数组**（不是单条），且随后调用一次 `reloadMain`。
2. 删除 forced origin → **零** `set_config` 调用（锁"不可删"）。
3. 非法输入 → **零** `set_config` 调用 + 出现行内错误文案。
4. 清空 → 收到 `[]`，且 adopt 后的 UI 仍显示 nasUrl origin（锁"宿主会并回来"这条事实）。

**跨语言锁（Node 读 Rust 源码）**：

5. JS `originOf` 与 Rust `config::origin_of` 对同一组样例（大小写、默认端口、带路径、带 userinfo）产出一致——样例表写在测试里，双端引用同一份 JSON 文本（避免两边各写一份）。

**回归口径**：前端契约测试从 **193** 起算，新增项计入；`cargo test --locked` 不受影响（本轮无 Rust 改动）。

---

## 9. 本轮不做

- 不改 host 的 `enabled_origins` 形状过滤（只写进 §5 的"下一轮建议"）。
- 不做批量导入/导出、不做排序、不做备注名。
- 不做"按 host 分组"（同一 host 不同端口是不同 origin，这是 Web 语义，不要合并）。
- 不碰 `remote-deny.json` / capability（与本键无关）。
