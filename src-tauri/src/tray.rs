//! 托盘图标 + 菜单（spec §7）。
//!
//! **T14g 起的菜单是 4 个动作项 + 1 条分隔线**，全部是无状态的瞬时动作：
//!
//! ```text
//! 显示窗口     → 显示 + 前置主窗口（最小化则先还原；不再是显示/隐藏开关）
//! 重新加载     → 以当前配置重建主窗口
//! 系统设置     → 打开设置窗
//! ──────────
//! 退出         → 退出
//! ```
//!
//! 「检查更新」按用户要求**移进设置页**（设置 → 更新：检查、实时下载进度、安装重启）：
//! 托盘菜单只保留基础动作，更新这种带过程反馈的操作放在能看到进度的窗口里做。
//!
//! 于是 `sync_menus` 这条「把配置推给菜单」的通路**整体消失**了：勾选项「注入 mods」
//! 移出托盘（该开关只在设置窗，经 `set_config` 生效），「打开 NAS」连同它的 `nasUrl`
//! 置灰逻辑一并移除。没有动态状态的菜单不需要同步，也就没有「菜单状态与 config.json
//! 不一致」这一类缺陷可谈。

use crate::{config::Config, MAIN_WINDOW};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, Runtime,
};

pub const TRAY_ID: &str = "main-tray";

/// 托盘图标 = 上游 fnOS 品牌图标的 32×32 那一枚（T14a）。
///
/// 取代原先内存手绘的 32×32 RGBA 占位图。`include_bytes!` 的是
/// `tools/vendor-mods.ps1` 从 `.ref/fnOS_UI_Mods/icons/icon32.png` 逐字节拷进来的
/// vendored 资产（provenance 记在 `assets/fnos-mods/NOTICE` 的 SHA-256 表里），
/// 不是再手写一份二进制。32×32 正是 Windows 托盘通知区域的需求尺寸，
/// 因此这里不需要 `tauri.conf.json` 的 `bundle.icon` 那套多尺寸资源。
fn icon() -> tauri::Result<Image<'static>> {
    Image::from_bytes(include_bytes!("../assets/fnos-mods/icons/icon32.png"))
}

pub fn install<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?;
    // Task 11（spec §12.3：「主窗口加载失败/离线 → 内置错误页 + 重试」）：错误页本身没有
    // 任何 IPC 授权，重试入口必须由宿主提供——这里是其中之一（另一个是设置窗状态条的「重试」）。
    let reload = MenuItem::with_id(app, "reload", "重新加载", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "系统设置", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &reload, &settings, &sep, &quit])?;

    // **必须把返回值存回 app**——`TrayIcon` 是引用计数的 RAII 句柄：
    // 源码注释原话是 "the icon is removed when the last instance is dropped"
    //（tauri-2.12.0/src/tray/mod.rs:394）。此前写成 `.build(app)?;` 直接丢弃返回值，
    // 于是「创建成功」之后立刻被 drop → 系统托盘里从来没有图标，而日志里一切正常。
    // 2026-12-10 用户报「没有看到托盘图标」才查出这一条。
    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon()?)
        .tooltip("fnOS")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "show" => show_main(app),
            "reload" => crate::commands::reload_main_window(app),
            "settings" => crate::commands::open_settings(app),
            "quit" => {
                crate::commands::save_window_geom(app);
                crate::commands::save_tab_session(app);
                crate::commands::restore_taskbar(); // 全屏中退出时不能让任务栏一直消失
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // 用户要求：单击托盘图标 = 显示主窗口。Windows 的单击在 WM_LBUTTONUP
            // 触发（MouseButtonState::Up = 释放）；不抢右键菜单。
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    // 存进 manager：`app.tray_by_id(TRAY_ID)` 是其他模块（如更新 tooltip）的取用入口。
    // **不能只 `let _ = tray;`** —— 那仍然是「活在局部作用域」，函数返回即 drop。
    app.manage(TrayHandle { _icon: tray });
    // tauri 侧登记确认：`tray_by_id` 从 resources_table 取，取不到说明这次创建没落到
    // 内部状态里（真失败的强信号）。Shell 侧是否真的显示，由 `verify_shell` 再查一层。
    match app.tray_by_id(TRAY_ID) {
        Some(_) => {}
        None => crate::logfile::flog!("[fnos] 托盘句柄登记失败（tray_by_id 取不到）"),
    }
    verify_shell(app);
    Ok(())
}

