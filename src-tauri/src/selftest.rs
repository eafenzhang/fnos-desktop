// `--selftest`：**不开窗口**就能跑的自检用例。
//
// 为什么需要它（承接 `docs/analysis/2026-12-09-功能实现度盘点.md` 里那一整列「未验证」）：
// 注入生效、第三方站不注入、飞牛域名族放行这些结论**都没有真机自动化验证**，只有人工
// 点击确认；而 `--tray-only` 已经证明「把一件事单独拎出来测」是这套代码里最省事的排障
// 手段（托盘那条根因就是这么定位的）。这里把它扩成一张用例表。
//
// 用例分两层：
//
// 1. **纯判据**（[`CASES`]）：在 `tauri::Builder` **之前**跑完就退出，不需要 WebView2
//    ——载荷装配、闸门判定表、配置往返、自定义代码上限；
// 2. **真机 E2E**（[`GUI_CASES`] / [`run_gui`]）：建一段 `visible(false)` 的 webview，
//    用进程内 HTTP 夹具（`std::net::TcpListener`，无额外依赖）导航，再经**已有的**
//    「页面 → 宿主」通道（`on_document_title_changed`，`LOAD_PROBE_JS` 用的就是它）读回
//    `window.__FNOS_SHELL__` 的结论。不需要给页面任何 IPC 授权。
//
// 真机用例只跑在装得起 WebView2 的机器上（这本来就是它的前提），且**不建主窗口、不装
// 托盘、不碰 config.json 与标签会话**：建完就导航、读到结论就退出。
//
// `fnos-domain-live`（飞牛域名族真页面放行）仍列在 [`PENDING_GUI`] 里：它需要一台可解析的
// `*.fnos.net` 测试主机，靠本机绕不过去（`list` 会打印它，`run` 对它返回退出码 5）。
//
// 退出码：0 = 全通过；4 = 有用例失败；5 = 用例不存在／尚未实现（GUI 类）。
// 输出**只走 `flog!`**（stderr + 落盘）：debug 版有控制台能直接看，release 版没有控制台
// （R9），此时唯一能看到结论的地方是 `%APPDATA%\com.fnos.desktop\app.log`。
// 不要再叠一层 `println!`：debug 下每行会打印两遍。
use crate::config;
use crate::injector;
use crate::logfile::flog;
// `get_webview_window`（自检结束后关掉那段隐藏 webview）来自 Manager。
use tauri::Manager;

/// 一个自检用例。
pub struct Case {
    /// 命令行里用的名字（`--selftest <name>`）。
    pub name: &'static str,
    /// 一句话说明「这条证明了什么」。
    pub what: &'static str,
    /// 具体判定。`Ok(细节)` = 通过，`Err(原因)` = 失败（原因会原样打印，不能是空串）。
    pub run: fn() -> Result<String, String>,
}

/// 已实现的**真机**（GUI）用例：需要 WebView2，由 `main` 的 setup 里 [`run_gui`] 执行。
pub const GUI_CASES: &[(&str, &str)] = &[
    (
        "inject-live",
        "真导航到白名单内的本地页面：闸门放行、window.__FNOS_SHELL__ 有值且 assets 非空",
    ),
    (
        "third-party-no-inject",
        "真导航到未放行的页面：闸门拒绝、window.__FNOS_SHELL__ 不存在（安全边界）",
    ),
];

/// 已实现（无需 GUI）的用例表。
pub const CASES: &[Case] = &[
    Case {
        name: "payload",
        what: "初始化载荷装配：必备段齐全、宿主私有字段不外泄、自定义代码确实进了载荷",
        run: case_payload,
    },
    Case {
        name: "gate",
        what: "注入闸门判定表：飞牛域名族放行、白名单 origin 放行、仿冒域名与未配置 origin 拒绝",
        run: case_gate,
    },
    Case {
        name: "config",
        what: "配置往返：序列化 → 反序列化 → normalize 幂等（不因读盘丢掉用户设置）",
        run: case_config,
    },
    Case {
        name: "custom-code-cap",
        what: "自定义 CSS/JS 上限：边界精确到字节，且 normalize 不静默截断",
        run: case_custom_code_cap,
    },
];

