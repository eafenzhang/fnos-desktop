//! 启动失败的**用户可见**提示（原生 MessageBox）。
//!
//! 为什么需要：release 版没有控制台（`windows_subsystem = "windows"`），`build_main_window`
//! 返回 `io::Error code 5` 时用户看到的只是「双击没反应」。日志虽然落盘，但用户不知道去哪看。
//! 这里把错误整理成一段人话 + 可执行建议，**先写日志、再弹原生框**，最后以可区分的退出码退出。
//!
//! 判定逻辑（[`classify_startup_error`]）是纯函数：单测直接喂错误文本，不需要窗口系统，
//! 也不会真的弹框。

use crate::logfile::LOG_FILE_NAME;

/// 建窗失败时的进程退出码（与 panic 的 101、正常退出的 0 区分开）。
///
/// 用户点掉提示框后进程按这个码退出——现场回传「程序闪退」时可以据此区分
/// 「建窗/WebView2 失败」与「其它崩溃」。
pub const EXIT_CODE_WEBVIEW_FAILURE: i32 = 3;

/// 一条「启动失败」的完整文案：弹框与日志共用同一份，避免两处说法不一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupFailure {
    pub title: String,
    pub body: String,
    /// 写进 `app.log` 的一行（不含时间戳：时间戳由 `logfile::emit` 统一加）。
    pub log_line: String,
    /// 进程退出码（留字段是为了将来细分：建窗 / 加载 / 托盘）。
    pub exit_code: i32,
}

/// 把「建窗失败」分类成用户能照做的提示。
///
/// 判据只看错误文本：`os error 5` / `0x80070005` / `拒绝访问` / `Access is denied` 都归到
/// 「WebView2 初始化被拒」这一档——这是实机验证过的真实形态（提权进程里创建 WebView2
/// 环境返回 `E_ACCESSDENIED`）。
pub fn classify_startup_error(step: &str, error: &str) -> StartupFailure {
    let log_path = crate::paths::config_dir()
        .join(LOG_FILE_NAME)
        .display()
        .to_string();
    let permission_denied = error.contains("os error 5")
        || error.contains("0x80070005")
        || error.contains("拒绝访问")
        || error.to_ascii_lowercase().contains("access is denied");
    let advice = if permission_denied {
        "WebView2 初始化被拒绝（0x80070005）。如果你是以管理员身份运行的，\
         请改用普通用户身份启动；否则请确认已安装 WebView2 运行时（当前机器已装 158）。"
    } else {
        "请查看下方日志文件的最后几行；若反复失败，可尝试重新安装 WebView2 运行时\
         （当前机器已装 158）。"
    };
    StartupFailure {
        title: "fnOS Desktop 启动失败".to_string(),
        body: format!("{step}失败。\n\n原始错误：\n{error}\n\n{advice}\n\n日志文件：\n{log_path}"),
        log_line: format!("[fnos] 启动失败（{step}）：{error}；日志：{log_path}"),
        exit_code: EXIT_CODE_WEBVIEW_FAILURE,
    }
}

/// 弹原生错误框（阻塞到用户点「确定」）。
///
/// 不依赖 tauri：此时窗口系统可能正是失败的那一环，用最底层的 `MessageBoxW` 才稳。
#[cfg(windows)]
pub fn show_failure(failure: &StartupFailure) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let title = wide(&failure.title);
    let body = wide(&failure.body);
    // SAFETY: 两个指针都指向本函数内仍然存活、以 NUL 结尾的 UTF-16 缓冲；
    // `MB_OK | MB_ICONERROR` 不需要回调或额外 handle，父窗口传 null 即可。
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// 非 Windows 只打到 stderr（本项目的发布形态只有 Windows，这条分支仅为可编译）。
#[cfg(not(windows))]
pub fn show_failure(failure: &StartupFailure) {
    eprintln!("{}", failure.title);
    eprintln!("{}", failure.body);
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 权限类错误：必须点出 0x80070005、给出「改用普通用户身份启动」、并带上日志路径。
    #[test]
    fn access_denied_error_gets_a_webview_permission_hint() {
        let f = classify_startup_error(
            "创建主窗口（WebView2 初始化）",
            "io error: 拒绝访问 (os error 5)",
        );
        assert_eq!(f.title, "fnOS Desktop 启动失败");
        assert!(f.body.contains("创建主窗口"), "正文必须写明失败步骤");
        assert!(f.body.contains("os error 5"), "正文必须保留原始错误");
        assert!(f.body.contains("0x80070005"), "权限问题必须点出 HRESULT");
        assert!(f.body.contains("普通用户身份启动"), "必须给可执行建议");
        assert!(f.body.contains("app.log"), "必须给出日志文件位置");
        assert_eq!(f.exit_code, 3, "建窗失败要能和 panic(101)/正常(0) 区分");
        assert!(f.log_line.contains("[fnos] 启动失败"));
        assert!(f.log_line.contains("os error 5"), "日志里要留原始错误");
    }

    /// 非权限类错误：不许硬安一个 0x80070005，仍要保留原文并给排查建议。
    #[test]
    fn unknown_error_keeps_the_raw_text_without_guessing_the_cause() {
        let f = classify_startup_error("创建主窗口", "CreateWindowExW failed: 1450");
        assert!(f.body.contains("1450"), "原始错误不能被吞");
        assert!(
            !f.body.contains("0x80070005"),
            "不是权限问题就不要安一个权限结论"
        );
        assert!(f.body.contains("WebView2 运行时"));
        assert_eq!(f.exit_code, EXIT_CODE_WEBVIEW_FAILURE);
    }

    /// `Access is denied`（英文系统）也必须进权限档——否则英文机上给的是无效建议。
    #[test]
    fn english_access_denied_is_classified_as_permission_issue() {
        let f = classify_startup_error("WebView2 初始化", "Access is denied. (0x80070005)");
        assert!(f.body.contains("普通用户身份启动"));
    }
}
