// 设置页（T14g）的契约：
//   · 分页集合与 settings.html 的 data-section / data-panel 一一对应；
//   · 更新阶段的字符串与 Rust `updater::phase` 逐字一致（跨语言锁）；
//   · 进度/文案/按钮的纯函数（实时下载进度的渲染依据）；
//   · 设置页 → Rust 的命令名在 main.rs / build.rs / capabilities 三处都齐；
//   · 纪律：页面可控文本只用 textContent（不 innerHTML）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (p) => readFileSync(new URL(p, import.meta.url), 'utf8');
const PAGE = read('../ui/settings/settings-page.js');
const HTML = read('../ui/settings/settings.html');
const RUST_UPDATER = read('../src-tauri/src/updater.rs');
const RUST_MAIN = read('../src-tauri/src/main.rs');
const RUST_BUILD = read('../src-tauri/build.rs');
const CAPS = read('../src-tauri/capabilities/default.json');

// 纯函数模块在 Node 里可直接 import（模块加载只在真实页面才 boot）。
const page = await import('../ui/settings/settings-page.js');

test('分页集合与 settings.html 逐项对应（侧边栏 + 面板）', () => {
  assert.deepEqual(page.SECTIONS, ['general', 'appearance', 'desktop', 'update', 'advanced', 'about']);
  for (const id of page.SECTIONS) {
    assert.ok(HTML.includes(`data-section="${id}"`), `侧边栏缺 ${id}`);
    assert.ok(HTML.includes(`data-panel="${id}"`), `面板缺 ${id}`);
  }
  const sections = [...HTML.matchAll(/data-section="([^"]+)"/g)].map((m) => m[1]);
  assert.deepEqual(sections, page.SECTIONS, '侧边栏顺序必须与 SECTIONS 一致');
});

test('更新阶段字符串与 Rust updater::phase 逐字一致', () => {
  for (const phase of page.UPDATE_PHASES) {
    assert.ok(
      RUST_UPDATER.includes(`pub const ${phase.toUpperCase().replace('UPTODATE', 'UP_TO_DATE')}: &str = "${phase}"`)
      || RUST_UPDATER.includes(`= "${phase}";`),
      `Rust 侧缺阶段 ${phase}`
    );
  }
  // 反向：Rust 的 phase 模块里出现的字符串值必须都在前端清单里
  const rustValues = [...RUST_UPDATER.matchAll(/pub const [A-Z_]+: &str = "([A-Za-z]+)";/g)].map((m) => m[1]);
  for (const v of rustValues) {
    if (!['http', 'https'].includes(v)) {
      assert.ok(page.UPDATE_PHASES.includes(v), `前端不认识 Rust 阶段 ${v}`);
    }
  }
});

test('patchFor 只带一条键；非法路径直接拒绝', () => {
  assert.deepEqual(page.patchFor('shell.closeToTray', true), { shell: { closeToTray: true } });
  assert.deepEqual(page.patchFor('mods.brandColor', '#0066ff'), { mods: { brandColor: '#0066ff' } });
  for (const bad of ['', 'shell', 'shell.', '.x', 'a.b.c']) {
    assert.throws(() => page.patchFor(bad, 1), /段\.键/, `必须拒绝：${bad}`);
  }
});

test('readPath 按段取值，取不到给 undefined', () => {
  const cfg = { shell: { nasUrl: '' }, mods: { brandColor: '#0066ff' } };
  assert.equal(page.readPath(cfg, 'mods.brandColor'), '#0066ff');
  assert.equal(page.readPath(cfg, 'shell.nasUrl'), '');
  assert.equal(page.readPath(cfg, 'shell.missing'), undefined);
  assert.equal(page.readPath(null, 'a.b'), undefined);
});

test('字节/速度/进度格式化', () => {
  assert.equal(page.formatBytes(0), '0 B');
  assert.equal(page.formatBytes(999), '999 B');
  assert.equal(page.formatBytes(1536), '1.5 KB');
  assert.equal(page.formatBytes(3 * 1024 * 1024), '3.0 MB');
  assert.equal(page.formatBytes(NaN), '—');
  assert.equal(page.formatSpeed(0), '', '0 速度不显示噪声');
  assert.equal(page.formatSpeed(2048), '2.0 KB/s');

  assert.equal(page.progressPercent({ downloaded: 50, total: 100 }), 50);
  assert.equal(page.progressPercent({ downloaded: 100, total: 100 }), 100);
  assert.equal(page.progressPercent({ downloaded: 120, total: 100 }), 100, '不显示 120%');
  assert.equal(page.progressPercent({ downloaded: 5, total: null }), null, '总量未知 → 不给假进度');
  assert.equal(page.progressPercent({ downloaded: -1, total: 10 }), null);

  assert.equal(page.progressText({ downloaded: 512, total: 1024 }), '50% · 512 B / 1.0 KB');
  assert.equal(page.progressText({ downloaded: 512, total: null }), '已下载 512 B');
  assert.equal(page.progressSpeed({ bytesPerSec: 4096 }), '4.0 KB/s');
});

test('阶段 → 文案 / 按钮状态', () => {
  assert.match(page.updateHeadline({ phase: 'idle' }), /检查新版本/);
  assert.equal(page.updateHeadline({ phase: 'checking' }), '正在检查更新…');
  assert.equal(page.updateHeadline({ phase: 'downloading', latest: 'v0.4.0' }), '正在下载 v0.4.0…');
  assert.equal(page.updateHeadline({ phase: 'downloading' }), '正在下载更新…');
  assert.equal(page.updateHeadline({ phase: 'installing' }), '正在安装并重启…');
  assert.equal(page.updateHeadline({ phase: 'error', message: '网络不可达' }), '网络不可达');
  assert.equal(page.updateHeadline({ phase: 'upToDate', message: '已是最新版本（v0.4.0）。' }), '已是最新版本（v0.4.0）。');
  assert.equal(page.updateHeadline(null), page.updateHeadline({ phase: 'idle' }));

  assert.deepEqual(page.updateButtons({ phase: 'checking' }), { checkDisabled: true, installVisible: false });
  assert.deepEqual(page.updateButtons({ phase: 'downloading' }), { checkDisabled: true, installVisible: false });
  assert.deepEqual(page.updateButtons({ phase: 'installing' }), { checkDisabled: true, installVisible: false });
  assert.deepEqual(page.updateButtons({ phase: 'ready' }), { checkDisabled: false, installVisible: true });
  assert.deepEqual(page.updateButtons({ phase: 'error' }), { checkDisabled: false, installVisible: false });
});

test('设置页 → Rust：命令在 main.rs / build.rs / capabilities 三处都齐', () => {
  for (const cmd of ['get_update_state', 'start_update_check', 'install_update', 'open_compliance']) {
    assert.ok(RUST_MAIN.includes(`commands::${cmd}`), `main.rs 未注册 ${cmd}`);
    assert.ok(RUST_BUILD.includes(`"${cmd}"`), `build.rs 的命令清单缺 ${cmd}`);
    assert.ok(CAPS.includes(`"allow-${cmd.replace(/_/g, '-')}"`), `capabilities 未授权 ${cmd}`);
  }
  const BRIDGE = read('../ui/settings/bridge.js');
  for (const fn of ['getUpdateState', 'startUpdateCheck', 'installUpdate']) {
    assert.ok(BRIDGE.includes(`export function ${fn}`), `bridge 缺 ${fn}`);
  }
});

test('上游设置窗口已退役：没有独立页面/命令/授权，设置项全部在本页', () => {
  // 用户决定：取消上游设置页面，设置项移植进本页。这条锁住「不会再长回来」。
  assert.throws(() => read('../ui/settings/upstream.html'), 'upstream.html 必须已删除');
  assert.throws(() => read('../src-tauri/capabilities/upstream.json'), '上游窗口授权必须已删除');
  assert.ok(!RUST_MAIN.includes('open_upstream_settings'), 'main.rs 不得再注册上游窗口命令');
  assert.ok(!RUST_BUILD.includes('open_upstream_settings'), 'build.rs 不得再列该命令');
  assert.ok(!CAPS.includes('allow-open-upstream-settings'), 'capabilities 不得再授权该命令');
  for (const dead of ['app.js', 'chrome-shim.js', 'popup.html', 'popup.js', 'normalize.js']) {
    assert.throws(() => read(`../ui/settings/${dead}`), `${dead} 必须已删除（上游设置 UI 退役）`);
  }
  assert.ok(!HTML.includes('id="upstreamHost"'), '设置页不得再嵌上游宿主');
});

test('上游设置项已移植：每个配置键在本页都有控件', () => {
  // 逐键锁：上游 popup 暴露的配置项（除它自己的更新检查器）都必须在本页可改。
  const keys = [
    'mods.autoEnableSuspectedFnOS',
    'mods.brandColor',
    'mods.titlebarStyle',
    'mods.launchpadStyle',
    'mods.windowAnimationBlurEnabled',
    'mods.basePresetEnabled',
    'mods.fontOverrideEnabled',
    'mods.fontFamily',
    'mods.fontUrl',
    'mods.fontMonospaceFamily',
    'mods.fontWeight',
    'mods.fontFeatureSettings',
    'mods.desktopIconLayoutEnabled',
    'mods.desktopIconLayoutMode',
    'mods.desktopIconPerColumn',
    'mods.launchpadIconScaleEnabled',
    'mods.customCodeEnabled',
    'mods.lockscreenDefaultUsername',
    'local.customCssCode',
    'local.customJsCode',
  ];
  for (const key of keys) {
    assert.ok(HTML.includes(`data-patch="${key}"`), `${key} 没有控件`);
  }
  // 关于页：两份合规件都必须有「查看」按钮（kind 由宿主映射，命令不接收路径）
  assert.ok(HTML.includes('data-compliance="license"') && HTML.includes('data-compliance="notice"'), '许可/来源声明必须有「查看」按钮');
  assert.ok(PAGE.includes('openCompliance'), '设置页必须调用 openCompliance');
  // 白名单与壁纸走专用控件（不是 data-patch）
  assert.ok(HTML.includes('id="siteToggle"'), '「为当前站点注入」开关必须存在');
  assert.ok(HTML.includes('id="wallpaperPick"') && HTML.includes('id="wallpaperFile"'), '壁纸导入控件必须存在');
  assert.ok(HTML.includes('id="iconItemsRefresh"') && HTML.includes('id="iconItemsList"'), '完美图标逐项控件必须存在');
  // 页面逻辑必须真的接到这些能力上
  for (const needle of ['getPageState', 'requestAppItems', 'getPageReport', 'importWallpaper', 'selectionPatch']) {
    assert.ok(PAGE.includes(needle), `settings-page.js 缺 ${needle}`);
  }
});