/// 需要真机（WebView2 + 可见会话）才能判定、当前**尚未实现**的用例。
///
/// 列在这里而不是删掉：它们是「注入类 E2E」真正要覆盖的三件事，写清楚了下一轮才有
/// 落点；而 `list` 打印它们、`run` 对它们返回 5，就不会出现「以为跑过了」。
pub const PENDING_GUI: &[(&str, &str)] = &[(
    "fnos-domain-live",
    "飞牛域名族 host 的真页面：闸门放行（需要一台可解析的 *.fnos.net 测试主机）",
)];

/// 命令行是否要求自检（`main` 在装 tauri 之前先问这一句）。
pub fn requested(args: &[String]) -> bool {
    args.iter()
        .any(|a| a == "--selftest" || a.starts_with("--selftest="))
}

/// `--selftest` 之后的名字：支持 `--selftest list` 与 `--selftest=payload` 两种写法。
///
/// 没有给名字时返回 `None`——此时打印用法与清单（比「什么都不做就退出 0」有用得多）。
pub fn requested_name(args: &[String]) -> Option<String> {
    let mut it = args.iter().peekable();
    while let Some(arg) = it.next() {
        if let Some(rest) = arg.strip_prefix("--selftest=") {
            return Some(rest.to_string());
        }
        if arg == "--selftest" {
            // 紧随其后的非 `--` 参数才算名字（`--selftest --foo` 不算）
            if let Some(next) = it.peek() {
                if !next.starts_with("--") {
                    return Some((*next).clone());
                }
            }
            return None;
        }
    }
    None
}

/// 打印全部用例（`--selftest list`）。
pub fn list_text() -> String {
    let mut out = String::from("自检用例（--selftest <name>）：\n");
    for case in CASES {
        out.push_str(&format!("  {:<16} {}\n", case.name, case.what));
    }
    out.push_str("真机用例（需 WebView2，会建一段隐藏 webview）：\n");
    for (name, what) in GUI_CASES {
        out.push_str(&format!("  {:<16} {}\n", name, what));
    }
    out.push_str("尚未实现（运行会返回退出码 5）：\n");
    for (name, what) in PENDING_GUI {
        out.push_str(&format!("  {:<16} {}\n", name, what));
    }
    out
}

/// 跑一个用例并返回退出码；`all` 表示跑完全部已实现用例。
pub fn run(selector: Option<&str>) -> i32 {
    // 只走 `flog!`：debug 版它同时打印到控制台，release 版（无控制台，R9）落盘到
    // `config_dir()/app.log`。两条都 `println!` 一次会在 debug 下看到每行重复两遍。
    let show = |line: &str| flog!("[selftest] {line}");

    let selector = selector.map(str::trim).unwrap_or("");
    if selector == "list" {
        for line in list_text().lines() {
            show(line);
        }
        return 0;
    }

    // 没给名字：打印清单当用法说明，不算失败（--selftest 单用是个合理的手滑）
    if selector.is_empty() {
        for line in list_text().lines() {
            show(line);
        }
        return 0;
    }

    let targets: Vec<&Case> = if selector == "all" {
        CASES.iter().collect()
    } else {
        match CASES.iter().find(|c| c.name == selector) {
            Some(case) => vec![case],
            None => {
                let pending = PENDING_GUI.iter().any(|(name, _)| *name == selector);
                if pending {
                    show(&format!(
                        "✗ {selector}：需要真机 WebView2，当前未实现（见 src-tauri/src/selftest.rs 的 PENDING_GUI）"
                    ));
                    return 5;
                }
                show(&format!("✗ 未知用例：{selector}"));
                for line in list_text().lines() {
                    show(line);
                }
                return 5;
            }
        }
    };

    let mut passed = 0usize;
    let mut failed = 0usize;
    for case in targets {
        match (case.run)() {
            Ok(detail) => {
                passed += 1;
                show(&format!("✓ {}：{}（{}）", case.name, case.what, detail));
            }
            Err(why) => {
                failed += 1;
                show(&format!("✗ {}：{}", case.name, why));
            }
        }
    }
    show(&format!("自检结束：{passed} 通过 / {failed} 失败"));
    if failed == 0 {
        0
    } else {
        4
    }
}

