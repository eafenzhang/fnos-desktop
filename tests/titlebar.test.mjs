// titlebar.js（T14d 修复轮 5）的行为契约：**标签页合并到标题栏**——一行之内最左品牌图标
// （点击回到桌面标签）、然后标签、右边 Windows 系统默认观感的 ─ □ ×；状态由宿主单向
// 推送（__FNOS_TABS_SET__ / __FNOS_WIN_MAX_SET__），渲染幂等；点击按 data-action 翻译
// 成 invoke；fnOS 主页标签无关闭按钮。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const TB_JS = readFileSync(new URL('../ui/settings/titlebar.js', import.meta.url), 'utf8');
const TB_HTML = readFileSync(new URL('../ui/settings/titlebar.html', import.meta.url), 'utf8');
const TB_CSS = readFileSync(new URL('../ui/settings/titlebar.css', import.meta.url), 'utf8');

/** 最小假 DOM：容器 + 事件收集。够 render/renderControls/onClick 跑真实源码。 */
function fakeTitlebar() {
  const events = [];
  const el = (tag, cls) => ({
    tagName: tag.toUpperCase(),
    className: cls || '',
    dataset: {},
    children: [],
    title: '',
    style: {},
    attributes: {},
    appendChild(child) { this.children.push(child); },
    setAttribute(k, v) { this.attributes[k] = v; },
    contains(node) {
      if (this === node) return true;
      return this.children.some((c) => (c.contains ? c.contains(node) : c === node));
    },
    addEventListener(type, fn) {
      events.push([type, fn]);
      (this._listeners ||= {})[type] = fn;
    },
    scrollIntoView(opts) { this._scrolled = opts || {}; },
    // 真实 DOM 语义：置空 textContent 会清掉所有子节点（render 靠它做幂等）
    set textContent(v) { if (v === '') this.children.length = 0; this._text = v; },
    get textContent() { return this._text || ''; },
  });
  const bar = el('div', 'titlebar');
  const badge = el('button', 'update-badge');
  badge.hidden = true;
  const newTab = el('button', 'new-tab');
  const toast = el('div', 'tab-toast');
  toast.hidden = true;
  const doc = {
    _els: {
      titlebar: bar,
      tabs: el('div', 'tabs'),
      controls: el('div', 'controls'),
      newTab,
      tabToast: toast,
      updateBadge: badge,
    },
    body: el('body'),
    getElementById(id) { return this._els[id] || null; },
    createElement(tag) { return el(tag); },
    createElementNS(_ns, tag) { return el(tag); },
    _listeners: {},
    addEventListener(type, fn) { this._listeners[type] = fn; },
  };
  doc.body.classList = {
    _set: new Set(),
    toggle(c, on) { on === false ? this._set.delete(c) : this._set.add(c); },
    contains(c) { return this._set.has(c); },
  };
  return { doc, bar, events };
}

function loadTitlebar(doc) {
  const win = {
    document: doc,
    _invokes: [],
    setTimeout(fn) { win._toastTimer = fn; return 1; },
    clearTimeout() {},
    __TAURI_INTERNALS__: {
      invoke(cmd, args) { win._invokes.push([cmd, args]); },
    },
  };
  win.window = win;
  const fn = new Function('window', TB_JS + '\nreturn window;');
  return fn(win);
}

