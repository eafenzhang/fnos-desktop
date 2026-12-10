/// Task 7/8 必需：`allow-<cmd>` / `deny-<cmd>` 权限**不是**自动发现的。
///
/// `tauri_build::build()` 用的是 `AppManifest::default()`（`commands: &[]`），
/// `tauri-build-2.7.0/src/acl.rs:278` 里 `if manifest.commands.is_empty() { Vec::new() }`
/// 直接跳过 `autogenerate_command_permissions`，于是 `capabilities/default.json` 一旦引用
/// `allow-get-config` 之类就会在构建脚本阶段报
/// `Permission allow-get-config not found, expected one of core:default, ...`。
/// 因此必须在这里逐一列出 IPC 命令（与 `main.rs` 的 `invoke_handler` 逐字一致）。
/// 漏一个的表现是**构建失败**（不是运行期 ACL 拒绝）——`open_url` 就是踩过这个坑之后
/// 加进来的第 6 条，Task 11 的状态条数据源 `get_page_state` 是第 7 条，
/// Task 13a 的页面上报读取口 `get_page_report` 是第 8 条，Task 13b 的登录壁纸导入
/// `import_wallpaper` 是第 9 条（**唯一会写文件的命令**；只授设置窗、并进 remote-deny）。
/// Task 14b 再加三条（设置窗托管上游 popup UI 所需）：`get_local_store` / `set_local_store`
/// （设置窗本地状态，`local-store.json`，只存字符串且有大小上限）与 `request_app_items`
/// （**无参数**，请主窗口页面重新汇报一次启动台应用项；只授设置窗、并进 remote-deny）。
fn main() {
    // ── `ui/` 改动的重编译保证（P2）─────────────────────────────────────────────
    //
    // `main.rs` 用的是 `tauri::generate_context!()`：它在**宏展开期**读 `frontendDist`
    // （`../ui/settings`）并把资产嵌进二进制，而宏展开发生在编译本 crate 的时候。
    // 问题在于 `tauri-codegen` 的资产嵌入路径**不为自己发 `rerun-if-changed`**
    // （`tauri-codegen-2.7.0` 里搜不到针对 dist 目录的那条；`tauri-build` 只有在用
    // `Attributes::codegen(...)` / `tauri_build_context!` 那条路时才发，见
    // `tauri-build-2.7.0/src/codegen/context.rs:96`——本仓没用那条路）。
    // 于是「只改 `ui/` 里的设置窗」时 cargo 认为 crate 没变、不重编，装出来的还是旧 UI。
    //
    // 对策（README 第 75 行原来让人手动改 `main.rs` 时间戳，靠自觉）：
    // build script 只要重跑，cargo 就会**重编本 crate**，宏再展开一次 → 资产是新的。
    // 所以这里替 `ui/settings` 整棵树发一条 `rerun-if-changed`，把「记得手动 touch」
    // 变成机制保证。目录形式的 rerun-if-changed 由 cargo 递归跟踪。
    let ui_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui/settings");
    if ui_dir.exists() {
        println!("cargo:rerun-if-changed={}", ui_dir.display());
    }

    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "get_config",
            "set_config",
            "reload_main",
            "open_config_dir",
            // 设置 → 高级「查看运行日志」：只打开配置目录里的 app.log（不接收路径）。
            "open_log",
            "restart_app",
            "test_connection",
            "export_diagnostics",
            // 关于页「查看」合规件（只认 license / notice，不接收路径）。
            "open_compliance",
            "open_url",
            "reset_config",
            "get_page_state",
            "get_page_report",
            "import_wallpaper",
            "get_local_store",
            "set_local_store",
            "request_app_items",
            // T14g：检查更新移进设置页 + 实时下载进度（只授设置窗）。
            "get_update_state",
            "start_update_check",
            "install_update",
            // T14d：标签页栏（titlebar Webview 专用，见 capabilities/titlebar.json）
            "tab_new",
            "tab_switch",
            "tab_close",
            "tab_reopen",
            "tab_reload",
            "tab_close_others",
            "tab_suspend",
            // 标签右键菜单（原生菜单；titlebar 只传标签与坐标）。
            "open_tab_menu",
            // 标签栏「有新版本」徽标 → 打开设置窗（只授 titlebar）。
            "open_settings_window",
            "remember_current_origin",
            // 全屏按钮 / Esc 退出全屏；同样只授 titlebar。
            "set_fullscreen",
        ]),
    ))
    .expect("failed to run tauri-build");
}