// ---------- 用例实现 ----------

/// 载荷装配：必备段齐全 + 宿主私有字段不外泄 + 自定义代码确实进载荷。
///
/// 断言的是**装配结果**而不是「代码里有没有那个字符串」：`homeUrl` / `nasUrl` 一旦漏进
/// 载荷就等于把宿主私有配置发给页面（这是安全边界，不是美观问题）。
fn case_payload() -> Result<String, String> {
    const MARKER: &str = "/* selftest-marker */";
    let mut cfg = config::Config::default();
    cfg.local.custom_css_code = format!("body{{--selftest:1}} {MARKER}");
    let script = injector::build_init_script_with(&cfg, None);

    let required = [
        "window.__FNOS_SHELL__",
        "\"assets\"",
        "\"mods\"",
        "\"local\"",
        MARKER,
    ];
    for needle in required {
        if !script.contains(needle) {
            return Err(format!("载荷缺少 {needle}（装配路径变了？）"));
        }
    }
    for leaked in ["\"homeUrl\"", "\"nasUrl\""] {
        if script.contains(leaked) {
            return Err(format!("载荷里出现了宿主私有字段 {leaked}"));
        }
    }
    // 体量粗检：assets 段本身约 289 KB，低于 100 KB 说明有整段没拼进去。
    if script.len() < 100 * 1024 {
        return Err(format!(
            "载荷只有 {} 字节，assets 段可能整段缺失",
            script.len()
        ));
    }
    Ok(format!("{} 字节", script.len()))
}

/// 闸门判定表：与页面侧 `injector::wrap_origin_script` 逐条同义。
fn case_gate() -> Result<String, String> {
    // ① host 判定（域名族）
    let family = [
        ("abc.fnos.net", true),
        ("a.b.fnos.net", true),
        ("ABC.FNOS.NET", true), // 大小写不敏感
        ("fnos.net", false),    // 根域按设计不注入（上游正则要求前导点）
        ("evil-fnos.net", false),
        ("fnos.net.evil.com", false),
        ("example.com", false),
    ];
    for (host, expect) in family {
        let got = injector::is_fnos_family_host(host);
        if got != expect {
            return Err(format!(
                "is_fnos_family_host({host}) = {got}，期望 {expect}"
            ));
        }
    }

    // ② origin 白名单（含 normalize 把 nasUrl 并进 enabledOrigins 的行为）
    let mut cfg = config::Config::default();
    cfg.shell.nas_url = "http://192.168.31.76:5666".to_string();
    cfg.normalize();
    let origins = crate::commands::shell_origins(&cfg);
    let parse = |s: &str| tauri::Url::parse(s).map_err(|e| format!("URL 解析失败 {s}：{e}"));
    let allowed = parse("http://192.168.31.76:5666/")?;
    if !crate::commands::origin_allowed_by_gate(&origins, &allowed) {
        return Err("nasUrl 的 origin 必须被闸门放行（不然后台推送永远到不了）".into());
    }
    let other = parse("http://192.168.31.77:5666/")?;
    if crate::commands::origin_allowed_by_gate(&origins, &other) {
        return Err("未配置的同网段地址不得放行（白名单是安全边界）".into());
    }
    let family_url = parse("https://abc.fnos.net/")?;
    if !crate::commands::origin_allowed_by_gate(&origins, &family_url) {
        return Err("飞牛域名族必须放行（与页面侧闸门同义）".into());
    }
    Ok(format!(
        "{} 条 host 规则 + {} 个 origin 规则",
        family.len(),
        origins.len()
    ))
}

