// R9：release 不带多余的控制台窗口；debug 保留控制台以便看日志
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod base64;
mod commands;
mod config;
mod hotkey;
mod injector;
// P0-1：release 下没有控制台（R9），所有 `[fnos]` 日志经 `logfile::flog!` 同时落盘到
// `config_dir()/app.log`。此前安装版的所有日志都掉进无底洞，白屏/加载失败/更新失败
// 这些现场没有任何可回传的文本。
mod logfile;
mod paths;
mod report;
/// `--selftest`：不开窗口的可自检用例（载荷装配 / 注入闸门 / 配置往返 / 上限判据）。
/// 在 tauri 初始化**之前**跑完退出，因此不需要 WebView2、也不会碰用户的配置与窗口。
mod selftest;
mod tray;
/// 启动失败的**用户可见**提示（原生 MessageBox）：release 无控制台，闪退要有话说。
mod ui_error;
mod updater;

// `Manager` 提供 `get_window`（单实例回调）与 `app_handle`（关闭回调）；
// 建窗用的 `WindowBuilder` / `WebviewBuilder` 已集中到 `commands::build_main_window`
//（首启/重建共用；T14d 起主窗口 = 无边框 Window + 标签页栏/标签页多 Webview）。
use tauri::Manager;

/// 主窗口 label（spec §7）：main.rs / tray.rs / commands.rs 共用，避免字面量散落。
pub const MAIN_WINDOW: &str = "main";