/// 托盘图标的存活持有者。
///
/// 存在的唯一理由：`TrayIcon` 一旦被 drop，图标就从系统托盘消失（引用计数语义）。
/// 把句柄挂在 tauri 的 manager 上 → 生命周期跟 AppHandle 一致 → 图标常驻。
struct TrayHandle<R: Runtime> {
    /// 只为持有，永不读取：`_icon` 前缀让 rustc 不报 dead_code。
    _icon: tauri::tray::TrayIcon<R>,
}

/// 菜单「显示窗口」：显示 + `set_focus`，最小化的先还原。
///
/// **不再隐藏**（T14a 之前是「显示 / 隐藏主窗口」开关，`toggle_main` 已随本次改动删除）。
/// 为什么必须先看 `is_minimized()`：最小化的窗口 `is_visible()` 仍是 true，只调
/// `show()` + `set_focus()` 不会把它从任务栏还原出来——用户点了「显示窗口」却什么也
/// 看不到。三步都对结果有贡献：`unminimize` 还原、`show` 兜住「窗口被 hide 到托盘」的
/// 情形（`closeToTray=true` 时关窗走的就是 hide）、`set_focus` 才真正把它带到前台。
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_window(MAIN_WINDOW) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 更新状态变化时更新托盘 tooltip（托盘没有徽标/气泡 API，这是最低成本的常驻提示）。
///
/// 只在**阶段变化**时调用（下载进度 120ms 一次，不该刷 tooltip）。
pub fn set_update_tooltip<R: Runtime>(app: &AppHandle<R>, text: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(text));
    }
}

/// 把配置里的窗口几何（尺寸 + 位置）套到刚建好的主窗口上。
///
/// 留在 `tray.rs` 是历史位置（与「窗口」相关的窗口操作集中在这两个函数里），由
/// `commands::build_main_window_with` 在建窗时调用。
///
/// T14c 修复轮 20 起，位置/尺寸在**建窗时**（`builder.position` / `builder.inner_size`）
/// 就已经带上——首启路径「建窗即可见」，build 之后才补套位置会让窗口先在 OS 默认的
/// 左上角落脚、再跳到保存的位置（用户实测「启动时从左上跳到居中」）。本函数保留为
/// **幂等兜底**：同一份配置再套一次，正常路径下不改变任何值。
/// T14d：主窗口是 `Window`（无边框 + 多 Webview），这里的读写全是 Window 方法。
pub fn apply_window_geom<R: Runtime>(w: &tauri::Window<R>, cfg: &Config) {
    let g = &cfg.shell.window;
    // 防御（消费侧）：权威夹取在 `config::WindowGeom::clamp_to_usable`（`Config::normalize`
    // 必经，Item 2），所以正常路径下这里不会看到 `w/h = 0`；保留这道判断是为了让
    //「0 尺寸的 set_size 会让窗口不可见」这条不可能再从任何来源发生。
    if g.w > 0.0 && g.h > 0.0 {
        let _ = w.set_size(tauri::LogicalSize::new(g.w, g.h));
    }
    if let (Some(x), Some(y)) = (g.x, g.y) {
        // 最小化窗口的位置是 -32000（Windows 的哨兵值），不能当成合法坐标用
        if x > -10000.0 && y > -10000.0 {
            let _ = w.set_position(tauri::LogicalPosition::new(x, y));
        }
    }
}