/// 配置往返 + normalize 幂等：读盘链路不能丢用户设置。
fn case_config() -> Result<String, String> {
    let mut cfg = config::Config::default();
    cfg.shell.nas_url = "http://nas.local:5666".to_string();
    cfg.mods.enabled_origins = vec!["http://192.168.31.76:5666".to_string()];
    cfg.local.custom_css_code = "body{color:red}".to_string();
    cfg.normalize();
    let json = serde_json::to_string(&cfg).map_err(|e| format!("序列化失败：{e}"))?;
    let back: config::Config =
        serde_json::from_str(&json).map_err(|e| format!("反序列化失败：{e}"))?;
    if back.local.custom_css_code != cfg.local.custom_css_code {
        return Err("自定义 CSS 在往返中丢了".into());
    }
    if back.shell.nas_url != cfg.shell.nas_url {
        return Err("nasUrl 在往返中变了（normalize 不幂等？）".into());
    }
    // 再 normalize 一次不得再改动任何东西（幂等：否则每次启动都会改盘）
    let mut twice = back.clone();
    twice.normalize();
    let a = serde_json::to_string(&back).map_err(|e| e.to_string())?;
    let b = serde_json::to_string(&twice).map_err(|e| e.to_string())?;
    if a != b {
        return Err("normalize 不幂等：第二次调用又改了配置".into());
    }
    Ok(format!("{} 字节 JSON", json.len()))
}