fn main() {
    // 启动耗时埋点的起点：必须是**第一件事**（后面读配置、装 WebView2 参数都在计时内）。
    // 与 `commands::record_startup_timing` 配对，格式见 docs/analysis/2026-12-09-启动耗时埋点.md。
    let process_start = std::time::Instant::now();
    commands::mark_process_start(process_start);

    // 登录自启（`autostart.rs` 写的 Run 值）带 `--minimized`；用户也可在设置里选
    // 「启动时最小化」。窗口照常建、页面照常加载，但不显示——托盘是唯一入口。
    let launch_args: Vec<String> = std::env::args().collect();

    // ── 诊断入口：`--selftest [list|<case>|all]`。
    //
    // 必须在 `tauri::Builder` 之前：这些用例是纯判据（载荷装配 / 闸门 / 配置往返），
    // 不需要 WebView2，也就不该让「注入是否生效」的结论被「WebView2 起不来」挡住——
    // 那正是 `--tray-only` 存在的理由，这里同理。第二实例插件也不会介入（还没建 app）。
    //
    // release 没有控制台（R9），结论同时经 `flog!` 落盘到 `config_dir()/app.log`。
    if selftest::requested(&launch_args) {
        let name = selftest::requested_name(&launch_args);
        // 真机（GUI）用例要建 webview，不能在 tauri 初始化之前跑——留给 setup 里的
        // `run_gui` 分支（它自己也负责在结论出来之后退出）。
        let is_gui = name
            .as_deref()
            .and_then(selftest::fixture_whitelisted)
            .is_some();
        if !is_gui {
            std::process::exit(selftest::run(name.as_deref()));
        }
    }

    // 证书 / 页面代理必须作为**进程级** WebView2 参数，在任何 Webview 创建之前设置：
    // 逐 Webview 传会让 WebView2 环境选项不一致而启动失败（实测 HRESULT 0x8007139F）。
    // 这里先轻量读一次配置；setup 里仍走正常的 load_config（报告/只读保护不变）。
    let startup_cfg = config::Config::load_with_report(&config::Config::config_path()).0;
    commands::install_webview_browser_args(&startup_cfg);

    // 登录自启（--minimized）或用户设置「启动时最小化」：窗口照常建、页面照常加载，
    // 但不显示——托盘是唯一入口。
    let start_minimized =
        autostart::wants_minimized(launch_args.iter()) || startup_cfg.shell.start_minimized;

    let result = tauri::Builder::default()
        // 标签右键菜单：原生菜单的选中回调（id 由 commands::open_tab_menu 生成）。
        .on_menu_event(|app, event| {
            commands::on_tab_menu_event(app, event.id().as_ref());
        })
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            // 已经有一个实例在跑时，第二个实例只负责把主窗口叫到前台。
            // 例外：第二个实例是「登录自启」拉起的（带 --minimized）——这时用户并没有
            // 主动要看窗口，不该把已经收在托盘里的主窗口弹出来。
            if autostart::wants_minimized(argv.iter()) {
                return;
            }
            if let Some(w) = app.get_window(MAIN_WINDOW) {
                let _ = w.show();
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .setup(move |app| {
            // 启动现场第一行：版本 + 启动形态（排障时先确认「装的是哪一版」）。
            logfile::flog!(
                "[fnos] fnOS Desktop v{} 启动（pid {}，{}）",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                if start_minimized {
                    "登录自启/最小化"
                } else {
                    "正常启动"
                }
            );
            // ── 诊断入口：`--tray-only` 只装托盘、不建 WebView2，然后立即自检并退出。
            //
            // 为什么需要它（2026-12-10）：排查「托盘图标不出现」时，WebView2 常常先失败
            // （`0x80070005`），于是托盘的结论被前面的错误挡住——无法判定「托盘到底能不能用」。
            // 这个开关把托盘单独拎出来测，结果写 app.log，退出码 0=托盘可用 / 4=不可用。
            // 它不改变任何正常启动路径的行为（只有显式传参才走）。
            // ── 真机自检：`--selftest inject-live` / `--selftest third-party-no-inject`。
            //
            // 到这里 app 已经建好（所以能建 webview），但**不建主窗口、不装托盘**：
            // 只用一段隐藏 webview 跑注入闸门的 E2E，结论写日志后由自检线程退出进程。
            // 因此它也不会去碰用户的标签会话、托盘状态或 config.json。
            if let Some(case) = selftest::requested_name(&launch_args) {
                if selftest::fixture_whitelisted(&case).is_some() {
                    let code = selftest::run_gui(app.handle(), &case);
                    if code != 0 {
                        std::process::exit(code);
                    }
                    return Ok(()); // 让出 setup：等自检线程读到结论并退出
                }
            }

            if std::env::args().any(|a| a == "--tray-only") {
                let code = match tray::install(app.handle()) {
                    Ok(()) => {
                        let ok = commands::tray_available(app.handle());
                        logfile::flog!(
                            "[fnos] --tray-only：完整性={}，托盘{}",
                            tray::integrity_label_for_log(),
                            if ok { "可用" } else { "不可用" }
                        );
                        if ok {
                            0
                        } else {
                            4
                        }
                    }
                    Err(e) => {
                        logfile::flog!("[fnos] --tray-only：托盘创建失败 {e}");
                        4
                    }
                };
                std::process::exit(code);
            }
            // 上次全屏中被强杀时任务栏可能仍被藏着：按 marker 恢复，避免没有任务栏。
            commands::restore_taskbar_on_startup();
            // 上次下载更新被中断留下的 `.part` 临时文件：启动时清掉（避免无界增长）。
            updater::cleanup_partial_downloads();
            // Task 11：`load_config` 的第二个返回值是加载报告（是否从 .bak 回退、是否
            // 读取失败），必须经 `save_and_install_state` 带进 AppState——读配置时状态
            // 还没被 manage，且「读失败」要阻止默认值覆盖磁盘。
            let (cfg, load_report) = commands::load_config(app.handle());
            // 配置没有可靠读到时（读失败 / 新 schema / 损坏回退），不要按内存里的默认值
            // 去改注册表——那会把用户真实的「开机自启」设置在不知情的情况下关掉。
            let skip_autostart_sync = load_report.read_failed || load_report.recovered_from_backup;
            let is_new_install = load_report.is_new;
            commands::save_and_install_state(app.handle(), &cfg, load_report);
            if !skip_autostart_sync {
                // 修复路径：安装目录变化（重装到新位置）时，把 Run 值改成当前 exe。
                autostart::sync_at_startup(cfg.shell.auto_start);
            }

            // Finding 1：这里不再有 `cfg.shell.home_url.parse().expect("home url")`——
            // 地址经 `resolve_main_url` 逐级校验回落（覆盖 → nasUrl → homeUrl → 默认常量），
            // 手改出来的非法 homeUrl 再也不会变成启动即 panic（release 下 R9 隐藏控制台，
            // panic 的表现就是「双击无反应」）。
            let url = commands::resolve_main_url(&cfg, None);
            // 建窗细节（几何、注入载荷、标题跟随页面、加载日志）与重建路径共用一份定义。
            // 登录自启时 `start_visible=false`：页面照常加载，托盘常驻，不弹窗。
            //
            // 建窗失败**不再用 `?` 直接抛给 tauri**：`Failed to setup app: 拒绝访问 (os error 5)`
            // 在 release 下就是「双击没反应」。这里改成「写日志 → 弹原生提示 → 以退出码 3 退出」，
            // 用户至少知道发生了什么、该怎么做（`ui_error::classify_startup_error` 是纯函数，有单测）。
            if let Err(e) = commands::build_main_window(app.handle(), url, &cfg, !start_minimized) {
                let failure = ui_error::classify_startup_error(
                    "创建主窗口（WebView2 初始化）",
                    &e.to_string(),
                );
                logfile::flog!("{}", failure.log_line);
                ui_error::show_failure(&failure);
                // 不吞错：日志里有明确一行 + 退出码 3 与 panic(101)/正常(0) 区分开。
                std::process::exit(failure.exit_code);
            }

            // 托盘：唯一常驻入口（关窗后靠它回来）。失败必须**写日志**再继续——
            // 此前是裸 `?`，release 下失败只会表现为「托盘没了、程序还在跑」，日志里
            // 一个字都没有，用户只能看到「没有托盘图标」却拿不到任何线索。
            match tray::install(app.handle()) {
                Ok(()) => logfile::flog!("[fnos] 托盘图标已创建"),
                Err(e) => logfile::flog!(
                    "[fnos] 托盘创建失败：{e}（关窗后将无法从托盘恢复，请勿开启「关闭到托盘」）"
                ),
            }
            // 后台标签自动休眠（配置 > 0 才起线程；0 = 关时进程里没有常驻计时器）。
            if cfg.shell.auto_suspend_minutes > 0 {
                commands::spawn_auto_suspend_worker(app.handle().clone());
            }
            // 全局快捷键（启动级设置；注册失败只落日志）。
            if cfg.shell.global_hotkey_enabled {
                hotkey::install(app.handle().clone());
            }
            // 上次会话下载并校验好、但还没安装的更新包：恢复为 ready（重启后仍可安装）。
            // 放在托盘安装之后：阶段变化会把「新版本已下载」写进托盘 tooltip。
            updater::restore_ready_state(app.handle());
            // 启动时自动检查更新（用户显式开启；发现新版本会自动下载，完成后托盘 tooltip
            // 与标题栏徽标提示可安装）。
            if cfg.shell.auto_check_updates {
                let app_for_update = app.handle().clone();
                tauri::async_runtime::spawn_blocking(move || updater::run_check(app_for_update));
            }
            // 全新安装：自动打开设置窗，页面里的欢迎层引导填写 NAS 地址 / 选择 FN Connect。
            // 登录自启（--minimized）时不要弹窗——用户的预期是「后台静默运行」。
            if is_new_install && !start_minimized {
                commands::open_settings(app.handle());
            }
            // 恢复上次会话（仅正常启动；登录自启的后台启动不恢复，避免拉起一堆重页面）。
            if !start_minimized {
                commands::restore_tab_session(app.handle());
            }
            // T14a：托盘菜单只剩 4 个无状态动作项（显示窗口 / 重新加载 / 系统设置 / 退出），
            // 没有勾选态也没有置灰态，原先「把配置推给菜单」的 `sync_menus` 通路随之删除
            // ——不再存在「菜单状态与 config.json 不一致」这一类缺陷。
            //
            // 仅调试构建：`FNOS_OPEN_SETTINGS=1` 时启动即打开设置窗，便于用 WebView2 CDP
            // 对设置页做自动化验证（发布版没有这段——`debug_assertions` 在 release 下为假）。
            #[cfg(debug_assertions)]
            if std::env::var("FNOS_OPEN_SETTINGS").as_deref() == Ok("1") {
                commands::open_settings(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW {
                return;
            }
            let app = window.app_handle();
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    // 重建流程必须能真的关掉旧窗口，否则同 label 的新窗口建不出来
                    if commands::is_recreating(app) {
                        commands::save_window_geom(app);
                        return; // 不 prevent_close → 窗口被销毁，`Destroyed` 里再建新的
                    }
                    commands::save_window_geom(app);
                    // 用户主动关窗（含收进托盘）时保存标签会话；重建路径不保存
                    // （那一轮的标签已经复位成 main，写进去会把真实会话覆盖掉）。
                    commands::save_tab_session(app);
                    // gap (c)：`shell.closeToTray`（默认 true = D5 的关窗隐藏）。
                    // false 时不拦这次关闭 → 主窗口真的关闭；它是最后一个窗口时
                    // tauri 发出 `ExitRequested` 并结束进程。
                    if commands::close_to_tray(app) {
                        // 收进托盘前退出全屏：否则任务栏被藏起来、窗口又不可见，用户只能
                        // 靠托盘「显示窗口」找回一个仍然全屏的窗口。
                        commands::leave_fullscreen(app);
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                // gap (a)：tauri 的 label 注册表在 `Destroyed` 才释放，新窗口必须在这里建
                tauri::WindowEvent::Destroyed => {
                    commands::stop_fullscreen_watcher();
                    commands::restore_taskbar();
                    commands::on_main_destroyed(app)
                }
                // T14d：子 Webview 不会随窗口自动重排——最大化 / 还原 / 拖边缘都要重摆。
                // 全屏状态被外部改回普通态（toggle_maximize / Win+Up）时也要把标题栏、
                // Dock、Windows 任务栏拉回来。
                tauri::WindowEvent::Resized(size) => {
                    commands::reconcile_fullscreen(window);
                    commands::relayout_main_window(window, *size)
                }
                // 跨不同缩放比的显示器拖动（100% ⇄ 150%）：tao 发的是 ScaleFactorChanged，
                // **不保证**再补一条 Resized。子 Webview 的 bounds 是按**物理**像素算的，
                // 只处理 Resized 会让 32px 标题栏在换屏后残留旧缩放的条高（表现为标题栏
                // 与内容之间一道缝或盖住内容 1~2px）。这里复用同一个 relayout。
                tauri::WindowEvent::ScaleFactorChanged { new_inner_size, .. } => {
                    commands::relayout_main_window(window, *new_inner_size)
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::set_config,
            commands::reload_main,
            commands::open_config_dir,
            // 关于页「查看」合规件：只认 license / notice，路径由宿主解析（不接收路径）。
            commands::open_compliance,
            // 关于页外链：走系统默认浏览器（capability 只授权 settings 窗，见
            // capabilities/default.json；build.rs 的 AppManifest::commands 也必须同步）
            commands::open_url,
            commands::reset_config,
            // Task 11 的状态条数据源（R2：设置窗**查询**，不做页面→宿主上报）。
            // 同样只授予 settings 窗——主窗口（含内置错误页）拿不到任何命令。
            commands::get_page_state,
            // Task 13a：页面上报的读取口。上报本身走 `document.title`（不经 IPC、不需要任何
            // capability，见 src/report.rs），页面**没有任何**命令可调用；这个读命令只授设置窗。
            commands::get_page_report,
            // Task 13b：登录壁纸导入。设置窗自己写不了文件（只有这个命令有文件写入），
            // 同样只授设置窗，并且在 remote-deny.json 里显式 deny（见 build.rs 的注释）。
            commands::import_wallpaper,
            // Task 14b：设置窗托管上游 popup UI 所需的三条。
            // - get_local_store / set_local_store：上游 `chrome.storage.local` 里那些
            //   **本壳配置模型没有对应字段**的扩展本地状态（目前：首次引导 `onboardingDone`），落在
            //   配置目录的 local-store.json；只存字符串、有键名/单值/总量上限、不做路径解析。
            // - request_app_items：**无参数**地请主窗口页面重新汇报一次启动台应用项
            //   （上游 popup 的逐项 UI 会主动要列表，而本壳只有页面侧能发起那次请求）。
            // 三条都只授设置窗，且都在 remote-deny.json 里显式 deny。
            commands::get_local_store,
            commands::set_local_store,
            commands::request_app_items,
            // T14g（用户要求：检查更新移进设置页 + 实时下载进度）：三条只授设置窗。
            // - get_update_state：轮询读状态（只读，无副作用）；
            // - start_update_check：开一轮检查/下载（重入闸门 + spawn_blocking）；
            // - install_update：安装状态里已下载好的包（路径由宿主写入并二次校验）。
            commands::get_update_state,
            commands::start_update_check,
            commands::install_update,
            // T14d：标签页栏（titlebar Webview）专用的三个命令。
            commands::tab_new,
            commands::tab_switch,
            commands::tab_close,
            commands::tab_reopen,
            commands::tab_reload,
            commands::tab_close_others,
            commands::tab_suspend,
            // 标签右键菜单（原生）：titlebar 只传「右键了哪个标签 + 坐标」。
            commands::open_tab_menu,
            // 标签栏「有新版本」徽标 → 打开设置窗（只授 titlebar）。
            commands::open_settings_window,
            commands::remember_current_origin,
            // 全屏按钮（titlebar）与 Esc 退出全屏共用；只授 titlebar。
            commands::set_fullscreen,
            // 设置 → 高级：打开运行日志（路径由宿主解析，不接收任何参数）。
            commands::open_log,
            // 设置 → 高级：立即重启（证书 / 页面代理等启动级设置生效）。
            commands::restart_app,
            // 设置 → 通用 / 首次引导：测试 NAS 地址连通性（DNS/TCP/TLS/HTTP）。
            commands::test_connection,
            // 设置 → 高级：导出一份可回传的诊断文本。
            commands::export_diagnostics,
        ])
        .run(tauri::generate_context!());
    // 进程正常结束（托盘退出 / 最后一个窗口关闭）时兜底还原任务栏；幂等，没藏过就什么都不做。
    commands::restore_taskbar();
    // release 下没有控制台：setup/run 失败时 panic 是「双击无反应」。先落一行日志，
    // 再用原生 MessageBox 把原因摆到用户面前（这是唯一还能用的反馈通道）。
    if let Err(e) = result {
        let log_path = paths::config_dir().join(logfile::LOG_FILE_NAME);
        logfile::flog!("[fnos] 启动失败：{e}");
        show_startup_error(&format!(
            "fnOS 启动失败：{e}\n\n日志：{}",
            log_path.display()
        ));
    }
}

/// 启动失败的原生提示（release 无控制台，panic 文本不可见）。
#[cfg(windows)]
fn show_startup_error(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let title: Vec<u16> = "fnOS 启动失败"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(windows))]
fn show_startup_error(text: &str) {
    eprintln!("{text}");
}