// ---------- 诊断：自建托盘通知项，绕过 tray-icon ----------
//
// 用途：tray-icon 的 `NIM_ADD` 失败是静默的，只有自己按**同样的参数**调一次才能拿到
// 错误码与失败原因。这段**不替代** tray-icon（菜单/事件仍由它负责），只在自检失败时
// 额外注册一个最小图标作为兜底——Shell 接受它就至少保证了「托盘里有个东西可点」。
//
// 2026-12-10：用户报「没有看到托盘图标」，实测 tray-icon 的 NIM_ADD 被拒（rect 取不到），
// 而进程外独立探针用同一张 PNG 却能成功。差异可能在 tray-icon 传的 HICON 上。

/// 兜底托盘：直接用 Win32 `Shell_NotifyIcon` 注册一个只有 tooltip 的图标。
///
/// 失败返回错误码（`GetLastError`），成功返回 `Ok(())`。调用方据此落日志。
#[cfg(windows)]
pub fn register_fallback<R: Runtime>(app: &AppHandle<R>) -> Result<(), u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, LoadIconW, RegisterClassW, IDI_APPLICATION,
        WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    // Shell_NotifyIcon 相关类型在 windows-sys 的 Win32_UI_Shell，需要 feature。
    // 这个项目没有开该 feature，所以这里用**手写绑定**（结构体布局与 Win32 头文件一致，
    // 已在 2026-12-10 用 Python ctypes 交叉验证：size = 976 字节）。
    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: isize,
        uid: u32,
        uflags: u32,
        ucallback_message: u32,
        hicon: isize,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: [u8; 16],
        h_balloon_icon: isize,
    }
    extern "system" {
        fn Shell_NotifyIconW(message: u32, data: *mut NotifyIconDataW) -> i32;
    }
    const NIM_ADD: u32 = 0;
    const NIF_MESSAGE: u32 = 1;
    const NIF_ICON: u32 = 2;
    const NIF_TIP: u32 = 4;

    let hinstance =
        unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) };
    let class_name: Vec<u16> = "fnos_tray_fallback\0".encode_utf16().collect();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: hinstance as _,
        lpszClassName: class_name.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    unsafe { RegisterClassW(&wc) };
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance as _,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err(unsafe { windows_sys::Win32::Foundation::GetLastError() });
    }
    let hicon = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };
    let mut nid: NotifyIconDataW = unsafe { std::mem::zeroed() };
    nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
    nid.hwnd = hwnd as isize;
    nid.uid = 1;
    nid.uflags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.ucallback_message = WM_USER + 1;
    nid.hicon = hicon as isize;
    for (i, c) in "fnOS".encode_utf16().enumerate() {
        nid.sz_tip[i] = c;
    }
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &mut nid) };
    if ok == 0 {
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        unsafe { DestroyWindow(hwnd) };
        return Err(err);
    }
    let _ = app; // 当前的兜底图标只提供 tooltip；菜单仍由 tray-icon 那条路负责
    crate::logfile::flog!("[fnos] 兜底托盘图标已注册（Shell 接受）");
    Ok(())
}

#[cfg(not(windows))]
pub fn register_fallback<R: Runtime>(_app: &AppHandle<R>) -> Result<(), u32> {
    Err(0)
}

// ---------- Shell 侧自检与补偿 ----------
//
// 背景（2026-12-10 用户报「没有看到托盘图标」）：`tray-icon` crate 的 `NIM_ADD` 失败时
// **静默忽略**（源码 `platform_impl/windows/mod.rs:159` 的空 if 分支），只等 `TaskbarCreated`
// 广播再重试——而那条广播只在 explorer.exe 重启时来。于是「Shell 拒绝一次」就变成
// 「直到重启 explorer 之前永远没有图标」，且日志里一切正常（tauri 侧句柄登记成功）。
//
// 对策：建完托盘后**自检** `TrayIcon::rect()`——它是 `Shell_NotifyIconGetRect` 的封装，
// 在**本进程内**调用（不受跨进程权限影响）。拿到矩形 = 图标真的在 Shell 里；
// 返回 None = Shell 侧没有它。这是唯一可信的进程内判据。