/// 自定义代码上限：边界精确、且 `normalize` 不截断（截断会切出语法残缺的代码）。
fn case_custom_code_cap() -> Result<String, String> {
    let cap = config::MAX_CUSTOM_CODE_BYTES;
    let mut cfg = config::Config::default();
    cfg.local.custom_css_code = "x".repeat(cap);
    if config::oversized_custom_code(&cfg).is_some() {
        return Err(format!("恰好 {cap} 字节必须通过（“超过”才算超限）"));
    }
    cfg.local.custom_css_code = "x".repeat(cap + 1);
    match config::oversized_custom_code(&cfg) {
        Some(("customCssCode", bytes)) if bytes == cap + 1 => {}
        other => return Err(format!("上限 +1 字节必须报 customCssCode，实为 {other:?}")),
    }
    let before = cfg.local.custom_css_code.len();
    cfg.normalize();
    if cfg.local.custom_css_code.len() != before {
        return Err("normalize 不得截断自定义代码".into());
    }
    Ok(format!("上限 {cap} 字节"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用例表本身不能空、名字不能重复（`--selftest <name>` 靠它做唯一匹配）。
    #[test]
    fn case_table_is_non_empty_and_unique() {
        assert!(!CASES.is_empty());
        for (i, a) in CASES.iter().enumerate() {
            assert!(!a.name.is_empty() && !a.what.is_empty());
            assert!(
                !CASES.iter().skip(i + 1).any(|b| b.name == a.name),
                "用例名重复：{}",
                a.name
            );
            // 三张表的名字不得重复（否则 `--selftest x` 的结论会有歧义）
            assert!(
                !PENDING_GUI.iter().any(|(name, _)| *name == a.name),
                "{} 同时出现在纯判据与待实现两张表里",
                a.name
            );
            assert!(
                !GUI_CASES.iter().any(|(name, _)| *name == a.name),
                "{} 同时出现在纯判据与真机两张表里",
                a.name
            );
        }
        for (i, (name, _)) in GUI_CASES.iter().enumerate() {
            assert!(
                !GUI_CASES.iter().skip(i + 1).any(|(other, _)| other == name),
                "真机用例名重复：{name}"
            );
            assert!(
                !PENDING_GUI.iter().any(|(pending, _)| pending == name),
                "{name} 同时出现在真机与待实现两张表里"
            );
            // 真机表里的名字必须真的能跑（否则 `--selftest <name>` 会落到 5）
            assert!(
                fixture_whitelisted(name).is_some(),
                "{name} 列在 GUI_CASES 里却没有 fixture 配置"
            );
        }
    }

    /// 每个已实现用例在默认配置下都必须通过——否则 `--selftest all` 一上手就是红的，
    /// 而红着的自检等于没有自检（用户学到的第一课就是忽略它）。
    #[test]
    fn every_implemented_case_passes_on_default_config() {
        for case in CASES {
            match (case.run)() {
                Ok(_) => {}
                Err(why) => panic!("用例 {} 失败：{why}", case.name),
            }
        }
    }

    /// `list` 必须把两张表都列出来（含「尚未实现」，避免误以为已覆盖）。
    #[test]
    fn list_shows_both_implemented_and_pending() {
        let text = list_text();
        for case in CASES {
            assert!(text.contains(case.name), "list 缺 {}", case.name);
        }
        for (name, _) in GUI_CASES {
            assert!(text.contains(name), "list 缺真机用例 {name}");
        }
        for (name, _) in PENDING_GUI {
            assert!(text.contains(name), "list 缺待实现项 {name}");
        }
        assert!(text.contains("退出码 5"), "必须说明待实现项的退出码");
    }

    /// 自检必须在 `tauri::Builder` **之前**退出：否则「WebView2 起不来」会把
    /// 「判据对不对」的结论完全挡住（与 `--tray-only` 同一个理由）。
    #[test]
    fn selftest_runs_before_tauri_is_initialized() {
        let src = include_str!("main.rs");
        let ask = src
            .find("selftest::requested(&launch_args)")
            .expect("main 必须处理 --selftest");
        // 纯判据那一路必须在 Builder 之前就 `exit`（不能靠「后面会退出」）。
        // 不按字节数取区间：分支写成什么样是花括号的事，只锁「在 Builder 之前」。
        let exit = src[ask..]
            .find("selftest::run(name.as_deref())")
            .expect("--selftest 必须调用 run() 拿退出码");
        assert!(
            ask + exit
                < src
                    .find("tauri::Builder::default()")
                    .expect("main 必须建 app"),
            "--selftest 的纯判据分支必须在 tauri::Builder 之前执行"
        );
        let builder = src
            .find("tauri::Builder::default()")
            .expect("main 必须建 app");
        assert!(
            ask < builder,
            "自检分支必须在 tauri::Builder 之前（否则第二实例插件与 WebView2 会先介入）"
        );
    }

    /// 参数解析：两种写法都要认，且不能把紧邻的其它开关当成用例名。
    #[test]
    fn selftest_argument_forms_are_parsed() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(requested(&args(&["app.exe", "--selftest"])));
        assert!(requested(&args(&["app.exe", "--selftest=all"])));
        assert!(!requested(&args(&["app.exe", "--tray-only"])));
        assert_eq!(
            requested_name(&args(&["app.exe", "--selftest", "gate"])).as_deref(),
            Some("gate")
        );
        assert_eq!(
            requested_name(&args(&["app.exe", "--selftest=payload"])).as_deref(),
            Some("payload")
        );
        // 紧跟另一个开关时不算给了名字（否则 `--selftest --minimized` 会去找名为
        // `--minimized` 的用例，然后把清单当成错误打出来）
        assert_eq!(
            requested_name(&args(&["app.exe", "--selftest", "--minimized"])),
            None
        );
        assert_eq!(requested_name(&args(&["app.exe", "--tray-only"])), None);
    }

    /// `--selftest all` **只**跑纯判据：真机用例要建 webview，绝不能因为一次
    /// `all` 就把 CI（headless）或用户桌面弹出一堆隐藏窗口。
    #[test]
    fn all_selector_runs_only_pure_cases() {
        assert_eq!(run(Some("all")), 0);
        for (name, _) in GUI_CASES {
            // 真机用例走的是 `run_gui`（要 AppHandle），`run` 对它们只会说「不是 GUI 用例」
            assert_eq!(
                fixture_whitelisted(name),
                Some(*name == "inject-live"),
                "真机用例的期望必须显式（{name}）"
            );
        }
    }

    /// 退出码约定：未知 / 待实现 → 5（与「有用例失败」的 4 区分开，
    /// 否则 CI 或脚本无法判断「是坏了」还是「还没做」）。
    #[test]
    fn unknown_and_pending_cases_exit_with_five() {
        assert_eq!(run(Some("no-such-case")), 5);
        assert_eq!(run(Some(PENDING_GUI[0].0)), 5);
        assert_eq!(run(Some("all")), 0);
        assert_eq!(run(Some("list")), 0);
        assert_eq!(run(None), 0);
    }
}

// ---------- 真机用例（GUI）：注入闸门的 E2E ----------
//
// 复用本仓**已有的**「页面 → 宿主」通道：`on_document_title_changed`（主窗口的加载探针
// `LOAD_PROBE_JS` 就是这条路，注释里写得很清楚——不需要给页面任何 IPC 授权）。
// 夹具页在注入脚本跑完之后读 `window.__FNOS_SHELL__`，把结论写进 `document.title`：
//
//   放行（闸门通过）  → `__FNOS_SHELL__` 有值，assets 非空 → `FNOSSELFTEST:OK:<段数>`
//   拒绝（闸门挡住）  → 整个脚本体都没执行，`__FNOS_SHELL__` 是 undefined → `FNOSSELFTEST:MISSING`
//
// 这个信号之所以可信：闸门是**把整份载荷包在 if 里**（`injector::wrap_origin_script`），
// 拒绝时连 `window.__FNOS_SHELL__ = {…}` 那一句都不执行，所以「有没有」与「放不放行」等价。

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 夹具页写进标题的前缀。
pub const PROBE_PREFIX: &str = "FNOSSELFTEST:";

/// 探针结论。
#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    /// 注入生效，载荷里有这么多段（`assets` 的成员数）。
    Injected(usize),
    /// 闸门拒绝：`window.__FNOS_SHELL__` 不存在。
    Blocked,
}

