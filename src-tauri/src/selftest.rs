// `--selftest`：**不开窗口**就能跑的自检用例。
//
// 为什么需要它（承接 `docs/analysis/2026-12-09-功能实现度盘点.md` 里那一整列「未验证」）：
// 注入生效、第三方站不注入、飞牛域名族放行这些结论**都没有真机自动化验证**，只有人工
// 点击确认；而 `--tray-only` 已经证明「把一件事单独拎出来测」是这套代码里最省事的排障
// 手段（托盘那条根因就是这么定位的）。这里把它扩成一张用例表。
//
// 本文件**只装不需要 WebView2 / 不需要 GUI 的用例**：它们在 `tauri::Builder` 之前跑完
// 就退出，前提是拿到的判据函数都是纯函数（载荷装配、闸门判定、配置往返）。GUI 类用例
// （真导航 → 读回 `window.__FNOS_SHELL__`）另外需要：
//   · 一份本地 HTTP 夹具（进程内 TcpListener）；
//   · 页面 → 宿主的读回通道（复用 `on_page_report` 那条，或 `initialization_script`
//     注入一小段把结果写到 title 上再读）；
//   · 与 `tauri-plugin-single-instance` 的协调（第二实例会把已有窗口叫到前台就退出）。
// 这三条都不小，且没有真机就没法验证「写对了」——所以显式列在 [`PENDING_GUI`] 里，
// 不假装它们已经跑过（`list` 会打印出来，`run` 会对它们返回退出码 5）。
//
// 退出码：0 = 全通过；4 = 有用例失败；5 = 用例不存在／尚未实现（GUI 类）。
// 输出**只走 `flog!`**（stderr + 落盘）：debug 版有控制台能直接看，release 版没有控制台
// （R9），此时唯一能看到结论的地方是 `%APPDATA%\com.fnos.desktop\app.log`。
// 不要再叠一层 `println!`：debug 下每行会打印两遍。
use crate::config;
use crate::injector;
use crate::logfile::flog;

/// 一个自检用例。
pub struct Case {
    /// 命令行里用的名字（`--selftest <name>`）。
    pub name: &'static str,
    /// 一句话说明「这条证明了什么」。
    pub what: &'static str,
    /// 具体判定。`Ok(细节)` = 通过，`Err(原因)` = 失败（原因会原样打印，不能是空串）。
    pub run: fn() -> Result<String, String>,
}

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
pub const PENDING_GUI: &[(&str, &str)] = &[
    (
        "inject-live",
        "真导航到白名单内的本地页面：页面里 window.__FNOS_SHELL__ 存在且 assets 非空",
    ),
    (
        "third-party-no-inject",
        "真导航到未放行的第三方页面：window.__FNOS_SHELL__ 不存在（闸门挡住）",
    ),
    (
        "fnos-domain-live",
        "飞牛域名族 host 的真页面：闸门放行（需要可解析的 *.fnos.net 测试主机）",
    ),
];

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
    out.push_str("尚未实现（需真机 WebView2，运行会返回退出码 5）：\n");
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
            // 待实现的名字不得与已实现的重名（否则 `--selftest x` 的结论会有歧义）
            assert!(
                !PENDING_GUI.iter().any(|(name, _)| *name == a.name),
                "{} 同时出现在已实现与待实现两张表里",
                a.name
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
        let exit = src[ask..]
            .find("std::process::exit(code)")
            .expect("--selftest 必须自己决定退出码");
        assert!(exit < 400, "--selftest 分支必须紧随其后就退出：{exit}");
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