/// 自检：Shell 是否真的接受了这个托盘图标，失败则尝试恢复。
#[cfg(windows)]
fn verify_shell<R: Runtime>(app: &AppHandle<R>) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return; // 上面已经记过「登记失败」
    };
    match tray.rect() {
        Ok(Some(r)) => {
            // 打印得到的矩形（Debug 形态即可：这里只要「有值」这个事实）
            crate::logfile::flog!("[fnos] 托盘图标已在 Shell 中就绪（{r:?}）");
        }
        Ok(None) => {
            // rect() 返回 None：图标不在 Shell 的通知区里（NIM_ADD 被拒或从未生效）。
            // 尝试用「先隐藏再显示」触发一次重注册（tray-icon 的 set_visible 会发
            // WM_USER_SHOW_TRAYICON → set_tray_visible → NIM_MODIFY；虽然对缺失的图标
            // 通常无效，但若只是被隐藏则能生效）。
            let _ = tray.set_visible(false);
            let _ = tray.set_visible(true);
            match tray.rect() {
                Ok(Some(_)) => crate::logfile::flog!("[fnos] 托盘图标经重试后已恢复"),
                _ => {
                    // tray-icon 那条路彻底不行 → 用自建的最小通知项兜底。
                    // 它只有 tooltip（没有菜单），但至少让用户**看得到**、知道程序还在。
                    match register_fallback(app) {
                        Ok(()) => crate::logfile::flog!(
                            "[fnos] tray-icon 注册失败，已用兜底图标（无右键菜单）替代"
                        ),
                        Err(code) => {
                            // 一次把「为什么 + 怎么办」写全，不要让用户只能干看着。
                            // 用 `concat!` 拼**格式串**（不是先拼好再用 replace）：分句写在源码里
                            // 可读，运行时仍是一条完整日志，不会被折成一坨空格。
                            let il = process_integrity_label();
                            crate::logfile::flog!(
                                concat!(
                                    "[fnos] 托盘图标无法注册（err={}，本进程完整性={}）。",
                                    "常见原因：本进程完整性级别低于任务栏（explorer.exe），",
                                    "Windows 的 UIPI 会拒绝对高完整性 Shell 注册通知图标。",
                                    "注意：本机「以管理员身份运行」无效——实测 Medium/High 下",
                                    "WebView2 反而创建失败（0x80070005），因为 WebView2 要求",
                                    "与 Shell 同级或更低的完整性。要让两者都工作，需让 explorer",
                                    "回到 Medium（UAC 的 ConsentPromptBehaviorAdmin 改为 5，",
                                    "或改用非内置 Administrator 账户日常登录）。",
                                    "（关窗行为已自动降级为「真正退出」，不会让程序无声消失）"
                                ),
                                code,
                                il
                            );
                        }
                    }
                }
            }
        }
        Err(e) => {
            crate::logfile::flog!("[fnos] 托盘自检失败：{e}");
        }
    }
}

#[cfg(not(windows))]
fn verify_shell<R: Runtime>(_app: &AppHandle<R>) {}

/// 本进程的完整性级别标签（Low / Medium / High / System / 未知）。
///
/// 只用于**诊断日志**：托盘注册失败时把「本进程是什么级别」写出来，
/// 用户/维护者才能判断是不是 UIPI 的完整性不匹配（低 IL 进程无法向高 IL 的
/// explorer 注册通知图标）。取不到就返回 "未知"，绝不让诊断本身成为失败点。
#[cfg(windows)]
pub fn integrity_label_for_log() -> &'static str {
    process_integrity_label()
}