test('渲染：main 合并为最左「桌面」元素（品牌图标 + NAS 名称），外部标签随后', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  assert.equal(typeof w.__FNOS_TABS_SET__, 'function', '推送口必须在（宿主 eval 调它）');
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'main', title: 'MiniNas - 飞牛 fnOS', active: true, canClose: false },
      { id: 'tab-1', title: 'hermes-studio', active: false, canClose: true },
    ],
  });
  const kids = doc.getElementById('tabs').children;
  assert.equal(kids.length, 2, 'main 合并成桌面元素 + 1 个外部标签');
  const home = kids[0];
  assert.ok(home.className.includes('home') && home.className.includes('active'), '桌面元素在桌面标签激活时高亮');
  assert.equal(home.dataset.tabId, 'main');
  assert.equal(home.dataset.action, 'switch', '点击桌面元素 = 切回桌面标签');
  const img = home.children.find((c) => c.tagName === 'IMG');
  assert.ok(img && img.src.includes('icons/icon16.png'), '桌面元素带 fnOS 品牌图标');
  const name = home.children.find((c) => c.className === 'home-name');
  assert.equal(name.textContent, 'MiniNas', 'NAS 名称 = 页面标题剥掉「- 飞牛 fnOS」后缀');
  assert.ok(!home.children.some((c) => c.className === 'tab-close'), '桌面元素不可关闭');
  assert.equal(home.attributes.role, 'tab');
  assert.equal(home.attributes['aria-selected'], 'true');
  // 外部标签照旧渲染在桌面元素之后
  const tab = kids[1];
  assert.equal(tab.dataset.tabId, 'tab-1');
  assert.ok(tab.className.includes('tab') && !tab.className.includes('active'));
  assert.ok(tab.children.some((c) => c.className === 'tab-close'));
  assert.equal(tab.attributes.role, 'tab');
  assert.equal(tab.attributes['aria-selected'], 'false');
  const closeBtn = tab.children.find((c) => c.className === 'tab-close');
  assert.equal(closeBtn.attributes['aria-label'], '关闭标签页：hermes-studio');
  // 再推一次：幂等（不叠加）
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'main', title: 'MiniNas - 飞牛 fnOS', active: true, canClose: false },
      { id: 'tab-1', title: 'hermes-studio', active: false, canClose: true },
    ],
  });
  assert.equal(doc.getElementById('tabs').children.length, 2);
  // 仅标题变化：原地更新，不替换节点（否则点击会被打断）
  const firstTabNode = doc.getElementById('tabs').children[1];
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'main', title: 'MiniNas - 飞牛 fnOS', active: true, canClose: false },
      { id: 'tab-1', title: 'hermes-2', active: false, canClose: true },
    ],
  });
  assert.equal(doc.getElementById('tabs').children[1], firstTabNode, '标题变化不得替换节点');
  assert.equal(
    firstTabNode.children.find((c) => c.className === 'tab-title').textContent,
    'hermes-2',
    '原地更新标题文本'
  );
  assert.equal(firstTabNode.attributes['aria-selected'], 'false');
});

test('用户参考图样式：平铺标签、激活蓝色、首页固定最左不可关、+ 前有 1px 分隔线', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  // 故意把 main 排在中间，并给 main 也写 canClose=true：渲染必须纠正
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'tab-9', title: 'app', active: false, canClose: true },
      { id: 'main', title: 'MiniNas - 飞牛 fnOS', active: false, canClose: true },
      { id: 'tab-10', title: 'app2', active: true, canClose: true },
    ],
  });
  const kids = doc.getElementById('tabs').children;
  assert.equal(kids[0].dataset.tabId, 'main', '首页永远固定在最左（与推送顺序无关）');
  assert.equal(kids.length, 3, 'main 只渲染一次，外部标签顺序保持');
  assert.ok(!kids[0].children.some((c) => c.className === 'tab-close'),
    '首页不可关闭（即使推送里写了 canClose=true）');
  assert.ok(kids[2].className.includes('active'), '激活态照旧按宿主推送渲染');
  // 样式：激活 = 蓝色文字、无胶囊底；+ 左侧有 1px 整高分隔线
  assert.ok(TB_CSS.includes('--accent: #3773f5;'), '激活色 = 参考图蓝色');
  assert.ok(/\.tab\.active \{ color: var\(--accent\); \}/.test(TB_CSS), '激活标签必须蓝色文字');
  assert.ok(!/\.tab\.active \{[^}]*background/.test(TB_CSS), '激活标签不得有胶囊底');
  assert.ok(TB_HTML.includes('class="bar-sep"'), 'HTML 必须有 + 左侧分隔线');
  assert.ok(/\.bar-sep \{[^}]*width: 1px;[^}]*align-self: stretch;/.test(TB_CSS),
    '分隔线必须 1px 整高');
});

test('nasName：剥「- 飞牛 fnOS」后缀；剥不出原样；空回退 fnOS', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  const nasName = w.__FNOS_TITLEBAR__.nasName;
  assert.equal(nasName('MiniNas - 飞牛 fnOS'), 'MiniNas');
  assert.equal(nasName('FN Connect 远程访问 - 飞牛 fnOS'), 'FN Connect 远程访问');
  assert.equal(nasName('MiniNas'), 'MiniNas', '没有后缀就原样用');
  assert.equal(nasName(''), 'fnOS', '空标题回退 fnOS');
});

