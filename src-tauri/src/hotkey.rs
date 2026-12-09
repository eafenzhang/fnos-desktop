//! 全局快捷键：`Ctrl+Alt+N` 呼出/前置主窗口。
//!
//! 托盘应用常见诉求：主窗口收在托盘或其它窗口后面时，不用找托盘图标。这里用
//! `RegisterHotKey(NULL, …)` 注册到当前线程，再跑一个最小 Win32 消息循环接收
//! `WM_HOTKEY`；触发时通过 `run_on_main_thread` 调 [`crate::tray::show_main`]。
//!
//! 注册是启动级设置（`shell.globalHotkeyEnabled`）：修改后需要重启；被其它程序占用时
//! 只在日志里说明，不影响应用启动。

use crate::logfile::flog;
use tauri::{AppHandle, Runtime};

/// 热键 id（任意非 0；同时只有一个）。
const HOTKEY_ID: i32 = 0x464E; // 'FN'

#[cfg(windows)]
pub fn install<R: Runtime>(app: AppHandle<R>) {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    let spawned = std::thread::Builder::new()
        .name("fnos-global-hotkey".into())
        .spawn(move || unsafe {
            let modifiers = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
            let registered = RegisterHotKey(
                std::ptr::null_mut::<std::ffi::c_void>() as HWND,
                HOTKEY_ID,
                modifiers,
                'N' as u32,
            );
            if registered == 0 {
                flog!("[fnos] 全局快捷键 Ctrl+Alt+N 注册失败（可能被其它程序占用）");
                return;
            }
            flog!("[fnos] 全局快捷键已注册：Ctrl+Alt+N");
            let mut msg: MSG = std::mem::zeroed();
            loop {
                let result = GetMessageW(
                    &mut msg,
                    std::ptr::null_mut::<std::ffi::c_void>() as HWND,
                    0,
                    0,
                );
                if result <= 0 {
                    break;
                }
                if msg.message == WM_HOTKEY && msg.wParam == HOTKEY_ID as usize {
                    let app_for_show = app.clone();
                    let _ = app
                        .run_on_main_thread(move || crate::tray::show_main(&app_for_show));
                }
            }
        });
    if let Err(e) = spawned {
        flog!("[fnos] 全局快捷键线程启动失败：{e}");
    }
}

#[cfg(not(windows))]
pub fn install<R: Runtime>(_app: AppHandle<R>) {}
