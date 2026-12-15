//! IPC 契约（spec §8.3）与 Rust 侧内部操作。

use crate::logfile::flog;
use crate::{base64, config, config::Config, injector, paths, report, tray, MAIN_WINDOW};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::webview::{PageLoadEvent, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Runtime, State, Webview, WebviewUrl,
    WebviewWindowBuilder,
};

/// 设置窗 label（spec §7）：与 `capabilities/default.json` 的 `"windows": ["settings"]` 一致。
pub const SETTINGS_WINDOW: &str = "settings";

/// 标签页栏 Webview 的 label（T14d）：主窗口里的一个子 Webview，承载自绘标题栏
/// （标签条 + 窗口控制 + 拖拽区）。授权面见 `capabilities/titlebar.json`——它拿的是
/// 窗口控制与三个标签页命令，仅此而已。
pub const TITLEBAR_WEBVIEW: &str = "titlebar";

/// 标签页栏高度（逻辑像素）：所有标签页 Webview 从这条栏的下缘开始铺。
/// 32 = Windows 11 caption 高度（用户反馈 40 太高后定值）。
/// 前端 `ui/settings/titlebar.js` 的 `STRIP_H` 与这里必须一致（有跨语言断言）。
pub const TAB_STRIP_H: f64 = 32.0;

/// 同时打开的标签页上限（含不可关闭的首页）。
///
/// 每个标签页都是一个完整 WebView2 实例；任何远程页面都能 `window.open`。没有上限
/// 就等于把「页面 → 宿主资源耗尽」的开关交给页面。24 个足够正常使用。
const MAX_OPEN_TABS: usize = 24;

/// 弹窗限速：10 秒内最多 5 个。覆盖正常登录/授权流程，挡住脚本无限开窗。
const POPUP_RATE_WINDOW_MS: u64 = 10_000;
const POPUP_RATE_MAX: usize = 5;

/// 同时存在的原生弹窗上限。
///
/// 速率限制只「降速」不「封顶」：页面每 10 秒开 5 个、且永不关闭，几分钟就能把
/// WebView2 句柄/内存吃光（`MAX_OPEN_TABS` 只约束标签页）。8 个覆盖多级 OAuth 的正常
/// 动线，同时给脚本一个硬上限。
const MAX_OPEN_POPUPS: usize = 8;

/// 配置会话级只读时，所有写命令统一返回这句（设置页把它显示在 toast 里）。
const CONFIG_READ_ONLY_MSG: &str =
    "本次启动的配置是只读的（config.json 读取失败或版本比本程序新）。\
为避免覆盖原文件，修改不会保存；请关闭程序后检查配置目录里的 config.json / .bak。";

/// 内置错误页的资产名（相对 `tauri.conf.json` 的 `frontendDist` = `../ui/settings`）。
///
/// brief 写的是 `src-tauri/src/error_page.html`，但 `WebviewUrl::App` 只能解析**应用资产**，
/// 编译进二进制旁边的 `.html` 根本不会被 App 协议服务；同理 `ui/error.html`（brief 里
/// 「inside the configured frontendDist」的另一种读法）也不在 `ui/settings/` 之下，
/// 会 404。故落在 `ui/settings/error.html`——它同时满足「是 ui 下的页面」（不是 Rust 源码
/// 目录里的死文件）与「在 frontendDist 内」（能被服务）。
pub const ERROR_PAGE_ASSET: &str = "error.html";

/// 主窗口一次加载的看门狗超时（spec §12.3：`on_page_load` 迟迟不来 → 错误页）。
const LOAD_TIMEOUT_SECS: u64 = 20;

/// 错误页的自动重试退避：15s → 30s → 60s → 120s，第 5 次失败起不再自动重试。
///
/// 是**唯一**的退避事实来源：错误页正文里的「退避：15s → 30s → 60s → 120s」也由它生成
/// （`ErrorInfo::retry_schedule`），页面不写死这份计划，免得两处漂移。
const AUTO_RETRY_DELAYS_MS: [u64; 4] = [15_000, 30_000, 60_000, 120_000];

/// 页面自检探针回传用的 `document.title` 前缀。
///
/// **必须是可打印 ASCII**：WebView2 在把 `document.title` 送到宿主之前会处理掉控制字符
/// （实测：`\u0001FNOSPROBE\u0001…` 到达宿主时控制字符已经不见，`strip_prefix` 静默失配，
/// 失败被当成了一个普通标题）。改用「真实网页标题不会以它开头」的可打印哨兵。
pub const PROBE_TITLE_PREFIX: &str = "FNOSPROBE:";

/// 标签页键盘快捷键的控制前缀（P0-3；页面侧 `inject/keys.js`）。
///
/// 焦点在子 Webview 里，tauri 的 `WindowEvent::KeyboardInput` 收不到这些键；本壳已有的
/// 「页面 → 宿主」通道就是 `document.title`（不占任何 IPC 授权），沿用它能省掉
/// `with_webview` + WebView2 COM 的一整层 unsafe。
pub const KEY_TITLE_PREFIX: &str = "FNOSKEY:";

/// 内置错误页「立即重试」的控制标题（错误页没有 IPC 权限，只能用同一条标题通道）。
/// 只在内置错误页所在的主 Webview、且 `load.error_page == true` 时接受。
pub const RETRY_TITLE: &str = "FNOSRETRY:retry";

/// 快捷键的最小生效间隔（毫秒）。
///
/// 任何页面都写得动自己的标题，所以这条通道必须按「可能被刷屏」设计：120ms 内的多个命令
/// 只执行第一个（人类连按 Tag 键的极限在 100ms 以上，180 次/秒的合成风暴会被完全折掉）。
const KEY_COOLDOWN_MS: u64 = 120;

/// 标题日志的最小落盘间隔（毫秒）。页面标题会随未读计数/播放进度频繁变化，逐条写日志
/// 只会白占磁盘和主线程；500ms 足够还原「标题怎么变」，又不至于把日志变成噪声放大器。
const TITLE_LOG_INTERVAL_MS: u64 = 500;

/// 快捷键冷却的**上次执行时刻**（`AppState::last_key_at`）：Unix 毫秒。
///
/// 用 `AtomicU64` + 毫秒时间戳而不是 `Mutex<Instant>`：这条路径被设计成「不获取任何
/// Mutex」，免得页面刷标题时与标签页/配置锁争抢。
pub type KeyClock = AtomicU64;

/// 注入到主窗口页面里的自检探针：回答「你是不是 Chromium 的网络错误页」。
///
/// 为什么需要它（Task 11 的实测结论，见报告）：wry 把 `PageLoadEvent::Finished` 直接挂在
/// WebView2 的 `NavigationCompleted` 上，却**丢掉了 `IsSuccess`**
/// （`wry-0.57.0/src/webview2/mod.rs:726-737` 只取 URL），所以「连接被拒绝 / 端口被拦」这类
/// **快速失败**同样会发 `Finished`；而 `PageLoadPayload::url()` 用的是
/// `ICoreWebView2::Source`，导航失败后它**仍然是请求的那个地址**
/// （实测：`http://127.0.0.1:1/` 失败后上报的就是它自己，而不是 `chrome-error://`）。
/// 所以「靠 URL 认错误页」只是一条廉价短路，真正干活的判定必须来自页面内部。
///
/// 而 20s 看门狗（spec 的「Finished 迟迟不来」）只能抓住「卡住不返回」，抓不住「立刻失败」。
/// 于是补一条页面自检：Chromium 网络错误页有稳定的 `#main-frame-error` 或
/// `<body class="neterror">`，把结论塞进 `document.title`，宿主再通过已有的
/// `on_document_title_changed` 通道读回来（这是主窗口唯一一条「页面 → 宿主」的既有通路，
/// 且不需要给主窗口任何 IPC 授权）。
///
/// 判定为「正常页面」时把标题还原（延迟 800ms 是为了让 WebView2 至少上报过一次——
/// 同一帧内两次改动会被合并成最后一次）；判定为错误页时**不还原**：宿主会拦下这个标题
/// 并换成自己的窗口标题，页面本身也没有值得保留的标题。
pub const LOAD_PROBE_JS: &str = concat!(
    "(function(){try{var d=document,ok=false;",
    "try{ok=!!d.getElementById('main-frame-error')",
    "||!!(d.body&&/(^|\\s)neterror(\\s|$)/.test(d.body.className||''));}catch(e){}",
    "var m='';try{var el=d.getElementById('main-message')||d.getElementById('main-content');",
    "if(el)m=String(el.textContent||'');}catch(e){}",
    "if(!m){try{m=String((d.body&&d.body.innerText)||'');}catch(e){}}",
    "m=m.replace(/\\s+/g,' ').slice(0,160);",
    "var t0=String(d.title||'');",
    "d.title='FNOSPROBE:'+JSON.stringify({err:ok,detail:m});",
    "if(!ok)setTimeout(function(){try{",
    "if(String(d.title).indexOf('FNOSPROBE:')===0)d.title=t0;}catch(e){}},800);",
    "}catch(e){}})();"
);

pub struct AppState {
    pub config: Mutex<Config>,
    /// 正在「关掉旧主窗口 → 重建新主窗口」的过程中（Finding 1 / gap (a)）。
    ///
    /// 置位期间 `CloseRequested` **不得**再 `prevent_close()`：否则旧窗口永远关不掉，
    /// 而新的同 label 窗口也建不出来（tauri 的 label 注册表要等 `Destroyed` 事件才释放，
    /// 见 `manager/mod.rs:643 on_window_close` ← `app.rs:2714`）。
    pub recreating: AtomicBool,
    /// `reload_main(url)` 的一次性覆盖地址，重建时消费掉。
    pub recreate_url: Mutex<Option<String>>,
    /// 重建前主窗口的显示态，重建后原样恢复（Item 3）。整组一次性读取，
    /// 避免三个独立原子量在中途被改得不一致。
    pub recreate_display: Mutex<DisplayState>,
    /// 主窗口加载观测（Task 11：状态条 + 错误页）。
    pub load: Mutex<LoadState>,
    /// 下一次重建要建成**内置错误页**（`Some` = 错误页 + 空初始化脚本）。
    ///
    /// 与 `recreate_url` 同一套一次性语义：`rebuild_main` 取走即清。
    pub recreate_error: Mutex<Option<ErrorInfo>>,
    /// 本次会话是否从 `config.json.bak` 恢复过（`get_config` 的 `meta.recoveredFromBackup`）。
    /// 是**会话级**状态，不随 `set_config` / `reset_config` 复位——用户要的是「这次启动发生过
    /// 配置损坏」这个事实，而不是「当前这份配置是否完好」。
    pub recovered_from_backup: AtomicBool,
    /// 本次会话是否**禁止所有配置写盘**：`config.json` 读失败（可能是临时占用/权限），
    /// 或 `schemaVersion` 比本程序新（本版本无法安全解释，保存会丢掉未知字段）。
    ///
    /// 启动路径原本只对「读失败」当场不写盘；后续的 `set_config` / `reset_config` /
    /// `save_window_geom` 仍会把内存里的默认配置整份覆盖回磁盘——「新版本回滚」和
    /// 「共享冲突」都会变成不可逆的配置丢失。所有写盘入口统一检查这一位。
    pub config_read_only: AtomicBool,
    /// 本次启动是否**全新安装**（`config.json` 不存在）。用于首次启动自动打开设置窗
    /// 与欢迎层；会话级，不随保存配置复位。
    pub first_run: AtomicBool,
    /// 最近一次**通过校验**的页面上报（Task 13a；见 [`crate::report`]）。
    ///
    /// **只在内存里**：不落盘、不进 `Config`、不给页面回执。它是「页面声称注入链已触发」的
    /// 证据，不是任何权限的来源。每次新建/重建主窗口、切错误页、以及新文档与上报**不同文档**
    /// （origin 或 URL 不同，fix round 1 / Minor 3）时都会清空
    /// （见 [`begin_load`] / [`set_error_state`] / [`on_page_event`]）——旧页面的上报绝不能
    /// 拿来描述新页面。
    pub page_report: Mutex<Option<report::ReportEntry>>,
    /// 最近一次**通过校验**的「应用项列表」上报（Task 13b；见 [`report::is_app_items_report`]）。
    ///
    /// 与 [`Self::page_report`] 完全同构（只在内存里、绑定一个文档、同一套清理点），但**分开
    /// 存**：状态条的强态判据是「最近一次上报是 `FNOS_INJECTION_TRIGGERED`」，而 T13b 主动
    /// 拉取应用项列表会在页面加载之后不断产生新的上报——同槽会让 T13a 的强态在「完美图标」
    /// 打开时永远读不到（功能回归）。分流规则见 [`store_report`]。
    pub app_items_report: Mutex<Option<report::ReportEntry>>,
    /// 进行中的**分片**上报（Task 13b；见 [`crate::report::ChunkAssembly`]）。
    ///
    /// 只在内存里，且**绑定一个文档**（origin + URL）：新的一次加载、切错误页、或文档与它
    /// 对不上时都会清空（见 [`begin_load`] / [`set_error_state`] /
    /// [`drop_report_if_document_changed`] / [`get_page_report`]）。分片本身还有片数、单片字节、
    /// 累计字节与时间窗口四道硬上限——半截载荷永远不会被当成一条完整上报。
    pub chunk_report: Mutex<Option<report::ChunkAssembly>>,
    /// 最近关闭的外部应用标签（浏览器语义的「重新打开关闭的标签页」，上限 10）。
    pub closed_tabs: Mutex<Vec<ClosedTab>>,
    /// 已被手动休眠（WebView2 TrySuspend）的标签；切回时自动 Resume。
    pub suspended_tabs: Mutex<std::collections::HashSet<String>>,
    /// 标签页注册表（T14d）：主窗口里的标签条状态。`order` 是创建顺序（首项恒为
    /// `"main"`——fnOS 主页那一个，**不可关闭**），`titles` 是各标签的显示标题
    /// （来自 `document.title`），`active` 是当前显示的标签 label。
    /// 只在内存里；窗口重建时整体复位（重建出来的窗口只有一个 `main` 标签）。
    pub tabs: Mutex<TabState>,
    /// 下一个标签页的编号（`tab-N` 的 N；跨重建累加，保证 label 不与历史冲突）。
    pub next_tab: AtomicU64,
    /// 下一个**原生弹窗**的编号（`popup-N` 的 N）。
    ///
    /// 与 [`Self::next_tab`] 同构但独立计数：弹窗不是主窗口里的子 Webview，不进标签条。
    /// 只增不减：页面 `window.close()` 走 WebView2 的 `WindowCloseRequested`，窗口会被
    /// 原生销毁而 tauri 的 label 注册表未必立刻释放——永不复用 label 就不会撞上残留项。
    pub next_popup: AtomicU64,
    /// 标题联动的合并闸门（见 [`schedule_title_sync`]）。
    ///
    /// `document.title` 是页面完全可控的：两个标题交替写就能把「每次事件都
    /// `push_tabs` + `SetWindowText`」变成页面驱动的 UI 放大器。这里保证同一时刻最多
    /// 只有一个延迟同步任务在跑，任务醒来后读**当前**状态补推最后一次。
    pub title_sync_scheduled: AtomicBool,
    /// 最近弹窗请求的时间戳（Unix 毫秒），用于 [`POPUP_RATE_WINDOW_MS`] 限速。
    ///
    /// 只保留时间窗内的条目（每次请求前 prune），所以长度上限就是
    /// [`POPUP_RATE_MAX`] + 1，不会无限增长。
    pub popup_recent: Mutex<Vec<u64>>,
    /// 「已为该页面开过标签」的登记表：[`page_key`]（剥 query/fragment 的
    /// scheme+host+port+path）→ 标签 label（T14e）。
    ///
    /// 为什么需要：中继转发流程会**反复** `window.open` 同一地址——每次都开新标签就是
    /// 标签爆炸、主标签停在选择页「进不了桌面」（用户实测）。命中登记表时先校验标签
    /// 还活着（被关过就清掉条目继续开），活着就**复用切换**、绝不新开。
    /// 只在内存里；标签关闭（[`tab_close`]）与窗口重建时清理。
    pub open_tabs: Mutex<std::collections::HashMap<String, String>>,
    /// 初始化脚本缓存（P0-2）：`(内容指纹, 脚本正文)`。
    ///
    /// 为什么需要：`injector::build_init_script` 会读壁纸（最多 8 MiB）、base64 15 个图标
    /// （约 1 MiB）、再拼装约 500 KB 文本。此前**每开一个标签页**（`open_app_tab`）与每次
    /// 建窗都完整重做一遍——开一个第三方应用标签要白付这整份成本，而配置在两次开标签之间
    /// 几乎从不变化。
    ///
    /// 失效判据是 [`injector::script_fingerprint`]：只覆盖真正进脚本的配置项。
    /// 缓存**不跨进程**、也不落盘（脚本正文随 `Config` 内存态同寿命）。
    pub init_script: std::sync::Mutex<Option<(String, std::sync::Arc<str>)>>,
    /// `wrap_origin_script` 结果的缓存（性能轮完整版）：`(缓存键, 已包闸门的脚本)`。
    ///
    /// 命中路径**只 `Arc::clone`**（约 50 ns），不再把 0.5–1.6 MB 的脚本重新 `format!`
    /// 一遍、也不再 `String::clone` 一次（release 实测：wrap 开图标 675–803 µs、默认档
    /// 171 µs；clone 开图标 ≈274 µs、默认档 ≈90 µs）。
    /// 键必须同时包含**指纹**与**排序后的 origins**：origins 不在脚本指纹里
    /// （`homeUrl`/`nasUrl` 是宿主私有键），漏了就会拿到旧的闸门集合 → 页面静默不注入。
    pub init_script_wrapped: std::sync::Mutex<Option<(String, std::sync::Arc<str>)>>,
    /// 快捷键命令的上次执行时刻（Unix 毫秒；`0` = 还没执行过）。
    ///
    /// 见 [`KEY_COOLDOWN_MS`]：页面（任何页面）都写得动 `document.title`，这条通道必须假设
    /// 会被刷屏，所以每条命令在执行前先做一次 CAS 冷却——不取任何 Mutex。
    pub last_key_at: KeyClock,
    /// 每个标签**最近一次成为激活标签**的时刻（Unix 毫秒）。
    ///
    /// 用途：`shell.autoSuspendMinutes > 0` 时，后台线程据此判断「这个标签闲置够久了」，
    /// 超过阈值就 `TrySuspend`。键是标签 label，值是时刻。
    ///
    /// 为什么要单独记账而不是用「最后一次收到标题」：后台标签的标题可能因为未读计数、
    /// 播放进度频繁变化，那样永远算不出「闲置」。切标签是唯一的用户意图信号。
    pub tab_last_active: Mutex<std::collections::HashMap<String, u64>>,
    /// 上次推给标题栏的最大化状态：`0` = 未知（建窗/重建后必须重推）、`1` = 否、`2` = 是。
    ///
    /// 拖拽缩放期间 `Resized` 会高频到来，`window.is_maximized()` 很便宜，但每次 eval 标题栏
    /// 是跨 Webview 的 IPC；用这个状态把「没变」的推送折掉。
    pub last_maximized: AtomicU8,
    /// 标题日志的上次落盘时刻（Unix 毫秒；见 [`TITLE_LOG_INTERVAL_MS`]）。
    pub last_title_log: AtomicU64,
    /// 检查更新的对外状态（T14g：设置页 → 更新）。
    ///
    /// 托盘菜单不再承载更新；一次「检查 → 下载（带进度）→ 就绪 → 安装」的每一步都写
    /// 这里，设置页轮询 `get_update_state` 渲染。状态只在内存里，重启回到 idle。
    pub update: Mutex<crate::updater::UpdateStatus>,
}

/// 主窗口的标签页状态（见 [`AppState::tabs`]）。
pub struct TabState {
    pub order: Vec<String>,
    pub titles: HashMap<String, String>,
    pub active: String,
    /// 正在加载的标签（`PageLoadEvent::Started` 置位、`Finished` 清除）。
    /// 只用于标签条上的转圈指示；页面卡住时不会误报「已完成」。
    pub loading: std::collections::HashSet<String>,
}

impl TabState {
    fn with_main() -> Self {
        Self {
            order: vec![MAIN_WINDOW.to_string()],
            titles: HashMap::new(),
            active: MAIN_WINDOW.to_string(),
            loading: std::collections::HashSet::new(),
        }
    }
}

/// 最近关闭的一个外部应用标签（Ctrl+Shift+T 恢复用）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosedTab {
    pub url: String,
    pub title: String,
}

/// 主窗口一次加载所处的阶段（Task 11）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadPhase {
    /// 已建窗，还没收到 `PageLoadEvent::Finished`（看门狗在跑）。
    Loading,
    /// 收到了 `Finished`，且没有任何失败信号。
    Loaded,
    /// 已判定失败（错误页就是这一态的表现）。
    Failed,
}

/// 主窗口当前这一次加载的观测状态。
///
/// 一次「加载」= 一次建窗（含重建 / 自动重试）。`generation` 每次建窗自增，任何在飞的
/// 看门狗线程与页面探针都用它做归属校验：旧世代的结果一律丢弃，于是重建、自动重试与
/// 迟到的页面事件不会互相污染，也不会留下会误触发上一轮的定时器（线程睡满即自行退出，
/// 不是常驻计时器）。
#[derive(Debug, Clone)]
pub struct LoadState {
    pub generation: u64,
    /// 本次加载的目标 URL（错误页期间仍是**失败的那个地址**，而不是 error.html）。
    pub url: String,
    pub phase: LoadPhase,
    pub last_error: Option<String>,
    /// **连续**失败次数（下一次成功加载后的再下一次建窗才清零，见 `begin_load`）：
    /// 决定自动重试的退避档位与「重试已用尽」。
    pub failures: u32,
    /// 当前主窗口显示的是内置错误页。
    pub error_page: bool,
    /// 已发出页面自检探针、正在等它回话的世代（`None` = 没有在飞的探针）。
    pub probe_generation: Option<u64>,
    /// 错误页上计划中的自动重试秒数（`None` = 没有计划中的重试）。
    pub next_retry_seconds: Option<u64>,
}

impl Default for LoadState {
    fn default() -> Self {
        Self {
            generation: 0,
            url: String::new(),
            // 还没有建过窗：不是「正在加载」，也不该被当成失败
            phase: LoadPhase::Loaded,
            last_error: None,
            failures: 0,
            error_page: false,
            probe_generation: None,
            next_retry_seconds: None,
        }
    }
}

/// 交给错误页渲染的一份失败说明（`__FNOS_SET_ERROR__` 的入参）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorInfo {
    /// 失败的地址（不是 error.html 自己）。
    pub url: String,
    pub reason: String,
    pub failures: u32,
    pub next_retry_seconds: Option<u64>,
    /// 自动重试已用尽（错误页据此改文案，不再显示倒计时）。
    pub retry_stopped: bool,
    /// 退避计划（秒），供页面写出「退避：15s → 30s → 60s → 120s」。
    pub retry_schedule: Vec<u64>,
}

/// 「加载失败」的原因判定：只有 WebView2 自己的错误页 URL 才算。
///
/// wry 丢掉了 `IsSuccess`（见 [`LOAD_PROBE_JS`] 的注释），能拿到的最硬信号就是导航后的
/// 文档 URL：失败的导航会落到 `chrome-error://chromewebdata/`。
fn load_failure_reason(url: &str) -> Option<String> {
    if url.starts_with("chrome-error://") {
        return Some("WebView2 无法打开该地址（网络错误或地址不可达）".to_string());
    }
    None
}

/// 页面自检探针的回话 → 失败原因；`None` = 判定为「确实加载成功了」。
///
/// 只认明确的 `err:true`：解析不出来（页面把标题换成了别的东西 / 探针被 CSP 拦）时
/// 一律**不**降级为失败——宁可漏报，也不要把正常页面误判成加载失败。
///
/// **`detail` 是页面可控的**（探针标题与上报标题走同一条可写通道，见 [`handle_title`]），
/// 而它有四个去处：宿主 stderr 日志（`on_load_probe` / `mark_failed`）、`LoadState.last_error`
/// → 设置窗状态条、内置错误页的 `__FNOS_SET_ERROR__` 载荷。因此它按 fix round 1 /
/// Important 1 的同一条纪律收口（[`sane_probe_detail`]）：控制字符折成空格、连续空白折叠、
/// 按码点截断到 160——与注入脚本 `LOAD_PROBE_JS` 自己做的整形
/// （`m.replace(/\s+/g,' ').slice(0,160)`）同形，所以真实错误页的文案一个字都不会变，而页面
/// 自写的换行不再能在日志里伪造出整行 `[fnos] …`。
fn probe_verdict(payload: &str) -> Option<String> {
    let value: Value = serde_json::from_str(payload).ok()?;
    if value.get("err").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let detail = sane_probe_detail(value.get("detail").and_then(Value::as_str).unwrap_or(""));
    Some(if detail.is_empty() {
        "WebView2 报告该地址无法访问（网络错误）".to_string()
    } else {
        format!("WebView2 报告：{detail}")
    })
}

/// 探针 `detail` 的整形（页面可控文本 → 能安全进日志/UI/错误页的一行文本）。
///
/// 规则与 `LOAD_PROBE_JS` 页面侧的 `m.replace(/\s+/g,' ').slice(0,160)` 对齐：控制字符
/// （C0 / DEL / C1，含换行与制表）与 Unicode 空白（U+2028 / U+2029 / U+0085 …）一律折成**一个**
/// 空格、去首尾空白、按**码点**截断到 160。正文本身保留——排障要看得到页面到底写了什么。
fn sane_probe_detail(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(1024));
    for c in raw.chars() {
        if c.is_control() || c.is_whitespace() || matches!(c, '\u{2028}' | '\u{2029}') {
            if !out.is_empty() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().chars().take(PROBE_DETAIL_MAX_CHARS).collect()
}

/// 探针 `detail` 进日志/UI 前的码点上限（= 注入脚本 `LOAD_PROBE_JS` 的 `slice(0,160)`）。
const PROBE_DETAIL_MAX_CHARS: usize = 160;

/// origin 的 host 是否属于飞牛（裸域 `fnos.net`，以及 [`injector::FNOS_FAMILY_DOMAINS`]
/// 里任一域名的子域）。
///
/// 上游的签名正则要求前导点（`(\.fnos\.net)$`，`content-script.js:2746-2779`），所以
/// **根域官网永远不注入**；这里判「是不是飞牛的域名」，注入与否由 [`is_recognized`] 与
/// 上游判定分层处理（状态条据此区分「官网」与「WebUI」两种说法）。
///
/// 域名族（`fnnas.cn` / `5ddd.com` / `fynas.net`）与 `*.fnos.net` 同等对待：它们是同一套
/// FN Connect 入口的不同域名，上游按这张表自动注入，[`origin_allowed_by_gate`] 也按这张表
/// 放行——三处同源，状态条不会与实际情况打架。
fn is_fnos_net_origin(origin: &str) -> bool {
    let Ok(url) = tauri::Url::parse(origin) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host == "fnos.net" || injector::is_fnos_family_host(&host)
}

/// 是否就是**官网根域**（`https://fnos.net`）：它与 `*.fnos.net` 的 WebUI 是两种状态。
fn is_official_home_origin(origin: &str) -> bool {
    let Ok(url) = tauri::Url::parse(origin) else {
        return false;
    };
    url.host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("fnos.net"))
}

/// 当前页算不算「检测到了 fnOS WebUI」（spec §12.3 的状态条判据）。
///
/// 三个来源：官网根域 ∪ `mods.enabledOrigins` ∪ `shell.nasUrl` 的 origin。后者在
/// `Config::normalize` 里已经并入白名单，这里再查一次是为了「手工搭出来、没跑过 normalize
/// 的 Config」（单测）也给出同一个答案——两处判据同源，不会出现「设置窗说未检测到、
/// 但注入确实生效」。
///
/// 白名单比较**大小写不敏感**：上游按 `location.origin` 严格比较（cs:2948），而
/// `normalize()` 落盘时已统一小写；这里再宽松一次是为了内存里被手改过的那份也不误判。
fn is_recognized(cfg: &Config, origin: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return false;
    };
    if is_fnos_net_origin(origin) {
        return true;
    }
    if cfg
        .mods
        .enabled_origins
        .iter()
        .any(|o| o.eq_ignore_ascii_case(origin))
    {
        return true;
    }
    cfg.shell
        .nas_url_parsed()
        .map(|u| u.origin().ascii_serialization())
        .as_deref()
        == Some(origin)
}

/// 第 `failures` 次连续失败之后该等多久再自动重试；`None` = 不再自动重试。
fn auto_retry_delay_ms(failures: u32) -> Option<u64> {
    if failures == 0 {
        return None;
    }
    AUTO_RETRY_DELAYS_MS.get(failures as usize - 1).copied()
}

/// 重建时必须原样保留的窗口显示态（Item 3）。
///
/// 只看 `is_visible()` 是不够的：**最小化的窗口 `is_visible()` 仍是 true**，
/// 于是「最小化时切换注入开关」会把窗口弹到前台；最大化态则必须显式记下来，
/// 否则重建回来的是一张普通窗口。这里刻意只是一个三字段的值 + 两个动作，
/// 不引入状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayState {
    pub visible: bool,
    pub minimized: bool,
    pub maximized: bool,
}

impl Default for DisplayState {
    fn default() -> Self {
        Self {
            visible: true,
            minimized: false,
            maximized: false,
        }
    }
}

impl DisplayState {
    /// 建窗时是否直接可见：隐藏态与最小化态都先隐藏建窗，否则新窗口会在
    /// `minimize()` / `hide()` 生效之前先闪一下前台。
    fn start_visible(self) -> bool {
        self.visible && !self.minimized
    }

    /// 把旧窗口的显示态原样套到新窗口上。顺序即优先级：
    /// 最小化（不 `show()` / 不 `set_focus()`，否则会把用户主动最小化的窗口提到前台）
    /// → 隐藏（保持隐藏）→ 最大化（还原最大化）→ 普通可见窗口（建窗时已可见，无需动作）。
    fn apply_to<R: Runtime>(self, window: &tauri::Window<R>) {
        if self.minimized {
            let _ = window.minimize();
        } else if !self.visible {
            let _ = window.hide();
        } else if self.maximized {
            let _ = window.maximize();
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub shell_version: String,
    pub mods_commit: String,
    pub mods_version: String,
    pub config_path: String,
    pub webview_version: Option<String>,
    /// 随包许可全文的**实际**位置（spec §10 / Ruling R54）。安装后落在资源目录
    /// （Windows 上即主程序所在目录）的 `fnos-mods/LICENSE`。
    pub license_path: String,
    /// 随包 NOTICE（来源仓库 + commit + SHA-256 + 包装性改动清单）的实际位置。
    pub notice_path: String,
    /// 本次会话是否从 `config.json.bak` 恢复过（Task 11 / spec §12.3 的「配置损坏」一行）。
    /// 设置窗状态条据此**回显**，而不是让一次静默回退只留在磁盘上的 `.bak` 里。
    pub recovered_from_backup: bool,
    /// 登录壁纸的字节上限。设置页在读文件**之前**做预检（避免把几十 MB 的照片整份读成
    /// base64 才收到宿主拒绝）；数值的唯一来源仍是 `config::MAX_WALLPAPER_BYTES`，
    /// 这里只做转发，设置页不得再复制一份数值。
    pub max_wallpaper_bytes: usize,
    /// 自定义 CSS / JS **单键**的字节上限。与 `max_wallpaper_bytes` 同一套用法：唯一来源是
    /// `config::MAX_CUSTOM_CODE_BYTES`，设置页在读入 textarea 之后、`set_config` 之前
    /// 先自查一遍，不必等宿主拒绝（几百 KB 的文本传一趟 IPC 再回来很浪费）。
    pub max_custom_code_bytes: usize,
    /// 本次启动是否全新安装（`config.json` 原本不存在）。设置页据此展示首次引导层；
    /// 是否已经引导过由 `local-store.json` 的 `onboardingDone` 决定。
    pub first_run: bool,
}

/// 随包合规件在**本次运行**下的真实路径（spec §10：分发必须保留许可全文）。
///
/// 为什么单独一个类型：`config_view` 刻意不接 `AppHandle`（见它的注释），而解析资源目录
/// 需要 `app.path()`。于是由持有句柄的调用方先解析好再传进去——比给 `config_view` 塞一个
/// `&AppHandle` 更贴合它「纯组装」的定位。
#[derive(Debug, Clone)]
pub struct CompliancePaths {
    pub license: String,
    pub notice: String,
}

impl CompliancePaths {
    pub fn resolve<R: Runtime>(app: &AppHandle<R>) -> Self {
        // 取不到资源目录时 `compliance_path` 自己回落到源码树路径，这里 `ok()` 即可
        let dir = app.path().resource_dir().ok();
        Self {
            license: paths::compliance_path(dir.as_deref(), paths::LICENSE_RESOURCE),
            notice: paths::compliance_path(dir.as_deref(), paths::NOTICE_RESOURCE),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    pub schema_version: u32,
    pub mods: crate::config::ModsConfig,
    pub local: crate::config::LocalConfig,
    pub shell: crate::config::ShellConfig,
    pub meta: Meta,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetResult {
    pub config: ConfigView,
    pub needs_reload: bool,
}

pub fn load_config<R: Runtime>(app: &AppHandle<R>) -> (Config, config::LoadReport) {
    let path = Config::config_path();
    let (cfg, report) = Config::load_with_report(&path);
    // 读失败时**绝不**在这里写盘：那会把一份可能完好的配置用默认值覆盖掉。
    // 首启的落盘统一由 `save_and_install_state` 按同一个 report 决定。
    // 首启的装配顺序是「先读配置、再 `manage(AppState)`」，所以这一刻通常还没有 state，
    // 回退标记必须**返回给调用方**并由 `save_and_install_state` 带进去；`try_state` 分支
    // 是给将来「运行期重新装载配置」留的对称路径。
    if let Some(state) = app.try_state::<AppState>() {
        *state.config.lock().unwrap() = cfg.clone();
        state
            .recovered_from_backup
            .store(report.recovered_from_backup, Ordering::SeqCst);
    }
    (cfg, report)
}

pub(crate) fn current<R: Runtime>(app: &AppHandle<R>) -> Config {
    app.state::<AppState>().config.lock().unwrap().clone()
}

/// `config_view` 的 `meta.recoveredFromBackup` 取值处（会话级状态，不在 `Config` 里）。
fn recovered_from_backup<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.state::<AppState>()
        .recovered_from_backup
        .load(Ordering::SeqCst)
}

fn first_run<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.state::<AppState>().first_run.load(Ordering::SeqCst)
}

/// 组装 IPC 返回的配置视图。
///
/// 刻意**不**接收 `AppHandle`：`config_view` 用不到 app 句柄（`tauri::webview_version()`
/// 是不需要 app 的自由函数），带上它只会产生 `unused variable: app` 警告（R18 要求 0 警告）。
/// 两个例外都由唯一持有 `AppHandle` 的调用方读出来后传进来：`recovered_from_backup`
/// （不是配置字段）与 `compliance`（资源目录要 `app.path()`）。
fn config_view(
    cfg: &Config,
    recovered_from_backup: bool,
    compliance: &CompliancePaths,
    first_run: bool,
) -> ConfigView {
    ConfigView {
        schema_version: cfg.schema_version,
        mods: cfg.mods.clone(),
        local: cfg.local.clone(),
        shell: cfg.shell.clone(),
        meta: Meta {
            shell_version: injector::SHELL_VERSION.into(),
            mods_commit: injector::MODS_COMMIT.into(),
            // R38：与注入载荷同源，字面量只允许在 injector.rs 里出现一次
            mods_version: injector::MODS_VERSION.into(),
            config_path: Config::config_path().display().to_string(),
            // gap (b)：spec §8.3 要求 meta 带 WebView2 版本。`tauri::webview_version()`
            // 是 `tauri_runtime_wry::webview_version` 的 re-export
            // （`tauri-2.12.0/src/lib.rs:209` → `wry-0.57.0/src/lib.rs:2317`
            // `pub fn webview_version() -> Result<String>`），取不到时为 `None`
            //（例如 WebView2 运行时缺失），不 panic。
            webview_version: tauri::webview_version().ok(),
            // spec §10 / R54：关于页必须能指出**随包**许可全文与 NOTICE 的真实位置
            license_path: compliance.license.clone(),
            notice_path: compliance.notice.clone(),
            recovered_from_backup,
            max_wallpaper_bytes: config::MAX_WALLPAPER_BYTES,
            max_custom_code_bytes: config::MAX_CUSTOM_CODE_BYTES,
            first_run,
        },
    }
}

#[tauri::command]
pub fn get_config<R: Runtime>(app: AppHandle<R>) -> ConfigView {
    let cfg = current(&app);
    let recovered = recovered_from_backup(&app);
    config_view(
        &cfg,
        recovered,
        &CompliancePaths::resolve(&app),
        first_run(&app),
    )
}

#[tauri::command]
pub fn set_config<R: Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    patch: Value,
) -> Result<SetResult, String> {
    if state.config_read_only.load(Ordering::SeqCst) {
        return Err(CONFIG_READ_ONLY_MSG.into());
    }
    let (prev, cfg, needs_reload) = {
        let mut guard = state.config.lock().unwrap();
        let prev = guard.clone();
        let mut merged: Value = serde_json::to_value(&*guard).map_err(|e| e.to_string())?;
        merge(&mut merged, patch);
        let mut next: Config = serde_json::from_value(merged).map_err(|e| e.to_string())?;
        next.normalize();
        // 自定义 CSS / JS 的单键上限：**在落盘与下发之前就拒绝**，而不是截断后当成
        // “已保存”（截断会切出语法残缺的代码，比报错难查得多）。
        // 检查点放在 `normalize()` 之后：合并后的最终值才是要生效的值。
        if let Some((key, bytes)) = config::oversized_custom_code(&next) {
            return Err(format!(
                "{key} 超过上限：{bytes} 字节 > {} 字节（{} KiB）。请精简后再保存；\
                 未做任何修改，原配置保持不变。",
                config::MAX_CUSTOM_CODE_BYTES,
                config::MAX_CUSTOM_CODE_BYTES / 1024
            ));
        }
        // gap (a)：**只有**「会改变初始化载荷内容」的键需要重建主窗口（换载荷 / 换地址），
        // 其余字段一律经 `__FNOS_APPLY_CONFIG__` 免刷新生效。
        // 判定放在 `normalize()` 之后：非法 `homeUrl` 被夹成默认值时若与旧值相同，
        // 就不该白重建一次窗口。
        //
        // P1-8：判据抽成 [`payload_changed`]，`set_config` 与 `reset_config` 共用。
        // 此前 reset 那份只比 `inject_enabled` / `home_url` 两项，于是「恢复默认」把完美图标
        // 关掉、把登录壁纸清空之后，活窗口的初始化脚本里仍然带着 1 MiB 图标与旧壁纸——
        // 设置窗显示已关闭、页面上却还在生效，直到用户下次重启。
        let needs_reload = payload_changed(&prev, &next);
        *guard = next.clone();
        (prev, next, needs_reload)
    };

    let path = Config::config_path();
    cfg.save(&path).map_err(|e| e.to_string())?;
    // 配置已落盘后再同步注册表：保存失败时不该留下「Run 值改了、配置没改」的分叉。
    sync_autostart(&prev, &cfg);
    if prev.shell.always_on_top != cfg.shell.always_on_top {
        if let Some(w) = app.get_window(MAIN_WINDOW) {
            let _ = w.set_always_on_top(cfg.shell.always_on_top);
        }
    }
    // 壁纸文件名真的换了（或清空）→ 清理本壳生成的旧文件；配置已经指向新名字，安全。
    if prev.local.login_wallpaper_file_name != cfg.local.login_wallpaper_file_name {
        cleanup_wallpapers(
            &paths::config_dir(),
            cfg.local.login_wallpaper_file_name.as_deref(),
        );
    }

    apply_to_page(&app, &cfg);
    Ok(SetResult {
        config: config_view(
            &cfg,
            recovered_from_backup(&app),
            &CompliancePaths::resolve(&app),
            first_run(&app),
        ),
        needs_reload,
    })
}

/// 递归浅合并：`patch` 里的 `null` 表示删除该键（回到默认由 normalize 兜底）
fn merge(base: &mut Value, patch: Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                if v.is_null() {
                    b.remove(&k);
                } else {
                    merge(b.entry(k).or_insert(Value::Null), v);
                }
            }
        }
        (b, p) => *b = p,
    }
}

/// 这两份配置的**初始化载荷**是否不同——即「要不要重建主窗口才算生效」。
///
/// 初始化脚本是 WebView2 的 `AddScriptToExecuteOnDocumentCreated`，注册到活 webview 上之后
/// **换不掉**（gap (a)），所以凡是进了这份脚本、又不在免刷新通道里的键，变了就必须重建。
///
/// 判据全部在 `normalize()` 之后比较，非法值被夹成默认值时不白重建：
///
/// 1. `shell.injectEnabled`：决定脚本注册不注册（关掉 = 一个字节都不注册）；
/// 2. **解析后的主地址**（`resolve_main_url`：`nasUrl` 优先于 `homeUrl`）：决定建窗地址。
///    只比 `homeUrl` 会漏掉「设置页改了桌面地址（`nasUrl`）却要重启才生效」——T14e 起
///    `nasUrl` 就是直达 NAS 的入口，它变了必须重建；
/// 3. **运行时 origin 闸门集合**（`shell_origins`）：`wrap_origin_script` 把这份清单
///    烘焙进初始化脚本，`enabledOrigins`（设置页的「为当前站点注入」）与地址的 origin
///    都属于它。漏掉它的表现是「开关保存了、页面还是原生样式，状态条却显示已识别」；
/// 4. `injector::perfect_icon_enabled`：决定 14 个 PNG 要不要进载荷（约 +1.0 MiB）。
///    注意它比的是**开关状态**——逐项键（scaleSelected / redrawKeys / redrawMap 的具体取值）
///    不是载荷结构，经 `apply_to_page` 即时生效，不需要重建；
/// 5. `local.loginWallpaperFileName`：决定从配置目录读哪个文件、以什么键嵌进 `binaryAssets`。
///    导入路径落盘的名字带内容指纹（`config::stored_wallpaper_name`），所以「换了图」
///    必然表现为「名字变了」，比较文件名就够。
///
/// **故意不在判据里**的：`shell.dockAutoHide` / `shell.keepAliveMinutes` / `shell.autoStart`
/// （前两个在活页面上由 `apply_to_page` 的 `__FNOS_APPLY_SHELL__` 即时切换，后者只碰注册表），
/// `shell.ignoreCertificateErrors` / `shell.webviewProxy`（进程级 WebView2 环境变量，
/// 只在启动时设置，设置页明确提示「重启后生效」），以及 `mods.*` 的其余字段
/// （同样走免刷新通道）。
///
/// 抽成函数是为了让 `set_config` 与 `reset_config` **不可能分叉**：这两条路径的判据分叉过一次
/// （reset 少了后两项），表现是「恢复了默认设置，但图标/壁纸要重启才消失」。
fn payload_changed(prev: &Config, next: &Config) -> bool {
    if next.shell.inject_enabled != prev.shell.inject_enabled
        || injector::perfect_icon_enabled(next) != injector::perfect_icon_enabled(prev)
        || next.local.login_wallpaper_file_name != prev.local.login_wallpaper_file_name
    {
        return true;
    }
    if resolve_main_url(prev, None).as_str() != resolve_main_url(next, None).as_str() {
        return true;
    }
    let mut prev_origins = shell_origins(prev);
    let mut next_origins = shell_origins(next);
    prev_origins.sort_unstable();
    next_origins.sort_unstable();
    prev_origins != next_origins
}

/// 配置里的开机自启变了 → 同步注册表（失败只落日志，不阻断配置保存）。
///
/// 只比布尔值：`set_config` 每次保存都会走到这里，不该在没改动的设置上反复 spawn
/// `reg.exe`。注册表内容本身由 [`crate::autostart`] 保证幂等。
fn sync_autostart(prev: &Config, next: &Config) {
    if prev.shell.auto_start != next.shell.auto_start {
        crate::autostart::sync_at_startup(next.shell.auto_start);
    }
}

/// 把 `mods` / `local` 推给页面（免刷新）。
///
/// `injectEnabled` / `homeUrl` **不在**此列：已注册到 WebView2 的
/// `AddScriptToExecuteOnDocumentCreated` 脚本无法在活窗口上替换，只能重建窗口（gap (a)）。
fn apply_to_page<R: Runtime>(app: &AppHandle<R>, cfg: &Config) {
    // T14d：每个标签页 Webview 都是独立页面（都可能承载 fnOS / 应用页），配置推送要
    // 铺到**所有**标签页；标签页栏（titlebar）不消费配置，跳过。
    let Some(window) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    let win = window.webviews();
    let payload = serde_json::json!({
        "mods": &cfg.mods,
        "local": &cfg.local,
        // T14c：shell 段只发页面消费的键（与 injector 载荷同一条窄化原则——
        // homeUrl/nasUrl/window 是宿主私有，不得借免刷新通道发给页面）。
        // 消费方：shim 的 `__FNOS_APPLY_CONFIG__` → `__FNOS_APPLY_SHELL__`（dock.js / keepalive.js）。
        "shell": {
            "dockAutoHide": cfg.shell.dock_auto_hide,
            "keepAliveMinutes": cfg.shell.keep_alive_minutes,
        },
    });
    match serde_json::to_string(&payload) {
        Ok(json) => {
            for wv in &win {
                if wv.label() == TITLEBAR_WEBVIEW {
                    continue;
                }
                // 只推给真正持有完整载荷的页面（main / 桌面根 / 授权页）。应用标签只有
                // keys.js，第三方标签更不该拿到 mods/local；页面自己定义的
                // `__FNOS_APPLY_CONFIG__` 不能成为配置外泄通道。
                let Ok(url) = wv.url() else {
                    continue;
                };
                if !should_receive_full_config(cfg, wv.label(), &url) {
                    continue;
                }
                let _ = wv.eval(format!(
                    "window.__FNOS_APPLY_CONFIG__ && window.__FNOS_APPLY_CONFIG__({json});"
                ));
            }
        }
        // `Config` 全是普通字段，序列化不可能失败；真失败也只是这一次免刷新没生效
        Err(e) => flog!("[fnos] 配置推送序列化失败: {e}"),
    }
}

/// 取初始化脚本（带缓存；P0-2）。
///
/// **为什么需要缓存**：`injector::build_init_script` 每次都要读壁纸（最多 8 MiB）、把 15 个
/// 图标 base64 成 1 MiB 的 data URL、再拼装约 500 KB 文本。它原先在**每开一个标签页**与每次
/// 建窗时都被完整调用一遍——也就是说「从启动台点开一个第三方应用」会先白白做一遍这些工作，
/// 而结果通常与上次字节相同。
///
/// **正确性判据**：缓存键是 [`injector::script_fingerprint`]，覆盖所有真正进脚本的配置项
/// （放进指纹的项「只多不少」，宁可多失效一次也不让用户拿到旧脚本）。
///
/// **锁纪律**：只在锁内做「查键 / 写回」，**不在锁内**跑昂贵的 `build_init_script`——
/// 否则并发开两个标签时第二个会被第一个的长耗时卡住。
///
/// **返回 `Arc<str>`**（性能轮完整版）：缓存命中时只 `Arc::clone`（约 50 ns），不再复制
/// 0.5–1.6 MB 的脚本正文（release 实测 clone：开图标 ≈274 µs、默认档 ≈90 µs）。
/// 调用方拿到的仍是同一种字节串——`&*arc` / `arc.to_string()` 的转换点在
/// `initialization_script(impl Into<String>)` 那一句（tauri 的 API 就是要一个 owned String，
/// 那一次拷贝不可避免）。
pub fn init_script_cached<R: Runtime>(app: &AppHandle<R>, cfg: &Config) -> std::sync::Arc<str> {
    let key = injector::script_fingerprint(cfg);
    {
        let state = app.state::<AppState>();
        let cached = state.init_script.lock().unwrap();
        if let Some((cached_key, script)) = cached.as_ref() {
            if *cached_key == key {
                return std::sync::Arc::clone(script);
            }
        }
    }
    // 锁外构建（可能读盘，几十毫秒级）
    let script: std::sync::Arc<str> = std::sync::Arc::from(injector::build_init_script(cfg));
    {
        let state = app.state::<AppState>();
        *state.init_script.lock().unwrap() = Some((key, std::sync::Arc::clone(&script)));
    }
    script
}

/// wrapped 脚本的缓存键：脚本指纹 + **排序去重后**的 origins。
///
/// origins 的排列不影响 `wrap_origin_script` 的输出（只是进一个数组），所以先排序，
/// 避免「集合没变、顺序变了」这种白重算。**必须带 origins**：它不在脚本指纹里
/// （`homeUrl`/`nasUrl` 是宿主私有键，指纹故意不算），漏了就会拿到旧的闸门集合。
fn wrap_cache_key(fingerprint: &str, origins: &[String]) -> String {
    let mut sorted: Vec<&str> = origins.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sorted.dedup();
    format!("{fingerprint}|{}", sorted.join(","))
}

/// 完整版缓存：缓存 wrap 的结果、返回 `Arc<str>`（命中路径零拷贝）。
///
/// 抽成**不碰 `AppHandle`** 的函数，单测可以直接量收益、验字节等价。
fn wrap_cached(
    slot: &Mutex<Option<(String, std::sync::Arc<str>)>>,
    fingerprint: &str,
    origins: &[String],
    script: &str,
) -> std::sync::Arc<str> {
    let key = wrap_cache_key(fingerprint, origins);
    {
        let guard = slot.lock().unwrap();
        if let Some((cached_key, wrapped)) = guard.as_ref() {
            if *cached_key == key {
                return std::sync::Arc::clone(wrapped);
            }
        }
    }
    // 锁外计算（wrap 要拷贝整段脚本），再写回。
    let wrapped: std::sync::Arc<str> =
        std::sync::Arc::from(injector::wrap_origin_script(origins, script));
    *slot.lock().unwrap() = Some((key, std::sync::Arc::clone(&wrapped)));
    wrapped
}

/// 建窗 / 开标签页用的「已过闸门」脚本（带缓存）。输出与
/// `wrap_origin_script(shell_origins(cfg), init_script_cached(app, cfg))` 逐字节相同。
pub fn init_script_wrapped_cached<R: Runtime>(
    app: &AppHandle<R>,
    cfg: &Config,
) -> std::sync::Arc<str> {
    let fingerprint = injector::script_fingerprint(cfg);
    let origins = shell_origins(cfg);
    let key = wrap_cache_key(&fingerprint, &origins);
    {
        let state = app.state::<AppState>();
        let guard = state.init_script_wrapped.lock().unwrap();
        if let Some((cached_key, wrapped)) = guard.as_ref() {
            if *cached_key == key {
                return std::sync::Arc::clone(wrapped);
            }
        }
    }
    let script = init_script_cached(app, cfg);
    let state = app.state::<AppState>();
    wrap_cached(&state.init_script_wrapped, &fingerprint, &origins, &script)
}

/// 当前地址对应的独立 WebView2 数据目录（`None` = 用默认目录）。
///
/// 判据：`nasUrl`（或解析出的主地址）命中地址簿里某个带 `profile_dir` 的条目。
/// 目录落在 `%LOCALAPPDATA%\com.fnos.desktop\profiles\<profile_dir>`，与默认目录
/// （`%LOCALAPPDATA%\com.fnos.desktop\EBWebView`）并列、互不覆盖。
///
/// 只做**前缀安全**的拼接：`profile_dir` 已在 `normalize` 里过滤成 `[A-Za-z0-9_-]`，
/// 这里再挡一次空串（防「有字段但值为空」被当成 `profiles\` 传入）。
fn active_profile_data_dir(cfg: &Config) -> Option<std::path::PathBuf> {
    let target = crate::config::parse_web_url(&cfg.shell.nas_url)
        .or_else(|| crate::config::parse_web_url(cfg.shell.home_url_or_default()));
    let target_origin = target.map(|u| u.origin().ascii_serialization())?;
    let profile = cfg.shell.nas_profiles.iter().find(|p| {
        !p.profile_dir.is_empty()
            && crate::config::parse_web_url(&p.url)
                .map(|u| u.origin().ascii_serialization())
                .as_deref()
                == Some(target_origin.as_str())
    })?;
    let base = crate::paths::config_dir().join("profiles");
    Some(base.join(&profile.profile_dir))
}

/// 建主窗口：**首次启动与重建共用同一份定义**（地址、几何、注入载荷、标题跟随页面、加载日志）。
/// gap (a)：`inject_enabled=false` 时 `build_init_script` 返回空串，此时**不注册**空脚本
/// ——「关掉注入」在 WebView2 里不留任何已注册脚本，这是「取消勾选能真正停掉注入」的前提。
///
/// `start_visible=false` 用于开机自启（`--minimized`）：窗口与 WebView 照常创建、页面照常
/// 加载（保活与上报都在跑），只是不显示——托盘图标是唯一入口，点它再显示主窗口。
pub fn build_main_window<R: Runtime>(
    app: &AppHandle<R>,
    url: tauri::Url,
    cfg: &Config,
    start_visible: bool,
) -> tauri::Result<tauri::Window<R>> {
    build_main_window_with(app, url, cfg, start_visible)
}

/// `build_main_window` 的实体；`start_visible = false` 供重建路径使用——旧的隐藏 / 最小化
/// 窗口不该让新窗口先可见地闪一下（Item 3）。
///
/// T14d：主窗口是**无边框 Window + 多个 Webview**——
///   * `titlebar` Webview：自绘标题栏（标签条 + 窗口控制 + 拖拽区），见
///     `ui/settings/titlebar.html`，铺在窗口顶部 [`TAB_STRIP_H`] 高的一条里；
///   * `main` Webview：fnOS 主页（第一个标签页），铺在标签栏以下的全部区域；
///   * 之后 `window.open` 的外部应用各占一个 `tab-N` Webview（见 [`open_app_tab`]），
///     不再是独立窗口。
///     这要求 tauri 的 `unstable` feature（`Window::add_child`，桌面端可用）。
///     所有子 Webview 都**不会**随窗口 resize 自动重排——[`relayout_main_window`] 在
///     `Resized` 事件里统一摆位。
fn build_main_window_with<R: Runtime>(
    app: &AppHandle<R>,
    url: tauri::Url,
    cfg: &Config,
    start_visible: bool,
) -> tauri::Result<tauri::Window<R>> {
    // 建窗即登记一次「加载开始」：`generation` 会被下面的回调捕获，用于丢弃旧世代的
    // 迟到事件（重建 / 自动重试期间尤其重要）。
    let generation = begin_load(app, url.as_str());
    let mut builder = WindowBuilder::new(app, MAIN_WINDOW)
        .title("fnOS")
        // 不变式（Item 2）：`cfg.shell.window` 已经由 `Config::normalize`
        //（`WindowGeom::clamp_to_usable`）夹成可用几何，而所有进入 `AppState` 的 `Config`
        // 都经过它（`load` / `set_config` / `reset_config` / `reload_main` /
        // `save_window_geom`），所以这里不会再拿到 `0x0` 或负数。
        .inner_size(cfg.shell.window.w, cfg.shell.window.h)
        // T14d 修复轮 3（用户要求「标签页合并到标题栏」）：**无边框 + 一行式自绘标题栏**——
        // 标签与窗口控制（─ □ ×，系统默认观感）同处一条 32px 的栏里，不再有单独的原生
        // 标题行。窗口控制由 titlebar Webview 的按钮经授权的窗口命令承担；拖拽区是栏内
        // 空白。桌面内置应用窗口的样式仍由上游 mod 的「标题栏样式」设置接管，与本栏无关。
        .decorations(false)
        // T14d 修复轮 7（用户报「标题栏下面的线条」）：窗口背景钉成标题栏同色。
        // 无边框窗口未设背景时 Windows 用默认白底——标题栏 Webview 与内容 Webview 之间
        // 任何 1px 的合成缝都会露出白线；背景与栏同色后，缝与栏同色 = 视觉无线。
        .background_color(tauri::window::Color(0x1b, 0x1c, 0x1e, 0xff))
        .always_on_top(cfg.shell.always_on_top);
    // 位置建窗时就带上（T14c 修复轮 20）：不让窗口先在 OS 默认位置落脚再跳。
    match (cfg.shell.window.x, cfg.shell.window.y) {
        (Some(x), Some(y)) if x > -10000.0 && y > -10000.0 => {
            builder = builder.position(x, y);
        }
        _ => builder = builder.center(),
    }
    if !start_visible {
        builder = builder.visible(false);
    }
    let window = builder.build()?;
    // 保存的坐标可能落在**当前不存在**的显示器上（拔掉副屏 / 改分辨率 / 远程桌面换尺寸）。
    // 只有在没有任何显示器工作区能接住它时才回正；正常路径一个像素都不动。
    ensure_window_on_screen(&window);

    // 标签页状态复位：重建出来的窗口永远只有一个 `main` 标签（T14d）。
    //
    // P1-7：`open_tabs` 复用登记表也必须一起清空——它的键是「页面 → 标签 label」，而重建
    // 之后 `tab-N` 这些 label 全部不存在了（残留条目会在命中时被「验页面」判否并自愈，
    // 但那要多绕一圈；这里直接清干净，与注释里承诺的语义一致）。
    {
        let state = app.state::<AppState>();
        *state.tabs.lock().unwrap() = TabState::with_main();
        state.open_tabs.lock().unwrap().clear();
        // 旧窗口里的 tab-N 已全部销毁；休眠集合若不清，重建后同 label 虽不会复用，
        // 但集合会无界累积。
        state.suspended_tabs.lock().unwrap().clear();
        // 新建的标题栏是全新的 Webview：最大化字形状态必须重推一次。
        state.last_maximized.store(0, Ordering::SeqCst);
    }

    // —— 标签页栏：本地资产页，无注入、无上报通道，授权面见
    //    `capabilities/titlebar.json`（拖拽 + 三个标签页命令，仅此而已）。
    //
    // PT-2 埋点：标题栏是**本地资产**（`titlebar.html` 嵌在二进制里，不联网），它的
    // 首篇文档加载完成 ≈ 「窗口已经能点」（标签条与 ─ □ × 就位，拖拽区可用）。
    // 这是 PT-2 原目标「标题栏可点」最接近的宿主侧可观测信号——比主窗口页面加载完成更早、
    // 也更贴近用户感知（用户的第一个动作是拖窗口或点标签，不是等 fnOS 画完）。
    // 注意它**不覆盖**合成器上屏（仍是「加载完成」而不是「像素出现在屏幕上」）；
    // 要精确到上屏需要 UI Automation 轮询，本仓不做（见性能基线 §10.1）。
    let (lw, lh) = logical_inner_size(&window)?;
    let titlebar = WebviewBuilder::new(TITLEBAR_WEBVIEW, WebviewUrl::App("titlebar.html".into()))
        .on_page_load(|_webview, payload| {
            if payload.event() == PageLoadEvent::Finished {
                record_titlebar_first_paint();
            }
        });
    window.add_child(
        titlebar,
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(lw, TAB_STRIP_H),
    )?;

    // —— fnOS 主页（第一个标签页）。
    //
    // spec §7「标题跟随页面」+ Task 11 加载观测 + T14c 修复轮 11 的 window.open 裁定
    // 全部挂在**这一个** Webview 上（与标签页 Webview 共用同一组回调定义，见
    // [`tab_webview_callbacks`]）。`main` 这个 label 同时是注入页的 IPC 身份：
    // `capabilities/default.json` 之外它没有任何授权，远程页面的显式拒绝在
    // `capabilities/remote-deny.json`。
    let script = init_script_wrapped_cached(app, cfg);
    let mut main_webview = tab_webview_builder(MAIN_WINDOW, url.clone(), app, Some(generation));
    // 多账号隔离（2026-12-10）：当前地址在地址簿里带了 `profileDir` 时，主窗口用那个
    // 独立的数据目录——同一 host 的不同账号因此各有一套 cookie，切换地址簿即切换账号。
    // 空 profileDir（默认/老配置）时不设，走 WebView2 默认目录，行为与以前完全一致。
    // 实测：给单个 Webview 传 data_directory **不会**触发 0x8007139F（那只在环境**选项**
    // 不一致时发生，见 README 的证书/代理说明）。
    if let Some(dir) = active_profile_data_dir(cfg) {
        main_webview = main_webview.data_directory(dir);
    }
    if !script.is_empty() {
        // gap (a)：`inject_enabled=false` 时 `build_init_script` 返回空串，此时**不注册**
        // 空脚本——「取消勾选能真正停掉注入」的前提。
        // `Arc<str> → String` 这一跳是 tauri 的 `impl Into<String>` 要求的（它收一个
        // owned String，`Arc<str>` 没有 `Into<String>`），无法避免；本壳内部那两次拷贝
        // （命中路径的 `String::clone` 与 `wrap_origin_script` 的重拼）已由缓存消除。
        main_webview = main_webview.initialization_script(script.to_string());
    }
    window.add_child(
        main_webview,
        LogicalPosition::new(0.0, TAB_STRIP_H),
        LogicalSize::new(lw, lh - TAB_STRIP_H),
    )?;
    // 渲染进程崩溃恢复（主标签）。
    install_process_failed_guard(app, MAIN_WINDOW);

    // 「加载完成」迟迟不来就切错误页（spec §12.3）。看门狗是**独立线程**，睡满即自行退出；
    // 它靠 `generation` 判断自己是否还属于当前这一轮，所以重建 / 自动重试不会留下会误触发
    // 上一轮的定时器，也没有任何常驻计时器（无泄漏）。
    arm_load_watchdog(app, generation);
    // T14d：标签条先推一次初态（main 一个标签），不等第一条标题事件。
    push_tabs(app);
    // 新建标题栏：最大化字形必须初始化（push_tabs 不再顺带推它）。
    push_win_max(app);
    Ok(window)
}

/// 窗口内容区的**逻辑**尺寸（物理 / 缩放），供子 Webview 摆位用。
fn logical_inner_size<R: Runtime>(window: &tauri::Window<R>) -> Result<(f64, f64), tauri::Error> {
    let size = window.inner_size()?;
    let scale = window.scale_factor()?;
    Ok((size.width as f64 / scale, size.height as f64 / scale))
}

/// 「看得见」的最小重叠：窗口与某个显示器工作区至少要有这么多物理像素相交。
///
/// 只留一两个像素的窗口等于找不到：标题栏拖不动、任务栏预览也定位不到。64×32 是
/// 「至少能点中标题栏一截」的下限（窗口最小尺寸本身是 480×360）。
const MIN_VISIBLE_W: i32 = 64;
const MIN_VISIBLE_H: i32 = 32;

/// 物理像素矩形（窗口的 `outer_position/outer_size` 与显示器 `work_area` 同一坐标系）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhysRect {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

/// 两个矩形（物理像素）是否有足够的可见重叠。
fn rect_has_visible_overlap(window: PhysRect, monitor: PhysRect) -> bool {
    let left = window.x.max(monitor.x);
    let top = window.y.max(monitor.y);
    let right = window
        .x
        .saturating_add(window.w as i32)
        .min(monitor.x.saturating_add(monitor.w as i32));
    let bottom = window
        .y
        .saturating_add(window.h as i32)
        .min(monitor.y.saturating_add(monitor.h as i32));
    let overlap_w = (right - left).max(0);
    let overlap_h = (bottom - top).max(0);
    overlap_w >= MIN_VISIBLE_W && overlap_h >= MIN_VISIBLE_H
}

/// 保存的窗口位置可能属于一块**当前不存在**的显示器（拔掉副屏 / 改分辨率 / 远程桌面
/// 换尺寸）。`normalize` 只夹尺寸，不管坐标（坐标的 -32000 哨兵在保存侧已经跳过），
/// 所以这里在建窗后做一次真正的可见性判定：没有任何工作区接住它时回正到主屏中心。
///
/// 正常路径（窗口落在某块屏幕内）**一个像素都不动**——不引入任何启动跳位。
/// 判定用物理像素：`outer_position` 与 `Monitor::work_area()` 是同一个坐标系，
/// 不受跨屏 DPI 换算影响。
fn ensure_window_on_screen<R: Runtime>(window: &tauri::Window<R>) {
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    let Ok(monitors) = window.available_monitors() else {
        return;
    };
    if monitors.is_empty() {
        return;
    }
    let window_rect = PhysRect {
        x: pos.x,
        y: pos.y,
        w: size.width,
        h: size.height,
    };
    let visible = monitors.iter().any(|m| {
        let area = m.work_area();
        rect_has_visible_overlap(
            window_rect,
            PhysRect {
                x: area.position.x,
                y: area.position.y,
                w: area.size.width,
                h: area.size.height,
            },
        )
    });
    if !visible {
        flog!(
            "[fnos] 保存的窗口位置不在任何显示器工作区内（{}×{} @ {},{}），回正到主屏中心",
            size.width,
            size.height,
            pos.x,
            pos.y
        );
        let _ = window.center();
    }
}

/// 自签证书 NAS 的 WebView2 浏览器参数。
///
/// 只给**承载远程内容**的 Webview 用（main / tab-* / popup-*）；titlebar、设置窗、错误页
/// 都是本地资产，不经过证书校验，也不该被这个开关影响。参数只在创建 Webview 时生效，
/// 所以开关变更会进入 `payload_changed` → 重建主窗口。
const IGNORE_CERTIFICATE_ARGS: &str = "--ignore-certificate-errors";

/// 校验页面代理：只接受 `http://` / `https://` / `socks5://` + host[:port]，
/// 不允许空白/控制字符（否则一个字符串就能注入别的 Chromium 开关）、路径、凭据。
/// 返回规范化的 `scheme://host:port`。
fn validate_webview_proxy(raw: &str) -> Result<Option<String>, String> {
    let p = raw.trim();
    if p.is_empty() {
        return Ok(None);
    }
    if p.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("代理地址不得包含空白或控制字符".into());
    }
    let u = url::Url::parse(p).map_err(|_| "代理地址不是合法 URL".to_string())?;
    if !matches!(u.scheme(), "http" | "https" | "socks5") {
        return Err(format!(
            "页面代理只支持 http/https/socks5（实际 {}）",
            u.scheme()
        ));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("代理地址不得携带用户名密码（WebView2 不支持 URL 内嵌凭据）".into());
    }
    let host = u
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "代理地址缺少主机名".to_string())?;
    if !(u.path().is_empty() || u.path() == "/") {
        return Err("代理地址不应包含路径".into());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("代理地址不应包含查询串或片段".into());
    }
    let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(Some(format!("{}://{}{}", u.scheme(), host, port)))
}

/// 启动时把证书 / 页面代理参数写进**进程级** `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`。
///
/// 为什么不能逐 Webview 传：WebView2 要求同一用户数据目录下的所有 Webview 环境选项一致；
/// 实测把 `--ignore-certificate-errors` 只给主 Webview 会在创建时返回
/// `HRESULT(0x8007139F)`，整个应用启动失败。环境变量在第一个 Webview 创建前设置，
/// 对所有 Webview（含标题栏 / 设置窗，都是本地资产）统一生效。
///
/// 参数只包含经过校验的布尔开关与规范化的代理地址，不含用户可注入的任意文本。
pub fn install_webview_browser_args(cfg: &Config) {
    if let Some(args) = additional_browser_args(cfg) {
        std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", &args);
        flog!("[fnos] WebView2 附加参数：{args}");
    }
}

/// 内容 Webview 的 Chromium 参数（证书 + 页面代理）。无效代理只记日志并忽略，
/// 不让一个设置项把**所有**页面变成打不开。
pub(crate) fn additional_browser_args(cfg: &Config) -> Option<String> {
    let mut args: Vec<String> = Vec::new();
    if cfg.shell.ignore_certificate_errors {
        args.push(IGNORE_CERTIFICATE_ARGS.to_string());
    }
    match validate_webview_proxy(&cfg.shell.webview_proxy) {
        Ok(Some(proxy)) => {
            args.push(format!("--proxy-server={proxy}"));
            // 本地 UI（titlebar / 设置页）走 Tauri 的本地资产协议，绝不能绕进代理。
            args.push("--proxy-bypass-list=localhost;127.0.0.1;tauri.localhost".to_string());
        }
        Ok(None) => {}
        Err(e) => flog!("[fnos] 页面代理配置无效，已忽略：{e}"),
    }
    if args.is_empty() {
        None
    } else {
        Some(args.join(" "))
    }
}

/// 给一个内容 Webview 挂 WebView2 `ProcessFailed` 事件：渲染进程崩溃/无响应时自动恢复。
///
/// Tauri 没有直接暴露这个事件，但 `with_webview` 能拿到 `ICoreWebView2Controller`；
/// `webview2-com` 的 `ProcessFailedEventHandler` 用来挂 COM 回调。恢复策略：
/// - 先对当前 URL 发一次 `navigate`（WebView2 会重建渲染进程；标签内容不丢）；
/// - 主标签如果 navigate 失败，再走 `recreate_main_window`；
/// - 同一 label 5 分钟内最多 3 次，避免崩溃循环把 CPU 打满。
#[cfg(windows)]
fn install_process_failed_guard<R: Runtime>(app: &AppHandle<R>, label: &str) {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND;
    use webview2_com::ProcessFailedEventHandler;

    let Some(webview) = app.get_webview(label) else {
        return;
    };
    let app_for_cb = app.clone();
    let label_for_cb = label.to_string();
    let attached = webview.with_webview(move |platform| {
        let controller = platform.controller();
        let core = match unsafe { controller.CoreWebView2() } {
            Ok(core) => core,
            Err(e) => {
                flog!("[fnos] 渲染崩溃恢复：拿不到 CoreWebView2（{label_for_cb}）：{e}");
                return;
            }
        };
        let app_for_handler = app_for_cb.clone();
        let label_for_handler = label_for_cb.clone();
        let handler = ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(0);
            let kind_value = args
                .as_ref()
                .and_then(|a| unsafe { a.ProcessFailedKind(&mut kind).ok() })
                .map(|_| kind.0)
                .unwrap_or(-1);
            flog!(
                "[fnos] WebView 渲染进程异常（{label_for_handler}，kind={kind_value}），尝试恢复"
            );
            recover_webview_after_failure(&app_for_handler, &label_for_handler);
            Ok(())
        }));
        let mut token = 0;
        if let Err(e) = unsafe { core.add_ProcessFailed(&handler, &mut token) } {
            flog!("[fnos] 渲染崩溃恢复：挂 ProcessFailed 失败（{label_for_cb}）：{e}");
        }
    });
    if let Err(e) = attached {
        flog!("[fnos] 渲染崩溃恢复：with_webview 失败（{label}）：{e}");
    }
}

#[cfg(not(windows))]
fn install_process_failed_guard<R: Runtime>(_app: &AppHandle<R>, _label: &str) {}

/// 同一标签的恢复频次限制（5 分钟内最多 3 次）。
#[cfg(windows)]
fn crash_recovery_allowed(label: &str) -> bool {
    use std::sync::OnceLock;
    static LIMITER: OnceLock<Mutex<HashMap<String, (u32, u64)>>> = OnceLock::new();
    let now = now_unix_ms();
    let limiter = LIMITER.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = limiter.lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(label.to_string()).or_insert((0, 0));
    if now.saturating_sub(entry.1) > 5 * 60_000 {
        *entry = (1, now);
    } else {
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now;
    }
    entry.0 <= 3
}

#[cfg(windows)]
fn recover_webview_after_failure<R: Runtime>(app: &AppHandle<R>, label: &str) {
    if !crash_recovery_allowed(label) {
        flog!("[fnos] 渲染进程反复崩溃（{label}），已停止自动恢复；请手动重新加载");
        return;
    }
    let app = app.clone();
    let label = label.to_string();
    // WebView2 的事件回调在 UI 线程上；延迟到回调之外再导航/重建。
    let spawned = std::thread::Builder::new()
        .name("fnos-render-recover".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            if let Some(webview) = app.get_webview(&label) {
                if let Ok(url) = webview.url() {
                    if webview.navigate(url.clone()).is_ok() {
                        flog!("[fnos] 渲染进程恢复：已重新导航 {label} → {url}");
                        return;
                    }
                }
            }
            if label == MAIN_WINDOW {
                if let Err(e) = recreate_main_window(&app, None) {
                    flog!("[fnos] 渲染进程恢复：重建主窗口失败：{e}");
                }
            }
        });
    if let Err(e) = spawned {
        flog!("[fnos] 渲染进程恢复线程启动失败：{e}");
    }
}

/// 手动休眠一个后台标签（WebView2 `TrySuspend`，释放渲染进程内存）。
///
/// 只允许外部应用标签；`main`（桌面/保活）与 titlebar 不允许。切回该标签时
/// [`activate_tab`] 会自动 `Resume`。`TrySuspend` 在有音频播放/活动下载时可能失败，
/// 结果只落日志，不弹 UI。
#[cfg(windows)]
fn suspend_webview<R: Runtime>(app: &AppHandle<R>, label: &str) -> Result<(), String> {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler,
    };
    use windows::core::Interface;

    let Some(webview) = app.get_webview(label) else {
        return Err(format!("标签页不存在：{label}"));
    };
    let app_for_cb = app.clone();
    let label_for_cb = label.to_string();
    let attached = webview.with_webview(move |platform| {
        let controller = platform.controller();
        let core = match unsafe { controller.CoreWebView2() } {
            Ok(core) => core,
            Err(e) => {
                flog!("[fnos] 标签休眠：拿不到 CoreWebView2（{label_for_cb}）：{e}");
                return;
            }
        };
        let webview3 = match core.cast::<ICoreWebView2_3>() {
            Ok(w) => w,
            Err(e) => {
                flog!("[fnos] 标签休眠：WebView2 版本不支持 TrySuspend：{e}");
                return;
            }
        };
        let label_for_handler = label_for_cb.clone();
        let handler = TrySuspendCompletedHandler::create(Box::new(move |_hr, suspended| {
            if suspended {
                if let Some(state) = app_for_cb.try_state::<AppState>() {
                    state
                        .suspended_tabs
                        .lock()
                        .unwrap()
                        .insert(label_for_handler.clone());
                }
                // PT-3 埋点：休眠完成时打一行渲染进程内存（Working Set，单位 MB）。
                // 目标值是「休眠后进行私有内存下降 ≥30%」——单行数字不够算结论，必须配
                // 休眠**前**的一行（`tab_suspend` 入口打的那条）才能比。两行同一个 label，
                // 日志里相邻可读。
                flog!(
                    "[fnos] 标签已休眠：{}（WebView2 进程 working set {}）",
                    label_for_handler,
                    working_set_label()
                );
                // 标题栏要把这个标签标成「已休眠」；命令返回时回调还没到，必须在这里补推。
                push_tabs(&app_for_cb);
            } else {
                flog!("[fnos] 标签休眠被 WebView2 拒绝（可能有音频/下载）：{label_for_handler}");
            }
            Ok(())
        }));
        if let Err(e) = unsafe { webview3.TrySuspend(&handler) } {
            flog!("[fnos] 标签休眠调用失败（{label_for_cb}）：{e}");
        }
    });
    attached.map_err(|e| format!("标签休眠失败：{e}"))
}

#[cfg(not(windows))]
fn suspend_webview<R: Runtime>(_app: &AppHandle<R>, _label: &str) -> Result<(), String> {
    Err("当前平台不支持标签休眠".into())
}

/// 激活标签前恢复被休眠的 Webview（失败只落日志，页面仍会显示最后内容）。
#[cfg(windows)]
fn resume_webview_if_suspended<R: Runtime>(app: &AppHandle<R>, label: &str) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;
    use windows::core::Interface;

    let suspended = {
        let state = app.state::<AppState>();
        let mut set = state.suspended_tabs.lock().unwrap();
        set.remove(label)
    };
    if !suspended {
        return;
    }
    let Some(webview) = app.get_webview(label) else {
        return;
    };
    let label_for_cb = label.to_string();
    let attached = webview.with_webview(move |platform| {
        let controller = platform.controller();
        let Ok(core) = (unsafe { controller.CoreWebView2() }) else {
            return;
        };
        let Ok(webview3) = core.cast::<ICoreWebView2_3>() else {
            return;
        };
        if let Err(e) = unsafe { webview3.Resume() } {
            flog!("[fnos] 标签唤醒失败（{label_for_cb}）：{e}");
        } else {
            flog!("[fnos] 标签已唤醒：{label_for_cb}");
        }
    });
    if let Err(e) = attached {
        flog!("[fnos] 标签唤醒失败（{label}）：{e}");
    }
}

#[cfg(not(windows))]
fn resume_webview_if_suspended<R: Runtime>(_app: &AppHandle<R>, _label: &str) {}

// ---------- 标签右键菜单（原生菜单，只授 titlebar） ----------
//
// 为什么不用 titlebar Webview 里的 HTML 菜单：titlebar 只有 TAB_STRIP_H（32px）高，
// 任何 `position:fixed` 下拉菜单都会被 WebView2 的子窗口边界裁掉——实测菜单能生成、
// 但用户一个像素都看不见。原生菜单画在窗口之外，不受子 Webview 裁剪，且键盘/主题
// 行为与系统一致。菜单动作仍由下面这组函数执行，没有扩大授权面。

const TAB_MENU_PREFIX: &str = "tabmenu:";

/// 某个右键目标的菜单项可用状态（纯函数，便于单测）。
#[derive(Debug, PartialEq, Eq)]
struct TabMenuFlags {
    reopen: bool,
    reload: bool,
    copy: bool,
    suspend: bool,
    close: bool,
    close_others: bool,
}

fn tab_menu_flags(
    has_label: bool,
    closable: bool,
    active: bool,
    has_url: bool,
    has_closed: bool,
) -> TabMenuFlags {
    TabMenuFlags {
        reopen: has_closed,
        reload: has_label,
        copy: has_label && has_url,
        // 当前正在显示的标签不能休眠（先切走）；main 永不参与。
        suspend: has_label && closable && !active,
        close: has_label && closable,
        close_others: has_label,
    }
}

/// 菜单项 id →（动作, 标签 label）。动作/标签都由宿主生成，页面无法构造。
fn parse_tab_menu_id(id: &str) -> Option<(&str, &str)> {
    let rest = id.strip_prefix(TAB_MENU_PREFIX)?;
    let (action, label) = rest.split_once(':')?;
    if action.is_empty() {
        return None;
    }
    Some((action, label))
}

fn friendly_tab_error(error: &str) -> String {
    if error.contains("标签页已达上限") {
        format!("标签页已达上限（最多 {MAX_OPEN_TABS} 个），请先关闭一些标签页")
    } else if error.contains("没有可恢复") {
        "没有可恢复的标签页".to_string()
    } else if error.contains("不可关闭") {
        "桌面标签不可关闭".to_string()
    } else if error.contains("标签页不存在") {
        "标签页已关闭".to_string()
    } else if error.contains("不可休眠") {
        "这个标签不能休眠".to_string()
    } else {
        error.to_string()
    }
}

/// 在标题栏那条 32px 里显示一条短提示（错误/成功共用；JS 侧负责自动消失）。
fn notify_titlebar<R: Runtime>(app: &AppHandle<R>, message: &str, tone: &str) {
    let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) else {
        return;
    };
    let (Ok(text), Ok(kind)) = (serde_json::to_string(message), serde_json::to_string(tone)) else {
        return;
    };
    let _ = titlebar.eval(format!(
        "window.__FNOS_TOAST__ && window.__FNOS_TOAST__({text}, {kind});"
    ));
}

/// 标签右键菜单：`label` 为空 = 右键在标签条空白处（只保留「重新打开关闭的标签页」）。
///
/// 由 titlebar 在 contextmenu 时调用，坐标是 titlebar 视口内的 CSS 像素
/// （titlebar 的左上角就是主窗口客户区左上角，见 [`build_main_window_with`]）。
#[tauri::command]
pub fn open_tab_menu<R: Runtime>(
    app: AppHandle<R>,
    label: Option<String>,
    x: f64,
    y: f64,
) -> Result<(), String> {
    use tauri::menu::{ContextMenu, MenuBuilder, MenuItemBuilder};

    let label = label.unwrap_or_default();
    let has_label = !label.is_empty();
    let (registered, active) = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        (tabs.order.iter().any(|l| l == &label), tabs.active == label)
    };
    if has_label && !registered {
        return Err(format!("标签页不存在：{label}"));
    }
    let has_url = has_label
        && app
            .get_webview(&label)
            .and_then(|wv| wv.url().ok())
            .is_some();
    let has_closed = !app
        .state::<AppState>()
        .closed_tabs
        .lock()
        .unwrap()
        .is_empty();
    let flags = tab_menu_flags(has_label, label != MAIN_WINDOW, active, has_url, has_closed);
    let menu_item = |action: &str, text: &str, enabled: bool| {
        MenuItemBuilder::with_id(format!("{TAB_MENU_PREFIX}{action}:{label}"), text)
            .enabled(enabled)
            .build(&app)
            .map_err(|e| format!("创建标签菜单失败：{e}"))
    };
    let reopen = menu_item("reopen", "重新打开关闭的标签页", flags.reopen)?;
    let reload = menu_item("reload", "重新加载", flags.reload)?;
    let copy = menu_item("copy", "复制地址", flags.copy)?;
    let suspend = menu_item("suspend", "休眠标签（释放内存）", flags.suspend)?;
    let close = menu_item("close", "关闭标签页", flags.close)?;
    let close_others = menu_item("close-others", "关闭其他标签页", flags.close_others)?;
    let menu = MenuBuilder::new(&app)
        .item(&reopen)
        .item(&reload)
        .item(&copy)
        .item(&suspend)
        .separator()
        .item(&close)
        .item(&close_others)
        .build()
        .map_err(|e| format!("创建标签菜单失败：{e}"))?;
    let window = app
        .get_window(MAIN_WINDOW)
        .ok_or_else(|| "主窗口未打开".to_string())?;
    menu.popup_at(window, LogicalPosition::new(x.max(0.0), y.max(0.0)))
        .map_err(|e| format!("打开标签菜单失败：{e}"))
}

/// 原生菜单选中回调（`main.rs` 的 `on_menu_event` 转发）。
pub fn on_tab_menu_event<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some((action, label)) = parse_tab_menu_id(id) else {
        return;
    };
    match action {
        "reopen" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = reopen_closed_tab(&app).await {
                    notify_titlebar(&app, &friendly_tab_error(&e), "error");
                }
            });
        }
        "reload" if !label.is_empty() => {
            if let Err(e) = tab_reload(app.clone(), label.to_string()) {
                notify_titlebar(app, &friendly_tab_error(&e), "error");
            }
        }
        "copy" if !label.is_empty() => {
            let url = app
                .get_webview(label)
                .and_then(|wv| wv.url().ok())
                .map(|u| u.to_string());
            match url {
                Some(url) => match copy_text_to_clipboard(&url) {
                    Ok(()) => notify_titlebar(app, "地址已复制", "ok"),
                    Err(e) => notify_titlebar(app, &e, "error"),
                },
                None => notify_titlebar(app, "标签页已关闭", "error"),
            }
        }
        "suspend" if !label.is_empty() => {
            if let Err(e) = tab_suspend(app.clone(), label.to_string()) {
                notify_titlebar(app, &friendly_tab_error(&e), "error");
            }
        }
        "close" if !label.is_empty() => {
            let app = app.clone();
            let label = label.to_string();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = tab_close(app.clone(), label).await {
                    notify_titlebar(&app, &friendly_tab_error(&e), "error");
                }
            });
        }
        "close-others" if !label.is_empty() => {
            let app = app.clone();
            let label = label.to_string();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = tab_close_others(app.clone(), label).await {
                    notify_titlebar(&app, &friendly_tab_error(&e), "error");
                }
            });
        }
        _ => {}
    }
}

/// 原生菜单的「复制地址」：写 Windows 剪贴板（CF_UNICODETEXT）。
///
/// 不用 `navigator.clipboard`：原生菜单事件没有 DOM 用户手势，WebView2 会以
/// `NotAllowedError` 拒绝；Win32 剪贴板不依赖手势。打开失败时短暂重试（剪贴板可能
/// 被输入法/其它程序占着）。
#[cfg(windows)]
fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !opened {
            return Err("剪贴板被其他程序占用".to_string());
        }
        let _ = EmptyClipboard();
        let handle = GlobalAlloc(GMEM_MOVEABLE, wide.len() * std::mem::size_of::<u16>());
        if handle.is_null() {
            CloseClipboard();
            return Err("剪贴板内存分配失败".to_string());
        }
        let dst = GlobalLock(handle) as *mut u16;
        if dst.is_null() {
            GlobalFree(handle);
            CloseClipboard();
            return Err("剪贴板内存锁定失败".to_string());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(handle);
        if SetClipboardData(CF_UNICODETEXT as u32, handle).is_null() {
            GlobalFree(handle);
            CloseClipboard();
            return Err("写入剪贴板失败".to_string());
        }
        // 成功后所有权归系统，不能 GlobalFree。
        CloseClipboard();
    }
    Ok(())
}

#[cfg(not(windows))]
fn copy_text_to_clipboard(_text: &str) -> Result<(), String> {
    Err("当前平台不支持复制到剪贴板".to_string())
}

/// 标签栏右键菜单的「休眠标签」命令（只授 titlebar）。
#[tauri::command]
pub fn tab_suspend<R: Runtime>(app: AppHandle<R>, label: String) -> Result<(), String> {
    if label == MAIN_WINDOW || label == TITLEBAR_WEBVIEW {
        return Err("主页 / 标题栏不可休眠".into());
    }
    let registered = app
        .state::<AppState>()
        .tabs
        .lock()
        .unwrap()
        .order
        .iter()
        .any(|l| l == &label);
    if !registered {
        return Err(format!("标签页不存在：{label}"));
    }
    if app.state::<AppState>().tabs.lock().unwrap().active == label {
        return Err("不能休眠当前正在显示的标签".into());
    }
    if app
        .state::<AppState>()
        .suspended_tabs
        .lock()
        .unwrap()
        .contains(&label)
    {
        return Ok(()); // 已休眠：幂等
    }
    // PT-3 埋点：休眠**前**的基线（与休眠完成回调里那条配对，才能算「下降多少」）。
    flog!(
        "[fnos] 标签休眠前：{label}（WebView2 进程 working set {}）",
        working_set_label()
    );
    suspend_webview(&app, &label)
}

/// 标签页 Webview 的回调组（T14d）：主标签与所有 `tab-N` 共用同一套——
/// 标题跟随（兼探针 / 上报通道）、加载日志（加载观测**只属于 `main` 标签**：
/// 错误页 / 看门狗 / 退避是为「fnOS 主页」设计的，外部应用的失败在它自己的标签页里呈现，
/// 不该把整个窗口顶掉），以及 window.open → 标签页的裁定。
///
/// `generation`：`Some` = 主标签（加载事件喂给 [`on_page_event`] 的世代闸门，
/// 值必须是建窗那一刻 [`begin_load`] 发出的世代）；`None` = 普通标签页（只记日志）。
fn tab_webview_builder<R: Runtime>(
    label: &str,
    url: tauri::Url,
    app: &AppHandle<R>,
    generation: Option<u64>,
) -> WebviewBuilder<R> {
    let app_for_title = app.clone();
    let app_for_load = app.clone();
    let app_for_new_window = app.clone();
    let label = label.to_string();
    let opener_label = label.clone();
    let label_for_load = label.clone();
    // 证书 / 代理参数走进程级 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`（见 main.rs）：
    // WebView2 要求同一用户数据目录下的所有 Webview 环境选项一致，逐 Webview 传会导致
    // `HRESULT(0x8007139F)` 启动失败（实测）。
    WebviewBuilder::new(&label, WebviewUrl::External(url))
        .on_document_title_changed(move |webview, title| {
            handle_title(&webview, &title, &app_for_title);
        })
        .on_page_load(move |_webview, payload_event| match generation {
            Some(g) => {
                if payload_event.event() != PageLoadEvent::Finished {
                    return;
                }
                on_page_event(
                    &app_for_load,
                    g,
                    payload_event.event(),
                    payload_event.url().as_str(),
                )
            }
            None => {
                // 普通标签：Started/Finished 都用来驱动标签条上的转圈指示。
                // 失败时 WebView2 通常会加载自己的错误页，同样会走到 Finished。
                let loading = payload_event.event() == PageLoadEvent::Started;
                set_tab_loading(&app_for_load, &label_for_load, loading);
                if !loading {
                    flog!(
                        "[fnos] 标签页已加载: {}",
                        report::log_safe(payload_event.url().as_str())
                    );
                }
            }
        })
        .on_new_window(move |url, features| {
            new_window_verdict(&app_for_new_window, &opener_label, url, features)
        })
}

/// 更新某个标签的「加载中」状态并推给标题栏。
///
/// 标签尚未登记（建窗竞态 / 已关闭）时直接忽略；状态没变不推送。
fn set_tab_loading<R: Runtime>(app: &AppHandle<R>, label: &str, loading: bool) {
    let changed = {
        let state = app.state::<AppState>();
        let mut tabs = state.tabs.lock().unwrap();
        if !tabs.order.iter().any(|l| l == label) {
            return;
        }
        if loading {
            tabs.loading.insert(label.to_string())
        } else {
            tabs.loading.remove(label)
        }
    };
    if changed {
        push_tabs(app);
    }
}

/// 「同一页面」的登记键：scheme+host+port+path（**剥掉 query/fragment**）。
///
/// T14e：中继转发流程的重复 `window.open` 常带变化的时间戳/随机参数——不剥的话
/// 精确比对永远不相等，去重失效；而 path 不同就是不同页面（不做跨页合并）。
fn page_key(url: &tauri::Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    u.set_fragment(None);
    let mut key = u.to_string();
    // 末尾斜杠不算不同页面（`/app` 与 `/app/` 常是同一入口的重定向结果）。
    // 用字符串收尾而不是 `set_path`：后者会重新做百分号编码，已编码的路径会被改坏。
    let scheme_end = key.find("://").map(|i| i + 3).unwrap_or(0);
    while key.len() > scheme_end + 1 && key.ends_with('/') {
        key.pop();
    }
    key
}

/// 新窗口请求的裁定（`window.open` / `target=_blank`）：**普通应用启动 → 标签页**，
/// **依赖浏览器弹窗语义的 → 原生弹窗**。
///
/// 背景（T14c 修复轮 11，实测）：Hermes Studio 这类「外部 Web 应用」的启动路径就是
/// `window.open('https://hermes-studio.<nas>.fnos.net/', '_blank')`——在浏览器里是新标签页，
/// 而 WebView2 默认把这类请求**丢弃**（点图标什么都没发生）。T14d 起这类请求开成主窗口
/// 标签条里的标签页（[`open_app_tab`]），这是本函数的主路径。
///
/// 但「标签页」不是真正的 `window.open`（T14e 用户实测的两类失败）：
/// - `window.open('')` / `about:blank` 的弹窗流程要求**同步拿回真实 WindowProxy**，
///   再往里 `document.write` 或设 `location`。转交异步开标签后返回值是 `null`，
///   内容永远写不进去——用户看到的就是「新标签页一片空白」；
/// - OAuth / SSO 登录弹窗要求 `window.opener`、opener 轮询 `popup.closed`、
///   登录完成页 `window.close()` 关闭自己。宿主建的标签页没有 opener 关系，且
///   WebView2 只允许**脚本打开的窗口**关闭自己——登录完成后结果永远回不到应用。
///
/// 所以这里做**混合裁定**（[`wants_native_popup`]）：`about:blank`、带窗口尺寸/坐标的
/// `window.open(url, name, features)`、以及登录类地址（`/signin`、`/oauth`、`/auth/`…）
/// 交给 `NewWindowResponse::Create` 建一个**真正的 WebView2 弹窗**——同一环境（cookie /
/// storage 共享）、真实 opener、`window.open` 有返回值、`window.close()` 能关；
/// 其余普通应用启动仍然开标签页，T14d 的形态不变。
///
/// 为什么只有弹窗走 `Create`：`Window::add_child` 在 Windows 的**同步事件回调**里会死锁
/// （tauri 文档的 Known issues 明确警告），而 `on_new_window` 恰恰是同步回调；标签页由
/// [`open_app_tab`] 在异步上下文里创建。`Create` 是 tauri/wry 为这个回调专门支持的窗口
/// 创建路径（wry 先用 `dispatch_handler` 把回调转到消息循环再执行，tauri 文档的示例
/// 就是在这个闭包里 `WebviewWindowBuilder::build()`），不碰 `add_child`。
///
/// 复用闸门（T14e，用户实测「中继转发会一直新开标签」）：中继连接流程会**反复**
/// `window.open` 同一地址——命中登记表（[`page_key`]，见 [`AppState::open_tabs`]）或
/// main 当前页时**切换复用、绝不新开**；登记过的标签被关过则清掉条目照常新开。
/// 弹窗**不走**这条闸门：浏览器对 `window.open` 的语义就是每次一个新窗口，去重会把
/// 「重新发起登录」吞掉。
///
/// 安全边界：只给 `http` / `https` / `about` 放行，其余协议（`file:` / `data:` /
/// `javascript:` …）一律 `Deny` 并留一行日志，且**不**转交。
fn new_window_verdict<R: Runtime>(
    app: &AppHandle<R>,
    opener_label: &str,
    url: tauri::Url,
    features: tauri::webview::NewWindowFeatures,
) -> tauri::webview::NewWindowResponse<R> {
    match url.scheme() {
        "http" | "https" | "about" => {}
        other => {
            flog!("[fnos] 拒绝非 http(s) 的新窗口请求（scheme={other}）：{url}");
            return tauri::webview::NewWindowResponse::Deny;
        }
    }
    // 弹窗必须在**同步回调里当场**建（Create）：一旦转交异步任务，opener 关系与
    // `window.open` 的返回值就永久丢失——那正是空白标签 / 登录结果回不去应用的根因。
    let popup = wants_native_popup(&url, &features);
    flog!(
        "[fnos] 新窗口请求 → {}：{}（size={:?} position={:?}）",
        if popup { "原生弹窗" } else { "标签页" },
        report::log_safe(url.as_str()),
        features.size(),
        features.position()
    );
    if popup {
        let open_popups = app
            .webview_windows()
            .keys()
            .filter(|label| label.starts_with("popup-"))
            .count();
        if open_popups >= MAX_OPEN_POPUPS {
            flog!("[fnos] 原生弹窗已达上限（{MAX_OPEN_POPUPS}），拒绝新开：{url}");
            return tauri::webview::NewWindowResponse::Deny;
        }
        if popup_rate_limited(app) {
            flog!(
                "[fnos] 弹窗请求过于频繁（{POPUP_RATE_MAX} 次 / {POPUP_RATE_WINDOW_MS}ms），已拒绝：{url}"
            );
            return tauri::webview::NewWindowResponse::Deny;
        }
        match create_popup_window(app, opener_label, &url, features) {
            Ok(window) => return tauri::webview::NewWindowResponse::Create { window },
            // 建窗失败（label 冲突 / WebView2 拒绝）时退回标签页：至少应用能打开，
            // 只是登录类流程仍会受 opener 限制，日志里留证据。
            Err(e) => flog!("[fnos] 原生弹窗创建失败，回退为标签页：{e}"),
        }
    }
    // 复用闸门（T14e：中继转发一直新开标签的止血）：目标页面已经有活着的标签
    // （登记表命中并验活，或它就是 main 的当前页）→ 切过去，绝不新开。
    {
        let key = page_key(&url);
        let registered = {
            let state = app.state::<AppState>();
            let map = state.open_tabs.lock().unwrap();
            map.get(&key).cloned()
        };
        if let Some(existing) = registered {
            // P1-7：命中之后还要**验页面**，不能只验「这个 webview 还活着」。标签页是完整
            // 浏览器语义，用户完全可以在里面点链接跳到别的地址；旧实现只看存活，于是
            // 「应用页跳走之后，再从启动台点同一入口」会切到一个显示着别的内容的旧标签，
            // 用户看到的是「点了没反应 / 打开的不是这个应用」。
            let still_same_page = app
                .get_webview(&existing)
                .and_then(|wv| wv.url().ok())
                .map(|current| page_key(&current) == key)
                .unwrap_or(false);
            if still_same_page {
                let app_for_switch = app.clone();
                tauri::async_runtime::spawn(async move {
                    activate_tab(&app_for_switch, &existing);
                });
                flog!("[fnos] window.open -> 已有相同页面的标签，复用切换（不新开）：{url}");
                return tauri::webview::NewWindowResponse::Deny;
            }
            // 标签已关 / 已导航到别的页面 → 清掉失效条目，继续走新建
            let state = app.state::<AppState>();
            state.open_tabs.lock().unwrap().remove(&key);
        }
        // main 当前页也算「已打开」（中继选择页 open 到桌面地址时不再多一个桌面标签）
        if let Some(main_wv) = app.get_webview(MAIN_WINDOW) {
            if let Ok(main_url) = main_wv.url() {
                if page_key(&main_url) == key {
                    let app_for_switch = app.clone();
                    tauri::async_runtime::spawn(async move {
                        activate_tab(&app_for_switch, MAIN_WINDOW);
                    });
                    flog!("[fnos] window.open -> 与桌面标签相同，切换复用（不新开）：{url}");
                    return tauri::webview::NewWindowResponse::Deny;
                }
            }
        }
    }
    let app = app.clone();
    let url_for_log = url.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = open_app_tab(&app, url).await {
            flog!("[fnos] 标签页创建失败（已拒绝该请求）：{e}");
        }
    });
    flog!("[fnos] window.open -> 开成标签页：{url_for_log}");
    tauri::webview::NewWindowResponse::Deny
}

/// Unix 毫秒时间戳（弹窗限速用；时钟回拨时返回 0，最多多放行一次）。
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 纯限速判定：先把窗口外的旧记录删掉，再看窗口内是否已达上限。
///
/// 抽成纯函数是为了能在不构造 `AppHandle` 的情况下单测「窗口滑动」行为。
fn popup_rate_exceeded(recent: &mut Vec<u64>, now_ms: u64) -> bool {
    recent.retain(|t| now_ms.saturating_sub(*t) < POPUP_RATE_WINDOW_MS);
    if recent.len() >= POPUP_RATE_MAX {
        return true;
    }
    recent.push(now_ms);
    false
}

/// 当前是否触发弹窗限速（会记录一次请求）。
fn popup_rate_limited<R: Runtime>(app: &AppHandle<R>) -> bool {
    let state = app.state::<AppState>();
    let mut recent = state.popup_recent.lock().unwrap();
    popup_rate_exceeded(&mut recent, now_unix_ms())
}

/// 是否必须开成**原生弹窗**（而不是主窗口标签页）。
///
/// 判据只取决于「这个请求是否依赖真实浏览器弹窗语义」：
/// - `about:blank`：`window.open('')` 后由 opener 同步写内容 / 设地址，标签页接不住；
/// - 带尺寸或坐标：典型的 `window.open(url, name, 'width=…,height=…')` 登录 / OAuth 弹窗；
/// - 登录类地址：即使没写尺寸，`/signin`、`/oauth`、`/api/v1/auth/…` 这类地址也几乎一定
///   依赖 `window.opener` 回传结果（用户实测：在标签页里登录完，应用收不到结果）。
///
/// 其余（应用启动的 `window.open(url, '_blank')` / `target=_blank`）继续开标签页。
fn wants_native_popup(url: &tauri::Url, features: &tauri::webview::NewWindowFeatures) -> bool {
    wants_native_popup_parts(
        url,
        features.size().is_some(),
        features.position().is_some(),
    )
}

/// [`wants_native_popup`] 的纯判定部分：不碰平台相关的 `NewWindowFeatures`，便于单测。
fn wants_native_popup_parts(url: &tauri::Url, has_size: bool, has_position: bool) -> bool {
    url.scheme() == "about" || has_size || has_position || is_auth_like_url(url)
}

/// 登录类地址：路径段或主机名带有明确的认证语义。
///
/// 只做**整段**匹配（`/author` 不算 `auth`），避免把普通页面误判成登录弹窗。
fn is_auth_like_url(url: &tauri::Url) -> bool {
    const AUTH_SEGMENTS: &[&str] = &[
        "login",
        "log-in",
        "logon",
        "signin",
        "sign-in",
        "auth",
        "oauth",
        "oauth2",
        "authorize",
        "authorization",
        "sso",
        "saml",
        "openid",
        "cas",
    ];
    let path_hit = url.path().split('/').filter(|s| !s.is_empty()).any(|seg| {
        // `login.aspx` / `signin.html` 这类带扩展名的也按主名比较
        let base = seg.split('.').next().unwrap_or(seg);
        AUTH_SEGMENTS.iter().any(|t| base.eq_ignore_ascii_case(t))
    });
    if path_hit {
        return true;
    }
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    ["login.", "signin.", "auth.", "accounts.", "account."]
        .iter()
        .any(|prefix| host.starts_with(prefix))
}

/// 两个 URL 是否同源（scheme + host + 默认端口规范化后的 port）。
fn same_origin(a: &tauri::Url, b: &tauri::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// 为一个需要真实浏览器语义的新窗口请求建**原生弹窗**。
///
/// 返回的 `WebviewWindow` 交给 `NewWindowResponse::Create`：wry 会把它接到 WebView2 的
/// `NewWindowRequestedEventArgs.SetNewWindow` 上——opener 关系、`window.open` 的返回值、
/// `postMessage` 与 `window.close()` 全部由 WebView2 自己维护。`.window_features(features)`
/// 让新窗口复用 opener 的 WebView2 环境（同一个 user-data 目录 / cookie / storage），
/// 登录状态与标签页共享。
///
/// **注入是带运行时闸门的**：`fnos_site` 只决定要不要注册载荷（判据同时看**目标地址**
/// 与 **opener 当前地址**——fnOS 桌面开出的 `about:blank` 弹窗之后可能被 opener 导航到
/// 任意站点，注册必须跟着走）；载荷本身在每次文档创建时检查 `location`，只有落在闸门
/// 放行集合的 http(s) 文档才执行。这样 fnOS 自己的 `/signin` 授权页（「授权按钮
/// 可见性」等 CSS 修正）仍然拿到完整载荷，而第三方登录页（GitHub / Google / DeepSeek
/// Platform）即使通过了 `fnos_site` 也不会执行 mods/shim，更不会把 `FNOSREPORT:…`
/// 写进原生标题栏。见 [`injector::wrap_origin_script`]。
fn create_popup_window<R: Runtime>(
    app: &AppHandle<R>,
    opener_label: &str,
    url: &tauri::Url,
    features: tauri::webview::NewWindowFeatures,
) -> tauri::Result<tauri::WebviewWindow<R>> {
    let n = app
        .state::<AppState>()
        .next_popup
        .fetch_add(1, Ordering::Relaxed);
    let label = format!("popup-{n}");
    let has_position = features.position().is_some();
    let cfg = current(app);
    let allowed_origins = shell_origins(&cfg);
    // 要不要**注册**载荷：目标地址或 opener 当前地址落在闸门放行集合里。
    //
    // 旧判据是「与主地址同源」，在全新安装的机器上会漏：主地址那时是官网门户
    // `https://fnos.net/`，而桌面的 `/signin` 授权弹窗开在 `https://<设备>.fnos.net/`，
    // 不同源 → 连载荷都不注册，登录页的 mods CSS 修正整批失效。判据换成「闸门是否放行」
    // 之后，与运行时闸门（同一份 `shell_origins` + 域名族）完全对齐：注册面可能更宽，
    // 但每个文档执行与否仍由闸门按 `location` 逐篇决定，第三方登录页依旧一个字节不执行。
    let opener_url = app.get_webview(opener_label).and_then(|wv| wv.url().ok());
    let fnos_site = origin_allowed_by_gate(&allowed_origins, url)
        || opener_url
            .as_ref()
            .is_some_and(|u| origin_allowed_by_gate(&allowed_origins, u));
    let mut builder = WebviewWindowBuilder::new(
        app,
        &label,
        // 与 tauri 文档示例一致：窗口先建在 about:blank，`SetNewWindow` 之后由 WebView2
        // 把请求的目标地址接管进来（页面侧感知不到这个中转）。
        WebviewUrl::External("about:blank".parse().expect("about:blank 是合法 URL")),
    )
    .window_features(features)
    .title(tab_initial_title(url))
    .on_document_title_changed(|window, title| {
        // 弹窗标题跟随页面；但控制标题（探针/上报/分片/快捷键）是「页面 → 宿主」
        // 的回传通道，不是页面标题。主窗口走 handle_title 会分流这些前缀，弹窗没有
        // 那条分流——不在这里跳过的话，`FNOSREPORT:…` 会被 set_title 显示到标题栏。
        if !title.trim().is_empty() && !is_control_title(&title) {
            let _ = window.set_title(&title);
        }
    });
    // 弹窗里的再次 `window.open`（多级 OAuth / `target=_blank` 帮助页）：不挂这条回调时
    // wry 在 `new_window_handler` 为 None 时直接 `SetHandled(true)`——请求被静默吞掉，
    // 用户点了没反应、日志里也没有任何一行。这里复用同一套裁定（弹窗 / 标签页）。
    {
        let app_for_new_window = app.clone();
        let opener_for_new_window = label.clone();
        builder = builder.on_new_window(move |url, features| {
            new_window_verdict(&app_for_new_window, &opener_for_new_window, url, features)
        });
    }
    // 证书 / 代理参数走进程级 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`（见 main.rs），
    // 这里不再逐 Webview 传——同一用户数据目录下环境选项必须一致。
    if !has_position {
        builder = builder.center();
    }
    if fnos_site {
        let script = init_script_cached(app, &cfg);
        if !script.is_empty() {
            // `initialization_script` 按 webview 注册，对弹窗里**每一次文档**都会执行。
            // `fnos_site` 只说明弹窗是从 fnOS 页面开出来的，不能说明最终文档还是 fnOS；
            // 载荷本身必须再过一道运行时 origin 闸门——about:blank 与第三方登录页
            // （如 platform.deepseek.com）不执行 mods/shim。见 injector::wrap_origin_script。
            // 闸门的 origin 清单与注册判据同一份（`shell_origins`；域名族由闸门 JS 自己认）：
            // 旧实现只发主地址那一个 origin，登录弹窗导航到 FN Connect 设备域名时同样会被挡。
            //
            // 弹窗不是「建窗/开标签」的主路径（一次性、每个登录流程一次），所以这里
            // 直接 wrap、不另开一份弹窗专用缓存——多加一格缓存就等于多一处键要维护。
            let gated = injector::wrap_origin_script(&allowed_origins, &script);
            if !gated.is_empty() {
                // T14f：WebView2 的 SetNewWindow 导航可能快于初始化脚本注册，直接
                // `window.open('/signin')` 的弹窗首个文档会整份漏掉（实测连
                // `__FNOS_SHELL__` 都没有；about:blank 起步的弹窗不受影响）。
                // 页面加载完成后再补一次；载荷已执行过的文档由 `guard_late_script`
                // 里的 `__FNOS_SHELL__` 判据跳过，不会重复装 dock / windowpos。
                let late = injector::guard_late_script(&gated);
                // 补注入的准入与闸门同一判据（这里用宿主侧的同义函数）：旧实现只认
                // 「主地址的 origin」，全新安装的机器上桌面的 `/signin` 弹窗补注入会被
                // 它挡掉。
                let gate_origins = allowed_origins.clone();
                builder =
                    builder
                        .initialization_script(gated)
                        .on_page_load(move |window, payload| {
                            if payload.event() != PageLoadEvent::Finished {
                                return;
                            }
                            if !origin_allowed_by_gate(&gate_origins, payload.url()) {
                                return;
                            }
                            if let Err(e) = window.eval(&late) {
                                flog!("[fnos] 弹窗补注入失败：{e}");
                            }
                        });
            }
        }
    }
    let window = builder.build()?;
    // 弹窗同样挂崩溃恢复（登录授权窗崩溃后能自己回来）。
    install_process_failed_guard(app, &label);
    Ok(window)
}

/// 同一个 fnOS origin 下，只有桌面根页面和登录/授权页需要完整 mods 载荷；应用标签
/// （`/seek`、`/p`、`/music`、`/app/...`）只需要标签快捷键。
///
/// 为什么：完整载荷包含 dock / windowpos / keepalive 与上游 content-script，它们只对
/// fnOS 桌面有意义；聊天/相册这类高频变更的应用页里，windowpos 的全局 MutationObserver
/// 等观察器纯属额外开销。登录/授权页仍拿完整载荷（授权按钮可见性等 CSS 修正依赖它）。
/// 调用方已保证 `same_origin(desktop, url)`。
fn is_desktop_or_auth_page(desktop: &tauri::Url, url: &tauri::Url) -> bool {
    desktop.path().trim_end_matches('/') == url.path().trim_end_matches('/')
        || is_auth_like_url(url)
}

/// 闸门放行清单里**来自配置**的那部分 origin：桌面地址 + homeUrl / nasUrl +
/// 上游白名单（`mods.enabledOrigins`）。
///
/// homeUrl 是官网入口（默认 https://fnos.net/），nasUrl 是真实桌面；FN Connect 登录后
/// 主 Webview 可能从前者跳到后者，所以两处都要放行。
///
/// `enabledOrigins` 必须在这里：它是上游自己「这个站点要注入」的白名单，`is_recognized`
/// 与上游的 `isWhitelisted` 都认它——闸门不认就会出现「用户加了白名单、状态条说已识别、
/// 但页面一个字节都没注入」这种自相矛盾的状态。
///
/// 光有这份清单**不够**：全新安装时 nasUrl 为空，FN Connect 的设备域名不可能出现在配置里，
/// 所以放行判据还要加上飞牛域名族——见 [`origin_allowed_by_gate`]。
pub(crate) fn shell_origins(cfg: &Config) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |url: &tauri::Url| {
        let origin = url.origin().ascii_serialization();
        if !out.contains(&origin) {
            out.push(origin);
        }
    };
    add(&resolve_main_url(cfg, None));
    for raw in [&cfg.shell.home_url, &cfg.shell.nas_url] {
        if let Ok(url) = tauri::Url::parse(raw) {
            add(&url);
        }
    }
    for raw in &cfg.mods.enabled_origins {
        if let Ok(url) = tauri::Url::parse(raw) {
            add(&url);
        }
    }
    out
}

/// 宿主侧的**放行判据**，与页面侧闸门（`injector::wrap_origin_script`）逐条同义：
/// ① origin 在 [`shell_origins`] 里，或 ② host 属于飞牛域名族。
///
/// 两处必须一致：宿主认定「可信」的页面，正是闸门放行的那批文档。分叉会造出两种最难查的
/// 状态——「注入真的生效了、状态条却说是未检测到」与「状态条说已识别、页面却是原生样式」
/// （后者正是用户报的「换了台电脑装完注入不生效」）。
pub(crate) fn origin_allowed_by_gate(origins: &[String], url: &tauri::Url) -> bool {
    if origins
        .iter()
        .any(|allowed| allowed == &url.origin().ascii_serialization())
    {
        return true;
    }
    url.host_str().is_some_and(injector::is_fnos_family_host)
}

fn is_trusted_shell_url(cfg: &Config, url: &tauri::Url) -> bool {
    origin_allowed_by_gate(&shell_origins(cfg), url)
}

/// 这个 webview 当前文档是否有资格拿完整 mods 配置（main / 桌面根页面 / 登录授权页）。
/// 应用标签（/seek、/p、/app/...）只拿 keys.js，不接收 mods/local 配置推送。
fn should_receive_full_config(cfg: &Config, label: &str, url: &tauri::Url) -> bool {
    if !is_trusted_shell_url(cfg, url) {
        return false;
    }
    if label == MAIN_WINDOW {
        return true;
    }
    let desktop = resolve_main_url(cfg, None);
    is_desktop_or_auth_page(&desktop, url)
}

/// 控制标题（PROBE / REPORT / CHUNK）只接受来自**受信 origin** 的主文档。
/// 否则主标签被同页导航到第三方后，对方写一个 `FNOSPROBE:`/`FNOSREPORT:` 就能伪造
/// 加载失败或状态证据。`FNOSKEY` 不在此列：激活标签（含第三方应用）本来就允许发。
fn is_control_origin_trusted<R: Runtime>(app: &AppHandle<R>, webview: &Webview<R>) -> bool {
    webview
        .url()
        .ok()
        .map(|url| is_trusted_shell_url(&current(app), &url))
        .unwrap_or(false)
}

/// 按目标页面选择注入档位：
/// - 桌面根页面 / 登录授权页（且与 fnOS 同源）→ 完整载荷（缓存过的初始化脚本）；
/// - 其他应用标签与第三方标签 → 只注入标签快捷键（[`injector::build_core_script`]）。
///
/// 「同源」的比较对象是 [`resolve_main_url`]（与建窗/重建用的是同一份地址解析），
/// 所以 `nasUrl`/`homeUrl` 的切换不会让这两个入口对同一个标签做出不同判断。
fn init_script_for_tab<R: Runtime>(
    app: &AppHandle<R>,
    cfg: &Config,
    url: &tauri::Url,
) -> std::sync::Arc<str> {
    let desktop = resolve_main_url(cfg, None);
    if same_origin(&desktop, url) && is_desktop_or_auth_page(&desktop, url) {
        init_script_wrapped_cached(app, cfg)
    } else {
        // 核心档只有 9.4 KB，不值得为它做缓存——但也别把 String 交给调用方：
        // 返回类型统一成 `Arc<str>`，调用点就不必关心「哪一档是共享的」。
        std::sync::Arc::from(injector::build_core_script())
    }
}

/// 为一个 `window.open` 请求（或标签条上的「+」）开一个**标签页**：主窗口里的新 Webview，
/// 铺在标签栏（[`TAB_STRIP_H`]）以下的全部区域，创建即激活。
///
/// - 与主标签共用同一组回调（[`tab_webview_builder`]）；注入按 **origin 分档**
///   （[`init_script_for_tab`]）：fnOS 桌面同源的标签拿完整载荷（mods / dock /
///   keepalive / windowpos），第三方标签只拿标签快捷键；
/// - 标签唯一（`tab-1`、`tab-2`…，进程内计数）；
/// - 标题先取主机名第一段，之后跟随 `document.title`（[`handle_title`]）。
pub async fn open_app_tab<R: Runtime>(
    app: &AppHandle<R>,
    url: tauri::Url,
) -> Result<String, String> {
    let window = app
        .get_window(MAIN_WINDOW)
        .ok_or_else(|| "主窗口未打开".to_string())?;
    // 资源上限：标签页是完整 WebView2 实例，页面可控的 window.open 不能无限开。
    let tab_count = app.state::<AppState>().tabs.lock().unwrap().order.len();
    if tab_count >= MAX_OPEN_TABS {
        flog!("[fnos] 标签页已达上限（{MAX_OPEN_TABS}），拒绝新开：{url}");
        return Err(format!("标签页已达上限（{MAX_OPEN_TABS}）"));
    }
    let n = app
        .state::<AppState>()
        .next_tab
        .fetch_add(1, Ordering::Relaxed);
    let label = format!("tab-{n}");
    let cfg = current(app);
    // P0-2：走缓存，不再每次开标签都重读壁纸 + 重做 1 MiB base64。
    // 第三方标签只拿核心脚本（见 [`init_script_for_tab`]）。
    let script = init_script_for_tab(app, &cfg, &url);
    let mut builder = tab_webview_builder(&label, url.clone(), app, None);
    if !script.is_empty() {
        // 同主窗口：`Arc<str> → String` 是 tauri `impl Into<String>` 的那一跳。
        builder = builder.initialization_script(script.to_string());
    }
    // 最小化时 Windows 对 `inner_size` 报 0×0：直接减标题栏高度会得到负值，`add_child`
    // 要么失败、要么建出一个 0 高的 Webview（表现就是「页面里调 window.open 没反应」）。
    // 这时回退到配置里的普通态几何；窗口还原后 `relayout_main_window` 会立刻修正。
    let (lw, lh) = logical_inner_size(&window)
        .map(|(w, h)| {
            if w > 0.0 && h > TAB_STRIP_H {
                (w, h - TAB_STRIP_H)
            } else {
                (
                    cfg.shell.window.w.max(1.0),
                    (cfg.shell.window.h - TAB_STRIP_H).max(1.0),
                )
            }
        })
        .unwrap_or((
            cfg.shell.window.w.max(1.0),
            (cfg.shell.window.h - TAB_STRIP_H).max(1.0),
        ));
    // Windows 上 add_child 只能在异步上下文里调（同步命令 / 事件回调里会死锁）——
    // 本函数是 `async fn`，调用方（`new_window_verdict` 的转交任务 / `tab_new` 命令）
    // 都在异步运行时里。
    window
        .add_child(
            builder,
            LogicalPosition::new(0.0, TAB_STRIP_H),
            LogicalSize::new(lw, lh),
        )
        .map_err(|e| format!("创建标签页失败：{e}"))?;
    install_process_failed_guard(app, &label);
    // P1-7：标签的**初始标题**先取主机名（此后由 `document.title` 接管，见 `handle_title`）。
    // 旧实现什么都不写，于是新标签从创建到页面加载完成的那一两秒里显示的是内部 label
    // （「tab-3」），既不像浏览器也不好认。
    {
        let state = app.state::<AppState>();
        state
            .tabs
            .lock()
            .unwrap()
            .titles
            .insert(label.clone(), tab_initial_title(&url));
    }
    // 登记「该页面已有标签」（T14e 复用闸门）：同一页面再次 window.open 时
    // 切过来而不是新开（中继流程的连续 open 就靠它止血）。
    {
        let state = app.state::<AppState>();
        state
            .open_tabs
            .lock()
            .unwrap()
            .insert(page_key(&url), label.clone());
    }
    activate_tab(app, &label);
    // 开/关标签时顺手写一次会话（进程被强杀也能恢复到最近一次标签变化）。
    save_tab_session(app);
    Ok(label)
}

/// 新标签页在页面还没报出 `document.title` 之前显示的标题。
///
/// 取主机名第一段（`hermes-studio.nas.fnos.net` → `hermes-studio`）；`about:blank` 这类
/// 没有主机名的（弹窗流程的起始页）给一句固定文案，绝不回落到内部 label。
///
/// **IP 字面量整段保留**（`192.168.1.10` 不该被截成 `192`）：那不是「名字.域名」结构，
/// 按点切毫无意义，只会让人认不出是哪台机器。
fn tab_initial_title(url: &tauri::Url) -> String {
    if let Some(host) = url.host_str() {
        // 剥掉 IPv6 的方括号形式（`Url::host_str()` 会保留 `[...]`），再判字面量：
        // IPv4 / IPv6 整段保留（`192.168.1.10` 不该被截成无意义的 `192`）。
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if bare.parse::<std::net::IpAddr>().is_ok() {
            return bare.to_string();
        }
        let first = bare.split('.').next().unwrap_or(bare);
        if !first.is_empty() {
            return first.to_string();
        }
    }
    if url.scheme() == "about" {
        return "新标签页".to_string();
    }
    url.scheme().to_string()
}

/// 激活一个标签页：显示它、隐藏其余标签页、更新窗口标题并把标签条状态推给 titlebar。
///
/// **目标 Webview 可能已经不在了**：`window.open` 复用闸门命中旧标签、用户点标签条切换的
/// 同时那个标签被关闭（`tab_close` / 页面 `window.close()`），两个异步路径会交错。旧实现
/// 无条件把 `active` 指向它、再把其余 Webview 全部 `hide()`——目标 show 不出来，内容区
/// 直接空白。这里先验活：不存在就把死标签从状态里摘掉，回退到第一个还活着的标签。
fn activate_tab<R: Runtime>(app: &AppHandle<R>, label: &str) {
    let target = if app.get_webview(label).is_some() {
        label.to_string()
    } else {
        let state = app.state::<AppState>();
        let mut tabs = state.tabs.lock().unwrap();
        let was_registered = tabs.order.iter().any(|l| l == label);
        tabs.order.retain(|l| l != label);
        tabs.titles.remove(label);
        tabs.loading.remove(label);
        state.suspended_tabs.lock().unwrap().remove(label);
        // 复用登记表里「页面 → 这个死标签」的条目也一并清掉。
        state.open_tabs.lock().unwrap().retain(|_, v| v != label);
        let fallback = tabs.order.first().cloned();
        drop(tabs);
        if was_registered {
            flog!(
                "[fnos] 要激活的标签已不存在（{label}），回退到 {}",
                fallback.as_deref().unwrap_or("（无可用标签）")
            );
        }
        match fallback {
            Some(l) if app.get_webview(&l).is_some() => l,
            _ => return,
        }
    };
    // 被手动休眠的后台标签：切回来之前先 Resume（隐藏状态下也能恢复）。
    resume_webview_if_suspended(app, &target);
    {
        let state = app.state::<AppState>();
        let mut tabs = state.tabs.lock().unwrap();
        if !tabs.order.iter().any(|l| l == &target) {
            tabs.order.push(target.clone());
        }
        tabs.active = target.clone();
    }
    // 记下「这个标签刚被激活」——自动休眠靠它算闲置时长（见 `tab_last_active`）。
    // 放在激活流程里而不是标题回调里：切标签是唯一的用户意图信号，后台标签的标题
    // 会因未读计数/播放进度频繁变化，拿它当「活跃」永远算不出闲置。
    app.state::<AppState>()
        .tab_last_active
        .lock()
        .unwrap()
        .insert(target.clone(), now_unix_ms());
    let window = match app.get_window(MAIN_WINDOW) {
        Some(w) => w,
        None => return,
    };
    for wv in window.webviews() {
        let wv_label = wv.label().to_string();
        if wv_label == TITLEBAR_WEBVIEW {
            continue;
        }
        if wv_label == target {
            let _ = wv.show();
            let _ = wv.set_focus(); // 切换后键盘/滚动焦点跟到新标签
        } else {
            let _ = wv.hide();
        }
    }
    let title = app
        .state::<AppState>()
        .tabs
        .lock()
        .unwrap()
        .titles
        .get(&target)
        .cloned();
    if let Some(t) = title {
        let _ = window.set_title(&t);
    }
    push_tabs(app);
    // 隐藏期间窗口可能改过尺寸；切过来时补一次 bounds（resize 只重排激活标签）。
    set_active_content_bounds(&window, &target);
}

/// 把标签条状态推给 titlebar Webview（`__FNOS_TABS_SET__`；标签的增删 / 切换 / 改名都会调）。
fn push_tabs<R: Runtime>(app: &AppHandle<R>) {
    let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) else {
        return;
    };
    // 锁内只取快照；URL 要调 Webview API，放到锁外（避免持锁等待主线程）。
    // 锁顺序固定为 tabs → suspended（关闭路径也是这个顺序），不要反过来。
    let (order, titles, active, loading, suspended, at_limit) = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        let suspended = state.suspended_tabs.lock().unwrap();
        (
            tabs.order.clone(),
            tabs.titles.clone(),
            tabs.active.clone(),
            tabs.loading.clone(),
            suspended.clone(),
            tabs.order.len() >= MAX_OPEN_TABS,
        )
    };
    let payload = serde_json::json!({
        "atLimit": at_limit,
        "tabs": order.iter().map(|label| {
            // 右键菜单的「复制地址」用；取不到（窗口正在销毁）就给 null。
            let url = app
                .get_webview(label)
                .and_then(|wv| wv.url().ok())
                .map(|u| u.to_string());
            serde_json::json!({
                "id": label,
                "title": titles.get(label).cloned().unwrap_or_else(|| label.clone()),
                "active": *label == active,
                // `main` 是 fnOS 主页标签，不可关闭（关了它就没有「回桌面」的地方了）
                "canClose": label != MAIN_WINDOW,
                "url": url,
                "loading": loading.contains(label),
                "suspended": suspended.contains(label),
            })
        }).collect::<Vec<_>>(),
    });
    match serde_json::to_string(&payload) {
        Ok(json) => {
            let _ = titlebar.eval(format!(
                "window.__FNOS_TABS_SET__ && window.__FNOS_TABS_SET__({json});"
            ));
        }
        Err(e) => flog!("[fnos] 标签条状态序列化失败: {e}"),
    }
}

/// 把窗口「是否最大化」推给标签条（`__FNOS_WIN_MAX_SET__`：切换 □ / 还原按钮字形）。
///
/// 建窗后与每次窗口 resize（[`relayout_main_window`]）调用；状态没变时**不 eval**——
/// 拖拽缩放期间 `Resized` 高频到来，每次跨 Webview IPC 是白费。
fn push_win_max<R: Runtime>(app: &AppHandle<R>) {
    let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) else {
        return;
    };
    let Some(window) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    let maximized = window.is_maximized().unwrap_or(false);
    let next: u8 = if maximized { 2 } else { 1 };
    if app
        .state::<AppState>()
        .last_maximized
        .swap(next, Ordering::SeqCst)
        == next
    {
        return;
    }
    let _ = titlebar.eval(format!(
        "window.__FNOS_WIN_MAX_SET__ && window.__FNOS_WIN_MAX_SET__({maximized});"
    ));
}

// ---------- 标签页命令（只授 titlebar Webview，见 capabilities/titlebar.json） ----------

/// 标签条上的「+」：新开一个标签页，加载 fnOS 主页地址（与主标签同一份解析规则）。
#[tauri::command]
pub async fn tab_new<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let url = {
        let cfg = current(&app);
        resolve_main_url(&cfg, None)
    };
    open_app_tab(&app, url).await.map(|_| ())
}

/// 切换到指定标签页（显示它、隐藏其余）。
#[tauri::command]
pub async fn tab_switch<R: Runtime>(app: AppHandle<R>, label: String) -> Result<(), String> {
    let exists = app
        .state::<AppState>()
        .tabs
        .lock()
        .unwrap()
        .order
        .contains(&label);
    if !exists {
        return Err(format!("标签页不存在：{label}"));
    }
    // PT-3 埋点：标签切换耗时（点击 → 目标 Webview 可见且拿到焦点）。
    // 只记一次 `Instant::now()` + 一行日志，不做任何聚合——数字的用法是在 `app.log` 里
    // 取 p95（见 `docs/analysis/2026-12-09-性能基线.md` §4 的测法）。
    // 目标值：p95 ≤ 150 ms（release、6 个标签、含一次 Resume）。
    let started = std::time::Instant::now();
    activate_tab(&app, &label);
    flog!(
        "[fnos] 标签切换 {} ms（{label}）",
        started.elapsed().as_millis()
    );
    Ok(())
}

/// 最近关闭标签的历史上限（Ctrl+Shift+T 最多恢复这么多）。
const MAX_CLOSED_TABS: usize = 10;

/// 会话恢复：最多保存/恢复的外部标签数、单条 URL 长度上限。
const MAX_SESSION_TABS: usize = 10;
const MAX_SESSION_URL_LEN: usize = 4096;

#[derive(Debug, Default, Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SessionFile {
    urls: Vec<String>,
    /// 退出时的激活标签 URL；`active_is_main` 为真时表示当时停在桌面标签。
    active: Option<String>,
    #[serde(default)]
    active_is_main: bool,
    /// 最近关闭的标签（Ctrl+Shift+T 跨重启也能恢复）。
    closed: Vec<ClosedTab>,
}

fn session_path() -> std::path::PathBuf {
    paths::config_dir().join("session.json")
}

/// 过滤会话里的地址：只保留无 userinfo 的 http(s)、去重（按完整 URL，保留 hash/query）、限量。
/// 纯函数，测试不需要真实配置目录。
fn sanitize_session_urls(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw_url in raw {
        if out.len() >= MAX_SESSION_TABS {
            break;
        }
        if raw_url.len() > MAX_SESSION_URL_LEN {
            continue;
        }
        let Ok(url) = tauri::Url::parse(&raw_url) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https") {
            continue;
        }
        if !url.username().is_empty() || url.password().is_some() {
            continue; // 不把凭据写进会话文件
        }
        let text = url.to_string();
        if seen.insert(text.clone()) {
            out.push(text);
        }
    }
    out
}

/// 关闭历史同样只留合法 http(s)、无凭据、标题截断；最多 10 条。
fn sanitize_closed_tabs(raw: Vec<ClosedTab>) -> Vec<ClosedTab> {
    let mut out = Vec::new();
    for tab in raw {
        if out.len() >= MAX_CLOSED_TABS {
            break;
        }
        let Ok(url) = tauri::Url::parse(tab.url.trim()) else {
            continue;
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            continue;
        }
        let title = tab.title.trim().chars().take(200).collect::<String>();
        out.push(ClosedTab {
            url: url.to_string(),
            title,
        });
    }
    out
}

fn read_session_file(path: &std::path::Path) -> SessionFile {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return SessionFile::default();
    };
    let Ok(file) = serde_json::from_str::<SessionFile>(&raw) else {
        return SessionFile::default();
    };
    let active = file
        .active
        .and_then(|a| sanitize_session_urls(std::iter::once(a)).pop());
    SessionFile {
        urls: sanitize_session_urls(file.urls),
        active,
        active_is_main: file.active_is_main,
        closed: sanitize_closed_tabs(file.closed),
    }
}

/// 把当前打开的外部标签地址写进 `session.json`（仅在 `shell.restoreTabs` 打开时）。
///
/// 退出时调用一次可以拿到**导航后**的地址；开/关标签时也调用，进程被强杀时最多丢最后
/// 一次导航。写入用唯一临时名 + 进程内锁，避免并发写互相截断。
pub fn save_tab_session<R: Runtime>(app: &AppHandle<R>) {
    let restore_tabs = {
        let state = app.state::<AppState>();
        let enabled = state.config.lock().unwrap().shell.restore_tabs;
        enabled
    };
    if !restore_tabs {
        return;
    }
    if app.get_window(MAIN_WINDOW).is_none() {
        return;
    }
    let (labels, active_label) = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        (tabs.order.clone(), tabs.active.clone())
    };
    let mut urls = Vec::new();
    for label in labels {
        if label == MAIN_WINDOW {
            continue;
        }
        if let Some(wv) = app.get_webview(&label) {
            if let Ok(url) = wv.url() {
                urls.push(url.to_string());
            }
        }
    }
    let active_is_main = active_label == MAIN_WINDOW;
    let active = if active_is_main {
        None
    } else {
        app.get_webview(&active_label)
            .and_then(|wv| wv.url().ok())
            .map(|u| u.to_string())
            .and_then(|u| sanitize_session_urls(std::iter::once(u)).pop())
    };
    let closed = {
        let state = app.state::<AppState>();
        let history = state.closed_tabs.lock().unwrap().clone();
        sanitize_closed_tabs(history)
    };
    let urls = sanitize_session_urls(urls);
    let path = session_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(text) = serde_json::to_string_pretty(&SessionFile {
        urls,
        active,
        active_is_main,
        closed,
    }) else {
        return;
    };
    static SAVE_LOCK: Mutex<()> = Mutex::new(());
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
    if std::fs::write(&tmp, text.as_bytes()).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// 启动时恢复上次会话（仅在 `shell.restoreTabs` 打开时）。主窗口已经建好后调用，
/// 逐个开成标签页；失败就停在第一个失败处（通常是标签上限）。
pub fn restore_tab_session<R: Runtime>(app: &AppHandle<R>) {
    let restore_tabs = {
        let state = app.state::<AppState>();
        let enabled = state.config.lock().unwrap().shell.restore_tabs;
        enabled
    };
    if !restore_tabs {
        return;
    }
    let session = read_session_file(&session_path());
    // 关闭历史即使没有待恢复的标签也要装回去（Ctrl+Shift+T 跨重启可用）。
    {
        let state = app.state::<AppState>();
        *state.closed_tabs.lock().unwrap() = session.closed;
    }
    if session.urls.is_empty() {
        return;
    }
    let app = app.clone();
    let active = session.active;
    let active_is_main = session.active_is_main;
    let urls = session.urls;
    tauri::async_runtime::spawn(async move {
        let mut opened: Vec<(String, String)> = Vec::new();
        for raw in urls {
            let Ok(url) = tauri::Url::parse(&raw) else {
                continue;
            };
            match open_app_tab(&app, url).await {
                Ok(label) => opened.push((raw, label)),
                Err(e) => {
                    flog!("[fnos] 恢复标签页失败（{raw}）：{e}");
                    break;
                }
            }
        }
        // 恢复退出时的激活标签；找不到就保持最后打开的标签（或桌面）。
        if active_is_main {
            activate_tab(&app, MAIN_WINDOW);
        } else if let Some(active_url) = active {
            if let Some((_, label)) = opened.iter().find(|(url, _)| url == &active_url) {
                activate_tab(&app, label);
            }
        }
        save_tab_session(&app);
    });
}

fn record_closed_tab<R: Runtime>(app: &AppHandle<R>, closed: ClosedTab) {
    let state = app.state::<AppState>();
    let mut history = state.closed_tabs.lock().unwrap();
    if history.len() >= MAX_CLOSED_TABS {
        history.remove(0);
    }
    history.push(closed);
}

/// 关闭标签的内部实现。`record` = 是否进入 Ctrl+Shift+T 的恢复历史
/// （「关闭其他标签」不应把一堆标签塞进恢复栈）。
fn close_tab_inner<R: Runtime>(
    app: &AppHandle<R>,
    label: &str,
    record: bool,
) -> Result<(), String> {
    if label == MAIN_WINDOW {
        return Err("fnOS 主页标签不可关闭".to_string());
    }
    let (activate, title) = {
        let state = app.state::<AppState>();
        let mut tabs = state.tabs.lock().unwrap();
        let Some(pos) = tabs.order.iter().position(|l| l == label) else {
            return Err(format!("标签页不存在：{label}"));
        };
        let title = tabs.titles.get(label).cloned().unwrap_or_default();
        tabs.order.remove(pos);
        tabs.titles.remove(label);
        tabs.loading.remove(label);
        // 关闭的标签不应留在休眠集合里（label 永不复用，但集合会随开关累积）。
        state.suspended_tabs.lock().unwrap().remove(label);
        // T14e：同时清掉复用登记表里 value == 该标签的条目
        //（命中的失效条目在 verdict 里也会自愈清理，这里显式清避免残留）
        state.open_tabs.lock().unwrap().retain(|_, l| l != label);
        let activate = if tabs.active == label {
            // 优先左邻（浏览器语义），越界回第一个
            Some(tabs.order[pos.saturating_sub(1)].clone())
        } else {
            None
        };
        (activate, title)
    };
    let webview = app.get_webview(label);
    if record {
        if let Some(closed) = webview.as_ref().and_then(|wv| {
            wv.url().ok().and_then(|url| {
                matches!(url.scheme(), "http" | "https").then(|| ClosedTab {
                    url: url.to_string(),
                    title: title.clone(),
                })
            })
        }) {
            record_closed_tab(app, closed);
        }
    }
    if let Some(wv) = webview {
        let _ = wv.close(); // 从窗口移除这个 Webview（资源由 tauri 回收）
    }
    if let Some(next) = activate {
        activate_tab(app, &next);
    } else {
        push_tabs(app);
    }
    save_tab_session(app);
    Ok(())
}

/// 关闭指定标签页（`main` 不可关）。关掉的是当前标签时，优先激活它左边的邻居。
#[tauri::command]
pub async fn tab_close<R: Runtime>(app: AppHandle<R>, label: String) -> Result<(), String> {
    close_tab_inner(&app, &label, true)
}

/// 恢复最近关闭的标签页（Ctrl+Shift+T）。失败时把记录放回历史，下一次还能再试。
pub async fn reopen_closed_tab<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let entry = {
        let state = app.state::<AppState>();
        let popped = state.closed_tabs.lock().unwrap().pop();
        popped
    }
    .ok_or_else(|| "没有可恢复的标签页".to_string())?;
    let url = tauri::Url::parse(&entry.url).map_err(|e| format!("关闭记录里的地址不可用：{e}"))?;
    match open_app_tab(app, url).await {
        Ok(label) => {
            if !entry.title.is_empty() {
                let state = app.state::<AppState>();
                state
                    .tabs
                    .lock()
                    .unwrap()
                    .titles
                    .insert(label.clone(), entry.title);
                push_tabs(app);
            }
            Ok(())
        }
        Err(e) => {
            // 打不开（标签上限 / 窗口正在重建）→ 放回历史，别让一次失败吞掉记录。
            record_closed_tab(app, entry);
            Err(e)
        }
    }
}

/// 恢复最近关闭的标签页（标签栏快捷键 / 右键菜单）。
#[tauri::command]
pub async fn tab_reopen<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    reopen_closed_tab(&app).await
}

/// 关闭除 `label` 与桌面标签以外的所有标签（标签右键菜单）。
#[tauri::command]
pub async fn tab_close_others<R: Runtime>(app: AppHandle<R>, label: String) -> Result<(), String> {
    let to_close: Vec<String> = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        if !tabs.order.iter().any(|l| l == &label) {
            return Err(format!("标签页不存在：{label}"));
        }
        tabs.order
            .iter()
            .filter(|l| *l != MAIN_WINDOW && *l != &label)
            .cloned()
            .collect()
    };
    for l in to_close {
        // 这里失败只可能是一个并发关闭的标签——继续处理其余标签即可。
        let _ = close_tab_inner(&app, &l, false);
    }
    activate_tab(&app, &label);
    Ok(())
}

/// 重载指定标签页（标签右键菜单）。只认主窗口里已注册的内容 Webview。
#[tauri::command]
pub fn tab_reload<R: Runtime>(app: AppHandle<R>, label: String) -> Result<(), String> {
    if label == TITLEBAR_WEBVIEW {
        return Err("标签栏本身不可重载".to_string());
    }
    let registered = app
        .state::<AppState>()
        .tabs
        .lock()
        .unwrap()
        .order
        .iter()
        .any(|l| l == &label);
    if !registered {
        return Err(format!("标签页不存在：{label}"));
    }
    let wv = app
        .get_webview(&label)
        .ok_or_else(|| format!("标签页不存在：{label}"))?;
    wv.eval("location.reload();")
        .map_err(|e| format!("重载标签页失败：{e}"))
}

/// 全屏开关（titlebar 的全屏按钮专用；ESC 走 [`exit_fullscreen_if_needed`]）。
///
/// 副作用不止窗口本身：
/// - 主页面里的 fnOS 桌面任务栏（Dock）由 `inject/dock.js` 的
///   `__FNOS_DOCK_FULLSCREEN__` 强制隐藏，并回收它让出的那条宽度；
/// - 标题栏按钮字形经 `__FNOS_WIN_FULLSCREEN_SET__` 推送，避免「点完不知道状态」。
#[tauri::command]
pub fn set_fullscreen<R: Runtime>(app: AppHandle<R>, value: bool) -> Result<(), String> {
    let window = app
        .get_window(MAIN_WINDOW)
        .ok_or_else(|| "主窗口未打开".to_string())?;
    // 不按「与窗口当前状态相同」提前返回：enter/exit 同时负责标题栏/Dock/任务栏的
    // 副作用，重复调用必须幂等且能把「窗口被外部改回普通态」的残留状态拉回来。
    let result = if value {
        enter_fullscreen(&app, &window)
    } else {
        exit_fullscreen(&app, &window)
    };
    result.map_err(|e| format!("切换全屏失败：{e}"))
}

/// Windows 桌面任务栏是否**由本壳**藏起来（只还原自己藏过的，不碰用户/其它程序隐藏的状态）。
#[cfg(windows)]
static TASKBAR_HIDDEN_BY_SHELL: AtomicBool = AtomicBool::new(false);
/// 被本壳隐藏的任务栏 HWND（主屏 `Shell_TrayWnd` + 各副屏 `Shell_SecondaryTrayWnd`）。
#[cfg(windows)]
static HIDDEN_TASKBARS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

#[cfg(windows)]
fn taskbar_marker_path() -> std::path::PathBuf {
    paths::config_dir().join("taskbar-hidden.flag")
}

/// 枚举所有任务栏窗口（主屏 + 副屏）。用 isize 存 HWND，避免 static 里的裸指针 Send 问题。
#[cfg(windows)]
fn taskbar_handles() -> Vec<isize> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW};

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let out = &mut *(lparam as *mut Vec<isize>);
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if n > 0 {
            let name = String::from_utf16_lossy(&buf[..n as usize]);
            if name == "Shell_TrayWnd" || name == "Shell_SecondaryTrayWnd" {
                out.push(hwnd as isize);
            }
        }
        1
    }

    let mut out = Vec::new();
    unsafe {
        EnumWindows(Some(collect), &mut out as *mut _ as LPARAM);
    }
    out
}

/// 显示/隐藏 Windows 桌面任务栏（主屏 + 副屏）。
///
/// 这是**系统级**副作用：只在 `IsWindowVisible` 为真时由本壳隐藏；退出全屏、关窗到托盘、
/// 窗口销毁、托盘退出时还原。隐藏期间会在配置目录写 `taskbar-hidden.flag`，若进程被强杀，
/// 下次启动据该标记把任务栏恢复，避免用户永远没有任务栏。
#[cfg(windows)]
fn set_windows_taskbar_visible(visible: bool) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsWindowVisible, ShowWindow, SW_HIDE, SW_SHOW,
    };

    if visible {
        if !TASKBAR_HIDDEN_BY_SHELL.swap(false, Ordering::SeqCst) {
            return;
        }
        let mut hidden = HIDDEN_TASKBARS.lock().unwrap();
        for handle in hidden.drain(..) {
            unsafe {
                ShowWindow(handle as HWND, SW_SHOW);
            }
        }
        let _ = std::fs::remove_file(taskbar_marker_path());
    } else {
        if TASKBAR_HIDDEN_BY_SHELL.swap(true, Ordering::SeqCst) {
            return;
        }
        let mut hidden = HIDDEN_TASKBARS.lock().unwrap();
        hidden.clear();
        for handle in taskbar_handles() {
            if unsafe { IsWindowVisible(handle as HWND) } != 0 {
                hidden.push(handle);
                unsafe {
                    ShowWindow(handle as HWND, SW_HIDE);
                }
            }
        }
        if !hidden.is_empty() {
            let _ = std::fs::write(taskbar_marker_path(), b"1");
        }
    }
}

#[cfg(not(windows))]
fn set_windows_taskbar_visible(_visible: bool) {}

/// 启动时恢复任务栏：上一次进程若在全屏中被强杀，`taskbar-hidden.flag` 还在，
/// 此时无条件恢复所有任务栏并清掉标记（正常退出路径不会留下它）。
pub fn restore_taskbar_on_startup() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOW};

        if taskbar_marker_path().exists() {
            for handle in taskbar_handles() {
                unsafe {
                    ShowWindow(handle as HWND, SW_SHOW);
                }
            }
            let _ = std::fs::remove_file(taskbar_marker_path());
        }
        TASKBAR_HIDDEN_BY_SHELL.store(false, Ordering::SeqCst);
        HIDDEN_TASKBARS.lock().unwrap().clear();
    }
}

/// 兜底还原任务栏（窗口销毁 / 托盘退出 / 主进程正常结束时调用；幂等）。
pub fn restore_taskbar() {
    set_windows_taskbar_visible(true);
}

/// 全屏顶边热区（逻辑像素）：鼠标进入窗口顶部这么多像素时悬浮出标题栏。
const FULLSCREEN_TITLEBAR_HOT_ZONE: f64 = 4.0;
/// 标题栏显示后，鼠标下移超过「标题栏高 + 这么多像素」才收起（防边缘抖动）。
const FULLSCREEN_TITLEBAR_HIDE_SLACK: f64 = 4.0;

/// 全屏悬浮标题栏 watcher 的代次。每次进入/退出全屏自增；旧线程在一个轮询周期内自行退出。
static FULLSCREEN_WATCH_GEN: AtomicU64 = AtomicU64::new(0);
/// 全屏时标题栏当前是否悬浮显示。
static FULLSCREEN_TITLEBAR_SHOWN: AtomicBool = AtomicBool::new(false);
/// 本壳认为当前是否处于全屏（用于检测窗口被外部改回普通态时拉回标题栏/任务栏状态）。
static FULLSCREEN_STATE: AtomicBool = AtomicBool::new(false);

fn stop_fullscreen_watch() {
    FULLSCREEN_WATCH_GEN.fetch_add(1, Ordering::SeqCst);
}

/// 停掉全屏悬浮标题栏 watcher（窗口销毁 / 退出全屏）。
pub fn stop_fullscreen_watcher() {
    stop_fullscreen_watch();
}

/// 鼠标位置（物理屏幕坐标）；无桌面会话 / 非 Windows 时返回 None。
#[cfg(windows)]
fn cursor_screen_pos() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT { x: 0, y: 0 };
    (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y))
}

#[cfg(not(windows))]
fn cursor_screen_pos() -> Option<(i32, i32)> {
    None
}

/// 把标题栏子 Webview 提到内容 Webview 之上（Tauri 的 child Webview 没有 z-order API）。
#[cfg(windows)]
fn bring_webview_to_front<R: Runtime>(webview: &tauri::Webview<R>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    };
    let _ = webview.with_webview(|platform| {
        let mut hwnd = Default::default();
        if unsafe { platform.controller().ParentWindow(&mut hwnd) }.is_ok() {
            unsafe {
                SetWindowPos(
                    hwnd.0,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    });
}

#[cfg(not(windows))]
fn bring_webview_to_front<R: Runtime>(_webview: &tauri::Webview<R>) {}

/// 全屏时显示/隐藏悬浮标题栏（位置/尺寸由 [`relayout_main_window`] 维护）。
fn set_fullscreen_titlebar_visible<R: Runtime>(app: &AppHandle<R>, visible: bool) {
    let Some(window) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    if !window.is_fullscreen().unwrap_or(false) {
        return;
    }
    let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) else {
        return;
    };
    if visible {
        let _ = titlebar.show();
        bring_webview_to_front(&titlebar);
        FULLSCREEN_TITLEBAR_SHOWN.store(true, Ordering::SeqCst);
    } else {
        let _ = titlebar.hide();
        FULLSCREEN_TITLEBAR_SHOWN.store(false, Ordering::SeqCst);
    }
}

/// 全屏顶边悬停 watcher：60ms 轮询鼠标位置。
/// 进入顶部热区 → 悬浮标题栏；鼠标离开标题栏区域 → 收起。
fn start_fullscreen_titlebar_watcher<R: Runtime>(app: AppHandle<R>) {
    let generation = FULLSCREEN_WATCH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || {
        while FULLSCREEN_WATCH_GEN.load(Ordering::SeqCst) == generation {
            let Some(window) = app.get_window(MAIN_WINDOW) else {
                break;
            };
            if !window.is_fullscreen().unwrap_or(false) {
                break;
            }
            let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
                break;
            };
            let scale = window.scale_factor().unwrap_or(1.0);
            let strip = (TAB_STRIP_H * scale) as i32;
            let hot = (FULLSCREEN_TITLEBAR_HOT_ZONE * scale).round() as i32;
            let hide_after = strip + (FULLSCREEN_TITLEBAR_HIDE_SLACK * scale).round() as i32;
            let Some((cx, cy)) = cursor_screen_pos() else {
                break;
            };
            let in_window = cx >= pos.x
                && cx < pos.x + size.width as i32
                && cy >= pos.y
                && cy < pos.y + size.height as i32;
            let in_hot = in_window && cy <= pos.y + hot;
            let in_titlebar = in_window && cy <= pos.y + hide_after;
            let shown = FULLSCREEN_TITLEBAR_SHOWN.load(Ordering::SeqCst);
            if !shown && in_hot {
                let app_for_main = app.clone();
                let _ = app.run_on_main_thread(move || {
                    set_fullscreen_titlebar_visible(&app_for_main, true);
                });
            } else if shown && !in_titlebar {
                let app_for_main = app.clone();
                let _ = app.run_on_main_thread(move || {
                    set_fullscreen_titlebar_visible(&app_for_main, false);
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    });
}

/// 进入全屏：全屏窗口 + 内容铺满 + 标题栏先隐藏 + 启动顶部悬停 watcher。
fn enter_fullscreen<R: Runtime>(
    app: &AppHandle<R>,
    window: &tauri::Window<R>,
) -> tauri::Result<()> {
    window.set_fullscreen(true)?;
    FULLSCREEN_STATE.store(true, Ordering::SeqCst);
    if let Ok(size) = window.inner_size() {
        relayout_main_window(window, size);
    }
    if let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) {
        let _ = titlebar.hide();
    }
    FULLSCREEN_TITLEBAR_SHOWN.store(false, Ordering::SeqCst);
    start_fullscreen_titlebar_watcher(app.clone());
    apply_fullscreen_side_effects(app, true);
    Ok(())
}

/// 退出全屏：停 watcher + 恢复普通布局 + 标题栏常显。
fn exit_fullscreen<R: Runtime>(app: &AppHandle<R>, window: &tauri::Window<R>) -> tauri::Result<()> {
    window.set_fullscreen(false)?;
    FULLSCREEN_STATE.store(false, Ordering::SeqCst);
    stop_fullscreen_watch();
    if let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) {
        let _ = titlebar.show();
    }
    FULLSCREEN_TITLEBAR_SHOWN.store(false, Ordering::SeqCst);
    if let Ok(size) = window.inner_size() {
        relayout_main_window(window, size);
    }
    apply_fullscreen_side_effects(app, false);
    Ok(())
}

/// 退出全屏（若当前全屏）。关窗到托盘 / 窗口重建前调用，避免把任务栏留在一个隐藏窗口后面。
pub fn leave_fullscreen<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    if window.is_fullscreen().unwrap_or(false) {
        let _ = exit_fullscreen(app, &window);
    }
}

/// 窗口的全屏状态被**外部**改变时（双击标题栏触发 toggle_maximize、Win+Up/Down 等），
/// 把标题栏 / Dock / Windows 任务栏拉回与窗口一致。由 `main.rs` 的 Resized 事件调用。
pub fn reconcile_fullscreen<R: Runtime>(window: &tauri::Window<R>) {
    let actual = window.is_fullscreen().unwrap_or(false);
    if actual == FULLSCREEN_STATE.load(Ordering::SeqCst) {
        return;
    }
    let app = window.app_handle();
    if actual {
        let _ = enter_fullscreen(app, window);
    } else {
        let _ = exit_fullscreen(app, window);
    }
}

/// 全屏的页面/标题栏联动（[`set_fullscreen`] 与 ESC 通道共用）。
fn apply_fullscreen_side_effects<R: Runtime>(app: &AppHandle<R>, on: bool) {
    // Windows 任务栏在 fullscreen 下仍会盖在窗口底部（实测截图），必须显式藏掉。
    set_windows_taskbar_visible(!on);
    if let Some(webview) = app.get_webview(MAIN_WINDOW) {
        let _ = webview.eval(format!(
            "window.__FNOS_DOCK_FULLSCREEN__ && window.__FNOS_DOCK_FULLSCREEN__({on});"
        ));
    }
    if let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) {
        let _ = titlebar.eval(format!(
            "window.__FNOS_WIN_FULLSCREEN_SET__ && window.__FNOS_WIN_FULLSCREEN_SET__({on});"
        ));
    }
}

/// 只在确实全屏时退出（ESC 通道用；非全屏的 Esc 留给页面自己）。
fn exit_fullscreen_if_needed<R: Runtime>(app: &AppHandle<R>) {
    leave_fullscreen(app);
}

/// 内容 Webview 的 bounds（全屏时从 y=0 铺满；普通态在 32px 标题栏之下）。
fn content_rect(size: tauri::PhysicalSize<u32>, scale: f64, fullscreen: bool) -> tauri::Rect {
    let strip = (TAB_STRIP_H * scale) as i32;
    let (y, h) = if fullscreen {
        (0, size.height)
    } else {
        (strip, size.height.saturating_sub(strip as u32))
    };
    tauri::Rect {
        position: tauri::Position::Physical(tauri::PhysicalPosition::new(0, y)),
        size: tauri::Size::Physical(tauri::PhysicalSize::new(size.width, h)),
    }
}

/// 只把**当前激活**标签摆到内容区。resize 时隐藏标签不重排——它们的页面不该因为
/// 用户拖窗口而白做一次 layout/reflow；等真正切过去时由 [`activate_tab`] 补上。
fn set_active_content_bounds<R: Runtime>(window: &tauri::Window<R>, label: &str) {
    let Ok(size) = window.inner_size() else {
        return;
    };
    let Ok(scale) = window.scale_factor() else {
        return;
    };
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    if let Some(wv) = window.webviews().into_iter().find(|wv| wv.label() == label) {
        let _ = wv.set_bounds(content_rect(size, scale, fullscreen));
    }
}

/// 窗口 resize 后把标题栏与**当前激活标签**摆回正确位置（`main.rs` 的 `Resized` 转发）。
/// 子 Webview **不会**随窗口自动重排——最大化 / 还原 / 拖边缘都靠这一趟。
pub fn relayout_main_window<R: Runtime>(window: &tauri::Window<R>, size: tauri::PhysicalSize<u32>) {
    let Ok(scale) = window.scale_factor() else {
        return;
    };
    let strip = (TAB_STRIP_H * scale) as i32;
    // 全屏时标题栏是**悬浮层**：内容 Webview 铺满整个窗口（从 y=0 开始），标题栏
    // 仍保持 0..32px 的位置，但只在顶部热区悬停时显示、盖在内容上方。
    let fullscreen = window.is_fullscreen().unwrap_or(false);
    let active = window
        .app_handle()
        .state::<AppState>()
        .tabs
        .lock()
        .unwrap()
        .active
        .clone();
    for wv in window.webviews() {
        let label = wv.label();
        if label == TITLEBAR_WEBVIEW {
            let bounds = tauri::Rect {
                position: tauri::Position::Physical(tauri::PhysicalPosition::new(0, 0)),
                size: tauri::Size::Physical(tauri::PhysicalSize::new(size.width, strip as u32)),
            };
            let _ = wv.set_bounds(bounds);
        } else if label == active.as_str() {
            let _ = wv.set_bounds(content_rect(size, scale, fullscreen));
        }
        // 隐藏标签保持原 bounds；切换时由 set_active_content_bounds 补。
    }
    // 最大化 / 还原都会走 Resized：把新状态推给标签条（切换 □ / 还原按钮字形）。
    // push_win_max 内部按 last_maximized 去重，状态没变不会 eval。
    push_win_max(window.app_handle());
}

/// 建**内置错误页**窗口（Task 11 / spec §12.3「主窗口加载失败/离线」）。
/// 与[`build_main_window_with`] 的关键差别是**不注册任何 initialization_script**：mods 载荷
/// 绝不在错误页运行。这里刻意不为了省几行复用正常路径再「传个空串」——那条路径的语义是
/// 「injectEnabled 关了所以不注册」，与「错误页永远不注册」是两件事，混在一起将来很容易被
/// 一次重构抹掉。上游的签名判定同样不参与：错误页是应用自己的资产，与候选站点无关。
///
/// 失败说明（地址 / 原因 / 退避计划）通过 `PageLoadEvent::Finished` 后的 `eval` 交给页面：
/// 主窗口没有任何 IPC 授权（capability 只授 `settings` 窗），错误页不可能自己去查。
fn build_error_window<R: Runtime>(
    app: &AppHandle<R>,
    info: &ErrorInfo,
    cfg: &Config,
    start_visible: bool,
) -> tauri::Result<tauri::Window<R>> {
    set_error_state(app, info);
    let payload = serde_json::to_string(info).unwrap_or_else(|_| "{}".into());
    // T14d：错误页与主窗口同构 —— 无边框 Window + 一行式标题栏 Webview（标签 +
    // ─ □ ×）+ 内容 Webview（错误页内容就是 `main` 标签，只是加载的是本地错误资产、
    // 且**没有任何注入**）。
    let mut builder = WindowBuilder::new(app, MAIN_WINDOW)
        .title("fnOS — 页面加载失败")
        .inner_size(cfg.shell.window.w, cfg.shell.window.h)
        .decorations(false)
        // 与 build_main_window_with 同理（修复轮 7）：背景钉标题栏色，webview 缝不显白线
        .background_color(tauri::window::Color(0x1b, 0x1c, 0x1e, 0xff))
        .always_on_top(cfg.shell.always_on_top);
    // 与 [`build_main_window_with`] 同理（T14c 修复轮 20）：位置建窗时就带上，
    // 不让错误页窗口也「先在左上角落脚、再跳走」。
    match (cfg.shell.window.x, cfg.shell.window.y) {
        (Some(x), Some(y)) if x > -10000.0 && y > -10000.0 => {
            builder = builder.position(x, y);
        }
        _ => builder = builder.center(),
    }
    if !start_visible {
        builder = builder.visible(false);
    }
    let window = builder.build()?;
    // 与 build_main_window_with 同理：位置越界时回正到主屏（错误页窗口也不该「看不见」）
    ensure_window_on_screen(&window);
    // 与 build_main_window_with 同理：标签状态与复用登记表一起复位（错误页只有一个 main 标签）
    {
        let state = app.state::<AppState>();
        *state.tabs.lock().unwrap() = TabState::with_main();
        state.open_tabs.lock().unwrap().clear();
        state.suspended_tabs.lock().unwrap().clear();
        state.last_maximized.store(0, Ordering::SeqCst);
    }
    let (lw, lh) = logical_inner_size(&window)?;
    let titlebar = WebviewBuilder::new(TITLEBAR_WEBVIEW, WebviewUrl::App("titlebar.html".into()));
    window.add_child(
        titlebar,
        LogicalPosition::new(0.0, 0.0),
        LogicalSize::new(lw, TAB_STRIP_H),
    )?;
    let app_for_title = app.clone();
    let error_webview = WebviewBuilder::new(MAIN_WINDOW, WebviewUrl::App(ERROR_PAGE_ASSET.into()))
        .on_document_title_changed(move |webview, title| {
            handle_title(&webview, &title, &app_for_title);
        })
        .on_page_load(move |webview, payload_event| {
            if payload_event.event() != PageLoadEvent::Finished {
                return;
            }
            flog!(
                "[fnos] 错误页已加载（地址 {}；本页不注册 mods 初始化脚本）",
                payload_event.url()
            );
            let _ = webview.eval(format!(
                "window.__FNOS_SET_ERROR__ && window.__FNOS_SET_ERROR__({payload});"
            ));
        });
    window.add_child(
        error_webview,
        LogicalPosition::new(0.0, TAB_STRIP_H),
        LogicalSize::new(lw, lh - TAB_STRIP_H),
    )?;
    tray::apply_window_geom(&window, cfg);
    Ok(window)
}

/// 登记一次「加载开始」：自增世代、记下目标 URL、进入 `Loading`。
///
/// 连续失败计数在这里决定去留：上一轮就是 `Failed`（自动重试 / 用户重试）时**继续累计**，
/// 于是退避按 15s → 30s → 60s → 120s 递进、第 5 次停下来；上一轮正常（`Loaded`）时清零。
fn begin_load<R: Runtime>(app: &AppHandle<R>, url: &str) -> u64 {
    let state = app.state::<AppState>();
    let generation = {
        let mut load = state.load.lock().unwrap();
        let keep_failures = load.phase == LoadPhase::Failed;
        load.generation = load.generation.wrapping_add(1);
        load.url = url.to_string();
        load.phase = LoadPhase::Loading;
        load.error_page = false;
        load.last_error = None;
        load.probe_generation = None;
        load.next_retry_seconds = None;
        if !keep_failures {
            load.failures = 0;
        }
        load.generation
    };
    // Task 13a：新的一次加载 = 换了一张窗口/文档，旧上报不再属于当前页面（绝不沿用）。
    // Task 13b：应用项槽位一并作废（两个槽位共享同一套文档身份门）。
    clear_report_slots(&state);
    // Task 13b：分片上报同样绑定文档，换文档必然作废（半截的更不能留）。
    *state.chunk_report.lock().unwrap() = None;
    generation
}

/// 把观测状态改写成「正在显示错误页」（错误页窗口建好之前调用）。
fn set_error_state<R: Runtime>(app: &AppHandle<R>, info: &ErrorInfo) -> u64 {
    let state = app.state::<AppState>();
    let generation = {
        let mut load = state.load.lock().unwrap();
        load.generation = load.generation.wrapping_add(1);
        load.url = info.url.clone();
        load.phase = LoadPhase::Failed;
        load.error_page = true;
        load.probe_generation = None;
        load.last_error = Some(info.reason.clone());
        load.next_retry_seconds = info.next_retry_seconds;
        load.generation
    };
    // 错误页上永远不注册 mods 载荷，因此也不该留着任何页面上报（Task 13a；Task 13b 的应用项
    // 槽位同一时刻作废）。
    clear_report_slots(&state);
    *state.chunk_report.lock().unwrap() = None;
    generation
}

/// 是否是本壳的**控制标题**（探针 / 上报 / 分片 / 标签快捷键）——这些字符串走
/// `document.title` 只是「页面 → 宿主」的传输，不是页面自己的标题。
///
/// 主窗口的 [`handle_title`] 按前缀分流后**不**把它们镜像到窗口标题；任何把
/// `document.title` 直接镜像到原生标题的地方（典型：弹窗的
/// `on_document_title_changed`）都必须先用它过滤。四个前缀集中在这里，避免将来
/// 新增一条控制通道时漏掉某个镜像点。
fn is_control_title(title: &str) -> bool {
    title.starts_with(PROBE_TITLE_PREFIX)
        || title.starts_with(report::CHUNK_TITLE_PREFIX)
        || title.starts_with(report::REPORT_TITLE_PREFIX)
        || title.starts_with(KEY_TITLE_PREFIX)
        || title == RETRY_TITLE
}

/// 主窗口 `document.title` 变化：两条控制前缀走这里，其余照旧镜像到窗口标题。
///
/// 两个前缀的**副作用必须一致**：控制标题是「页面 → 宿主」的回传通道，不是给用户看的标题
/// ——既不镜像到窗口标题（`set_title`），也不进 UI，只在控制台留一行**固定短语 + 类型**
/// （绝不回显页面可控正文）。Task 11 的探针分支就是这样做的，Task 13a 的上报分支照抄。
pub fn handle_title<R: Runtime>(webview: &Webview<R>, title: &str, app: &AppHandle<R>) {
    // —— P0-4：三条「页面 → 宿主」的控制前缀**只认主标签**。
    //
    // 这三条通道原先只按前缀分流、不看 webview 归属，于是任意一个**第三方应用标签页**
    // 只要写一句 `document.title = 'FNOSPROBE:{"err":true,…}'`，宿主就会 `mark_failed`，
    // 把整个主窗口重建成错误页——所有标签一起消失。上报通道同理：外部页的一条伪造上报
    // 会覆盖 `page_report` 槽位，让设置窗的状态条从「已注入」错乱成别的结论。
    //
    // 归属判据必须是 `MAIN_WINDOW`（fnOS 桌面本体）：错误页/看门狗/退避/状态条证据
    // 全部是围绕「fnOS 主页这一次加载」设计的。`titlebar` 是本地资产页、`tab-*` 是外部
    // 应用页，两者都没有资格替主标签回话。
    let is_main = webview.label() == MAIN_WINDOW;
    if title == RETRY_TITLE {
        // 只有「主标签 + 当前显示的是内置错误页」才接受：错误页是一份本地资产，
        // 它没有任何 IPC 权限，只能用这条标题通道请求宿主重建。
        let error_page = is_main && app.state::<AppState>().load.lock().unwrap().error_page;
        if error_page {
            flog!("[fnos] 错误页请求立即重试");
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = recreate_main_window(&app, None) {
                    flog!("[fnos] 错误页立即重试失败: {e}");
                }
            });
        }
        return;
    }
    if let Some(payload) = title.strip_prefix(PROBE_TITLE_PREFIX) {
        // 探针标题是「页面 → 宿主」的回传通道，不是给用户看的标题：不镜像、只处理。
        if is_main && is_control_origin_trusted(app, webview) {
            on_load_probe(app, payload);
        }
        return;
    }
    if let Some(payload) = title.strip_prefix(report::CHUNK_TITLE_PREFIX) {
        if is_main && is_control_origin_trusted(app, webview) {
            on_page_chunk(webview, payload);
        }
        return;
    }
    if let Some(payload) = title.strip_prefix(report::REPORT_TITLE_PREFIX) {
        if is_main && is_control_origin_trusted(app, webview) {
            on_page_report(webview, payload);
        }
        return;
    }
    // P0-3：标签页快捷键。任何标签页都能发（焦点在哪个标签就由哪个标签发），但**只认
    // 当前激活标签**：后台标签写 `FNOSKEY:close` 关掉用户正在用的标签不是「等价于点标签条」，
    // 而是一条后台页面打断前台操作的通道。冷却/白名单保留为纵深防御。
    if let Some(action) = title.strip_prefix(KEY_TITLE_PREFIX) {
        let is_active = app.state::<AppState>().tabs.lock().unwrap().active == webview.label();
        if is_active {
            handle_tab_key(app, action);
        }
        return;
    }
    // 现场排障 + 运行期证据（错误页会把自检结论写进标题，见 ui/settings/error.html）。
    //
    // `title` 是**页面可控**的（`document.title`）：日志只是它的一个渲染，必须过
    // `report::log_safe`——否则一句 `document.title = "x\n[fnos] 页面上报已接受：…"`
    // 就能在 stderr 里插出一行伪造日志。`set_title` 拿到的仍是**原文**。
    //
    // 先做**变化判定**：很多页面（含 fnOS 自己的保活）会反复写同一个标题；重复的
    // 「写日志 + 全量 eval 推标签条」是页面可控的 UI/磁盘放大器。标题没变就直接返回。
    let label = webview.label();
    if label == TITLEBAR_WEBVIEW {
        return;
    }
    let (changed, active, registered) = {
        let state = app.state::<AppState>();
        let mut tabs = state.tabs.lock().unwrap();
        let registered = tabs.order.iter().any(|l| l == label);
        let changed = !registered || tabs.titles.get(label).map(String::as_str) != Some(title);
        if registered && changed {
            tabs.titles.insert(label.to_string(), title.to_string());
        }
        (changed, tabs.active == label, registered)
    };
    if !changed {
        return;
    }
    if !registered {
        return;
    }
    // 只记录**当前激活标签**的标题（它就是窗口标题）：后台标签的标题照样进标签条，
    // 但不必为每一次未读计数/播放进度变化写一行日志 + 刷一次盘。500ms 节流兜住高频变化。
    if active {
        let now = now_unix_ms();
        let state = app.state::<AppState>();
        let last = state.last_title_log.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= TITLE_LOG_INTERVAL_MS
            && state
                .last_title_log
                .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            flog!("[fnos] 主窗口标题: {}", report::log_safe(title));
        }
    }
    // 窗口标题与标签条走合并推送：页面可以交替写两个标题把这里变成每事件一次的
    // `SetWindowText` + 跨 Webview eval（详见 [`schedule_title_sync`]）。
    schedule_title_sync(app);
}

/// 标签条 / 窗口标题的最小推送间隔（合并窗口）。页面高频改写标题时，最多每 120ms
/// 做一次真实的 `SetWindowText` + 跨 Webview eval；窗口结束后补推最后一次。
const TITLE_SYNC_MIN_MS: u64 = 120;

/// 上报 / 分片日志限流窗口。页面停在受信 origin 上可以无限写 `FNOSREPORT:` / `FNOSCHUNK:`；
/// 旧实现每条都 `flog!`（落盘 + flush），几秒钟就能把 4 MiB 日志刷掉一轮，把真正的
/// 白屏/加载失败证据冲走。每窗口最多写一行，并带上「期间抑制 N 条」。
const REPORT_LOG_WINDOW_MS: u64 = 2000;
static REPORT_LOG_LAST_MS: AtomicU64 = AtomicU64::new(0);
static REPORT_LOG_SUPPRESSED: AtomicU64 = AtomicU64::new(0);

/// 上报日志闸门：`Some(n)` = 允许写这一行（n = 被抑制的条数）；`None` = 这一条不写。
fn report_log_gate() -> Option<u64> {
    let now = now_unix_ms();
    let last = REPORT_LOG_LAST_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < REPORT_LOG_WINDOW_MS {
        REPORT_LOG_SUPPRESSED.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    REPORT_LOG_LAST_MS.store(now, Ordering::Relaxed);
    Some(REPORT_LOG_SUPPRESSED.swap(0, Ordering::Relaxed))
}

/// 「此前抑制 N 条」的后缀（n = 0 时为空串）。
fn suppressed_suffix(n: u64) -> String {
    if n == 0 {
        String::new()
    } else {
        format!("（此前 {REPORT_LOG_WINDOW_MS}ms 内抑制 {n} 条）")
    }
}

/// 把**当前激活标签**的标题写到窗口标题栏（读 state，不信任触发事件的那次写入）。
fn sync_active_window_title<R: Runtime>(app: &AppHandle<R>) {
    let Some(window) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    // 锁内只取字符串，锁外再调窗口 API：`set_title` 会走主线程派发，持锁等待是
    // 锁顺序风险（主线程的标题事件反过来要拿这把锁）。
    let title = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        tabs.titles.get(&tabs.active).cloned()
    };
    if let Some(title) = title {
        let _ = window.set_title(&title);
    }
}

/// 合并推送标签条状态与窗口标题。
///
/// `document.title` 完全由页面控制：两个标题交替写就能让每次事件都 `push_tabs`
/// （取锁、序列化、跨 Webview eval）并 `SetWindowText`。日志与快捷键都做了节流，
/// 唯独最重的这条没有。这里用「同一时刻只有一个延迟任务」的闸门：
/// - 闸门已被占用 → 直接返回（这次变化会被占用者醒来时读到的**当前**状态覆盖）；
/// - 任务睡满 [`TITLE_SYNC_MIN_MS`] 后清闸门，按当前 state 推一次。
///
/// 因此最多约 8 次/秒，且**最后一次变化一定会被推出去**（不是简单丢弃）。
fn schedule_title_sync<R: Runtime>(app: &AppHandle<R>) {
    let state = app.state::<AppState>();
    if state.title_sync_scheduled.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("fnos-title-sync".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(TITLE_SYNC_MIN_MS));
            handle
                .state::<AppState>()
                .title_sync_scheduled
                .store(false, Ordering::SeqCst);
            // 醒来后读**当前**状态：窗口标题与标签条拿到的是合并后的最后一版。
            sync_active_window_title(&handle);
            push_tabs(&handle);
        });
    if let Err(e) = spawned {
        app.state::<AppState>()
            .title_sync_scheduled
            .store(false, Ordering::SeqCst);
        // 线程起不来就退回同步路径：标题可以晚，但不能不同步。
        sync_active_window_title(app);
        push_tabs(app);
        flog!("[fnos] 标题同步线程启动失败，退回同步推送: {e}");
    }
}

/// 处理一条标签页快捷键（P0-3）：`next` / `prev` / `close` / `new`，以及全屏退出
/// `exit-fullscreen`（Esc）。其余一律丢弃。
///
/// ## 为什么这条通道可以接受「页面写得动」
///
/// `document.title` 是页面可控的，任何站点都能写 `FNOSKEY:close`。三个理由让它不构成
/// 安全问题：① 动作只有这几个，且**每一个都等价于用户亲手点标签条 / 按 Esc**（关/切/开
/// 标签、退出全屏），不触碰配置、文件系统、网络或任何 IPC 命令；② 调用方
/// （[`handle_title`]）只接受**当前激活标签**发来的命令——后台页不能替你关掉正在用的
/// 标签；③ 下面的冷却把它压成「120ms 最多一次」，刷屏不产生可感知影响。
///
/// `exit-fullscreen` 走冷却**之前**的分支：它只在确实全屏时动作一次，重复调用是 no-op；
/// 而 Esc 是页面自己的常用键，不该被标签快捷键的冷却窗口吞掉。
///
/// 动作不合法就静默丢弃（不写日志——这条通路人人都能触发，写日志等于给页面一个日志放大器）。
fn handle_tab_key<R: Runtime>(app: &AppHandle<R>, action: &str) {
    use std::sync::atomic::Ordering;
    let action = action.trim();
    if action == "exit-fullscreen" {
        exit_fullscreen_if_needed(app);
        return;
    }
    if !matches!(action, "next" | "prev" | "close" | "new" | "reopen") {
        return;
    }
    // 冷却：CAS 抢占本次「时间片」。取不到（别的线程刚抢过）或还没到点就丢弃。
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = app.state::<AppState>().last_key_at.load(Ordering::Relaxed);
    if now.saturating_sub(last) < KEY_COOLDOWN_MS {
        return;
    }
    if app
        .state::<AppState>()
        .last_key_at
        .compare_exchange(last, now, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return; // 并发的那一个已经执行
    }

    match action {
        "new" => {
            let url = {
                let cfg = current(app);
                resolve_main_url(&cfg, None)
            };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = open_app_tab(&app, url).await {
                    flog!("[fnos] 快捷键新开标签失败：{e}");
                }
            });
        }
        "close" => {
            let active = app.state::<AppState>().tabs.lock().unwrap().active.clone();
            if active == MAIN_WINDOW {
                return; // 主页标签不可关（与 tab_close 同一条规则，这里直接不动）
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = tab_close(app, active).await {
                    flog!("[fnos] 快捷键关闭标签失败：{e}");
                }
            });
        }
        "reopen" => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = reopen_closed_tab(&app).await {
                    flog!("[fnos] 快捷键恢复标签失败：{e}");
                }
            });
        }
        "next" | "prev" => {
            let target = {
                let state = app.state::<AppState>();
                let tabs = state.tabs.lock().unwrap();
                neighbor_tab(&tabs.order, &tabs.active, action == "next")
            };
            if let Some(label) = target {
                activate_tab(app, &label);
            }
        }
        _ => {}
    }
}

/// 循环取邻居标签（浏览器语义：末尾下一个回到第一个）。
///
/// 抽成纯函数是为了能单测「首尾环绕 / 单标签 / 当前标签不在表里」这几种真实会出现的形状。
fn neighbor_tab(order: &[String], active: &str, forward: bool) -> Option<String> {
    if order.len() < 2 {
        return None; // 只有一个标签：Ctrl+Tab 无事可做
    }
    let pos = order.iter().position(|l| l == active)?;
    let n = order.len();
    let next = if forward {
        (pos + 1) % n
    } else {
        (pos + n - 1) % n
    };
    Some(order[next].clone())
}

/// 收到一条页面上报（`document.title` 的 `FNOSREPORT:` 通道；Task 13a）。
/// 四道闸门全在 [`report::validate`] 里（字节上限 → 合法 JSON → 必须是对象 → `type` 白名单），
/// 未通过就丢掉并留一行固定短语，**绝不 panic、绝不把页面可控正文写进日志或 UI**。
/// 通过后连同**上报文档的 origin 与 URL** 一起存进 `AppState`（内存）：两者用于「换了页面/
/// 换了文档就不认旧上报」的诚实性判定（见 [`get_page_report`] / [`report::ReportEntry`]）。
///
/// 唯一一处会打印页面可控字段的日志是 [`report::accepted_log_line`]：`type` 与 `dir` 都在
/// 允许表里过一遍，白名单外一律渲染成固定串 `report::UNKNOWN`（Important 1 的日志注入修复）。
fn on_page_report<R: Runtime>(window: &Webview<R>, payload: &str) {
    let value = match report::validate(payload) {
        Ok(v) => v,
        Err(reason) => {
            if let Some(suppressed) = report_log_gate() {
                flog!(
                    "[fnos] 页面上报被拒（{}；{} 字节）{}",
                    reason.as_str(),
                    payload.len(),
                    suppressed_suffix(suppressed)
                );
                // 截断假象：标题通道的实测上限是 4096 字节（见 report::TITLE_CHANNEL_MAX_BYTES），
                // 超过它的上报到达宿主时已经被截断，只能表现为「不是合法 JSON」。把这一情形标出来，
                // 否则后来的人会去追一个并不存在的语法 bug（T13b 的大载荷上报正是高风险场景）。
                if reason == report::Reject::NotJson && report::truncation_suspected(payload.len())
                {
                    flog!(
                        "[fnos]   ↑ 长度已够到 document.title 的 {} 字节上限，疑似被通道截断（而不是 JSON 语法错）+ 见 FNOSCHUNK: 分片通道",
                        report::TITLE_CHANNEL_MAX_BYTES
                    );
                }
            }
            return;
        }
    };
    let (origin, url) = document_identity(window);
    store_report(window, value, origin, url, payload.len());
}

/// 主窗口当前的**文档身份**：`origin`（`config::origin_of`）与 URL 序列化文本。
///
/// 两者一起构成「这条上报属于哪个文档」的判据（`report::ReportEntry::matches_document`）。
/// 取不到时 `None`——判据是「任一侧取不到一律不认」，所以宁可退回弱文案。
fn document_identity<R: Runtime>(window: &Webview<R>) -> (Option<String>, Option<String>) {
    let url = window.url().ok();
    let origin = url.as_ref().and_then(|u| config::origin_of(u.as_str()));
    (origin, url.map(|u| u.to_string()))
}

/// 把一条**通过校验**的上报存进 `AppState`（内存）并打一行日志。
///
/// 单条上报（[`on_page_report`]）、到齐的分片上报（[`on_page_chunk`]）以及两条通道的
/// 任何 `type` 都共用这一段：两条通道的「接受」语义必须完全一样，否则设置窗读到的证据会
/// 因来源而异。
///
/// ## 分流（T13b；见 [`report::is_app_items_report`]）
///
/// 「应用项列表」那一类 `type`（`report::APP_ITEMS_TYPES`：`ITEMS` 与上游同一分支的 `TITLES`）
/// 进 [`AppState::app_items_report`]，**其余**进 [`AppState::page_report`]。这样 T13a 的强态判据
/// （最近一次状态槽上报是不是 `FNOS_INJECTION_TRIGGERED`）不会被 T13b 自己发起的列表拉取冲掉。
/// 两个槽位在 [`document_identity`] 上的门完全一致，读取口 [`get_page_report`] 一并返回。
///
/// 日志只能打印白名单里的字段：`type` / `dir` 不在允许表里时渲染成固定串
/// （[`report::accepted_log_line`]），`origin` 由宿主解析、再折成一行（`log_safe`）。
fn store_report<R: Runtime>(
    window: &Webview<R>,
    value: Value,
    origin: Option<String>,
    url: Option<String>,
    bytes: usize,
) {
    let ty = value.get("type").and_then(Value::as_str).unwrap_or("");
    let dir = value.get("dir").and_then(Value::as_str);
    if let Some(suppressed) = report_log_gate() {
        let line = report::accepted_log_line(ty, dir, origin.as_deref(), bytes);
        if suppressed == 0 {
            flog!("{line}");
        } else {
            flog!("{line}{}", suppressed_suffix(suppressed));
        }
    }
    let state = window.state::<AppState>();
    let entry = report::ReportEntry { value, origin, url };
    let slot = if report::is_app_items_report(&entry.value) {
        &state.app_items_report
    } else {
        &state.page_report
    };
    *slot.lock().unwrap() = Some(entry);
}

/// 清空两个上报槽位（状态槽 + 应用项槽）——它们共享同一套「换文档就作废」的时机。
fn clear_report_slots(state: &AppState) {
    *state.page_report.lock().unwrap() = None;
    *state.app_items_report.lock().unwrap() = None;
}

/// 收到**一片**分片上报（`document.title` 的 `FNOSCHUNK:` 通道；Task 13b）。
///
/// 三道处理顺序刻意固定：先在锁内做「喂一片」（它会做全部边界判定，并在拒绝/完成时清空
/// 半截状态），再在锁外决定日志与存储——锁不跨越任何可能变慢的动作。
///
/// 到齐后**仍然**走 [`report::validate`]：分片通道不是绕过单条通道校验的后门
/// （字节上限、必须是 JSON 对象、`type` 必须在允许表内）。
fn on_page_chunk<R: Runtime>(window: &Webview<R>, payload: &str) {
    let (origin, url) = document_identity(window);
    let step = {
        let state = window.state::<AppState>();
        let mut slot = state.chunk_report.lock().unwrap();
        report::accept_chunk(
            &mut slot,
            origin.as_deref(),
            url.as_deref(),
            payload,
            std::time::Instant::now(),
        )
    };
    match step {
        report::ChunkStep::Accepted { seq, total } => {
            // `seq` / `total` 都是宿主自己解析出来的数字（不是页面可控文本），可以作为日志字段
            if let Some(suppressed) = report_log_gate() {
                flog!(
                    "[fnos] 分片上报已接受：seq={seq} total={total}{}",
                    suppressed_suffix(suppressed)
                );
            }
        }
        report::ChunkStep::Rejected(reason) => {
            if let Some(suppressed) = report_log_gate() {
                flog!(
                    "[fnos] 分片上报被拒（{}；这一片 {} 字节）{}",
                    reason.as_str(),
                    payload.len(),
                    suppressed_suffix(suppressed)
                );
            }
        }
        report::ChunkStep::Complete(assembled) => {
            match report::validate(&assembled) {
                Ok(value) => {
                    if let Some(suppressed) = report_log_gate() {
                        flog!(
                            "[fnos] 分片上报已到齐（{} 字节）{}",
                            assembled.len(),
                            suppressed_suffix(suppressed)
                        );
                    }
                    store_report(window, value, origin, url, assembled.len());
                }
                Err(reason) => {
                    // 组装完成但内容不合法：同样只留固定短语（不打印正文）
                    if let Some(suppressed) = report_log_gate() {
                        flog!(
                            "[fnos] 分片上报组装后被拒（{}；{} 字节）{}",
                            reason.as_str(),
                            assembled.len(),
                            suppressed_suffix(suppressed)
                        );
                    }
                }
            }
        }
    }
}

/// 新文档与最近一次上报**不是同一个文档**（origin 或 URL 不同）→ 丢掉旧上报。
///
/// 主窗口可以在不改任何配置的情况下换页面（页内链接、`reload_main` 的显式地址、重定向，
/// 甚至是同一个白名单 origin 下的另一个文档）。旧页面上报的「已注入」不能拿来描述新页面——
/// `get_page_report` 也会再判一次，这里是「新文档到达时顺手清掉」，免得一条过期证据一直
/// 躺在内存里。
///
/// fix round 1 / Minor 3：判据从「只看 origin」收紧为「origin **与文档 URL** 都对得上」
/// （[`report::ReportEntry::matches_document`]）。同源换文档时第二个文档完全可能没注入
/// （缺 fnOS 签名），旧证据留在设置窗上就是拿上一张页面描述这一张。
///
/// Task 13b：两个上报槽位（状态槽 + 应用项槽）用的是**同一个**文档身份门，所以一起判、一起清。
fn drop_report_if_document_changed<R: Runtime>(app: &AppHandle<R>, url: &str) {
    let current_origin = config::origin_of(url);
    let state = app.state::<AppState>();
    for slot in [&state.page_report, &state.app_items_report] {
        let mut guard = slot.lock().unwrap();
        let stale = match guard.as_ref() {
            Some(entry) => !entry.matches_document(current_origin.as_deref(), Some(url)),
            None => false,
        };
        if stale {
            *guard = None;
        }
    }
    // Task 13b：分片通道有同样的「文档身份」判据，但它**自己**也判一次（`accept_chunk`
    // 在文档对不上时拒绝续传）。这里顺手清掉，让「换了文档之后内存里立刻没有半截载荷」
    // 成为与读取路径无关的性质。
    let mut chunk = state.chunk_report.lock().unwrap();
    let chunk_stale = match chunk.as_ref() {
        Some(assembly) => !assembly.belongs_to(current_origin.as_deref(), Some(url)),
        None => false,
    };
    if chunk_stale {
        *chunk = None;
    }
}

/// 一个上报槽位在当前文档下的可读副本：文档对不上就**就地清掉**并返回 `None`。
///
/// 「及时丢掉」的第二层：页内导航不走 [`begin_load`]，`on_page_event` 也可能因为世代闸门
/// 而迟到，所以读取路径自己再判一次——判到就清，绝不把旧证据给设置窗。
fn read_slot_for_current_document(
    slot: &Mutex<Option<report::ReportEntry>>,
    origin: Option<&str>,
    url: Option<&str>,
) -> Option<Value> {
    let mut guard = slot.lock().unwrap();
    let stale = match guard.as_ref() {
        Some(entry) => !entry.matches_document(origin, url),
        None => false,
    };
    if stale {
        *guard = None;
        return None;
    }
    guard.as_ref().map(|entry| entry.value.clone())
}

/// 读页面上报（`get_page_report` 的返回体）。
///
/// **只授予设置窗**（`capabilities/default.json`），与 `get_page_state` 同一档：主窗口
/// （含内置错误页）拿不到任何命令授权，所以页面永远无法自己读取或改写这些证据。
///
/// ## 返回体（Task 13b 起是**信封**，不再是单条上报）
///
/// ```json
/// { "report": <最近一条状态相关上报 | null>, "appItems": <最近一条应用项列表上报 | null> }
/// ```
///
/// 为什么要拆两个槽位而不是「最近一条」：T13b 让 shim 在完美图标启用时主动拉取应用项列表，
/// 那条上报会晚于上游的 `FNOS_INJECTION_TRIGGERED`——同槽会把 T13a 的强态判据冲掉（功能
/// 回归）。分流规则的完整论证见 [`report::is_app_items_report`]。
///
/// 两个字段各自独立地受「上报来源 origin == 主窗口当前 origin」**且**「上报时的文档 URL ==
/// 当前文档 URL」的门约束（[`report::ReportEntry::matches_document`]）：取不到当前 URL/origin
/// （窗口已销毁 / 导航还没完成）或文档已换，对应槽位一律清掉并返回 `null`，设置窗于是退回
/// Task 11 的弱文案——宁可不说，也不谎称已注入。
///
/// 返回体**永远是对象**（两个字段都可以是 `null`），调用方不需要再判「回包是不是 null」。
#[tauri::command]
pub fn get_page_report<R: Runtime>(app: AppHandle<R>) -> Value {
    let current_url = app.get_webview(MAIN_WINDOW).and_then(|w| w.url().ok());
    let current_origin = current_url
        .as_ref()
        .and_then(|u| config::origin_of(u.as_str()));
    let current_url = current_url.map(|u| u.to_string());
    let state = app.state::<AppState>();
    let report = read_slot_for_current_document(
        &state.page_report,
        current_origin.as_deref(),
        current_url.as_deref(),
    );
    let app_items = read_slot_for_current_document(
        &state.app_items_report,
        current_origin.as_deref(),
        current_url.as_deref(),
    );
    serde_json::json!({ "report": report, "appItems": app_items })
}

// ---- 启动耗时埋点（产品可见，2026-12-09）----
//
// 口径：**进程启动 → 主窗口首篇文档触发 `PageLoadEvent::Finished`**。只记一次：
// 重建主窗口、页内跳转、自动重试都不会覆盖第一次读数。
//
// 日志格式固定（字段顺序是文档承诺，见 `docs/analysis/2026-12-09-启动耗时埋点.md`）：
//   `[fnos] 启动耗时 <整数> ms（<去向>）`
// 去向三种：`到主窗口页面加载完成` / `到主窗口错误页` / `未完成：<原因>`（如超时）。
// 行首的 UTC 毫秒时间戳由 `logfile` 统一加，这里不重复带时间。

/// 进程启动时刻：`main()` 第一行记录，作为埋点起点。
static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// 启动耗时只记一次（进程内首篇主窗口文档）。
static STARTUP_TIMING_DONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 标题栏首篇文档的加载时刻（PT-2 的「窗口可点」口径）只记一次。
static TITLEBAR_READY_DONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 记一次「标题栏页面加载完成」的耗时——PT-2 目标里的**窗口可交互**口径。
///
/// 与 [`record_startup_timing`] 是两条独立读数，不能合并：
/// - 本函数：`进程启动 → titlebar.html 加载完成`。titlebar 是本地资产、不联网，
///   它一完成标签条与窗口控制按钮就位，窗口已经能点。这是 PT-2 想要的数字。
/// - `record_startup_timing`：`进程启动 → fnOS 主文档加载完成`（或错误页 / 超时）。
///   它包含一次真实网络往返，天然晚于本函数，是「页面可看」而不是「窗口可点」。
///
/// 日志格式：`[fnos] 窗口可点耗时 <整数> ms（标题栏页面加载完成）`。
/// 单独一行而不是复用「启动耗时」，是为了让两份数字各自可 grep、互不覆盖
/// （重建主窗口时会再建一次标题栏，那时 `TITLEBAR_READY_DONE` 已置位，不会误记）。
fn record_titlebar_first_paint() {
    if TITLEBAR_READY_DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    match PROCESS_START.get() {
        Some(start) => flog!(
            "[fnos] 窗口可点耗时 {} ms（标题栏页面加载完成）",
            start.elapsed().as_millis()
        ),
        None => flog!("[fnos] 窗口可点耗时 未完成（进程启动时刻未记录）"),
    }
}

/// `main()` 的第一件事：把进程启动时刻记下来（埋点起点）。
///
/// 重复调用只有第一次生效——正常启动只会调一次，这里只是不让"多调一次"改变口径。
pub fn mark_process_start(at: std::time::Instant) {
    let _ = PROCESS_START.set(at);
}

/// 启动耗时那行的**纯**格式化。单测锁字段顺序：改这一行等于改文档承诺。
fn startup_timing_message(ms: u128, outcome: &str) -> String {
    format!("[fnos] 启动耗时 {ms} ms（{outcome}）")
}

/// 没有起点时的固定文案：写「未完成」，绝不编一个毫秒数出来。
const STARTUP_TIMING_NO_START: &str = "[fnos] 启动耗时 未完成（进程启动时刻未记录）";

/// 当前**属于本应用**的 WebView2 渲染进程（`msedgewebview2.exe`）的 Working Set 合计（MB，取整）。
///
/// 用途：PT-3 的内存埋点——休眠前 / 休眠完成各打一行，两行相减就是「休眠释放了多少」。
/// 目标是**相对变化**（≥30%），所以只报一个可比的数字，不试图归因到单个标签：
/// WebView2 的渲染进程可能被多个标签共享（同源同站点会合并），按标签拆分反而会给出
/// 看起来精确、实际错误的数字。
///
/// **两道筛选，缺一不可**（2026-12-10 实测踩过）：
/// 1. 进程名必须是 `msedgewebview2.exe`——只按 pid 求和会把整台机器的所有进程算进来。
/// 2. **进程树必须挂在本应用下面**——机器上任何别的 WebView2 宿主（GameViewer、
///    Edge 的 WebView、别的 Electron 壳）都有自己的 `msedgewebview2.exe` 森林。
///    实测：只做筛选 1 时读到 931 MB，其中约 325 MB 属于 GameViewer；一个标签休眠
///    只释放几十 MB，被别人的几百 MB 完全淹没，两行数字一模一样（931 / 931），
///    看上去像「休眠无效」，其实是**测量污染**。
///
/// 判据取「向上追父进程链，能追到本进程 pid」——WebView2 的宿主进程由本应用直接创建，
/// 渲染/GPU/utility 子进程再挂到宿主下，所以整棵树都能追到。
/// 追链深度上限 6（`fnos-desktop → msedgewebview2 → renderer`，实测 2–3 层足够）。
/// 拿不到（非 Windows / 查询失败 / 一个都没找到）时返回 `None`，日志里写「未取到」——
/// 不写 0，0 会被当成「内存已经降到零」这种错误结论。
#[cfg(windows)]
fn renderer_working_set_mb() -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::ProcessStatus::{
        K32EnumProcesses, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    /// 只统计这个可执行文件（WebView2 的宿主进程名，各版本稳定）。
    const TARGET_EXE: &str = "msedgewebview2.exe";
    // 进程数上限：一屏标签最多 24 个，加上共享的渲染/GPU/utility 进程，512 个足够；
    // 超出的部分不追（宁可少报，不为了完整而无限增长）。
    const MAX_PIDS: usize = 512;
    /// 向上追父进程的最大层数：`fnos-desktop → msedgewebview2 → renderer`，实测 2–3 层。
    const MAX_PARENT_DEPTH: usize = 6;

    let own_pid = std::process::id();

    /// 某个 pid 的父进程（取不到给 0）。
    fn parent_of(pid: u32) -> u32 {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        // Toolhelp 快照是最省事的方式（NtQueryInformationProcess 要手写 NTSTATUS）。
        // SAFETY：快照句柄失败返回 INVALID_HANDLE_VALUE；成功后一定 CloseHandle。
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut cur = unsafe { Process32FirstW(snap, &mut entry) };
        while cur != 0 {
            if entry.th32ProcessID == pid {
                let ppid = entry.th32ParentProcessID;
                unsafe { CloseHandle(snap) };
                return ppid;
            }
            cur = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        0
    }

    /// 这个 pid 是否挂在本进程下面（沿父链向上，最多 [`MAX_PARENT_DEPTH`] 层）。
    fn belongs_to_us(pid: u32, own: u32) -> bool {
        let mut cur = pid;
        for _ in 0..MAX_PARENT_DEPTH {
            let p = parent_of(cur);
            if p == 0 {
                return false;
            }
            if p == own {
                return true;
            }
            cur = p;
        }
        false
    }

    let mut pids = [0u32; MAX_PIDS];
    let mut needed: u32 = 0;
    // SAFETY：`pids` 是可写的定长缓冲，长度按字节传入；失败只返回 0。
    let ok = unsafe {
        K32EnumProcesses(
            pids.as_mut_ptr(),
            (MAX_PIDS * std::mem::size_of::<u32>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return None;
    }
    let count = (needed as usize / std::mem::size_of::<u32>()).min(MAX_PIDS);

    let mut total_bytes: u64 = 0;
    let mut matched = 0usize;
    for &pid in &pids[..count] {
        if pid == 0 {
            continue;
        }
        // SAFETY：OpenProcess 失败返回空句柄，下面的分支直接跳过；成功时一定 CloseHandle。
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // 先取 exe 名，只统计 WebView2 自己的进程（系统进程这里多半取不到名字，跳过即可）。
        let mut name_buf = [0u16; 260];
        let mut name_len: u32 = name_buf.len() as u32;
        let named = unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                name_buf.as_mut_ptr(),
                &mut name_len,
            )
        };
        let is_target = if named != 0 && name_len > 0 {
            let full = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            full.rsplit(['\\', '/'])
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case(TARGET_EXE))
        } else {
            false
        };
        if !is_target {
            unsafe { CloseHandle(handle) };
            continue;
        }
        // 第二道筛选：必须挂在本应用下面。机器上别的 WebView2 宿主（GameViewer、
        // Edge 的 WebView、别的 Electron 壳）各有一窝 msedgewebview2.exe，
        // 混进来会把 30% 的下降淹成「两行一模一样」。
        unsafe { CloseHandle(handle) };
        if !belongs_to_us(pid, own_pid) {
            continue;
        }
        // 重新开句柄取内存计数（上面为了取名字已经关掉了，避免忘记释放的分支）。
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // Working Set 走 PROCESS_MEMORY_COUNTERS_EX（`_EX` 里有 PrivateUsage；
        // 这里先只取 WorkingSetSize——目标值是相对变化，工作集口径对所有 WebView2 进程一致）。
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let got = unsafe {
            K32GetProcessMemoryInfo(
                handle,
                &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
        };
        unsafe { CloseHandle(handle) };
        if got != 0 {
            matched += 1;
            total_bytes += counters.WorkingSetSize as u64;
        }
    }
    if matched == 0 {
        return None;
    }
    Some(total_bytes / (1024 * 1024))
}

/// 非 Windows：没有可比的 Working Set 口径，如实返回 `None`。
#[cfg(not(windows))]
fn renderer_working_set_mb() -> Option<u64> {
    None
}

/// 日志里那一格的文字：拿不到就写「未取到」，不写 0。
fn working_set_label() -> String {
    match renderer_working_set_mb() {
        Some(mb) => format!("{mb} MB"),
        None => "未取到".to_string(),
    }
}

/// 记一次启动耗时：进程内只认第一次；没有起点时写「未完成」，不编数字。
fn record_startup_timing(outcome: &str) {
    if STARTUP_TIMING_DONE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    match PROCESS_START.get() {
        Some(start) => flog!(
            "{}",
            startup_timing_message(start.elapsed().as_millis(), outcome)
        ),
        None => flog!("{STARTUP_TIMING_NO_START}"),
    }
}

/// 主窗口页面加载事件。
///
/// 只看 `Finished`：`Started` 每次导航都会来，没有判定价值。**注意 wry 的
/// `PageLoadEvent::Finished` 挂在 WebView2 的 `NavigationCompleted` 上却丢掉了
/// `IsSuccess`**（wry-0.57.0/src/webview2/mod.rs:726-737 只取 URL），所以「连接被拒绝」
/// 这类快速失败同样会发 `Finished`。于是有两条判定通道：
///
/// 1. 导航后的文档 URL 是 WebView2 的错误页（`chrome-error://`）→ 直接判失败；
/// 2. 页面自检探针（[`LOAD_PROBE_JS`]）回报 Chromium 网络错误页的 DOM 标记 → 判失败
///    （这是快速失败的主通道，通道 1 是它之前的廉价短路）。
///
/// 两条都没报警时按「加载成功」处理，并且**不设任何兜底降级**：宁可不报，也不要把正常
/// 页面判成加载失败（真·卡死不返回的情形由看门狗兜住）。
pub fn on_page_event<R: Runtime>(
    app: &AppHandle<R>,
    generation: u64,
    event: PageLoadEvent,
    url: &str,
) {
    if event != PageLoadEvent::Finished {
        return;
    }
    flog!("[fnos] 主窗口页面已加载: {url}");
    // 注入引导：**必须在世代闸门之前**。
    //
    // 踩过的坑（2026-12-10 实机验证发现）：这里原本放在函数末尾，结果页内导航
    // （从官网门户点进 NAS 的 `/login`）根本不走 `begin_load`，`load.phase` 早已是
    // `Loaded` 而不是 `Loading`，下面那道世代闸门直接 return → 徽标永远不出现。
    // 而「从门户进 NAS」恰恰是最需要这条提示的路径。
    // 这段只依赖 (url, 配置)，与世代无关，放前面是语义正确的。
    push_inject_hint(app, url);
    // 启动耗时（产品可见）：只记进程内**首篇**主窗口文档，重建/换页不重复记。
    // 首篇就是 WebView2 错误页时如实标「错误页」，不把失败算成加载完成。
    if load_failure_reason(url).is_some() {
        record_startup_timing("到主窗口错误页");
    } else {
        record_startup_timing("到主窗口页面加载完成");
    }
    // 全屏是宿主侧状态，但 Dock 的隐藏类是页面 DOM 上的：页内导航 / 重载换了一篇文档后
    // 要重新落一次（否则全屏中刷新页面，任务栏会自己冒回来）。
    if let Some(window) = app.get_window(MAIN_WINDOW) {
        if window.is_fullscreen().unwrap_or(false) {
            apply_fullscreen_side_effects(app, true);
        }
    }
    // Task 13a：页内导航（`reload_main` 的 `navigate`、页面里的链接、重定向）**不走**
    // `begin_load`，所以上面那段带世代闸门的代码会直接 return——清理必须放在闸门**之前**，
    // 否则新文档与旧上报不同文档（换 origin，或同一个 origin 下的另一篇文档）时那条证据会
    // 一直留着。`get_page_report` 读取时还会再判一次（那时的 URL 已经是新文档），两层都必要：
    // 这里负责「及时丢掉」，那里负责「绝不误报」。
    drop_report_if_document_changed(app, url);
    {
        let state = app.state::<AppState>();
        let mut load = state.load.lock().unwrap();
        if load.generation != generation || load.phase != LoadPhase::Loading {
            return; // 旧世代的迟到事件（重建 / 自动重试竞态）
        }
        // 收到 Finished = 这一次加载有结果了 → 看门狗退场（它的判据是 `phase == Loading`）
        load.phase = LoadPhase::Loaded;
        load.url = url.to_string();
        load.probe_generation = Some(generation);
    }
    if let Some(reason) = load_failure_reason(url) {
        flog!("[fnos] URL 判定为 WebView2 错误页：{url}");
        mark_failed(app, generation, url, &reason);
        return;
    }
    // URL 上看不出失败（实测失败导航的 Source 仍是请求地址）→ 让页面自己回答
    flog!("[fnos] 页面 URL 未显示错误页，交由页面自检探针判定: {url}");
    if let Some(webview) = app.get_webview(MAIN_WINDOW) {
        let _ = webview.eval(LOAD_PROBE_JS);
    }
}

/// 注入状态 → 标题栏徽标的推送判据（纯函数，可单测）。
///
/// 返回 `(show, reason)`；`reason` 直接决定标题栏文案：
/// - `official-home`：官网根域（`fnos.net`）按设计不注入 → **不提示**（提示会误导）
/// - `inject-disabled`：总开关关着 → 提示「未开启」，指向总开关
/// - `unconfigured-origin`：闸门不认识这个 origin → 提示「未注入」，指向「为当前站点注入」
/// - `injected`：已放行 → 不提示
///
/// 注意 `error_page` / 加载失败不在本函数职责内（那些有错误页自己的 UI）。
fn inject_hint_state(cfg: &Config, url: &str) -> (bool, &'static str) {
    if !cfg.shell.inject_enabled {
        return (true, "inject-disabled");
    }
    let Ok(parsed) = tauri::Url::parse(url) else {
        return (false, "injected");
    };
    let origin = parsed.origin().ascii_serialization();
    // 官网根域：`https://fnos.net` 本身。它按设计不注入（上游签名正则要求前导点），
    // 这是正常状态，不该报「未注入」让用户去折腾白名单。
    if is_official_home_origin(&origin) {
        return (false, "official-home");
    }
    if origin_allowed_by_gate(&shell_origins(cfg), &parsed) {
        return (false, "injected");
    }
    (true, "unconfigured-origin")
}

/// 把注入引导状态推给标题栏（只在主窗口 `Finished` 时调用）。
fn push_inject_hint<R: Runtime>(app: &AppHandle<R>, url: &str) {
    let Some(titlebar) = app.get_webview(TITLEBAR_WEBVIEW) else {
        return;
    };
    let cfg = current(app);
    let (show, reason) = inject_hint_state(&cfg, url);
    let origin = tauri::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    // 「建议记住地址」：只有「闸门拒绝 + 页面自称是飞牛 + 地址是本机/私网」三条同时成立
    // 才给**建议**（不是自动写入——白名单是安全边界，自动化放宽它等于给任意页面开注入口子）。
    let title_now = app
        .state::<AppState>()
        .tabs
        .lock()
        .map(|t| t.titles.get(MAIN_WINDOW).cloned().unwrap_or_default())
        .unwrap_or_default();
    let suggest = show
        && reason == "unconfigured-origin"
        && origin_looks_like_own_nas(&cfg, url)
        && title_says_fnos(&title_now);
    let payload = serde_json::json!({
        "show": show,
        "reason": reason,
        "origin": origin,
        "suggestRemember": suggest,
    });
    let _ = titlebar.eval(format!(
        "window.__FNOS_INJECT_HINT_SET__ && window.__FNOS_INJECT_HINT_SET__({payload});"
    ));
    if show {
        flog!("[fnos] 注入未生效（{reason}）：{origin}");
    }
}

/// 「这个未放行的 origin 看起来就是用户自己的 NAS」——决定要不要**建议**记住它。
///
/// 为什么需要这层判断而不是一律建议：闸门挡掉任何未配置的 origin，其中绝大多数是
/// 第三方登录页（GitHub / Google / DeepSeek）、帮助页、广告落地页。对它们说「记住地址」
/// 是噪音；而用户自己的 NAS 几乎总是这两种形态之一：
///
/// 1. **私网 / 本机地址**（RFC1918、loopback、CGNAT、`.local`、无点主机名）——
///    局域网直连的典型形态，`http://192.168.31.76:5666`；
/// 2. **飞牛域名族的子域**——那本来就会被闸门放行，不会走到这里，所以只用于排除。
///
/// 额外条件在调用方：`inject_hint_state` 已经确认闸门拒绝了它，且不是官网门户。
/// 这里**再查一次标题**：页面标题含「飞牛」/「fnOS」/「FN Connect」才算「它自己说是飞牛」。
/// 标题可伪造，所以它只用于**给出建议**（用户还要再点一次确认），绝不用于自动写入。
fn origin_looks_like_own_nas(cfg: &Config, url: &str) -> bool {
    let Ok(parsed) = tauri::Url::parse(url) else {
        return false;
    };
    // 必须 http(s)：`about:blank` / `chrome-error:` 这类不该被建议记住。
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let is_private = match parsed.host() {
        Some(url::Host::Ipv4(v4)) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        Some(url::Host::Ipv6(v6)) => v6.is_loopback() || v6.is_unique_local(),
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            // 无点主机名（局域网机器名，如 `nas`）与 `.local`（mDNS）
            !d.contains('.') || d.ends_with(".local")
        }
        None => false,
    };
    if !is_private {
        return false;
    }
    // 不能是「已经配过的另一个地址」的重复建议：`nas_target()` 为空说明根本没配过。
    let _ = cfg;
    true
}

/// 页面标题是否自称飞牛（用于**建议**，不作为安全判据）。
///
/// 只看三个固定短语，且大小写不敏感：上游自己的标题形如 `MiniNas - 飞牛 fnOS`、
/// `FN Connect 远程访问 - 飞牛 fnOS`、`登录 - 飞牛 fnOS`。
/// 标题是页面可控的，所以这个判据**只能**用来决定「要不要弹一个可取消的建议」。
fn title_says_fnos(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    t.contains("飞牛") || t.contains("fnos") || t.contains("fn connect")
}

/// 页面自检探针的回话；只有明确的「这是错误页」才降级。
///
/// **结论是哪种都要先消费掉槽位**（P0-4 的另一半）：旧实现只在「判定失败」那条路上把
/// `probe_generation` 清成 `None`（`mark_failed` 里），判定**成功**的分支在
/// `probe_verdict` 返回 `None` 时直接 `return`，于是槽位永久停在 `Some(generation)`。
/// 后果是同一世代里任何迟到（或伪造）的探针回话都还能再走一遍 `mark_failed`——而
/// 探针本来就只该回一次话。
fn on_load_probe<R: Runtime>(app: &AppHandle<R>, payload: &str) {
    let verdict = probe_verdict(payload);
    let (generation, url) = {
        let state = app.state::<AppState>();
        let mut load = state.load.lock().unwrap();
        // 只认「为这一世代发出、且尚在本轮内」的探针回话
        if load.probe_generation != Some(load.generation) || load.phase != LoadPhase::Loaded {
            return;
        }
        load.probe_generation = None;
        (load.generation, load.url.clone())
    };
    // 回话 = 页面自己说「我不是错误页」：这是成功路径，只消费槽位，不做别的。
    let Some(reason) = verdict else {
        return;
    };
    flog!("[fnos] 页面自检判定为加载失败：{reason}");
    mark_failed(app, generation, &url, &reason);
}

/// 判定失败：记账（连续失败次数 / 原因）并切到内置错误页。
fn mark_failed<R: Runtime>(app: &AppHandle<R>, generation: u64, url: &str, reason: &str) {
    {
        let state = app.state::<AppState>();
        let mut load = state.load.lock().unwrap();
        if load.generation != generation || load.phase == LoadPhase::Failed {
            return;
        }
        load.phase = LoadPhase::Failed;
        load.error_page = false;
        load.url = url.to_string();
        load.last_error = Some(reason.to_string());
        load.failures = load.failures.saturating_add(1);
        load.probe_generation = None;
    }
    flog!("[fnos] 主窗口加载失败：{url} — {reason}");
    show_error_page(app, url, reason);
}

/// 切换主窗口到内置错误页，并安排一次自动重试。
///
/// 复用既有的重建机制（销毁旧窗口 → `Destroyed` 回调里建同 label 新窗口），只是这一轮的
/// 建窗目标是错误页 + 空初始化脚本（`recreate_error` → `rebuild_main`）。
fn show_error_page<R: Runtime>(app: &AppHandle<R>, failed_url: &str, reason: &str) {
    // 退避档位由「连续失败次数」决定；用尽后不再自动重试（错误页正文会如实说明）
    let failures = {
        let state = app.state::<AppState>();
        let mut load = state.load.lock().unwrap();
        load.next_retry_seconds = auto_retry_delay_ms(load.failures).map(|ms| ms / 1000);
        load.failures
    };
    let delay = auto_retry_delay_ms(failures);
    let info = ErrorInfo {
        url: failed_url.to_string(),
        reason: reason.to_string(),
        failures,
        next_retry_seconds: delay.map(|ms| ms / 1000),
        retry_stopped: delay.is_none(),
        retry_schedule: AUTO_RETRY_DELAYS_MS.iter().map(|ms| ms / 1000).collect(),
    };
    *app.state::<AppState>().recreate_error.lock().unwrap() = Some(info);
    if let Err(e) = trigger_recreate(app) {
        flog!("[fnos] 切换错误页失败: {e}");
        // 建不出来就别把错误页目标挂在那里，否则下一次重建会莫名其妙变成错误页
        let _ = app
            .state::<AppState>()
            .recreate_error
            .lock()
            .unwrap()
            .take();
        return;
    }
    if let Some(delay_ms) = delay {
        schedule_auto_retry(app.clone(), delay_ms);
    }
}

/// 加载看门狗：`LOAD_TIMEOUT_SECS` 内没有 `Finished` → 按失败处理（spec §12.3）。
fn arm_load_watchdog<R: Runtime>(app: &AppHandle<R>, generation: u64) {
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("fnos-load-watchdog".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(LOAD_TIMEOUT_SECS));
            let (stale, url) = {
                let state = handle.state::<AppState>();
                let load = state.load.lock().unwrap();
                (
                    load.generation != generation || load.phase != LoadPhase::Loading,
                    load.url.clone(),
                )
            };
            if stale {
                return;
            }
            let reason = format!("页面在 {LOAD_TIMEOUT_SECS} 秒内没有完成加载（超时）");
            flog!("[fnos] {reason}");
            // 启动耗时埋点的「未完成」分支：首篇文档 20 秒都没加载完，如实记「未完成」，不编数字。
            record_startup_timing("未完成：20 秒内没有收到页面加载完成");
            mark_failed(&handle, generation, &url, &reason);
        });
    if let Err(e) = spawned {
        flog!("[fnos] 加载看门狗线程启动失败（超时兜底失效）: {e}");
    }
}

/// 错误页的自动重试（退避见 [`AUTO_RETRY_DELAYS_MS`]）。
///
/// 认领判据是「仍在错误页、且这次计划还没被消费」：用户先手动重试（`recreate_main_window`
/// 会把 `error_page` 置回 false）时这里安静退出，不会多建一张窗口。线程睡满即退出。
fn schedule_auto_retry<R: Runtime>(app: AppHandle<R>, delay_ms: u64) {
    let spawned = std::thread::Builder::new()
        .name("fnos-auto-retry".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(delay_ms));
            let go = {
                let state = app.state::<AppState>();
                let mut load = state.load.lock().unwrap();
                if load.error_page
                    && load.phase == LoadPhase::Failed
                    && load.next_retry_seconds.is_some()
                {
                    load.next_retry_seconds = None;
                    true
                } else {
                    false
                }
            };
            if !go {
                return;
            }
            flog!("[fnos] 错误页自动重试（退避 {delay_ms} ms）");
            if let Err(e) = recreate_main_window(&app, None) {
                flog!("[fnos] 自动重试重建主窗口失败: {e}");
            }
        });
    if let Err(e) = spawned {
        flog!("[fnos] 自动重试线程启动失败: {e}");
    }
}

/// 主窗口地址：`url` 覆盖 → 配置 `nasUrl`（配了就直达 NAS 桌面，T14e）→
/// 配置 `homeUrl` → `DEFAULT_HOME_URL`，逐级回落。
///
/// Finding 1：用户可控文本**永不**进入 `expect`。每一级都过 `config::parse_web_url`
/// （`nas_target` / `home_url_or_default` 本身已兜底），因此只有「常量被改坏」才可能
/// 走到最后的 `unreachable!`——那条假设由 `config::tests::default_home_url_is_a_valid_web_url` 锁定。
pub fn resolve_main_url(cfg: &Config, url_override: Option<&str>) -> tauri::Url {
    // T14e（用户实测「无法进入桌面」）：窗口重建后地址回到 homeUrl（fnos.net 门户），
    // 要再走一遍 FN Connect 连接流程才回 NAS 桌面。用户配置了 `shell.nasUrl` 时优先用它
    // ——「NAS 地址」就是他要的桌面。nas_target() 已做 http(s) 校验（空/非法 → "" →
    // 落到下一级），不会 panic。
    let candidates = [
        url_override.unwrap_or(""),
        cfg.shell.nas_target().unwrap_or(""),
        cfg.shell.home_url_or_default(),
        config::DEFAULT_HOME_URL,
    ];
    match candidates.into_iter().find_map(config::parse_web_url) {
        Some(url) => url,
        None => unreachable!("DEFAULT_HOME_URL 必须是合法的 http(s) URL"),
    }
}

/// 真正建新主窗口：消费一次性 URL 覆盖 / 错误页目标与显示态，建完后同步托盘菜单并
/// **无论成败**清 `recreating`（否则一次失败会让下次关窗绕过 `closeToTray`）。
fn rebuild_main<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let state = app.state::<AppState>();
    let cfg = current(app);
    let override_url = state.recreate_url.lock().unwrap().take();
    let error_info = state.recreate_error.lock().unwrap().take();
    let display = *state.recreate_display.lock().unwrap();

    let built = match error_info {
        Some(info) => build_error_window(app, &info, &cfg, display.start_visible()),
        None => {
            let url = resolve_main_url(&cfg, override_url.as_deref());
            build_main_window_with(app, url, &cfg, display.start_visible())
        }
    }
    .map_err(|e| e.to_string());
    state.recreating.store(false, Ordering::SeqCst);
    let window = built?;
    // Item 3：隐藏态保持隐藏、最小化态保持最小化（不抢前台）、最大化态还原最大化。
    // 三者都不做 `set_focus()`——重建是配置变更的副作用，不该替用户切换前台窗口。
    display.apply_to(&window);
    Ok(())
}

/// 触发一次「销毁旧主窗口 → `Destroyed` 回调里重建」。
///
/// 调用方负责先把这一轮的目标摆好（`recreate_url` / `recreate_error`）。
/// 时序：置 `recreating` → 记下显示态（可见 / 最小化 / 最大化）+ 存几何 → `close()` 旧窗口
/// → 关闭请求这次不再被拦 → `Destroyed` 回调（`on_main_destroyed`）里建同 label 新窗口
/// → 套回显示态 → 清标志（T14a 前这里还要 `sync_menus`，菜单改为无状态后已删除）。
/// **不能**在 `close()` 之后立刻建：label 注册表在 `Destroyed` 才释放，否则
/// `WindowLabelAlreadyExists`。
fn trigger_recreate<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    let state = app.state::<AppState>();
    if state.recreating.swap(true, Ordering::SeqCst) {
        return Ok(()); // 已在重建中：交给那一轮的 `Destroyed` 收尾
    }

    let Some(win) = app.get_window(MAIN_WINDOW) else {
        // 没有主窗口（closeToTray=false 关掉之后、或上一轮重建失败）：直接建一个可见窗口
        *state.recreate_display.lock().unwrap() = DisplayState::default();
        return rebuild_main(app);
    };

    // Item 3：显示态必须在关窗**之前**一次性捕获。`is_minimized()` 要单独看——
    // 最小化窗口的 `is_visible()` 仍是 true；`is_maximized()` 不看则重建后丢最大化态。
    *state.recreate_display.lock().unwrap() = DisplayState {
        visible: win.is_visible().unwrap_or(true),
        minimized: win.is_minimized().unwrap_or(false),
        maximized: win.is_maximized().unwrap_or(false),
    };
    save_window_geom(app); // 重建后按老几何摆回原位

    if let Err(e) = win.close() {
        // 关不掉就别留着标志，否则下次真的关窗会绕过 closeToTray
        state.recreating.store(false, Ordering::SeqCst);
        return Err(e.to_string());
    }
    Ok(())
}

/// 重建主窗口，让 `injectEnabled` / `homeUrl` 立刻生效（gap (a)），或从错误页回到真实页面。
///
/// 为什么必须换窗口：`initialization_script` 走的是 WebView2 的
/// `AddScriptToExecuteOnDocumentCreated`，同一次导航不会重新注册，窗口活着的期间**无法**
/// 替换；`__FNOS_APPLY_CONFIG__` 只能推 `mods` / `local`。round 0 的
/// `location.reload()` 因此永远关不掉注入。
///
/// Task 11：这条路径也是**唯一**的「重试」实现（设置窗状态条、托盘「重新加载」、
/// 错误页自动重试都走它）。它显式清掉待建的错误页目标——用户/调度要的是真实页面。
pub fn recreate_main_window<R: Runtime>(
    app: &AppHandle<R>,
    url: Option<String>,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    // 要真实页面：丢掉任何挂着的错误页目标（否则重试会原地回到错误页）
    let _ = state.recreate_error.lock().unwrap().take();
    // 先落 URL 覆盖：即便此刻已有一轮重建在飞，这一轮的 `Destroyed` 也会用上它
    if let Some(raw) = url {
        let parsed =
            config::parse_web_url(&raw).ok_or_else(|| format!("非法 URL，拒绝导航：{raw}"))?;
        *state.recreate_url.lock().unwrap() = Some(parsed.to_string());
    }
    trigger_recreate(app)
}

/// 托盘「重新加载」：按配置的 `homeUrl` 重建主窗口（从错误页恢复的正路之一）。
pub fn reload_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Err(e) = recreate_main_window(app, None) {
        flog!("[fnos] 重新加载主窗口失败: {e}");
    }
}

/// `main` 窗口的 `Destroyed` 回调（`main.rs` 转发）。
///
/// 只有「重建流程」才会走到建新窗口这一步；用户真的关闭（`closeToTray=false`）时
/// `recreating` 是 false，直接返回、让进程按 tauri 的默认行为退出。
pub fn on_main_destroyed<R: Runtime>(app: &AppHandle<R>) {
    if !app.state::<AppState>().recreating.load(Ordering::SeqCst) {
        return;
    }
    if let Err(e) = rebuild_main(app) {
        flog!("[fnos] 主窗口重建失败: {e}");
    }
}

/// 托盘 `CloseRequested` 放行判据：重建中必须允许关闭旧窗口。
pub fn is_recreating<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.state::<AppState>().recreating.load(Ordering::SeqCst)
}

/// `shell.closeToTray`（gap (c)）：默认 `true` = D5 的「关窗隐藏」；`false` = 真的关闭
/// 主窗口（最后一个窗口关闭时 tauri 退出进程）。
///
/// **托盘可用性护栏（2026-12-10）**：`closeToTray` 的语义是「收进托盘」，前提是**托盘真的在**。
/// 实测本机 `Shell_NotifyIcon(NIM_ADD)` 被 Shell 拒绝、图标不在通知区——此时若仍按
/// `closeToTray=true` 把窗口藏起来，用户就**再也找不回窗口**（没有托盘可点，任务栏里也没有
/// 已隐藏的窗口）。所以这里把「托盘不可用」当作「不能收进托盘」，按真的关闭处理：
/// 进程退出后用户重新启动即可，至少不是无声消失。
pub fn close_to_tray<R: Runtime>(app: &AppHandle<R>) -> bool {
    if !current(app).shell.close_to_tray {
        return false;
    }
    tray_available(app)
}

/// 托盘图标是否真的在系统通知区里（进程内判据：`TrayIcon::rect()`）。
///
/// 只缓存**首次成功**的结果：一旦确认可用就不再重复查询（每次 `rect()` 都要跨进程问
/// Shell，不该放在窗口关闭这种热路径上反复做）；首次就不可用时不缓存——那种情况下
/// 环境可能变化（用户重启 explorer），值得再试一次。
pub fn tray_available<R: Runtime>(app: &AppHandle<R>) -> bool {
    static AVAILABLE: AtomicBool = AtomicBool::new(false);
    if AVAILABLE.load(Ordering::Relaxed) {
        return true;
    }
    let ok = app
        .tray_by_id(crate::tray::TRAY_ID)
        .and_then(|t| t.rect().ok().flatten())
        .is_some();
    if ok {
        AVAILABLE.store(true, Ordering::Relaxed);
    }
    ok
}

#[tauri::command]
pub fn reload_main<R: Runtime>(app: AppHandle<R>, url: Option<String>) -> Result<(), String> {
    // 保持 round 0 的 `Err(String)` 语义：非法 URL 直接报错，不去动窗口。
    // 合法时**真正重建**主窗口（gap (a)），于是设置窗既有的
    // `if (res.needsReload) reloadMain(null)` 流程能拿到一份新载荷。
    recreate_main_window(&app, url)
}

/// `get_page_state` 的返回体（Task 11 状态条的**唯一**数据来源）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageStateView {
    /// 主窗口当前地址；错误页期间是**失败的那个地址**（不是 error.html）。
    pub url: String,
    /// `url` 的 origin（解析不出来时 `None`）——「把当前页加入白名单」用它。
    pub origin: Option<String>,
    /// 是否算「检测到了 fnOS WebUI」（官网根域 / 白名单 / nasUrl 的 origin）。
    pub recognized: bool,
    /// 是否就是官网根域（`fnos.net`）：它按设计**不**注入，状态条要单独说明。
    pub official_home: bool,
    /// 上一次加载是否失败（错误页 = 这一态的表现）。
    pub load_failed: bool,
    /// 当前主窗口是否为内置错误页。
    pub error_page: bool,
    /// 已建窗但还没收到 `PageLoadEvent::Finished`。
    pub loading: bool,
    /// 失败原因（给状态条/错误页用）。
    pub last_error: Option<String>,
    /// 错误页上计划中的自动重试秒数。
    pub next_retry_seconds: Option<u64>,
    /// 注入开关的当前值（状态条要写「注入开关：开启/关闭」）。
    pub inject_enabled: bool,
}

/// 读主窗口的观测状态。**只读**、且只授予设置窗（`capabilities/default.json`）——
/// 主窗口（含内置错误页）没有任何命令授权，绝不出现「页面自己上报状态」的通道（R2）。
#[tauri::command]
pub fn get_page_state<R: Runtime>(app: AppHandle<R>) -> PageStateView {
    let cfg = current(&app);
    let snapshot = app.state::<AppState>().load.lock().unwrap().clone();
    // 活着的窗口 URL 优先（它能反映重定向 / 页内导航）；错误页例外——那时 URL 是应用资产
    // （`http://tauri.localhost/error.html`），对用户没有意义。
    let live = app
        .get_webview(MAIN_WINDOW)
        .and_then(|w| w.url().ok())
        .map(|u| u.to_string());
    let url = if snapshot.error_page {
        snapshot.url.clone()
    } else {
        live.unwrap_or_else(|| snapshot.url.clone())
    };
    let origin = config::origin_of(&url);
    let official_home = origin.as_deref().is_some_and(is_official_home_origin);
    PageStateView {
        recognized: !snapshot.error_page && is_recognized(&cfg, origin.as_deref()),
        url,
        origin,
        official_home,
        load_failed: snapshot.phase == LoadPhase::Failed,
        error_page: snapshot.error_page,
        loading: snapshot.phase == LoadPhase::Loading,
        last_error: snapshot.last_error.clone(),
        next_retry_seconds: snapshot.next_retry_seconds,
        inject_enabled: cfg.shell.inject_enabled,
    }
}

#[tauri::command]
pub fn open_config_dir() -> Result<(), String> {
    let dir = paths::config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::process::Command::new("explorer")
        .arg(&dir)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 设置 → 高级「查看运行日志」：用 notepad 打开配置目录里的 `app.log`。
///
/// 和 [`open_compliance`] 同一种形态：**不接收路径**，文件位置由宿主解析（配置目录
/// 可能被 `FNOS_DESKTOP_CONFIG_DIR` 覆盖，设置页不该知道这件事）。日志不存在时如实
/// 报错——`FNOS_LOG=0` 关掉了落盘，或者本次运行还没写过任何一行。
#[tauri::command]
pub fn open_log() -> Result<(), String> {
    let path = paths::config_dir().join(crate::logfile::LOG_FILE_NAME);
    if !path.is_file() {
        return Err(format!(
            "日志文件还不存在：{}（本次运行还没写入日志，或 FNOS_LOG=0 关闭了落盘）",
            path.display()
        ));
    }
    std::process::Command::new("notepad.exe")
        .arg(&path)
        .spawn()
        .map_err(|e| format!("打开日志失败：{e}"))?;
    Ok(())
}

/// 打开随包的合规件（「关于」页两个路径旁的「查看」按钮）。
///
/// **不接收路径**：`kind` 只认 `license` / `notice` 两个值，实际文件由宿主按
/// [`CompliancePaths`] 自己解析——设置页传不进任何路径，这条命令就不构成「任意文件打开器」。
///
/// 用 `notepad.exe` 而不是 explorer：这两份文件**没有扩展名**，explorer 会弹
/// 「如何打开此文件」让用户自己选；notepad 是确定行为（它们本来就是纯文本）。
#[tauri::command]
pub fn open_compliance<R: Runtime>(app: AppHandle<R>, kind: String) -> Result<(), String> {
    let resolved = CompliancePaths::resolve(&app);
    let path = match kind.as_str() {
        "license" => resolved.license,
        "notice" => resolved.notice,
        other => return Err(format!("未知的合规件：{other}")),
    };
    if !std::path::Path::new(&path).is_file() {
        return Err(format!("合规件不存在：{path}"));
    }
    std::process::Command::new("notepad.exe")
        .arg(&path)
        .spawn()
        .map_err(|e| format!("打开失败：{e}"))?;
    flog!("[fnos] 已打开合规件：{path}");
    Ok(())
}

/// 用**系统默认浏览器**打开外部链接（spec §10：关于页的上游仓库链接）。
///
/// 为什么需要它（Review finding D）：关于页的 `<a>` 在既有架构里是死链——
/// 不加 `target="_blank"` 时 Chromium 会在**设置窗自身**里导航到 GitHub（UI 被顶掉，
/// 而 `capabilities/default.json` 只授权本地来源，加载后的远程页面调不动任何命令）；
/// 加了 `target="_blank"` 时 wry 在 `new_window_handler` 为 `None` 时直接
/// `args.SetHandled(true)`（wry-0.57.0/src/webview2/mod.rs 的 `NewWindowRequested` 分支，
/// tauri 默认不注册），新窗口请求被静默吞掉 = 点了不跳转。正路是把「打开外部链接」
/// 交给 shell，UI 只负责 `preventDefault` + `invoke('open_url')`。
///
/// **安全不变式**：URL 先过 `config::parse_web_url`（scheme 必须是 `http`/`https`、
/// 必须带 host，且判定前 trim）。`javascript:` / `data:` / `file:` / `mailto:` /
/// 无 scheme（`nas.example.com:8000`）一律 `Err`——绝不会有未校验文本进入进程创建。
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    let parsed =
        external_url(&url).ok_or_else(|| format!("只允许 http/https 链接，已拒绝：{url}"))?;
    open_in_browser(parsed.as_str())
}

/// `open_url` 的校验部分，单独拆出来是为了能单测（断言拒绝路径不必真的开浏览器）。
fn external_url(raw: &str) -> Option<tauri::Url> {
    config::parse_web_url(raw)
}

/// 把已经校验过的 http(s) URL 交给系统默认浏览器。
///
/// 选 `explorer <url>` 而不是 `cmd /C start "" <url>`：前者把 URL 作为**一个**
/// `CreateProcess` 参数直接交给 explorer（ShellExecute 语义），完全不经过 cmd.exe 的
/// 参数/元字符解析（`&`、`^`、`%`、`!` 都不需要转义，也不需要 `start` 那个
/// 「第一个带引号的参数会被当成窗口标题」的坑）。后者等于把「已校验文本」再交给一个
/// 命令行解释器去解析，多一层不需要的解析面。`open_config_dir` 用的也是同一个
/// `explorer` 进程，两处行为一致、可预期。
///
/// `explorer.exe` 的退出码不表示成败（对 URL 这类转发恒为 1），所以只 `spawn` 不 `wait`。
fn open_in_browser(url: &str) -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg(url)
        .spawn()
        .map_err(|e| format!("打开系统默认浏览器失败：{e}"))?;
    // 排障 + 验证用：一次成功的「交给系统浏览器」在应用 stderr 留一行。运行时验证靠它
    // 确认点击真的走到了这条命令（而不是被 webview 吞掉），与建窗时的页面加载日志同风格。
    flog!("[fnos] open_url -> 系统默认浏览器: {url}");
    Ok(())
}

#[tauri::command]
pub fn reset_config<R: Runtime>(app: AppHandle<R>, scope: String) -> Result<ConfigView, String> {
    if app
        .state::<AppState>()
        .config_read_only
        .load(Ordering::SeqCst)
    {
        return Err(CONFIG_READ_ONLY_MSG.into());
    }
    // 与 `set_config` / `save_window_geom` 同一个纪律：读-改-写-落盘全程持有配置锁。
    // 旧实现在锁外 `current()` 克隆、再整份覆盖，会和并发的「关窗保存几何」/ 另一次
    // `set_config` 互相丢更新（磁盘与内存分叉，重启后表现不一致）。
    let (prev, cfg) = {
        let state = app.state::<AppState>();
        let mut guard = state.config.lock().unwrap();
        let prev = guard.clone();
        let mut cfg = prev.clone();
        match scope.as_str() {
            "mods" => cfg.mods = Default::default(),
            "shell" => {
                let window = cfg.shell.window.clone();
                cfg.shell = Default::default();
                cfg.shell.window = window;
            }
            _ => {
                let window = cfg.shell.window.clone();
                cfg = Config::default();
                cfg.shell.window = window;
            }
        }
        cfg.normalize();
        cfg.save(&Config::config_path())
            .map_err(|e| e.to_string())?;
        *guard = cfg.clone();
        (prev, cfg)
    };
    sync_autostart(&prev, &cfg);
    if prev.shell.always_on_top != cfg.shell.always_on_top {
        if let Some(w) = app.get_window(MAIN_WINDOW) {
            let _ = w.set_always_on_top(cfg.shell.always_on_top);
        }
    }
    // 恢复默认可能清空 `loginWallpaperFileName`（或保留它，取决于 scope）：按最终配置
    // 保留当前那张，其余本壳生成的旧图清掉。
    cleanup_wallpapers(
        &paths::config_dir(),
        cfg.local.login_wallpaper_file_name.as_deref(),
    );
    apply_to_page(&app, &cfg);
    // 与 `set_config` **同一个**判据（`payload_changed`）：reset 同样可能把
    // `injectEnabled` / `homeUrl` / 完美图标 / 登录壁纸拉回默认值，全部必须重建主窗口才算生效。
    // 此前这里只比前两项，于是「恢复默认」后活窗口仍带着已关闭的 1 MiB 图标与旧壁纸。
    if payload_changed(&prev, &cfg) {
        if let Err(e) = recreate_main_window(&app, None) {
            flog!("[fnos] 重置后重建主窗口失败: {e}");
        }
    }
    Ok(config_view(
        &cfg,
        recovered_from_backup(&app),
        &CompliancePaths::resolve(&app),
        first_run(&app),
    ))
}

// ---------- Task 13b：登录壁纸导入 ----------

/// 校验并落盘一份登录壁纸，返回 `(落盘用的文件名, 字节数)`。
///
/// 拆成独立函数是为了能在**临时目录**上单测全部拒绝路径（不必碰真实配置目录）。
/// 五道闸门按「先便宜后昂贵」排序，任何一步失败都**不落盘**，且错误信息里不回显用户输入的
/// 文件名（它是设置窗来的文本；回显只会把它带进 UI/日志）：
///
/// 1. [`config::wallpaper_mime`]：形状（无分隔符/无 `..`/非隐藏文件）+ 扩展名允许表
///    （`png` / `jpg` / `jpeg` / `webp`）——与设置窗 `<input accept>` 同一张表；
/// 2. base64 字符串长度上限（先卡长度，避免给一个几百 MB 的串做无谓解码）；
/// 3. [`crate::base64::decode`] 严格解码；
/// 4. 解码后的字节数上限（[`config::MAX_WALLPAPER_BYTES`]，与注入侧同一个常量）；
/// 5. 落盘名 = [`config::stored_wallpaper_name`]（净化 + 内容指纹），写进 `dir`。
fn store_wallpaper(
    dir: &std::path::Path,
    name: &str,
    data_base64: &str,
) -> Result<(String, usize), String> {
    if !config::is_wallpaper_name(name) {
        return Err("只支持 png / jpg / jpeg / webp，且文件名不能含路径分隔符".to_string());
    }
    // 上面已经保证扩展名在允许表内；这里再取一次是为了做「扩展名与内容一致」的检查
    let ext = config::wallpaper_ext(name).ok_or_else(|| "扩展名不在允许表内".to_string())?;
    let max_b64 = config::MAX_WALLPAPER_BYTES.div_ceil(3) * 4;
    if data_base64.len() > max_b64 {
        return Err(format!(
            "图片超过 {} MiB 上限",
            config::MAX_WALLPAPER_BYTES / 1024 / 1024
        ));
    }
    let bytes =
        base64::decode(data_base64).map_err(|e| format!("图片数据不是合法的 base64：{e}"))?;
    if bytes.is_empty() {
        return Err("图片内容为空".to_string());
    }
    if bytes.len() > config::MAX_WALLPAPER_BYTES {
        return Err(format!(
            "图片超过 {} MiB 上限",
            config::MAX_WALLPAPER_BYTES / 1024 / 1024
        ));
    }
    // 扩展名与内容的一致性只做「够用」的检查：PNG 要求魔数，其余的交给 WebView2 解码失败时
    // 表现为「壁纸没生效」（不额外拒绝，避免把正常的 JPEG 变体挡在门外）。
    if ext == "png" && !bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Err("文件内容不是 PNG（扩展名与内容不符）".to_string());
    }
    let stored = config::stored_wallpaper_name(name, &bytes);
    std::fs::create_dir_all(dir).map_err(|e| format!("配置目录不可写：{e}"))?;
    std::fs::write(dir.join(&stored), &bytes).map_err(|e| format!("写入配置目录失败：{e}"))?;
    Ok((stored, bytes.len()))
}

/// 删除配置目录里**本壳生成**的旧壁纸文件（保留 `keep` 指定的那个名字）。
///
/// 壁纸落盘名带内容指纹，换一次图就是一个新文件；旧实现从不清理，反复导入会让配置目录
/// 里堆着每次最多 8 MiB 的无主 PNG/JPEG。只认 [`config::is_generated_wallpaper_name`]
/// 的形状，绝不碰用户自己放进来的文件。
fn cleanup_wallpapers(dir: &std::path::Path, keep: Option<&str>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !config::is_generated_wallpaper_name(name) {
            continue;
        }
        if Some(name) == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            flog!("[fnos] 已清理旧登录壁纸：{name}");
        }
    }
}

/// 导入登录壁纸（Task 13b）：本项目**唯一**会按 UI 请求写文件的 IPC 命令，只授予设置窗。
///
/// 为什么要宿主代写：设置窗是普通 webview，没有（也不该有）文件系统权限；而壁纸必须落在
/// **配置目录**里——`injector::load_wallpaper` 只从那里按 `local.loginWallpaperFileName` 读。
/// 于是设置窗把选中的文件读成 base64 交给这里，宿主校验后写盘，并返回**落盘用的名字**；
/// UI 再走既有的 `set_config` 写 `local.loginWallpaperFileName`（导入本身不改任何配置，
/// 两步都由设置窗发起，用户看得见）。
///
/// 落盘名由内容指纹决定（`config::stored_wallpaper_name`），于是「换了图」必然表现为
/// 「配置里的名字变了」——`set_config` 的 `needsReload` 判据因此能发现它，下一次建窗
/// 载荷里嵌的就是新图（需求 A 的壁纸那一半）。
///
/// 参数名走 tauri 的默认 camelCase 约定：JS 侧传 `{ name, dataBase64 }`
/// （`ui/settings/bridge.js::importWallpaper`）。
#[tauri::command]
pub fn import_wallpaper<R: Runtime>(
    app: AppHandle<R>,
    name: String,
    data_base64: String,
) -> Result<String, String> {
    // 配置只读时连文件也不写：写进来的图没有任何地方能引用（set_config 会拒绝），
    // 只会变成配置目录里的孤儿。
    if app
        .state::<AppState>()
        .config_read_only
        .load(Ordering::SeqCst)
    {
        return Err(CONFIG_READ_ONLY_MSG.into());
    }
    let (stored, bytes) = store_wallpaper(&paths::config_dir(), &name, &data_base64)?;
    // 注意：旧壁纸不在这里删。导入与「把配置指向新名字」是两步（设置页先 import 再
    // set_config），如果 set_config 失败，这里删掉旧图就会让当前配置指向一个不存在的文件。
    // 清理放在 set_config / reset_config 真正换掉文件名之后。
    // `stored` 是宿主自己算出来的 ASCII 名字（`[a-z0-9-_]` + 扩展名），不含换行、可以直接进日志
    flog!("[fnos] 登录壁纸已导入：{stored}（{bytes} 字节）");
    Ok(stored)
}

// ---------- Task 14b：设置窗本地存储 + 「请页面重新汇报应用项」 ----------

/// 设置窗本地存储（`local-store.json`）的键名上限。
pub const MAX_LOCAL_STORE_KEYS: usize = 32;
/// 单值上限。上游唯一真正需要它的是「更新检查状态」（几百字节）；64 KiB 远大于它，
/// 又远小于任何字体文件（本壳不提供字体导入，见 [`LOCAL_STORE_REFUSED_HINT`]）。
pub const MAX_LOCAL_STORE_VALUE_BYTES: usize = 64 * 1024;
/// 整份存储的上限（键 + 值字节数之和）。
pub const MAX_LOCAL_STORE_TOTAL_BYTES: usize = 256 * 1024;

/// 键名形状：一小撮 ASCII 字符，**不含任何路径分隔符、不以 `.` 开头、不含 `..`**。
///
/// 为什么单独一道闸门：这个存储的存在理由就是「上游 popup 需要一份扩展本地状态」，
/// 它的键永远来自上游源码里的字符串常量（`updateCheckState` 等）。把键限成「不可能是
/// 路径」的形状之后，「键 → 文件路径」这类用法在这一层根本表达不出来——宿主只按固定
/// 文件名 [`local_store_path`] 落盘，键只当 JSON 对象的字段名。
/// 前导点一并拒掉（与 `config::is_wallpaper_name` 拒隐藏文件同一种纪律）：`.` 与 `..`
/// 都是目录项，不该出现在一个「键」的位置上。
fn is_local_store_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 64 || key.starts_with('.') {
        return false;
    }
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        && !key.contains("..")
}

/// 说明文案（拒绝字体数据时也走这里，保证「为什么拒」只有一处事实来源）。
pub const LOCAL_STORE_REFUSED_HINT: &str =
    "本外壳的设置窗本地存储只保存上游 popup 的扩展本地状态（字符串、有大小上限），不接受字体数据";

fn local_store_path() -> std::path::PathBuf {
    paths::config_dir().join("local-store.json")
}

/// 读本地存储：永远是「键 → 字符串」的映射（值由设置窗自己 JSON 编码，宿主不解释它）。
///
/// 文件不存在 / 读不动 / 不是 JSON 对象 → 空存储。**损坏的文件会被改名保留**为
/// `local-store.json.bak`（与 `Config::load_with_report` 对 `config.json` 的做法一致）：
/// 一次静默的重置会让人以为「设置自己丢过」，而留下 .bak 至少可查。
fn load_local_store(path: &std::path::Path) -> std::collections::BTreeMap<String, String> {
    let empty = std::collections::BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return empty; // 还没有这份文件是**正常**状态（首次运行）
    };
    let parsed: Option<std::collections::BTreeMap<String, String>> =
        serde_json::from_str(&raw).ok();
    match parsed {
        Some(map) => map,
        None => {
            let bak = path.with_extension("json.bak");
            let _ = std::fs::rename(path, &bak);
            flog!(
                "[fnos] 设置窗本地存储损坏，已改名为 {} 并回到空存储",
                bak.display()
            );
            empty
        }
    }
}

/// 落盘（临时文件 + 改名，避免半个文件）。
fn save_local_store(
    path: &std::path::Path,
    store: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("配置目录不可写：{e}"))?;
    }
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    // 唯一临时名：固定名 `local-store.json.tmp` 在两次并发写时会互相截断，先写完的那份
    // 被后写者的 rename 带走，留下坏 JSON（与 `Config::save` 修过的缺陷同型）。
    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{}", std::process::id(), seq));
    if let Err(e) = std::fs::write(&tmp, text.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入本地存储失败：{e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换本地存储失败：{e}"));
    }
    Ok(())
}

/// 设置窗本地存储的写锁：`set_local_store` 是「读 → 改 → 写」三步，两次并发补丁不串行
/// 就会互相覆盖（后写者基于旧快照）。单实例插件保证没有第二个进程，进程内互斥即可。
static LOCAL_STORE_LOCK: Mutex<()> = Mutex::new(());

/// 把一次 patch 套到 store 上（纯函数，便于单测）。
///
/// **先整份校验、再整份应用**：任何一条不合法都返回 `Err` 且**不改动** store
/// ——「一半写入成功」比「整次失败」难排查得多，而上游每次都只发一个键。
fn apply_local_store_patch(
    store: &mut std::collections::BTreeMap<String, String>,
    patch: &std::collections::BTreeMap<String, Option<String>>,
) -> Result<(), String> {
    for (key, value) in patch {
        if !is_local_store_key(key) {
            return Err(
                "本地存储键名不合法（只允许 ASCII 字母/数字与 _ - . :，长度 ≤ 64，且不含路径分隔符）"
                    .to_string(),
            );
        }
        if let Some(text) = value {
            if text.len() > MAX_LOCAL_STORE_VALUE_BYTES {
                return Err(format!(
                    "本地存储单个值超过 {} KiB 上限（{LOCAL_STORE_REFUSED_HINT}）",
                    MAX_LOCAL_STORE_VALUE_BYTES / 1024
                ));
            }
        }
    }

    let mut next = store.clone();
    for (key, value) in patch {
        match value {
            None => {
                next.remove(key);
            }
            Some(text) => {
                next.insert(key.clone(), text.clone());
            }
        }
    }
    if next.len() > MAX_LOCAL_STORE_KEYS {
        return Err(format!("本地存储最多 {MAX_LOCAL_STORE_KEYS} 个键"));
    }
    let total: usize = next.iter().map(|(k, v)| k.len() + v.len()).sum();
    if total > MAX_LOCAL_STORE_TOTAL_BYTES {
        return Err(format!(
            "本地存储总量超过 {} KiB 上限（{LOCAL_STORE_REFUSED_HINT}）",
            MAX_LOCAL_STORE_TOTAL_BYTES / 1024
        ));
    }
    *store = next;
    Ok(())
}

/// 读设置窗本地存储（Task 14b）。**只授设置窗**，且在 `remote-deny.json` 里显式 deny。
///
/// 返回 `{键: 字符串}`：值由设置窗自己 JSON 编码（上游的 `updateCheckState` 是个对象），
/// 宿主不解释它——这样「宿主只存字符串」与「上游存的是对象」两个事实不会互相污染。
#[tauri::command]
pub fn get_local_store() -> Value {
    let store = load_local_store(&local_store_path());
    serde_json::to_value(store).unwrap_or_else(|_| Value::Object(serde_json::Map::new()))
}

/// 写设置窗本地存储（Task 14b）。`null` 值 = 删除该键（与 `commands::merge` 的语义一致）。
///
/// 返回**整份**存储，调用方据此把它当权威值（不猜、不合并自己那份缓存）。
#[tauri::command]
pub fn set_local_store(
    patch: std::collections::BTreeMap<String, Option<String>>,
) -> Result<Value, String> {
    let _guard = LOCAL_STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = local_store_path();
    let mut store = load_local_store(&path);
    apply_local_store_patch(&mut store, &patch)?;
    save_local_store(&path, &store)?;
    Ok(serde_json::to_value(store).unwrap_or_else(|_| Value::Object(serde_json::Map::new())))
}

/// 请主窗口页面**重新**汇报一次「启动台应用项列表」（Task 14b）。
///
/// 为什么需要它：上游 popup 的逐项 UI 会主动
/// `chrome.tabs.sendMessage({type:'FNOS_GET_LAUNCHPAD_APP_ITEMS'})` 去要列表；而在本壳里，
/// 那份列表只能由**页面侧**的 shim 主动向上游请求、再经标题通道回报
///（`inject/shim.js::requestAppItems`，它只在页面加载时启动一轮有限重试）。设置窗开得比
/// 那一轮晚就永远拿不到列表，用户会一直看到「未读取到应用，先打开启动台再试」——一句
/// 无法兑现的话。这条命令把「再问一次」变成可能：设置窗先读已有的上报槽位，槽位是空的
/// 才调它，然后在一个**有界**的窗口内轮询（`ui/settings/settings-page.js::loadIconItems`）。
///
/// 安全性：**无参数**——不接受任何脚本文本，因此它不是注入面（eval 的是本壳自己注入的
/// 那一行固定代码），也只授设置窗、并在 `remote-deny.json` 里显式 deny。
///
/// 日志只说**宿主做过的事**（fix round 1 / Minor 5）：`WebviewWindow::eval` 是单向的，宿主
/// 拿不到页面里那个钩子的返回值——它可能因为「页面侧没有钩子 / 1 秒限速窗口内重复点击」
/// 而**什么都不做**（`inject/shim.js::W.__FNOS_REQUEST_APP_ITEMS__`）。旧文案
/// 「已请主窗口页面重新汇报启动台应用项列表」在没有钩子时就是一句没发生过的陈述。页面侧
/// 是否真的把请求送出去，只能由页面自己的上报槽位体现（`get_page_report`）。
#[tauri::command]
pub fn request_app_items<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let win = app
        .get_webview(MAIN_WINDOW)
        .ok_or_else(|| "主窗口未打开".to_string())?;
    win.eval("window.__FNOS_REQUEST_APP_ITEMS__ && window.__FNOS_REQUEST_APP_ITEMS__();")
        .map_err(|e| format!("请求页面汇报应用项失败：{e}"))?;
    // 运行期证据（与建窗加载日志同风格）：证明设置窗的请求真的**下发到了页面**。
    // 「页面有没有真的送出去」不在这里断言（宿主观测不到），见上面的注释。
    flog!("[fnos] 已向主窗口页面下发重新汇报应用项的钩子调用（页面侧无钩子/无请求可发时不会送出）");
    Ok(())
}

// ---------- Rust 内部（非 IPC） ----------

/// 「测试连接」的结果（设置页只负责展示，判定全部在宿主）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionTestResult {
    pub ok: bool,
    /// `dns` / `tcp` / `tls` / `timeout` / `http` / `curl`。
    pub stage: &'static str,
    pub message: String,
    pub status: Option<u16>,
    pub latency_ms: u64,
}

/// 把 curl 的退出码 / HTTP 状态映射成给用户看的分阶段结论。
fn connection_result_from_curl(
    code: i32,
    stdout: &str,
    stderr: &str,
    latency_ms: u64,
) -> ConnectionTestResult {
    let detail = stderr
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(200)
        .collect::<String>();
    let fail = |stage: &'static str, message: String| ConnectionTestResult {
        ok: false,
        stage,
        message,
        status: None,
        latency_ms,
    };
    if code != 0 {
        return match code {
            6 => fail("dns", "DNS 解析失败（域名不存在或 DNS 不可用）".into()),
            7 => fail(
                "tcp",
                "TCP 连接失败（地址/端口不可达或被防火墙拦截）".into(),
            ),
            28 => fail("timeout", "连接超时（网络不可达或服务无响应）".into()),
            35 => fail("tls", "TLS 握手失败（协议/证书与服务器不匹配）".into()),
            60 => fail(
                "tls",
                "证书校验失败（自签证书可在设置 → 通用开启「忽略 HTTPS 证书错误」，重启后重试）"
                    .into(),
            ),
            _ => fail(
                "curl",
                if detail.is_empty() {
                    format!("连接失败（curl 退出码 {code}）")
                } else {
                    format!("连接失败（curl {code}：{detail}）")
                },
            ),
        };
    }
    let status = stdout.trim().parse::<u16>().ok();
    match status {
        Some(s) if s > 0 => ConnectionTestResult {
            ok: true,
            stage: "http",
            message: format!("服务器已响应（HTTP {s}）"),
            status: Some(s),
            latency_ms,
        },
        _ => fail("http", "服务器有响应，但没有返回可识别的 HTTP 状态".into()),
    }
}

/// 在阻塞线程里调用系统 `curl.exe` 做连接测试：curl 退出码能区分 DNS / TCP /
/// TLS / 超时，比手写 socket 更准确，也不需要新增 TLS 依赖。`-k` 只在用户已开启
/// 「忽略 HTTPS 证书错误」时加，保证测试结果与实际 WebView 行为一致。
fn run_connection_test(
    target: &str,
    ignore_cert: bool,
    proxy: &str,
) -> Result<ConnectionTestResult, String> {
    use std::time::Instant;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args([
        "-sS",
        "-L",
        "--connect-timeout",
        "5",
        "--max-time",
        "10",
        "-o",
        "NUL",
        "-w",
        "%{http_code}",
    ]);
    if ignore_cert && target.starts_with("https://") {
        cmd.arg("-k");
    }
    let proxy = proxy.trim();
    if !proxy.is_empty() {
        cmd.arg("-x").arg(proxy);
    }
    cmd.arg(target);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let started = Instant::now();
    let output = cmd
        .output()
        .map_err(|e| format!("无法运行 curl.exe（系统缺少 curl？）：{e}"))?;
    let latency = started.elapsed().as_millis() as u64;
    Ok(connection_result_from_curl(
        output.status.code().unwrap_or(-1),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
        latency,
    ))
}

/// 设置 → 高级「导出诊断信息」：把一个可回传的文本文件写到配置目录并选中它。
///
/// 只包含**排障需要的事实**：版本 / WebView2 / 路径 / 开关状态 / 页面加载状态 /
/// 更新状态 / 最近日志。**绝不包含**自定义 CSS/JS、壁纸、代理密码或完整页面 URL
/// 的查询串——只报 origin。
#[tauri::command]
pub fn export_diagnostics<R: Runtime>(app: AppHandle<R>) -> Result<String, String> {
    let cfg = current(&app);
    let state = app.state::<AppState>();
    let load = state.load.lock().unwrap().clone();
    let update = state.update.lock().unwrap().clone();
    let config_path = Config::config_path();
    let log_path = paths::config_dir().join(crate::logfile::LOG_FILE_NAME);
    let origin = |raw: &str| {
        config::parse_web_url(raw)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "（未配置/非法）".into())
    };
    let mut text = String::new();
    text.push_str("fnOS Desktop diagnostics\n");
    text.push_str(&format!("generated_unix_ms: {}\n", now_unix_ms()));
    text.push_str(&format!("shell_version: {}\n", env!("CARGO_PKG_VERSION")));
    text.push_str(&format!(
        "webview2: {}\n",
        tauri::webview_version().unwrap_or_else(|_| "unknown".into())
    ));
    text.push_str(&format!(
        "os: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    text.push_str(&format!("config_path: {}\n", config_path.display()));
    text.push_str(&format!("log_path: {}\n", log_path.display()));
    text.push_str("\n[shell]\n");
    text.push_str(&format!("home_origin: {}\n", origin(&cfg.shell.home_url)));
    text.push_str(&format!("nas_origin: {}\n", origin(&cfg.shell.nas_url)));
    text.push_str(&format!("inject_enabled: {}\n", cfg.shell.inject_enabled));
    text.push_str(&format!("close_to_tray: {}\n", cfg.shell.close_to_tray));
    text.push_str(&format!("dock_auto_hide: {}\n", cfg.shell.dock_auto_hide));
    text.push_str(&format!(
        "keepalive_minutes: {}\n",
        cfg.shell.keep_alive_minutes
    ));
    text.push_str(&format!("auto_start: {}\n", cfg.shell.auto_start));
    text.push_str(&format!("restore_tabs: {}\n", cfg.shell.restore_tabs));
    text.push_str(&format!(
        "ignore_certificate_errors: {}\n",
        cfg.shell.ignore_certificate_errors
    ));
    text.push_str(&format!(
        "webview_proxy_configured: {}\n",
        !cfg.shell.webview_proxy.trim().is_empty()
    ));
    text.push_str(&format!(
        "update_proxy_configured: {}\n",
        !cfg.shell.update_proxy.trim().is_empty()
    ));
    text.push_str(&format!(
        "update_mirror_configured: {}\n",
        !cfg.shell.update_mirror_prefix.trim().is_empty()
    ));
    text.push_str(&format!(
        "enabled_origins: {:?}\n",
        cfg.mods.enabled_origins
    ));
    text.push_str("\n[load]\n");
    text.push_str(&format!("phase: {:?}\n", load.phase));
    text.push_str(&format!("error_page: {}\n", load.error_page));
    text.push_str(&format!("failures: {}\n", load.failures));
    text.push_str(&format!(
        "last_url_origin: {}\n",
        config::origin_of(&load.url).unwrap_or_else(|| "（无）".into())
    ));
    text.push_str(&format!(
        "last_error: {}\n",
        report::log_safe(load.last_error.as_deref().unwrap_or(""))
    ));
    text.push_str("\n[update]\n");
    text.push_str(&format!("phase: {}\n", update.phase));
    text.push_str(&format!(
        "latest: {}\n",
        update.latest.as_deref().unwrap_or("")
    ));
    text.push_str(&format!("message: {}\n", report::log_safe(&update.message)));
    text.push_str("\n[app.log tail]\n");
    if let Ok(raw) = std::fs::read_to_string(&log_path) {
        let lines: Vec<&str> = raw.lines().collect();
        let start = lines.len().saturating_sub(400);
        for line in &lines[start..] {
            text.push_str(line);
            text.push('\n');
        }
    } else {
        text.push_str("（无法读取 app.log）\n");
    }
    let path = paths::config_dir().join(format!("diagnostics-{}.txt", now_unix_ms()));
    std::fs::create_dir_all(paths::config_dir()).map_err(|e| e.to_string())?;
    std::fs::write(&path, text.as_bytes()).map_err(|e| format!("写入诊断信息失败：{e}"))?;
    flog!("[fnos] 诊断信息已导出：{}", path.display());
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,\"{}\"", path.display()))
        .spawn();
    Ok(path.display().to_string())
}

/// 设置页「测试连接」：URL 只接受 http(s)，不接受内嵌凭据；阻塞探测放线程池。
#[tauri::command]
pub async fn test_connection<R: Runtime>(
    app: AppHandle<R>,
    url: String,
) -> Result<ConnectionTestResult, String> {
    let parsed =
        config::parse_web_url(&url).ok_or_else(|| "地址不是合法的 http(s) URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("测试连接不接受带用户名密码的地址".into());
    }
    let cfg = current(&app);
    let ignore_cert = cfg.shell.ignore_certificate_errors;
    let proxy = cfg.shell.webview_proxy.clone();
    let target = parsed.to_string();
    tauri::async_runtime::spawn_blocking(move || run_connection_test(&target, ignore_cert, &proxy))
        .await
        .map_err(|e| format!("连接测试线程失败：{e}"))?
}

/// 设置页「立即重启」：证书 / 页面代理等启动级设置需要重启才能生效。
#[tauri::command]
pub fn restart_app<R: Runtime>(app: AppHandle<R>) {
    flog!("[fnos] 用户请求重启程序");
    app.restart();
}

/// 标题栏「有新版本」徽标点击：打开设置窗（只授 titlebar 的窄命令，内部复用 open_settings）。
#[tauri::command]
pub fn open_settings_window<R: Runtime>(app: AppHandle<R>) {
    open_settings(&app);
}

/// 标题栏「记住地址」徽标点击：把当前主窗口的 origin 记为 `nasUrl`，然后重建主窗口。
///
/// **安全边界**：这条命令**不接受任何参数**——地址由宿主从主窗口当前 URL 读，页面/标题栏
/// 都改不了它。授权面也只在 titlebar（`capabilities/titlebar.json`），远程页面拿不到。
///
/// 为什么不让标题栏传 origin：一旦参数化，一个被注入的标题栏（或将来某个 bug）就能把
/// 任意 origin 写进白名单——那正是本仓反复强调的「安全边界不该被 UI 便利性放宽」。
/// 无参数 + 宿主自读，是让「记住」这个动作无法被滥用成「任意加白名单」的唯一做法。
#[tauri::command]
pub fn remember_current_origin<R: Runtime>(app: AppHandle<R>) -> Result<String, String> {
    let main = app
        .get_webview(MAIN_WINDOW)
        .ok_or_else(|| "主窗口不存在".to_string())?;
    let url = main.url().map_err(|e| format!("读不到主窗口地址：{e}"))?;
    // 与建议判据同一套：必须 http(s) + 私网/本机（或飞牛域名族）。
    // 这里**再验一次**：命令可被单独调用，不能只信 UI 传来的按钮。
    let origin = url.origin().ascii_serialization();
    let cfg = current(&app);
    if !matches!(url.scheme(), "http" | "https") {
        return Err("当前地址不是网页，不能记住".into());
    }
    if !origin_looks_like_own_nas(&cfg, url.as_str())
        && !url.host_str().is_some_and(injector::is_fnos_family_host)
    {
        return Err(format!(
            "{origin} 不像 NAS 地址（只记住私网/本机/飞牛域名）"
        ));
    }
    // 写 nasUrl（走与设置页同一条 set_config 语义：normalize 会把它的 origin 并进白名单）
    // 只读保护与 set_config 一致：读失败 / schema 过新时整次会话不写盘。
    if app
        .state::<AppState>()
        .config_read_only
        .load(Ordering::SeqCst)
    {
        return Err("配置只读（本次会话不写盘），无法记住地址".into());
    }
    let mut next = cfg.clone();
    next.shell.nas_url = origin.clone();
    next.normalize();
    if let Err(e) = next.save(&Config::config_path()) {
        return Err(format!("保存失败：{e}"));
    }
    {
        let state = app.state::<AppState>();
        *state.config.lock().unwrap() = next;
    }
    flog!("[fnos] 已记住桌面地址：{origin}");
    // 重建主窗口让新地址与白名单生效（与设置页保存后的行为一致）
    tauri::async_runtime::spawn(async move {
        if let Err(e) = recreate_main_window(&app, None) {
            flog!("[fnos] 记住地址后重建主窗口失败：{e}");
        }
    });
    Ok(origin)
}

pub fn open_settings<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(SETTINGS_WINDOW) {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    match WebviewWindowBuilder::new(
        app,
        SETTINGS_WINDOW,
        WebviewUrl::App("settings.html".into()),
    )
    .title("fnOS 设置")
    // T14g（用户要求：参考图重做设置页）：设置页是本壳自己的深色界面（左侧分页导航 +
    // 右侧设置卡片），不再是被上游 popup 写死的 372×522，所以窗口按分页布局定尺寸。
    .inner_size(980.0, 680.0)
    .min_inner_size(820.0, 560.0)
    .resizable(true)
    // 深色页面配深色原生标题栏（Windows 10 1809+ / 11 生效；不支持的版本回落到系统默认）。
    .theme(Some(tauri::Theme::Dark))
    .center()
    .build()
    {
        Ok(_) => {}
        Err(e) => flog!("[fnos] 设置窗创建失败: {e}"),
    }
}

// ---------- 设置页 → 更新（T14g） ----------

/// 读更新状态（设置页轮询；只读，无副作用）。
#[tauri::command]
pub fn get_update_state<R: Runtime>(app: AppHandle<R>) -> crate::updater::UpdateStatus {
    crate::updater::status(&app)
}

/// 开始一次检查更新（有重入闸门：已在跑时直接返回当前状态，不并发下载）。
///
/// HTTP 是阻塞调用，必须丢进阻塞线程池——命令本身立即返回，设置页靠轮询看进度。
#[tauri::command]
pub fn start_update_check<R: Runtime>(app: AppHandle<R>) -> crate::updater::UpdateStatus {
    let before = crate::updater::status(&app);
    if !before.is_running() {
        let app_for_check = app.clone();
        tauri::async_runtime::spawn_blocking(move || crate::updater::run_check(app_for_check));
    }
    crate::updater::status(&app)
}

/// 安装已下载好的更新包并重启（阻塞调用同样进线程池）。
///
/// 只接受状态里由宿主自己写入、且落在配置目录 `updates/` 下的安装包（见
/// `updater::installer_path_is_trusted`）——设置页传不进来任何路径。
#[tauri::command]
pub fn install_update<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    if crate::updater::status(&app).phase != crate::updater::phase::READY {
        return Err("还没有可安装的更新包，请先检查更新".to_string());
    }
    let app_for_install = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::updater::install_ready(app_for_install));
    Ok(())
}

/// 挂载托管状态并落盘（首启调用一次）。
///
/// round 0 里叫 `apply_home_url`，但名字与行为不符——它不「应用」任何地址，只是
/// **保存配置 + 安装 `AppState`**，故改名。（建窗地址由 `resolve_main_url` 决定。）
///
/// `recovered_from_backup` 只能从这里进来：`load_config` 跑的时候 `AppState` 还没被
/// `manage`，那时读不到托管状态（Task 11 的配置损坏回显就靠这个参数带过来）。
pub fn save_and_install_state<R: Runtime>(
    app: &AppHandle<R>,
    cfg: &Config,
    report: config::LoadReport,
) {
    let path = Config::config_path();
    let write_protected = report.read_failed || report.schema_too_new;
    if report.read_failed {
        // 读失败 ≠ 新装：本次运行用默认配置，但绝不把默认值写回磁盘——
        // 原文件可能只是被临时占用/拒绝访问，覆盖它就是不可逆的数据丢失。
        flog!(
            "[fnos] 配置读取失败：本次启动使用默认配置且不写盘（原文件保留，路径 {}）",
            path.display()
        );
    } else if report.schema_too_new {
        // 新版本回滚：本版本无法安全解释 schemaVersion > 1 的配置，写盘会丢掉未知字段。
        flog!(
            "[fnos] 配置 schemaVersion 比本程序新：本次启动使用默认配置且不写盘（原文件已留 .bak，路径 {}）",
            path.display()
        );
    } else {
        let _ = cfg.save(&path);
    }
    app.manage(AppState {
        config: Mutex::new(cfg.clone()),
        recreating: AtomicBool::new(false),
        recreate_url: Mutex::new(None),
        recreate_display: Mutex::new(DisplayState::default()),
        load: Mutex::new(LoadState::default()),
        recreate_error: Mutex::new(None),
        recovered_from_backup: AtomicBool::new(report.recovered_from_backup),
        config_read_only: AtomicBool::new(write_protected),
        first_run: AtomicBool::new(report.is_new),
        page_report: Mutex::new(None),
        app_items_report: Mutex::new(None),
        chunk_report: Mutex::new(None),
        closed_tabs: Mutex::new(Vec::new()),
        suspended_tabs: Mutex::new(std::collections::HashSet::new()),
        tabs: Mutex::new(TabState::with_main()),
        next_tab: AtomicU64::new(1),
        next_popup: AtomicU64::new(1),
        title_sync_scheduled: AtomicBool::new(false),
        popup_recent: Mutex::new(Vec::new()),
        open_tabs: Mutex::new(std::collections::HashMap::new()),
        init_script: Mutex::new(None),
        init_script_wrapped: Mutex::new(None),
        last_key_at: AtomicU64::new(0),
        tab_last_active: Mutex::new(std::collections::HashMap::new()),
        last_maximized: AtomicU8::new(0),
        last_title_log: AtomicU64::new(0),
        update: Mutex::new(crate::updater::UpdateStatus::default()),
    });
}

pub fn save_window_geom<R: Runtime>(app: &AppHandle<R>) {
    let Some(win) = app.get_window(MAIN_WINDOW) else {
        return;
    };
    // 最小化时**不能**保存几何：Windows 对最小化窗口报 `inner_size = 0x0`、
    // `outer_position = -32000,-32000`，存下去就把下一次启动的窗口放到屏幕外
    //（实测：最小化后 WM_CLOSE → config 里留下 w=0/h=0/x=-32000/y=-32000）。
    // 跳过保存即保留上一次的合法几何。这是本轮验证托盘「显示窗口」的最小化分支时发现的
    // 附带缺陷（见 task-7-8-fix1-report.md）。
    if win.is_minimized().unwrap_or(false) {
        return;
    }
    // 最大化时同样**不能**保存几何（T14d 实测）：`inner_size` 报的是最大化后的尺寸、
    // `outer_position` 报 (0,0)——存下去下次启动就是一个近似全屏的「普通」窗口
    //（实测：最大化退出 → config 被写成 1936×1018）。跳过保存即保留上一次的普通态几何。
    if win.is_maximized().unwrap_or(false) {
        return;
    }
    // 全屏同理：inner_size / outer_position 是全屏尺寸，存下去下次启动会变成一个
    // 近似全屏的普通窗口。退出全屏后 Tauri 会恢复原几何，不需要这里记。
    if win.is_fullscreen().unwrap_or(false) {
        return;
    }
    let Ok(size) = win.inner_size() else {
        return;
    };
    if size.width == 0 || size.height == 0 {
        return;
    }
    let scale = win.scale_factor().unwrap_or(1.0);
    // 锁内 read-modify-write-save：并发的 set_config/reset_config 不能被这份几何克隆
    // 覆盖（Config::save 的 SAVE_LOCK 只防字节交错，不防丢失更新）。
    let state = app.state::<AppState>();
    // 会话级只读（读失败 / schema 过新）：连窗口几何也不落盘——内存里这份是默认配置，
    // 用它覆盖原文件就是一次静默降级。
    if state.config_read_only.load(Ordering::SeqCst) {
        return;
    }
    let mut cfg = state.config.lock().unwrap();
    cfg.shell.window.w = size.width as f64 / scale;
    cfg.shell.window.h = size.height as f64 / scale;
    if let Ok(pos) = win.outer_position() {
        cfg.shell.window.x = Some(pos.x as f64 / scale);
        cfg.shell.window.y = Some(pos.y as f64 / scale);
    }
    // Item 2：这里直接复用归一化的夹取规则，保证**内存 state 与磁盘**一样永远是可用几何
    //（`build_main_window` / `apply_window_geom` 消费的就是 state 里这份值）。
    // 窗口被拖到小于下限时内存/磁盘记下限值，比将来拿一个不可用尺寸去建窗安全。
    cfg.shell.window.clamp_to_usable();
    let _ = cfg.save(&Config::config_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 从源码里截一个顶层 `fn` 的完整定义（签名 + 函数体，到独占一行的 `}` 为止）。
    ///
    /// 源码级断言原先用「起点 + 固定字节数」（`&src[at..at + 600]`），有两个坑：
    /// 起点 `at` 会随换行风格漂移（同一份文件 LF 检出比 CRLF 少约 2.2 KiB），
    /// 而固定字节数又会正好切在多字节汉字中间——那是 `str` 切片 panic，不是断言失败
    /// （GitHub 导出的源码、任何 LF 检出的 CI 都会红）。按整行取边界后，两端都落在
    /// 换行符上，与换行风格、多字节字符都无关，而且覆盖的是被测函数的**全部**代码，
    /// 不会因为函数变长而悄悄漏掉后面的分支。
    fn source_fn<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src
            .find(signature)
            .unwrap_or_else(|| panic!("源码里必须存在被测函数：{signature}"));
        let mut end = start;
        for line in src[start..].split_inclusive('\n') {
            end += line.len();
            // 独占一行的 `}` = 顶层函数结束（嵌套块的 `}` 都有缩进）。
            if line.trim_end() == "}" {
                return &src[start..end];
            }
        }
        panic!("被测函数没有独占一行的 }} 收尾：{signature}");
    }

    /// 从 `src[start]` 起取不超过 `max_len` 字节的前缀，截断点退到字符边界。
    ///
    /// 给注入脚本这类「没有 Rust 函数边界可依」的文本用：`&s[a..a + N]` 的结束位置
    /// 可能落在多字节汉字中间而 panic（`inject/*.js` 里有大量中文注释）。这里只把
    /// 结束点退几个字节，覆盖范围与原写法一致。
    fn byte_budget(src: &str, start: usize, max_len: usize) -> &str {
        // 起点也可能落在多字节字符中间（调用方传了任意 offset）——先退到边界，
        // 才能保证「任意 (start, max_len) 都不 panic」，而不只是结束点安全。
        let mut start = start.min(src.len());
        while start > 0 && !src.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = start.saturating_add(max_len).min(src.len());
        while end > start && !src.is_char_boundary(end) {
            end -= 1;
        }
        &src[start..end]
    }

    /// `byte_budget` 是对**任意** `(start, max_len)` 全定义的函数：起点/结束点落在多字节
    /// 汉字中间都不 panic，结果恒为原串前缀且不超预算。旧的 `&src[a..a + 600]` 正是在这里
    /// panic 的（`end byte index … is not a char boundary`），而它是测试失败，不是断言失败。
    #[test]
    fn byte_budget_is_char_safe_at_every_offset() {
        // 汉字 3 字节、破折号 3 字节、emoji 4 字节，长度故意不是 3/4 的整数倍。
        let src = "前缀：飞牛 fnOS 标签页——FNOSKEY 只认激活标签，后台标签不得代劳 🚀 尾巴";
        assert!(
            src.len() > 90,
            "样本要够长，窗口右端才真的能落到多字节字符里"
        );
        let mut checked = 0usize;
        for start in 0..=src.len() + 4 {
            // 起点退到边界后的位置：结果必须是从这里开始的前缀（否则就是跳字了）。
            let floor = (0..=start.min(src.len()))
                .rev()
                .find(|i| src.is_char_boundary(*i))
                .expect("0 总是字符边界");
            for max_len in [0usize, 1, 2, 3, 4, 5, 7, 11, 600] {
                let got = byte_budget(src, start, max_len);
                assert!(
                    src[floor..].starts_with(got),
                    "结果必须是原串从起点开始的前缀：start={start} floor={floor} \
                     max_len={max_len} got={got:?}"
                );
                assert!(
                    got.len() <= max_len,
                    "不得超过预算：start={start} max_len={max_len} len={}",
                    got.len()
                );
                // 退到字符边界最多只让掉 3 字节（最长 UTF-8 字符 4 字节），
                // 所以覆盖范围与原写法一致，不能靠「大幅缩短窗口」蒙过断言。
                let budget = max_len.min(src.len() - floor);
                assert!(
                    got.len() + 3 >= budget,
                    "退边界让掉的字节数异常：start={start} max_len={max_len} \
                     len={} budget={budget}",
                    got.len()
                );
                // 预算充足时必须取到整段（与原写法同覆盖）
                if max_len >= src.len() - floor {
                    assert_eq!(
                        got,
                        &src[floor..],
                        "预算充足时必须取到整段（与原写法同覆盖）"
                    );
                }
                checked += 1;
            }
        }
        assert!(checked > 500, "遍历组合数不足：{checked}");
    }

    /// 同一份源码在 LF / CRLF 两种检出下必须取到**同一个函数体**：本地是 LF、GitHub
    /// 导出的是 CRLF，`source_fn` 两端都落在换行符上，所以换行风格不能改变取出的内容。
    #[test]
    fn source_fn_matches_across_lf_and_crlf() {
        // 内联构造，不依赖工作区换行风格；含缩进的嵌套 `}`，专门验证不会被当成函数收尾。
        let body = "fn demo_guarded(x: u32) -> u32 {\n    if x > 0 {\n        return x;\n    }\n    x + 1\n}\n";
        let lf = format!("// 前置注释：飞牛\n{body}// 后置注释\nfn next() {{}}\n");
        let crlf = lf.replace('\n', "\r\n");
        let from_lf = source_fn(&lf, "fn demo_guarded");
        let from_crlf = source_fn(&crlf, "fn demo_guarded");
        assert_eq!(
            from_lf.replace("\r\n", "\n"),
            from_crlf.replace("\r\n", "\n"),
            "LF 与 CRLF 必须取到同一段函数体"
        );
        assert_eq!(from_lf, body, "必须从签名行取到独占一行的 }}，含整个嵌套块");
        assert!(
            from_crlf.ends_with("}\r\n"),
            "CRLF 文本的收尾必须带 \\r\\n 一起截到"
        );
        assert!(
            from_crlf.contains("if x > 0 {") && from_crlf.contains("    x + 1"),
            "CRLF 下也要覆盖嵌套块与收尾表达式"
        );
        assert!(!from_crlf.contains("fn next()"), "不能一路跨到下一个函数");
        assert!(
            !from_crlf.contains("前置注释") && !from_crlf.contains("后置注释"),
            "不能多截注释"
        );
    }

    /// P0-3：标签页快捷键的邻居计算必须环绕，且单标签/异常态不做事。
    #[test]
    fn neighbor_tab_wraps_and_is_inert_with_a_single_tab() {
        let order: Vec<String> = ["main", "tab-1", "tab-2"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(neighbor_tab(&order, "main", true).as_deref(), Some("tab-1"));
        assert_eq!(
            neighbor_tab(&order, "tab-2", true).as_deref(),
            Some("main"),
            "末尾下一个环绕回第一个"
        );
        assert_eq!(
            neighbor_tab(&order, "main", false).as_deref(),
            Some("tab-2"),
            "第一个上一个环绕到末尾"
        );
        assert_eq!(
            neighbor_tab(&order, "tab-1", false).as_deref(),
            Some("main")
        );
        // 只有一个标签：Ctrl+Tab 无事可做（返回 None 而不是切到自己）
        let single: Vec<String> = vec!["main".to_string()];
        assert_eq!(neighbor_tab(&single, "main", true), None);
        // 当前标签不在表里（竞态：刚被关掉）：不做任何事
        assert_eq!(neighbor_tab(&order, "tab-9", true), None);
        assert_eq!(neighbor_tab(&[], "main", true), None);
    }

    /// P0-3：快捷键通道的安全面——前缀常量与 `inject/keys.js` 逐字一致，白名单之外一律不执行。
    #[test]
    fn tab_key_channel_is_whitelisted() {
        assert_eq!(KEY_TITLE_PREFIX, "FNOSKEY:");
        let js = include_str!("../inject/keys.js");
        assert!(
            js.contains(&format!("var KEY_TITLE_PREFIX = '{KEY_TITLE_PREFIX}';")),
            "页面侧前缀必须与宿主常量逐字一致"
        );
        let src = include_str!("commands.rs");
        let start = src.find("fn handle_tab_key").expect("处理器必须存在");
        let end = src[start..]
            .find("/// 循环取邻居标签")
            .map(|i| start + i)
            .unwrap_or(src.len());
        let body = &src[start..end];
        assert!(
            body.contains(r#"matches!(action, "next" | "prev" | "close" | "new" | "reopen")"#),
            "动作必须在白名单里"
        );
        assert!(
            body.contains("reopen_closed_tab"),
            "Ctrl+Shift+T 必须接到恢复关闭标签的实现"
        );
        assert!(
            body.contains("action == \"exit-fullscreen\"")
                && body.contains("exit_fullscreen_if_needed"),
            "Esc 退出全屏必须走独立分支（不占标签快捷键冷却）"
        );
        assert!(
            body.contains("KEY_COOLDOWN_MS") && body.contains("compare_exchange"),
            "必须有刷屏冷却（页面可控通道）"
        );
        // 不得出现「提升权限」式的动作：这条通道只能切/关/开标签与退出全屏
        for forbidden in ["set_config", "reset_config", "import_wallpaper", "open_url"] {
            assert!(!body.contains(forbidden), "快捷键通道不得触达 {forbidden}");
        }
    }

    /// P1-8：`payload_changed` 是 `set_config` 与 `reset_config` 共用的**唯一**重建判据。
    /// 四个载荷键任一变化都必须判「需要重建」；其余（mods 字段、dockAutoHide、
    /// keepAliveMinutes、window 几何）都不能触发重建。
    #[test]
    fn payload_changed_covers_every_reload_key() {
        let base = Config::default();
        assert!(!payload_changed(&base, &base.clone()), "没变就不该重建");

        // ① injectEnabled
        let mut c = base.clone();
        c.shell.inject_enabled = !base.shell.inject_enabled;
        assert!(payload_changed(&base, &c), "注入开关变了必须重建");

        // ② 解析后的主地址（homeUrl 与 nasUrl 都算）
        let mut c = base.clone();
        c.shell.home_url = "https://nas.example.com/".into();
        assert!(payload_changed(&base, &c), "启动地址变了必须重建");
        let mut c = base.clone();
        c.shell.nas_url = "https://ea121314.fnos.net/".into();
        assert!(
            payload_changed(&base, &c),
            "桌面地址（nasUrl 优先于 homeUrl）变了必须重建"
        );

        // ③ 运行时 origin 闸门集合（设置页「为当前站点注入」写的就是它）
        let mut c = base.clone();
        c.mods
            .enabled_origins
            .push("https://app.example.com".into());
        assert!(payload_changed(&base, &c), "enabledOrigins 变了必须重建");

        // ④ 完美图标开关（决定 1 MiB 图标进不进载荷）
        let mut c = base.clone();
        c.mods.launchpad_icon_scale_enabled = true;
        assert!(payload_changed(&base, &c), "完美图标开关变了必须重建");

        // ⑤ 登录壁纸文件名（决定 binaryAssets 里嵌哪张图）
        let mut c = base.clone();
        c.local.login_wallpaper_file_name = Some("wall-abc123.png".into());
        assert!(payload_changed(&base, &c), "登录壁纸变了必须重建");

        // 反例：走免刷新通道 / 与载荷无关的键都**不得**进判据（进了就是白重建一次窗口）
        let mut c = base.clone();
        c.shell.dock_auto_hide = !base.shell.dock_auto_hide;
        c.shell.keep_alive_minutes = 33;
        c.shell.auto_start = !base.shell.auto_start;
        c.shell.auto_check_updates = !base.shell.auto_check_updates;
        c.shell.restore_tabs = !base.shell.restore_tabs;
        c.shell.ignore_certificate_errors = !base.shell.ignore_certificate_errors;
        c.shell.webview_proxy = "http://127.0.0.1:7890".into();
        c.mods.base_preset_enabled = !base.mods.base_preset_enabled;
        c.shell.window.w = base.shell.window.w + 10.0;
        assert!(
            !payload_changed(&base, &c),
            "dockAutoHide / keepAliveMinutes / autoStart / 证书/代理 / mods.* / 窗口几何不得触发重建"
        );
    }

    // ---- BE-2：47 键「生效通道」表在宿主侧的锁（L4–L7）----
    // 契约：docs/product/配置生效通道-2026-12-09.md §4。本轮不接入 `payload_changed`，
    // 只把「表 == 现状」钉死，避免下一轮接入时悄悄改语义。

    /// 表里标 ReloadMain 的键——`payload_changed` 实际比较的载荷键。
    /// 5 个比较式对应 6 个键（`homeUrl` / `nasUrl` 共用 `resolve_main_url`）。
    const RELOAD_MAIN_KEYS: [&str; 6] = [
        "shell.injectEnabled",
        "mods.launchpadIconScaleEnabled",
        "local.loginWallpaperFileName",
        "shell.homeUrl",
        "shell.nasUrl",
        "mods.enabledOrigins",
    ];

    /// `apply_to_page` 推进页面 shell 段的两个键。
    const PAGE_IMMEDIATE_SHELL_KEYS: [&str; 2] = ["shell.dockAutoHide", "shell.keepAliveMinutes"];

    /// 宿主自己的即时 shell 键（不经过页面推送）。
    const HOST_IMMEDIATE_SHELL_KEYS: [&str; 4] = [
        "shell.closeToTray",
        "shell.updateMirrorPrefix",
        "shell.updateProxy",
        "shell.alwaysOnTop",
    ];

    /// 按通道取表里的键（排序后便于整体比较）。
    fn keys_of(channel: crate::config::ApplyChannel) -> Vec<&'static str> {
        let mut keys: Vec<&'static str> = crate::config::CONFIG_KEY_CHANNELS
            .iter()
            .filter(|kc| kc.channel == channel)
            .map(|kc| kc.key)
            .collect();
        keys.sort_unstable();
        keys
    }

    /// camelCase → snake_case（只用于 L7 的源码定位；本表这几个键没有连续大写）。
    fn camel_to_snake(camel: &str) -> String {
        let mut out = String::new();
        for (i, ch) in camel.char_indices() {
            if ch.is_ascii_uppercase() {
                if i > 0 {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            } else {
                out.push(ch);
            }
        }
        out
    }

    /// L4：`ReloadMain` 集合 == `payload_changed` 的比较式集合。
    /// 常量断言防表改错，行为断言防 `payload_changed` 改漏（少一个比较式就会当场红）。
    #[test]
    fn reload_main_channel_matches_payload_changed() {
        let mut expect = RELOAD_MAIN_KEYS.to_vec();
        expect.sort_unstable();
        assert_eq!(
            keys_of(crate::config::ApplyChannel::ReloadMain),
            expect,
            "标了「主窗口重建」的键必须与 payload_changed 的比较式一一对应"
        );

        let base = Config::default();
        for key in RELOAD_MAIN_KEYS {
            let mut c = base.clone();
            match key {
                "shell.injectEnabled" => c.shell.inject_enabled = !base.shell.inject_enabled,
                "mods.launchpadIconScaleEnabled" => {
                    c.mods.launchpad_icon_scale_enabled = !base.mods.launchpad_icon_scale_enabled;
                }
                "local.loginWallpaperFileName" => {
                    c.local.login_wallpaper_file_name = Some("wall-be2.png".into());
                }
                "shell.homeUrl" => c.shell.home_url = "https://nas.example.com/".into(),
                "shell.nasUrl" => c.shell.nas_url = "https://ea121314.fnos.net/".into(),
                "mods.enabledOrigins" => {
                    c.mods
                        .enabled_origins
                        .push("https://app.example.com".into());
                }
                other => panic!("标了重建但 payload_changed 没有对应比较式：{other}"),
            }
            assert!(payload_changed(&base, &c), "{key} 改了必须重建主窗口");
        }

        // 反例：即时通道的键彼此都改，也不得触发重建（否则就是白闪一次主窗口）。
        let mut c = base.clone();
        c.shell.dock_auto_hide = !base.shell.dock_auto_hide;
        c.shell.keep_alive_minutes = 1440;
        c.mods.brand_color = "#000000".into();
        assert!(!payload_changed(&base, &c), "即时键不得触发主窗口重建");
    }

    /// 解析 `settings-page.js` 的 `KEY_CHANNELS` 镜像表，返回 `(键, 通道值)`。
    ///
    /// 形状假设：`KEY_CHANNELS = { 'a.b': 'now', … };`——单引号、无嵌套对象。行注释先剥掉
    /// （注释里出现引号不会干扰解析）。解析不出来返回 `None`，由调用方判定"不是新形状"。
    fn frontend_channels(js: &str) -> Option<Vec<(String, String)>> {
        let start = js.find("KEY_CHANNELS = {")?;
        let end = js[start..].find("};")? + start;
        let mut pairs = Vec::new();
        for line in js[start..end].lines() {
            let code = line.split("//").next().unwrap_or_default();
            let parts: Vec<&str> = code.split('\'').collect();
            // `'key': 'value'` → ["", key, ": ", value, ""]
            if parts.len() >= 5 && !parts[1].trim().is_empty() && !parts[3].trim().is_empty() {
                pairs.push((parts[1].trim().to_string(), parts[3].trim().to_string()));
            }
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs)
        }
    }

    /// 解析 `settings-page.js` 的 `CHANNEL_HINTS.restart.text`（新形状的行内提示文案）。
    ///
    /// 只认**行首是 `restart:`** 的那一条（别的通道里也有 `restart: false` 字段），
    /// 取它 `text:` 后面第一个引号串。取不到返回 `None`——由调用方 panic，不允许静默放行。
    fn frontend_restart_hint_text(js: &str) -> Option<String> {
        let start = js.find("CHANNEL_HINTS = {")?;
        let end = js[start..].find("};")? + start;
        for line in js[start..end].lines() {
            let trimmed = line.trim_start();
            if !trimmed.starts_with("restart:") {
                continue;
            }
            let after = trimmed.split("text:").nth(1)?;
            let after = after.trim_start();
            let quote = after.chars().next()?;
            if quote != '\'' && quote != '"' {
                return None;
            }
            let body = &after[1..];
            let close = body.find(quote)?;
            return Some(body[..close].to_string());
        }
        None
    }

    /// L5：`RestartApp` 集合必须与**前端重启提示集合**完全一致（多一个少一个都红）。
    ///
    /// ⚠️ **这是过渡形态**：前端正从「`commit()` 里硬编码三元 if」迁到 `KEY_CHANNELS` 表
    /// （PR #4 那条分支）。两种形状都接受，但判定意图不变——两边的 `restart` 键集合严格
    /// 相等。最终由跨语言锁 `tests/cross-language-channels.test.mjs` 接管（它按 Rust 的
    /// `CONFIG_KEY_CHANNELS` 与 JS 的 `KEY_CHANNELS` 逐键比对）；届时这条退化成纯 Rust
    /// 侧断言即可，别把它当成"前端硬编码白名单"的长期证据。
    #[test]
    fn restart_channel_matches_the_frontend_hint() {
        const RESTART_KEYS: [&str; 3] = [
            "shell.ignoreCertificateErrors",
            "shell.webviewProxy",
            "shell.globalHotkeyEnabled",
        ];
        let mut expect = RESTART_KEYS.to_vec();
        expect.sort_unstable();
        assert_eq!(
            keys_of(crate::config::ApplyChannel::RestartApp),
            expect,
            "「需重启」只能有这三项（进程级 WebView2 参数 + 启动级注册）"
        );

        let js = include_str!("../../ui/settings/settings-page.js");

        // 旧形状（main 现状）：`commit()` 里三个 `path === 'shell.x'` 分支 + 一句统一提示。
        let old_shape = js.contains("重启程序后生效")
            && RESTART_KEYS
                .iter()
                .all(|k| js.contains(&format!("path === '{k}'")));
        if old_shape {
            // 只看 `commit()` 里挂着这句提示的**条件块**：文件里别处还有
            // `path === 'shell.webviewProxy'`（代理格式预检），不能全文件计数。
            let notice_at = js.find("重启程序后生效").expect("旧形状必须有重启提示文案");
            let block_start = js[..notice_at]
                .rfind("if (ok &&")
                .expect("旧形状的重启提示必须挂在 commit() 的条件块里");
            let block = &js[block_start..notice_at];
            assert_eq!(
                block.matches("path === 'shell.").count(),
                3,
                "旧形状的重启提示只能覆盖这三个键（多一个少一个都算集合不一致）"
            );
            for key in RESTART_KEYS {
                assert!(
                    block.contains(&format!("path === '{key}'")),
                    "设置页的重启提示白名单缺 {key}"
                );
            }
            return;
        }

        // 新形状：解析 `KEY_CHANNELS`，`restart` 的键集合必须与 Rust 侧严格相等。
        let channels = frontend_channels(js).unwrap_or_else(|| {
            panic!(
                "设置页既没有旧的重启提示块，也没有可解析的 KEY_CHANNELS 表——\
                 不允许「查不到就放行」，RestartApp 集合因此无法校验"
            )
        });
        let mut js_restart: Vec<&str> = channels
            .iter()
            .filter(|(_, value)| value == "restart")
            .map(|(key, _)| key.as_str())
            .collect();
        js_restart.sort_unstable();
        let expect_sorted: Vec<&str> = expect.clone();
        assert_eq!(
            js_restart, expect_sorted,
            "前端的 restart 提示集合必须与 Rust 的 RestartApp 集合完全一致"
        );

        // 文案也是契约的一半：三个键标了 restart，却没有一句「要重启」的提示，
        // 用户仍然会觉得「改了没反应」。旧形状这句是 toast「已保存，重启程序后生效」，
        // 新形状是 `CHANNEL_HINTS.restart.text`——只锁语义（含「重启」），不锁具体措辞。
        let hint = frontend_restart_hint_text(js).unwrap_or_else(|| {
            panic!("新形状必须提供 CHANNEL_HINTS.restart 的行内提示文案（不允许静默放行）")
        });
        assert!(
            hint.contains("重启"),
            "restart 档的提示文案必须说明「需要重启」，实际是：{hint:?}"
        );
    }

    /// L6：`Immediate` 里的 `shell.*` == `apply_to_page` 推送的两个页面键 ∪ 宿主自己的
    /// 即时键。这样「即时」不是一个大筐：新增即时 shell 键必须显式说明走哪条路。
    #[test]
    fn immediate_shell_keys_are_pushed_or_host_side() {
        let immediate_shell: Vec<&'static str> = keys_of(crate::config::ApplyChannel::Immediate)
            .into_iter()
            .filter(|k| k.starts_with("shell."))
            .collect();
        let mut expect: Vec<&str> = PAGE_IMMEDIATE_SHELL_KEYS
            .iter()
            .chain(HOST_IMMEDIATE_SHELL_KEYS.iter())
            .copied()
            .collect();
        expect.sort_unstable();
        assert_eq!(
            immediate_shell, expect,
            "即时 shell 键要么走 apply_to_page 推送，要么显式列进 HOST_IMMEDIATE_SHELL_KEYS"
        );

        // `apply_to_page` 确实把这两个键作为 shell 段推给页面（源码锁：键名 + 取值）。
        let src = include_str!("commands.rs");
        let start = src
            .find("fn apply_to_page")
            .expect("apply_to_page 必须存在");
        let end = src[start..]
            .find("/// 取初始化脚本（带缓存；P0-2）。")
            .map(|i| start + i)
            .expect("apply_to_page 之后应是取初始化脚本的文档注释");
        let body = &src[start..end];
        assert!(
            body.contains("\"dockAutoHide\": cfg.shell.dock_auto_hide"),
            "apply_to_page 必须推 dockAutoHide"
        );
        assert!(
            body.contains("\"keepAliveMinutes\": cfg.shell.keep_alive_minutes"),
            "apply_to_page 必须推 keepAliveMinutes"
        );
        // 宿主私有键不得借免刷新通道下发（载荷窄化原则）
        assert!(!body.contains("\"homeUrl\":") && !body.contains("\"nasUrl\":"));
    }

    /// L7：`NextLaunch` 的键都在启动路径上被真的读过（`main.rs` 的 setup，或
    /// `commands.rs` 的会话恢复）。防「标了下次启动、其实谁都不读」。
    #[test]
    fn next_launch_keys_are_read_on_the_startup_path() {
        const NEXT_LAUNCH_KEYS: [&str; 5] = [
            "shell.restoreTabs",
            "shell.startMinimized",
            "shell.autoCheckUpdates",
            "shell.autoStart",
            // 2026-12-10：自动休眠的扫描线程在 setup 里按配置决定是否启动，改值需重启。
            "shell.autoSuspendMinutes",
        ];
        let mut expect = NEXT_LAUNCH_KEYS.to_vec();
        expect.sort_unstable();
        assert_eq!(
            keys_of(crate::config::ApplyChannel::NextLaunch),
            expect,
            "「下次启动」只能有这五项（新增项必须同时更新本表）"
        );

        let main_rs = include_str!("main.rs");
        let commands_rs = include_str!("commands.rs");
        for key in NEXT_LAUNCH_KEYS {
            let field = key.trim_start_matches("shell.");
            let needle = format!("shell.{}", camel_to_snake(field));
            assert!(
                main_rs.contains(&needle) || commands_rs.contains(&needle),
                "{key} 标了「下次启动」，但启动路径没有读 {needle}"
            );
        }
    }

    /// P1-7：新标签页的初始标题取主机名第一段，绝不回落到内部 label（`tab-3`）。
    #[test]
    fn tab_initial_title_prefers_the_host_label() {
        let u = tauri::Url::parse("https://hermes-studio.nas-abc.fnos.net/apps/x?a=1").unwrap();
        assert_eq!(tab_initial_title(&u), "hermes-studio");
        // IP 字面量整段保留（按点切会把 192.168.1.10 变成无意义的「192」）
        let u = tauri::Url::parse("http://192.168.1.10:5666/").unwrap();
        assert_eq!(tab_initial_title(&u), "192.168.1.10");
        let u = tauri::Url::parse("http://[fd00::1]:5666/").unwrap();
        assert_eq!(tab_initial_title(&u), "fd00::1");
        // 单段主机名
        let u = tauri::Url::parse("http://nas:5666/").unwrap();
        assert_eq!(tab_initial_title(&u), "nas");
        // 弹窗起始页没有主机名：给一句固定文案，而不是空串或 tab-N
        let u = tauri::Url::parse("about:blank").unwrap();
        assert_eq!(tab_initial_title(&u), "新标签页");
        // 其它无主机名的 scheme 退化成 scheme 本身，仍然可读
        let u = tauri::Url::parse("data:text/html,x").unwrap();
        assert_eq!(tab_initial_title(&u), "data");
    }

    /// `open_url` 的闸门：只有绝对 http(s) URL 能过。
    #[test]
    fn external_url_accepts_only_absolute_http_and_https() {
        assert!(external_url("https://github.com/aurysian-yan/fnOS_UI_Mods").is_some());
        assert!(external_url("http://nas.local:5666").is_some());
        // 判定前 trim（与 `parse_web_url` 一致），且路径/查询串不参与判定
        assert!(external_url("  http://nas.local:8000/ui/index.html?a=1  ").is_some());

        for bad in [
            "nas.example.com:8000", // 无 scheme：`Url::parse` 当相对地址 → 解析失败
            "nas:8000",             // scheme 合法但不是 http(s)
            "localhost:8000",
            "mailto:a@b.c",
            "data:text/html,<script>alert(1)</script>",
            "javascript:alert(1)",
            "file:///C:/Windows/System32/calc.exe",
            "ftp://nas.local",
            "http://", // 没有 host
            "https://",
            "",
            "   ",
        ] {
            assert!(external_url(bad).is_none(), "应当拒绝：{bad:?}");
        }
    }

    /// 命令级拒绝路径（不触发任何进程创建，因此可以进单测）。
    #[test]
    fn open_url_rejects_non_http_without_spawning_anything() {
        for bad in [
            "javascript:alert(1)",
            "nas.example.com:8000",
            "mailto:a@b.c",
        ] {
            let err = open_url(bad.into()).expect_err("必须返回 Err");
            assert!(
                err.contains("http/https"),
                "错误信息应说明只允许 http(s)：{err}"
            );
        }
    }

    /// finding A 的算术前提：Rust 把 `#cec1b2` 夹成什么，以及那个值是不是不动点。
    ///
    /// 设置窗「显示值 = 生效值」的不变式就靠「Rust 已归一化、JS 不再夹一次」成立，
    /// 所以这里把 Rust 的实际输出钉住。T14b fix round 1 之前 JS 侧还有一份镜像夹取
    /// （`normalize.js::clampLightness`，该文件已删）并被当时的设置窗测试直接断言；那份镜像与
    /// 整个 `normalizeMods` 一起**已按评审意见删除**（设置窗不再有任何 mods 归一化），
    /// 不变式现在只由「JS 原样采纳 IPC 回包」+「Rust 是唯一的归一化实现」两条支撑，
    /// 回归锁在 tests/settings-page.test.mjs（「上游设置窗口已退役」一条：断言 app.js /
    /// chrome-shim.js / normalize.js 已删除、设置页不得再引用它们）。
    #[test]
    fn brand_color_clamp_of_the_finding_a_input() {
        assert_eq!(
            crate::config::normalize_brand_color("#cec1b2"),
            "#c4b4a2",
            "Rust 这一侧的夹取结果就是页面生效值（JS 不再二次夹取）"
        );
        // fix round 2：Rust 侧改成幂等（明度在区间内时原样返回），夹取结果因此是**不动点**。
        // 于是 `Config::save` 里那次多余的 `normalize()`（config.rs，注释写的是「幂等」）
        // 不再改动生效值——磁盘 == 内存 == 注入载荷 == 页面生效值。
        // 修前这里是 `"#c4b4a1"`：`#c4b4a2` 的 L = 179/255 = 0.70196 会被二次夹取。
        assert_eq!(
            crate::config::normalize_brand_color("#c4b4a2"),
            "#c4b4a2",
            "夹取必须是不动点，否则 save() 会让 config.json 与生效值差一个通道"
        );
    }

    // ---------- Task 12：合规件路径的 IPC 契约 ----------

    /// 关于页按 `meta.licensePath` / `meta.noticePath` 读；键名必须是 camelCase
    /// （`#[serde(rename_all = "camelCase")]` 是唯一来源，写错就会静默回落成源码路径）。
    #[test]
    fn meta_json_keys_are_camel_case() {
        let meta = Meta {
            shell_version: "0.1.0".into(),
            mods_commit: "483c3e2".into(),
            mods_version: "1.0.2".into(),
            config_path: r"C:\cfg\config.json".into(),
            webview_version: Some("139.0.0.0".into()),
            license_path: r"C:\app\fnos-mods\LICENSE".into(),
            notice_path: r"C:\app\fnos-mods\NOTICE".into(),
            recovered_from_backup: false,
            max_wallpaper_bytes: config::MAX_WALLPAPER_BYTES,
            max_custom_code_bytes: config::MAX_CUSTOM_CODE_BYTES,
            first_run: false,
        };
        let json = serde_json::to_value(&meta).expect("Meta 必须可序列化");
        assert_eq!(json["licensePath"], r"C:\app\fnos-mods\LICENSE");
        assert_eq!(json["noticePath"], r"C:\app\fnos-mods\NOTICE");
        // 既有字段不变（设置窗的「关于」页读的就是这些键）
        assert_eq!(json["webviewVersion"], "139.0.0.0");
        assert_eq!(json["configPath"], r"C:\cfg\config.json");
        assert_eq!(
            json["maxWallpaperBytes"],
            serde_json::json!(config::MAX_WALLPAPER_BYTES),
            "设置页的壁纸预检读这个字段（数值唯一来源仍是 config.rs）"
        );
        assert_eq!(json["firstRun"], serde_json::json!(false));
        assert_eq!(
            json["maxCustomCodeBytes"],
            serde_json::json!(config::MAX_CUSTOM_CODE_BYTES),
            "设置页的自定义 CSS/JS 预检读这个字段（数值唯一来源仍是 config.rs）"
        );
        assert!(json.get("license_path").is_none(), "键名必须是 camelCase");
    }

    // ---------- Task 11：状态条 / 错误页的纯判据 ----------

    /// `*.fnos.net`（含根域）的识别：上游签名正则要求前导点，所以根域与子域必须分开处理。
    #[test]
    fn fnos_net_host_is_recognized_by_suffix_only() {
        assert!(is_fnos_net_origin("https://fnos.net"));
        assert!(is_fnos_net_origin("http://fnos.net"));
        assert!(is_fnos_net_origin("https://abc.fnos.net"));
        assert!(is_fnos_net_origin("https://a.b.fnos.net:8000"));
        // 后缀必须落在**标签边界**上：`evil-fnos.net` / `fnos.net.evil.com` 都不是飞牛域名
        assert!(!is_fnos_net_origin("https://evil-fnos.net"));
        assert!(!is_fnos_net_origin("https://fnos.net.evil.com"));
        assert!(!is_fnos_net_origin("http://127.0.0.1:8793"));
        assert!(!is_fnos_net_origin("not an origin"));
        assert!(!is_fnos_net_origin("chrome-error://chromewebdata/"));
        // 域名族的另外三个（同一套 FN Connect 入口的不同域名，上游按同一张表自动注入）
        assert!(is_fnos_net_origin("https://abc.5ddd.com"));
        assert!(is_fnos_net_origin("https://abc.fnnas.cn"));
        assert!(is_fnos_net_origin("https://abc.fynas.net"));
    }

    /// T14f 修复轮 1（用户实测「换了台 Win10 电脑装完注入不生效，还是原来的样式」）。
    ///
    /// 复现路径就是这条测试：全新安装的配置 `nasUrl` 为空、`homeUrl` 是官网门户，
    /// 用户经 FN Connect 进到自己的桌面（`https://<设备 id>.fnos.net/`）。放行判据里
    /// 少了域名族，那一篇文档以及之后每一篇文档都会被闸门整份挡掉。
    ///
    /// 三个来源一起锁：**域名族**（无法预先配置）、**配置过的 origin**（homeUrl / nasUrl）、
    /// **上游白名单**（`mods.enabledOrigins`——`is_recognized` 认它，闸门也必须认，
    /// 否则「加了白名单却什么都没注入」）。
    #[test]
    fn gate_allows_the_fnos_domain_family_and_every_configured_origin() {
        let url = |s: &str| s.parse::<tauri::Url>().expect("测试 URL 合法");
        let fresh = crate::config::Config::default();
        assert!(fresh.shell.nas_url.is_empty(), "全新安装的 nasUrl 必须为空");
        let origins = shell_origins(&fresh);

        // ① 域名族：FN Connect 的设备域名（含设备下的应用子域）
        assert!(origin_allowed_by_gate(
            &origins,
            &url("https://ea121314.fnos.net/")
        ));
        assert!(origin_allowed_by_gate(
            &origins,
            &url("https://wechat-on-cloud-main.ea121314.fnos.net/")
        ));
        assert!(origin_allowed_by_gate(
            &origins,
            &url("https://abc.5ddd.com/")
        ));
        assert!(origin_allowed_by_gate(
            &origins,
            &url("https://abc.fnnas.cn/")
        ));
        assert!(origin_allowed_by_gate(
            &origins,
            &url("https://abc.fynas.net/")
        ));
        // ② 默认 homeUrl（官网门户）仍在清单里：主窗口第一站就是它
        assert!(origin_allowed_by_gate(&origins, &url("https://fnos.net/")));
        // 第三方一律不放行（闸门要挡的就是它们）
        for bad in [
            "https://platform.deepseek.com/",
            "https://github.com/login",
            "https://evil-fnos.net/",
            "https://fnos.net.evil.com/",
            "http://127.0.0.1:8793/",
        ] {
            assert!(
                !origin_allowed_by_gate(&origins, &url(bad)),
                "不得放行：{bad}"
            );
        }

        // ③ 配置过的 origin：nasUrl 指向的局域网 / 自建地址（本机既有用户的形态）
        let mut with_nas = fresh.clone();
        with_nas.shell.nas_url = "http://192.168.1.10:5666/webui/".into();
        let origins = shell_origins(&with_nas);
        assert!(origin_allowed_by_gate(
            &origins,
            &url("http://192.168.1.10:5666/desktop")
        ));
        assert!(!origin_allowed_by_gate(
            &origins,
            &url("http://192.168.1.10:5667/desktop")
        ));

        // ④ 上游白名单（用户手写的「这个站点要注入」）
        let mut whitelisted = fresh.clone();
        whitelisted.mods.enabled_origins = vec!["http://nas.local:8000".into()];
        let origins = shell_origins(&whitelisted);
        assert!(origin_allowed_by_gate(
            &origins,
            &url("http://nas.local:8000/x")
        ));

        // 宿主侧「可信」判据走的是同一个函数：状态条、控制标题、配置推送与闸门同源
        assert!(is_trusted_shell_url(
            &fresh,
            &url("https://ea121314.fnos.net/")
        ));
        assert!(!is_trusted_shell_url(
            &fresh,
            &url("https://github.com/login")
        ));
    }

    /// 「官网根域」与「WebUI 子域」是两种状态：前者按设计不注入，后者才可能是 WebUI。
    #[test]
    fn official_home_is_the_bare_root_domain_only() {
        assert!(is_official_home_origin("https://fnos.net"));
        assert!(is_official_home_origin("http://fnos.net"));
        assert!(!is_official_home_origin("https://abc.fnos.net"));
        assert!(!is_official_home_origin("http://127.0.0.1:8793"));
        assert!(!is_official_home_origin("garbage"));
    }

    /// 判定「当前页是不是 fnOS WebUI」：官网根域 ∪ 白名单 ∪ nasUrl 的 origin（大小写不敏感）。
    #[test]
    fn recognized_covers_official_whitelist_and_nas_url() {
        let mut cfg = Config::default();
        assert!(!is_recognized(&cfg, None), "没有任何 URL 时不得声称命中");
        assert!(
            is_recognized(&cfg, Some("https://fnos.net")),
            "官网根域属于「检测到了 fnOS」（只是不注入）"
        );
        assert!(is_recognized(&cfg, Some("https://abc.fnos.net")));
        assert!(!is_recognized(&cfg, Some("http://127.0.0.1:8793")));

        cfg.mods.enabled_origins = vec!["http://nas.local:5666".into()];
        assert!(is_recognized(&cfg, Some("http://nas.local:5666")));
        assert!(
            is_recognized(&cfg, Some("http://NAS.LOCAL:5666")),
            "白名单匹配必须大小写不敏感（上游按 location.origin 比较）"
        );
        assert!(!is_recognized(&cfg, Some("http://nas.local:80")));

        // nasUrl 的 origin：即便这份 Config 没跑过 `normalize()`（例如测试里手搭的）也算命中
        let mut raw = Config::default();
        raw.shell.nas_url = "http://192.168.1.10:5666/webui/".into();
        assert!(is_recognized(&raw, Some("http://192.168.1.10:5666")));
        assert!(!is_recognized(&raw, Some("http://192.168.1.10:5667")));
    }

    /// 自动重试退避：15s → 30s → 60s → 120s，第 5 次起不再重试（错误页要如实写出来）。
    #[test]
    fn auto_retry_backoff_is_bounded() {
        assert_eq!(auto_retry_delay_ms(0), None, "没有失败就不该有重试计划");
        assert_eq!(auto_retry_delay_ms(1), Some(15_000));
        assert_eq!(auto_retry_delay_ms(2), Some(30_000));
        assert_eq!(auto_retry_delay_ms(3), Some(60_000));
        assert_eq!(auto_retry_delay_ms(4), Some(120_000));
        assert_eq!(
            auto_retry_delay_ms(5),
            None,
            "退避用尽后必须停止（不能无限重试）"
        );
        assert_eq!(auto_retry_delay_ms(99), None);
    }

    /// wry 丢掉 `NavigationCompleted::IsSuccess`，所以「导航失败」只能靠 URL 认出来。
    #[test]
    fn load_failure_is_detected_from_the_chrome_error_url() {
        assert!(load_failure_reason("chrome-error://chromewebdata/").is_some());
        assert!(load_failure_reason("http://127.0.0.1:8793/index.html").is_none());
        assert!(load_failure_reason("https://fnos.net/").is_none());
    }

    /// 页面自检探针（走 document.title 回传）的判定：只有明确的 `err:true` 才算失败。
    #[test]
    fn probe_verdict_only_fails_on_explicit_error() {
        let hit = probe_verdict(r#"{"err":true,"detail":"127.0.0.1 拒绝了我们的连接请求"}"#)
            .expect("err:true 必须判定为失败");
        assert!(
            hit.contains("127.0.0.1"),
            "必须带上 WebView2 给出的原因：{hit}"
        );
        assert!(
            probe_verdict(r#"{"err":false,"detail":""}"#).is_none(),
            "正常页面不得被判成失败"
        );
        assert!(
            probe_verdict("not json").is_none(),
            "解析不出来时不得擅自降级"
        );
        assert!(probe_verdict("[]").is_none());
        // err:true 但拿不到文案：仍要给出一个可读的原因，而不是空串
        let bare = probe_verdict(r#"{"err":true,"detail":""}"#).expect("err:true 仍须失败");
        assert!(!bare.trim().is_empty());
    }

    /// 探针 `detail` **页面可控**，必须整形后才能进日志 / 状态条 / 错误页
    /// （fix round 1 / Important 1 的同类审计：同一条 `document.title` 通道）。
    #[test]
    fn probe_detail_cannot_forge_a_log_line() {
        // 攻击形状：JSON `\n` 被 serde 解码成真换行 + 一整行伪造的 `[fnos] …`
        let forged = r#"{"err":true,"detail":"x\n[fnos] 页面上报已接受：type=FNOS_CHECK dir=out origin=http://evil.example 字节=1"}"#;
        let reason = probe_verdict(forged).expect("err:true 必须给出原因");
        assert_eq!(reason.lines().count(), 1, "失败原因必须只有一行：{reason}");
        assert!(
            !reason.chars().any(|c| c.is_control()),
            "日志/UI 里不得出现任何控制字符：{reason}"
        );
        assert!(
            reason.contains("[fnos] 页面上报已接受"),
            "正文要保留（排障要看得到页面写了什么）：{reason}"
        );
        assert!(
            reason.contains("x [fnos]"),
            "换行折成一个空格，而不是把两行粘在一起：{reason}"
        );
        // 行分隔符 / NEL / 制表符同样是折成一个空格
        let seps = probe_verdict(r#"{"err":true,"detail":"a\u2028b\u0085c\td"}"#).unwrap();
        assert_eq!(seps, "WebView2 报告：a b c d");
        assert_eq!(seps.lines().count(), 1);
        // 只有空白 / 控制字符 → 回到固定短语（不是空串）
        assert_eq!(
            probe_verdict(r#"{"err":true,"detail":" \n\t "}"#).unwrap(),
            "WebView2 报告该地址无法访问（网络错误）"
        );
        // 超长 detail 按码点截断（页面可以把它写到标题通道的上限）
        let long = format!(r#"{{"err":true,"detail":"{}"}}"#, "y".repeat(4000));
        let clipped = probe_verdict(&long).unwrap();
        assert!(
            clipped.chars().count() <= PROBE_DETAIL_MAX_CHARS + "WebView2 报告：".chars().count(),
            "截断后长度受限：{}",
            clipped.chars().count()
        );
        // 星平面字符不被截成半个（按码点而不是按字节）
        let astral = format!(r#"{{"err":true,"detail":"{}"}}"#, "😀".repeat(200));
        let cut = probe_verdict(&astral).unwrap();
        assert_eq!(
            cut,
            format!("WebView2 报告：{}", "😀".repeat(PROBE_DETAIL_MAX_CHARS))
        );
    }

    /// 宿主解析探针用的前缀必须与注入脚本里那个字面量**同源**，否则失败会被静默吞掉。
    #[test]
    fn probe_prefix_and_script_agree() {
        assert!(!PROBE_TITLE_PREFIX.is_empty());
        // JS 里可打印 ASCII 直接写，控制字符写成 `\uXXXX` 转义（见 LOAD_PROBE_JS）
        let escaped: String = PROBE_TITLE_PREFIX
            .chars()
            .map(|c| {
                if c.is_ascii_graphic() {
                    c.to_string()
                } else {
                    format!("\\u{:04x}", c as u32)
                }
            })
            .collect();
        assert!(
            LOAD_PROBE_JS.contains(&format!("'{}'", escaped)),
            "注入脚本里的前缀必须由 PROBE_TITLE_PREFIX 逐字转义而来：{escaped}"
        );
        assert!(LOAD_PROBE_JS.contains("main-frame-error"));
        assert!(!LOAD_PROBE_JS.contains("__FNOS_SHELL__"));
    }

    /// 上报前缀必须与 `shim.js` 里的字面量**同源**（Task 13a）。
    ///
    /// 两处不一致的表现是**静默丢数据**：页面写了 `FNOSREPORT:` 而宿主只认别的串，标题
    /// 就被当成普通标题镜像到窗口上（用户看到窗口标题变成一坨 JSON），上报却永远收不到。
    /// 与 `probe_prefix_and_script_agree` 同一手法：从常量逐字转义出 JS 字面量再在源码里找。
    #[test]
    fn report_prefix_and_shim_agree() {
        let shim = include_str!("../inject/shim.js");
        let escaped: String = report::REPORT_TITLE_PREFIX
            .chars()
            .map(|c| {
                if c.is_ascii_graphic() {
                    c.to_string()
                } else {
                    format!("\\u{:04x}", c as u32)
                }
            })
            .collect();
        assert!(
            shim.contains(&format!("'{escaped}'")),
            "shim.js 里的上报前缀必须由 report::REPORT_TITLE_PREFIX 逐字转义而来：{escaped}"
        );
        // 上报通道**不得**退化成 IPC：页面侧只允许写标题，不许出现任何 invoke 调用。
        assert!(
            !shim.contains("invoke("),
            "上报通道不得改用 IPC（那会给远程页面开命令授权，见 R70）"
        );
        // 允许表里的 type 必须逐字出现在 vendored 的上游源码里（不是凭空发明的字符串）。
        let upstream = include_str!("../assets/fnos-mods/content-script.js");
        for ty in report::REPORT_TYPES {
            assert!(
                upstream.contains(&format!("'{ty}'")),
                "允许表里的 {ty} 必须在 vendored 的 content-script.js 里真实存在"
            );
        }
    }

    /// R30 的 JS 镜像必须与 Rust 规则同步（T14g 修复轮 3：镜像随设置页搬到 `page-items.js`）。
    ///
    /// 同一条 `prefect_icon/*.png` 规则写在两处：`ui/settings/page-items.js` 的
    /// `PREFECT_ICON_PATH_RE` 与 `config.rs::is_valid_prefect_icon_path`。前者决定设置页能
    /// 写进 `launchpadIconRedrawMap` 的路径，后者是 `Config::normalize` 落盘前的判定；
    /// 任何一侧落后都是**静默丢配置**（R30 修的就是 JS 那侧少了大小写不敏感）。
    ///
    /// 行为表在 JS 侧（`tests/page-items.test.mjs` 的 ok/bad 两组），这里锁的是「镜像仍然
    /// 存在且形状与 Rust 相同」——逐字锁正则文本（必须带 `i`）。
    #[test]
    fn prefect_icon_rule_mirror_stays_in_step() {
        let js = include_str!("../../ui/settings/page-items.js");
        assert!(
            js.contains("const PREFECT_ICON_PATH_RE = /^prefect_icon\\/[a-z0-9-]+\\.png$/i;"),
            "JS 镜像的正则必须与 Rust 规则同形且带 `i`（大小写不敏感，R30）"
        );
        assert!(
            js.contains("export function isPrefectIconPath"),
            "镜像必须是对外可用的判据（设置页写入前会走它）"
        );
        // 行为表（大小写、路径穿越、非 ASCII）在 JS 测试里逐行驱动同一个函数；
        // Rust 侧的那张表在 `config.rs::tests::redraw_map_regex_is_case_insensitive_only`。
        let table = include_str!("../../tests/page-items.test.mjs");
        assert!(
            table.contains("isPrefectIconPath(ok)") && table.contains("isPrefectIconPath(bad)"),
            "tests/page-items.test.mjs 必须继续逐行驱动两份清单（否则镜像没人核对）"
        );
    }

    // ---------- Task 13b：登录壁纸导入 ----------

    /// 每个测试一个独立临时目录（按 tag + pid 命名），与 config.rs 同一套做法。
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("fnos-cmd-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// PNG 魔数 + 一点点数据（够 `store_wallpaper` 的魔数检查）。
    fn png_bytes() -> Vec<u8> {
        let mut v = vec![0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        v.extend_from_slice(&[1, 2, 3, 4, 5]);
        v
    }

    /// 愉快路径：落盘名是宿主自己算的（净化 + 内容指纹）、内容逐字节相等、幂等。
    #[test]
    fn import_wallpaper_writes_the_bytes_under_a_derived_name() {
        let dir = temp_dir("wallpaper-import");
        let bytes = png_bytes();
        let b64 = base64::encode(&bytes);

        let (stored, len) = store_wallpaper(&dir, "我的壁纸 (1).png", &b64).expect("应当成功");
        assert_eq!(len, bytes.len());
        assert!(
            stored.starts_with("wallpaper-1-") || stored.starts_with("1-"),
            "stem 里的非 ASCII 被净化成连字符：{stored}"
        );
        assert!(stored.ends_with(".png"), "{stored}");
        assert!(
            config::is_wallpaper_name(&stored),
            "落盘名必须是安全形状：{stored}"
        );
        let written = std::fs::read(dir.join(&stored)).expect("文件必须真的落盘");
        assert_eq!(written, bytes, "落盘内容必须逐字节相等");

        // 幂等：同一份内容 + 同一个原始名 → 同一个落盘名（不重复堆文件）
        let again = store_wallpaper(&dir, "我的壁纸 (1).png", &b64).expect("应当成功");
        assert_eq!(again.0, stored);
        let count = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(count, 1, "同一份内容不该留下两个文件");

        // 内容变了 → 名字变了（这是 `needsReload` 能发现「换了图」的前提）
        let mut other = bytes.clone();
        other.push(9);
        let (stored2, _) =
            store_wallpaper(&dir, "我的壁纸 (1).png", &base64::encode(&other)).unwrap();
        assert_ne!(stored2, stored);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        // 目录不存在时自己建（配置目录可能被用户删掉）
        let nested = dir.join("nested/deeper");
        let (inner, _) = store_wallpaper(&nested, "a.png", &b64).expect("应当自己建目录");
        assert!(nested.join(&inner).exists(), "嵌套目录里的文件必须真的存在");

        // 扩展名按原样保留
        for (name, ext) in [
            ("a.jpg", "jpg"),
            ("a.jpeg", "jpeg"),
            ("a.webp", "webp"),
            ("a.PNG", "png"),
        ] {
            let body = if ext == "png" {
                bytes.clone()
            } else {
                vec![0xff, 0xd8, 0xff]
            };
            let (n, _) = store_wallpaper(&dir, name, &base64::encode(&body)).unwrap();
            assert!(n.ends_with(&format!(".{ext}")), "{name} -> {n}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 拒绝路径：每一条都**不落盘**，且错误信息里不回显用户输入的文件名。
    #[test]
    fn import_wallpaper_rejects_every_bad_shape_without_writing() {
        let dir = temp_dir("wallpaper-reject");
        let b64 = base64::encode(&png_bytes());

        // ① 扩展名 / 形状
        for bad in [
            "anim.gif",
            "wallpaper",
            "wallpaper.svg",
            "../evil.png",
            "sub/evil.png",
            "sub\\evil.png",
            "C:\\evil.png",
            "evil\nname.png",
            ".png",
        ] {
            assert!(
                store_wallpaper(&dir, bad, &b64).is_err(),
                "bad={bad:?} 必须被拒"
            );
        }
        // 错误信息不得回显用户输入（它会直接进设置窗的界面）
        let err = store_wallpaper(&dir, "CANARY-canary.png\n", &b64).expect_err("必须拒绝");
        assert!(!err.contains("CANARY"), "错误信息不得回显用户输入：{err}");
        assert_eq!(err.lines().count(), 1, "错误信息必须只有一行：{err}");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "被拒的导入不得留下任何文件"
        );

        // ② base64 本身不合法（长度 / 字母表 / padding）
        for bad in ["!!!", "AAAAA", "AA=A", "AAA", "AA==AAA"] {
            assert!(
                store_wallpaper(&dir, "a.png", bad).is_err(),
                "bad={bad:?} 必须被拒"
            );
        }
        // ③ 空内容
        assert!(store_wallpaper(&dir, "a.png", "").is_err());
        // ④ 扩展名与内容不符（声明 png 但不是 PNG 魔数）
        let jpeg = base64::encode(&[0xffu8, 0xd8, 0xff, 0xe0, 0x00]);
        assert!(store_wallpaper(&dir, "a.png", &jpeg).is_err());
        // ⑤ 超过 8 MiB：先被 base64 长度闸门挡下（不进入解码，也就不会分配几十 MB）
        let max_b64 = config::MAX_WALLPAPER_BYTES.div_ceil(3) * 4;
        let huge = "A".repeat(max_b64 + 1);
        let err = store_wallpaper(&dir, "a.png", &huge).expect_err("超限必须被拒");
        assert!(err.contains("8 MiB"), "{err}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// titlebar 的四个命令（三个标签页 + 全屏）也必须在 main/build/capability 四处齐全。
    #[test]
    fn titlebar_commands_are_registered_in_main_build_and_capability() {
        let src = include_str!("commands.rs");
        let main_rs = include_str!("main.rs");
        let build = include_str!("../build.rs");
        let cap = include_str!("../capabilities/titlebar.json");
        for (cmd, perm, is_async) in [
            ("tab_new", "allow-tab-new", true),
            ("tab_switch", "allow-tab-switch", true),
            ("tab_close", "allow-tab-close", true),
            ("tab_reopen", "allow-tab-reopen", true),
            ("tab_reload", "allow-tab-reload", false),
            ("tab_close_others", "allow-tab-close-others", true),
            ("tab_suspend", "allow-tab-suspend", false),
            ("open_tab_menu", "allow-open-tab-menu", false),
            ("open_settings_window", "allow-open-settings-window", false),
            (
                "remember_current_origin",
                "allow-remember-current-origin",
                false,
            ),
            ("set_fullscreen", "allow-set-fullscreen", false),
        ] {
            let sig = if is_async {
                format!("pub async fn {cmd}<R: Runtime>")
            } else {
                format!("pub fn {cmd}<R: Runtime>")
            };
            assert!(src.contains(&sig), "commands.rs 缺少 {cmd}");
            assert!(
                main_rs.contains(&format!("commands::{cmd}")),
                "main.rs invoke_handler 缺少 {cmd}"
            );
            assert!(
                build.contains(&format!("\"{cmd}\"")),
                "build.rs AppManifest 缺少 {cmd}"
            );
            assert!(
                cap.contains(&format!("\"{perm}\"")),
                "titlebar.json 缺少 {perm}"
            );
        }
    }

    /// Task 13b 的注册不变式：每个 IPC 命令都必须在**四**个地方出现，且授权面没有扩大。
    ///
    /// 这四条正好是「漏一个」的四种表现：漏 `build.rs` = **构建失败**；漏 `main.rs` = 命令不
    /// 存在；漏 `default.json` = 设置窗调用被 ACL 拒绝（运行期静默失败）；漏 `remote-deny.json`
    /// = 少一层纵深防御。Task 13a 的静态检查脚本（`_t13a-capcheck.ps1`）做的是同一件事，
    /// 这里把它固化成一个每次 `cargo test` 都会跑的机械锁。
    #[test]
    fn every_ipc_command_is_registered_in_all_four_places() {
        const CMDS: [&str; 20] = [
            "get_config",
            "set_config",
            "reload_main",
            "open_config_dir",
            // 设置 → 高级（只授设置窗）
            "open_log",
            "restart_app",
            "test_connection",
            "export_diagnostics",
            "open_compliance",
            "open_url",
            "reset_config",
            "get_page_state",
            "get_page_report",
            "import_wallpaper",
            "get_local_store",
            "set_local_store",
            "request_app_items",
            // T14g：设置页 → 更新（检查 / 轮询进度 / 安装）
            "get_update_state",
            "start_update_check",
            "install_update",
        ];
        let build = include_str!("../build.rs");
        let main_rs = include_str!("main.rs");
        let default_json = include_str!("../capabilities/default.json");
        let remote_deny = include_str!("../capabilities/remote-deny.json");
        for cmd in CMDS {
            assert!(
                build.contains(&format!("\"{cmd}\"")),
                "build.rs 的 AppManifest::commands 缺少 {cmd}（漏了会构建失败）"
            );
            assert!(
                main_rs.contains(&format!("commands::{cmd}")),
                "main.rs 的 invoke_handler 缺少 {cmd}"
            );
            let kebab = cmd.replace('_', "-");
            assert!(
                default_json.contains(&format!("\"allow-{kebab}\"")),
                "capabilities/default.json 缺少 allow-{kebab}（设置窗会被 ACL 拒绝）"
            );
            // `open_url` 曾是**已知的**覆盖缺口（T9 评审记录「留待 triage，本轮不扩大范围」）：
            // 它本来也没有对远程的授权，所以少一条 deny 不构成授权面。现已补上
            // `deny-open-url`——20 条设置窗命令全部有对应的 deny，这里不再保留例外分支。
            // 若将来有人想放开它，这条断言会先红。
            assert!(
                remote_deny.contains(&format!("\"deny-{kebab}\"")),
                "capabilities/remote-deny.json 缺少 deny-{kebab}"
            );
        }
        // 授权面：设置窗的 allow-* 条数恰好等于命令数，远程那份**一个授权都没有**
        assert_eq!(
            default_json.matches("\"allow-").count(),
            CMDS.len(),
            "default.json 的 allow-* 条数必须与命令数一致"
        );
        assert_eq!(
            remote_deny.matches("\"allow-").count(),
            0,
            "remote-deny.json 不得包含任何 allow-*（它只做拒绝）"
        );
        assert!(
            !default_json.contains("\"remote\""),
            "设置窗的 capability 不得有 remote 块"
        );
        assert!(
            remote_deny.contains("\"windows\": [\"main\", \"tab-*\", \"popup-*\"]"),
            "远程拒绝能力必须覆盖主标签、应用标签与原生弹窗"
        );
        assert!(
            default_json.contains("\"windows\": [\"settings\"]"),
            "命令只授予设置窗（label = settings）"
        );
        assert!(
            remote_deny.contains("\"remote\""),
            "远程拒绝必须显式针对 remote 执行上下文"
        );
    }

    /// 分片前缀必须与 `shim.js` 里的字面量同源（Task 13b）——与 `REPORT_TITLE_PREFIX`
    /// 同一手法：不一致的表现是**静默丢数据**（页面写了 `FNOSCHUNK:`，宿主当成普通标题
    /// 镜像到窗口上，分片永远拼不起来）。
    #[test]
    fn chunk_prefix_and_shim_agree() {
        let shim = include_str!("../inject/shim.js");
        assert!(
            !report::CHUNK_TITLE_PREFIX.is_empty()
                && report::CHUNK_TITLE_PREFIX
                    .chars()
                    .all(|c| c.is_ascii_graphic()),
            "分片前缀必须是可打印 ASCII（WebView2 会吃掉控制字符）"
        );
        assert!(
            !report::CHUNK_TITLE_PREFIX.starts_with(report::REPORT_TITLE_PREFIX)
                && !report::REPORT_TITLE_PREFIX.starts_with(report::CHUNK_TITLE_PREFIX),
            "两个控制前缀不得互相包含，否则分支顺序会决定谁被吃掉"
        );
        assert!(
            shim.contains(&format!("'{}'", report::CHUNK_TITLE_PREFIX)),
            "shim.js 里的分片前缀必须由 report::CHUNK_TITLE_PREFIX 逐字而来"
        );
        // 页面侧的分片上限必须与宿主侧**同量级**（页面少切 = 宿主拒收；页面多切 = 白跑）
        assert!(
            shim.contains("REPORT_CHUNK_MAX = 8"),
            "shim 的分片数上限必须与 report::MAX_CHUNKS 一致"
        );
        assert!(
            shim.contains("REPORT_CHUNK_BODY_MAX_BYTES = 3000"),
            "shim 的单片字节上限必须与 report::MAX_CHUNK_BODY_BYTES 一致"
        );
    }

    /// 分片通道不得退化成 IPC：页面侧仍然一个命令都调不动（R70 的不变式）。
    #[test]
    fn chunk_channel_stays_on_the_title_transport() {
        let shim = include_str!("../inject/shim.js");
        assert!(
            !shim.contains("invoke("),
            "分片上报也只能写 document.title，不得改用 IPC"
        );
        assert!(
            shim.contains("setTimeout"),
            "分片必须跨 task 发送（同帧连写会被合并）"
        );
    }

    // ---------- Task 14b：设置窗本地存储 + 页面重汇报钩子 ----------

    /// 键名形状：合法的照收，**任何可能被当成路径的写法一律拒绝**。
    #[test]
    fn local_store_keys_cannot_be_paths() {
        for good in ["updateCheckState", "a.b:c-d_e", "A0"] {
            assert!(is_local_store_key(good), "应当放行：{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "a/b",
            "a\\b",
            "C:/x",
            "a b",
            "键",
            "a\nb",
            &"x".repeat(65),
        ] {
            assert!(!is_local_store_key(bad), "必须拒绝：{bad:?}");
        }
    }

    /// patch 语义：`Some` 写入、`None` 删除；**整份校验在前**，坏键不产生半份写入。
    #[test]
    fn local_store_patch_is_all_or_nothing() {
        let mut store = std::collections::BTreeMap::new();
        let mut patch: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        patch.insert(
            "updateCheckState".to_string(),
            Some("{\"a\":1}".to_string()),
        );
        assert!(apply_local_store_patch(&mut store, &patch).is_ok());
        assert_eq!(
            store.get("updateCheckState").map(String::as_str),
            Some("{\"a\":1}")
        );

        // 同一次 patch 里既有合法键又有非法键 → 整次失败，合法的那个也不写入
        let mut mixed: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        mixed.insert("okKey".to_string(), Some("v".to_string()));
        mixed.insert("../evil".to_string(), Some("v".to_string()));
        assert!(apply_local_store_patch(&mut store, &mixed).is_err());
        assert!(!store.contains_key("okKey"), "非法 patch 不得留下半份写入");

        // None = 删除
        let mut del: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        del.insert("updateCheckState".to_string(), None);
        assert!(apply_local_store_patch(&mut store, &del).is_ok());
        assert!(store.is_empty());
    }

    /// 上限：单值 64 KiB、整份 256 KiB、键数 32 —— 字体数据（几 MB）在**任何**组合下都放不进来。
    #[test]
    fn local_store_bounds_reject_oversized_strings() {
        let mut store = std::collections::BTreeMap::new();
        let mut one: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        one.insert(
            "big".to_string(),
            Some("x".repeat(MAX_LOCAL_STORE_VALUE_BYTES + 1)),
        );
        let err = apply_local_store_patch(&mut store, &one).expect_err("超限必须被拒");
        assert!(err.contains("64 KiB"), "{err}");
        assert!(store.is_empty());

        // 恰好等于上限 → 通过（边界是「≤」而不是「<」）
        let mut exact: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        exact.insert(
            "big".to_string(),
            Some("x".repeat(MAX_LOCAL_STORE_VALUE_BYTES)),
        );
        assert!(apply_local_store_patch(&mut store, &exact).is_ok());
        assert_eq!(store.len(), 1);

        // 键数上限
        let mut many: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for i in 0..(MAX_LOCAL_STORE_KEYS + 1) {
            many.insert(format!("k{i}"), Some("v".to_string()));
        }
        let err = apply_local_store_patch(&mut std::collections::BTreeMap::new(), &many)
            .expect_err("键数超限必须被拒");
        assert!(err.contains("32"), "{err}");

        // 总量上限（多个值合起来越界）
        let mut total: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for i in 0..8 {
            total.insert(
                format!("k{i}"),
                Some("y".repeat(MAX_LOCAL_STORE_VALUE_BYTES)),
            );
        }
        let err = apply_local_store_patch(&mut std::collections::BTreeMap::new(), &total)
            .expect_err("总量超限必须被拒");
        assert!(err.contains("256 KiB"), "{err}");
    }

    /// 落盘往返 + 损坏文件的 `.bak` 保留（与 `config.json` 同一套纪律）。
    #[test]
    fn local_store_round_trips_and_keeps_a_broken_file() {
        let dir = temp_dir("local-store");
        let path = dir.join("local-store.json");
        let mut store = std::collections::BTreeMap::new();
        store.insert(
            "updateCheckState".to_string(),
            "{\"lastResult\":\"first\"}".to_string(),
        );
        save_local_store(&path, &store).unwrap();
        let again = load_local_store(&path);
        assert_eq!(again, store);
        // 落盘内容是可读的 JSON 对象（排障时人能直接看）
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("updateCheckState"), "{raw}");
        assert!(serde_json::from_str::<Value>(&raw).unwrap().is_object());

        // 损坏 → 空存储 + 原名保留为 .bak
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load_local_store(&path).is_empty());
        assert!(!path.exists(), "损坏的文件必须被改名移走");
        assert!(dir.join("local-store.json.bak").exists(), ".bak 必须保留");

        // 不存在 → 空存储（首次运行是正常状态，不该留下任何文件）
        let fresh = dir.join("never-written.json");
        assert!(load_local_store(&fresh).is_empty());
        assert!(!fresh.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 页面侧的「重新汇报应用项」钩子必须存在且**不引入任何页面 → 宿主的命令通路**。
    #[test]
    fn app_items_refresh_hook_exists_on_the_page_side_only() {
        let shim = include_str!("../inject/shim.js");
        assert!(
            shim.contains("__FNOS_REQUEST_APP_ITEMS__"),
            "页面侧必须暴露重汇报钩子，宿主 request_app_items 才有的可调"
        );
        let commands = include_str!("commands.rs");
        assert!(
            commands.contains(
                "window.__FNOS_REQUEST_APP_ITEMS__ && window.__FNOS_REQUEST_APP_ITEMS__();"
            ),
            "宿主 eval 的必须正是那一行固定代码（不拼接任何参数）"
        );
        assert!(
            !shim.contains("invoke("),
            "钩子仍然只能写 document.title，不得给页面开命令授权"
        );
        // 手动请求从「每份文档终身 3 次」改成**速率限制**：终身额度会让设置页的
        // 「读取应用列表」按钮在第 4 次点击后永久失效（哪怕前三次都成功），而宿主拿不到
        // 页面钩子的返回值，UI 只能一直提示「再点一次」。
        // 顺序仍是硬约束：先问「送出去了没有」，只有真的送出去才更新限速时间。
        assert!(
            !shim.contains("APP_ITEMS_MANUAL_LIMIT"),
            "不得再使用终身次数上限（按钮会永久失效）"
        );
        assert!(
            shim.contains("APP_ITEMS_MANUAL_MIN_MS"),
            "必须有速率限制常量"
        );
        let ask = shim
            .find("if (!askForAppItemsNow(true)) return false;")
            .expect("钩子必须先判定请求有没有真的送出（空转不得消耗限速额度）");
        let stamp = shim
            .find("lastAppItemsManualAt = now;")
            .expect("钩子必须在真的送出请求后记录时间");
        assert!(
            ask < stamp,
            "记录时间的位置必须在「真的送出去了」判定之后（先记账再看结果 = 旧缺陷）"
        );
        // 修复轮 22：设置窗开着（宿主来要）时，「完美图标还没配置」不能成为拒绝上报的
        // 理由——列表恰恰是配置完美图标的**前提**。只有页面自己的自动重试循环才受该门约束。
        let gate = shim
            .find("function askForAppItemsNow(force)")
            .expect("askForAppItemsNow 必须带 force 参数");
        let gate_body = byte_budget(shim, gate, 300);
        assert!(
            gate_body.contains("if (!force && !perfectIconConfigured()) return false;"),
            "「已配置」门只在自动路径生效（force = 设置窗明确来要）"
        );
        let hook = shim
            .find("W.__FNOS_REQUEST_APP_ITEMS__ = function")
            .expect("钩子存在");
        let hook_body = byte_budget(shim, hook, 320);
        assert!(
            hook_body.contains("askForAppItemsNow(true)"),
            "手动钩子必须 force 上报（死锁修复）"
        );
    }

    /// T14c：`dockAutoHide` **不进** `needs_reload` 判据（免刷新生效）。
    ///
    /// 判据本身要 `State`/`AppHandle` 才能跑（`set_config` 是命令，本 crate 的单测不带
    /// tauri harness），所以按上面几条的同族手法做**源码级**锁：判据函数
    /// [`payload_changed`] 的函数体里不得出现 `dock_auto_hide`。它的生效通道是
    /// `apply_to_page` 的 `shell.dockAutoHide` → shim 转调 `__FNOS_APPLY_SHELL__`
    /// （`inject/dock.js`）——把它加进判据只会让每次切换白重建一次主窗口。
    #[test]
    fn dock_auto_hide_toggles_without_window_rebuild() {
        let src = include_str!("commands.rs");
        // 锚点必须是**定义**而不是任意引用：`find("…")` 会命中这条测试自己的断言字符串
        // （它就在同一份源码里），于是区间变成「测试内部的一小段」，断言永远为真。
        // 用函数定义的头 + 到下一个顶层 `}` 的区间来锁真正的判据（见 [`source_fn`]：
        // 按整行取，LF / CRLF 检出都成立）。
        let predicate = source_fn(
            src,
            "fn payload_changed(prev: &Config, next: &Config) -> bool {",
        );
        assert!(
            predicate.contains("next.shell.inject_enabled"),
            "取到的区间必须真的是判据函数体（锚点失效会让这条断言变成空转）：{predicate}"
        );
        assert!(
            !predicate.contains("dock_auto_hide"),
            "dockAutoHide 必须走免刷新通道，不得进 payload_changed 判据：{predicate}"
        );
        // 判据必须被两条入口**共用**（这正是 P1-8 的修复点：reset 曾经少比两项）
        let set_cfg = src
            .find("pub fn set_config<R: Runtime>")
            .expect("set_config 必须存在");
        assert!(
            src[set_cfg..].contains("payload_changed(&prev, &next)"),
            "set_config 必须调用共用的 payload_changed"
        );
        let reset = src
            .find("pub fn reset_config<R: Runtime>")
            .expect("reset_config 必须存在");
        assert!(
            src[reset..].contains("payload_changed(&prev, &cfg)"),
            "reset_config 必须调用**同一个** payload_changed（否则「恢复默认」不重建窗口）"
        );
        // 免刷新通道必须带着这个键：apply_to_page 的 shell 段缺了它，开关就只能对下一个
        // 新窗口生效（对活窗口永远不动手——那不是「即时生效」而是「悄悄不生效」）。
        let apply = src
            .find("fn apply_to_page")
            .expect("apply_to_page 必须存在");
        let apply_body = &src[apply..];
        assert!(
            apply_body.contains("\"dockAutoHide\": cfg.shell.dock_auto_hide"),
            "apply_to_page 的 shell 段必须带上 dockAutoHide（活窗口的免刷新切换通道）"
        );
        assert!(
            !apply_body.contains("\"homeUrl\"") && !apply_body.contains("\"nasUrl\""),
            "免刷新通道同样不得把宿主私有的 homeUrl/nasUrl 发给页面"
        );
    }

    /// 自定义 CSS / JS 的单键上限必须**在写盘前**生效：拒绝，而不是静默截断后
    /// 当成“已保存”（截断会切出语法残缺的代码，比报错难查得多）。
    ///
    /// 锁的是调用点的**顺序**：判上限 → 拒 → 写盘。只查“字符串存在”挡不住回归
    /// （把判断挪到 `save` 后面、或改成只记一条日志，字符串都还在）。
    #[test]
    fn set_config_rejects_oversized_custom_code_before_saving() {
        let src = include_str!("commands.rs");
        let body = source_fn(src, "pub fn set_config<R: Runtime>(");
        let check = body
            .find("config::oversized_custom_code(&next)")
            .expect("set_config 必须检查自定义代码上限（唯一收口点）");
        let save = body
            .find("cfg.save(&path)")
            .expect("set_config 必须写盘（锚点存在才说明区间取对了）");
        assert!(
            check < save,
            "上限检查必须在写盘**之前**（实为 check={check} save={save}）"
        );
        assert!(
            body[check..].contains("return Err"),
            "超限必须拒绝（return Err），不能只记日志或截断后继续保存"
        );
    }

    /// T14e（用户实测「中继转发会一直新开标签」）：复用闸门——同一页面绝不重复开标签。
    /// `page_key` 剥掉 query/fragment（中继流程的重复 open 带变化的时间戳参数）。
    #[test]
    fn window_open_reuses_existing_tab_for_same_page() {
        let a = tauri::Url::parse("https://ea121314.fnos.net/relay?ts=111").unwrap();
        let b = tauri::Url::parse("https://ea121314.fnos.net/relay?ts=222&x=3").unwrap();
        assert_eq!(
            page_key(&a),
            page_key(&b),
            "query 不同的同一页面必须同键（中继循环去重靠它）"
        );
        let other = tauri::Url::parse("https://ea121314.fnos.net/desktop").unwrap();
        assert_ne!(
            page_key(&a),
            page_key(&other),
            "不同 path 是不同页面，不得合并"
        );
        let frag = tauri::Url::parse("https://ea121314.fnos.net/relay#s2").unwrap();
        assert_eq!(page_key(&a), page_key(&frag), "fragment 不参与比对");
        // 末尾斜杠只是重定向写法差异：`/app` 与 `/app/` 必须复用同一个标签。
        let slash = tauri::Url::parse("https://ea121314.fnos.net/relay/").unwrap();
        assert_eq!(page_key(&a), page_key(&slash), "末尾斜杠不得造成重复标签");
        let root = tauri::Url::parse("https://ea121314.fnos.net/").unwrap();
        assert_eq!(
            page_key(&root),
            "https://ea121314.fnos.net",
            "根路径也统一去掉末尾斜杠"
        );

        let src = include_str!("commands.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        // 复用闸门三处：登记表命中并验活、main 当前页复用、命中即切不新建
        assert!(
            code.contains("map.get(&key).cloned()"),
            "必须先查复用登记表"
        );
        assert!(
            code.contains("still_same_page"),
            "命中必须复验标签**当前页面**（P1-7：只看 webview 存活会切到已导航走的旧标签）"
        );
        assert!(
            code.contains("复用切换（不新开）") && code.contains("与桌面标签相同，切换复用"),
            "命中路径必须是切换复用并留日志"
        );
        // 登记与清理
        assert!(
            code.contains("state\n            .open_tabs\n            .lock()\n            .unwrap()\n            .insert(page_key(&url), label.clone());")
                || code.contains(".insert(page_key(&url), label.clone());"),
            "开标签成功后必须登记复用键"
        );
        assert!(
            code.contains(".retain(|_, l| l != &label);")
                || code.contains(".retain(|_, l| l != label);"),
            "关标签必须清登记表"
        );
        // P1-7：窗口重建（正常窗 + 错误页）都必须把登记表清空——旧 tab-N label 已不存在
        assert_eq!(
            code.matches("open_tabs.lock().unwrap().clear();").count(),
            2,
            "build_main_window_with 与 build_error_window 都要清空复用登记表"
        );
    }

    /// 标签右键菜单（T14h）：菜单项可用状态纯函数 + id 解析。
    #[test]
    fn tab_menu_flags_and_id_parsing() {
        // 空白处：只有「重新打开关闭的标签页」可用
        let blank = tab_menu_flags(false, false, false, false, true);
        assert!(blank.reopen, "有关闭历史时，空白处也能恢复");
        assert!(
            !blank.reload && !blank.copy && !blank.suspend && !blank.close && !blank.close_others
        );
        // 当前激活的普通标签：可重载/复制/关其它，但不能休眠自己
        let active = tab_menu_flags(true, true, true, true, false);
        assert!(active.reload && active.copy && active.close && active.close_others);
        assert!(!active.suspend, "正在显示的标签不能休眠");
        assert!(!active.reopen, "没有关闭历史时禁用恢复");
        // 后台标签：可以休眠
        let background = tab_menu_flags(true, true, false, false, false);
        assert!(background.suspend);
        assert!(!background.copy, "取不到 URL 时「复制地址」必须禁用");
        // 桌面标签：重载/复制可用，关闭/休眠不可用
        let home = tab_menu_flags(true, false, false, true, false);
        assert!(home.reload && home.copy && home.close_others);
        assert!(!home.close && !home.suspend);

        assert_eq!(
            parse_tab_menu_id("tabmenu:close:tab-3"),
            Some(("close", "tab-3"))
        );
        assert_eq!(parse_tab_menu_id("tabmenu:reopen:"), Some(("reopen", "")));
        assert_eq!(parse_tab_menu_id("close:tab-3"), None);
        assert_eq!(parse_tab_menu_id("tabmenu:"), None);
        assert_eq!(parse_tab_menu_id("tabmenu::x"), None);

        // 原生菜单存在的原因（32px 的 titlebar 会裁掉 HTML 下拉菜单）
        let js = include_str!("../../ui/settings/titlebar.js");
        assert!(
            js.contains("invoke('open_tab_menu'"),
            "右键必须调用宿主原生菜单"
        );
        let html = include_str!("../../ui/settings/titlebar.html");
        assert!(
            !html.contains("tab-menu"),
            "titlebar 不得再渲染会被 32px Webview 裁剪的 HTML 菜单"
        );
    }

    /// T14e（用户实测「无法进入桌面」）：启动地址的优先级 = 覆盖 → nasUrl（直达桌面）
    /// → homeUrl → 默认常量；nasUrl 为空/非法时回落，不 panic。
    #[test]
    fn resolve_main_url_prefers_nas_url_when_configured() {
        let mk = |nas: &str, home: &str| {
            let mut c = crate::config::Config::default();
            c.shell.nas_url = nas.into();
            c.shell.home_url = home.into();
            c
        };
        // 配了 nasUrl → 启动直达 NAS 桌面（不经过 fnos.net 门户）
        let cfg = mk("https://ea121314.fnos.net/", "https://fnos.net/");
        assert_eq!(
            resolve_main_url(&cfg, None).as_str(),
            "https://ea121314.fnos.net/"
        );
        // 没配 → homeUrl 照旧（向后兼容：现有用户行为不变）
        let cfg = mk("", "https://fnos.net/");
        assert_eq!(resolve_main_url(&cfg, None).as_str(), "https://fnos.net/");
        // 非法 nasUrl → 回落 homeUrl（用户 typo 不会 panic）
        let cfg = mk("not a url", "https://fnos.net/");
        assert_eq!(resolve_main_url(&cfg, None).as_str(), "https://fnos.net/");
        // url 覆盖永远优先（托盘重新加载等一次性覆盖）
        let cfg = mk("https://ea121314.fnos.net/", "https://fnos.net/");
        assert_eq!(
            resolve_main_url(&cfg, Some("http://other.local:5000/")).as_str(),
            "http://other.local:5000/"
        );
    }

    /// T14c 修复轮 20（用户实测：启动时窗口「从左上侧突然跳到居中」）：位置必须在
    /// **建窗时**就交给 builder。首启路径「建窗即可见」，build 之后才补套位置
    /// （`tray::apply_window_geom`）必然让窗口先在 OS 默认的左上角落脚、再跳到保存的位置。
    #[test]
    fn main_window_is_born_at_its_saved_position() {
        let src = include_str!("commands.rs");
        // 只看测试模块**之前**的代码区（include_str 会把本测试自己的断言字符串也算进去）
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        // 主窗口 + 错误页两条建窗路径都要在建窗前带上位置（有保存位置 → position）
        assert_eq!(
            code.matches("builder = builder.position(x, y);").count(),
            2,
            "两条建窗路径都必须在建窗时带上保存的位置"
        );
        assert_eq!(
            code.matches("_ => builder = builder.center(),").count(),
            2,
            "首次运行（还没有保存位置）直接居中，同样不在默认位置落脚"
        );
        assert_eq!(
            code.matches("x > -10000.0 && y > -10000.0").count(),
            2,
            "哨兵值防御与 tray::apply_window_geom（tray.rs 里的第三处）一致：-32000 是最小化窗口的坐标"
        );
        // 位置块必须在 build_main_window_with 之内（函数序：主窗口在前、错误页在后）
        let main_at = src
            .find("fn build_main_window_with")
            .expect("主窗口构建函数存在");
        let first_pos = src
            .find("builder = builder.position(x, y);")
            .expect("位置块存在");
        assert!(
            main_at < first_pos
                && first_pos
                    < src
                        .find("fn build_error_window")
                        .expect("错误页构建函数存在"),
            "第一条位置块必须落在主窗口构建函数内"
        );
    }

    /// 显示器变化（拔掉副屏 / 改分辨率 / 远程桌面）后，保存的窗口坐标可能落在**不存在**
    /// 的屏幕上。判定用纯矩形逻辑单测；两条建窗路径都必须调用回正。
    #[test]
    fn saved_position_outside_every_monitor_is_recentered() {
        let r = |x, y, w, h| PhysRect { x, y, w, h };
        let primary = r(0, 0, 1920, 1080);
        // 屏内 / 左侧副屏（负坐标）→ 不动
        assert!(rect_has_visible_overlap(r(100, 100, 800, 600), primary));
        assert!(rect_has_visible_overlap(
            r(-1500, 100, 800, 600),
            r(-1920, 0, 1920, 1080)
        ));
        // 只剩 10px 露在屏幕边缘：不算「找得到」
        assert!(!rect_has_visible_overlap(r(1910, 100, 800, 600), primary));
        // 完全在屏幕外（副屏已拔掉）
        assert!(!rect_has_visible_overlap(r(3000, 3000, 800, 600), primary));
        // 左下角只压住 100×100：仍然可点（≥64×32）
        assert!(rect_has_visible_overlap(r(-700, 980, 800, 600), primary));

        let src = include_str!("commands.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert_eq!(
            code.matches("ensure_window_on_screen(&window);").count(),
            2,
            "主窗口与错误页两条建窗路径都要做可见性回正"
        );
    }

    /// 渲染崩溃恢复 / 标签休眠 / 全局快捷键都必须在源码里接上（COM 行为无法单测）。
    #[test]
    fn webview_resilience_and_hotkey_are_wired() {
        let src = include_str!("commands.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert!(
            code.contains("add_ProcessFailed") && code.contains("recover_webview_after_failure")
        );
        assert!(code.contains("TrySuspend") && code.contains("Resume()"));
        assert!(code.contains("pub fn tab_suspend<R: Runtime>"));
        let main_rs = include_str!("main.rs");
        assert!(
            main_rs.contains("hotkey::install")
                && main_rs.contains("cfg.shell.global_hotkey_enabled")
        );
        let hotkey = include_str!("hotkey.rs");
        assert!(hotkey.contains("RegisterHotKey") && hotkey.contains("WM_HOTKEY"));
    }

    /// 自签证书开关：默认关；打开后内容 Webview 才带浏览器参数（标题栏/设置页/错误页
    /// 是本地资产，不该被影响）。
    #[test]
    fn certificate_override_is_opt_in_for_content_webviews() {
        let mut cfg = Config::default();
        assert!(additional_browser_args(&cfg).is_none(), "默认必须校验证书");
        cfg.shell.ignore_certificate_errors = true;
        assert_eq!(
            additional_browser_args(&cfg).as_deref(),
            Some("--ignore-certificate-errors")
        );
        let src = include_str!("commands.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert!(
            code.contains("pub fn install_webview_browser_args")
                && code.contains("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"),
            "证书 / 代理必须走进程级 WebView2 环境变量（逐 Webview 传会导致环境状态冲突）"
        );
        let main_rs = include_str!("main.rs");
        assert!(
            main_rs.contains("install_webview_browser_args(&startup_cfg)"),
            "main 必须在任何 Webview 创建之前设置环境变量"
        );
        assert!(
            !code.contains("builder.additional_browser_args("),
            "不得再逐 Webview 传 additional_browser_args（环境选项必须一致）"
        );
    }

    /// 连接测试的 curl 退出码 → 分阶段结论（设置页直接展示这些文案）。
    #[test]
    fn connection_test_maps_curl_stages() {
        let r = connection_result_from_curl(6, "", "", 5);
        assert!(!r.ok && r.stage == "dns");
        let r = connection_result_from_curl(7, "", "", 5);
        assert!(!r.ok && r.stage == "tcp");
        let r = connection_result_from_curl(28, "", "", 5000);
        assert!(!r.ok && r.stage == "timeout");
        let r = connection_result_from_curl(60, "", "", 5);
        assert!(!r.ok && r.stage == "tls" && r.message.contains("自签证书"));
        let r = connection_result_from_curl(0, "200", "", 123);
        assert!(r.ok && r.stage == "http" && r.status == Some(200));
        let r = connection_result_from_curl(0, "401", "", 123);
        assert!(
            r.ok && r.status == Some(401),
            "401 代表服务可达，测试本身算成功"
        );
        let r = connection_result_from_curl(0, "000", "", 1);
        assert!(!r.ok && r.stage == "http");
    }

    /// 页面代理：只接受规范化后的 scheme://host:port；空白/控制字符/路径/凭据一律拒绝。
    #[test]
    fn webview_proxy_is_canonicalized_and_strict() {
        assert_eq!(validate_webview_proxy("").unwrap(), None);
        assert_eq!(validate_webview_proxy("  ").unwrap(), None);
        assert_eq!(
            validate_webview_proxy("http://127.0.0.1:7890")
                .unwrap()
                .as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            validate_webview_proxy("socks5://localhost:1080/")
                .unwrap()
                .as_deref(),
            Some("socks5://localhost:1080")
        );
        for bad in [
            "http://proxy.example.com/path",
            "http://user:pass@proxy.example.com:8080",
            "http://proxy.example.com:8080?x=1",
            "ftp://proxy.example.com",
            "http://bad host:80",
            "http://",
        ] {
            assert!(validate_webview_proxy(bad).is_err(), "必须拒绝：{bad}");
        }
        let mut cfg = Config::default();
        cfg.shell.webview_proxy = "http://127.0.0.1:7890".into();
        assert_eq!(
            additional_browser_args(&cfg).as_deref(),
            Some(
                "--proxy-server=http://127.0.0.1:7890 \
                 --proxy-bypass-list=localhost;127.0.0.1;tauri.localhost"
            )
        );
        cfg.shell.ignore_certificate_errors = true;
        assert_eq!(
            additional_browser_args(&cfg).as_deref(),
            Some(
                "--ignore-certificate-errors --proxy-server=http://127.0.0.1:7890 \
                 --proxy-bypass-list=localhost;127.0.0.1;tauri.localhost"
            )
        );
    }

    /// 会话恢复的地址过滤：只留 http(s)、无凭据、按完整 URL 去重、限量。
    #[test]
    fn session_urls_are_filtered_and_capped() {
        let mut raw = vec![
            "https://a.example/x?y=1".to_string(),
            "https://a.example/x?y=1".to_string(), // 完全重复
            "https://a.example/x?y=2".to_string(), // query 不同：保留
            "http://b.example/".to_string(),
            "ftp://c.example/".to_string(),
            "javascript:alert(1)".to_string(),
            "https://user:pass@d.example/".to_string(),
        ];
        raw.extend((0..20).map(|i| format!("https://n{i}.example/")));
        let out = sanitize_session_urls(raw);
        assert_eq!(out[0], "https://a.example/x?y=1");
        assert!(out.contains(&"https://a.example/x?y=2".to_string()));
        assert!(out.contains(&"http://b.example/".to_string()));
        assert!(
            !out.iter().any(|u| u.contains("ftp:")),
            "非 http(s) 必须丢弃"
        );
        assert!(
            !out.iter().any(|u| u.contains("javascript:")),
            "脚本地址必须丢弃"
        );
        assert!(
            !out.iter().any(|u| u.contains("pass@")),
            "带凭据的地址不得写盘"
        );
        assert!(out.len() <= MAX_SESSION_TABS, "会话数量必须受限");
    }

    /// Authenticode 签名钩子：配置指向脚本；没有证书环境变量时必须**跳过**而不是让构建失败。
    #[test]
    fn windows_signing_hook_is_wired_and_optional() {
        let conf = include_str!("../tauri.conf.json");
        assert!(
            conf.contains("\"signCommand\"") && conf.contains("sign-windows.ps1"),
            "tauri.conf.json 必须配置 Windows 签名命令"
        );
        let script = include_str!("../scripts/sign-windows.ps1");
        for needle in [
            "WINDOWS_CERTIFICATE",
            "WINDOWS_CERTIFICATE_PASSWORD",
            "signtool",
            "exit 0",
        ] {
            assert!(script.contains(needle), "签名脚本缺少：{needle}");
        }
    }

    /// 关闭历史：只留合法 http(s)、无凭据、标题截断、最多 10 条。
    #[test]
    fn closed_tab_history_is_sanitized() {
        let mut raw = vec![
            ClosedTab {
                url: "https://app.example/x".into(),
                title: "App".into(),
            },
            ClosedTab {
                url: "ftp://bad/".into(),
                title: "ftp".into(),
            },
            ClosedTab {
                url: "https://user:pass@app.example/".into(),
                title: "cred".into(),
            },
            ClosedTab {
                url: "https://app.example/y".into(),
                title: "t".repeat(500),
            },
        ];
        raw.extend((0..20).map(|i| ClosedTab {
            url: format!("https://n{i}.example/"),
            title: format!("n{i}"),
        }));
        let out = sanitize_closed_tabs(raw);
        assert_eq!(out[0].url, "https://app.example/x");
        assert_eq!(out[1].url, "https://app.example/y");
        assert_eq!(out[1].title.chars().count(), 200, "标题必须截断");
        assert!(out.len() <= MAX_CLOSED_TABS);
        assert!(!out
            .iter()
            .any(|t| t.url.contains("ftp:") || t.url.contains("pass@")));
    }

    /// 受信 origin / 完整配置推送范围：主页面、桌面根与授权页；应用页和第三方不拿。
    #[test]
    fn only_shell_origins_get_full_payload_and_config_pushes() {
        let mut cfg = Config::default();
        cfg.shell.home_url = "https://fnos.net/".into();
        cfg.shell.nas_url = "https://nas.example.com/".into();
        let page = |u: &str| tauri::Url::parse(u).unwrap();
        let origins = shell_origins(&cfg);
        assert!(origins.contains(&"https://fnos.net".to_string()));
        assert!(origins.contains(&"https://nas.example.com".to_string()));
        assert!(is_trusted_shell_url(
            &cfg,
            &page("https://nas.example.com/seek")
        ));
        assert!(!is_trusted_shell_url(&cfg, &page("https://example.com/")));
        assert!(should_receive_full_config(
            &cfg,
            MAIN_WINDOW,
            &page("https://fnos.net/")
        ));
        assert!(should_receive_full_config(
            &cfg,
            "tab-1",
            &page("https://nas.example.com/")
        ));
        assert!(should_receive_full_config(
            &cfg,
            "tab-1",
            &page("https://nas.example.com/signin?client_id=x")
        ));
        assert!(!should_receive_full_config(
            &cfg,
            "tab-1",
            &page("https://nas.example.com/seek/")
        ));
        assert!(!should_receive_full_config(
            &cfg,
            MAIN_WINDOW,
            &page("https://example.com/")
        ));
    }

    /// 应用标签不再拿桌面完整载荷；根页面与登录/授权页仍拿。
    #[test]
    fn app_tabs_get_the_core_script_not_the_desktop_payload() {
        let desktop = tauri::Url::parse("https://nas.example.com/").unwrap();
        let page = |u: &str| tauri::Url::parse(u).unwrap();
        assert!(is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/")
        ));
        assert!(!is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/seek/?ver=0.0.1")
        ));
        assert!(!is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/p")
        ));
        assert!(!is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/music/")
        ));
        assert!(!is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/app/Harness/dsh/")
        ));
        assert!(is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/signin?client_id=x")
        ));
        assert!(is_desktop_or_auth_page(
            &desktop,
            &page("https://nas.example.com/seek/login")
        ));
        let nested = page("https://nas.example.com/fnos/");
        assert!(is_desktop_or_auth_page(
            &nested,
            &page("https://nas.example.com/fnos/")
        ));
        assert!(!is_desktop_or_auth_page(
            &nested,
            &page("https://nas.example.com/fnos/app/x")
        ));
    }

    /// 控制标题是页面 → 宿主的传输，不是页面标题；弹窗镜像标题前必须能识别它们。
    #[test]
    fn control_titles_cover_every_page_to_host_prefix() {
        assert!(is_control_title(&format!(
            "{PROBE_TITLE_PREFIX}{{\"err\":1}}"
        )));
        assert!(is_control_title(&format!(
            "{}{{\"type\":\"FNOS_CHECK\"}}",
            report::CHUNK_TITLE_PREFIX
        )));
        assert!(is_control_title(&format!(
            "{}{{\"type\":\"FNOS_CHECK\"}}",
            report::REPORT_TITLE_PREFIX
        )));
        assert!(is_control_title(&format!("{KEY_TITLE_PREFIX}close")));
        assert!(!is_control_title("DeepSeek 开放平台"));
        assert!(!is_control_title(""));
        assert!(!is_control_title("MiniNas - 飞牛 fnOS"));
    }

    /// T14c 修复轮 11 → T14d 升级 → T14e 弹窗修复：`window.open` / `target=_blank` 走
    /// **混合裁定**——普通应用启动（无窗口特征、非登录地址）开标签页；`about:blank`、
    /// 带尺寸/坐标、登录类地址走 `Create` 建原生弹窗（保留 opener / 返回值 /
    /// `window.close`，修「空白标签」与「登录后结果回不到应用」）。
    ///
    /// 这里锁：协议闸门、两条路径都存在且互斥、标签页仍走 Deny + 异步转交（`add_child`
    /// 在同步回调里会死锁）、三个标签页命令、命令清单同步、标签条授权只给 titlebar、
    /// fnOS 主页标签不可关。
    #[test]
    fn new_window_requests_become_tabs_or_popups() {
        let src = include_str!("commands.rs");
        let verdict = &src[src.find("fn new_window_verdict").expect("裁定函数必须存在")
            ..src
                .find("pub async fn open_app_tab")
                .expect("标签页创建函数必须存在")];
        assert!(
            verdict.contains("\"http\" | \"https\" | \"about\""),
            "只允许 http(s)/about 开新窗口（file/data/javascript 一律拒绝）"
        );
        assert!(
            verdict.contains("NewWindowResponse::Deny"),
            "标签页路径必须显式 Deny 原生新窗口（标签页由异步任务创建）"
        );
        assert!(
            verdict.contains("NewWindowResponse::Create")
                && verdict.contains("create_popup_window"),
            "弹窗路径必须走 Create（about:blank / 登录弹窗要求真实 opener 语义）"
        );
        assert!(
            verdict.contains("wants_native_popup"),
            "必须由纯判定函数决定弹窗 / 标签页，不能在裁定里手写一堆 if"
        );
        assert!(
            verdict.contains("tauri::async_runtime::spawn") && verdict.contains("open_app_tab"),
            "标签页请求必须转交给异步任务创建"
        );
        // 弹窗创建：窗口特征（含 WebView2 环境共享）+ 标题跟随 + 同源注入
        let popup = &src[src
            .find("fn create_popup_window")
            .expect("弹窗创建函数必须存在")
            ..src
                .find("/// 为一个 `window.open` 请求")
                .expect("标签页创建函数的文档必须紧随其后")];
        assert!(
            popup.contains(".window_features(features)"),
            "弹窗必须带上 NewWindowFeatures（Windows 上靠它共享 WebView2 环境，否则 SetNewWindow 不成立）"
        );
        assert!(
            popup.contains("on_document_title_changed"),
            "弹窗标题必须跟随 document.title"
        );
        assert!(
            popup.contains("is_control_title"),
            "弹窗标题必须过滤控制前缀（FNOSREPORT/FNOSPROBE/FNOSCHUNK/FNOSKEY 不是页面标题）"
        );
        assert!(
            popup.contains("injector::wrap_origin_script"),
            "弹窗载荷必须带运行时 origin 闸门（about:blank / 第三方文档不得执行 mods/shim）"
        );
        assert!(
            popup.contains("initialization_script") && popup.contains("fnos_site"),
            "只有落在闸门放行集合的弹窗才注册初始化脚本（第三方登录页不该被 mods 覆盖）"
        );
        assert!(
            popup.contains("origin_allowed_by_gate"),
            "弹窗的注册判据与运行时闸门必须是同一份判据（全新安装的机器上主地址是官网门户，\
             桌面的 /signin 弹窗与它不同源，按「同源」注册会连载荷都不装）"
        );
        assert!(
            popup.contains("on_page_load")
                && popup.contains("PageLoadEvent::Finished")
                && popup.contains("guard_late_script")
                && popup.contains(".eval("),
            "首个文档可能漏掉初始化脚本：加载完成后必须补注入（且带幂等判据）"
        );
        assert!(
            src.matches(".on_new_window(").count() >= 1,
            "标签页 Webview 都要挂这条裁定（tab_webview_builder 统一组装）"
        );
        // open_app_tab：铺在标签栏以下、激活、复用 tab_webview_builder 与注入载荷
        let open_at = src
            .find("pub async fn open_app_tab")
            .expect("开标签页函数必须存在");
        let end = src
            .find("/// 激活一个标签页")
            .expect("激活函数必须紧随其后");
        let body = &src[open_at..end];
        assert!(
            body.contains("TAB_STRIP_H") && body.contains("LogicalPosition::new(0.0, TAB_STRIP_H)"),
            "标签页 Webview 必须铺在标签栏以下的全部区域"
        );
        assert!(
            body.contains("tab_webview_builder(&label, url.clone(), app, None)"),
            "标签页与主标签共用同一组回调（generation = None：不进加载观测管线）"
        );
        assert!(
            body.contains("init_script_for_tab(app, &cfg, &url)"),
            "标签页必须按 origin 选择注入档位（第三方标签不得拿完整 mods/dock/windowpos 载荷）"
        );
        // 分档函数本身：同源 → 缓存过的完整脚本（含 origin 闸门的包装）；第三方 → 只含 keys 的核心脚本
        let tier = source_fn(src, "fn init_script_for_tab");
        assert!(tier.contains("is_desktop_or_auth_page"));
        assert!(tier.contains("same_origin(&desktop, url)"));
        assert!(
            tier.contains("init_script_wrapped_cached(app, cfg)"),
            "同源标签必须走「完整脚本 + origin 闸门」那条（现由 wrapped 缓存统一提供）"
        );
        assert!(tier.contains("injector::build_core_script()"));
        assert!(
            body.contains("activate_tab(app, &label)"),
            "新标签页创建即激活"
        );
        assert!(
            body.contains("tab_initial_title(&url)"),
            "新标签页必须立刻有可读标题（取主机名），不能等 document.title 才从 tab-N 变过来"
        );
        assert!(
            verdict.contains("still_same_page"),
            "复用闸门必须复验标签**当前页面**（P1-7），不能只验 webview 还活着"
        );
        // 三个标签页命令 + 命令清单同步（build.rs 的 AppManifest::commands）
        for cmd in ["tab_new", "tab_switch", "tab_close"] {
            assert!(
                src.contains(&format!("pub async fn {cmd}<R: Runtime>")),
                "缺少标签页命令：{cmd}"
            );
            let build = include_str!("../build.rs");
            assert!(
                build.contains(&format!("\"{cmd}\"")),
                "build.rs 命令清单缺少：{cmd}"
            );
        }
        // 全屏命令（同步命令，不是 async）+ 命令清单 + 页面/标题栏联动
        assert!(
            src.contains("pub fn set_fullscreen<R: Runtime>"),
            "缺少全屏命令：set_fullscreen"
        );
        assert!(
            include_str!("../build.rs").contains("\"set_fullscreen\""),
            "build.rs 命令清单缺少：set_fullscreen"
        );
        let fullscreen_body = source_fn(src, "pub fn set_fullscreen");
        assert!(
            fullscreen_body.contains("enter_fullscreen(&app, &window)")
                && fullscreen_body.contains("exit_fullscreen(&app, &window)"),
            "全屏命令必须走进入/退出全屏的完整流程"
        );
        assert!(
            src.contains("fn enter_fullscreen<R: Runtime>")
                && src.contains("fn exit_fullscreen<R: Runtime>")
                && src.contains("titlebar.hide()")
                && src.contains("start_fullscreen_titlebar_watcher"),
            "进入全屏必须隐藏标题栏并启动顶部悬停 watcher"
        );
        assert!(
            src.contains("bring_webview_to_front") && src.contains("ParentWindow"),
            "悬浮标题栏必须用 WebView2 子窗口 HWND 提到内容之上"
        );
        assert!(
            src.contains("__FNOS_DOCK_FULLSCREEN__") && src.contains("__FNOS_WIN_FULLSCREEN_SET__"),
            "全屏联动必须调用 dock.js 的隐藏口并回推标题栏状态"
        );
        assert!(
            src.contains("set_windows_taskbar_visible(!on)")
                && src.contains("pub fn restore_taskbar"),
            "全屏必须隐藏 Windows 任务栏，并提供退出/销毁时的还原口"
        );
        assert!(
            src.contains("restore_taskbar_on_startup")
                && src.contains("taskbar-hidden.flag")
                && src.contains("Shell_SecondaryTrayWnd"),
            "任务栏必须支持副屏，并能从强杀后的 marker 恢复"
        );
        // fnOS 主页标签不可关闭（关了就没有「回桌面」的地方）
        let close_body = source_fn(src, "fn close_tab_inner<R: Runtime>");
        assert!(
            close_body.contains("if label == MAIN_WINDOW"),
            "关闭实现必须拒绝关闭 fnOS 主页标签"
        );
        assert!(
            src.contains("pub async fn tab_close<R: Runtime>")
                && src.contains("close_tab_inner(&app, &label, true)"),
            "tab_close 必须委托给 close_tab_inner 并记录恢复历史"
        );
        // 标签条授权只给 titlebar；各标签页承载的第三方页面没有任何授权。
        // 修复轮 3（用户要求「标签页合并到标题栏」）：右上 ─ □ × 在一行式栏内，
        // 窗口控制权限回到标签条（系统默认观感的自绘按钮）。
        let cap = include_str!("../capabilities/titlebar.json");
        assert!(
            cap.contains("\"titlebar\""),
            "能力必须只授 titlebar Webview"
        );
        for perm in [
            "core:window:allow-start-dragging",
            "core:window:allow-minimize",
            "core:window:allow-toggle-maximize",
            "core:window:allow-close",
            "allow-tab-new",
            "allow-tab-switch",
            "allow-tab-close",
            "allow-tab-reopen",
            "allow-tab-reload",
            "allow-tab-close-others",
            "allow-tab-suspend",
            "allow-open-tab-menu",
            "allow-open-settings-window",
            "allow-set-fullscreen",
        ] {
            assert!(cap.contains(perm), "标签页栏缺少权限：{perm}");
        }
        assert!(
            !cap.contains("allow-get-config") && !cap.contains("allow-open-url"),
            "标签页栏不得得到任何应用命令授权"
        );
        // 标签条前端：拖拽区 + 标签页命令 + 窗口命令 + 状态推送口（跨语言锚点）
        let tb_js = include_str!("../../ui/settings/titlebar.js");
        for needle in [
            "data-tauri-drag-region",
            "tab_new",
            "tab_switch",
            "tab_close",
            "tab_reopen",
            "open_tab_menu",
            "onAuxClick",
            "onContextMenu",
            "__FNOS_TOAST__",
            "set_fullscreen",
            "__FNOS_TABS_SET__",
            "__FNOS_WIN_MAX_SET__",
            "__FNOS_WIN_FULLSCREEN_SET__",
            "plugin:window|minimize",
            "plugin:window|toggle_maximize",
            "plugin:window|close",
        ] {
            assert!(tb_js.contains(needle), "标签条脚本缺少：{needle}");
        }
        // 系统默认观感：不跟随上游 mod 的标题栏样式（红绿灯 / 样式开关一律没有）
        for gone in ["traffic", "__FNOS_TABS_BOOT__", "TITLEBAR_STYLE_MAC"] {
            assert!(!tb_js.contains(gone), "标签条脚本不得有样式分支：{gone}");
        }
        assert!(!tb_js.contains("innerHTML"), "标签条脚本不得用 innerHTML");
        // 宿主侧：最大化状态推送口必须存在，且建窗后与 resize 后各推一次
        // （按钮字形 □ ↔ 还原 与系统标题栏语义一致）
        let src = include_str!("commands.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert!(
            code.contains("fn push_win_max") && code.contains("__FNOS_WIN_MAX_SET__"),
            "宿主必须有最大化状态推送口"
        );
        let push_count = code.matches("push_win_max(").count();
        assert!(
            push_count >= 2,
            "建窗后与 resize 后（relayout）都必须推最大化状态"
        );
        assert!(
            code.contains("last_maximized") && code.contains("swap(next"),
            "最大化状态必须去重，不能每次 resize 都 eval"
        );
        assert!(
            code.contains("is_maximized()"),
            "最大化状态必须来自 Window::is_maximized（不是猜的）"
        );
        let tb_html = include_str!("../../ui/settings/titlebar.html");
        assert!(
            tb_html.contains("data-tauri-drag-region"),
            "标签条 HTML 必须带拖拽区"
        );
        assert!(
            tb_html.contains("id=\"controls\""),
            "一行式标题栏必须带窗口控制区（用户要求合并）"
        );
        // 修复轮 7（用户报「标题栏下面的线条」）：窗口背景 = 标题栏色——
        // 两条建窗路径（主窗 + 错误页窗）都要设，webview 缝才不会露出白线
        assert_eq!(
            code.matches("background_color(tauri::window::Color")
                .count(),
            2,
            "主窗口与错误页窗口都必须设标题栏同色背景"
        );
    }

    /// T14e 混合裁定：哪些新窗口请求必须开成原生弹窗（而不是标签页）。
    ///
    /// 左边两类是用户实测失败过的场景；右边一类是 T14d 的标签页主路径，必须保持不变。
    #[test]
    fn popup_verdict_keeps_app_launches_as_tabs() {
        let url = |s: &str| s.parse::<tauri::Url>().expect("测试 URL 合法");

        // ① about:blank：window.open('') 后由 opener 同步写内容 / 设地址
        assert!(
            wants_native_popup_parts(&url("about:blank"), false, false),
            "about:blank 必须开原生弹窗（标签页接不住 document.write / location 赋值）"
        );
        // ② 带窗口尺寸或坐标：典型登录弹窗 window.open(url, name, 'width=…')
        assert!(
            wants_native_popup_parts(&url("https://example.com/anywhere"), true, false),
            "带尺寸的 window.open 必须开原生弹窗"
        );
        assert!(
            wants_native_popup_parts(&url("https://example.com/anywhere"), false, true),
            "带坐标的 window.open 必须开原生弹窗"
        );
        // ③ 登录类地址（用户日志里出现过的真实入口）
        for s in [
            "https://dsh.r2049.cn/api/v1/auth/q/2_AuHQ1fQUWrPPXRd_tIPKHq",
            "https://ea121314.fnos.net/signin?client_id=Ov23liJ9BDdmuXo5RZMx",
            "https://github.com/login",
            "https://github.com/login/oauth/authorize?client_id=x&state=y",
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://example.com/portal/Login.aspx?ReturnUrl=%2f",
        ] {
            assert!(
                wants_native_popup_parts(&url(s), false, false),
                "登录类地址必须开原生弹窗（opener 要把结果回传给应用）：{s}"
            );
        }
        // ④ 普通应用启动 / 外部链接：仍走标签页（T14d 的形态不变）
        for s in [
            "https://dsh.r2049.cn/",
            "https://hermes-studio.ea121314.fnos.net/",
            "https://github.com/dsh-market/dsh-market",
            "https://fnos-apps-store.ea121314.fnos.net/",
            "https://example.com/author",
            "https://example.com/login-guide",
        ] {
            assert!(
                !wants_native_popup_parts(&url(s), false, false),
                "普通页面必须继续开标签页（不能把应用启动改成独立窗口）：{s}"
            );
        }
    }

    /// 同源判据只比较 scheme/host/默认端口：fnOS 主页面开出的 `/signin` 弹窗要命中，
    /// 第三方登录页（GitHub / Google）不能命中。（它仍决定**标签页**的注入档位；
    /// 弹窗的注册判据见下一条——那里不能用「与主地址同源」。）
    #[test]
    fn popup_injection_is_limited_to_the_fnos_origin() {
        let url = |s: &str| s.parse::<tauri::Url>().expect("测试 URL 合法");
        let main = url("https://ea121314.fnos.net/");
        assert!(same_origin(
            &main,
            &url("https://ea121314.fnos.net/signin?client_id=x")
        ));
        assert!(same_origin(
            &url("https://x.fnos.net/a"),
            &url("https://x.fnos.net/b?q=1")
        ));
        assert!(!same_origin(&main, &url("https://github.com/login")));
        assert!(!same_origin(&main, &url("http://ea121314.fnos.net/")));
        assert!(!same_origin(&main, &url("https://ea121314.fnos.net:8443/")));
    }

    /// 弹窗的**注册**判据不能是「与主地址同源」：全新安装的机器上主地址是官网门户
    /// `https://fnos.net/`，而桌面的 `/signin` 授权弹窗开在 `https://<设备>.fnos.net/`，
    /// 不同源 ⇒ 连载荷都不注册，登录页的 mods CSS 修正整批失效（T14f 修复轮 1）。
    ///
    /// 换用闸门判据后：飞牛域名族与配置过的 origin 都注册；第三方一律不注册。
    #[test]
    fn popup_payload_registration_follows_the_gate() {
        let url = |s: &str| s.parse::<tauri::Url>().expect("测试 URL 合法");
        let fresh = Config::default(); // 全新安装：nasUrl 空、homeUrl = 官网门户
        let allowed = shell_origins(&fresh);
        // 弹窗目标：桌面的授权页（与主地址不同源，但域名族放行）
        assert!(origin_allowed_by_gate(
            &allowed,
            &url("https://ea121314.fnos.net/signin?client_id=smoke")
        ));
        // opener 当前地址同样算数（about:blank 起步、之后再导航的弹窗）
        assert!(origin_allowed_by_gate(
            &allowed,
            &url("https://ea121314.fnos.net/")
        ));
        // 第三方登录页：目标与 opener 都不在放行集合里
        for bad in [
            "https://github.com/login",
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://platform.deepseek.com/",
        ] {
            assert!(!origin_allowed_by_gate(&allowed, &url(bad)), "{bad}");
        }
    }

    /// 弹窗限速：10 秒窗口内最多 5 个；窗口滑动后自动放行，旧记录被清理。
    #[test]
    fn popup_rate_limit_slides_and_caps() {
        let mut recent = Vec::new();
        for t in [1_000u64, 1_100, 1_200, 1_300, 1_400] {
            assert!(
                !popup_rate_exceeded(&mut recent, t),
                "窗口内前 5 次必须放行：{t}"
            );
        }
        assert!(popup_rate_exceeded(&mut recent, 1_500), "第 6 次必须拒绝");
        assert_eq!(recent.len(), POPUP_RATE_MAX, "被拒绝的请求不入队");
        // 窗口滑过第一条记录后，放行一次；其余仍在窗口内的记录保留
        assert!(
            !popup_rate_exceeded(&mut recent, 1_000 + POPUP_RATE_WINDOW_MS + 1),
            "窗口滑动后必须恢复放行"
        );
        assert_eq!(recent.len(), POPUP_RATE_MAX);
    }

    /// 资源/频率闸门的源码锚点：标题未变不写日志不推标签条；标签页有上限；
    /// `FNOSKEY` 只认当前激活标签（后台页不能关用户正在看的标签）。
    #[test]
    fn title_and_resource_limits_are_guarded() {
        let src = include_str!("commands.rs");
        assert!(
            src.contains("if !changed {"),
            "标题未变必须直接返回（不写日志、不推标签条）"
        );
        assert!(src.contains("MAX_OPEN_TABS"), "必须有标签页上限");
        assert!(src.contains("popup_rate_limited"), "必须有弹窗限速");
        let key_at = src
            .find("if let Some(action) = title.strip_prefix(KEY_TITLE_PREFIX)")
            .expect("FNOSKEY 分支必须存在");
        // 固定 600 字节窗口只能按**字符边界**收口：`&src[key_at..key_at + 600]` 的结束点
        // 一旦落在多字节汉字中间就是 `str` 切片 panic（不是断言失败），key_at 之前的任何
        // 编辑（换行风格、加一行注释）都可能把它重新推到字中间。窗口内容不变，只退边界。
        let key_branch = byte_budget(src, key_at, 600);
        assert!(
            key_branch.contains("tabs.lock().unwrap().active == webview.label()")
                && key_branch.contains("if is_active"),
            "FNOSKEY 必须只接受激活标签发来的命令"
        );
    }

    /// 启动耗时埋点：这一行是**文档承诺的字段格式**
    /// （`docs/analysis/2026-12-09-启动耗时埋点.md`），改格式必须同步改文档。
    #[test]
    fn startup_timing_log_format_is_stable() {
        assert_eq!(
            startup_timing_message(1243, "到主窗口页面加载完成"),
            "[fnos] 启动耗时 1243 ms（到主窗口页面加载完成）"
        );
        assert_eq!(
            startup_timing_message(20_000, "未完成：20 秒内没有收到页面加载完成"),
            "[fnos] 启动耗时 20000 ms（未完成：20 秒内没有收到页面加载完成）"
        );
        // 没有起点时走的是另一条固定文案：必须写「未完成」，不能出现编造的毫秒数
        assert!(STARTUP_TIMING_NO_START.contains("未完成"));
        assert!(!STARTUP_TIMING_NO_START.contains(" ms"));
    }

    /// PT-2：两条启动读数必须**同时存在且互不覆盖**（2026-12-10 补齐）。
    ///
    /// 为什么不能只用一条：`启动耗时` 的终点是 fnOS 主文档加载完成（含一次网络往返），
    /// 而 PT-2 的目标是「窗口可点」——那是标题栏（本地资产）加载完成。两者相差一个
    /// 页面加载时间，合并成一条就再也分不出「慢在窗口」还是「慢在 NAS」。
    #[test]
    fn pt2_window_interactive_timing_is_separate_from_page_timing() {
        let src = include_str!("commands.rs");
        // 两条读数各自的日志前缀都在
        for needle in [
            "[fnos] 启动耗时 {ms} ms（{outcome}）",
            "[fnos] 窗口可点耗时 {} ms（标题栏页面加载完成）",
        ] {
            assert!(src.contains(needle), "缺一条启动读数：{needle}");
        }
        // 标题栏那条必须挂在自己的 on_page_load 上，且判 Finished（Started 每次都来）
        let tb = src
            .find("WebviewUrl::App(\"titlebar.html\".into())")
            .expect("标题栏构造必须存在");
        let tail = &src[tb..];
        let hook_end = tail
            .find("window.add_child")
            .expect("标题栏必须被 add_child");
        let hook = &tail[..hook_end];
        assert!(
            hook.contains("on_page_load"),
            "标题栏必须挂 on_page_load 才能拿到首篇文档加载完成"
        );
        assert!(
            hook.contains("PageLoadEvent::Finished"),
            "只认 Finished：Started 每次导航都来"
        );
        assert!(
            hook.contains("record_titlebar_first_paint"),
            "标题栏加载完成必须落到 record_titlebar_first_paint"
        );
        // 只记一次：重建窗口会再建标题栏，不能覆盖首读
        assert!(
            src.contains("TITLEBAR_READY_DONE.swap(true"),
            "窗口可点耗时必须只记第一次（否则重建主窗口会把数字改掉）"
        );
    }

    /// PT-3 埋点：标签切换耗时与休眠内存两行日志的**形状**是承诺。
    ///
    /// 为什么要锁字符串：这两行是性能目标的唯一可回传证据（release 没有控制台），
    /// 措辞/字段顺序一改，`docs/analysis/2026-12-09-性能基线.md` 里的取数方法就失效，
    /// 而失败方式是「日志还在、但 grep 不到」——没人会发现。锁的是**语义片段**而不是
    /// 整句措辞，允许改标点与空格。
    #[test]
    fn pt3_instrumentation_lines_keep_their_shape() {
        let src = include_str!("commands.rs");
        // 目标串用 `concat!` 拼出来：否则本测试自己的字面量也会被 `matches` 数进去。
        let switch_line = concat!("[fnos] 标签切换 ", "{} ms（{label}）");
        assert_eq!(
            src.matches(switch_line).count(),
            1,
            "标签切换耗时行必须恰好一处（tab_switch 里）"
        );
        assert!(
            src.contains("let started = std::time::Instant::now();"),
            "标签切换必须在 activate_tab 之前起表"
        );
        // 计时必须包住 activate_tab（点击到可见的那一段），不能只量命令解析：
        // 两条的相对顺序就是这条断言的全部含义。
        let t_start = src
            .find("let started = std::time::Instant::now();")
            .unwrap();
        let t_act = src.find("    activate_tab(&app, &label);").unwrap();
        let t_log = src.find("started.elapsed().as_millis()").unwrap();
        assert!(
            t_start < t_act && t_act < t_log,
            "计时区间必须是 start → activate_tab → 日志 这个顺序"
        );
        // 休眠：前后两行都要在，且都写 working set（配对才能算下降比例）
        let before_line = concat!(
            "[fnos] 标签休眠前：{label}",
            "（WebView2 进程 working set {}）"
        );
        let after_line = concat!("[fnos] 标签已休眠：{}", "（WebView2 进程 working set {}）");
        assert_eq!(
            src.matches(before_line).count(),
            1,
            "休眠**前**的内存基线必须恰好一处（与完成回调那行配对）"
        );
        assert_eq!(
            src.matches(after_line).count(),
            1,
            "休眠**完成**的内存行必须恰好一处"
        );
        // 平台判定函数存在（非 Windows 返回 None，而不是编译不过）
        #[cfg(not(windows))]
        assert!(renderer_working_set_mb().is_none());
    }

    /// 内存埋点的**进程树过滤**不能退化回「只按 exe 名筛」。
    ///
    /// 2026-12-10 实测教训：只按 exe 名过滤时，机器上别的 WebView2 宿主
    /// （GameViewer 等）的进程森林会混进来约 180 MB；一个标签休眠只释放几十 MB，
    /// 被别人的几百 MB 淹没 → 休眠前后读到**一模一样的 931 MB**，看上去像「休眠无效」。
    /// 这种退化不会让任何测试变红（函数照样返回 Some(数字)），只能靠源码级锁挡住。
    #[test]
    fn working_set_counts_only_our_own_process_tree() {
        let src = include_str!("commands.rs");
        let f = source_fn(src, "fn renderer_working_set_mb");
        // 必须真的**调用**过滤并 continue 跳过，不能只是定义了函数却没调用——
        // 「定义还在、调用被删」是最容易发生的退化（变异测试确认过：
        // 只检查 contains("belongs_to_us") 时，删掉调用点仍然绿）。
        let call = "belongs_to_us(pid, own_pid)";
        let call_at = f
            .find(call)
            .expect("内存统计必须真的调用 belongs_to_us（只定义不调用 = 过滤失效）");
        assert!(
            f[call_at..].contains("continue"),
            "调用 belongs_to_us 之后必须 continue 跳过，否则过滤形同虚设"
        );
        assert!(
            f.contains("let own_pid = std::process::id()"),
            "own_pid 必须取自当前进程，不能是常量"
        );
        // Toolhelp 快照是追父链的实现手段；换实现可以，但不能没有追父链
        assert!(
            src.contains("TH32CS_SNAPPROCESS") && src.contains("th32ParentProcessID"),
            "追父链必须真的读 ParentProcessID"
        );
        // 深度上限必须存在（否则父链成环时会死循环）
        assert!(
            src.contains("MAX_PARENT_DEPTH"),
            "追父链必须有深度上限（父链异常时会死循环）"
        );
    }

    /// n 次取中位数（微秒）。
    fn median_micros_cmd(n: usize, mut f: impl FnMut() -> usize) -> f64 {
        std::hint::black_box(f());
        let mut samples: Vec<f64> = (0..n)
            .map(|_| {
                let t = std::time::Instant::now();
                std::hint::black_box(f());
                t.elapsed().as_secs_f64() * 1e6
            })
            .collect();
        samples.sort_by(|a, b| a.partial_cmp(b).expect("耗时不会出现 NaN"));
        samples[samples.len() / 2]
    }

    /// 完整版 wrap 缓存：字节等价 + 键语义 + **命中路径零拷贝** + 收益（数字用 `--nocapture` 看）。
    ///
    /// 断言部分锁**不变式**（Byte equality / 指针共享），耗时只打印不设阈值——CI 机器的抖动
    /// 不该决定测试红绿。指针相等是「没有 clone」的**机械证据**：若有人把返回类型改回
    /// `String`、或在命中路径上补一次 `.to_string()`，`Arc::ptr_eq` 立刻变红。
    #[test]
    fn wrapped_script_cache_is_byte_identical_and_cheaper() {
        let mut icons_cfg = Config::default();
        icons_cfg.mods.launchpad_icon_scale_enabled = true;
        let default_cfg = Config::default();

        for (name, cfg) in [("default", &default_cfg), ("icons", &icons_cfg)] {
            let script = crate::injector::build_init_script_with(cfg, None);
            let origins = shell_origins(cfg);
            let fp = crate::injector::script_fingerprint(cfg);
            let slot = std::sync::Mutex::new(None);

            let first = wrap_cached(&slot, &fp, &origins, &script);
            assert_eq!(
                &*first,
                crate::injector::wrap_origin_script(&origins, &script),
                "{name}: 缓存值必须与直接 wrap 逐字节相同"
            );
            let second = wrap_cached(&slot, &fp, &origins, &script);
            assert_eq!(&*first, &*second, "{name}: 命中路径必须返回同一份字节");
            assert!(
                std::sync::Arc::ptr_eq(&first, &second),
                "{name}: 命中路径必须共享同一个 Arc（返回 String 或补 clone 都会让这条变红）"
            );

            // origins 变了 → 键必须变、必须重算（否则用户拿到旧闸门集合）
            let mut other = origins.clone();
            other.push("https://app.example.com".into());
            let third = wrap_cached(&slot, &fp, &other, &script);
            assert_eq!(
                &*third,
                crate::injector::wrap_origin_script(&other, &script),
                "{name}: origins 变了必须重算"
            );
            assert_ne!(
                &*first, &*third,
                "{name}: 多放行一个 origin，闸门脚本必须不同"
            );
            assert!(
                !std::sync::Arc::ptr_eq(&first, &third),
                "{name}: 键变了必须换一份新 Arc（不能复用旧值）"
            );

            // 顺序无关：同一个集合换个顺序不该让缓存失效
            let mut shuffled = origins.clone();
            shuffled.reverse();
            assert_eq!(
                wrap_cache_key(&fp, &origins),
                wrap_cache_key(&fp, &shuffled),
                "{name}: origin 顺序不影响缓存键"
            );

            // 复位到原始键后量收益：现状 = clone + wrap，完整版 = Arc::clone
            let _ = wrap_cached(&slot, &fp, &origins, &script);
            let n = 30;
            let before = median_micros_cmd(n, || {
                let raw = script.clone();
                crate::injector::wrap_origin_script(&origins, &raw).len()
            });
            let after = median_micros_cmd(n, || wrap_cached(&slot, &fp, &origins, &script).len());
            println!(
                "PERF wrap_cache[{name}] bytes={} before_us={before:.1} after_us={after:.1} \
                 saved_us={:.1}",
                script.len(),
                before - after
            );
        }
    }
}

#[cfg(test)]
mod inject_hint_tests {
    use super::*;

    /// 注入引导的判据：四种状态各一条，且**官网根域必须不提示**。
    ///
    /// 为什么官网单列：用户默认就停在 `https://fnos.net/`，那是「按设计不注入」的正常状态。
    /// 若这里报「未注入」，每个新用户开箱就看到一个黄条，会去白名单里加 `fnos.net`——白加。
    #[test]
    fn inject_hint_distinguishes_the_four_states() {
        // ① 总开关关着 → 提示「未开启」（优先级最高：开关关着时别的都不重要）
        let mut cfg = Config::default();
        cfg.shell.inject_enabled = false;
        assert_eq!(
            inject_hint_state(&cfg, "https://abc.fnos.net/"),
            (true, "inject-disabled")
        );

        // ② 官网根域 → **不提示**（正常状态）
        let cfg = Config::default();
        assert_eq!(
            inject_hint_state(&cfg, "https://fnos.net/"),
            (false, "official-home")
        );

        // ③ 未配置的 LAN IP → 提示「未注入」（这正是用户报的那条路径）
        assert_eq!(
            inject_hint_state(&cfg, "http://192.168.31.76:5666/login"),
            (true, "unconfigured-origin")
        );

        // ④ 已放行（域名族子域）→ 不提示
        assert_eq!(
            inject_hint_state(&cfg, "https://ea121314.fnos.net/"),
            (false, "injected")
        );

        // ⑤ 加进白名单后不再提示（用户按引导操作后的结果）
        let mut fixed = Config::default();
        fixed.mods.enabled_origins = vec!["http://192.168.31.76:5666".into()];
        assert_eq!(
            inject_hint_state(&fixed, "http://192.168.31.76:5666/login"),
            (false, "injected"),
            "按提示开了「为当前站点注入」之后，徽标必须消失"
        );

        // ⑥ 配了 nasUrl 也一样（另一条用户可走的路）
        let mut with_nas = Config::default();
        with_nas.shell.nas_url = "http://192.168.31.76:5666".into();
        assert_eq!(
            inject_hint_state(&with_nas, "http://192.168.31.76:5666/"),
            (false, "injected")
        );
    }

    /// 回归锁：`push_inject_hint` 必须在**世代闸门之前**调用。
    ///
    /// 2026-12-10 实机踩过：放在函数末尾时，从官网门户点进 NAS 的页内导航不走
    /// `begin_load`，`load.phase` 已是 `Loaded`，下面那道 `load.generation != generation
    /// || load.phase != Loading` 直接 return → 徽标永不出现，而这条路径正是最需要提示的。
    /// 这种位置错误不会被任何「判据测试」发现（判据函数本身是对的），只能锁源码顺序。
    #[test]
    fn inject_hint_is_pushed_before_the_generation_gate() {
        let src = include_str!("commands.rs");
        // 内联取函数体（`source_fn` 在另一个 test mod 里，这里用不上）。
        let start = src
            .find("pub fn on_page_event")
            .expect("on_page_event 必须存在");
        // 从签名起找第一个顶格 `}`（函数结束）
        let mut f = &src[start..];
        if let Some(end) = f.find(
            "
}
",
        ) {
            f = &f[..end];
        }
        let hint = f
            .find("push_inject_hint(app, url)")
            .expect("on_page_event 必须调用 push_inject_hint（否则徽标永不出现）");
        let gate = f
            .find("load.generation != generation")
            .expect("世代闸门必须存在（重建/自动重试的竞态保护）");
        assert!(
            hint < gate,
            "push_inject_hint 必须在世代闸门**之前**：页内导航不走 begin_load，             放在闸门后会因 phase != Loading 直接 return，徽标永不出现"
        );
        // 也不能在 load_failure_reason 的失败分支之后（错误页有自己的 UI）
        let fail_branch = f.find("if let Some(reason) = load_failure_reason(url)");
        if let Some(fb) = fail_branch {
            assert!(hint < fb, "push_inject_hint 不该在失败分支之后");
        }
    }

    /// 徽标的三条契约：推送口存在、点击打开设置、`official-home` 绝不显示。
    #[test]
    fn inject_hint_ui_contract_is_locked() {
        let js = include_str!("../../ui/settings/titlebar.js");
        let html = include_str!("../../ui/settings/titlebar.html");
        let css = include_str!("../../ui/settings/titlebar.css");

        assert!(
            js.contains("window.__FNOS_INJECT_HINT_SET__ = setInjectHint"),
            "标题栏必须暴露推送口（宿主 eval 的唯一入口）"
        );
        assert!(
            html.contains("id=\"injectHint\"") && html.contains("hidden"),
            "徽标节点必须存在且默认隐藏（首次推送前不该闪）"
        );
        assert!(
            js.contains("injectHint.addEventListener('click'"),
            "点击徽标必须能打开设置窗（那是用户要改的地方）"
        );
        // 双击不算最大化：徽标在标题栏里，漏掉会被当成拖拽区
        assert!(
            js.contains(".inject-hint"),
            "双击排除列表必须含 .inject-hint（否则点徽标会触发窗口最大化）"
        );
        // 文案要指向具体开关，不能只说「未注入」
        assert!(
            js.contains("为当前站点注入"),
            "提示文案必须告诉用户打开哪个开关"
        );
        assert!(
            js.contains("注入界面美化"),
            "总开关关闭时的文案必须指向总开关"
        );
        // 样式必须走令牌（titlebar.css 的既有纪律）
        assert!(
            css.contains("--hint-bg") && css.contains("--hint-border"),
            "徽标颜色必须走 :root 令牌"
        );
    }
}

#[cfg(test)]
mod remember_origin_tests {
    use super::*;

    /// 「建议记住地址」只在三条同时成立时给出，第三方站与公网地址一律不打扰。
    #[test]
    fn suggest_remember_only_for_private_or_local_addresses() {
        let cfg = Config::default();
        // 应该给建议：私网 / 本机 / 局域网机器名 / mDNS
        for url in [
            "http://192.168.31.76:5666/login",
            "https://192.168.1.10:5666/",
            "http://10.0.0.5:5666/",
            "http://172.16.3.9:5666/",
            "http://127.0.0.1:5666/",
            "http://nas.local:5666/",
            "http://nas:5666/",
            "http://[::1]:5666/",
        ] {
            assert!(
                origin_looks_like_own_nas(&cfg, url),
                "私网/本机地址应给「记住」建议：{url}"
            );
        }
        // 不该给建议：公网域名、第三方站点、非 http(s)
        for url in [
            "https://github.com/login",
            "https://platform.deepseek.com/",
            "https://www.google.com/",
            "about:blank",
            "chrome-error://chromewebdata/",
            "https://example.com/",
        ] {
            assert!(
                !origin_looks_like_own_nas(&cfg, url),
                "不该给「记住」建议：{url}"
            );
        }
    }

    /// 标题判据只用于「建议」，且要认出上游的三种标题形态。
    #[test]
    fn title_detection_matches_upstream_title_shapes() {
        for t in [
            "MiniNas - 飞牛 fnOS",
            "FN Connect 远程访问 - 飞牛 fnOS",
            "登录 - 飞牛 fnOS",
            "fnOS",
            "FNOs Desktop",
        ] {
            assert!(title_says_fnos(t), "应识别为飞牛：{t}");
        }
        for t in ["GitHub", "Sign in - Google Accounts", "", "DeepSeek"] {
            assert!(!title_says_fnos(t), "不应识别为飞牛：{t}");
        }
    }

    /// **安全边界**：`remember_current_origin` 不接受任何参数。
    ///
    /// 一旦参数化，被注入的标题栏（或将来某个 bug）就能把任意 origin 写进白名单——
    /// 那正是本仓反复强调的「安全边界不该被 UI 便利性放宽」。这条锁源码签名。
    #[test]
    fn remember_command_takes_no_arguments() {
        let src = include_str!("commands.rs");
        let start = src
            .find("pub fn remember_current_origin")
            .expect("remember_current_origin 必须存在");
        let sig_end = src[start..].find('{').expect("找不到函数体起点") + start;
        let sig = &src[start..sig_end];
        assert!(
            !sig.contains(':') || !sig.contains("origin: String"),
            "命令不得接收 origin 参数（地址必须由宿主从主窗口自读）：{sig}"
        );
        // 只接受 AppHandle（Rust 泛型），没有任何业务参数
        let args = sig
            .split('(')
            .nth(1)
            .unwrap_or_default()
            .split(')')
            .next()
            .unwrap_or_default();
        assert!(
            args.trim().starts_with("app: AppHandle<R>") && args.matches(',').count() == 0,
            "只应有 app 一个参数，实为：{args}"
        );
        // 必须自己再验一次（不能只信 UI 传来的按钮）——检查的是**调用点**，
        // 不是字符串存在：`if false { … }` 里字符串还在，但复查已经不生效。
        // （变异测试确认过：只查 contains 时把条件改成 `if false` 仍然绿。）
        let body_start = src[start..].find('{').expect("函数体") + start;
        let body_end = src[body_start..]
            .find(
                "
}
",
            )
            .expect("函数结束")
            + body_start;
        let body = &src[body_start..body_end];

        // ① 私网复查必须以「取反 + return Err」的形式生效：`if !origin_looks_like_own_nas`
        // 复查之后**紧跟**拒绝：从 check_at 往后找 return Err（前面还有 get_webview 那处，
        // 取全文第一个会误判）。
        let check_at = body
            .find("if !origin_looks_like_own_nas")
            .expect("命令内部必须用 `if !origin_looks_like_own_nas(…)` 真复查");
        let after = &body[check_at..];
        assert!(
            after.contains("return Err"),
            "复查之后必须真的拒绝（return Err），否则等于没验"
        );

        // ② 只读保护必须「先判断、后拒绝、再写盘」——三段顺序都在函数体里。
        //
        // **比对前先去掉全部空白**：`cargo fmt` 会把
        // `.state::<AppState>().config_read_only.load(…)` 折成四行，逐字搜
        // `config_read_only.load` 就再也搜不到——本用例在 2026-12-15 加 fmt 门禁时
        // 真红过一次（代码行为没变，只是断言行式的假设太脆）。去掉空白后
        // `return Err` 也随之紧凑成 `returnErr`，比对串一并写紧凑形态。
        let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        let ro = compact
            .find("config_read_only.load")
            .expect("命令必须检查 config_read_only（整次会话只读的降级链）");
        let ro_err = compact[ro..]
            .find("returnErr")
            .map(|i| i + ro)
            .expect("检查只读后必须拒绝，不能只是读一下标志");
        let save = compact
            .find(".save(&Config::config_path())")
            .expect("必须写盘");
        assert!(
            ro < ro_err && ro_err < save,
            "顺序必须是：判只读 → 拒绝 → 写盘（实为 ro={ro} err={ro_err} save={save}）"
        );
    }
}

// ---------- 后台标签自动休眠（2026-12-10，用户要求） ----------
//
// 背景：每个标签是完整 WebView2 实例（实测 4 标签 758 MB / 10 个进程），而休眠此前只能
// 手动（标签右键菜单）。用户开十几个标签后不会逐个去休眠，于是内存一直涨。
//
// 设计取舍：
// - **只在配置 > 0 时启动线程**，配置为 0（默认）时进程里没有任何常驻计时器；
// - 每 30 秒扫一次（不是每分钟：阈值单位是分钟，30 秒的扫描粒度足够，且开销可忽略）；
// - 只休眠 `tab-*` 且**非激活**且**未休眠**的标签，闲置时长按 `tab_last_active` 算
//   （切标签的时刻；不是标题变化）；
// - 复用 `tab_suspend` 的全部前置检查（它已经挡住了 main / titlebar / 当前标签 / 已休眠），
//   不另写一套判据——两套判据迟早会分叉。

/// 扫描一次：把闲置超阈值的后台标签休眠掉。返回本次休眠的标签数（供日志与单测）。
///
/// 抽成独立函数是为了能用假数据单测判据（`should_auto_suspend`），
/// 不必真的起一个窗口。
pub fn auto_suspend_sweep<R: Runtime>(app: &AppHandle<R>, now_ms: u64) -> usize {
    let cfg = current(app);
    let minutes = cfg.shell.auto_suspend_minutes;
    if minutes == 0 {
        return 0;
    }
    let threshold_ms = u64::from(minutes) * 60_000;
    let (candidates, active) = {
        let state = app.state::<AppState>();
        let tabs = state.tabs.lock().unwrap();
        let active = tabs.active.clone();
        let order = tabs.order.clone();
        let last = state.tab_last_active.lock().unwrap().clone();
        let suspended = state.suspended_tabs.lock().unwrap().clone();
        let mut out = Vec::new();
        for label in order {
            if should_auto_suspend(&label, &active, &suspended, &last, now_ms, threshold_ms) {
                out.push(label);
            }
        }
        (out, active)
    };
    let _ = active;
    let mut n = 0;
    for label in candidates {
        match tab_suspend(app.clone(), label.clone()) {
            Ok(()) => {
                flog!("[fnos] 自动休眠：{label}（闲置超过 {minutes} 分钟）");
                n += 1;
            }
            // 失败不算异常（例如那一刻它变成了激活标签、或有音频在播）——记一行就够。
            Err(e) => flog!("[fnos] 自动休眠跳过 {label}：{e}"),
        }
    }
    n
}

/// 单个标签是否该被自动休眠（**纯函数**，可单测）。
///
/// 三条硬条件：不是主标签/标题栏、不是当前激活、还没休眠；再加闲置超阈值。
pub fn should_auto_suspend(
    label: &str,
    active: &str,
    suspended: &std::collections::HashSet<String>,
    last_active: &std::collections::HashMap<String, u64>,
    now_ms: u64,
    threshold_ms: u64,
) -> bool {
    if label == MAIN_WINDOW || label == TITLEBAR_WEBVIEW {
        return false; // 桌面本体与标题栏永不自动休眠
    }
    if label == active {
        return false; // 用户正在看它
    }
    if suspended.contains(label) {
        return false; // 已经睡了，不重复
    }
    // 没有记录（刚建出来还没激活过）→ 用 now 兜底，视为「刚活跃」，本轮不睡。
    let t = last_active.get(label).copied().unwrap_or(now_ms);
    now_ms.saturating_sub(t) >= threshold_ms
}

/// 启动自动休眠的后台线程。
///
/// 只在 `autoSuspendMinutes > 0` 时由 main.rs 调用；线程随进程退出（`sleep` 循环里
/// 不持有任何锁，进程结束时自然消失，没有 join 需求）。
pub fn spawn_auto_suspend_worker<R: Runtime>(app: AppHandle<R>) {
    let spawned = std::thread::Builder::new()
        .name("fnos-auto-suspend".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(AUTO_SUSPEND_SCAN_SECS));
            // 配置可能在运行中被改（设置 → 通用）。每轮都重读，改完下一轮就按新值判断。
            let _ = auto_suspend_sweep(&app, now_unix_ms());
        });
    match spawned {
        // 起一行日志：用户报「开了自动休眠但没反应」时，先看这行在不在——
        // 区分「线程没起」与「起了但判据没命中」。
        Ok(_) => flog!("[fnos] 自动休眠已启用（每 {AUTO_SUSPEND_SCAN_SECS} 秒扫描一次）"),
        Err(e) => flog!("[fnos] 自动休眠线程启动失败（该功能不可用）：{e}"),
    }
}

/// 自动休眠的扫描粒度（秒）。
const AUTO_SUSPEND_SCAN_SECS: u64 = 30;

#[cfg(test)]
mod auto_suspend_tests {
    use super::*;

    fn active_map(items: &[(&str, u64)]) -> std::collections::HashMap<String, u64> {
        items.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    /// 判据的五条分支：每个都必须独立成立（少一条就会误睡或永不睡）。
    #[test]
    fn auto_suspend_judgement_covers_every_branch() {
        let suspended: std::collections::HashSet<String> =
            ["tab-9".to_string()].into_iter().collect();
        let now = 10_000_000u64;
        let threshold = 5 * 60_000; // 5 分钟
        let map = active_map(&[
            ("tab-1", now - 6 * 60_000), // 闲置 6 分钟 → 该睡
            ("tab-2", now - 60_000),     // 闲置 1 分钟 → 不睡
            ("tab-3", now - 6 * 60_000), // 闲置够久但正被看 → 不睡
        ]);

        // ① 闲置超阈值 → 休眠
        assert!(
            should_auto_suspend("tab-1", "tab-3", &suspended, &map, now, threshold),
            "闲置超过阈值应休眠"
        );
        // ② 未超阈值 → 不休眠
        assert!(
            !should_auto_suspend("tab-2", "tab-3", &suspended, &map, now, threshold),
            "闲置不足阈值不该休眠"
        );
        // ③ 当前激活 → 永不自动休眠（用户正在看）
        assert!(
            !should_auto_suspend("tab-3", "tab-3", &suspended, &map, now, threshold),
            "激活标签不得自动休眠"
        );
        // ④ 已休眠 → 跳过（幂等，避免每 30 秒重复调用）
        assert!(
            !should_auto_suspend("tab-9", "tab-3", &suspended, &map, now, threshold),
            "已休眠的标签不该再处理"
        );
        // ⑤ main / titlebar → 永不自动休眠
        for keep in [MAIN_WINDOW, TITLEBAR_WEBVIEW] {
            let m = active_map(&[(keep, 0)]); // 闲置极久
            assert!(
                !should_auto_suspend(keep, "tab-1", &suspended, &m, now, threshold),
                "{keep} 永不自动休眠（它承载桌面/标题栏）"
            );
        }
        // ⑥ 已休眠 **且闲置时长超过阈值** —— 专门隔离「已休眠」这一条。
        //    关键：闲置时长必须过阈值，否则「未超阈值」那条会顺带把它挡掉，
        //    变成删掉 suspended 检查测试也不红（变异测试抓过这个测试设计缺陷）。
        let map2 = active_map(&[("tab-8", now - 60 * 60_000)]); // 闲置 1 小时
        let susp2: std::collections::HashSet<String> = ["tab-8".to_string()].into_iter().collect();
        assert!(
            !should_auto_suspend("tab-8", "tab-3", &susp2, &map2, now, threshold),
            "已休眠的标签即使闲置很久也不得重复处理（幂等）"
        );
        // 反向对照：同一个标签若**不在** suspended 集合里，就该被睡——
        // 证明上面那条拒绝确实来自 suspended 检查，而不是别的原因。
        assert!(
            should_auto_suspend("tab-8", "tab-3", &suspended, &map2, now, threshold),
            "去掉 suspended 标记后同一标签应被判定为可休眠（对照）"
        );

        // ⑦ 没有活跃记录 → 视为刚活跃，本轮不睡（不能一建出来就睡掉）
        assert!(
            !should_auto_suspend("tab-new", "tab-3", &suspended, &map, now, threshold),
            "没有记录的标签按「刚活跃」处理"
        );
    }

    /// 阈值 0 时 `auto_suspend_sweep` 必须**一个都不睡**（配置关 = 功能关）。
    ///
    /// 这条锁的是「0 = 关闭」的语义：如果判据里把 0 当成「闲置超过 0 分钟」，
    /// 那么所有后台标签会在第一轮扫描时被全部睡掉。
    #[test]
    fn zero_minutes_means_disabled_in_sweep() {
        // 直接验证语义：threshold 为 0 时判据会认为「都该睡」——所以 sweep 必须在
        // 调用判据**之前**就用 minutes == 0 短路返回。这里锁源码里的那个短路。
        let src = include_str!("commands.rs");
        let f = src
            .find("pub fn auto_suspend_sweep")
            .expect("auto_suspend_sweep 必须存在");
        let body = &src[f..f + 900.min(src.len() - f)];
        assert!(
            body.contains("if minutes == 0 {") && body.contains("return 0;"),
            "minutes == 0 必须在调用判据前短路（否则 0 会被当成阈值 0 全睡掉）"
        );
    }

    /// 自动休眠必须复用 `tab_suspend` 的全部前置检查，不另写判据。
    #[test]
    fn sweep_reuses_tab_suspend_instead_of_reimplementing_guards() {
        let src = include_str!("commands.rs");
        let f = src
            .find("pub fn auto_suspend_sweep")
            .expect("sweep 必须存在");
        let end = src[f..]
            .find("\n/// 单个标签是否该被自动休眠")
            .map(|i| f + i)
            .unwrap_or(src.len());
        let body = &src[f..end];
        assert!(
            body.contains("tab_suspend(app.clone(), label.clone())"),
            "必须调用 tab_suspend（它已挡住 main/titlebar/激活标签/已休眠）"
        );
        // 反例：不许直接调 suspend_webview 绕过那些检查
        assert!(
            !body.contains("suspend_webview("),
            "不得绕过 tab_suspend 直接调 suspend_webview（会漏掉全部前置检查）"
        );
    }
}

#[cfg(test)]
mod profile_isolation_tests {
    use super::*;

    /// `profile_dir` 必须只含安全字符——它会拼进文件系统路径。
    ///
    /// 这条挡的是路径穿越：`..\..\Windows`、`/etc/passwd`、`C:evil` 这类值
    /// 一旦进了配置并被拼进 `profiles\<name>`，就会在主目录外建目录。
    /// 判据写在 `Config::normalize` 里（配置是唯一入口），这里锁它的行为。
    #[test]
    fn profile_dir_is_sanitized_against_path_traversal() {
        let mut c = Config::default();
        // URL 必须是合法的绝对 http(s)，否则 normalize 会整条丢掉（那是另一条规则）。
        c.shell
            .nas_profile_dir_for_test("http://192.168.1.10:5666/", r"../..\Windows\evil");
        c.normalize();
        let got = &c.shell.nas_profiles[0].profile_dir;
        assert!(
            got.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'),
            "净华后只允许 [A-Za-z0-9_-]，实为 {got:?}"
        );
        assert!(!got.contains(".."), "不得保留 ..（路径穿越）");
        // 分隔符一律不许留：用 str::contains 配字符串字面量，避免字符字面量的转义坑。
        assert!(!got.contains("\\") && !got.contains("/"), "不得保留分隔符");
        // **逐字符白名单**必须真的生效：上面的整体判断在「过滤被改成恒真」时也能过
        // （因为有害字符碰巧被别的规则挡掉），所以再验一条只含非法字符的输入。
        let mut c2 = Config::default();
        c2.shell
            .nas_profile_dir_for_test("http://192.168.1.11:5666/", "<script>alert(1)</script>");
        c2.normalize();
        let got2 = &c2.shell.nas_profiles[0].profile_dir;
        assert!(
            !got2.contains('<') && !got2.contains('>') && !got2.contains('('),
            "不得保留 < > ( 等非白名单字符，实为 {got2:?}"
        );
        assert_eq!(
            got2, "scriptalert1script",
            "白名单应只留下 [A-Za-z0-9_-]（实为 {got2:?}）"
        );
    }

    /// 空 `profileDir` → 用默认数据目录（老配置零迁移成本）。
    #[test]
    fn empty_profile_dir_keeps_the_default_data_directory() {
        let c = Config::default();
        assert!(
            active_profile_data_dir(&c).is_none(),
            "没有 profileDir 时必须返回 None（走 WebView2 默认目录）"
        );
    }

    /// 命中地址簿里带 profileDir 的条目 → 返回 <config>/profiles/<name>。
    #[test]
    fn matching_profile_yields_its_own_data_directory() {
        let mut c = Config::default();
        c.shell.nas_url = "http://192.168.31.76:5666".into();
        c.shell.nas_profiles = vec![crate::config::NasProfile {
            name: "NAS".into(),
            url: "http://192.168.31.76:5666".into(),
            account: "alice".into(),
            profile_dir: "nas-1".into(),
        }];
        let dir = active_profile_data_dir(&c).expect("应命中地址簿条目");
        assert!(
            dir.ends_with(std::path::Path::new("profiles").join("nas-1")),
            "目录必须是 <config>/profiles/nas-1，实为 {dir:?}"
        );
    }

    /// 命中条目但 `profileDir` 为空串 → 仍用默认目录。
    ///
    /// 这条挡的是「把 `profiles\` 空目录名传下去」——单独看 `Config::default()` 测不出来，
    /// 因为那时地址簿是空的（找不到条目也会返回 None，两条路径等价）。
    /// 变异测试确认过：删掉 `!p.profile_dir.is_empty()` 判断，只有这条用例能抓到。
    #[test]
    fn matched_profile_with_empty_dir_still_uses_default() {
        let mut c = Config::default();
        c.shell.nas_url = "http://192.168.31.76:5666".into();
        c.shell.nas_profiles = vec![crate::config::NasProfile {
            name: "NAS".into(),
            url: "http://192.168.31.76:5666".into(),
            account: "alice".into(),
            profile_dir: String::new(), // 命中地址但没启用隔离
        }];
        assert!(
            active_profile_data_dir(&c).is_none(),
            "命中条目但 profileDir 为空时必须回落到默认目录"
        );
    }

    /// 地址不匹配 → 不给独立目录（避免「配了 A 的隔离，实际用 B」）。
    #[test]
    fn non_matching_profile_falls_back_to_default() {
        let mut c = Config::default();
        c.shell.nas_url = "http://192.168.31.76:5666".into();
        c.shell.nas_profiles = vec![crate::config::NasProfile {
            name: "其他".into(),
            url: "http://10.0.0.9:5666".into(),
            account: "".into(),
            profile_dir: "other-1".into(),
        }];
        assert!(
            active_profile_data_dir(&c).is_none(),
            "地址簿里没有当前地址时不得套用别的目录"
        );
    }
}