test('站点白名单：origin 解析 / 大小写不敏感去重 / 自带放行识别', () => {
  assert.equal(page.originOf('https://NAS.local:5666/webui/'), 'https://nas.local:5666');
  assert.equal(page.originOf('http://192.168.1.10'), 'http://192.168.1.10');
  assert.equal(page.originOf('javascript:alert(1)'), '');
  assert.equal(page.originOf('not a url'), '');

  assert.ok(page.originsInclude(['https://A.fnos.net'], 'https://a.fnos.net'));
  assert.ok(!page.originsInclude([], 'https://a.fnos.net'));
  assert.deepEqual(page.toggleOrigin(['https://x', 'https://Y'], 'https://y', false), ['https://x']);
  assert.deepEqual(page.toggleOrigin(['https://x'], 'https://Y', true), ['https://x', 'https://y']);
  assert.deepEqual(page.toggleOrigin(['https://x'], '', true), ['https://x'], '空 origin 不改');

  // 桌面地址 / 官网入口的 origin 是自带放行的（开关恒真且禁用）
  const forced = page.configForcedOrigins({ shell: { nasUrl: 'https://ea121314.fnos.net/', homeUrl: 'https://fnos.net/' } });
  assert.deepEqual(forced, ['https://ea121314.fnos.net', 'https://fnos.net']);
});

test('纪律：设置页不写 innerHTML / 不引入高开销样式', () => {
  // 注释里可以提「绝不 innerHTML」，但不得真的写它
  assert.ok(!/\.innerHTML\s*=/.test(PAGE), '页面可控文本一律 textContent');
  const CSS = read('../ui/settings/settings.css');
  // 注释里可以说明「不引入」，但不得真的声明它
  assert.ok(!/backdrop-filter\s*:/.test(CSS), '设置页不得引入背景模糊（低配机器上最贵的一笔）');
});

test('更新轮询只在进行中的阶段继续（终态停表）', () => {
  for (const phase of ['checking', 'downloading', 'installing']) {
    assert.equal(page.updatePollingActive({ phase }), true, phase);
  }
  for (const phase of ['idle', 'upToDate', 'ready', 'error', undefined]) {
    assert.equal(page.updatePollingActive({ phase }), false, String(phase));
  }
  // 渲染/刷新路径必须真的用它停表，错误也要如实提示并停表
  assert.ok(PAGE.includes('if (!updatePollingActive(status)) setPolling(false);'));
  assert.ok(PAGE.includes('读取更新状态失败'));
  // 安装按钮的 disabled 必须随阶段复位（安装失败后再次 ready 仍可点击）
  assert.ok(PAGE.includes('install.disabled = !installVisible;'));
});

test('adoptConfig 重置逐项图标选择缓存（恢复默认后不会被旧选择写回）', () => {
  page.state.iconSelection = { scale: ['old-app'], mask: [], redraw: {} };
  const view = {
    mods: {
      launchpadIconScaleSelectedKeys: ['new-app'],
      launchpadIconMaskOnlyKeys: [],
      launchpadIconRedrawKeys: [],
      launchpadIconRedrawMap: {},
    },
    shell: {},
    local: {},
    meta: {},
  };
  page.adoptConfig(view);
  assert.deepEqual(page.state.iconSelection.scale, ['new-app']);
  assert.deepEqual(page.state.iconSelection.mask, []);
  assert.deepEqual(page.state.iconSelection.redraw, {});
});

test('开机自启与「查看日志」都有完整接线', () => {
  assert.ok(HTML.includes('data-patch="shell.autoStart"'), '通用分页必须有开机自启开关');
  assert.ok(HTML.includes('data-action="open-log"'), '高级分页必须有「查看日志」');
  assert.ok(PAGE.includes('api.openLog()'), '设置页必须调用 openLog');
  const BRIDGE = read('../ui/settings/bridge.js');
  assert.ok(BRIDGE.includes('export function openLog'), 'bridge 必须导出 openLog');
  assert.ok(BRIDGE.includes("invoke('open_log')"), 'bridge 必须调用 open_log');
  // 上游设置窗口的残留必须彻底消失（命令已不存在，调用它就是运行期错误）
  assert.ok(!BRIDGE.includes('openUpstreamSettings'), 'bridge 不得再导出已删除的命令');
  assert.ok(!PAGE.includes('open-upstream-settings'), '设置页不得保留死分支');
});

test('首次引导：只在全新安装且未标记完成时显示；地址只收 http(s)', () => {
  assert.equal(page.shouldShowWelcome({ firstRun: true }, null), true);
  assert.equal(page.shouldShowWelcome({ firstRun: true }, { onboardingDone: 'true' }), false);
  assert.equal(page.shouldShowWelcome({ firstRun: false }, null), false);
  assert.equal(page.shouldShowWelcome(null, null), false);

  assert.equal(page.normalizeNasUrl('https://192.168.1.10:5666'), 'https://192.168.1.10:5666/');
  assert.equal(page.normalizeNasUrl('  http://nas.local:8000/webui  '), 'http://nas.local:8000/webui');
  for (const bad of ['', 'not a url', 'ftp://nas.local', 'javascript:alert(1)', 'https://']) {
    assert.equal(page.normalizeNasUrl(bad), null, `必须拒绝：${bad}`);
  }
  for (const id of ['welcome', 'welcomeNasUrl', 'welcomeSave', 'welcomePortal']) {
    assert.ok(HTML.includes(`id="${id}"`), `缺少首次引导节点 ${id}`);
  }
  assert.ok(PAGE.includes('getLocalStore') && PAGE.includes('setLocalStore'), '首次引导必须用本地存储记 onboardingDone');
  assert.ok(PAGE.includes("shell: { nasUrl: url }"), '首次引导保存 NAS 地址必须走 set_config');
});

test('更新代理 / 证书 / 会话恢复控件与无障碍属性齐备', () => {
  for (const key of ['shell.updateProxy', 'shell.autoCheckUpdates', 'shell.ignoreCertificateErrors', 'shell.webviewProxy', 'shell.restoreTabs']) {
    assert.ok(HTML.includes(`data-patch="${key}"`), `${key} 没有控件`);
  }
  assert.ok(HTML.includes('id="updateProgressBar"') && HTML.includes('role="progressbar"'),
    '下载进度必须有 progressbar 语义');
  assert.ok(HTML.includes('aria-live="polite"'), '更新文案必须有 aria-live');
  assert.ok(PAGE.includes("setAttribute('aria-pressed'"), '分段/色板必须暴露 aria-pressed');
  assert.ok(PAGE.includes('aria-valuenow'), '进度条必须同步 aria-valuenow');
  assert.ok(PAGE.includes('refocusIconControl'), '逐项勾选后必须恢复键盘焦点');
  assert.ok(PAGE.includes('indeterminate'), '总量未知时不得画成 100% 满条');
});

test('配置读取失败常驻错误条；保存与重载是两个错误域', () => {
  for (const id of ['configError', 'configErrorText', 'configErrorRetry']) {
    assert.ok(HTML.includes(`id="${id}"`), `缺少配置错误条节点 ${id}`);
  }
  assert.ok(PAGE.includes('setConfigUnavailable'), '读取失败必须禁用控件并显示常驻错误条');
  assert.ok(PAGE.includes('setConfigAvailable'), '重试成功必须恢复控件');
  assert.ok(PAGE.includes('已保存，但主窗口重载失败'), '重载失败不得谎报为「保存失败」');
  assert.ok(PAGE.includes('state.configError'), '配置错误态必须阻止提交');
});

test('设置搜索 / NAS 地址簿 / 窗口选项 / 诊断入口齐备', () => {
  assert.ok(HTML.includes('id="settingsSearch"'), '侧边栏必须有设置搜索');
  assert.ok(HTML.includes('id="nasProfileList"') && HTML.includes('id="nasProfileAdd"'),
    'NAS 地址簿必须有列表与添加控件');
  for (const key of ['shell.alwaysOnTop', 'shell.startMinimized', 'shell.globalHotkeyEnabled']) {
    assert.ok(HTML.includes(`data-patch="${key}"`), `${key} 没有控件`);
  }
  assert.ok(HTML.includes('data-action="restart-app"'), '必须能立即重启');
  assert.ok(HTML.includes('data-action="export-diagnostics"'), '必须能导出诊断信息');
  assert.ok(HTML.includes('id="nasUrlTest"') && HTML.includes('id="welcomeTest"'),
    '通用与首次引导都必须有测试连接');
  const BRIDGE = read('../ui/settings/bridge.js');
  for (const fn of ['restartApp', 'testConnection', 'exportDiagnostics']) {
    assert.ok(BRIDGE.includes(`export function ${fn}`), `bridge 缺 ${fn}`);
  }
  assert.equal(page.matchesSetting('Dock 自动隐藏', 'dock'), true);
  assert.equal(page.matchesSetting('Dock 自动隐藏', '证书'), false);
  assert.equal(page.matchesSetting('任意', ''), true);
  assert.equal(page.nasProfileNameFromUrl('https://192.168.1.10:5666/x'), '192.168.1.10');
  assert.equal(page.nasProfileNameFromUrl('not a url'), '');
  assert.equal(page.nasProfileKey('https://nas.example'), 'https://nas.example/');
});

test('页面代理客户端预检与 Rust 约束一致', () => {
  for (const ok of ['', 'http://127.0.0.1:7890', 'socks5://localhost:1080', 'https://proxy.example:8443/']) {
    assert.equal(page.validWebviewProxy(ok), true, `必须放行：${ok}`);
  }
  for (const bad of ['http://proxy/x', 'http://user:pass@proxy:1', 'ftp://proxy:21', 'http://bad host:1', 'not a url']) {
    assert.equal(page.validWebviewProxy(bad), false, `必须拒绝：${bad}`);
  }
});

test('壁纸大小预检使用宿主下发的 meta，不在设置页复制数值', () => {
  assert.ok(PAGE.includes('meta.maxWallpaperBytes'), '预检必须读宿主下发的上限');
  assert.ok(!PAGE.includes('8 * 1024 * 1024'), '设置页不得复制壁纸字节上限');
  // 契约测试同一条规则：唯一来源是 Rust 常量
  const CONTRACT = read('./contract.test.mjs');
  assert.ok(CONTRACT.includes('壁纸大小上限只有一个来源'), '契约锁必须仍在');
});

// ---------- 视觉规范（2026-12-09）：刻度 / 对比度 / 空态 / 焦点 ----------