test('品牌图标：点击回桌面标签（main），不新开也不重载', () => {
  // HTML 里不再有独立 brand 按钮——桌面元素由 render 从 main 标签合并生成
  assert.ok(!TB_HTML.includes('id="brand"'), '不得再有独立品牌按钮（已与 main 合并）');
  assert.ok(TB_JS.includes("icons/icon16.png"), '品牌图标用 frontendDist 里的 16px fnOS 图标');
  assert.ok(TB_JS.includes("action === 'home'") && TB_JS.includes("invoke('tab_switch', { label: 'main' })"),
    'home 动作必须切回 main 标签（保留通用动作分支）');
});

test('窗口控制：系统图标字体的 ─ □ ×（46px 整高），点击翻译成窗口命令', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  w.__FNOS_TITLEBAR__.renderControls();
  const controls = doc.getElementById('controls').children;
  assert.deepEqual(controls.map((b) => b.dataset.action), ['fullscreen', 'minimize', 'maximize', 'close']);
  assert.equal(controls[0].className, 'win-btn fullscreen');
  assert.equal(controls[0].attributes['aria-label'], '全屏');
  assert.equal(controls[1].attributes['aria-label'], '最小化');
  assert.equal(controls[2].attributes['aria-label'], '最大化');
  assert.equal(controls[3].attributes['aria-label'], '关闭');
  assert.equal(controls[1].className, 'win-btn');
  assert.equal(controls[2].className, 'win-btn maximize');
  assert.equal(controls[3].className, 'win-btn close', '关闭钮必须带 close class（悬停红）');
  // 最小化/最大化/关闭仍是 Segoe 字形；全屏按钮改用用户参考图的四角括号 SVG。
  assert.equal(controls[1].textContent.codePointAt(0), 0xe921, '最小化 = U+E921');
  assert.equal(controls[2].textContent.codePointAt(0), 0xe922, '最大化 = U+E922');
  assert.equal(controls[3].textContent.codePointAt(0), 0xe8bb, '关闭 = U+E8BB');
  assert.equal(controls[0].dataset.fsState, 'enter', '全屏按钮初始为进入态');
  const enterSvg = controls[0].children.find((c) => c.tagName === 'SVG');
  assert.ok(enterSvg, '全屏按钮必须是 inline SVG（四角括号参考图）');
  assert.equal(enterSvg.children.length, 4, '四角括号 = 4 段 L 形路径');
  // 最大化 ↔ 还原字形切换（宿主 __FNOS_WIN_MAX_SET__ 推送状态）
  w.__FNOS_TITLEBAR__.setMaxState(true);
  assert.equal(controls[2].textContent.codePointAt(0), 0xe923, '最大化状态下按钮 = U+E923（还原）');
  assert.equal(controls[2].title, '还原');
  w.__FNOS_WIN_MAX_SET__(false);
  assert.equal(controls[2].textContent.codePointAt(0), 0xe922, '还原后回到 U+E922');
  // 全屏 ↔ 退出全屏图标切换（宿主 __FNOS_WIN_FULLSCREEN_SET__ 推送状态）
  w.__FNOS_WIN_FULLSCREEN_SET__(true);
  assert.equal(controls[0].dataset.fsState, 'exit', '全屏状态切到退出图标');
  assert.ok(controls[0].title.includes('退出全屏'));
  assert.equal(controls[0].attributes['aria-label'], '退出全屏（Esc）');
  assert.ok(controls[0].children.some((c) => c.tagName === 'SVG'), '退出态仍是四角括号 SVG');
  assert.equal(controls[1].disabled, true, '全屏下最小化必须禁用（任务栏被藏起来）');
  assert.equal(controls[2].disabled, true, '全屏下最大化必须禁用（会 toggle 退出全屏）');
  w.__FNOS_TITLEBAR__.setFullscreenState(false);
  assert.equal(controls[0].dataset.fsState, 'enter', '退出后回到进入图标');
  assert.equal(controls[1].disabled, false, '退出全屏后恢复最小化');
  assert.equal(controls[2].disabled, false, '退出全屏后恢复最大化');
  // 源码级：三条窗口命令 + 全屏命令
  for (const cmd of ['plugin:window|minimize', 'plugin:window|toggle_maximize', 'plugin:window|close']) {
    assert.ok(TB_JS.includes(`invoke('${cmd}')`), `缺少窗口命令：${cmd}`);
  }
  assert.ok(TB_JS.includes("invoke('set_fullscreen', { value: !fullscreenOn })"),
    '全屏按钮必须调用宿主 set_fullscreen 命令');
});

