//! 纯函数：把配置与 vendored 资源拼成一段 initialization_script。
//! 不碰 Tauri API —— 便于单测与快照锁定。
//!
//! 唯一的文件 IO 是**登录壁纸**（Task 13b）：`build_init_script` 会把
//! `local.loginWallpaperFileName` 指的文件从配置目录读进内存。为了让测试保持封闭，
//! 读文件被隔离在 [`load_wallpaper_from`]（显式传目录），而纯组装逻辑在
//! [`build_init_script_with`]（接收已读好的壁纸）——单测只调后者。

use crate::base64;
use crate::config::{self, Config};
use crate::logfile::flog;
use crate::paths;
use crate::report;
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::OnceLock;

pub const SHELL_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MODS_COMMIT: &str = "483c3e2e217faebc1be45b4e824865854a61e3dd";
/// 上游 fnOS_UI_Mods 的版本号（R38）：`injector` 的载荷与 `commands::ConfigView.meta`
/// 共用同一个常量，避免字面量在两处漂移。
pub const MODS_VERSION: &str = "1.0.2";

/// 登录壁纸的大小上限（与 `config::MAX_WALLPAPER_BYTES` 同一个数）——超限时跳过并记一行日志。
pub const MAX_WALLPAPER_BYTES: usize = config::MAX_WALLPAPER_BYTES;

const SHIM_JS: &str = include_str!("../inject/shim.js");
const BOOTSTRAP_JS: &str = include_str!("../inject/bootstrap.js");
/// 软件渲染降级（T14g）：只在确认是软件光栅时，把上游最贵的合成效果降下来。
/// 有 GPU 加速的机器上**一个字节都不改**（见 `inject/perf.js` 的实测数据）。
const PERF_JS: &str = include_str!("../inject/perf.js");
const DOCK_JS: &str = include_str!("../inject/dock.js");
const KEEPALIVE_JS: &str = include_str!("../inject/keepalive.js");
/// 桌面内窗口默认居中（T14c 修复轮 15）：fnOS 自己的应用窗口是桌面文档里的 DOM 元素，
/// 它的窗口管理器默认级联摆位；本段让新窗口落在内容区正中（只写一次，不干预后续拖动）。
const WINDOWPOS_JS: &str = include_str!("../inject/windowpos.js");
/// 标签页键盘快捷键（P0-3）：Ctrl+T / Ctrl+W / Ctrl+Tab / Ctrl+Shift+Tab。
/// 焦点在子 Webview 里，tauri 的 WindowEvent 收不到这些键，所以走既有的
/// `document.title` 控制前缀通道回传给宿主（不占任何 IPC 授权）。
const KEYS_JS: &str = include_str!("../inject/keys.js");
// T14d：`appchrome.js`（app-* 独立窗口的自绘标题栏）随独立窗口一起退役——
// 外部应用现在开成主窗口标签条里的标签页，标题栏由 `ui/settings/titlebar.html` 统一承担。
const CONTENT_SCRIPT_JS: &str = include_str!("../assets/fnos-mods/content-script.js");

struct Assets {
    files: &'static [(&'static str, &'static str)],
}

/// 14 个「完美图标」PNG（Task 13b）：`(binaryAssets 的键, 原始字节)`。
///
/// **键一律小写**，因为 shim 的查表键是小写化的（`inject/shim.js` 的
/// `assetIndex[String(k).toLowerCase()]`），而磁盘上的文件名是 camelCase
/// （`prefect_icon/panIndex.png`）——写 camelCase 的键本身也能查到（两边都小写化后相等），
/// 但让载荷里的键与「上游 `launchpadIconRedrawMap` 的规范写法」一致更不容易出错：
/// `prefect_icon/<小写名>.png` 正是 `icon-map.json` 的取值形态。
///
/// 表必须与 vendored 目录**集合相等**：`tests::icon_table_matches_the_vendored_directory`
/// 真的去读目录，双向比对（少一个 = 图标不可用，多一个 = 指向不存在的文件）。
pub(crate) fn prefect_icons() -> &'static [(&'static str, &'static [u8])] {
    &[
        (
            "prefect_icon/alist.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/alist.png"),
        ),
        (
            "prefect_icon/emby.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/emby.png"),
        ),
        (
            "prefect_icon/home-assistant.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/home-assistant.png"),
        ),
        (
            "prefect_icon/icloud.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/icloud.png"),
        ),
        (
            "prefect_icon/it-tools.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/it-tools.png"),
        ),
        (
            "prefect_icon/kodi.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/kodi.png"),
        ),
        (
            "prefect_icon/one-panel.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/one-panel.png"),
        ),
        (
            "prefect_icon/oray-hsk.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/oray-hsk.png"),
        ),
        (
            // 磁盘上是 camelCase 的 `panIndex.png`（icon-map.json 里的规范名是 `panindex`）
            "prefect_icon/panindex.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/panIndex.png"),
        ),
        (
            "prefect_icon/qbittorrent.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/qbittorrent.png"),
        ),
        (
            "prefect_icon/quarkpan.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/quarkpan.png"),
        ),
        (
            "prefect_icon/syncthing.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/syncthing.png"),
        ),
        (
            "prefect_icon/transmission.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/transmission.png"),
        ),
        (
            "prefect_icon/xunlei.png",
            include_bytes!("../assets/fnos-mods/prefect_icon/xunlei.png"),
        ),
    ]
}

/// 完美图标是否**真的配置了**——这是「要不要把 1.1 MiB 的图标资源塞进初始化脚本」的唯一判据。
///
/// 三个键里任何一个非默认就意味着用户开了这项功能：
/// - `launchpadIconScaleEnabled`：总开关（上游 `setLaunchpadIconScaleOnDom(enabled)` 的第一道门槛）；
/// - `launchpadIconRedrawMap`：逐项重绘的映射（`redrawKeys` 必须能在它里面查到值才生效，
///   所以只看 map 就够）；
/// - `launchpadIconScaleSelectedKeys`：逐项缩放的选中项（上游在总开关关闭时也会归一化它，
///   说明它本身可以独立于开关被写下来）。
///
/// **为什么这个判据必须两侧一致**：`commands::set_config` 用它决定 `needsReload`
/// （载荷内容变了就必须重建窗口），`build_init_script` 用它决定要不要嵌入图标。
/// 两处一旦分叉，用户会看到「开关打开了但页面没有任何图标」这种最难排障的状态。
pub fn perfect_icon_enabled(cfg: &Config) -> bool {
    cfg.mods.launchpad_icon_scale_enabled
        || !cfg.mods.launchpad_icon_redraw_map.is_empty()
        || !cfg.mods.launchpad_icon_scale_selected_keys.is_empty()
}

/// 一份已读进内存的登录壁纸。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallpaperAsset {
    /// `binaryAssets` 的键 = **小写**文件名（shim 的查表键小写化）。
    pub key: String,
    /// 由扩展名推导的 mime（`config::wallpaper_mime`）。
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

impl WallpaperAsset {
    /// 完整的 `data:<mime>;base64,…`。
    ///
    /// shim 的 `getURL` 对 `binaryAssets` 里的值**原样透传**以 `data:` 开头者（其余按裸 base64
    /// 包装）——所以 mime 在这里就定下来，不依赖 shim 的扩展名表。
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, base64::encode(&self.bytes))
    }
}

/// 「读文件之前」这道门的结论（纯函数的返回值，见 [`precheck_wallpaper_len`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Precheck {
    /// 长度与文件类型都可以读。
    Readable,
    /// 不是一个普通文件（目录 / 设备 / 命名管道……）。
    NotAFile,
    /// 超过 [`MAX_WALLPAPER_BYTES`]。
    TooLarge,
    /// 长度为 0。
    Empty,
}

/// **读文件之前**的准入判定：只吃 `metadata` 就能拿到的两个事实（长度、是不是普通文件）。
///
/// ## 为什么这道门必须在 `fs::read` **之前**（Review fix round 1 / Important）
///
/// 壁纸的文件名是**用户可编辑**的配置值，而设置窗明确提供「打开配置目录」——所以配置目录里
/// 完全可能被放进（或软链到）一个巨大的文件。旧实现先 `std::fs::read` 再比
/// `bytes.len() > MAX_WALLPAPER_BYTES`，于是超限文件会被**整份分配**进内存：
/// 需求承诺的是「记一行日志、优雅跳过」，而分配失败是 abort（整个进程直接死）。
/// `fs::metadata` 只看目录项，是 O(1) 的；长度已知之后，超限文件一个字节都不会被读。
///
/// `is_file` 同样在这里判：目录/设备也能通过 `metadata`，但 `read` 它们要么失败要么没有意义。
/// 注意 `fs::metadata` **跟随软链**（等价于 `stat`），所以「软链到一个超大的普通文件」也会
/// 在这里被长度挡住——这正是不希望把链接目标整份读进来的场景。
///
/// 抽成纯函数是为了让单测直接驱动边界值（0 / 恰好上限 / 上限 +1 / 非普通文件），
/// 不必每次都造 8 MiB 的真文件；`precheck_rejects_oversize_empty_and_non_files` 驱动边界，
/// `load_wallpaper_skips_missing_oversized_and_illegal_files` 用**真文件** + 读数计数器佐证。
fn precheck_wallpaper_len(len: u64, is_file: bool) -> Precheck {
    if !is_file {
        return Precheck::NotAFile;
    }
    if len > MAX_WALLPAPER_BYTES as u64 {
        return Precheck::TooLarge;
    }
    if len == 0 {
        return Precheck::Empty;
    }
    Precheck::Readable
}

// 测试用：**本线程**对壁纸文件做系统调用的次数（两个计数器分开）。
//
// 存在的唯一目的是让两条性质成为**可断言的事实**，而不是只断言「结果是空的」：
// ① 「超限时一次字节都没读」= `stat > 0` 而 `read == 0`；
// ② 「注入关闭时一次文件 IO 都没做」= 两个都是 0。
// 用 thread-local 而不是全局原子量：cargo 的测试线程池会并行跑用例，全局计数会互相干扰。
// （写成 `//` 而不是 `///`：下面是宏调用，rustdoc 不给宏展开生成文档，`///` 会触发
//  unused_doc_comments —— 而本项目的门禁要求 0 warning。）
#[cfg(test)]
thread_local! {
    static WALLPAPER_STAT_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static WALLPAPER_READ_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn wallpaper_stat_attempts() -> usize {
    WALLPAPER_STAT_ATTEMPTS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn wallpaper_read_attempts() -> usize {
    WALLPAPER_READ_ATTEMPTS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_wallpaper_io_counters() {
    WALLPAPER_STAT_ATTEMPTS.with(|c| c.set(0));
    WALLPAPER_READ_ATTEMPTS.with(|c| c.set(0));
}

/// 生产代码里没有任何调用点（`#[cfg(test)]`）——见上面两个计数器。
#[cfg(test)]
fn note_wallpaper_stat_attempt() {
    WALLPAPER_STAT_ATTEMPTS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn note_wallpaper_read_attempt() {
    WALLPAPER_READ_ATTEMPTS.with(|c| c.set(c.get() + 1));
}

/// 从 `dir` 读登录壁纸；任何一步不满足都返回 `None` 并记一行日志（**永不 panic**）。
///
/// 校验顺序：配置里有名字 → 名字形状与扩展名合法（[`config::wallpaper_mime`]）→
/// **`metadata` 预检（普通文件 / 非空 / 不超上限，见 [`precheck_wallpaper_len`]）** → 读文件 →
/// 读完之后再核一次大小（TOCTOU：预检与读之间文件可能被换掉或长大；这一步只保证**结果**正确，
/// 「不整份分配」由预检保证）。
///
/// 之所以把形状判定也放在读文件之前：不合法时连 `Path::join` 都不做（名字里不可能有分隔符，
/// 但「先不信、先判」比「先拼路径」更容易审计）。
///
/// 日志里的名字都过 `[report::log_safe]`（形状判定已经拒掉控制字符，这里是纵深防御），
/// 页面/用户可控文本不可能在 stderr 里伪造出换行。
fn load_wallpaper_from(dir: &std::path::Path, cfg: &Config) -> Option<WallpaperAsset> {
    let raw = cfg.local.login_wallpaper_file_name.as_deref()?;
    let name = raw.trim();
    if name.is_empty() {
        return None;
    }
    let Some(mime) = config::wallpaper_mime(name) else {
        flog!(
            "[fnos] 登录壁纸文件名不可用（已跳过，未读文件）：{}",
            report::log_safe(name)
        );
        return None;
    };
    let path = dir.join(name);
    #[cfg(test)]
    note_wallpaper_stat_attempt();
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => {
            flog!(
                "[fnos] 登录壁纸读取失败（已跳过）：{} — {e}",
                report::log_safe(name)
            );
            return None;
        }
    };
    match precheck_wallpaper_len(meta.len(), meta.is_file()) {
        Precheck::Readable => {}
        Precheck::NotAFile => {
            flog!(
                "[fnos] 登录壁纸不是一个普通文件（已跳过，未读文件）：{}",
                report::log_safe(name)
            );
            return None;
        }
        Precheck::TooLarge => {
            flog!(
                "[fnos] 登录壁纸超过 {} MiB 上限（已跳过，未读文件）：{} 实为 {} 字节",
                MAX_WALLPAPER_BYTES / 1024 / 1024,
                report::log_safe(name),
                meta.len()
            );
            return None;
        }
        Precheck::Empty => {
            flog!(
                "[fnos] 登录壁纸是空文件（已跳过，未读文件）：{}",
                report::log_safe(name)
            );
            return None;
        }
    }
    #[cfg(test)]
    note_wallpaper_read_attempt();
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            flog!(
                "[fnos] 登录壁纸读取失败（已跳过）：{} — {e}",
                report::log_safe(name)
            );
            return None;
        }
    };
    // TOCTOU：预检之后文件可能被换掉/长大（预检只管「不因为一个本来就超限的文件去分配内存」）。
    if bytes.is_empty() || bytes.len() > MAX_WALLPAPER_BYTES {
        flog!(
            "[fnos] 登录壁纸在预检之后变了（已跳过）：{} 实读 {} 字节",
            report::log_safe(name),
            bytes.len()
        );
        return None;
    }
    Some(WallpaperAsset {
        key: name.to_ascii_lowercase(),
        mime,
        bytes,
    })
}

/// [`load_wallpaper_from`] 的生产入口：目录就是配置文件所在目录。
fn load_wallpaper(cfg: &Config) -> Option<WallpaperAsset> {
    load_wallpaper_from(&paths::config_dir(), cfg)
}

// R34：消费方读 camelCase —— bootstrap.js:27 读 `meta.shellVersion`、shim.js:143 读 `meta.modsVersion`。
// 缺 rename_all 会序列化成 snake_case，两处都静默回落 '0.0.0'（有测试锁定）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    shell_version: &'static str,
    mods_commit: &'static str,
    mods_version: &'static str,
}

