//! 开机自动启动（HKCU 的 Run 键）。
//!
//! 本壳的常驻形态是托盘（D5：关窗只隐藏），但登录 Windows 后仍要用户手动点一次才开始
//! 保活/收消息——与「NAS 桌面常驻」的定位不一致。设置 → 通用里的 `shell.autoStart`
//! 打开后，这里负责把当前 exe 写进：
//!
//! ```text
//! HKCU\Software\Microsoft\Windows\CurrentVersion\Run
//!   fnOS Desktop = "<安装目录>\fnOS.exe" --minimized
//! ```
//!
//! 几个边界：
//!
//! - **只写 HKCU**：安装器是 per-user（`installMode: currentUser`），不需要管理员权限；
//! - **命令行走 `reg.exe`**：不新增依赖、不碰裸注册表 API；`CREATE_NO_WINDOW` 避免 GUI
//!   进程启动子进程时闪出控制台。写入/删除后都**回读复核**，不把「命令退出码 0」当成
//!   「注册表真的变了」；
//! - **卸载清理**：`nsis-hooks.nsh` 的 `NSIS_HOOK_PREUNINSTALL` 删除同一个值，避免卸载后
//!   留下一条指向不存在文件的登录启动项（见测试里的契约断言）；
//! - **失败不阻断主流程**：登录自启只是便利功能，注册表拒绝写入时只落日志（用户在设置页
//!   看到开关是开的，但下次启动会再同步一次）；真正需要反馈的写盘失败仍按原路径报错。
//!
//! `--minimized` 在 `main.rs` 里解析：登录自启时建窗但**不显示**，托盘图标照常可用；
//! 用户从开始菜单/桌面快捷方式手动启动（没有该参数）时仍然正常弹出主窗口。

use std::path::Path;

/// Run 键路径（HKCU 下）。
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Run 值名。带空格是刻意的：任务管理器「启动」页里显示为 `fnOS Desktop`。
pub const RUN_VALUE_NAME: &str = "fnOS Desktop";
/// 登录自启参数：启动后不弹主窗口，只在托盘后台运行。
pub const MINIMIZED_ARG: &str = "--minimized";

/// Run 值里的命令行：exe 路径加引号，再带 `--minimized`。
///
/// 引号是必需的：Windows 的 Run 解析器按空白切分，而安装目录（`%LOCALAPPDATA%` 或用户
/// 自定义路径）经常含空格。路径里的 `\\?\` 前缀一并剥掉（`current_exe()` 在部分路径下
/// 会带它；`CreateProcess` 虽接受，但人看注册表时是无意义的噪声）。
pub fn run_value_data(exe: &Path) -> String {
    let raw = exe.display().to_string();
    let exe = crate::paths::strip_verbatim_prefix(&raw);
    format!("\"{exe}\" {MINIMIZED_ARG}")
}

/// 参数表里是否带 `--minimized`（大小写不敏感；只认完整参数，不做前缀匹配）。
pub fn wants_minimized<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter()
        .any(|a| a.as_ref().eq_ignore_ascii_case(MINIMIZED_ARG))
}

/// 运行 `reg.exe`（隐藏控制台窗口）。
#[cfg(windows)]
fn run_reg(args: &[&str]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.args(args);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.output().map_err(|e| format!("无法运行 reg.exe：{e}"))
}

/// 当前用户是否已注册本应用的启动项（只读，供写入/删除后复核）。
#[cfg(windows)]
fn is_registered() -> Result<bool, String> {
    let out = run_reg(&["query", RUN_KEY, "/v", RUN_VALUE_NAME])?;
    Ok(out.status.success())
}

/// 把开机自启同步到注册表：`true` = 写入当前 exe（带 `--minimized`）；`false` = 删除。
///
/// 幂等：重复调用只会覆盖成同一个值 / 删除一个可能不存在的值。
#[cfg(windows)]
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("取当前程序路径失败，无法写开机启动项：{e}"))?;
        let data = run_value_data(&exe);
        let out = run_reg(&[
            "add",
            RUN_KEY,
            "/v",
            RUN_VALUE_NAME,
            "/t",
            "REG_SZ",
            "/d",
            data.as_str(),
            "/f",
        ])?;
        if !out.status.success() {
            return Err(format!(
                "写入开机启动项失败：{}",
                stderr_snippet(&out.stderr)
            ));
        }
        if !is_registered()? {
            return Err("写入开机启动项后复核失败：注册表里读不到这个值".into());
        }
        crate::logfile::flog!("[fnos] 开机自启已启用：{data}");
        Ok(())
    } else {
        // 值本来就不存在时 reg delete 返回非零——不是错误；以复核结果为准。
        let _ = run_reg(&["delete", RUN_KEY, "/v", RUN_VALUE_NAME, "/f"])?;
        if is_registered()? {
            return Err("删除开机启动项后复核失败：注册表里仍然存在".into());
        }
        crate::logfile::flog!("[fnos] 开机自启已关闭");
        Ok(())
    }
}