test('标签溢出：激活标签滚入可见区；标题栏内 Ctrl+T/W/Tab 可用', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  const tabs = [{ id: 'main', title: 'MiniNas', active: false, canClose: false }];
  for (let i = 1; i < 10; i++) {
    tabs.push({ id: 'tab-' + i, title: 'app ' + i, active: i === 8, canClose: true });
  }
  w.__FNOS_TABS_SET__({ tabs });
  const host = doc.getElementById('tabs');
  const active = host.children.find((c) => String(c.className).split(/\s+/).includes('active'));
  assert.ok(active, '必须有激活标签');
  assert.ok(active._scrolled, '激活标签必须滚入可见区');
  const mk = (over) => ({
    key: 'Tab', ctrlKey: true, shiftKey: false, altKey: false, metaKey: false,
    repeat: false, prevented: false,
    preventDefault() { this.prevented = true; },
    ...over,
  });
  let ev = mk({});
  doc._listeners.keydown(ev);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_switch', { label: 'tab-9' }],
    'Ctrl+Tab 必须切到下一个标签');
  assert.equal(ev.prevented, true);
  ev = mk({ shiftKey: true });
  doc._listeners.keydown(ev);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_switch', { label: 'tab-7' }],
    'Ctrl+Shift+Tab 必须切到上一个标签');
  ev = mk({ key: 'w' });
  doc._listeners.keydown(ev);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_close', { label: 'tab-8' }],
    'Ctrl+W 必须关闭当前标签');
  ev = mk({ key: 't' });
  doc._listeners.keydown(ev);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_new', undefined],
    'Ctrl+T 必须新开标签');
  ev = mk({ key: 't', shiftKey: true });
  doc._listeners.keydown(ev);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_reopen', undefined],
    'Ctrl+Shift+T 必须恢复最近关闭的标签');
});

test('标签状态：加载转圈 / 休眠标记 / 上限时禁用「+」/ 短提示', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  w.__FNOS_TABS_SET__({
    atLimit: true,
    tabs: [
      { id: 'main', title: 'MiniNas', active: false, canClose: false },
      { id: 'tab-1', title: 'App', active: true, canClose: true, loading: true },
      { id: 'tab-2', title: 'Reader', active: false, canClose: true, suspended: true },
    ],
  });
  const host = doc.getElementById('tabs');
  const loading = host.children.find((c) => c.dataset.tabId === 'tab-1');
  const sleeping = host.children.find((c) => c.dataset.tabId === 'tab-2');
  assert.ok(loading.className.includes('loading'), '正在加载的标签必须有 loading 类（显示转圈）');
  assert.ok(loading.children.some((c) => c.className === 'tab-spinner'), '转圈节点常驻');
  assert.ok(sleeping.className.includes('suspended'), '休眠标签必须有 suspended 类（变暗 + 月亮）');
  assert.ok(sleeping.children.some((c) => c.className === 'tab-sleep'), '休眠标记常驻');
  assert.ok(sleeping.title.includes('已休眠'), '休眠标签的 tooltip 要说明状态');
  const plus = doc.getElementById('newTab');
  assert.equal(plus.disabled, true, '达到上限时「+」必须禁用（否则点了必然失败）');
  assert.ok(plus.title.includes('上限'));
  // 宿主补推上限解除后恢复
  w.__FNOS_TABS_SET__({
    atLimit: false,
    tabs: [{ id: 'main', title: 'MiniNas', active: true, canClose: false }],
  });
  assert.equal(plus.disabled, false, '上限解除后「+」恢复');
  // 短提示：原生菜单动作结果 / invoke 失败共用
  w.__FNOS_TOAST__('没有可恢复的标签页', 'error');
  const toast = doc.getElementById('tabToast');
  assert.equal(toast.hidden, false);
  assert.equal(toast.textContent, '没有可恢复的标签页');
  assert.ok(toast.className.includes('tab-toast'));
  w.__FNOS_TOAST__('地址已复制', 'ok');
  assert.ok(toast.className.includes('ok'), '成功提示用 ok 样式');
  // 样式契约
  assert.ok(TB_CSS.includes('.tab-spinner') && TB_CSS.includes('fnos-tab-spin'), '转圈必须有样式');
  assert.ok(TB_CSS.includes('.tab.suspended') && TB_CSS.includes('.tab-sleep'), '休眠态必须有样式');
  assert.ok(TB_CSS.includes('.new-tab:disabled'), '「+」禁用态必须有样式');
  assert.ok(TB_CSS.includes('.tab-toast'), '短提示必须有样式（且落在 32px 栏内）');
});