/** WCAG 相对亮度与对比度（只用于校验 token，不校验具体色值）。 */
function luminance(hex) {
  const rgb = hex.replace('#', '').match(/../g).map((x) => parseInt(x, 16) / 255)
    .map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
}
function contrast(a, b) {
  const l1 = luminance(a);
  const l2 = luminance(b);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

test('视觉：颜色只在 :root 变量里，正文对比度不低于 AA 4.5:1', () => {
  const CSS = read('../ui/settings/settings.css');
  const root = CSS.match(/:root\s*\{([\s\S]*?)\n\}/);
  assert.ok(root, ':root 颜色/刻度 token 块必须存在');
  // 先剥注释再扫：注释里提到色值是在解释「为什么用这个 color token」
  // （例如「--accent #4462f5 在 card 上 3.68:1」），它不是渲染用的硬编码。
  // 不剥注释会把说明文字当成违规——那是测试的缺陷，不是样式的。
  const outside = CSS.replace(root[0], '').replace(/\/\*[\s\S]*?\*\//g, '');
  assert.ok(!/#[0-9a-f]{3,8}\b/i.test(outside), '色值不得写死在 :root 之外');
  assert.ok(!/rgba?\(/.test(outside), 'rgba() 不得写死在 :root 之外');

  const vars = {};
  for (const m of root[1].matchAll(/--([a-z0-9-]+):\s*(#[0-9a-f]{6})\b/gi)) vars[m[1]] = m[2];
  for (const [name, value] of Object.entries(vars)) {
    assert.match(value, /^#[0-9a-f]{6}$/i, `token --${name} 必须是 6 位色值`);
  }
  // 正文类 token 在所有实际底色上都要过 AA（普通文字 4.5:1）
  for (const fg of ['text', 'muted', 'faint', 'accent-text']) {
    for (const bg of ['bg', 'card', 'field']) {
      const ratio = contrast(vars[fg], vars[bg]);
      assert.ok(ratio >= 4.5, `${fg} on ${bg} 只有 ${ratio.toFixed(2)}:1，低于 AA 4.5:1`);
    }
  }
});

test('视觉：间距/圆角/字号走刻度变量', () => {
  const CSS = read('../ui/settings/settings.css');
  for (const [token, px] of [['--s1', 4], ['--s2', 8], ['--s3', 12], ['--s4', 16]]) {
    assert.ok(CSS.includes(`${token}: ${px}px`), `${token} 必须是 ${px}px`);
  }
  assert.ok(CSS.includes('--r1: 6px') && CSS.includes('--r2: 8px'), '圆角必须有刻度');
  assert.ok(CSS.includes('padding: var(--s3) var(--s4)'), '控件行内边距必须走刻度');
  assert.ok(CSS.includes('font-size: var(--fs-md)'), '正文字号必须走刻度');
});

test('视觉：分区头三段式 + 搜索空态节点', () => {
  const CSS = read('../ui/settings/settings.css');
  const heads = (HTML.match(/class="panel-desc"/g) || []).length;
  assert.equal(heads, page.SECTIONS.length, '每个分页都要有「分区标题 + 一句说明」');
  assert.ok(CSS.includes('.panel-heading'), '分区头必须有标题+说明的结构');
  assert.ok(HTML.includes('id="searchEmpty"'), '搜索无结果时必须有空态节点');
  assert.ok(CSS.includes('.search-empty'), '空态必须有样式');
  assert.ok(CSS.includes('.items-empty') && CSS.includes('.empty-state'), '列表空态必须有统一样式');
  // 搜索框仍在侧栏最上（键盘 Tab 的第一个可聚焦项），且没有被 tabindex 打乱顺序
  assert.ok(HTML.indexOf('id="settingsSearch"') < HTML.indexOf('class="nav-item'), '搜索框必须是侧栏第一个可聚焦项');
  assert.ok(!/tabindex="-[0-9]+"/.test(HTML), '不得用负 tabindex 把控件移出键盘顺序');
});

test('视觉：搜索命中高亮 + 空态文案（不拼 HTML）', () => {
  assert.equal(page.searchEmptyMessage('证书'), '没有匹配「证书」的设置项');
  assert.equal(page.searchEmptyMessage(null), '没有匹配「」的设置项');
  assert.ok(PAGE.includes("mark.className = 'hit'"), '命中片段必须用 <mark>');
  assert.ok(PAGE.includes('createTextNode'), '高亮只能拼文本节点（不碰 innerHTML）');
  assert.ok(PAGE.includes('dataset.raw'), '清空搜索必须还原原文，不能留半透明残片');
  const CSS = read('../ui/settings/settings.css');
  assert.ok(CSS.includes('mark.hit'), '命中高亮必须有样式');
});

test('视觉：禁用态说明 + 键盘焦点环 + 滚动条', () => {
  assert.ok(PAGE.includes("el.setAttribute('aria-disabled', 'true')"), '禁用必须机器可读');
  assert.ok(PAGE.includes('CONFIG_DISABLED_REASON'), '禁用必须给出原因');
  assert.ok(PAGE.includes('unmarkConfigDisabled'), '重试成功必须恢复控件与 aria 状态');
  const CSS = read('../ui/settings/settings.css');
  assert.ok(CSS.includes(':focus-visible'), '键盘焦点必须有可见环');
  assert.ok(CSS.includes('::-webkit-scrollbar'), '滚动条必须跟随主题变量');
});

// ---------- 控件状态统一（refactor/control-states） ----------

/** 最小假控件：够 applyControlStates 用（disabled/aria/title/属性）。 */
function fakeEl(attrs = {}) {
  const map = new Map(Object.entries(attrs).map(([k, v]) => [k, String(v)]));
  const el = {
    disabled: false,
    dataset: {},
    getAttribute: (k) => (map.has(k) ? map.get(k) : null),
    setAttribute: (k, v) => { map.set(k, String(v)); },
    removeAttribute: (k) => { map.delete(k); },
    querySelectorAll: () => [],
  };
  // 真实 DOM 里 title 属性与 title 属性是同一份数据；假对象也要这样，
  // 否则 removeAttribute('title') 之后 el.title 还留着旧值，测不出「原因提示消失」。
  Object.defineProperty(el, 'title', {
    get: () => map.get('title') || '',
    set: (v) => { map.set('title', String(v)); },
  });
  return el;
}

function fakeControlDom(controls, site) {
  return {
    querySelectorAll: (sel) => (sel === '[data-patch]' ? controls : []),
    getElementById: (id) => (id === 'siteToggle' ? site : null),
  };
}

test('控件状态：派生禁用由 applyControlStates 统一落地', () => {
  const cfg = {
    shell: { nasUrl: 'https://192.168.1.10:5666', homeUrl: 'https://fnos.net/' },
    mods: { enabledOrigins: [] },
  };
  assert.deepEqual(page.siteToggleState(cfg, 'https://fnos.net', false),
    { disabled: true, reason: '由「桌面地址 / 官网入口」自带放行，无需开关' });
  assert.deepEqual(page.siteToggleState(cfg, 'https://app.example.com', false),
    { disabled: false, reason: '' });
  const control = fakeEl({ 'data-patch': 'mods.brandColor', 'data-kind': 'switch' });
  const site = fakeEl();
  page.state.config = cfg;
  page.state.siteOrigin = 'https://fnos.net';
  page.state.configError = false;
  page.applyControlStates(fakeControlDom([control], site));
  assert.equal(site.disabled, true, '强制放行的站点开关必须禁用');
  assert.equal(site.getAttribute('aria-disabled'), 'true');
  assert.equal(site.title, '由「桌面地址 / 官网入口」自带放行，无需开关');
  assert.equal(control.disabled, false, '没有派生规则的键必须可用');
  assert.equal(control.getAttribute('aria-disabled'), null);
});

test('控件状态：configError 优先于派生原因', () => {
  const cfg = { shell: { nasUrl: '', homeUrl: 'https://fnos.net/' }, mods: {} };
  assert.deepEqual(page.controlStateFor('mods.brandColor', cfg, true),
    { disabled: true, reason: page.CONFIG_DISABLED_REASON });
  const control = fakeEl({ 'data-patch': 'mods.brandColor', 'data-kind': 'switch' });
  const site = fakeEl();
  page.state.config = cfg;
  page.state.siteOrigin = 'https://fnos.net';
  page.state.configError = true;
  page.applyControlStates(fakeControlDom([control], site));
  assert.equal(control.disabled, true);
  assert.equal(control.getAttribute('aria-disabled'), 'true');
  assert.equal(control.title, page.CONFIG_DISABLED_REASON);
  assert.equal(site.disabled, true);
  assert.equal(site.title, page.CONFIG_DISABLED_REASON, '错误态原因必须压过派生的「无需开关」');
});

test('控件状态：点一次「重试读取」后派生禁用仍然成立', () => {
  const cfg = { shell: { nasUrl: '', homeUrl: 'https://fnos.net/' }, mods: {} };
  const control = fakeEl({ 'data-patch': 'mods.brandColor', 'data-kind': 'switch' });
  const site = fakeEl();
  const dom = fakeControlDom([control], site);
  page.state.config = cfg;
  page.state.siteOrigin = 'https://fnos.net';
  page.state.configError = true;
  page.applyControlStates(dom);
  assert.equal(control.disabled, true);
  // 模拟「重试读取配置」成功：错误态解除后重算（setConfigAvailable 的内部行为）
  page.state.configError = false;
  page.applyControlStates(dom);
  assert.equal(control.disabled, false, '错误态解除后普通控件恢复');
  assert.equal(site.disabled, true, '强制放行的站点开关仍不可用（不能一律 disabled=false）');
  assert.equal(site.getAttribute('aria-disabled'), 'true');
  // 结构锁：渲染与恢复路径都必须走同一个函数，而不是各写一份 disabled 开关
  const restore = (PAGE.match(/export function setConfigAvailable[\s\S]*?\n\}/) || [''])[0];
  assert.ok(restore.includes('applyControlStates'), '读取成功路径必须重算状态');
  assert.ok(!restore.includes('disabled = false'), '恢复路径不得再逐个 disabled=false');
  assert.ok(/export function renderConfig[\s\S]*?applyControlStates\(/.test(PAGE), '渲染路径也要重算');
});

// ---------- 首次引导：自签证书分支（局域网直连用户「填完地址进不去就弃用」的失败点） ----------

/** 只实现提示路径用到的最小 DOM：getElementById + classList + hidden/textContent。 */
function fakeDoc(ids, hiddenIds = []) {
  const els = {};
  for (const id of ids) {
    const classes = new Set();
    els[id] = {
      id,
      hidden: hiddenIds.includes(id),
      textContent: '',
      classList: {
        add: (c) => classes.add(c),
        remove: (c) => classes.delete(c),
        contains: (c) => classes.has(c),
        toggle: (c, on) => { if (on) classes.add(c); else classes.delete(c); },
      },
    };
  }
  return { ids: els, getElementById: (id) => els[id] || null };
}

test('自签证书引导：私网 / 本机 host 六个样例判 true', () => {
  for (const host of ['192.168.1.10', '10.0.0.5', '172.16.0.1', '172.31.255.254', '127.0.0.1', 'nas.local']) {
    assert.equal(page.isPrivateHost(host), true, `必须判为私网：${host}`);
  }
  // 无点主机名（局域网机器名 / localhost）与大小写、末尾点
  for (const host of ['nas', 'localhost', 'NAS.LOCAL', '192.168.1.10.']) {
    assert.equal(page.isPrivateHost(host), true, `必须判为私网：${host}`);
  }
});

test('自签证书引导：四个公网样例判 false（不打扰）', () => {
  for (const host of ['fnos.net', '8.8.8.8', 'nas.example.com', 'github.com']) {
    assert.equal(page.isPrivateHost(host), false, `不得判为私网：${host}`);
  }
  // 边界：172.32 / 11.x / 192.169 都不在私网段；非法 IPv4 形状按域名处理
  for (const host of ['172.32.0.1', '11.0.0.1', '192.169.1.1', '999.1.1.1', '']) {
    assert.equal(page.isPrivateHost(host), false, `不得判为私网：${host}`);
  }
});

test('自签证书引导：私网地址或端口 5666 命中，公网默认端口不命中', () => {
  for (const url of [
    'https://192.168.1.10:5666/',
    'https://192.168.1.10/',
    'https://nas.local:8000/webui',
    'https://nas:5000/',
    'https://127.0.0.1:5666/',
  ]) {
    assert.equal(page.needsSelfSignedHint(url), true, `必须提示：${url}`);
  }
  assert.equal(page.needsSelfSignedHint('https://nas.example.com:5666/'), true, '端口 5666 单独命中');
  for (const url of ['https://fnos.net/', 'https://8.8.8.8/', 'https://nas.example.com/', 'https://github.com/']) {
    assert.equal(page.needsSelfSignedHint(url), false, `不得提示：${url}`);
  }
  for (const bad of ['', 'not a url', 'ftp://192.168.1.10/', 'javascript:alert(1)']) {
    assert.equal(page.needsSelfSignedHint(bad), false, `非法地址不得提示：${bad}`);
  }
});

test('自签证书引导：显示提示 = 切「通用」+ 高亮该行，且绝不替用户改 ignoreCertificateErrors', async () => {
  const patches = [];
  const sections = [];
  const doc = fakeDoc(['welcome', 'certRow', 'certHint'], ['welcome', 'certHint']);
  const out = await page.finishWelcomeSave('https://192.168.1.10:5666/', { needsReload: false }, {
    doc,
    selectSection: (id) => { sections.push(id); },
    notice: () => {},
    api: {
      setConfig: async (patch) => { patches.push(patch); return {}; },
      setLocalStore: async () => ({ onboardingDone: 'true' }),
      reloadMain: async () => {},
    },
  });
  assert.equal(out.hintShown, true, '私网地址必须给提示');
  assert.deepEqual(sections, ['general'], '必须切到「通用」分页');
  assert.equal(doc.ids.certHint.textContent, page.CERT_HINT_TEXT);
  assert.equal(doc.ids.certHint.hidden, false, '行内提示必须显示');
  assert.ok(doc.ids.certRow.classList.contains('needs-cert'), '证书行必须高亮');
  assert.equal(doc.ids.welcome.hidden, true, '欢迎层必须收掉');
  // 行为锁：提示路径一次 set_config 都不许有，更不许改证书开关
  assert.equal(patches.length, 0, '显示提示时不得写任何配置');
  assert.ok(!patches.some((p) => JSON.stringify(p).includes('ignoreCertificateErrors')),
    '不得替用户打开「忽略 HTTPS 证书错误」');
  // 静态锁：整页不允许出现「把证书开关写成 true」的对象字面量（只能用户点击写入）
  assert.ok(!/ignoreCertificateErrors\s*:\s*true/.test(PAGE), '证书开关只能由用户点击写入');
});

test('自签证书引导：公网地址不切分页、不显示提示', async () => {
  const sections = [];
  const doc = fakeDoc(['welcome', 'certRow', 'certHint'], ['welcome', 'certHint']);
  const out = await page.finishWelcomeSave('https://fnos.net/', { needsReload: false }, {
    doc,
    selectSection: (id) => { sections.push(id); },
    notice: () => {},
    api: {
      setConfig: async () => ({}),
      setLocalStore: async () => ({}),
      reloadMain: async () => {},
    },
  });
  assert.equal(out.hintShown, false);
  assert.deepEqual(sections, [], '公网地址不得切分页');
  assert.equal(doc.ids.certHint.hidden, true);
  assert.ok(!doc.ids.certRow.classList.contains('needs-cert'), '公网地址不得高亮证书行');
  // 节点必须在真实 HTML 里，否则提示路径静默失效
  assert.ok(HTML.includes('id="certRow"'), '证书行必须有 id（提示要定位它）');
  assert.ok(HTML.includes('id="certHint"'), '证书行必须有行内提示节点');
  const CSS = read('../ui/settings/settings.css');
  assert.ok(CSS.includes('.row.needs-cert'), '高亮必须有样式，否则用户看不到');
  assert.ok(CSS.includes('.row-hint'), '行内提示必须有样式');
});

// ---------- 站点白名单（mods.enabledOrigins，契约 2026-12-09） ----------

/** 只满足「渲染函数静默返回」的最小 doc：所有节点都不存在。 */
const NULL_DOC = { getElementById: () => null };

test('白名单：非法输入拒绝、合法输入归一成 origin', () => {
  // 带路径/查询/大小写/默认端口 → 接受并归一（与宿主 origin() 同语义）
  assert.deepEqual(page.normalizeOriginInput(' https://NAS.LOCAL:5666/app?x=1#y '),
    { ok: true, origin: 'https://nas.local:5666' });
  assert.deepEqual(page.normalizeOriginInput('https://host:443/'), { ok: true, origin: 'https://host' });
  // 非 http(s) / 解析失败 / 空串 → 拒绝（宿主存得进去但永不命中，必须前端拦）
  for (const bad of ['javascript:alert(1)', 'file:///C:/x', 'data:text/html,x', 'not a url', '', '   ']) {
    assert.deepEqual(page.normalizeOriginInput(bad), { ok: false, reason: 'not-http-origin' }, `必须拒绝：${bad}`);
  }
  // userinfo：会生效但会把凭据明文写进 config.json，唯一"会生效却有害"的输入
  assert.deepEqual(page.normalizeOriginInput('https://u:p@host/'), { ok: false, reason: 'has-userinfo' });
  assert.deepEqual(page.normalizeOriginInput('https://@host'), { ok: false, reason: 'has-userinfo' });
  // 大小写去重 / 去空 / 保序；删除大小写不敏感且保留其他项
  assert.deepEqual(page.dedupeOrigins(['HTTPS://A', 'https://a', ' ', null, 'https://b']), ['https://a', 'https://b']);
  assert.deepEqual(page.removeOrigin(['https://a', 'https://b'], 'HTTPS://A'), ['https://b']);
});

test('白名单：强制放行两项渲染但不可删，nasUrl origin 不重复出现在可删项', () => {
  const cfg = {
    shell: { nasUrl: 'https://nas.local:5666/', homeUrl: 'https://fnos.net/' },
    mods: { enabledOrigins: ['https://nas.local:5666', 'https://app.example.com'] },
  };
  const rows = page.originRows(cfg, 'https://app.example.com', null);
  const forced = rows.filter((r) => r.forced);
  assert.deepEqual(forced.map((r) => r.origin), ['https://nas.local:5666', 'https://fnos.net'],
    '桌面地址 + 官网入口两项都必须渲染');
  assert.deepEqual(forced.map((r) => r.label), ['桌面地址', '官网入口']);
  assert.ok(forced.every((r) => r.removable === false), '强制放行不得给「移除」');
  assert.deepEqual(rows.filter((r) => r.removable).map((r) => r.origin), ['https://app.example.com'],
    '宿主并入的 nasUrl origin 不得再出现一条可删项');
  assert.equal(rows.find((r) => r.origin === 'https://app.example.com').active, true, '当前站点要标记');
  // nasUrl 与 homeUrl 相同时只出一行
  assert.deepEqual(
    page.forcedOriginRows({ shell: { nasUrl: 'https://fnos.net', homeUrl: 'https://fnos.net/' } }).map((r) => r.origin),
    ['https://fnos.net']
  );
  // 页面节点与空态文案
  assert.ok(HTML.includes('id="originsList"'), '白名单列表节点必须存在');
  assert.ok(PAGE.includes('除桌面地址外没有额外放行的站点'), '没有可删项时要有空态说明');
});

test('白名单：增/删/清空都发完整数组（整体替换），删除后 adopt 的列表不含该 origin', async () => {
  const calls = [];
  const reloads = [];
  let config = {
    shell: { nasUrl: 'https://nas.local:5666/', homeUrl: 'https://fnos.net/' },
    mods: { enabledOrigins: ['https://a.example', 'https://b.example', 'https://nas.local:5666'] },
    local: {},
    meta: {},
  };
  const apiSpy = {
    setConfig: async (patch) => {
      calls.push(patch);
      config = { ...config, mods: { ...config.mods, enabledOrigins: patch.mods.enabledOrigins } };
      return { config, needsReload: true };
    },
    reloadMain: async () => { reloads.push(true); },
  };
  const deps = { api: apiSpy, notice: () => {}, doc: NULL_DOC };
  page.state.config = config;
  page.state.siteOrigin = 'https://a.example';
  // 删除当前 origin：filter 后整数组写回 —— 不是单条，也不是 null（null 会删掉整个键）
  const next = page.removeOrigin(page.originsBase(config, null), 'https://a.example');
  assert.deepEqual(next, ['https://b.example', 'https://nas.local:5666']);
  assert.equal(await page.commitOrigins(next, deps), true);
  assert.deepEqual(calls, [{ mods: { enabledOrigins: ['https://b.example', 'https://nas.local:5666'] } }],
    'set_config 必须收到完整数组');
  assert.equal(reloads.length, 1, '白名单变更必然 needsReload → 重建一次');
  assert.ok(!page.state.config.mods.enabledOrigins.includes('https://a.example'), '删除后列表不得再有该 origin');
  // 清空：收到 []；宿主并入的 nasUrl origin 仍按强制放行显示
  await page.commitOrigins([], deps);
  assert.deepEqual(calls[1], { mods: { enabledOrigins: [] } }, '清空必须发空数组');
  assert.ok(page.originRows(page.state.config, null, null).some((r) => r.forced && r.origin === 'https://nas.local:5666'),
    '清空后 nasUrl 的 origin 仍要如实显示为强制放行');
  page.state.siteOrigin = null;
});

test('白名单：改动先落草稿并显示重建警告，取消时零 IPC', async () => {
  const calls = [];
  const apiSpy = { setConfig: async (p) => { calls.push(p); return {}; }, reloadMain: async () => {} };
  page.state.config = {
    shell: { nasUrl: '', homeUrl: 'https://fnos.net/' },
    mods: { enabledOrigins: ['https://a.example'] },
    local: {},
    meta: {},
  };
  const deps = { api: apiSpy, doc: NULL_DOC };
  page.setOriginsDraft(['https://a.example', 'https://b.example'], deps);
  assert.deepEqual(page.state.originsDraft, ['https://a.example', 'https://b.example'], '必须先落草稿');
  assert.equal(calls.length, 0, '落草稿不得写盘');
  page.cancelOriginsChange(deps);
  assert.equal(page.state.originsDraft, null, '取消必须丢掉草稿');
  assert.equal(calls.length, 0, '取消不得调用 set_config');
  // 确认条：文案与两个按钮必须在真实 HTML 里，且随草稿出现/消失
  assert.ok(HTML.includes('id="originsPending"'), '重建警告节点必须存在');
  assert.ok(HTML.includes('id="originsCancel"') && HTML.includes('id="originsSave"'), '必须能给「取消」');
  assert.ok(HTML.includes('保存后会重建主窗口，当前所有标签页会关闭'), '重建代价必须写进提示');
  assert.ok(PAGE.includes('pending.hidden = draft == null'), '确认条必须随草稿出现/消失');
  // 删除当前正在访问的站点时，确认条要讲清后果
  const cfg = { shell: { nasUrl: '', homeUrl: 'https://fnos.net/' }, mods: { enabledOrigins: ['https://a.example', 'https://b.example'] } };
  const text = page.originsPendingText(cfg, 'https://a.example', ['https://b.example']);
  assert.ok(text.startsWith(page.ORIGINS_RELOAD_WARNING));
  assert.ok(text.includes('不再注入') && text.includes('回到桌面地址'), '必须说明该站不再注入、重建后回桌面');
  assert.equal(page.originsPendingText(cfg, 'https://a.example', ['https://a.example']), page.ORIGINS_RELOAD_WARNING,
    '没删当前站点时不加那句后果');
});

test('白名单：两套入口共用 commitOrigins，不再各写一套写盘逻辑', () => {
  assert.ok(PAGE.includes('export async function commitOrigins'), '唯一写入口必须存在');
  assert.ok(PAGE.includes('setConfig({ mods: { enabledOrigins: deduped } })'), '整数组写在这里');
  assert.ok(PAGE.includes('await commitOrigins(state.originsDraft)'), '列表的「保存」必须走 commitOrigins');
  assert.ok(PAGE.includes('setOriginsDraft(toggleOrigin('), '开关只落草稿，不自己写盘');
  assert.ok(!PAGE.includes('commitPatch({ mods: { enabledOrigins'), '旧 toggle 直写路径必须删除');
  assert.ok(PAGE.includes('adoptConfig(res.config)'), '写完必须采纳宿主返回值（去重/小写/并入 nasUrl）');
});

// ---------- F-C：连接测试四阶段面板 ----------

test('F-C：TLS 失败时 DNS/TCP 标「通过（隐含）」，HTTP 标「未执行」', () => {
  const rows = page.connectionStages({ ok: false, stage: 'tls', message: 'TLS 握手失败' });
  assert.deepEqual(rows.map((r) => [r.key, r.state]),
    [['dns', 'implied'], ['tcp', 'implied'], ['tls', 'fail'], ['http', 'skipped']]);
  assert.equal(page.CONN_STATE_LABELS[rows[0].state], '通过（隐含）');
  assert.notEqual(rows[0].state, 'skipped', '隐含通过不得渲染成未执行（回归锁）');
  assert.equal(rows[0].note, '未单独探测');
  assert.ok(rows[2].note.includes('自签证书'), '失败阶段要给下一步');
});

test('F-C：成功 / HTTP 失败 / DNS 失败的阶段展开', () => {
  assert.deepEqual(page.connectionStages({ ok: true, stage: 'http', latencyMs: 12 }).map((r) => r.state),
    ['pass', 'pass', 'pass', 'pass']);
  assert.deepEqual(page.connectionStages({ ok: false, stage: 'http' }).map((r) => r.state),
    ['implied', 'implied', 'implied', 'fail']);
  assert.deepEqual(page.connectionStages({ ok: false, stage: 'dns' }).map((r) => r.state),
    ['fail', 'skipped', 'skipped', 'skipped']);
  // 无法归因（timeout / curl / 异常）不猜阶段，四行都「未执行」
  for (const stage of ['timeout', 'curl', 'error']) {
    assert.deepEqual(page.connectionStages({ ok: false, stage }).map((r) => r.state),
      ['skipped', 'skipped', 'skipped', 'skipped'], `${stage} 不得伪造失败阶段`);
  }
});

test('F-C：只显示总耗时，不伪造分阶段耗时；面板节点齐备', () => {
  const rows = page.connectionStages({ ok: false, stage: 'tcp', latencyMs: 321 });
  assert.ok(rows.every((r) => !('ms' in r) && !('latencyMs' in r)), '阶段行不得带耗时字段');
  assert.ok(PAGE.includes('总耗时 ${r.latencyMs} ms'), '面板只显示总耗时');
  assert.ok(!PAGE.includes('stageMs'), '不得出现分阶段耗时字段');
  assert.ok(HTML.includes('data-conn-panel'), '面板节点必须存在');
  for (const stage of ['dns', 'tcp', 'tls', 'http']) {
    assert.ok(HTML.includes(`data-stage="${stage}"`), `缺阶段 ${stage}`);
  }
  assert.ok(PAGE.includes('renderConnectionTest'), '测试连接必须把结果画进面板');
  assert.ok(!PAGE.includes('连接成功：${res.message}'), '旧的 3 秒 toast 必须删掉');
});

// ---------- 生效通道（FE-3）：KEY_CHANNELS 镜像表 + 行内提示 ----------

/**
 * 契约 §2 的 47 行（docs/product/配置生效通道-2026-12-09.md），逐键抄写；
 * 这张期望表是前端镜像的对照物，`page.KEY_CHANNELS` 必须与它逐键一致。
 */
const EXPECTED_CHANNELS = {
  'schemaVersion': 'persisted',
  'mods.enabledOrigins': 'reload',
  'mods.autoEnableSuspectedFnOS': 'next-document',
  'mods.basePresetEnabled': 'now',
  'mods.windowAnimationBlurEnabled': 'now',
  'mods.titlebarStyle': 'now',
  'mods.launchpadStyle': 'now',
  'mods.desktopIconLayoutEnabled': 'now',
  'mods.desktopIconLayoutMode': 'now',
  'mods.desktopIconPerColumn': 'now',
  'mods.desktopIconPerColumnEnabled': 'persisted',
  'mods.launchpadIconScaleEnabled': 'reload',
  'mods.launchpadIconScaleSelectedKeys': 'now',
  'mods.launchpadIconMaskOnlyKeys': 'now',
  'mods.launchpadIconRedrawKeys': 'now',
  'mods.launchpadIconRedrawMap': 'now',
  'mods.brandColor': 'now',
  'mods.fontOverrideEnabled': 'now',
  'mods.fontFamily': 'now',
  'mods.fontMonospaceFamily': 'now',
  'mods.fontWeight': 'now',
  'mods.fontFeatureSettings': 'now',
  'mods.fontFaceName': 'now',
  'mods.fontUrl': 'now',
  'mods.customCodeEnabled': 'now',
  'mods.lockscreenDefaultUsername': 'now',
  'local.customCssCode': 'now',
  'local.customJsCode': 'now',
  'local.loginWallpaperFileName': 'reload',
  'shell.homeUrl': 'reload',
  'shell.nasUrl': 'reload',
  'shell.nasProfiles': 'persisted',
  'shell.injectEnabled': 'reload',
  'shell.closeToTray': 'now',
  'shell.dockAutoHide': 'now',
  'shell.keepAliveMinutes': 'now',
  // 2026-12-10：后台标签自动休眠（扫描线程在启动时按配置起，改值需重启）
  'shell.autoSuspendMinutes': 'next-launch',
  'shell.updateMirrorPrefix': 'now',
  'shell.updateProxy': 'now',
  'shell.ignoreCertificateErrors': 'restart',
  'shell.webviewProxy': 'restart',
  'shell.restoreTabs': 'next-launch',
  'shell.alwaysOnTop': 'now',
  'shell.startMinimized': 'next-launch',
  'shell.globalHotkeyEnabled': 'restart',
  'shell.autoCheckUpdates': 'next-launch',
  'shell.autoStart': 'next-launch',
  'shell.window': 'persisted',
};

test('生效通道：KEY_CHANNELS 覆盖契约 47 键 + 自动休眠，逐键一致', () => {
  assert.equal(Object.keys(page.KEY_CHANNELS).length, 48,
    '必须登记 48 个键（契约 §2 的 47 + 2026-12-10 新增的后台标签自动休眠）');
  assert.deepEqual(page.KEY_CHANNELS, EXPECTED_CHANNELS, '镜像表必须与契约 §2 逐键一致');
  const counts = {};
  for (const ch of Object.values(EXPECTED_CHANNELS)) counts[ch] = (counts[ch] || 0) + 1;
  assert.deepEqual(counts, {
    // next-launch 从 4 变 5：新增的后台标签自动休眠（扫描线程在启动时按配置起）。
    now: 29, reload: 6, restart: 3, 'next-launch': 5, 'next-document': 1, persisted: 4,
  }, '通道计数必须与契约 §2 一致（+ 自动休眠 1 键）');
});

test('生效通道：五类各取真实键，文案与按钮符合契约 §5', () => {
  assert.deepEqual(page.channelHint('shell.dockAutoHide'), { text: '', restart: false }, '即时');
  assert.deepEqual(page.channelHint('shell.homeUrl'), { text: '主窗口将重建', restart: false }, '重建');
  assert.deepEqual(page.channelHint('shell.ignoreCertificateErrors'), { text: '需重启生效', restart: true }, '需重启');
  assert.deepEqual(page.channelHint('shell.startMinimized'), { text: '下次启动生效', restart: false }, '下次启动');
  assert.deepEqual(page.channelHint('mods.autoEnableSuspectedFnOS'), { text: '下次打开页面生效', restart: false }, '下次文档');
  // 仅持久化：也不出徽标
  assert.deepEqual(page.channelHint('shell.nasProfiles'), { text: '', restart: false }, '仅持久化');
  // 未登记的新键：按最保守的 restart 处理，绝不谎称即时
  assert.deepEqual(page.channelHint('shell.notInContractYet'), { text: '需重启生效', restart: true }, '兜底');
});

test('生效通道：now 不出徽标，「立即重启」只对 restart 出现', () => {
  for (const [path, channel] of Object.entries(page.KEY_CHANNELS)) {
    const hint = page.channelHint(path);
    assert.equal(hint.restart, channel === 'restart', `${path} 的按钮与通道不符`);
    assert.equal(hint.text !== '', channel !== 'now' && channel !== 'persisted', `${path} 的徽标与通道不符`);
  }
  // 接线锁：commit 必须走表，restart 档才有按钮，按钮复用 restart_app
  assert.ok(PAGE.includes('showChannelHint(path)'), 'commit 必须走通道提示');
  assert.ok(PAGE.includes('hint.restart'), '按钮必须由表决定');
  assert.ok(PAGE.includes("btn.textContent = '立即重启'"), 'restart 档必须有「立即重启」');
  assert.ok(PAGE.includes('await api.restartApp()'), '「立即重启」必须复用 restart_app');
  // 旧硬编码三元 if 必须删除（契约 L5：重启提示白名单只能有一条来源）
  assert.ok(!PAGE.includes("path === 'shell.ignoreCertificateErrors'"), '证书键不得再硬编码');
  assert.ok(!PAGE.includes("path === 'shell.globalHotkeyEnabled'"), '快捷键键不得再硬编码');
  assert.ok(!PAGE.includes('重启程序后生效'), '旧 toast 文案必须被行内徽标取代');
});

test('生效通道：有控件的键必须登记且不是仅持久化', () => {
  const keys = [...new Set([...HTML.matchAll(/data-patch="([^"]+)"/g)].map((m) => m[1]))];
  assert.equal(keys.length, 36, 'data-patch 应为 36 个键（含后台标签自动休眠）');
  for (const key of keys) {
    assert.ok(page.KEY_CHANNELS[key], `${key} 有控件但没登记通道`);
    assert.notEqual(page.KEY_CHANNELS[key], 'persisted', `${key} 有控件却是仅持久化`);
  }
});

// ---------- F-A：每列图标数跟随布局模式 ----------

test('F-A：每列图标数只对固定模式有意义（纯规则）', () => {
  const adaptive = { mods: { desktopIconLayoutEnabled: true, desktopIconLayoutMode: 'adaptive' } };
  const fixed = { mods: { desktopIconLayoutEnabled: true, desktopIconLayoutMode: 'fixed' } };
  const off = { mods: { desktopIconLayoutEnabled: false, desktopIconLayoutMode: 'fixed' } };
  assert.equal(page.derivedControlReason('mods.desktopIconPerColumn', adaptive), '仅固定模式生效');
  assert.equal(page.derivedControlReason('mods.desktopIconPerColumn', fixed), '');
  assert.equal(page.derivedControlReason('mods.desktopIconPerColumn', off), '桌面图标布局已关闭，仅固定模式生效');
  assert.equal(page.derivedControlReason('mods.titlebarStyle', adaptive), '', '别的键不受影响');
});

test('F-A：自适应模式禁用、切到固定模式立即可用（内容不清空）', () => {
  const input = fakeEl({ 'data-patch': 'mods.desktopIconPerColumn', 'data-kind': 'number' });
  const dom = fakeControlDom([input], fakeEl());
  page.state.configError = false;
  page.state.siteOrigin = null;
  page.state.config = { mods: { desktopIconLayoutEnabled: true, desktopIconLayoutMode: 'adaptive' } };
  page.applyControlStates(dom);
  assert.equal(input.disabled, true, '自适应模式下必须禁用');
  assert.equal(input.getAttribute('aria-disabled'), 'true');
  assert.equal(input.title, '仅固定模式生效');
  page.state.config = { mods: { desktopIconLayoutEnabled: true, desktopIconLayoutMode: 'fixed' } };
  page.applyControlStates(dom);
  assert.equal(input.disabled, false, '切到固定模式后立即可用');
  assert.equal(input.getAttribute('aria-disabled'), null);
  assert.equal(input.title, '', '原因提示要跟着消失');
  page.state.config = { mods: { desktopIconLayoutEnabled: false, desktopIconLayoutMode: 'fixed' } };
  page.applyControlStates(dom);
  assert.equal(input.disabled, true, '布局总开关关掉时同样禁用');
});

test('F-A：说明文案写清「仅固定模式生效」且不静态写死 disabled', () => {
  assert.ok(HTML.includes('仅「固定」布局模式生效'), '行内说明必须写清可见条件');
  assert.ok(!/data-patch="mods\.desktopIconPerColumn"[^>]*\sdisabled/.test(HTML), '禁用态必须由 JS 推导，不能写死在 HTML');
  assert.ok(HTML.includes('id="settingsSearch"'), '页面结构未变');
});

// ---------- F-B：自定义代码随总开关联动 ----------

test('F-B：总开关关闭时两条文本框禁用且内容保留', () => {
  const off = { mods: { customCodeEnabled: false } };
  const on = { mods: { customCodeEnabled: true } };
  assert.equal(page.derivedControlReason('local.customCssCode', off), '需先打开上方「自定义代码」');
  assert.equal(page.derivedControlReason('local.customJsCode', off), '需先打开上方「自定义代码」');
  assert.equal(page.derivedControlReason('local.customCssCode', on), '');
  assert.equal(page.derivedControlReason('local.customJsCode', on), '');
  assert.equal(page.derivedControlReason('mods.customCodeEnabled', off), '', '开关自己不能被禁用');

  const css = fakeEl({ 'data-patch': 'local.customCssCode', 'data-kind': 'textarea' });
  const js = fakeEl({ 'data-patch': 'local.customJsCode', 'data-kind': 'textarea' });
  css.value = 'body{color:red}';
  js.value = 'console.log(1)';
  const dom = fakeControlDom([css, js], fakeEl());
  page.state.config = off;
  page.state.configError = false;
  page.state.siteOrigin = null;
  page.applyControlStates(dom);
  assert.equal(css.disabled, true);
  assert.equal(js.disabled, true);
  assert.equal(css.getAttribute('aria-disabled'), 'true');
  assert.equal(css.title, '需先打开上方「自定义代码」');
  assert.equal(css.value, 'body{color:red}', '禁用不得清空 CSS 内容');
  assert.equal(js.value, 'console.log(1)', '禁用不得清空 JS 内容');

  page.state.config = on;
  page.applyControlStates(dom);
  assert.equal(css.disabled, false, '打开开关后立即可编辑');
  assert.equal(js.disabled, false);
  assert.equal(css.getAttribute('aria-disabled'), null);
  assert.equal(css.title, '', '原因提示要消失');
});

test('F-B：写配置串行，先内容后开关', () => {
  assert.ok(PAGE.includes('let commitChain = Promise.resolve()'), '写配置必须走串行队列');
  assert.ok(PAGE.includes('commitChain.then(run, run)'), '前一条失败也要继续排下一条');
  assert.ok(/async function commitOne\(path, value\)/.test(PAGE), '提交主体抽成 commitOne，队列只负责顺序');
  // textarea 仍是 change（失焦）提交：点击开关前的 blur 会先入队，再排开关那一条
  assert.ok(PAGE.includes("el.addEventListener('change'"), 'textarea 必须失焦提交');
  // 说明文案写清可见条件
  assert.ok(HTML.includes('需先打开上方「自定义代码」才能编辑'), '行内说明必须写清原因');
  assert.ok(!/data-patch="local\.(customCssCode|customJsCode)"[^>]*\sdisabled/.test(HTML), '禁用态由 JS 推导，不能写死在 HTML');
});

// ---------- 完美图标逐项：诚实空态 / 超预算 / 截断元数据 ----------

test('完美图标：没打开过启动台时给引导空态，读取按钮保持可点', async () => {
  page.state.iconItems = null;
  page.state.iconItemsNote = '';
  page.state.iconTruncation = null;
  let t = 0;
  await page.loadIconItems({
    request: async () => {},
    getReport: async () => ({}),
    sleep: async () => { t += 100; },
    now: () => t,
    waitMs: 300,
    pollMs: 0,
  });
  assert.deepEqual(page.state.iconItems, [], '空态必须是 []（能渲染出说明），不是 null');
  assert.ok(page.state.iconItemsNote.includes('先打开一次启动台'), '必须引导用户先打开启动台');
  assert.ok(page.state.iconItemsNote.includes('重试读取'), '文案要指向可重新读取');
  assert.equal(page.state.iconTruncation, null);
  assert.ok(PAGE.includes("setRefreshLabel('重试读取')"), '空态时按钮文案要变成「重试读取」，不能在加载后置灰');
});

test('完美图标：上报超预算时如实给项数与上限，不给出可勾选的部分列表', async () => {
  const report = { type: 'FNOS_GET_LAUNCHPAD_APP_ITEMS', payload: { tooLarge: true, itemCount: 1000 } };
  await page.loadIconItems({
    request: async () => {},
    getReport: async () => ({ appItems: report }),
    sleep: async () => {},
    now: () => 0,
    waitMs: 100,
    pollMs: 0,
  });
  assert.deepEqual(page.state.iconItems, [], '超预算不得显示「前 N 项」让用户勾选');
  assert.ok(page.state.iconItemsNote.includes('共 1000 项'), '必须如实报出项数');
  assert.ok(page.state.iconItemsNote.includes('24000'), '必须报出通道上限');
  assert.ok(page.state.iconItemsNote.includes('总开关仍然可用'), '要说清完美图标总开关仍可用');
});

test('完美图标：宿主带截断元数据时显示「仅加载前 N 项，共 M 项」，条目仍可选', async () => {
  const report = {
    type: 'FNOS_GET_LAUNCHPAD_APP_ITEMS',
    payload: {
      items: [{ key: 'app-a', title: '应用 A' }, { key: 'app-b', title: '应用 B' }],
      truncated: true,
      totalCount: 500,
      shownCount: 2,
      reason: 'channel-budget',
    },
  };
  await page.loadIconItems({
    request: async () => {},
    getReport: async () => ({ appItems: report }),
    sleep: async () => {},
    now: () => 0,
    waitMs: 100,
    pollMs: 0,
  });
  assert.equal(page.state.iconItems.length, 2, '已加载的条目必须可选（不能因为截断就清空）');
  assert.deepEqual(page.state.iconTruncation,
    { truncated: true, totalCount: 500, shownCount: 2, reason: 'channel-budget' });
  assert.ok(PAGE.includes('仅加载前 ${state.iconTruncation.shownCount} 项'), '横幅文案要带已加载项数');
  assert.ok(HTML.includes('id="iconItemsBanner"'), '横幅节点必须存在');
});

// ---------- 纯函数层与 Rust 同义（`settings-pure.js` 拆分后的三条锁） ----------
//
// 这些函数是 Rust 规则的 JS 镜像。此前混在 2100 行的 DOM 文件里，只能靠「读代码」保证
// 两侧不漂移；现在抽到 settings-pure.js（零 DOM / 零 IPC），可以逐条钉住同义关系。

test('Rust 同义 · originOf 与 Url::origin() 同形状（小写 host、保留非默认端口、去尾斜杠与路径）', () => {
  // 与 `url::Url::origin().ascii_serialization()` 的对齐点：
  //   · host 一律小写；· 默认端口（http:80 / https:443）不出现；
  //   · 非默认端口保留；· 不含路径、查询、片段；· 非 http(s) 一律拒绝。
  assert.equal(page.originOf('https://NAS.Example.COM:5666/webui?a=1#x'), 'https://nas.example.com:5666');
  assert.equal(page.originOf('HTTPS://NAS.LOCAL/'), 'https://nas.local');
  assert.equal(page.originOf('http://nas.local:80/x'), 'http://nas.local');
  assert.equal(page.originOf('https://nas.local:443/x'), 'https://nas.local');
  // Rust 侧同样的形状（`Url::parse("https://NAS.Example.COM:5666/webui").origin()`）
  assert.equal(page.originOf('   https://nas.local:5666   '), 'https://nas.local:5666', '必须 trim');
  for (const bad of ['', 'not a url', 'javascript:alert(1)', 'file:///C:/x', 'about:blank', 'chrome-error://chromewebdata/']) {
    assert.equal(page.originOf(bad), '', `必须给空串：${bad}`);
  }
});

test('Rust 同义 · validWebviewProxy 与 validate_webview_proxy 同一组约束', () => {
  // Rust：协议 {http,https,socks5} / 必须有 host / 无 userinfo / path 空或 "/" / 无 query·fragment / 无空白。
  // 逐条对应上面的实现，任何一侧放宽都会让「界面说能用、宿主拒绝」。
  const ok = [
    'http://127.0.0.1:7890', 'https://proxy.corp.example:8443',
    'socks5://127.0.0.1:1080', 'socks5://proxy.local:1080',
    '  http://127.0.0.1:7890  ', '', // 空串 = 不用代理，两侧都合法
  ];
  for (const p of ok) assert.equal(page.validWebviewProxy(p), true, `必须放行：${JSON.stringify(p)}`);
  const bad = [
    'ftp://127.0.0.1:21',        // 协议不在白名单
    'http://user:pw@127.0.0.1',  // 内嵌凭据（WebView2 不支持）
    'http://127.0.0.1:7890/path',// 带路径
    'http://127.0.0.1:7890?a=1', // 带查询
    'http://127.0.0.1:7890#f',   // 带片段
    'http://',                   // 缺 host
    'http//127.0.0.1:7890',      // 不是合法 URL
    'http://127.0.0.1:7890 x',   // 含空白
  ];
  for (const p of bad) assert.equal(page.validWebviewProxy(p), false, `必须拒绝：${JSON.stringify(p)}`);
  // 「只是 "/" 的路径」两侧都接受（Rust 的 `path.is_empty() || path == "/"`）
  assert.equal(page.validWebviewProxy('http://127.0.0.1:7890/'), true);
});

test('Rust 同义 · normalizeNasUrl 与 config::parse_web_url 语义一致（不做协议猜测）', () => {
  // Rust：`Url::parse(trim)` 成功 **且** scheme ∈ {http,https} **且** host 非空。
  // 关键：不补 http://（`nas.local:5666` 在 JS 里会被解析成 scheme=nas.local，必须拒）。
  assert.equal(page.normalizeNasUrl('https://nas.local:5666'), 'https://nas.local:5666/');
  assert.equal(page.normalizeNasUrl('  http://192.168.1.10:5666  '), 'http://192.168.1.10:5666/');
  for (const bad of ['nas.local:5666', 'nas.local', 'ftp://nas.local', 'https://', '', 'javascript:alert(1)']) {
    assert.equal(page.normalizeNasUrl(bad), null, `必须给 null：${bad}`);
  }
  // 与白名单同一形状：`originOf` 是 `normalizeNasUrl` 去掉路径/端口规范化后的结果
  assert.equal(page.originOf(page.normalizeNasUrl('https://NAS.local:5666/a/b')), 'https://nas.local:5666');
});

// ---------- UI-1 / UI-2 / UI-4 机器验收（三轴清单 §2，2026-12-10 补） ----------
//
// 这三条此前只在文档里写了判定标准，没有机器检查——「口径有了、门禁没有」正是
// 文档承诺最容易腐烂的位置。它们都只读源码/字节，不需要浏览器（本机起不了 GUI）。

test('UI-1：:root 之外不得出现 padding/margin/gap/border-radius 的 px 字面量', () => {
  // 刻度的意义是「改一处全站一致」。规则里散一个 7px，这个承诺就是假的。
  // 允许的例外只有两种，都在规范里写明：1px（贴合边框）与 0。
  // 几何派生值（胶囊圆角 = 高的一半、进度条半高）必须走 :root 的具名常量。
  const css = read('../ui/settings/settings.css');
  const rootMatch = css.match(/:root\s*\{[\s\S]*?\n\}/);
  assert.ok(rootMatch, 'settings.css 必须有 :root 块');
  const body = css.slice(0, rootMatch.index) + css.slice(rootMatch.index + rootMatch[0].length);
  const offenders = [];
  body.split('\n').forEach((line, i) => {
    for (const prop of ['padding', 'margin', 'gap', 'border-radius']) {
      // 必须用**双反斜杠**。写成单反斜杠时模板字符串会把 `\b` 变成退格符、`\s` 变成
      // 字面 `s`，正则再也匹配不到任何声明——测试恒绿（0 覆盖，不是「宽松」）。
      // 这个 bug 是 2026-12-10 用变异测试发现的：把 var(--s-hair) 换成 7px 时它没红。
      const m = new RegExp(`\\b${prop}\\s*:\\s*([^;{}]+);`).exec(line);
      if (!m) continue;
      for (const raw of m[1].matchAll(/(\d+(?:\.\d+)?)px/g)) {
        if (Number(raw[1]) !== 1) {
          offenders.push(`行 ${i + 1}: ${prop}: ${m[1].trim()}`);
          break;
        }
      }
    }
  });
  assert.deepEqual(offenders, [], `这些声明用了刻度外的 px 字面量：\n${offenders.join('\n')}`);
});

test('UI-1：:root 里的刻度变量必须是 4 的倍数（具名例外除外）', () => {
  const css = read('../ui/settings/settings.css');
  const root = css.match(/:root\s*\{[\s\S]*?\n\}/)[0];
  const offenders = [];
  for (const m of root.matchAll(/(--[\w-]+)\s*:\s*(\d+)px;/g)) {
    const [, name, value] = m;
    // 具名例外三类，各有理由：
    //   · s-* / r-half / r-switch：几何派生值（贴合缝隙、胶囊半高），规范允许；
    //   · fs-*：字号不是间距刻度（11/12/13 是视觉层级，与 4 的倍数无关）；
    //   · r1..r4 / r-pill：圆角刻度自成一套（6/8/12/16 + 药丸 999），既有设计值。
    if (/^--(s-hair|s-snug|s-tight|s-pill-y|s-pill-x|s-seg-y|s-ctl-x|s-btn-y|r-half|r-switch|fs-|r\d|r-pill$)/.test(name)) continue;
    if (Number(value) % 4 !== 0) offenders.push(`${name}: ${value}px`);
  }
  assert.deepEqual(offenders, [], `刻度量必须是 4 的倍数：${offenders.join(', ')}`);
});

test('UI-2：每张设置卡片都有可读的标题行（card-head 标题 + 一句说明）', () => {
  // 三轴清单 UI-2：卡片首行是「标题 + 说明」，否则同一分页里十几行开关连成一串
  // （通用页曾经 13 行没有分组），用户看不出哪几行是一组。
  //
  // 判定只认结构，不认像素——本机虽然有 GUI，但「标题好不好看」不是机器能判的；
  // 机器能判的是：每张卡片都有标题、标题非空、且说明非空。
  const html = read('../ui/settings/settings.html');
  const cards = [...html.matchAll(/<div class="card"[^>]*>/g)];
  assert.ok(cards.length >= 10, `卡片数异常：${cards.length}`);

  const offenders = [];
  cards.forEach((card, i) => {
    // 卡片内第一个子元素必须是 card-head
    const rest = html.slice(card.index + card[0].length);
    const nextTag = rest.match(/<div class="([^"]+)"/);
    if (!nextTag || !nextTag[1].split(/\s+/).includes('card-head')) {
      offenders.push(`第 ${i + 1} 张卡片首个子元素不是 card-head`);
      return;
    }
    // card-head 内必须有非空标题与说明
    const headBlock = rest.slice(nextTag.index);
    const headEnd = headBlock.indexOf('</div>');
    const headHtml = headBlock.slice(0, headEnd);
    const title = (headHtml.match(/card-head-title">([^<]*)</) || [])[1];
    const desc = (headHtml.match(/card-head-desc">([^<]*)</) || [])[1];
    if (!title || !title.trim()) offenders.push(`第 ${i + 1} 张卡片缺少 card-head-title`);
    if (!desc || !desc.trim()) offenders.push(`第 ${i + 1} 张卡片缺少 card-head-desc`);
  });
  assert.deepEqual(offenders, [], offenders.join('\n'));
});

test('UI-2：card-head 样式走令牌（没有新增 px / 颜色字面量）', () => {
  // 新加的样式必须守同一条 UI-1/UI-4 纪律——不然「补 UI-2」会顺手把刻度弄坏。
  // UI-1 / UI-4 的全量扫描已经覆盖了，这里额外钉住 card-head 的三条关键属性存在，
  // 防止有人为了「看起来更明显」直接写死颜色。
  const css = read('../ui/settings/settings.css');
  const block = css.match(/\.card-head\s*\{[^}]*\}/);
  assert.ok(block, 'settings.css 必须有 .card-head 规则');
  assert.ok(/\.card-head-title\s*\{/.test(css), '必须有 .card-head-title 规则');
  assert.ok(/\.card-head-desc\s*\{/.test(css), '必须有 .card-head-desc 规则');
});

test('UI-3：禁用控件把原因写成行内可见提示并用 aria-describedby 关联', () => {
  // 三轴清单 UI-3：禁用态必须说清「为什么」。原先只写 title（鼠标悬停才出现），
  // 键盘用户与读屏软件都拿不到原因。现在要求：
  //   · 在控件所在 .row 里渲染 .row-hint（行内可见）；
  //   · 用 aria-describedby 指过去（读屏能念）；
  //   · 解除禁用时清干净（不留孤儿节点 / 悬空 id）。
  const page = read('../ui/settings/settings-page.js');
  // 切片必须精确到函数体结束——从函数名切到文件末尾会把后面的
  // `main.querySelector('.row-hint.channel')`（白名单提示，作者手写）也算进来，
  // 造成「实现是对的、断言却报错」的假失败。
  const sliceFn = (src, name) => {
    const i = src.indexOf(`function ${name}`);
    assert.ok(i >= 0, `找不到 ${name}`);
    // 从 i 开始做花括号配平，取到配平为止
    let depth = 0, started = false;
    for (let j = i; j < src.length; j += 1) {
      if (src[j] === '{') { depth += 1; started = true; } else if (src[j] === '}') {
        depth -= 1;
        if (started && depth === 0) return src.slice(i, j + 1);
      }
    }
    assert.fail(`${name} 花括号不配平`);
  };
  const mark = sliceFn(page, 'markConfigDisabled');
  const unmark = sliceFn(page, 'unmarkConfigDisabled');
  assert.ok(mark.includes("createElement('p')"), '必须真的创建行内提示节点');
  assert.ok(mark.includes("'row-hint'"), '行内提示必须复用 .row-hint 样式');
  // 必须是**设置**（setAttribute），不是只读（getAttribute）——只读不算关联。
  assert.ok(mark.includes("setAttribute('aria-describedby'"),
    '必须真的写入 aria-describedby（只有 getAttribute 读它不算）');
  assert.ok(mark.includes('data-control-reason-for'), '插入的节点必须可识别（便于精确清理）');
  assert.ok(unmark.includes('remove()'), '解除禁用必须删除行内提示');
  assert.ok(unmark.includes('aria-describedby'), '解除时必须摘掉 aria-describedby');
  // 只动自己的节点：不能 querySelector 到作者手写的 .row-hint 去删
  assert.ok(!/querySelector\(['"]\.row-hint/.test(unmark),
    '解除时不得按 .row-hint 泛匹配（会误删作者手写的提示）');
});

test('UI-5：四类缺环控件都有 :focus-visible 焦点环', () => {
  // 三轴清单 UI-5：所有可交互元素都要有可见焦点环。原先只有 nav-item / switch /
  // btn / link-btn 四类；input / textarea(.input.code) / segmented / swatch 只有
  // `.input:focus` 的边框变色（1px 变色在深底上几乎看不见）。
  const css = read('../ui/settings/settings.css');
  const ring = css.match(/[^}]*:focus-visible[^{]*\{[^}]*outline:[^}]*\}/g) || [];
  const joined = ring.join('\n');
  for (const sel of ['.input:focus-visible', '.input.code:focus-visible',
                     '.segmented button:focus-visible', '.swatch:focus-visible',
                     '.swatch-custom:focus-visible']) {
    assert.ok(joined.includes(sel), `缺少焦点环：${sel}`);
  }
  // 焦点环必须「2px + solid + accent」三者齐全。只测 outline 关键字存在不够：
  // `outline: 1px solid var(--line)` 也含 outline，但那是几乎看不见的淡环。
  for (const decl of joined.match(/outline:\s*[^;]+;/g) || []) {
    assert.match(decl, /outline:\s*2px\s+solid\s+var\(--accent\)/,
      `焦点环必须是 2px solid var(--accent)，实为：${decl.trim()}`);
  }
});

test('UI-4：:root 之外不得出现颜色字面量（hex / rgb / hsl）', () => {
  // 规范：颜色只在 :root 定义，正文对比度才有唯一的调整点。
  // 这条与 UI-1 是一对——一个是颜色，一个是尺寸。
  const css = read('../ui/settings/settings.css');
  const root = css.match(/:root\s*\{[\s\S]*?\n\}/)[0];
  const body = css.replace(root, '');
  const offenders = [];
  body.split('\n').forEach((line, i) => {
    // 跳过纯注释行（说明文字里可能提到色值）
    if (/^\s*(\/\*|\*)/.test(line)) return;
    const m = /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(/.exec(line);
    if (m) offenders.push(`行 ${i + 1}: ${m[0]}`);
  });
  assert.deepEqual(offenders, [], `:root 之外出现颜色字面量：${offenders.join(', ')}`);
});

// ---------- 账号管理（2026-12-10 用户要求「登录过的账号要保存好」） ----------

test('账号：地址簿项带 account 字段，且只记名字不存密码', () => {
  const page = read('../ui/settings/settings-page.js');
  const html = read('../ui/settings/settings.html');
  const rust = read('../src-tauri/src/config.rs');

  // Rust 侧：NasProfile 必须有 account 字段（camelCase 序列化）
  assert.match(rust, /pub struct NasProfile\s*\{[\s\S]*?pub account: String,/,
    'NasProfile 必须带 account 字段');
  // 落盘前必须净化（截断 64 + 去控制字符），不能把任意长度的页面文本写进配置
  assert.match(rust, /\.chars\(\)\s*\.map\(\|c\| if c\.is_control\(\)/,
    'account 必须去掉控制字符');
  // 必须**真的**是 64：只查 take( 存在的话，改成 take(9999) 也能过（变异测试确认过）。
  assert.match(rust, /take\(64\)/, 'account 必须在 sanitize 里截断到 64');
  assert.ok(!/take\(9999\)|take\(usize::MAX\)|take\(999999\)/.test(rust),
    'account 不得放宽截断上限');
  // **绝不能有 password 字段**
  assert.ok(!/pub (password|passwd|credential|token): String/.test(rust),
    'NasProfile / Config 不得保存任何密码或凭据字段');

  // 前端：列表里显示「上次登录」，没有时给明确空态
  assert.ok(page.includes('上次登录：'), '列表必须显示上次登录的账号名');
  assert.ok(page.includes('还没登录过'), '没有账号时必须给空态而不是留白');
  // 编辑入口存在
  assert.ok(page.includes('editProfileAccount'), '必须有编辑账号的入口');
  assert.ok(page.includes("acctBtn.textContent = '账号'"), '入口文案必须是「账号」');
  // 说明「只保存名字」——这是安全承诺的一部分，必须在 UI 上可见
  assert.ok(page.includes('只保存名字，不保存密码'),
    'UI 必须明说只存账号名，不存密码');
  // 地址簿卡片要在设置页里（通用分页）
  assert.ok(html.includes('NAS 地址簿'), '地址簿卡片必须在设置页里');
});

test('账号：编辑账号不依赖 prompt 也能安全降级', () => {
  const page = read('../ui/settings/settings-page.js');
  // 单测环境 / 极简宿主没有 window.prompt —— 必须显式判空并如实提示，
  // 不能直接调（会抛 ReferenceError，把整个点击流程打断）
  assert.ok(page.includes("typeof window.prompt === 'function'"),
    '必须先判断 prompt 是否可用');
  assert.ok(page.includes('当前环境不支持输入框'),
    '没有 prompt 时必须给明确提示，不能静默失败');
});

test('账号：saveNasProfiles 走 set_config，不新增 IPC', () => {
  const page = read('../ui/settings/settings-page.js');
  const fn = page.slice(page.indexOf('async function saveNasProfiles'));
  const body = fn.slice(0, fn.indexOf('\n}'));
  assert.ok(body.includes('api.setConfig'), '必须走已有的 set_config');
  assert.ok(body.includes('shell: { nasProfiles: profiles }'),
    '必须写 shell.nasProfiles（不新增配置段）');
  assert.ok(body.includes('adoptConfig'),
    '必须采纳 set_config 的返回值（显示值 = 生效值）');
});

test('自定义代码上限：UTF-8 字节数（不是 length）、边界精确、页面真的自查', () => {
  // 「字节」不是「字符」：上限由 Rust 的 `str::len()`（UTF-8 字节）判，
  // 若前端用 String.length 自查，中文写多时会出现「页面放行、宿主拒绝」。
  assert.equal(page.utf8ByteLength('abc'), 3);
  assert.equal(page.utf8ByteLength('汉'), 3);
  assert.equal(page.utf8ByteLength('🚀'), 4);
  assert.equal(page.utf8ByteLength(''), 0);
  assert.equal(page.utf8ByteLength(null), 0);
  assert.equal(page.utf8ByteLength(undefined), 0);
  // 这条防的是「两者等价」的错误前提：'汉汉' 的 length 是 2，字节数是 6。
  assert.equal('汉汉'.length, 2);
  assert.equal(page.utf8ByteLength('汉汉'), 6);

  // 边界：恰好等于上限通过（与 Rust 的 `len() > MAX` 同义），多 1 字节才拒绝
  assert.equal(page.customCodeTooLarge('x'.repeat(1024), 1024), false);
  assert.equal(page.customCodeTooLarge('x'.repeat(1025), 1024), true);
  assert.equal(page.customCodeTooLarge('汉'.repeat(400), 1024), true, '中文按 3 字节算（1200 > 1024）');
  // 宿主没下发上限（老版本 / 未取到配置）时一律放行：真正的收口是 Rust 的 set_config
  assert.equal(page.customCodeTooLarge('x'.repeat(9999), 0), false);
  assert.equal(page.customCodeTooLarge('x'.repeat(9999), undefined), false);
  assert.equal(page.customCodeTooLarge('x'.repeat(9999), ''), false);

  // 只有这两个键查上限，别的 textarea（没有 key）不受影响
  assert.deepEqual(page.CUSTOM_CODE_PATHS, ['local.customCssCode', 'local.customJsCode']);
  assert.equal(page.isCustomCodePath('local.customCssCode'), true);
  assert.equal(page.isCustomCodePath('local.customJsCode'), true);
  assert.equal(page.isCustomCodePath('local.loginWallpaperFileName'), false);
  assert.equal(page.isCustomCodePath(''), false);

  // 纯函数再对，页面不调用也不生效：提交前必须自查，且上限必须来自宿主下发值
  assert.ok(PAGE.includes('customCodeTooLarge(value, maxCode)'), '提交前必须自查上限');
  assert.ok(PAGE.includes('meta.maxCustomCodeBytes'), '上限必须读宿主 meta，不得在页面里写死');

  // 跨语言锁：Rust 侧的常量与唯一收口点
  const rustConfig = read('../src-tauri/src/config.rs');
  const rustCommands = read('../src-tauri/src/commands.rs');
  assert.ok(
    rustConfig.includes('pub const MAX_CUSTOM_CODE_BYTES: usize = 256 * 1024;'),
    'Rust 上限常量（页面与宿主的唯一来源）'
  );
  assert.ok(rustConfig.includes('pub fn oversized_custom_code'), '超限判据必须是纯函数（可单测）');
  assert.ok(
    rustCommands.includes('config::oversized_custom_code(&next)'),
    'set_config 必须在写盘前调用同一个判据'
  );
});
