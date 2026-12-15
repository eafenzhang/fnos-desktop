# fnOS Desktop（fnOS 桌面壳）

把 [飞牛 fnOS](https://www.fnnas.com/) NAS 的 WebUI 装进一个 Windows 桌面窗口：常驻托盘、
登录保活、Dock 自动隐藏、应用窗口居中，并向页面注入
[fnOS_UI_Mods](https://github.com/aurysian-yan/fnOS_UI_Mods) 的界面美化
（上游资源**原样 vendored、未作修改**）。

> **非官方**：本项目是第三方桌面壳，**不是飞牛（fnOS）官方产品**，与飞牛官方无任何关联，
> 也未获其授权或认可。随附的界面修改资源遵循上游 **FnOS UI Mods Non-Commercial License 1.0**，
> **仅供非商业个人使用**，禁止任何商业用途。

## 功能

- **桌面窗口**：把 fnOS WebUI（默认 `https://fnos.net/`，可配置为自己的 NAS 地址）装进
  独立窗口；只有命中 fnOS WebUI 的页面才注入，其余站点原样浏览。完整载荷还带**运行时
  origin 闸门**：同一个 Webview 里导航到第三方站点后，`__FNOS_SHELL__`、mods、dock、
  keepalive 立即停止执行。放行两类文档——**配置里出现过的 origin**（`homeUrl` / `nasUrl` /
  `mods.enabledOrigins`）与**飞牛域名族的子域**（`*.fnos.net` / `*.fnnas.cn` / `*.5ddd.com` /
  `*.fynas.net`，与上游签名判定同一份清单）：FN Connect 的设备域名由服务端分配、进不了配置
  文件，所以全新安装（`nasUrl` 为空、`homeUrl` 停在官网门户）也必须能在自己的桌面上注入。
  `FNOSREPORT:` / `FNOSPROBE:` / `FNOSCHUNK:` 控制标题接受同一份判据。
- **自签证书 NAS**：局域网 NAS 常用 `https://192.168.x.x:5666` + 自签证书，WebView2 默认
  会拒绝加载。设置 → 通用「忽略 HTTPS 证书错误」开启后，启动时以进程级
  `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--ignore-certificate-errors` 创建 Webview2 环境
  （逐 Webview 传参数会让环境选项不一致、启动失败；实测 HRESULT 0x8007139F）；
  **重启程序后生效**。
  **开启后所有页面都不再校验证书**，只应在可信网络使用。
- **托盘常驻 + 开机自启**：左键单击显示/前置主窗口；右键菜单只保留基础动作——显示窗口 /
  重新加载 / 系统设置 / 退出；关闭窗口默认收到托盘（`closeToTray` 可关）。
  设置 → 通用里的「开机自动启动」会写当前用户 Run 键（带 `--minimized`）：登录 Windows 后
  在托盘后台运行、不弹主窗口；卸载时由 NSIS 钩子删除该值，不留指向已删除文件的启动项。
  另可选「启动时最小化到托盘」「窗口置顶」「全局快捷键 Ctrl+Alt+N 呼出主窗口」。
- **检查更新 + 自动升级（在设置页里）**：设置 → 更新 一键检查 GitHub Releases，有新版本
  时**自动下载**并在页面上**实时显示进度**（百分比 / 已下载与总大小 / 速度），下载完成
  后点「立即安装并重启」静默安装（NSIS `/S` + `/R`）。下载到配置目录 `updates\`，同名
  复用前先校验、`.part` 原子落盘 + 进程内唯一名、体积健全性校验、**sha256 与 release 的
  `assets[].digest` 比对**；下载地址的 host 与路径被钉死在本仓库的发布资产下，本地环回 /
  内网地址一律拒绝；重复点击有重入闸门，不会并发下载。
  支持 `http://` 网络代理（检查与下载都走它）与下载加速镜像；**已下载并校验的安装包
  会持久化**（`updates\state.json`，重启后仍可安装）；可开启启动时自动检查更新，
  发现新版本后托盘 tooltip 与标题栏「新版本」徽标会提示。
- **多标签页 + 自带标题栏**：主窗口是无边框窗口，顶部一条自绘栏（品牌图标 + 标签 + ─ □ ×）；
  fnOS 里 `window.open` 出来的外部应用开成标签页而不是独立窗口，同一页面被反复
  `window.open` 时**复用切换、不重复开**（FN Connect 中继流程靠这条止血）。
  标签条支持 `Ctrl+T` / `Ctrl+W` / `Ctrl+Shift+T` / `Ctrl+Tab` / `Ctrl+Shift+Tab`，
  中键关闭、右键**原生菜单**（重载 / 复制地址 / 关闭其他 / 恢复关闭的标签 / **休眠标签**；
  菜单由宿主绘制，不受 32px 标题栏 Webview 的裁剪），可开启启动时恢复上次会话
  （最多 10 个标签，含激活标签与关闭历史），带 `role=tab` / `aria-selected`、键盘焦点与
  横向滚动，标签多时当前页自动滚入视野。标签会显示**加载转圈 / 已休眠月亮**状态，
  达到 24 个上限时「+」禁用并给出提示；休眠使用 WebView2 `TrySuspend` 释放后台标签内存，
  切回时自动恢复。同一页面的复用键会忽略 query / fragment 与末尾斜杠，避免重定向后重复开标签。
- **登录 / 授权弹窗**：OAuth、SSO 与 `about:blank` 弹窗走原生 WebView2 弹窗，保留
  `window.opener`、`window.open` 返回值与 `window.close()`；只有落在闸门放行集合里的文档
  才注入完整载荷（判据与主窗口同一份），GitHub / Google / DeepSeek 等第三方登录页不执行
  任何壳代码。直接 `window.open('/signin')` 的弹窗首个文档还有页面加载后的补注入兜底。
- **全屏**：标题栏最小化左侧的全屏按钮；全屏时隐藏 fnOS Dock 与 **主屏 + 副屏** Windows
  任务栏，标题栏也隐藏，鼠标移到顶部时悬浮显示；`Esc` 或按钮退出。任务栏隐藏期间写
  `taskbar-hidden.flag`，进程被强杀后下次启动会自动恢复，不会把桌面留在「无任务栏」状态。
- **本地日志**：所有 `[fnos]` 日志同时写 `%APPDATA%\com.fnos.desktop\app.log`
  （4 MiB 轮转；`FNOS_LOG=0` 关）——release 版没有控制台，这是唯一可回传的现场。
  设置 → 高级「查看日志」可直接用记事本打开它；上报/分片日志每 2 秒最多一行并带
  「期间抑制 N 条」，页面刷标题不会把真正的排障证据冲掉。
- **后台标签自动休眠**（默认关）：非当前标签闲置超过设定分钟数就 `TrySuspend`，切回时自动
  唤醒；`main`（桌面本体）与标题栏永不自动休眠。判据只看「切标签的时刻」——后台标签的
  标题会因未读计数/播放进度频繁变化，拿它算闲置永远算不出来。也保留手动入口（标签右键
  「休眠标签」）。设置位置：通用 →「后台标签自动休眠」。
  注意：`TrySuspend` 是**协作式** API，进程不销毁、内存只小幅回落（实测 Working Set −4%、
  Private −9.9%），它的价值是让后台标签停止跑定时器/动画，不是「省一半内存」。
- **多账号隔离（同 host 多账号）**：地址簿每条可以开「独立登录」，给那个地址一个专属
  WebView2 用户数据目录（`%APPDATA%\com.fnos.desktop\profiles\<name>`），于是同一台 NAS
  的不同账号各有一套 cookie，切换地址簿条目 = 切换账号。目录名由程序生成
  （`[A-Za-z0-9_-]`，`normalize` 与 `sanitize` 双重过滤，防路径穿越），不接受用户输入。
  实测给单个 Webview 传 `data_directory` **不会**触发 `0x8007139F`（那只在环境**选项**
  不一致时发生）。
- **Dock 自动隐藏**（`inject/dock.js`，默认关，设置里开）：平时滑出屏幕、指针顶到边缘
  热区才唤出；并把 Dock 让出的那条宽度还给桌面（样式层声明式回收，无闪烁）。全屏应用
  不再为 Dock 让位。
- **桌面内应用窗口居中**（`inject/windowpos.js`）：fnOS 自己打开的应用窗口默认落在
  桌面正中；窗口自身的最大化 ↔ 还原往返、**外壳程序窗口**在 Windows 上最大化 / 还原，
  窗口都保持居中（按「中心偏移比例」跟随，拖到一边的窗口保持相对位置）；用户拖动
  / 缩放不被干预。fnOS 窗口管理器的整体重排会被当场纠正（微任务内完成，画不出中间帧）。
- **登录保活**（`inject/keepalive.js`）：fnOS 登录态是会话级 cookie，桌面闲置久了会失效；
  本壳按 `keepAliveMinutes`（默认 10 分钟，0 = 关）在同源上请求一次令牌接口续期。
  路径写死 + 同源校验，无用户可控 URL。
- **软件渲染自动降级**（`inject/perf.js`）：启动时探测 WebView2 的渲染后端，只有确认是
  **软件光栅**（Microsoft Basic Render Driver / SwiftShader / llvmpipe，常见于虚拟机、
  远程桌面、被驱动黑名单挡掉的旧显卡）时，才把上游最贵的合成效果降下来：应用窗口的
  32px 背景模糊、强制分层（`will-change`）、打开/关闭动画里的 `filter: blur()`、模态遮罩
  的背景模糊。实测（1200×788 内容区拖 1100×640 的应用窗口）：软件光栅下 **3.8 fps →
  15.1 fps（约 4 倍）**；有 GPU 加速的机器上这套降级**一个字节都不改**（同一改动在
  Quadro 2000 上 59.4 vs 58 fps，本来就贴着 vsync）。拿不到 WebGL 渲染器名（被策略禁用）
  时不降级——宁可保留效果，也不误判。
- **首次启动引导**：全新安装（`config.json` 不存在）首次启动会自动打开设置窗并显示欢迎层：
  可直接填写 NAS 地址（保存后切到该地址），或选择 FN Connect 门户稍后再配。引导完成后写
  `local-store.json` 的 `onboardingDone`，不会反复弹出。
- **设置页（本壳自己的深色界面）**：左侧分页导航（通用 / 外观 / 桌面 / 更新 / 高级 / 关于）
  + 右侧设置卡片，控件改完**默认即时生效**（显示的值 = 生效的值）；例外共 6 处：
  忽略证书错误 / 页面代理 / 全局快捷键需**重启**，注入总开关 / 完美图标会**重建主窗口**
  （控件旁有行内说明，见 `ui/settings/settings.html`）。上游扩展的设置项**全部移植**
  到了这里（T14g 修复轮 3：上游设置窗口退役）：
  - 通用：关闭到托盘、开机自动启动、启动时最小化、全局快捷键、窗口置顶、启动时恢复标签页、
    注入总开关、登录保活、桌面地址（含测试连接）、NAS 地址簿、忽略 HTTPS 证书错误、
    自动识别 fnOS 页面、为当前站点注入；
  - 外观：主题色、标题栏样式、启动台样式、窗口动画模糊、基础预设、字体覆盖（字体名 / 字体 URL /
    等宽字体 / 字重 / OpenType 特性）；
  - 桌面：Dock 自动隐藏、桌面图标布局与布局模式、每列图标数、完美图标（含**逐项**：从页面读取
    启动台应用列表后逐个选「统一形状 / 仅遮罩 / 重绘图标」）；
  - 高级：页面代理、自定义 CSS / JS、登录壁纸导入与清除、锁屏默认用户名、打开配置目录、
    查看运行日志、立即重启、导出诊断信息、恢复默认；
  - 侧边栏支持搜索设置；通用/外观/桌面各自有分区「恢复默认」（两次点击确认）；
  - 更新：见上（检查 / 实时进度 / 安装重启 / 启动时自动检查 / 代理 / 加速镜像）。
  设置页本身没有 iframe、没有上游脚本：上游 `popup.html` / `popup.js` 只保留在 vendored
  快照里作为来源记录，不再随应用分发为 UI。逐项图标列表需要**先打开一次启动台**（上游只在
  启动台的 DOM 存在时才能收集应用项），这是上游本身的约束。
- **连接测试 / NAS 地址簿**：设置 → 通用与首次引导都有「测试连接」，用系统 `curl`
  分阶段报告 DNS / TCP / TLS / HTTP / 超时（自签证书开启忽略后测试也带 `-k`）；
  NAS 地址簿保存最多 8 个地址并一键切换（不同 host 的登录态天然隔离）。
- **渲染进程崩溃恢复**：通过 WebView2 `ProcessFailed` 监听渲染进程崩溃/无响应，先对
  当前 URL 重新导航；主标签仍失败则重建主窗口。同一标签 5 分钟内最多 3 次，避免崩溃循环。
- **内置错误页与自动重试**：加载失败 / 离线时切到内置错误页（15s → 30s → 60s → 120s
  退避，第 5 次停止）；错误页上有「立即重试」按钮（走宿主重建，不需要页面 IPC），
  托盘「重新加载」也可手动重试。

## 安装

到 [Releases](https://github.com/eafenzhang/fnos-desktop/releases/latest) 下载
`fnOS_<版本>_x64-setup.exe` 双击安装（或 `/S` 静默）。per-user 安装、不需要管理员，
装到 `%LOCALAPPDATA%\fnOS`，并创建开始菜单与桌面快捷方式。设置 → 更新「检查更新」即可完成
后续升级，无需再手动下载。

> 安装包默认未签名：双击时 SmartScreen 可能拦一下（「更多信息 → 仍要运行」）。在仓库
> Secrets 里配置 `WINDOWS_CERTIFICATE`（base64 PFX）与 `WINDOWS_CERTIFICATE_PASSWORD` 后，
> CI 会通过 `src-tauri/scripts/sign-windows.ps1` 对 app exe 与安装包做 Authenticode 签名；
> 未配置时脚本自动跳过，不影响开发构建。

## 配置与数据

| 项 | 位置 |
|---|---|
| 配置 | `%APPDATA%\com.fnos.desktop\config.json`（损坏时自动备份为 `config.json.bak`） |
| **运行日志** | `%APPDATA%\com.fnos.desktop\app.log`（超过 4 MiB 轮转为 `app.log.1`，磁盘占用 ≤ 8 MiB；`FNOS_LOG=0` 可关） |
| 设置窗本地状态 | `%APPDATA%\com.fnos.desktop\local-store.json`（首次引导标记等） |
| 标签会话 | `%APPDATA%\com.fnos.desktop\session.json`（开启「启动时恢复标签页」后写入） |
| 已下载更新包状态 | `%APPDATA%\com.fnos.desktop\updates\state.json`（版本 + 路径 + sha256，重启后校验后恢复） |
| 诊断导出 | `%APPDATA%\com.fnos.desktop\diagnostics-<时间>.txt`（版本 / 状态 / 最近日志；不含自定义代码与凭据） |
| 登录壁纸导入文件 | `%APPDATA%\com.fnos.desktop\`（文件名带内容指纹） |
| 更新下载缓存 | `%APPDATA%\com.fnos.desktop\updates\` |
| WebView2 缓存 | `%LOCALAPPDATA%\com.fnos.desktop\EBWebView` |
| 配置目录覆盖 | 环境变量 `FNOS_DESKTOP_CONFIG_DIR`（隔离测试 / 便携） |

**排障先看 `app.log`**：release 版没有控制台（`windows_subsystem = "windows"`），所以白屏 /
加载失败 / `window.open` 裁定 / 标签页创建失败 / 更新下载与校验这些现场，唯一能回传的
文本就是它。日志行格式 `YYYY-MM-DD HH:MM:SS.mmmZ [fnos] …`（UTC），页面可控文本一律
经 `report::log_safe` 收口，不会伪造出额外行。

## 从源码构建

Windows 前置：Rust（gnu 工具链 + MSYS2 mingw64 在 `PATH` 最前）、Node.js 18+（跑测试）、
`cargo-tauri` 2.x、WebView2 运行时（Win11 自带）。

```powershell
$env:PATH = "C:\msys64\mingw64\bin;" + $env:PATH

cd src-tauri
cargo build                 # debug：保留控制台，[fnos] 日志直接可见
cargo test                  # Rust 单测（配置往返、注入载荷、IPC 契约、托盘/更新器逻辑）
cargo tauri build --bundles nsis   # 产物 target\release\bundle\nsis\fnOS_<版本>_x64-setup.exe
cd ..

npm test                    # 前端契约测试（shim / bootstrap / dock / windowpos / 设置窗 / 上报通道）
node tools/check-licenses.mjs   # 依赖许可证门禁（逐个判定依赖的许可证表达式，需 cargo）
```

**改了 `ui/` 之后不需要手动 touch**：`build.rs` 已对 `../ui/settings` 整棵树发了
`cargo:rerun-if-changed`，build script 重跑 → 本 crate 重编 → `generate_context!` 重新嵌入
资产。（此前的做法是手动 `cargo clean -p` 或改 `main.rs` 时间戳，靠记性，容易漏。）

> 背景：`tauri::generate_context!()` 在**宏展开期**读 `frontendDist` 并把资产嵌进二进制，
> 而 `tauri-codegen` 不为同 crate 的资产目录发 `rerun-if-changed`（`tauri-build` 只在
> `Attributes::codegen(...)` + `tauri_build_context!` 那条路里发）。由 build script 代为
> 声明是改动最小、且不需要动运行时宏的方案。

## 发版（GitHub Actions 自动构建）

[`.github/workflows/release.yml`](.github/workflows/release.yml) 有三条触发线：

- **push 到 `master` / PR**：先跑**测试门禁**（前端契约测试 + Rust 单测），全绿再做构建冒烟
  （及时暴露编译 / 打包错误，不发版）；测试红了直接拦住后面的 build job；
- **push 标签 `v*`**：测试通过后构建 NSIS 安装包并**自动创建 GitHub Release** 上传——
  这就是「发布新版本」。

发版流程：

1. 把 `src-tauri/tauri.conf.json`、`src-tauri/Cargo.toml` 与 `package.json` 的 `version`
   **一起**改成新版本（三者必须一致：conf 决定安装包名，Cargo 是设置 → 更新「检查更新」
   比对用的当前版本，package.json 由契约测试钉住）；
2. commit 后 `git tag vX.Y.Z && git push origin master vX.Y.Z`（tag 必须是严格 `vX.Y.Z`；
   CI 会校验 tag 与三处版本一致，且**必须高于当前 latest**——防止补发旧版本让
   `/releases/latest` 倒退、所有客户端静默卡在「已是最新」）；
3. CI 先建 **draft** Release，上传安装包并校验资产存在且带 `sha256:` digest 后才自动发布；
   已装用户通过设置 → 更新「检查更新」自动升级；
4. 可选：配置 Secrets `WINDOWS_CERTIFICATE`（base64 PFX）与 `WINDOWS_CERTIFICATE_PASSWORD`，
   CI 会对 app exe 与安装包做 Authenticode 签名（未配置时自动跳过）。

> 本地构建用 GNU 工具链（见上），GitHub Actions 的 `windows-latest` 用 MSVC 构建发布包；
> 两者都能产出 NSIS 安装包，差异只在 host 工具链，不影响产物。

## 目录

| 路径 | 内容 |
|---|---|
| `src-tauri/src/` | Rust 侧：`paths`（配置/资源路径）、`config`（配置与归一化）、`injector`（注入载荷与资产嵌入）、`logfile`（release 版日志落盘）、`tray`（托盘）、`updater`（检查更新 / 自动下载 / 校验 / 静默安装）、`commands`（IPC + 窗口 / 错误页 / 加载观测 / 标签页） |
| `src-tauri/inject/` | `shim.js`（页面侧 chrome.\* 兼容层 + 上报通道）、`bootstrap.js`（配置装配与注入闸门）、`dock.js`（Dock 自动隐藏 + 空间回收）、`keepalive.js`（登录保活）、`windowpos.js`（桌面内窗口居中 / 最大化往返跟随）、`keys.js`（标签快捷键 + 同源 iframe 转发） |
| `src-tauri/assets/fnos-mods/` | 上游 vendored 资源 + `LICENSE` + `NOTICE`（provenance 与 SHA-256 表） |
| `ui/settings/` | 设置窗前端（零依赖、零构建链）：`settings.html` / `settings-page.js`（分页设置 + 首次引导）、`settings-pure.js`（纯函数层：origin 形状 / 代理预检 / URL 归一化 / 白名单——Rust 规则的 JS 镜像，可单测）、`bridge.js`（IPC 桥）、`page-items.js`（完美图标逐项数据层）、`titlebar.*`（一行式标签栏 / 右键菜单 / 更新徽标）、`error.html`（内置错误页） |
| `src-tauri/scripts/` | `sign-windows.ps1`（可选 Authenticode 签名钩子；无证书时跳过） |
| `tests/` | Node 契约测试（241 项）与 Rust 单测（191 项；源码 192 个 `#[test]`，1 个 `#[ignore]`）。数字随改动增长，以 `cargo test` / `node --test` 实测为准 |
| `docs/` | 设计文档与验收记录 |
| `.github/workflows/` | 测试门禁 / 自动构建 / 发版 |

## 失败模式与恢复

| 现象 | 行为 |
|---|---|
| 页面不是 fnOS WebUI | 上游签名判定不注入；运行时 origin 闸门再拦一次（放行「配置过的 origin」与「飞牛域名族」两类，其余一律不执行）；要额外放行某个地址，把它写进 `config.json` 的 `mods.enabledOrigins` |
| 外链 CSS 被拦 / `mod.js` 的 data URL 被拦 | `adoptedStyleSheets` 兜底 / 兜底执行原始脚本 |
| 主窗口加载失败 / 离线 | 内置错误页 +「立即重试」按钮 + 托盘「重新加载」+ 自动退避（第 5 次停止） |
| 页面 20 秒不完成 | 看门狗兜底判失败 |
| `config.json` 损坏 | 回退默认值，原文件保留为 `.bak` |
| `config.json` 来自更高版本 | 不降级覆盖；原文件备份为 `.bak`，本次用默认配置启动，且**整次会话只读**（设置保存/关窗几何都不会写盘） |
| `config.json` 读取失败（占用/权限） | 本次用默认配置启动且**整次会话不写盘**；设置页保存时会如实提示，原文件留给用户处理 |
| 全屏时进程被强杀 | 留下 `taskbar-hidden.flag`；下次启动无条件恢复主副屏任务栏并清除标记 |
| 第三方登录页（GitHub / Google / DeepSeek） | 原生弹窗保留登录语义，但运行时闸门拒绝执行全部 mods / shim |
| 检查更新网络失败 | 设置 → 更新 的状态行如实显示原因，并提示配置代理 / 加速镜像；已下载好的安装包会保留可安装状态 |
| 下载的安装包校验失败 | 比对 GitHub Release 的 `assets[].digest`（sha256）；不匹配即丢弃重下，绝不执行 |
| 重复点「检查更新」 | 有重入闸门：已在检查/下载时按钮置灰，宿主也直接复用当前那一轮，不并发下载 |
| 第三方应用页乱写 `document.title` | 控制标题只接受闸门放行的 fnOS origin（配置过的 origin ∪ 飞牛域名族），外部页无法伪造加载失败或覆盖状态证据 |

## 已知限制

- **不含字体文件**：上游 popup 的字体导入控件在上游 HTML 里本就是注释掉的；
  `customFont*` 写入请求被如实拒绝（不假装成功）。字体覆盖只能用本机已装字体或网络字体。
- **完整载荷约 549KB / 每次导航**（实测初始化脚本 **548,705 B**：7 个 CSS + `mod.js` +
  `content-script.js` 加上本壳 `inject/*.js` 全 7 个文件 **139,765 B**），只发给
  桌面根页面与登录/授权页；`/p`、`/seek` 这类应用标签只注入几 KB 的快捷键核心脚本。
  脚本正文按配置指纹缓存在内存里，开新标签页不再重读壁纸 / 重做 base64。
- **失败判定只覆盖首次导航**：页面内跳转失败不切错误页。
- **release 版没有控制台**（`windows_subsystem = "windows"`）：日志落在
  `%APPDATA%\com.fnos.desktop\app.log`，排障看它即可，不必再换 debug 版。
- **未配置签名证书时安装包未签名**（见上）：SmartScreen 可能拦截；配置 CI Secrets 后自动签名。
- **「忽略 HTTPS 证书错误」是 Webview 全局开关**：同一 Webview 里的第三方页面也不再校验证书，
  只应在可信网络开启。
- **自定义 CSS / JS 单键上限 256 KiB**：设置页保存时超限会被**明确拒绝**（不截断、不假装成功）。
  这个上限只管**写盘路径**：手改 `config.json` 塞进去的超大内容不会被静默截断，因此照旧会进
  初始化载荷（截图：截断一个 JS 会切出语法残缺的代码，比报错更难查）。
- **多 NAS 靠地址簿切换**：不同 host 的登录态天然隔离。同一 host 的不同账号默认共用
  WebView2 登录态；要给某个账号独立登录态，在地址簿那条上开「独立登录」（见上）。
- **标签会话只保存 URL**：不保存页面内表单、滚动位置与应用内部状态；最多恢复 10 个标签。
- **标签页上限 24 个**：每个标签都是完整 WebView2 实例，内存随标签数增长。休眠有手动
  （标签右键「休眠标签」）与自动（通用 →「后台标签自动休眠」，默认关）两种，都走
  WebView2 `TrySuspend`。**别指望它大幅省内存**：实测休眠 3 个标签后 Working Set −4%、
  Private −9.9%（`TrySuspend` 不销毁渲染进程，只让它低活跃）。
- **单独拷贝 `fnos-desktop.exe` 可运行，但「关于」页的合规件打不开**：2026-12-10 实测，
  只拷 exe（不带 `WebView2Loader.dll` / `fnos-mods\`）也能正常启动、注入与显示——此前
  这里写「副本会静默退出」是把「脏环境下的渲染进程崩溃」误当成必然而已。真正要注意的是
  **资源目录必须与 exe 同级**（`resource_dir()` 在 Windows 上就是主程序所在目录）：
  缺 `fnos-mods\` 时「关于 → 查看许可 / 来源声明」会打不开文件，其余功能不受影响。
  正常安装（NSIS）会把资源一并落盘，无需关心这一条。
- **别把 exe 放在带 `Low` 完整性标签的目录里运行**：2026-12-10 实测，
  `C:\Users\Administrator\DS Bot` 这类被打过 `Mandatory Label\Low Mandatory Level`
  的目录会让其下的 exe 启动的进程被 Windows 强制降为 Low IL，于是
  **托盘图标无法注册**（`Shell_NotifyIcon` 返回 `E_ACCESSDENIED`，且 `tray-icon`
  把这个失败静默吞掉，日志里什么都看不到）。把 exe 放到普通目录（如安装位置
  `%LOCALAPPDATA%\fnOS`）即恢复。自查：`icacls <目录>` 看有没有
  `Mandatory Label\Low Mandatory Level`；也可用 `fnos-desktop.exe --tray-only`
  单独测托盘（退出码 0=可用 / 4=不可用）。
- **自检开关 `--selftest`**：不开窗口就能跑的四条判据——载荷装配（必备段齐全 /
  不泄漏 `homeUrl`/`nasUrl` / 自定义代码确实进了载荷）、注入闸门判定表（飞牛域名族放行、
  仿冒域名与未配置 origin 拒绝）、配置往返与 `normalize` 幂等、自定义代码上限边界。
  `--selftest list` 列全表，`--selftest all` 只跑纯判据（不开窗口）；退出码
  **0=通过 / 4=失败 / 5=用例不存在或尚未实现**。release 版没有控制台，结论看 `app.log`。
- **注入 E2E 自检**：`--selftest inject-live`（白名单内的本地页面 → 闸门放行、
  `window.__FNOS_SHELL__` 有值且 assets 非空）与 `--selftest third-party-no-inject`
  （未放行的页面 → 闸门拒绝、`window.__FNOS_SHELL__` 不存在）。两者用进程内 HTTP 夹具
  导航一段**隐藏**的 webview（不建主窗口、不装托盘、不碰 config.json 与标签会话），
  结论经既有的「页面标题」通道读回，不需要给页面任何 IPC 授权。
  `--selftest fnos-domain-live`（飞牛域名族真页面放行）仍需一台可解析的 `*.fnos.net`
  测试主机，尚未实现（返回 5）。

## 合规

上游许可是 **FnOS UI Mods Non-Commercial License 1.0**：禁止商业用途；分发必须保留
版权声明与许可全文；修改版必须明确说明改动。因此：

- `src-tauri/assets/fnos-mods/` 保留上游 `LICENSE` 原文 + `NOTICE`（来源仓库、锁定
  commit、各文件 SHA-256、本壳的包装性改动清单）；
- 两份文件通过 `bundle.resources` 随安装包分发（安装目录 `fnos-mods\` 下），卸载时一并删除。

本仓自身代码没有单独的 LICENSE；使用本应用即表示你接受上游的**非商业**约束。
