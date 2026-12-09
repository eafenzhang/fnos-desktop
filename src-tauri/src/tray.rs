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

    TrayIconBuilder::with_id(TRAY_ID)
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
    Ok(())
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
            settings_rs.contains("pub fn start_update_check") && settings_rs.contains("pub fn get_update_state"),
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
        assert!(code.contains("show_menu_on_left_click(false)"), "右键菜单语义不变");
    }
}
