// 设置窗 → Rust IPC 桥（spec §8.3）。
//
// `withGlobalTauri` **未启用**（`tauri.conf.json` 没有该键），所以设置窗里没有
// `window.__TAURI__`；但 tauri 2 始终注入内部对象 `window.__TAURI_INTERNALS__`
// （`tauri-2.12.0/scripts/core.js:81` 用 `Object.defineProperty` 定义 `invoke`，
// 与 `withGlobalTauri` 无关）。两条路径都试，取先可用的那条。
//
// 命令授权不在这里：`capabilities/default.json` 把 `allow-*` 逐一授予
// label 为 `settings` 的窗口（列表见该文件，含设置窗本地存储、request_app_items、
// 更新三件套与 open_log），其它窗口（含远程页面）调同一命令会被 ACL 拒绝。

/** 当前可用的 invoke 实现；都不可用时抛错（由调用方 catch 并显示到界面上）。 */
function resolveInvoke() {
  const global = typeof window !== 'undefined' ? window.__TAURI__ : undefined;
  if (global && global.core && typeof global.core.invoke === 'function') {
    return global.core.invoke;
  }
  const internals = typeof window !== 'undefined' ? window.__TAURI_INTERNALS__ : undefined;
  if (internals && typeof internals.invoke === 'function') {
    return (cmd, args) => internals.invoke(cmd, args);
  }
  return null;
}

/**
 * 直通 invoke。刻意**不**在模块加载时抛错：那会让整个 `app.js` 挂掉、设置窗变白屏；
 * 改为返回 rejected Promise，由 `app.js` 的 boot/commit 捕获后显示可读的错误。
 *
 * `fn(...)` 外面再包一层 try/catch：Tauri 的 `invoke` 是 async、正常只返回 Promise，
 * 但「本函数一定返回 Promise、同步抛也不穿透」必须无条件成立——未来 API 变化或
 * 非 Tauri 的桩实现同步抛错时，调用方仍能用 `.catch()` 接住。
 * 错误对象原样透传（调用方按 `e.message` 显示的既有逻辑不变）。
 */
export function invoke(cmd, args) {
  const fn = resolveInvoke();
  if (!fn) {
    return Promise.reject(new Error(
      `IPC 桥不可用：既没有 window.__TAURI__.core.invoke，也没有 window.__TAURI_INTERNALS__.invoke（命令 ${cmd}）`
    ));
  }
  try { return Promise.resolve(fn(cmd, args)); }
  catch (e) { return Promise.reject(e); }
}

export function getConfig() { return invoke('get_config'); }
/** patch 形如 `{ mods: { brandColor } }` / `{ shell: { injectEnabled } }`。 */
export function setConfig(patch) { return invoke('set_config', { patch }); }
/** `needsReload` 为真时调用：Rust 侧销毁并按新载荷**重建**主窗口（§6.6 勘误）。 */
export function reloadMain(url) { return invoke('reload_main', { url: url ?? null }); }
export function openConfigDir() { return invoke('open_config_dir'); }
/**
 * 打开随包的合规件（「关于」页两个路径旁的「查看」）。
 *
 * `kind` 只认 `'license'` / `'notice'`：宿主自己解析文件位置，**命令不接收路径**——
 * 它不是一个任意文件打开器。两份文件没有扩展名，宿主用 notepad 打开（explorer 会弹
 * 「如何打开此文件」）。
 */
export function openCompliance(kind) { return invoke('open_compliance', { kind }); }
export function resetConfig(scope) { return invoke('reset_config', { scope }); }
/** 用系统默认浏览器打开外部链接（关于页的上游仓库）。Rust 侧只放行 http(s)。 */
export function openUrl(url) { return invoke('open_url', { url }); }
/**
 * 主窗口的观测状态（Task 11）：`get_page_state` 是**只读**命令，`capabilities/default.json`
 * 只把它授予 label 为 `settings` 的窗口——主窗口（含内置错误页）拿不到任何命令授权，
 * 所以页面永远无法自己声称「已注入」或改写这个判定。
 */
export function getPageState() { return invoke('get_page_state'); }
/**
 * 页面上报（Task 13a 的状态证据 + Task 13b 的应用项列表）：`get_page_report` 同样是**只读**、
 * 同样只授设置窗。
 *
 * 上报本身**不走 IPC**：shim 写 `document.title`（`FNOSREPORT:` 单条 / `FNOSCHUNK:` 分片），
 * Rust 的 `on_document_title_changed` 校验后存内存。所以本命令是「读取口」，不是「上报口」——
 * 页面上没有任何命令可调，capability 集合里也没有任何 `remote` 块。
 *
 * 返回体是**信封**（Task 13b 起）：
 *
 * ```json
 * { "report": <最近一条状态相关上报 | null>, "appItems": <最近一条应用项列表上报 | null> }
 * ```
 *
 * 两个槽位各自独立地受文档身份门约束（origin + 文档 URL 都对得上才返回，否则清掉并给
 * `null`）——「还没上报 / 被拒 / 换页面后作废」都表现为对应的 `null`。拆两个槽位的理由
 * （避免 T13a 的状态条强态被 T13b 主动拉取的列表上报冲掉）见
 * `src-tauri/src/report.rs::is_app_items_report`；设置窗侧的解读见
 * `ui/settings/app.js::reportSlots`。
 */