fn assets() -> Assets {
    Assets {
        files: &[
            (
                "basic_mod.css",
                include_str!("../assets/fnos-mods/basic_mod.css"),
            ),
            (
                "windows_titlebar_mod.css",
                include_str!("../assets/fnos-mods/windows_titlebar_mod.css"),
            ),
            (
                "mac_titlebar_mod.css",
                include_str!("../assets/fnos-mods/mac_titlebar_mod.css"),
            ),
            (
                "classic_launchpad_mod.css",
                include_str!("../assets/fnos-mods/classic_launchpad_mod.css"),
            ),
            (
                "spotlight_launchpad_mod.css",
                include_str!("../assets/fnos-mods/spotlight_launchpad_mod.css"),
            ),
            (
                "desktop_icon_mod.css",
                include_str!("../assets/fnos-mods/desktop_icon_mod.css"),
            ),
            (
                "lockscreen_mod.css",
                include_str!("../assets/fnos-mods/lockscreen_mod.css"),
            ),
            ("mod.js", include_str!("../assets/fnos-mods/mod.js")),
            (
                "prefect_icon/icon-map.json",
                include_str!("../assets/fnos-mods/prefect_icon/icon-map.json"),
            ),
        ],
    }
}

/// 把上游 `content-script.js` 包进「等到有 `documentElement` 再执行」的壳（**源码一个字节不改**）。
///
/// 为什么必须有这层壳（本轮探针实测）：tauri 的 `initialization_script` 走 WebView2 的
/// `AddScriptToExecuteOnDocumentCreated`，执行时刻比 Chrome 扩展的 document_start 还早 ——
/// 此刻 `document.head` 与 `document.documentElement` **都还是 null**。上游第一件事就是
/// `(document.head || document.documentElement).appendChild(link)`（cs:2618 / 2658 / 2675），
/// 于是 `startInject()` 一进门就抛 `TypeError: Cannot read properties of null (reading 'appendChild')`
/// （异步回调里抛出 ⇒ unhandled rejection），**整条注入链再也不跑**：实测
/// `#fnos-ui-mods-basic-style` / `#fnos-ui-mods-script` 在启用注入时也永远不出现，
/// 只有 `chrome.storage.onChanged` 那条支路（`updateBrandColor` → `getThemeStyleElement`）
/// 因为发生在配置推送时（此时 DOM 已就绪）才会建出 `#fnos-ui-mods-theme-style`。
///
/// 壳的语义：
/// - `documentElement` 已存在 → 立即执行（与旧行为一致）；
/// - 否则用 `MutationObserver` 观察 **`document` 本身**，解析器创建 `<html>` 时触发；
///   这里只要求「执行时 `documentElement` 存在」，**不**声称比页面自己的脚本更早 ——
///   一次 mutation 回调是微任务，完全可能被解析器已经执行过的 `<head>` 脚本排在后面；
/// - MutationObserver 不可用 / 已经过了 loading 阶段 → `DOMContentLoaded` 兜底；
/// - 上游抛错时记一笔 `window.__FNOS_UPSTREAM_ERROR__` 便于现场排查。
fn wrap_upstream(content: &str) -> String {
    format!(
        "(function () {{\n\
         var run = function () {{\n{content}\n}};\n\
         var started = false;\n\
         function start() {{\n\
           if (started) return;\n\
           started = true;\n\
           try {{ run(); }} catch (e) {{ window.__FNOS_UPSTREAM_ERROR__ = String((e && e.message) || e); }}\n\
         }}\n\
         if (document.documentElement) {{ start(); return; }}\n\
         var mo = null;\n\
         if (typeof MutationObserver === 'function') {{\n\
           try {{\n\
             mo = new MutationObserver(function () {{\n\
               if (!document.documentElement) return;\n\
               mo.disconnect();\n\
               start();\n\
             }});\n\
             mo.observe(document, {{ childList: true, subtree: true }});\n\
           }} catch (e) {{ mo = null; }}\n\
         }}\n\
         document.addEventListener('DOMContentLoaded', start);\n\
         if (document.readyState !== 'loading') start();\n\
         }})();\n"
    )
}

/// 生产入口：配置 → initialization_script。
///
/// **注入关闭时在读壁纸之前就返回**（Review fix round 1 / Minor 1）：早先的写法是
/// `build_init_script_with(cfg, load_wallpaper(cfg))` —— 参数先求值，于是哪怕
/// `inject_enabled == false`（脚本最终一定是空的），也会去配置目录读一次壁纸，
/// 配置里写了个不存在/超大/非法的名字时还会打出一行「登录壁纸读取失败（已跳过）」这种
/// 与用户实际状态无关的噪声。现在关态一次文件 IO 都不做。
///
/// **昂贵**：会读壁纸（最多 8 MiB）、对 15 个图标做 base64（约 1 MiB）、拼装约 500 KB
/// 文本资产。调用方一律经 `commands::init_script_cached` 走缓存，不要直接调
/// （P0-2：每开一个标签页都重新做一遍是纯浪费）。
pub fn build_init_script(cfg: &Config) -> String {
    if !cfg.shell.inject_enabled {
        return String::new();
    }
    build_init_script_with(cfg, load_wallpaper(cfg))
}

/// 初始化脚本的**内容指纹**——只覆盖「会改变脚本正文」的那些配置项。
///
/// 用途：`commands::init_script_cached` 用它判断缓存能不能复用。**必须漏得少、不能漏多**：
///
/// - 漏一项 → 用户改了配置、新开的标签页却仍是旧脚本（最难查的一类问题）；
/// - 多算无关项 → 缓存命中率下降，只是白重建一次（可接受）。
///
/// 因此这里把 `mods` / `local` **整段**序列化进指纹（它们全都原样进脚本），shell 段只取
/// 真正下发的两个键。`homeUrl` / `nasUrl` / `window` 不进脚本（宿主私有），故不进指纹。
///
/// 不含壁纸的**文件内容**：壁纸由文件名决定，而导入路径落盘的名字带内容指纹
///（`config::stored_wallpaper_name`），「换了图」必然表现为「名字变了」。
pub fn script_fingerprint(cfg: &Config) -> String {
    // 序列化 `Config` 的这几段不可能失败（纯数据），失败就退化成「永不命中」的空串。
    serde_json::to_string(&serde_json::json!({
        "inject": cfg.shell.inject_enabled,
        "dock": cfg.shell.dock_auto_hide,
        "keepalive": cfg.shell.keep_alive_minutes,
        "perfect": perfect_icon_enabled(cfg),
        "wallpaper": cfg.local.login_wallpaper_file_name,
        "mods": &cfg.mods,
        "local": &cfg.local,
    }))
    .unwrap_or_default()
}

/// `assets` 段（9 个文本资源，约 289 KB）的 JSON——静态，进程内只序列化一次。
///
/// 未缓存时每次装配都要把这 289 KB 的 CSS / mod.js 重新转义一遍（本机实测 **9.7 ms**），
/// 而它与配置**完全无关**：同样的字节被算了几十遍。
fn assets_json() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut map = serde_json::Map::new();
        for (name, text) in assets().files {
            map.insert((*name).to_string(), json!(text));
        }
        serde_json::to_string(&Value::Object(map)).expect("assets 全是字符串，必然可序列化")
    })
}

/// 14 个完美图标的 JSON 成员（`"<key>":"data:image/png;base64,…"`，已转义），按 key 升序。
///
/// 与 [`prefect_binary_json`] 的关系：后者 = `{` + 这些成员用 `,` 连起来 + `}`
/// （`serde_json::Map` 是 BTreeMap，键序必须升序，输出才与优化前逐字节一致）。
fn prefect_icon_members() -> &'static [(&'static str, String)] {
    static CACHE: OnceLock<Vec<(&'static str, String)>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut members: Vec<(&'static str, String)> = prefect_icons()
                .iter()
                .map(|(key, bytes)| {
                    let url = format!("data:image/png;base64,{}", base64::encode(bytes));
                    let member = format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("键都是 ASCII 文件名"),
                        serde_json::to_string(&url).expect("data URL 必然可序列化"),
                    );
                    (*key, member)
                })
                .collect();
            members.sort_by(|a, b| a.0.cmp(b.0));
            members
        })
        .as_slice()
}

/// `binaryAssets` 里**只有图标**时的整段 JSON（base64 + 转义 + 拼接，总共只做一次）。
fn prefect_binary_json() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        let mut out = String::with_capacity(1_100_000);
        out.push('{');
        for (i, (_, member)) in prefect_icon_members().iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(member);
        }
        out.push('}');
        out
    })
}

/// 壁纸成员的缓存槽：`(缓存键, JSON 成员)`。
///
/// 单条就够：一个进程同一时间只有一张登录壁纸在用（换图必然换名，见 [`wallpaper_member`]）。
type WallpaperCacheSlot = std::sync::Mutex<Option<(String, std::sync::Arc<str>)>>;

/// 一个登录壁纸的 JSON 成员（`"<key>":"data:<mime>;base64,…"`），**按壁纸指纹做单条缓存**。
///
/// 缓存键 = 文件名 + mime + 字节数。为什么够用：导入路径落盘的名字由
/// `config::stored_wallpaper_name` 生成，**名字里带内容指纹**，「换了图」必然换名
/// （`script_fingerprint` 用的也是同一个假设）；字节数再挡一层「同名但换了大小」。
///
/// 这样每次装配只付一次 base64（≤8 MiB）+ 一次转义，而不是每次都付。
fn wallpaper_member(asset: &WallpaperAsset) -> std::sync::Arc<str> {
    static CACHE: OnceLock<WallpaperCacheSlot> = OnceLock::new();
    let key = format!("{}|{}|{}", asset.key, asset.mime, asset.bytes.len());
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    {
        let guard = cache.lock().expect("壁纸缓存锁不会中毒");
        if let Some((cached_key, member)) = guard.as_ref() {
            if *cached_key == key {
                return std::sync::Arc::clone(member);
            }
        }
    }
    // 锁外做 base64（最大 8 MiB，几十毫秒级），再做一次赋值。
    let url = asset.data_url();
    let member: std::sync::Arc<str> = std::sync::Arc::from(format!(
        "{}:{}",
        serde_json::to_string(&asset.key).expect("壁纸键来自磁盘文件名"),
        serde_json::to_string(&url).expect("data URL 必然可序列化"),
    ));
    *cache.lock().expect("壁纸缓存锁不会中毒") = Some((key, std::sync::Arc::clone(&member)));
    member
}