/// 解析夹具页写进标题的结论（纯函数：宿主只认这个前缀，别的一律当作「还没到」）。
///
/// 返回 `None` 表示这条标题不是本探针的（可能是页面的正常标题，或探针还没跑）——
/// 调用方继续等，不能把它当成失败。
pub fn parse_probe_title(title: &str) -> Option<Result<Probe, String>> {
    let rest = title.trim().strip_prefix(PROBE_PREFIX)?;
    if rest == "MISSING" {
        return Some(Ok(Probe::Blocked));
    }
    if let Some(n) = rest.strip_prefix("OK:") {
        return Some(match n.trim().parse::<usize>() {
            Ok(n) => Ok(Probe::Injected(n)),
            Err(_) => Err(format!("探针给出的段数不是数字：{n}")),
        });
    }
    Some(Err(format!("探针结论无法识别：{rest}")))
}

/// 夹具页：注入脚本先跑（document_start），本页脚本在 `load` 之后读它的结果。
///
/// 延迟 200ms 再改标题：同一帧内多次 `document.title` 赋值会被 WebView2 合并成最后一次，
/// 而宿主只在**变化**时收到通知（`LOAD_PROBE_JS` 的注释里记过同一个坑）。
pub fn fixture_html() -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>fixture</title></head>\
         <body><h1>selftest fixture</h1><script>\
         setTimeout(function(){{try{{\
         var s=window.__FNOS_SHELL__;\
         var n=0;try{{n=s&&s.assets?Object.keys(s.assets).length:0;}}catch(e){{}}\
         document.title='{PROBE_PREFIX}'+(s?(n>0?'OK:'+n:'NO_ASSETS'):'MISSING');\
         }}catch(e){{document.title='{PROBE_PREFIX}ERROR';}}}},200);\
         </script></body></html>",
        PROBE_PREFIX = PROBE_PREFIX
    )
}

/// 单个用例的夹具配置：是否把夹具 origin 加进白名单（= 闸门是否该放行）。
pub fn fixture_whitelisted(case: &str) -> Option<bool> {
    match case {
        "inject-live" => Some(true),
        "third-party-no-inject" => Some(false),
        _ => None,
    }
}

/// 起一个只服务一个路径的极简 HTTP 服务器（标准库，无额外依赖）。
///
/// 返回夹具 URL 与一个「停服」开关：用例结束后置真，线程在下一次 accept 超时后退出
/// （进程随后 `exit`，这里只是不留悬空线程）。
fn start_fixture_server() -> Result<(String, Arc<Mutex<bool>>), String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("夹具端口绑定失败：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("取夹具端口失败：{e}"))?
        .port();
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("夹具监听设为非阻塞失败：{e}"))?;
    let stop = Arc::new(Mutex::new(false));
    let stop_for_thread = stop.clone();
    let body = fixture_html();
    std::thread::spawn(move || {
        loop {
            if stop_for_thread.lock().map(|s| *s).unwrap_or(true) {
                return;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // 读完请求头（不读完就写响应，Windows 上可能被 RST）
                    let mut buf = [0u8; 2048];
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = stream.read(&mut buf);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return,
            }
        }
    });
    Ok((format!("http://127.0.0.1:{port}/probe"), stop))
}

