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
  const outside = CSS.replace(root[0], '');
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

test('生效通道：KEY_CHANNELS 覆盖契约 47 键，逐键一致', () => {
  assert.equal(Object.keys(page.KEY_CHANNELS).length, 47, '必须登记 47 个键');
  assert.deepEqual(page.KEY_CHANNELS, EXPECTED_CHANNELS, '镜像表必须与契约 §2 逐键一致');
  const counts = {};
  for (const ch of Object.values(EXPECTED_CHANNELS)) counts[ch] = (counts[ch] || 0) + 1;
  assert.deepEqual(counts, {
    now: 29, reload: 6, restart: 3, 'next-launch': 4, 'next-document': 1, persisted: 4,
  }, '通道计数必须与契约 §2 一致');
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
  assert.equal(keys.length, 35, 'data-patch 应仍是 35 个键');
  for (const key of keys) {
    assert.ok(page.KEY_CHANNELS[key], `${key} 有控件但没登记通道`);
    assert.notEqual(page.KEY_CHANNELS[key], 'persisted', `${key} 有控件却是仅持久化`);
  }
});