/// `window.__FNOS_SHELL__ = {…};` 之后的**静态尾巴**：本壳 7 个 inject 脚本 + 上游
/// `content-script.js` 的包装壳。与配置无关，只拼一次（省掉每次约 300 KB 的重复拷贝）。
fn static_tail() -> &'static str {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE.get_or_init(|| {
        let content = wrap_upstream(CONTENT_SCRIPT_JS);
        format!(
            "{SHIM_JS}\n{BOOTSTRAP_JS}\n{PERF_JS}\n{DOCK_JS}\n{KEEPALIVE_JS}\n\
             {WINDOWPOS_JS}\n{KEYS_JS}\n{content}\n"
        )
    })
}

/// `binaryAssets` 段：图标按需、壁纸有则带上。返回 `None` = 整个键不出现
///（不是空对象——默认载荷必须与 T13a 逐字节一致）。
fn binary_assets_json(
    cfg: &Config,
    wallpaper: Option<&WallpaperAsset>,
) -> Option<Cow<'static, str>> {
    match (perfect_icon_enabled(cfg), wallpaper) {
        (false, None) => None,
        // 最常见的一种：只开图标、没有壁纸 → 直接复用缓存好的整段 JSON
        (true, None) => Some(Cow::Borrowed(prefect_binary_json())),
        // 有壁纸（或壁纸+图标）：图标成员与壁纸成员都是缓存好的，这里只做「按 key 合并」，
        // 不再重新 base64 / 重新转义大字节。
        _ => {
            let icons_on = perfect_icon_enabled(cfg);
            // 壁纸成员的缓存是 Arc：整个合并过程只借用、不复制这一大段 base64。
            let wall_member = wallpaper.map(wallpaper_member);
            let mut members: Vec<(&str, &str)> = Vec::new();
            if icons_on {
                for (key, member) in prefect_icon_members() {
                    members.push((*key, member.as_str()));
                }
            }
            if let (Some(asset), Some(member)) = (wallpaper, wall_member.as_deref()) {
                members.push((asset.key.as_str(), member));
            }
            // 键序升序（与 serde_json 的 BTreeMap 一致）
            members.sort_by(|a, b| a.0.cmp(b.0));

            let mut capacity = if icons_on { 1_100_000 } else { 64 };
            if let Some(asset) = wallpaper {
                capacity += asset.bytes.len() / 3 * 4 + 64;
            }
            let mut out = String::with_capacity(capacity);
            out.push('{');
            for (i, (_, member)) in members.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(member);
            }
            out.push('}');
            Some(Cow::Owned(out))
        }
    }
}

/// 配置段 JSON（`window.__FNOS_SHELL__ =` 右边那个对象）。
///
/// **键序必须与 `serde_json::Map`（BTreeMap）的升序一致**：`assets` < `binaryAssets` <
/// `local` < `meta` < `mods` < `shell`。逐字节等价由测试
/// `assembled_script_is_byte_identical_to_reference` 锁着（对拍优化前的实现）。
fn payload_json_string(cfg: &Config, wallpaper: Option<&WallpaperAsset>) -> String {
    let mut estimate = assets_json().len() + 4096;
    if perfect_icon_enabled(cfg) {
        estimate += prefect_binary_json().len();
    }
    if let Some(asset) = wallpaper {
        estimate += asset.bytes.len() / 3 * 4 + 128;
    }
    let mut out = String::with_capacity(estimate);

    out.push_str("{\"assets\":");
    out.push_str(assets_json());
    if let Some(binary) = binary_assets_json(cfg, wallpaper) {
        out.push_str(",\"binaryAssets\":");
        out.push_str(binary.as_ref());
    }
    out.push_str(",\"local\":");
    out.push_str(&small_json(&json!(&cfg.local)));
    out.push_str(",\"meta\":");
    out.push_str(&small_json(&json!(Meta {
        shell_version: SHELL_VERSION,
        mods_commit: MODS_COMMIT,
        mods_version: MODS_VERSION,
    })));
    out.push_str(",\"mods\":");
    out.push_str(&small_json(&json!(&cfg.mods)));
    // shell 段**只发页面真正消费的键**（T14c）。`ShellConfig` 里的 homeUrl / nasUrl /
    // window 是宿主私有（页面没有理由拿到），所以这里手写一个窄对象，而不是把整个
    // ShellConfig 序列化下去。消费方：`inject/dock.js`（初始态）与 shim 转调的
    // `__FNOS_APPLY_SHELL__`（免刷新态，`commands::apply_to_page`）。
    out.push_str(",\"shell\":");
    out.push_str(&small_json(&json!({
        "dockAutoHide": cfg.shell.dock_auto_hide,
        // T14c：登录保活心跳的间隔（分钟；0 = 关闭）。消费方 `inject/keepalive.js`。
        "keepAliveMinutes": cfg.shell.keep_alive_minutes,
    })));
    out.push('}');
    out
}

/// 小对象的序列化（走同一个 serde_json，保证转义与键序与优化前完全一致）。
fn small_json(value: &Value) -> String {
    serde_json::to_string(value).expect("payload 片段是 serde Value，必然可序列化")
}

/// [`build_init_script`] 的**纯**内核：壁纸由调用方先读好（生产走 [`load_wallpaper`]，
/// 单测直接喂一个 [`WallpaperAsset`] 或 `None`）。这样「读文件」不会污染单测的封闭性。
///
/// ## `binaryAssets` 的两条规则（Task 13b）
///
/// 1. **按需**：只有 [`perfect_icon_enabled`] 为真时才嵌入 14 个图标；否则整个键**不出现**
///    （不是空对象）——默认载荷必须与 T13a 逐字节一致，否则每次建窗都白白多 1.1 MiB。
/// 2. **键小写**：shim 的 `assetIndex` 用小写键（`shim.js` 的 `String(k).toLowerCase()`），
///    而磁盘上的文件名有 camelCase（`panIndex.png`）。载荷里统一成小写，
///    与上游 `launchpadIconRedrawMap` 的规范写法（`prefect_icon/panindex.png`）也一致。
///
/// ## 性能（2026-12-09 性能轮）
///
/// 三段与配置无关的大字节（`assets` 289 KB、图标 base64 1.07 MB、脚本尾巴 300 KB）改成
/// 进程级 `OnceLock` 缓存；有壁纸时壁纸段仍是现拼。输出与优化前**逐字节相同**（对拍测试）。
pub fn build_init_script_with(cfg: &Config, wallpaper: Option<WallpaperAsset>) -> String {
    if !cfg.shell.inject_enabled {
        return String::new();
    }
    let payload = payload_json_string(cfg, wallpaper.as_ref());
    format!(
        "/* fnOS Desktop Shell init script v{ver} (mods {commit}) */\n\
         window.__FNOS_SHELL__ = {payload};\n\
         {tail}",
        ver = SHELL_VERSION,
        commit = MODS_COMMIT,
        payload = payload,
        tail = static_tail(),
    )
}

/// 第三方标签页的**最小注入脚本**：只保留标签快捷键（Ctrl+T / Ctrl+W / Ctrl+Tab）。
///
/// 为什么分档：完整载荷里的上游 mods、dock、windowpos、keepalive 都只对 **fnOS 页面**
/// 有意义。把它们注进外部应用标签会带来全文档观察器、向第三方 origin 发保活请求、
/// 安装 `chrome.*` 改变站点特性检测，以及最多 1.5 MB（图标 + 壁纸）的每页内存开销。
/// 标签快捷键依赖 `keys.js`（只写 `document.title`），必须在所有标签可用，所以留在核心档。
pub fn build_core_script() -> String {
    format!("/* fnOS Desktop Shell core v{SHELL_VERSION} */\n{KEYS_JS}\n")
}

/// 给「页面加载完成后补注入」的载荷加一道幂等闸门。
///
/// 原生弹窗的**首个文档**可能漏掉 `initialization_script`：WebView2 在
/// `SetNewWindow` 之后立刻开始导航，而 tauri 注册初始化脚本发生在建窗返回之前，
/// 页面快（缓存命中）时导航先完成。实测直接 `window.open('/signin')` 的弹窗里
/// 连 `__FNOS_SHELL__` 都没有，而 about:blank 起步、之后再导航的弹窗正常——
/// 漏的正是首个文档。
///
/// `on_page_load` 补注入覆盖这个缺口；正常执行过初始化脚本的文档已经带
/// `__FNOS_SHELL__`，这里直接返回，避免 dock / windowpos / shim 被装两遍。
pub fn guard_late_script(script: &str) -> String {
    if script.is_empty() {
        return String::new();
    }
    format!("(function(){{if(typeof window.__FNOS_SHELL__!=='undefined')return;{script}\n}})();")
}

/// 飞牛 FN Connect 的**域名族**——与上游签名判定（`content-script.js` 的
/// `hasFnOSSignature`，正则 `(\.fnnas\.cn)$|(\.fnos\.net)$|(\.5ddd\.com)$|(\.fynas\.net)$`）
/// 同一份清单。
///
/// ## 为什么运行时闸门必须认这一族（T14f 修复轮 1——用户实测「换了台 Win10 电脑装完注入
/// 不生效，还是原来的样式」）
///
/// 闸门原先只放行**配置里出现过**的 origin（`homeUrl` / `nasUrl` / 解析出的主地址）。
/// 而全新安装的配置里 `nasUrl` 是空的、`homeUrl` 是官网门户 `https://fnos.net/`：
/// 用户从门户经 FN Connect 进到自己的桌面（`https://<设备 id>.fnos.net/`）之后，
/// **这一篇文档以及之后每一篇文档都被闸门整份挡掉**——`__FNOS_SHELL__` 都不存在，
/// mods / dock / shim 一个字节都不执行，页面保持原生样式。桌面真实地址本来就无法预知
/// （FN Connect 的设备域名由服务端分配，本壳的设置窗也没有 NAS 地址输入框），
/// 所以放行判据只能落在**域名族**上，而不能是配置里的字面量。
///
/// 安全边界不变：这些域名都是飞牛自有的（第三方注册不到 `*.fnos.net`），而且这正是上游
/// mod 自己用来「自动注入」的同一份清单——闸门不会比它保护的载荷更宽松。
pub const FNOS_FAMILY_DOMAINS: [&str; 4] = ["fnnas.cn", "fnos.net", "5ddd.com", "fynas.net"];

/// `host` 是否属于 [`FNOS_FAMILY_DOMAINS`] 的**子域**（`ea121314.fnos.net` 是；
/// 裸域 `fnos.net` 不是——上游签名正则也要求前导点，官网根域按设计不注入；
/// `evilfnos.net` / `fnos.net.evil.com` 都不是）。
///
/// 与闸门 JS 里的域名族正则同源（[`fnos_family_regex`]），两处判据必须一致：
/// 宿主侧 [`crate::commands`] 的「可信 origin」与页面侧的闸门放行的是同一批文档。
pub fn is_fnos_family_host(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    FNOS_FAMILY_DOMAINS.iter().any(|domain| {
        host.len() > domain.len() + 1
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
    })
}

/// 闸门 JS 里那段域名族正则（由 [`FNOS_FAMILY_DOMAINS`] 生成，清单只有一处）。
fn fnos_family_regex() -> String {
    let alternatives = FNOS_FAMILY_DOMAINS
        .iter()
        .map(|domain| domain.replace('.', "\\."))
        .collect::<Vec<_>>()
        .join("|");
    format!("/\\.({alternatives})$/i")
}