fn process_integrity_label() -> &'static str {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenIntegrityLevel, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY：句柄由 OpenProcessToken 填充；失败直接返回「未知」。
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return "未知";
    }
    let mut needed: u32 = 0;
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if needed == 0 {
        unsafe { CloseHandle(token) };
        return "未知";
    }
    // TOKEN_MANDATORY_LABEL 里是一个 SID；用足够的缓冲装下它。
    let mut buf = vec![0u8; needed as usize];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        )
    };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return "未知";
    }
    // SAFETY：buf 已按 TokenIntegrityLevel 布局填充（TOKEN_MANDATORY_LABEL { SID_AND_ATTRIBUTES { Sid, Attributes } }）。
    let label = unsafe { &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    if label.Label.Sid.is_null() {
        return "未知";
    }
    // 完整性的 RID 是 SID 的最后一个子权威（0x1000/0x2000/0x3000/0x4000）。
    // 直接按已知偏移读会让代码依赖 SID 内存布局，所以用 GetSidSubAuthority 读。
    use windows_sys::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount};
    let cnt_ptr = unsafe { GetSidSubAuthorityCount(label.Label.Sid) };
    if cnt_ptr.is_null() {
        return "未知";
    }
    let cnt = unsafe { *cnt_ptr } as u32;
    let rid_ptr = unsafe { GetSidSubAuthority(label.Label.Sid, cnt - 1) };
    if rid_ptr.is_null() {
        return "未知";
    }
    let rid = unsafe { *rid_ptr };
    match rid {
        0x1000 => "Low",
        0x2000 => "Medium",
        0x3000 => "High",
        0x4000 => "System",
        _ => "未知",
    }
}

#[cfg(not(windows))]
fn process_integrity_label() -> &'static str {
    "未知"
}

#[cfg(test)]
mod tests {
    /// T14g（用户要求）：「检查更新」从托盘菜单**移进设置页**——托盘只保留基础动作，
    /// 更新这种带过程反馈的操作放在能看到实时下载进度的设置窗里。
    ///
    /// 这条锁同时防两件事：托盘菜单里重新冒出「检查更新」，以及设置页那条通路被误删。
    #[test]
    fn tray_menu_has_no_check_update_entry() {
        let src = include_str!("tray.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert!(
            !code.contains("\"check-update\"") && !code.contains("\"检查更新\""),
            "托盘菜单不得再有「检查更新」项（已移进设置页；文档注释里说明原因不算）"
        );
        assert!(
            code.contains("&show, &reload, &settings, &sep, &quit"),
            "托盘菜单只保留四个动作项：显示窗口 / 重新加载 / 系统设置 / 退出"
        );
        // 设置页那条通路必须存在（否则「移进设置页」就成了单纯删除）
        let settings_rs = include_str!("commands.rs");
        assert!(
            settings_rs.contains("pub fn start_update_check")
                && settings_rs.contains("pub fn get_update_state"),
            "设置页的更新命令（start_update_check / get_update_state）必须存在"
        );
    }

    /// 用户要求：单击托盘图标显示主窗口（左键释放；不是右键菜单）。
    #[test]
    fn tray_left_click_shows_main_window() {
        let src = include_str!("tray.rs");
        let code_end = src.find("#[cfg(test)]").expect("测试模块存在");
        let code = &src[..code_end];
        assert!(code.contains("on_tray_icon_event"), "必须挂托盘图标事件");
        assert!(code.contains("TrayIconEvent::Click"), "必须识别单击事件");
        assert!(
            code.contains("button: MouseButton::Left")
                && code.contains("button_state: MouseButtonState::Up"),
            "只认左键释放（WM_LBUTTONUP），右键留给菜单"
        );
        assert!(
            code.contains("show_main(tray.app_handle())"),
            "单击必须显示/前置主窗口"
        );
        assert!(
            code.contains("show_menu_on_left_click(false)"),
            "右键菜单语义不变"
        );
    }
}