test('中键关闭 / 标签右键菜单 / 「新版本」徽标', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'main', title: 'MiniNas', active: false, canClose: false, url: 'https://nas.example/' },
      { id: 'tab-1', title: 'App', active: true, canClose: true, url: 'https://app.example/x' },
    ],
  });
  const host = doc.getElementById('tabs');
  const tab = host.children.find((c) => c.dataset.tabId === 'tab-1');
  assert.equal(tab.dataset.url, 'https://app.example/x', 'URL 必须随标签状态下发（复制地址用）');

  // 中键关闭
  const ev = { button: 1, target: tab, prevented: false, preventDefault() { this.prevented = true; } };
  doc._listeners.auxclick(ev);
  assert.equal(ev.prevented, true);
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['tab_close', { label: 'tab-1' }]);
  // 桌面标签中键不关
  const before = w._invokes.length;
  doc._listeners.auxclick({ button: 1, target: host.children.find((c) => c.dataset.tabId === 'main') });
  assert.equal(w._invokes.length, before, 'main 不可关闭');

  // 右键：交给宿主弹原生菜单（只传标签 + 坐标；HTML 菜单会被 32px 的 Webview 裁掉）
  doc._listeners.contextmenu({
    target: tab, clientX: 10, clientY: 20, preventDefault() {},
  });
  assert.deepEqual(w._invokes[w._invokes.length - 1],
    ['open_tab_menu', { label: 'tab-1', x: 10, y: 20 }]);
  // 右键标签条空白处：label = null（原生菜单只保留「重新打开关闭的标签页」）
  doc._listeners.contextmenu({
    target: host, clientX: 88, clientY: 9, preventDefault() {},
  });
  assert.deepEqual(w._invokes[w._invokes.length - 1],
    ['open_tab_menu', { label: null, x: 88, y: 9 }]);
  assert.ok(!TB_HTML.includes('tab-menu'), '标题栏里不得再有会被裁剪的 HTML 菜单');

  // 「新版本」徽标
  w.__FNOS_UPDATE_SET__({ available: true, version: 'v9.9.9' });
  const badge = doc.getElementById('updateBadge');
  assert.equal(badge.hidden, false);
  assert.ok(badge.title.includes('v9.9.9'));
  badge._listeners.click({ target: badge });
  assert.deepEqual(w._invokes[w._invokes.length - 1], ['open_settings_window', undefined]);
  w.__FNOS_UPDATE_SET__({ available: false });
  assert.equal(badge.hidden, true);
});

test('点击分发：标签切换 / 关闭 / 新建都带上正确的命令与参数', () => {
  const { doc } = fakeTitlebar();
  const w = loadTitlebar(doc);
  w.__FNOS_TABS_SET__({
    tabs: [
      { id: 'main', title: 'MiniNas', active: true, canClose: false },
      { id: 'tab-3', title: 'hermes', active: false, canClose: true },
    ],
  });
  const tabs = doc.getElementById('tabs').children;
  assert.equal(tabs[1].dataset.action, 'switch');
  const closeBtn = tabs[1].children.find((c) => c.className === 'tab-close');
  assert.equal(closeBtn.dataset.action, 'close');
  assert.equal(closeBtn.dataset.tabId, 'tab-3');
  // 源码级：点击翻译的命令名与参数键
  assert.ok(TB_JS.includes("invoke('tab_switch', { label: tabId })"), '切换带 label');
  assert.ok(TB_JS.includes("invoke('tab_close', { label: el.dataset.tabId })"),
    '关闭带 label（关的是那个标签）');
  assert.ok(TB_JS.includes("invoke('tab_new')"), '新建不带参数');
});