export function getPageReport() { return invoke('get_page_report'); }

/**
 * 导入登录壁纸（Task 13b）：设置窗自己写不了文件，由宿主校验并写进配置目录。
 *
 * 参数形状：tauri 的命令参数默认按 **camelCase** 从 JS 取值
 * （`tauri-macros-2.7.0/src/command/wrapper.rs` 的 `ArgumentCase::Camel`，是默认值），
 * 所以 Rust 侧的 `data_base64` 在这里必须写成 `dataBase64`。
 *
 * 返回的是宿主**落盘用的文件名**（净化 + 内容指纹），调用方再走 `set_config` 写
 * `local.loginWallpaperFileName`——导入与配置是两步，但都由设置窗发起（见 app.js）。
 */
export function importWallpaper(name, dataBase64) {
  return invoke('import_wallpaper', { name, dataBase64 });
}

/**
 * 设置窗本地存储（Task 14b）：上游 `chrome.storage.local` 里**本壳配置模型没有对应字段**的
 * 那部分扩展本地状态（目前：首次引导 `onboardingDone`；历史上的 `updateCheckState`）。
 *
 * 宿主侧落在配置目录的 `local-store.json`，值是**字符串**（上游存的是对象，由
 * `ui/settings/chrome-shim.js` 自己 JSON 编码），并且有键名形状 / 单值 64 KiB / 总量 256 KiB /
 * 最多 32 键四道上限——所以「几 MB 的字体数据」在任何组合下都放不进来。
 *
 * 两个命令都只授设置窗（`capabilities/default.json`），并在 `remote-deny.json` 里显式 deny。
 */
export function getLocalStore() { return invoke('get_local_store'); }
/** `patch` 形如 `{updateCheckState: "{\"…\"}"}`；值为 `null` 表示删除该键。 */
export function setLocalStore(patch) { return invoke('set_local_store', { patch }); }

/**
 * 请主窗口页面**重新**汇报一次「启动台应用项列表」（Task 14b）。
 *
 * 上游 popup 的逐项 UI 会主动 `chrome.tabs.sendMessage({type:'FNOS_GET_LAUNCHPAD_APP_ITEMS'})`
 * 要列表；本壳里那份列表只能由页面侧的 shim 主动向上游请求（`inject/shim.js::requestAppItems`，
 * 页面加载时跑一轮有限重试）。设置窗开得晚就错过了那一轮，于是需要这条**无参数**的命令把它
 * 再叫一次。宿主 eval 的是本壳注入的那一行固定代码，不接受任何参数文本（不是注入面）。
 */
export function requestAppItems() { return invoke('request_app_items'); }

/**
 * 设置 → 高级「查看日志」：用 notepad 打开配置目录里的 `app.log`。
 *
 * 路径由宿主解析（不接收参数）；只是「打开一个固定文件」，不是任意文件打开器。
 */
export function openLog() { return invoke('open_log'); }
/** 立即重启程序（证书 / 页面代理等启动级设置生效）。 */
export function restartApp() { return invoke('restart_app'); }
/** 测试 NAS 地址连通性（DNS / TCP / TLS / HTTP，宿主用 curl 分阶段判定）。 */
export function testConnection(url) { return invoke('test_connection', { url }); }
/** 导出诊断信息（版本 / 开关状态 / 加载与更新状态 / 最近日志；不含自定义代码与凭据）。 */
export function exportDiagnostics() { return invoke('export_diagnostics'); }

// ---------- 检查更新（T14g：设置页 → 更新） ----------
//
// 三条命令都只授设置窗（`capabilities/default.json`）。状态由宿主写在内存里：
// `get_update_state` 只读轮询，`start_update_check` 开一轮检查/下载（重入闸门 +
// 阻塞线程池），`install_update` 安装**状态里**已下载好的包（设置页传不进任何路径）。

/** 读更新状态（设置页按 `UPDATE_POLL_MS` 轮询，渲染实时下载进度）。 */
export function getUpdateState() { return invoke('get_update_state'); }
/** 开始检查更新（已在跑时直接返回当前状态，不并发下载）。 */
export function startUpdateCheck() { return invoke('start_update_check'); }
/** 安装已下载好的更新包并重启（`ready` 阶段之外会被宿主拒绝）。 */
export function installUpdate() { return invoke('install_update'); }