/// 给完整载荷加一道**多 origin**运行时闸门（主页面 / 完整档标签 / 弹窗共用）。
///
/// `initialization_script` 对 webview 里的每一篇文档都执行，而主页面/tab 会在同一
/// Webview 内导航。没有这道闸门，主标签一旦跳到第三方站点，`__FNOS_SHELL__`、shim、
/// dock/windowpos/keepalive 仍会在该站点执行。放行两类文档：
///
/// 1. **配置里出现过的 origin**（`homeUrl` / `nasUrl` / 用户白名单 / 解析出的主地址）；
/// 2. **飞牛域名族的子域**（[`FNOS_FAMILY_DOMAINS`]）——FN Connect 的设备域名无法预先配置，
///    少了这一条，全新安装的机器进到桌面后整份载荷都不执行（见该常量的文档）。
///
/// **原生弹窗走的是同一个闸门**（原先那个「只收一个 origin」的 `wrap_popup_script` 已合并
/// 到这里）：`initialization_script` 是按 webview 注册的，对弹窗里每一次文档都执行，而弹窗
/// 的注册判据（宿主侧）只能说明「它是从 fnOS 页面开出来的」，说明不了**最终文档**还是 fnOS。
/// 登录弹窗的典型形态是 `about:blank` 起步、再由 opener 导航到 `platform.deepseek.com`
/// 这类第三方地址——没有闸门，整份 mods / dock / keepalive / shim 会在第三方登录页上执行
/// （装本壳样式、向第三方 origin 发保活、用 `document.title` 发 `FNOSREPORT:…`）。
///
/// `about:blank` 的 origin 继承自 opener（会等于 fnOS），但协议不是 http(s)，
/// 所以**故意不在 about:blank 上执行**；等它导航到真正的 fnOS 文档时再执行，
/// 于是 fnOS 自己的 `/signin` 弹窗（无论直接打开还是 about:blank 转过去）照旧拿到完整载荷。
///
/// 脚本正文原样包在函数里：载荷本身由多个 IIFE + 一次 `window.__FNOS_SHELL__` 赋值组成，
/// 不依赖顶层 `var`/函数声明的全局可见性（见 `inject/*.js` 的写法）。
pub fn wrap_origin_script(origins: &[String], script: &str) -> String {
    if origins.is_empty() || script.is_empty() {
        return String::new();
    }
    // origin 来自 `url::Url::origin().ascii_serialization()`，这里仍走 JSON 转义：
    // 闸门是安全边界，不能因为调用方将来传入别的东西就产生字符串/代码注入。
    let origins_json = serde_json::to_string(origins).expect("origin 列表序列化不会失败");
    let family_regex = fnos_family_regex();
    format!(
        "(function(){{try{{var p=location.protocol;\
         if(p!=='http:'&&p!=='https:')return;\
         if({origins_json}.indexOf(location.origin)<0\
         &&!{family_regex}.test((location.hostname||'').toLowerCase()))return;}}catch(e){{return;}}\n\
         {script}\n}})();\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// 解析脚本开头的配置段：`window.__FNOS_SHELL__ = {…};` 里的那个对象。
    fn payload_json(script: &str) -> serde_json::Value {
        let start = script.find('{').expect("配置段起始 '{'");
        let end = script.find("};\n").expect("配置段结束 '};'");
        serde_json::from_str(&script[start..=end]).expect("配置段必须是合法 JSON")
    }

    /// 单测一律走**纯**内核：`build_init_script` 会去读真实配置目录里的壁纸，
    /// 那会让断言依赖开发者机器上的 `config.json`（不可重复）。
    fn script(cfg: &Config) -> String {
        build_init_script_with(cfg, None)
    }

    /// 与 `config.rs` 同一套「按 tag + pid 建独立临时目录」的做法（并行测试不互相污染）。
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("fnos-inj-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn binary_assets(v: &serde_json::Value) -> &serde_json::Map<String, serde_json::Value> {
        v.get("binaryAssets")
            .and_then(|b| b.as_object())
            .expect("载荷必须有 binaryAssets 对象")
    }

    #[test]
    fn script_has_five_sections_in_order() {
        let s = script(&Config::default());
        // 锚点必须带 ` = `：shim.js/bootstrap.js 里也有 `W.__FNOS_SHELL__`，只用
        // `__FNOS_SHELL__` 会让载荷整体挪到 shim 之下时本测试仍然通过。
        let i_cfg = s.find("window.__FNOS_SHELL__ = ").expect("config section");
        let i_shim = s.find("fnos-desktop-shell").expect("shim section");
        let i_boot = s.find("__FNOS_BOOTSTRAP__").expect("bootstrap section");
        // 软件渲染降级段（T14g）用它的根 class 名（别处都不出现）
        let i_perf = s.find("fnos-software-render").expect("perf section");
        // dock 段的锚点用它的 class 名：shim 对 `__FNOS_APPLY_SHELL__` 的**引用**在 shim
        // 段里就出现了，不能当 dock 段的锚点（否则 dock 挪到上游之后本测试仍绿）。
        let i_dock = s.find("fnos-shell-dock-autohide").expect("dock section");
        // keepalive 段的锚点用它的诊断口名（dock 段里没有这个名字）
        let i_keep = s
            .find("__FNOS_KEEPALIVE_TICK__")
            .expect("keepalive section");
        // windowpos 段用它的诊断口名
        let i_pos = s
            .find("__FNOS_WINDOWPOS_STATE__")
            .expect("windowpos section");
        // keys 段用它的控制前缀字面量（别处都不出现）
        let i_keys = s.find("FNOSKEY:").expect("keys section");
        let i_cs = s.find("hasFnOSSignature").expect("upstream content-script");
        assert!(
            i_cfg < i_shim
                && i_shim < i_boot
                && i_boot < i_perf
                && i_perf < i_dock
                && i_dock < i_keep
                && i_keep < i_pos
                && i_pos < i_keys
                && i_keys < i_cs,
            "段落顺序必须是 配置→shim→bootstrap→perf→dock→keepalive→windowpos→keys→上游"
        );
    }

    /// 闸门本身（弹窗与主页面共用）：非 http(s) 与第三方文档不得执行整份脚本。
    #[test]
    fn gate_rejects_non_http_and_third_party_documents() {
        let payload = script(&Config::default());
        let origins = vec!["https://nas.example.com".to_string()];
        let wrapped = wrap_origin_script(&origins, &payload);
        assert!(
            wrapped.starts_with("(function(){try{var p=location.protocol;"),
            "闸门必须先检查协议"
        );
        assert!(
            wrapped.contains("p!=='http:'&&p!=='https:'"),
            "about: 等非 http(s) 文档直接返回（about:blank 的 origin 继承自 opener）"
        );
        assert!(
            wrapped.contains("[\"https://nas.example.com\"].indexOf(location.origin)<0"),
            "origin 必须逐字比对（JSON 转义后的数组）"
        );
        assert!(
            wrapped.contains(".indexOf(location.origin)<0&&!"),
            "配置 origin 与域名族是「或」的关系（少一个 `!` 就变成全放行/全挡）"
        );
        assert!(wrapped.contains("return;"), "不匹配的文档必须提前返回");
        assert!(wrapped.contains(&payload), "闸门内必须原样保留完整载荷");
        assert!(
            wrapped.trim_end().ends_with("})();"),
            "载荷必须包在函数作用域里"
        );
        assert!(
            wrap_origin_script(&[], &payload).is_empty(),
            "空 origin 列表不得生成脚本"
        );
        assert!(
            wrap_origin_script(&origins, "").is_empty(),
            "空载荷不得生成脚本"
        );
    }

    /// 页面加载后的补注入必须先看 `__FNOS_SHELL__`，避免正常初始化脚本执行过的
    /// 文档被装第二遍（dock / windowpos 会重复挂观察器）。
    #[test]
    fn late_injection_skips_documents_that_already_ran_the_payload() {
        let gated = wrap_origin_script(&["https://nas.example.com".to_string()], "PAYLOAD_BODY");
        let late = guard_late_script(&gated);
        let guard_at = late
            .find("typeof window.__FNOS_SHELL__!=='undefined'")
            .expect("幂等判据");
        let gate_at = late.find("location.origin").expect("origin 闸门");
        let body_at = late.find("PAYLOAD_BODY").expect("载荷正文");
        assert!(
            guard_at < gate_at && gate_at < body_at,
            "顺序必须是 幂等判据 → origin 闸门 → 载荷"
        );
        assert!(
            late.trim_end().ends_with("})();"),
            "补注入必须包在函数作用域里"
        );
        assert!(guard_late_script("").is_empty(), "空脚本不得生成补注入");
    }

    /// 主页面/完整档标签允许多个配置 origin（homeUrl + nasUrl）。
    #[test]
    fn origin_script_allows_each_configured_origin() {
        let payload = script(&Config::default());
        let origins = vec![
            "https://fnos.net".to_string(),
            "https://nas.example.com".to_string(),
        ];
        let wrapped = wrap_origin_script(&origins, &payload);
        assert!(wrapped.contains("[\"https://fnos.net\",\"https://nas.example.com\"]"));
        assert!(wrapped.contains(".indexOf(location.origin)<0"));
        assert!(wrapped.contains(&payload), "闸门内必须原样保留完整载荷");
        assert!(
            wrap_origin_script(&[], &payload).is_empty(),
            "空 origin 列表不得生成脚本"
        );
    }

    /// T14f 修复轮 1（用户实测「换了台 Win10 电脑装完注入不生效，还是原来的样式」）：
    /// 闸门必须放行**飞牛域名族**，否则全新安装的机器（`nasUrl` 为空、`homeUrl` 是官网门户）
    /// 在自己的 FN Connect 桌面上一个字节都注入不进去。
    ///
    /// 锁三层，缺一层这个回归就能静默复活：
    /// ① 纯函数的域名族判据（含「裸域不算」「像但不是」的负例）；
    /// ② 生成的闸门 JS 里必须真的有那段正则，且由 [`FNOS_FAMILY_DOMAINS`] 生成（清单只有一处）；
    /// ③ 判据是「配置 origin **或** 域名族」，不是二选一。
    #[test]
    fn origin_gate_allows_the_fnos_domain_family() {
        for host in [
            "ea121314.fnos.net",
            "a.b.fnos.net",
            "wechat-on-cloud-main.ea121314.fnos.net",
            "abc.5ddd.com",
            "abc.fnnas.cn",
            "abc.fynas.net",
            "EA121314.FNOS.NET",
            "ea121314.fnos.net.",
        ] {
            assert!(is_fnos_family_host(host), "域名族子域必须放行：{host}");
        }
        for host in [
            "fnos.net", // 裸域：上游签名正则要求前导点，官网根域按设计不注入
            "5ddd.com",
            ".fnos.net",
            "evilfnos.net",
            "notfnos.net",
            "fnos.net.evil.com",
            "fnos.net.cn",
            "192.168.1.10",
            "localhost",
            "",
        ] {
            assert!(!is_fnos_family_host(host), "不得放行：{host}");
        }

        let payload = script(&Config::default());
        let wrapped = wrap_origin_script(&["https://fnos.net".to_string()], &payload);
        assert!(
            wrapped.contains(&fnos_family_regex()),
            "闸门必须带上由常量生成的域名族正则：{}",
            fnos_family_regex()
        );
        for domain in FNOS_FAMILY_DOMAINS {
            assert!(
                wrapped.contains(&domain.replace('.', "\\.")),
                "{domain} 必须出现在闸门正则里"
            );
        }
        assert!(
            wrapped.contains("(location.hostname||'').toLowerCase()"),
            "域名族按 hostname 判，且大小写不敏感"
        );
        // 配置 origin 与域名族是「或」：两边的文档都要能执行完整载荷（逐字锁判据形状）
        assert!(
            wrapped.contains(&format!(
                "[\"https://fnos.net\"].indexOf(location.origin)<0&&!{}.test((location.hostname||'').toLowerCase()))return;",
                fnos_family_regex()
            )),
            "闸门判据形如「origin 在清单里 **或** hostname 属于域名族」：{wrapped}"
        );
    }

    /// P0-3：标签页快捷键段只认白名单动作，且不得抢页面编辑区的按键。
    #[test]
    fn keys_section_is_narrow_and_whitelisted() {
        let js = include_str!("../inject/keys.js");
        assert!(
            js.contains("var KEY_TITLE_PREFIX = 'FNOSKEY:';"),
            "控制前缀必须是 FNOSKEY:"
        );
        for act in ["'next'", "'prev'", "'close'", "'new'"] {
            assert!(js.contains(act), "白名单动作缺失：{act}");
        }
        // 只有真要消费时才 preventDefault；不得整键拦截
        assert!(js.contains("e.preventDefault()"), "消费时才阻止默认行为");
        assert!(js.contains("if (!action) return;"), "非白名单按键一律不碰");
        // 编辑区守卫 + 只认物理 Ctrl + 不连发 + 不碰 Alt/Meta
        assert!(js.contains("isContentEditable"), "编辑区不得抢键");
        assert!(js.contains("if (!e.ctrlKey || e.altKey || e.metaKey) return null;"));
        assert!(js.contains("e.repeat"), "长按不连发");
        // 不碰 DOM 内容、不开 IPC
        assert!(
            !js.contains("innerHTML") && !js.contains("invoke("),
            "不写页面内容、不开 IPC"
        );
        // 标题用完要还回去（否则标签标题会一直显示控制串）
        assert!(
            js.contains("FNOSKEY:') !== 0") || js.contains("indexOf(KEY_TITLE_PREFIX)"),
            "控制标题要还原"
        );
    }

    /// T14c：桌面内窗口默认居中，且**只对新窗口动手一次**（不干预用户拖动）。
    #[test]
    fn window_positions_are_centered_once() {
        let js = include_str!("../inject/windowpos.js");
        assert!(
            js.contains("trim-ui__app-layout--window"),
            "只认 fnOS 自己的窗口类，不碰别的元素"
        );
        assert!(
            js.contains("el.style.left =") && js.contains("el.style.top ="),
            "居中用普通内联赋值（不加 !important：用户拖动/窗口管理器仍然优先）"
        );
        assert!(
            js.contains("WeakSet"),
            "必须记下已处理过的窗口（只居中一次）"
        );
        assert!(
            !js.contains("setProperty"),
            "不得用 setProperty 抢优先级（那会盖掉窗口管理器的定位）"
        );
        assert!(
            js.contains("m.availW - m.w") && js.contains("m.availH - m.h"),
            "居中按内容区与窗口的实测尺寸算"
        );
        assert!(
            js.contains("w >= avail.w - 4"),
            "铺满内容区的最大化窗口不得被改动（按内容盒计算）"
        );
        assert!(js.contains("W.top === W.self"), "只在顶层文档工作");
        assert!(!js.contains("innerHTML"), "不写页面内容");
    }

    /// T14c 修复轮 16（用户实测：窗口「会跳动到居中」而不是一开始就居中）：落位必须发生在
    /// **观察回调返回之前**（= DOM 插入与首帧之间），且不得再有去抖合并窗；尺寸一时量不到
    /// 时要先按住（visibility），免得它以级联位置先露一脸。
    #[test]
    fn window_positions_land_before_first_paint() {
        let js = include_str!("../inject/windowpos.js");
        assert!(
            js.contains("addedNodes"),
            "观察回调必须只处理新增节点（同步落位的入口）"
        );
        assert!(
            !js.contains("SCAN_DELAY_MS") && !js.contains("scheduleScan"),
            "不得再有延迟合并扫描：那正是「先出现在级联位置、再跳一下」的来源"
        );
        let on_mut = js.find("function onMutations").expect("必须有观察回调");
        let body = window(js, on_mut, 700);
        assert!(
            body.contains("place("),
            "回调体里必须**同步**调 place（不是排进 setTimeout/rAF 再落位）"
        );
        assert!(
            js.contains("visibility") && js.contains("held"),
            "尺寸量不到时先按住（宁可晚一帧出现，也不要先出现在错的位置）"
        );
        let place = js.find("function place(").expect("必须有 place");
        let place_body = window(js, place, 500);
        assert!(
            place_body.find("attempt(el)").unwrap_or(usize::MAX)
                < place_body
                    .find("requestAnimationFrame")
                    .unwrap_or(usize::MAX),
            "place 的第一件事必须是同步 attempt，重试只是补正"
        );
    }

    /// T14c 修复轮 17（用户要求：窗口→最大化→窗口 往返后依然居中）：只观察**窗口自己**的
    /// class/style 变更，进了「铺满内容区」记一笔，回到窗口形态时重新居中一次。
    #[test]
    fn window_stays_centered_across_maximize_round_trip() {
        let js = include_str!("../inject/windowpos.js");
        assert!(
            js.contains("attributeFilter: ['class', 'style']"),
            "形态切换只从窗口自己的 class/style 变更上看（不订阅整页属性变更）"
        );
        assert!(
            js.contains("st.obs.observe(el"),
            "属性观察必须挂在窗口元素上（逐窗口、有界）"
        );
        assert!(
            js.contains("function isMaximized") && js.contains("wasMax"),
            "必须有「最大化形态」判定与往返记忆"
        );
        let on_attr = js
            .find("function onWindowAttrs")
            .expect("必须有形态切换的处理函数");
        let body = window(js, on_attr, 900);
        assert!(
            body.contains("isMaximized(el)) { st.wasMax = true; return; }"),
            "最大化形态只记一笔，不动位置（位置由样式覆盖处理）"
        );
        assert!(
            body.contains("if (st.wasMax) { st.wasMax = false; centerWindow(el); return; }"),
            "回到窗口形态必须重新居中"
        );
        assert!(
            body.contains("userDragging(el)") && body.contains("recordRatio(st, el, m)"),
            "比例只在用户拖动（指针按在窗口上）时记录：fnOS 写的位置不是用户意图（修复轮 19）"
        );
        assert!(
            body.contains("applyRatio(st, el, m)"),
            "非用户写入必须当场按比例纠正（否则「一开始居中、然后跳走」）"
        );
    }

    /// T14c 修复轮 18（用户要求：外壳程序窗口在 Windows 上最大化/还原时，程序内打开的应用
    /// 窗口保持居中）：订阅 resize，按**记下来的**中心偏移比例重算位置 —— 不能从当前位置
    /// 现算（fnOS 自己也会在尺寸变化时写位置，实测外壳最大化时它把 50,90 改成 165,202），
    /// 并且要有一次补正兜住「fnOS 晚于我们写」。
    #[test]
    fn window_stays_centered_when_the_shell_viewport_resizes() {
        let js = include_str!("../inject/windowpos.js");
        assert!(
            js.contains("addEventListener('resize'"),
            "必须订阅外壳视口尺寸变化（最大化/还原走的就是它）"
        );
        assert!(js.contains("function applyRatio"), "必须按比例重算位置");
        assert!(
            js.contains("m.availW / 2 + st.ratioX * (m.availW / 2) - m.w / 2"),
            "比例 0 必须落在正中（这是「保持居中」的算式）"
        );
        assert!(
            js.contains("st.ratioX = 0;") && js.contains("st.ratioY = 0;"),
            "居中落位时比例必须归零"
        );
        assert!(
            js.contains("REFLOW_SETTLE_MS"),
            "必须有一次补正（fnOS 可能晚于我们写位置）"
        );
        assert!(
            js.contains("wroteLeft") && js.contains("wroteTop"),
            "属性观察要能分辨「我们自己写的那一次」，不然会把空写当用户拖动记账"
        );
        let reflow = js.find("function reflow").expect("必须有 reflow");
        let body = window(js, reflow, 600);
        assert!(
            body.contains("continue;") && body.contains("applyRatio(st, el, m)"),
            "reflow 要跳过最大化形态的窗口，其余按比例摆正"
        );
    }

    /// 取源码里的一段（从 `start` 起 `len` 字节，自动退到字符边界）。
    ///
    /// 中文注释一个字 3 字节，固定长度切片随时可能切在半个字上（`&s[a..b]` 会 panic）；
    /// 本 helper 用 `is_char_boundary` 退到最近边界，断言失败时最多是「这段里没找到」。
    fn window(src: &str, start: usize, len: usize) -> &str {
        let mut end = (start + len).min(src.len());
        while end > start && !src.is_char_boundary(end) {
            end -= 1;
        }
        &src[start..end]
    }

    #[test]
    fn shell_section_is_narrow_and_defaults_off() {
        // T14c：shell 段是**手写的窄对象**，只带页面消费的两个键（dockAutoHide /
        // keepAliveMinutes）；把整个 ShellConfig 序列化下去会把宿主私有的
        // homeUrl / nasUrl / window 一并交给页面。
        let v = payload_json(&script(&Config::default()));
        let shell = v
            .get("shell")
            .and_then(|s| s.as_object())
            .expect("载荷必须有 shell 对象");
        assert_eq!(
            shell.get("dockAutoHide").and_then(|b| b.as_bool()),
            Some(false),
            "Dock 自动隐藏默认关（config.rs::ShellConfig::default）"
        );
        assert_eq!(
            shell.get("keepAliveMinutes").and_then(|n| n.as_u64()),
            Some(10),
            "保活心跳默认 10 分钟（config.rs::ShellConfig::default）"
        );
        assert_eq!(shell.len(), 2, "shell 段只允许这两个键");
        assert!(
            v.get("homeUrl").is_none() && v.get("nasUrl").is_none() && v.get("window").is_none(),
            "宿主私有的 shell 字段不得出现在载荷顶层"
        );

        // 打开/改间隔后经同一通道下发；camelCase 键名（dock.js / keepalive.js 读 SHELL.shell.*）
        let mut on = Config::default();
        on.shell.dock_auto_hide = true;
        on.shell.keep_alive_minutes = 0; // 0 = 关闭心跳
        let payload = payload_json(&script(&on));
        assert_eq!(payload["shell"]["dockAutoHide"], json!(true));
        assert_eq!(payload["shell"]["keepAliveMinutes"], json!(0));
    }

    #[test]
    fn payload_carries_all_assets_and_mods_config() {
        let mut cfg = Config::default();
        cfg.mods.brand_color = "#123456".into();
        let s = script(&cfg);
        assert!(s.contains("\"brandColor\":\"#123456\""));

        // 必须断言**解析后**的 `assets` 对象。对整串做 `s.contains(name)` 恒真：7 个 CSS 名已由
        // bootstrap.js 的 CSS_FILES 列出（bootstrap.js:23），`mod.js` 出现在 shim.js/bootstrap.js，
        // `content-script.js` 只出现在 shim.js 的注释里（shim.js:2）。所以清空 `assets()`、或把某个
        // 键改名（`include_str!` 只校验路径，编译器从不校验键字符串）都不会让旧断言变红。
        let v = payload_json(&s);
        let assets = v
            .get("assets")
            .and_then(|a| a.as_object())
            .expect("载荷必须有 assets 对象");

        let mut got: Vec<&str> = assets.keys().map(String::as_str).collect();
        got.sort_unstable();
        let mut want = [
            "basic_mod.css",
            "windows_titlebar_mod.css",
            "mac_titlebar_mod.css",
            "classic_launchpad_mod.css",
            "spotlight_launchpad_mod.css",
            "desktop_icon_mod.css",
            "lockscreen_mod.css",
            "mod.js",
            "prefect_icon/icon-map.json",
        ];
        want.sort_unstable();
        assert_eq!(
            got.as_slice(),
            want.as_slice(),
            "assets 键集必须恰好是这 9 个文本资源"
        );
        assert_eq!(assets.len(), 9, "assets 条目数必须恰好是 9");
        assert!(
            !assets.contains_key("content-script.js"),
            "content-script.js 是末尾直接执行的上游脚本，不是 assets 条目"
        );
        for key in assets.keys() {
            assert!(
                !key.ends_with(".png"),
                "assets 只承载文本，不得含二进制键 {key}"
            );
        }
        // T13b 的门槛：默认配置（完美图标关闭、没有壁纸）时 `binaryAssets` **整个键都不出现**。
        // 这条断言是「默认载荷没有变大」的机械锁——空对象也会让每次建窗多解析一段 JSON，
        // 而 14 个图标的 base64 有 1 MiB 量级（见 payload_size_off_and_on）。
        assert!(
            v.get("binaryAssets").is_none(),
            "未配置完美图标且没有壁纸时不得输出 binaryAssets（默认载荷必须与 T13a 一致）"
        );
    }

    /// 第三方标签的核心脚本只保留快捷键：不得再带上游 mods、dock、windowpos、保活或
    /// chrome.* 兼容层（这些只对 fnOS 页面有意义，注到外部标签是纯开销与误伤）。
    #[test]
    fn core_script_is_keys_only() {
        let s = build_core_script();
        assert!(s.contains(KEYS_JS), "核心脚本必须包含 keys.js");
        assert!(s.contains("FNOSKEY:"), "快捷键前缀必须在");
        for (name, section) in [
            ("shim", SHIM_JS),
            ("bootstrap", BOOTSTRAP_JS),
            ("perf", PERF_JS),
            ("dock", DOCK_JS),
            ("keepalive", KEEPALIVE_JS),
            ("windowpos", WINDOWPOS_JS),
            ("content-script", CONTENT_SCRIPT_JS),
        ] {
            assert!(!s.contains(section), "核心脚本不得包含 {name}");
        }
    }

    #[test]
    fn upstream_is_wrapped_until_document_element_exists() {
        let s = script(&Config::default());
        // 上游源码必须**逐字**保留（只包裹、不修改 vendored 代码）
        assert!(
            s.contains(CONTENT_SCRIPT_JS),
            "上游 content-script 必须逐字出现在载荷里"
        );
        // 且必须在「等到 documentElement」的壳内：否则 WebView2 的
        // AddScriptToExecuteOnDocumentCreated 会在 documentElement/head 还是 null 时执行，
        // 上游第一句 appendChild 就抛 TypeError，整条注入链静默失效。
        assert!(
            s.contains("function start() {"),
            "缺少等到 documentElement 的启动壳"
        );
        assert!(
            s.contains("mo.observe(document, { childList: true, subtree: true })"),
            "壳必须观察 document 本身（documentElement 还不存在时观察的是 document）"
        );
        assert!(
            s.contains("document.addEventListener('DOMContentLoaded', start)"),
            "MutationObserver 不可用时要有 DOMContentLoaded 兜底"
        );
        assert!(
            s.contains("window.__FNOS_UPSTREAM_ERROR__"),
            "上游抛错要留可观测痕迹"
        );
        // 壳必须在 shim/bootstrap 之后（shim 提供 chrome.*，bootstrap 先登记兜底）
        let i_boot = s.find("__FNOS_BOOTSTRAP__").expect("bootstrap section");
        let i_wrap = s.find("function start() {").expect("wrapper");
        assert!(i_boot < i_wrap, "启动壳必须排在 bootstrap 之后");
    }

    #[test]
    fn injection_disabled_yields_empty_script() {
        let mut cfg = Config::default();
        cfg.shell.inject_enabled = false;
        assert!(build_init_script(&cfg).is_empty());
        // 关掉注入时连壁纸也不该被读进来（更不该出现在脚本里）
        cfg.mods.launchpad_icon_scale_enabled = true;
        cfg.local.login_wallpaper_file_name = Some("wallpaper.png".into());
        assert!(build_init_script(&cfg).is_empty());
    }

    /// **Minor 1 的正面证据**：注入关闭时壁纸路径**一次文件 IO 都不做**。
    ///
    /// 只断言「脚本是空的」是不够的——旧实现同样返回空脚本，但它已经拿着配置里的名字去
    /// `Path::join` + `fs::metadata`/`fs::read` 过了（文件缺失时还会打一行「登录壁纸读取失败」
    /// 的噪声日志）。这里用**读文件尝试计数器**把「有没有走到 `fs::read`」变成可断言的事实：
    /// 关态必须是 0，而同一个配置把注入打开后必须是 1（否则计数器恒 0，上面的断言没有意义）。
    ///
    /// 计数器同样钉住 [`precheck_wallpaper_len`] 这道门在**读之前**：注入开着但壁纸超限时，
    /// 读尝试次数仍然是 0（见 `load_wallpaper_skips_missing_oversized_and_illegal_files`）。
    #[test]
    fn injection_off_does_not_touch_the_wallpaper_file_at_all() {
        let mut cfg = Config::default();
        cfg.local.login_wallpaper_file_name = Some("not-there-at-all.png".into());
        cfg.shell.inject_enabled = false;

        reset_wallpaper_io_counters();
        assert!(build_init_script(&cfg).is_empty());
        assert_eq!(
            wallpaper_stat_attempts(),
            0,
            "注入关闭时不得对壁纸文件做任何系统调用（连 metadata 都不做）"
        );
        assert_eq!(wallpaper_read_attempts(), 0, "更不得读文件");

        // 反证：同一份配置打开注入（文件不存在）→ 真的做了一次 metadata，读失败被跳过
        cfg.shell.inject_enabled = true;
        let script = build_init_script(&cfg);
        assert!(!script.is_empty(), "注入打开后必须产出载荷");
        assert_eq!(
            wallpaper_stat_attempts(),
            1,
            "注入打开时必须真的碰一次这个路径（否则上面那 0 是恒真的空断言）"
        );
        assert_eq!(
            wallpaper_read_attempts(),
            0,
            "文件不存在：预检就该挡住，没到 fs::read"
        );
        // 读不到的壁纸不得进载荷（配置段里当然还有那个文件名——那是配置值本身，不是资产）
        assert!(
            payload_json(&script).get("binaryAssets").is_none(),
            "读不到的壁纸不得让载荷多出 binaryAssets"
        );
    }

    #[test]
    fn payload_is_valid_json_prefix() {
        let s = script(&Config::default());
        let start = s.find('{').unwrap();
        let end = s.find("};\n").unwrap();
        let json = &s[start..=end];
        let v: serde_json::Value = serde_json::from_str(json).expect("配置段必须是合法 JSON");
        assert!(v.get("mods").is_some());
        assert!(v.get("assets").is_some());
    }

    #[test]
    fn meta_keys_are_camel_case_for_the_consumers() {
        let s = script(&Config::default());
        assert!(
            s.contains("\"shellVersion\""),
            "bootstrap.js 读 meta.shellVersion"
        );
        assert!(s.contains("\"modsVersion\""), "shim.js 读 meta.modsVersion");
        assert!(
            s.contains(&format!("\"modsVersion\":\"{MODS_VERSION}\"")),
            "载荷的 modsVersion 必须来自 MODS_VERSION 常量（R38：字面量不得重复）"
        );
        assert!(s.contains("\"modsCommit\""));
        assert!(
            !s.contains("\"shell_version\""),
            "snake_case 会让消费方静默回落 0.0.0"
        );
        assert!(!s.contains("\"mods_version\""));
    }

    // ---------- Task 13b：完美图标（按需嵌入的 PNG 资产） ----------

    /// 图标表必须与 vendored 目录**集合相等**（真的去读目录，双向比对）。
    ///
    /// 这条锁的是最容易发生、也最难发现的一类漂移：往
    /// `src-tauri/assets/fnos-mods/prefect_icon/` 里加/删一个 PNG，却忘了同步
    /// [`prefect_icons`]。少了 = 设置窗里选得到但页面永远拿不到（`getURL` 返回空串，
    /// 上游 `safeRuntimeGetURL` 于是放弃重绘）；多了 = 指向一个不存在的文件
    /// （`include_bytes!` 会编译失败，所以「多」只可能表现为「多了个空壳」）。
    #[test]
    fn icon_table_matches_the_vendored_directory() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fnos-mods/prefect_icon");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("vendored 图标目录必须存在 {}：{e}", dir.display()))
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.to_ascii_lowercase().ends_with(".png"))
            .map(|name| format!("prefect_icon/{}", name.to_ascii_lowercase()))
            .collect();
        on_disk.sort();

        let mut table: Vec<String> = prefect_icons()
            .iter()
            .map(|(key, _)| (*key).to_string())
            .collect();
        table.sort();
        assert_eq!(
            table, on_disk,
            "injector 的图标表必须与 vendored 目录一一对应（含大小写归一后的名字）"
        );
        assert_eq!(table.len(), 14, "完美图标资源是 14 个");
        for (key, bytes) in prefect_icons() {
            assert_eq!(*key, key.to_ascii_lowercase(), "{key} 必须是全小写键");
            assert!(
                bytes.starts_with(&[0x89, b'P', b'N', b'G']),
                "{key} 必须是 PNG（魔数 89 50 4e 47）"
            );
            assert!(bytes.len() > 1024, "{key} 看起来是个占位文件");
        }
    }

    /// 三个键**各自**都能单独把「需要图标资源」这件事打开（判据与 shim 的行为同义）。
    #[test]
    fn gating_covers_all_three_keys() {
        // 默认配置本来就是三个键全默认；再显式清一遍，证明判据不是恒真
        let mut off = Config::default();
        off.mods.launchpad_icon_scale_enabled = false;
        off.mods.launchpad_icon_redraw_map.clear();
        off.mods.launchpad_icon_scale_selected_keys.clear();
        assert!(!perfect_icon_enabled(&off));
        assert!(payload_json(&script(&off)).get("binaryAssets").is_none());

        let mut by_switch = Config::default();
        by_switch.mods.launchpad_icon_scale_enabled = true;
        assert!(perfect_icon_enabled(&by_switch));

        let mut by_map = Config::default();
        by_map
            .mods
            .launchpad_icon_redraw_map
            .insert("/a/icon_1.png".into(), "prefect_icon/emby.png".into());
        assert!(perfect_icon_enabled(&by_map));

        let mut by_keys = Config::default();
        by_keys
            .mods
            .launchpad_icon_scale_selected_keys
            .push("/a/icon_1.png".into());
        assert!(perfect_icon_enabled(&by_keys));

        // 三个键都把「有图标资源」这件事打开 → 脚本里真的出现整套 14 个图标
        for cfg in [&by_switch, &by_map, &by_keys] {
            let v = payload_json(&script(cfg));
            assert_eq!(
                binary_assets(&v).len(),
                14,
                "任一键非默认都应嵌入整套 14 个图标"
            );
        }
    }

    /// 开启后：恰好 14 个键、全小写、每个都是 `data:image/png;base64,…`，
    /// 且 base64 解码回来与 `include_bytes!` 的字节**逐字节相等**、长度与磁盘文件一致。
    #[test]
    fn icons_are_lowercase_png_data_urls_of_the_vendored_bytes() {
        let mut cfg = Config::default();
        cfg.mods.launchpad_icon_scale_enabled = true;
        let v = payload_json(&script(&cfg));
        let binary = binary_assets(&v);

        let mut keys: Vec<&str> = binary.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys.len(), 14);
        for key in &keys {
            assert_eq!(
                *key,
                key.to_ascii_lowercase(),
                "binaryAssets 的键必须全小写（shim 的查表键）"
            );
            assert!(key.starts_with("prefect_icon/"), "{key}");
            assert!(key.ends_with(".png"), "{key}");
        }
        // camelCase 的磁盘名必须已经被归一成小写键（否则 shim 查得到、但 payload 里两套写法并存）
        assert!(binary.contains_key("prefect_icon/panindex.png"));
        assert!(!binary.contains_key("prefect_icon/panIndex.png"));

        for (key, bytes) in prefect_icons() {
            let value = binary
                .get(*key)
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{key} 必须在 binaryAssets 里"));
            let b64 = value
                .strip_prefix("data:image/png;base64,")
                .unwrap_or_else(|| {
                    panic!(
                        "{key} 必须是 PNG data URL：{}",
                        // 配置里可能塞进中文（如手改 config.json）：按字节切会在多字节字符
                        // 中间 panic——那会在**断言失败的路径上**再炸一次，把真实原因盖掉。
                        // 用同款字符边界切片：最多少显示几个字节，绝不 panic。
                        window(value, 0, 40)
                    )
                });
            assert_eq!(
                base64::decode(b64).expect("载荷里的 base64 必须可解码"),
                *bytes,
                "{key} 的 base64 必须还原出磁盘上的原始字节（编码器错了就是坏图）"
            );
            assert_eq!(
                b64.len(),
                bytes.len().div_ceil(3) * 4,
                "{key} 的 base64 长度必须符合 4/3 膨胀公式"
            );
            // 文本资源那一支不受影响：assets 里不许出现同名 png
            assert!(!v["assets"].as_object().unwrap().contains_key(*key));
        }
    }

    /// 壁纸：按**小写**文件名嵌入，mime 由扩展名推导；`local` 段里的原文不被改写。
    #[test]
    fn wallpaper_is_embedded_under_its_lowercase_name() {
        for (name, mime) in [
            ("MyWall.png", "image/png"),
            ("photo.JPG", "image/jpeg"),
            ("photo.jpeg", "image/jpeg"),
            ("shot.WebP", "image/webp"),
        ] {
            let mut cfg = Config::default();
            cfg.local.login_wallpaper_file_name = Some(name.into());
            let bytes = vec![0x11u8, 0x22, 0x33, 0x44];
            let asset = WallpaperAsset {
                key: name.to_ascii_lowercase(),
                mime,
                bytes: bytes.clone(),
            };
            let v = payload_json(&build_init_script_with(&cfg, Some(asset)));
            let binary = binary_assets(&v);
            assert_eq!(binary.len(), 1, "没有完美图标时 binaryAssets 只该有壁纸");
            let value = binary
                .get(&name.to_ascii_lowercase())
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("{name} 必须以小写键出现"));
            assert_eq!(
                value,
                &format!("data:{mime};base64,{}", base64::encode(&bytes)),
                "{name}"
            );
            // `local` 段仍是用户写的原文（大小写不归一：显示值 = 配置值）
            assert_eq!(v["local"]["loginWallpaperFileName"], json!(name));
        }
    }

    /// **载荷实测**：关（默认）与开（14 个图标）两种状态的字节数，以及 base64 膨胀。
    ///
    /// 打印的数字就是报告里那一节；断言锁的是「开关打开后多出来的字节恰好等于
    /// `, "binaryAssets": {…}` 这一段 JSON 的长度」——不是「大概 1.1 MiB」这种松判据。
    #[test]
    fn payload_size_off_and_on() {
        /// 配置段 JSON 的字节数（与键序无关：长度由内容决定）。
        fn payload_len(cfg: &Config) -> usize {
            serde_json::to_string(&payload_json(&script(cfg)))
                .expect("配置段必须可序列化")
                .len()
        }

        let off_cfg = Config::default();
        let on_cfg = {
            let mut c = Config::default();
            c.mods.launchpad_icon_scale_enabled = true;
            c
        };
        let off_len = payload_len(&off_cfg);
        let on_len = payload_len(&on_cfg);
        let off_script_len = script(&off_cfg).len();
        let on_script_len = script(&on_cfg).len();

        let raw: usize = prefect_icons().iter().map(|(_, b)| b.len()).sum();
        let b64_chars: usize = prefect_icons()
            .iter()
            .map(|(_, b)| base64::encode(b).len())
            .sum();
        // 期望的增量 = `,"binaryAssets":` + 那个对象本身的 JSON
        let mut expect_map = serde_json::Map::new();
        for (key, bytes) in prefect_icons() {
            expect_map.insert(
                (*key).to_string(),
                json!(format!("data:image/png;base64,{}", base64::encode(bytes))),
            );
        }
        let fragment = serde_json::to_string(&Value::Object(expect_map)).unwrap();
        let overhead = ",".len() + "\"binaryAssets\":".len();
        // 打开完美图标同时把 `launchpadIconScaleEnabled` 从 `false`(5) 写成了 `true`(4)：
        // 这一个字节也必须算进去，否则断言会因为「差一个字节」而看起来像个玄学问题。
        let switch_delta: isize = -(("false".len() - "true".len()) as isize);

        println!("T13B-PAYLOAD off_payload_json_bytes={off_len}");
        println!("T13B-PAYLOAD on_payload_json_bytes={on_len}");
        println!("T13B-PAYLOAD off_script_bytes={off_script_len}");
        println!("T13B-PAYLOAD on_script_bytes={on_script_len}");
        println!("T13B-PAYLOAD icons_raw_bytes={raw}");
        println!("T13B-PAYLOAD icons_base64_chars={b64_chars}");
        println!(
            "T13B-PAYLOAD base64_expansion_x1000={}",
            b64_chars * 1000 / raw
        );
        println!("T13B-PAYLOAD measured_delta_bytes={}", on_len - off_len);
        println!(
            "T13B-PAYLOAD expected_delta_bytes={}",
            fragment.len() as isize + overhead as isize + switch_delta
        );

        assert!(on_len > off_len, "打开完美图标后载荷必须变大");
        assert_eq!(
            on_len as isize - off_len as isize,
            fragment.len() as isize + overhead as isize + switch_delta,
            "多出来的字节必须恰好是 `,\"binaryAssets\":{{…}}` 这一段（再减去开关的 1 字节）"
        );
        // 量级锁：14 个图标的 base64 在 1 MiB 上下（报告里报的就是这两个数）
        assert!(
            (1_000_000..1_200_000).contains(&(on_len - off_len)),
            "实测增量 {} 与预期量级不符",
            on_len - off_len
        );
        // base64 的标准膨胀是 4/3（1000 倍表示下应落在 1333 附近）
        assert_eq!(b64_chars * 1000 / raw, 1333);
        // 关态就是 T13a 的原始载荷：9 个**文本**资源（7 个 CSS + mod.js + icon-map.json，
        // 实测约 288 KiB）——量级是几百 KB，不含任何 base64 大块。
        assert!(
            off_len < 400_000,
            "默认载荷不该有 MB 级内容（那是 base64 二进制的量级）：{off_len}"
        );
        assert!(
            payload_json(&script(&off_cfg))
                .get("binaryAssets")
                .is_none(),
            "关态必须连 binaryAssets 这个键都没有"
        );
    }

    // ---------- Task 13b：登录壁纸的读文件路径（唯一的 IO） ----------

    #[test]
    fn load_wallpaper_reads_and_lowercases_the_configured_file() {
        let dir = temp_dir("wallpaper-ok");
        let bytes = [0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a];
        std::fs::write(dir.join("MyWall.PNG"), bytes).unwrap();
        let mut cfg = Config::default();
        cfg.local.login_wallpaper_file_name = Some("MyWall.PNG".into());

        let asset = load_wallpaper_from(&dir, &cfg).expect("合法壁纸必须被读出来");
        assert_eq!(asset.key, "mywall.png", "键必须小写（shim 的查表键）");
        assert_eq!(asset.mime, "image/png");
        assert_eq!(asset.bytes, bytes);
        assert!(asset
            .data_url()
            .starts_with("data:image/png;base64,iVBORw0K"));

        // 首尾空白会被 trim（手改配置时常见）
        cfg.local.login_wallpaper_file_name = Some("  MyWall.PNG  ".into());
        assert_eq!(
            load_wallpaper_from(&dir, &cfg).map(|a| a.key),
            Some("mywall.png".into())
        );

        // 没有配置 → 不读、不报错
        let bare = Config::default();
        assert!(load_wallpaper_from(&dir, &bare).is_none());
        // 空白名字 → 同上
        let mut blank = Config::default();
        blank.local.login_wallpaper_file_name = Some("   ".into());
        assert!(load_wallpaper_from(&dir, &blank).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 缺失 / 过大 / 空文件 / 非法名字：一律 `None`（记一行日志），**绝不 panic、绝不截断**。
    #[test]
    fn load_wallpaper_skips_missing_oversized_and_illegal_files() {
        let dir = temp_dir("wallpaper-skip");

        // 文件不存在（配置里写了名字，但用户还没放文件进去）
        let mut missing = Config::default();
        missing.local.login_wallpaper_file_name = Some("nope.png".into());
        assert!(load_wallpaper_from(&dir, &missing).is_none());

        // 超过 8 MiB 上限：文件真的存在，但被跳过（不截断、不部分嵌入）
        std::fs::write(dir.join("huge.png"), vec![0u8; MAX_WALLPAPER_BYTES + 1]).unwrap();
        let mut huge = Config::default();
        huge.local.login_wallpaper_file_name = Some("huge.png".into());
        reset_wallpaper_io_counters();
        assert!(load_wallpaper_from(&dir, &huge).is_none());
        assert_eq!(wallpaper_stat_attempts(), 1, "预检必须看一次 metadata");
        assert_eq!(
            wallpaper_read_attempts(),
            0,
            "超限文件一个字节都不许读（旧实现是整份读进内存再比长度）"
        );
        // 正好等于上限：允许（上限是「含」上限）——这一条同时是上面那条的反证：真的读了
        std::fs::write(dir.join("exact.png"), vec![7u8; MAX_WALLPAPER_BYTES]).unwrap();
        let mut exact = Config::default();
        exact.local.login_wallpaper_file_name = Some("exact.png".into());
        reset_wallpaper_io_counters();
        assert_eq!(
            load_wallpaper_from(&dir, &exact).map(|a| a.bytes.len()),
            Some(MAX_WALLPAPER_BYTES)
        );
        assert_eq!(wallpaper_stat_attempts(), 1);
        assert_eq!(wallpaper_read_attempts(), 1, "上限之内必须真的读出来");

        // 空文件
        std::fs::write(dir.join("empty.png"), []).unwrap();
        let mut empty = Config::default();
        empty.local.login_wallpaper_file_name = Some("empty.png".into());
        reset_wallpaper_io_counters();
        assert!(load_wallpaper_from(&dir, &empty).is_none());
        assert_eq!(
            wallpaper_read_attempts(),
            0,
            "空文件同样在预检里被挡住（不必读一次才知道它是空的）"
        );

        // 不是一个普通文件（名字指向目录）：预检的 is_file() 分支，优雅跳过而不是读失败
        std::fs::create_dir_all(dir.join("adir.png")).unwrap();
        let mut adir = Config::default();
        adir.local.login_wallpaper_file_name = Some("adir.png".into());
        reset_wallpaper_io_counters();
        assert!(load_wallpaper_from(&dir, &adir).is_none());
        assert_eq!(wallpaper_read_attempts(), 0, "目录不得被 fs::read");

        // 扩展名不在允许表内（文件确实存在也不读）
        std::fs::write(dir.join("anim.gif"), b"GIF89a").unwrap();
        let mut gif = Config::default();
        gif.local.login_wallpaper_file_name = Some("anim.gif".into());
        assert!(load_wallpaper_from(&dir, &gif).is_none());

        // 穿越 / 分隔符 / 换行：形状判定直接拦住（连 join 都不做）
        let mut bads: Vec<String> = [
            "../secret.png",
            "sub/wall.png",
            "sub\\wall.png",
            "C:\\wall.png",
            "wall\npaper.png",
            "wall\tpaper.png",
            ".png",
            "wallpaper.svg",
            "wallpaper", // 没有扩展名
            "wall.png ", // 尾部空白（Windows 会吃掉，配置值与实际文件不是一回事）
            " wall.png", // 首部空白
            "wall*paper.png",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        bads.push("a".repeat(300));
        for bad in bads {
            let mut cfg = Config::default();
            cfg.local.login_wallpaper_file_name = Some(bad.clone());
            assert!(load_wallpaper_from(&dir, &cfg).is_none(), "bad={bad:?}");
        }
        // 反过来：**内部空白与非 ASCII 名字要放行**（文件名真的可以长这样；R30 的教训是
        // 「带点非 ASCII 就静默丢配置」比拒绝更难排障）。
        std::fs::write(dir.join("my wall 壁纸.PNG"), b"\x89PNG\r\n").unwrap();
        let mut cjk = Config::default();
        cjk.local.login_wallpaper_file_name = Some("my wall 壁纸.PNG".into());
        let asset = load_wallpaper_from(&dir, &cjk).expect("内部空格与非 ASCII 名字必须放行");
        assert_eq!(asset.key, "my wall 壁纸.png", "键只做 ASCII 小写化");
        assert_eq!(asset.mime, "image/png");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 读文件**之前**那道门的边界值（纯函数，直接驱动，不造 8 MiB 文件）。
    ///
    /// 上限的两个方向都要钉住：恰好 8 MiB 必须放行（「含」上限），8 MiB + 1 必须挡住；
    /// 非普通文件与空文件也在这道门里（而不是等 `fs::read` 去失败——那对目录/设备是另一套语义）。
    #[test]
    fn precheck_rejects_oversize_empty_and_non_files() {
        let cap = MAX_WALLPAPER_BYTES as u64;
        assert_eq!(precheck_wallpaper_len(cap, true), Precheck::Readable);
        assert_eq!(precheck_wallpaper_len(1, true), Precheck::Readable);
        assert_eq!(precheck_wallpaper_len(cap + 1, true), Precheck::TooLarge);
        assert_eq!(
            precheck_wallpaper_len(u64::MAX, true),
            Precheck::TooLarge,
            "离谱的大值同样只是「跳过」，不得溢出/panic"
        );
        assert_eq!(precheck_wallpaper_len(0, true), Precheck::Empty);
        assert_eq!(precheck_wallpaper_len(0, false), Precheck::NotAFile);
        assert_eq!(precheck_wallpaper_len(1, false), Precheck::NotAFile);
        // 非普通文件优先于长度判定：一个巨大的目录项也只想说「这不是普通文件」
        assert_eq!(precheck_wallpaper_len(cap + 1, false), Precheck::NotAFile);
    }

    /// P0-2：初始化脚本缓存的内容指纹必须**覆盖所有进脚本的配置项**。
    ///
    /// 指纹漏一项 = 用户改了配置、新开的标签页却仍是旧脚本（最难查的一类问题）；
    /// 多算无关项只是白重建一次。所以这里按「进脚本的键逐个变一次」锁定。
    type ConfigMutator = (&'static str, Box<dyn Fn(&mut Config)>);

    #[test]
    fn script_fingerprint_covers_every_key_that_reaches_the_script() {
        let base = Config::default();
        let fp = script_fingerprint(&base);
        assert!(!fp.is_empty(), "指纹必须可序列化（失败就退化成永不命中）");
        assert_eq!(
            fp,
            script_fingerprint(&base.clone()),
            "同样的配置 → 同样的指纹"
        );

        // 每一个都真实改变脚本正文的键：改动必须让指纹变化
        let mutators: Vec<ConfigMutator> = vec![
            (
                "injectEnabled",
                Box::new(|c: &mut Config| {
                    c.shell.inject_enabled = !c.shell.inject_enabled;
                }),
            ),
            (
                "dockAutoHide",
                Box::new(|c: &mut Config| {
                    c.shell.dock_auto_hide = !c.shell.dock_auto_hide;
                }),
            ),
            (
                "keepAliveMinutes",
                Box::new(|c: &mut Config| {
                    c.shell.keep_alive_minutes = 7;
                }),
            ),
            (
                "perfectIcon",
                Box::new(|c: &mut Config| {
                    c.mods.launchpad_icon_scale_enabled = true;
                }),
            ),
            (
                "wallpaper",
                Box::new(|c: &mut Config| {
                    c.local.login_wallpaper_file_name = Some("w-abc123.png".into());
                }),
            ),
            (
                "mods.brandColor",
                Box::new(|c: &mut Config| {
                    c.mods.brand_color = "#123456".into();
                }),
            ),
            (
                "mods.enabledOrigins",
                Box::new(|c: &mut Config| {
                    c.mods
                        .enabled_origins
                        .push("https://nas.example.com".into());
                }),
            ),
        ];
        for (name, mutate) in mutators {
            let mut c = base.clone();
            mutate(&mut c);
            assert_ne!(
                fp,
                script_fingerprint(&c),
                "改动 {name} 后指纹必须变化，否则新开的标签页会拿到旧脚本"
            );
        }

        // 不进脚本的宿主私有键（homeUrl / nasUrl / 窗口几何）**不进**指纹：
        // 把它们算进去只会让缓存白白失效（它们改变时本来就不需要重建载荷）。
        let mut c = base.clone();
        c.shell.home_url = "https://other.example.com/".into();
        c.shell.nas_url = "https://nas2.example.com/".into();
        c.shell.window.w += 100.0;
        assert_eq!(fp, script_fingerprint(&c), "宿主私有键不得影响脚本指纹");
    }

    /// **优化前**的装配实现（Value + 一次 `to_string`），只用于逐字节对拍。
    ///
    /// 性能轮把三段与配置无关的大字节改成进程级缓存 + 手拼键序，这段就是"改之前"的
    /// 权威定义：两份输出必须逐字节相同，页面拿到的载荷才算没变。
    fn reference_init_script(cfg: &Config, wallpaper: Option<WallpaperAsset>) -> String {
        if !cfg.shell.inject_enabled {
            return String::new();
        }
        let mut asset_map = serde_json::Map::new();
        for (name, text) in assets().files {
            asset_map.insert((*name).to_string(), json!(text));
        }
        let mut binary_map = serde_json::Map::new();
        if perfect_icon_enabled(cfg) {
            for (key, bytes) in prefect_icons() {
                binary_map.insert(
                    (*key).to_string(),
                    json!(format!("data:image/png;base64,{}", base64::encode(bytes))),
                );
            }
        }
        if let Some(asset) = &wallpaper {
            binary_map.insert(asset.key.clone(), json!(asset.data_url()));
        }
        let mut payload = serde_json::Map::new();
        payload.insert(
            "meta".into(),
            json!(Meta {
                shell_version: SHELL_VERSION,
                mods_commit: MODS_COMMIT,
                mods_version: MODS_VERSION,
            }),
        );
        payload.insert("mods".into(), json!(&cfg.mods));
        payload.insert("local".into(), json!(&cfg.local));
        payload.insert(
            "shell".into(),
            json!({
                "dockAutoHide": cfg.shell.dock_auto_hide,
                "keepAliveMinutes": cfg.shell.keep_alive_minutes,
            }),
        );
        payload.insert("assets".into(), Value::Object(asset_map));
        if !binary_map.is_empty() {
            payload.insert("binaryAssets".into(), Value::Object(binary_map));
        }
        let payload = Value::Object(payload);
        format!(
            "/* fnOS Desktop Shell init script v{ver} (mods {commit}) */\n\
             window.__FNOS_SHELL__ = {payload};\n\
             {shim}\n\
             {boot}\n\
             {perf}\n\
             {dock}\n\
             {keepalive}\n\
             {windowpos}\n\
             {keys}\n\
             {content}\n",
            ver = SHELL_VERSION,
            commit = MODS_COMMIT,
            payload = serde_json::to_string(&payload)
                .expect("payload is a serde Value and always serializes"),
            shim = SHIM_JS,
            boot = BOOTSTRAP_JS,
            perf = PERF_JS,
            dock = DOCK_JS,
            keepalive = KEEPALIVE_JS,
            windowpos = WINDOWPOS_JS,
            keys = KEYS_JS,
            content = wrap_upstream(CONTENT_SCRIPT_JS),
        )
    }

    /// 性能轮的安全网：三段静态缓存 + 手拼键序之后，输出必须与优化前**逐字节相同**。
    ///
    /// 覆盖 9 种形态：默认 / 只开图标 / 图标+壁纸 / 只壁纸 / 注入关态 / 需要转义的
    /// 字符串（引号、换行、反斜杠、中文、emoji）/ 只靠 `redrawMap` 触发图标 /
    /// 图标 + 1 MiB 壁纸 / 仅 1 MiB 壁纸（大字节的合并顺序最容易写错）。
    #[test]
    fn assembled_script_is_byte_identical_to_reference() {
        let mut icons = Config::default();
        icons.mods.launchpad_icon_scale_enabled = true;
        let mut icons_wall = icons.clone();
        icons_wall.local.login_wallpaper_file_name = Some("wall-x.png".into());
        let mut wall_only = Config::default();
        wall_only.local.login_wallpaper_file_name = Some("wall-y.JPG".into());
        let mut off = Config::default();
        off.shell.inject_enabled = false;
        let mut nasty = Config::default();
        nasty.local.custom_css_code = "body{content:\"a\\b\"}\n/* 中文 */ 🚀".into();
        nasty.local.custom_js_code = "alert('x');\n// \\ \"".into();
        nasty.mods.font_url = "https://example.com/f.woff2?a=1&b=2".into();
        let mut redraw = Config::default();
        redraw
            .mods
            .launchpad_icon_redraw_map
            .insert("x".into(), "prefect_icon/alist.png".into());
        let mut icons_big_wall = icons.clone();
        icons_big_wall.local.login_wallpaper_file_name = Some("wall-big.png".into());
        let mut big_wall_only = Config::default();
        big_wall_only.local.login_wallpaper_file_name = Some("wall-big-only.png".into());

        let wall_png = WallpaperAsset {
            key: "wall-x.png".into(),
            mime: "image/png",
            bytes: vec![0x89; 4096],
        };
        let wall_jpg = WallpaperAsset {
            key: "wall-y.jpg".into(),
            mime: "image/jpeg",
            bytes: vec![0xff; 31],
        };
        let wall_big = WallpaperAsset {
            key: "wall-big.png".into(),
            mime: "image/png",
            bytes: vec![0x89; 1024 * 1024],
        };
        let wall_big_only = WallpaperAsset {
            key: "wall-big-only.png".into(),
            mime: "image/png",
            bytes: vec![0x42; 1024 * 1024],
        };

        let cases: [(&str, Config, Option<WallpaperAsset>); 9] = [
            ("default", Config::default(), None),
            ("icons", icons, None),
            ("icons+wallpaper", icons_wall, Some(wall_png)),
            ("wallpaper-only", wall_only, Some(wall_jpg)),
            ("inject-off", off, None),
            ("escaping", nasty, None),
            ("icons-via-redraw-map", redraw, None),
            ("icons+1mib-wallpaper", icons_big_wall, Some(wall_big)),
            ("1mib-wallpaper-only", big_wall_only, Some(wall_big_only)),
        ];
        for (name, cfg, wall) in cases {
            assert_eq!(
                build_init_script_with(&cfg, wall.clone()),
                reference_init_script(&cfg, wall),
                "装配结果必须与优化前逐字节相同：{name}"
            );
        }
    }

    // ---- 性能基线：分档字节 + 装配耗时 ----
    // 数字写进 `docs/analysis/2026-12-09-性能基线.md`；这里只**打印**耗时
    // （`cargo test -- --nocapture` 可见），断言只锁字节恒等关系，不锁时间。

    /// n 次取中位数（微秒）。先 warmup 一次，避免首次分配污染。
    fn median_micros(n: usize, mut f: impl FnMut() -> usize) -> f64 {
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

    /// 载荷分档 + 装配耗时基线。
    ///
    /// 「档」= 实际发布出去的那几段：上游 9 个文本资源、`content-script.js`、本壳 7 个
    /// `inject/*.js`、完美图标 PNG（base64 后）、导入壁纸。断言锁的是**恒等关系**：
    /// 关态 0 字节、开图标后增量落在 1.0–1.2 MB、壁纸真的进载荷——不锁具体毫秒数。
    #[test]
    fn payload_tiers_and_assembly_cost() {
        // 冷启动首装配：本进程里**第一次**调用 = 三处缓存都还没建（图标档，最坏情况）。
        // 必须在任何 `script()` / `build_init_script_with()` 调用之前，否则测到的是热路径。
        let mut warm_icons = Config::default();
        warm_icons.mods.launchpad_icon_scale_enabled = true;
        let t_cold = {
            let t = std::time::Instant::now();
            std::hint::black_box(build_init_script_with(&warm_icons, None).len());
            t.elapsed().as_secs_f64() * 1e6
        };

        let text_bytes: usize = assets().files.iter().map(|(_, s)| s.len()).sum();
        let inject_bytes = SHIM_JS.len()
            + BOOTSTRAP_JS.len()
            + PERF_JS.len()
            + DOCK_JS.len()
            + KEEPALIVE_JS.len()
            + WINDOWPOS_JS.len()
            + KEYS_JS.len();
        let icons_raw: usize = prefect_icons().iter().map(|(_, b)| b.len()).sum();
        let icons_b64: usize = prefect_icons()
            .iter()
            .map(|(_, b)| base64::encode(b).len())
            .sum();
        let core_len = build_core_script().len();

        let base_cfg = Config::default();
        let mut icons_cfg = Config::default();
        icons_cfg.mods.launchpad_icon_scale_enabled = true;
        let mut icons_wall_cfg = icons_cfg.clone();
        icons_wall_cfg.local.login_wallpaper_file_name = Some("wall-perf.png".into());
        // 1 MiB 合成壁纸：只为字节/耗时口径，与真实图片内容无关。
        let wall = WallpaperAsset {
            key: "wall-perf.png".into(),
            mime: "image/png",
            bytes: vec![0x89; 1024 * 1024],
        };

        let base_len = script(&base_cfg).len();
        let icons_len = script(&icons_cfg).len();
        let icons_wall_len = build_init_script_with(&icons_wall_cfg, Some(wall.clone())).len();
        let mut off = Config::default();
        off.shell.inject_enabled = false;
        assert_eq!(script(&off).len(), 0, "注入关态必须一个字节都不产生");

        println!(
            "PERF bytes text_assets={text_bytes} content_script={} inject_js={inject_bytes} \
             icons_raw={icons_raw} icons_base64={icons_b64}",
            CONTENT_SCRIPT_JS.len()
        );
        println!(
            "PERF bytes script_base={base_len} script_icons={icons_len} \
             script_icons_plus_1mib_wallpaper={icons_wall_len} script_core={core_len}"
        );

        let n = 30;
        let t_base = median_micros(n, || script(&base_cfg).len());
        let t_icons = median_micros(n, || script(&icons_cfg).len());
        let t_icons_wall = median_micros(n, || {
            build_init_script_with(&icons_wall_cfg, Some(wall.clone())).len()
        });
        let t_fp = median_micros(200, || script_fingerprint(&icons_cfg).len());
        let t_core = median_micros(200, || build_core_script().len());
        // A/B：同一进程里直接对拍优化前实现（reference）与优化后实现。
        let t_ref_base = median_micros(n, || reference_init_script(&base_cfg, None).len());
        let t_ref_icons = median_micros(n, || reference_init_script(&icons_cfg, None).len());
        // 壁纸档 A/B：优化前每次重做 base64 + 转义；优化后只做「合并 + 一次拷贝」。
        let t_ref_wall = median_micros(n, || {
            reference_init_script(&icons_wall_cfg, Some(wall.clone())).len()
        });
        let t_wall_warm = median_micros(n, || {
            build_init_script_with(&icons_wall_cfg, Some(wall.clone())).len()
        });
        let probe = script(&icons_cfg);
        let t_clone = median_micros(200, || probe.clone().len());
        // 缓存命中路径上的第二笔拷贝：wrap_origin_script 会把整段脚本再 format! 一次
        // （Arc 化方案要的数据，见 docs/analysis/2026-12-09-Arc缓存设计.md）。
        let origins = vec!["https://nas.example.com".to_string()];
        let t_wrap = median_micros(200, || wrap_origin_script(&origins, &probe).len());
        let base_probe = script(&base_cfg);
        let t_wrap_base = median_micros(200, || wrap_origin_script(&origins, &base_probe).len());
        let t_wall_clone = median_micros(50, || wall.clone().bytes.len());
        // 折开看两段热点：14 张 PNG 的 base64 编码、以及把大字符串转义进 JSON。
        let icon_urls: Vec<(&str, String)> = prefect_icons()
            .iter()
            .map(|(k, b)| (*k, format!("data:image/png;base64,{}", base64::encode(b))))
            .collect();
        let t_encode = median_micros(n, || {
            prefect_icons()
                .iter()
                .map(|(_, b)| base64::encode(b).len())
                .sum()
        });
        let t_escape_icons = median_micros(n, || {
            let map: serde_json::Map<String, Value> = icon_urls
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect();
            serde_json::to_string(&Value::Object(map)).unwrap().len()
        });
        let t_escape_assets = median_micros(n, || {
            let map: serde_json::Map<String, Value> = assets()
                .files
                .iter()
                .map(|(k, v)| ((*k).to_string(), json!(v)))
                .collect();
            serde_json::to_string(&Value::Object(map)).unwrap().len()
        });
        println!(
            "PERF median_us cold_first_icons={t_cold:.1} base={t_base:.1} icons={t_icons:.1} \
             icons_plus_1mib_wallpaper={t_icons_wall:.1} fingerprint={t_fp:.1} \
             core={t_core:.1} clone_{}={t_clone:.1} clone_1mib_wallpaper={t_wall_clone:.1} \
             icons_base64_encode={t_encode:.1} icons_json_escape={t_escape_icons:.1} \
             assets_json_escape={t_escape_assets:.1} \
             ref_base={t_ref_base:.1} ref_icons={t_ref_icons:.1} \
             ref_icons_wall={t_ref_wall:.1} warm_icons_wall={t_wall_warm:.1} \
             wrap_origin_script={t_wrap:.1} wrap_origin_script_base={t_wrap_base:.1}",
            probe.len()
        );

        // 恒等关系（不锁时间）
        assert!(core_len < inject_bytes + 200, "核心档 = keys.js + 头部");
        assert!(
            (1_000_000..1_200_000).contains(&(icons_len - base_len)),
            "开完美图标后的增量应约 1.07 MB，实测 {}",
            icons_len - base_len
        );
        assert!(icons_wall_len > icons_len, "壁纸必须真的进载荷");
    }
}