/// 跑一条真机用例；返回退出码（0 通过 / 4 失败）。
///
/// 由 `main` 的 setup 调用，**不建主窗口**（用不着标签页/托盘系统）：只建一个
/// `visible(false)` 的 webview，注入与主窗口完全相同的那段脚本（`build_init_script_with`
/// 外面套 `wrap_origin_script` 闸门），读回结论后退出。
pub fn run_gui<R: tauri::Runtime>(app: &tauri::AppHandle<R>, case: &str) -> i32 {
    let show = |line: &str| flog!("[selftest] {line}");
    let Some(whitelist) = fixture_whitelisted(case) else {
        show(&format!("✗ {case}：不是 GUI 用例"));
        return 5;
    };
    let (url, stop) = match start_fixture_server() {
        Ok(v) => v,
        Err(why) => {
            show(&format!("✗ {case}：{why}"));
            return 4;
        }
    };

    // 夹具配置：注入总开关必须开（关着的话 `build_init_script_with` 直接返回空串，
    // 那测的就不是闸门而是总开关了）；需要放行时把夹具 origin 加进白名单。
    let mut cfg = config::Config::default();
    cfg.shell.inject_enabled = true;
    cfg.shell.home_url = "https://nas.example.invalid".to_string();
    cfg.shell.nas_url = String::new();
    if whitelist {
        cfg.mods.enabled_origins = vec![url.trim_end_matches("/probe").to_string()];
    }
    cfg.normalize();

    let script = injector::wrap_origin_script(
        &crate::commands::shell_origins(&cfg),
        &injector::build_init_script_with(&cfg, None),
    );
    let probe_title: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let probe_for_cb = probe_title.clone();

    let parsed = match tauri::Url::parse(&url) {
        Ok(u) => u,
        Err(e) => {
            show(&format!("✗ {case}：夹具 URL 非法：{e}"));
            return 4;
        }
    };
    let built =
        tauri::WebviewWindowBuilder::new(app, "selftest", tauri::WebviewUrl::External(parsed))
            .title("selftest")
            .visible(false)
            .initialization_script(&script)
            .on_document_title_changed(move |_window, title| {
                if let Ok(mut slot) = probe_for_cb.lock() {
                    *slot = Some(title);
                }
            })
            .build();
    if let Err(e) = built {
        show(&format!("✗ {case}：建 self-test webview 失败：{e}"));
        return 4;
    }

    // 轮询放在独立线程：`setup` 回调是在事件循环里跑的，**在里面 sleep 会挡住
    // `on_document_title_changed` 的派发**——那样永远等不到结果（这个坑在真机上
    // 表现为「一直超时」，而代码看着完全正确）。
    let app = app.clone();
    let case = case.to_string();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut verdict: Option<Result<Probe, String>> = None;
        while Instant::now() < deadline {
            if let Ok(slot) = probe_title.lock() {
                if let Some(title) = slot.as_deref() {
                    if let Some(v) = parse_probe_title(title) {
                        verdict = Some(v);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Ok(mut s) = stop.lock() {
            *s = true;
        }
        let code = match verdict {
            None => {
                flog!("[selftest] ✗ {case}：20s 内没读到探针结论（页面没加载？注入脚本没跑？）");
                4
            }
            Some(Err(why)) => {
                flog!("[selftest] ✗ {case}：{why}");
                4
            }
            Some(Ok(probe)) => {
                let ok = match (&probe, whitelist) {
                    (Probe::Injected(n), true) => {
                        flog!("[selftest] ✓ {case}：闸门放行，载荷 {n} 段，window.__FNOS_SHELL__ 有值");
                        true
                    }
                    (Probe::Blocked, false) => {
                        flog!("[selftest] ✓ {case}：闸门拒绝，window.__FNOS_SHELL__ 不存在");
                        true
                    }
                    (Probe::Injected(_), false) => {
                        flog!("[selftest] ✗ {case}：未放行的 origin 竟然注入了（安全边界失效）");
                        false
                    }
                    (Probe::Blocked, true) => {
                        flog!("[selftest] ✗ {case}：白名单内的 origin 没有注入（闸门过严）");
                        false
                    }
                };
                if ok {
                    0
                } else {
                    4
                }
            }
        };
        // 自检进程不留在后台：先正常关掉那段隐藏 webview，再退出。
        // 直接 `exit` 会在 stderr 留下一行 Chromium 的
        // `Failed to unregister class Chrome_WidgetWin_0`——无害，但看着像失败。
        if let Some(win) = app.get_webview_window("selftest") {
            let _ = win.close();
            std::thread::sleep(Duration::from_millis(120));
        }
        std::process::exit(code);
    });
    0
}

#[cfg(test)]
mod gui_tests {
    use super::*;

    #[test]
    fn probe_titles_are_parsed_strictly() {
        assert_eq!(
            parse_probe_title("FNOSSELFTEST:OK:9"),
            Some(Ok(Probe::Injected(9)))
        );
        assert_eq!(
            parse_probe_title("FNOSSELFTEST:MISSING"),
            Some(Ok(Probe::Blocked))
        );
        // 不是探针的标题（页面自己的标题 / 探针还没跑）→ 继续等
        assert_eq!(parse_probe_title("我的 NAS"), None);
        assert_eq!(parse_probe_title(""), None);
        // 探针自己报错、或段数不合法 → 失败（不能当成「再等等」）
        assert!(matches!(
            parse_probe_title("FNOSSELFTEST:NO_ASSETS"),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_probe_title("FNOSSELFTEST:OK:abc"),
            Some(Err(_))
        ));
    }

    #[test]
    fn fixture_declares_both_gui_cases_with_opposite_expectations() {
        assert_eq!(fixture_whitelisted("inject-live"), Some(true));
        assert_eq!(fixture_whitelisted("third-party-no-inject"), Some(false));
        assert_eq!(fixture_whitelisted("payload"), None);
        assert_eq!(fixture_whitelisted("inject-live-typo"), None);
        // 两条用例都必须在 PENDING_GUI 之外有实现（`--selftest <name>` 才不会落到 5）
        for case in ["inject-live", "third-party-no-inject"] {
            assert!(
                fixture_whitelisted(case).is_some(),
                "{case} 必须已实现，否则应从清单里去掉"
            );
        }
    }

    #[test]
    fn fixture_page_uses_the_document_title_channel_only() {
        let html = fixture_html();
        assert!(html.contains(PROBE_PREFIX));
        assert!(html.contains("window.__FNOS_SHELL__"));
        // 只用 document.title 回传：不得引入 IPC / fetch / WebSocket 之类的新通道
        for forbidden in ["__TAURI", "fetch(", "XMLHttpRequest", "WebSocket"] {
            assert!(!html.contains(forbidden), "夹具不得使用 {forbidden}");
        }
    }

    /// 本地夹具服务器真的能返回那页 HTML（不依赖 WebView2，可在这里直接验证）。
    #[test]
    fn fixture_server_serves_the_page() {
        let (url, stop) = start_fixture_server().expect("夹具必须能起服务");
        let body = {
            use std::io::{Read, Write};
            let addr = url.trim_start_matches("http://");
            let addr = addr.trim_end_matches("/probe");
            let mut stream = std::net::TcpStream::connect(addr).expect("连夹具");
            stream
                .write_all(b"GET /probe HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .expect("发请求");
            let mut out = String::new();
            let _ = stream.read_to_string(&mut out);
            out
        };
        if let Ok(mut s) = stop.lock() {
            *s = true;
        }
        assert!(body.starts_with("HTTP/1.1 200 OK"), "响应头：{body}");
        assert!(body.contains("selftest fixture"), "响应体必须含夹具页");
        assert!(body.contains(PROBE_PREFIX));
    }
}