/// 非 Windows 构建是空操作（本壳只发布 Windows；保留符号让代码路径可编译）。
#[cfg(not(windows))]
pub fn set_enabled(_enabled: bool) -> Result<(), String> {
    Ok(())
}

/// 尽力同步：失败只落日志。只用于**启动时**的修复（不让注册表问题拖住建窗）。
pub fn sync_at_startup(enabled: bool) {
    if let Err(e) = set_enabled(enabled) {
        crate::logfile::flog!("[fnos] 开机自启同步失败（autoStart={enabled}）：{e}");
    }
}

#[cfg(windows)]
fn stderr_snippet(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        "reg.exe 返回非零退出码（没有输出）".to_string()
    } else {
        line.chars().take(200).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Run 值必须是一个完整命令行：带引号的 exe + `--minimized`。
    #[test]
    fn run_value_is_a_quoted_command_with_minimized() {
        let exe = PathBuf::from(r"C:\Users\Me\AppData\Local\fnOS\fnOS.exe");
        assert_eq!(
            run_value_data(&exe),
            r#""C:\Users\Me\AppData\Local\fnOS\fnOS.exe" --minimized"#
        );
        // 带空格的目录：引号正是为它存在的
        let spaced = PathBuf::from(r"D:\Program Files\fnOS\fnOS.exe");
        assert_eq!(
            run_value_data(&spaced),
            r#""D:\Program Files\fnOS\fnOS.exe" --minimized"#
        );
    }

    /// `current_exe()` 可能带 `\\?\` 逐字前缀；写进注册表前剥掉（只对盘符形式）。
    #[test]
    fn run_value_strips_the_verbatim_prefix() {
        let exe = PathBuf::from(r"\\?\C:\fnOS\fnOS.exe");
        assert_eq!(run_value_data(&exe), r#""C:\fnOS\fnOS.exe" --minimized"#);
    }

    /// 只认完整参数；大小写不敏感；不做前缀/子串匹配。
    #[test]
    fn minimized_arg_is_matched_exactly() {
        assert!(wants_minimized(["fnos.exe", "--minimized"]));
        assert!(wants_minimized(["fnos.exe", "--MINIMIZED"]));
        assert!(!wants_minimized(["fnos.exe"]));
        assert!(!wants_minimized(["fnos.exe", "--minimized=1"]));
        assert!(!wants_minimized(["fnos.exe", "--min"]));
    }

    /// 卸载器必须删除同一个 Run 值，否则卸载后会留下一条指向不存在文件的登录项。
    /// 这条同时锁定 `tauri.conf.json` 真的引用了这份 hooks 文件。
    #[test]
    fn uninstall_hook_removes_the_same_run_value() {
        let hooks = include_str!("../nsis-hooks.nsh");
        assert!(
            hooks.contains("NSIS_HOOK_PREUNINSTALL"),
            "hooks 必须定义卸载前钩子"
        );
        assert!(
            hooks.contains("DeleteRegValue HKCU")
                && hooks.contains(RUN_KEY)
                && hooks.contains(RUN_VALUE_NAME),
            "卸载钩子必须删除 HKCU Run 下的同一个值"
        );
        let conf = include_str!("../tauri.conf.json");
        assert!(
            conf.contains("\"installerHooks\"") && conf.contains("nsis-hooks.nsh"),
            "tauri.conf.json 必须在 NSIS 配置里引用 nsis-hooks.nsh"
        );
    }

    /// 默认关；配置字段名是 camelCase 的 `autoStart`（与设置页 data-patch 一致）。
    #[test]
    fn config_defaults_to_no_autostart() {
        let cfg = crate::config::Config::default();
        assert!(!cfg.shell.auto_start);
        let json = serde_json::to_value(&cfg).unwrap();
        assert_eq!(json["shell"]["autoStart"], serde_json::json!(false));
    }
}