test('纪律：不碰页面内容、高度 32 跨语言一致、授权面精确', () => {
  assert.ok(!TB_JS.includes('innerHTML'), '不得用 innerHTML');
  assert.ok(TB_JS.includes('STRIP_H = 32'), '栏高 32 与 Rust TAB_STRIP_H 一致');
  assert.ok(TB_JS.includes('requestAnimationFrame') && TB_JS.includes('scheduleTabs'),
    '高频标签状态推送必须按帧合并（隐藏时同步渲染）');
  assert.ok(TB_CSS.includes('overflow-x: auto') && TB_CSS.includes('scrollbar-width: none'),
    '标签溢出时必须横向滚动（隐藏滚动条）');
  assert.ok(TB_JS.includes('scrollIntoView') && TB_JS.includes('onTitlebarKey'),
    '激活标签要滚入可见区；标题栏要有 Ctrl+T/W/Tab');
  // 系统标题栏一致性（修复轮 4）：图标必须走系统字体栈，按钮 46px 整高
  assert.ok(TB_CSS.includes('"Segoe Fluent Icons"') && TB_CSS.includes('"Segoe MDL2 Assets"'),
    '窗口按钮必须用系统图标字体（与 Windows 标题栏同款字形）');
  assert.ok(TB_CSS.includes('width: 46px'), '按钮宽度必须与系统标题栏一致（46px）');
  assert.ok(TB_CSS.includes('.controls .win-btn.fullscreen svg'), '全屏按钮必须有 SVG 图标样式');
  assert.ok(TB_CSS.includes(':focus-visible') && TB_CSS.includes(':focus-within'),
    '键盘焦点与关闭钮的 focus-within 可见性必须有样式');
  // 标签固定 144px（用户定值）：关闭钮预留位、标题 flex 截断省略号
  assert.ok(TB_CSS.includes('width: 144px; min-width: 144px; max-width: 144px;'),
    '标签必须固定 144px 宽');
  assert.ok(TB_CSS.includes('flex: 1 1 auto; min-width: 0;') &&
    TB_CSS.includes('text-overflow: ellipsis'),
    '标题必须在预留空间内省略号截断');
  // 关闭钮：默认隐藏、鼠标悬浮才显示（用户要求）；用 visibility 保留占位
  assert.ok(/\.tab \.tab-close \{[^}]*visibility: hidden;/s.test(TB_CSS),
    '关闭钮默认必须隐藏');
  assert.ok(
    /\.tab:hover \.tab-close,\s*\.tab:focus-within \.tab-close \{ visibility: visible; \}/.test(TB_CSS),
    '鼠标悬浮/键盘焦点时关闭钮必须显示');
  assert.ok(!/\.tab \.tab-close \{[^}]*display: none/s.test(TB_CSS),
    '不得用 display:none（会丢占位，悬浮时标题跳动）');
  // 授权面：三个标签页命令 + 窗口控制（含全屏）+ 拖拽，别无其它
  const cap = JSON.parse(readFileSync(new URL('../src-tauri/capabilities/titlebar.json', import.meta.url), 'utf8'));
  assert.deepEqual(cap.webviews, ['titlebar']);
  assert.deepEqual(cap.permissions, [
    'core:window:allow-start-dragging',
    'core:window:allow-minimize',
    'core:window:allow-toggle-maximize',
    'core:window:allow-close',
    'allow-tab-new',
    'allow-tab-switch',
    'allow-tab-close',
    'allow-tab-reopen',
    'allow-tab-reload',
    'allow-tab-close-others',
    'allow-tab-suspend',
    'allow-open-tab-menu',
    'allow-open-settings-window',
    // 2026-12-10：「未注入」徽标的一键记住地址。**无参数**命令——地址由宿主从
    // 主窗口当前 URL 自读并再验一次（私网/本机/域名族），标题栏改不了它。
    // 仍然一条应用配置命令都不给（下面那条断言继续挡 get-config / open-url）。
    'allow-remember-current-origin',
    'allow-set-fullscreen',
  ]);
  assert.ok(!cap.permissions.some((p) => p.includes('get-config') || p.includes('open-url')),
    '标签页栏不得得到任何应用命令授权');
});

test('titlebar.css：色值只在 :root 变量里（与 settings.css 同一纪律）', () => {
  const root = TB_CSS.match(/:root\s*\{([\s\S]*?)\n\}/);
  assert.ok(root, ':root 变量块必须存在');
  const outside = TB_CSS.replace(root[0], '');
  assert.ok(!/#[0-9a-f]{3,8}\b/i.test(outside), '色值不得写死在 :root 之外');
  assert.ok(!/rgba?\(/.test(outside), 'rgba() 不得写死在 :root 之外');
  assert.ok(outside.includes('var(--on-strong)'), '关闭钮悬停白字要走 --on-strong');
  assert.ok(outside.includes('var(--badge-bg)'), '更新徽标底色要走 token');
  assert.ok(outside.includes('var(--toast-ok-bg)'), '成功提示底色要走 token');
});
