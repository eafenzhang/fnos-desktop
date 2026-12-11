/* fnOS Desktop — 一行式标题栏（标签 + 窗口控制）的渲染与指令分发（T14d 修复轮 4）。
 *
 * 这个脚本跑在 `titlebar` Webview 里（主窗口顶部 TAB_STRIP_H 高的一条）。状态由宿主
 * （Rust `commands::push_tabs` / `relayout_main_window`）单向推送：
 *   `__FNOS_TABS_SET__`   —— 标签列表（渲染最近一次推送，本脚本不维护状态）；
 *   `__FNOS_WIN_MAX_SET__` —— 窗口是否最大化（切换 □ / 还原 的按钮字形）。
 *
 * 用户要求（修复轮 2 → 4）：最大化 / 最小化 / 关闭用**系统默认样式**——右对齐按钮、
 * **系统图标字体**（Segoe Fluent Icons / Segoe MDL2 Assets，与 Windows 标题栏同款字形
 * 与尺寸），最大化 ↔ 还原字形随状态切换。桌面内置应用窗口的样式仍由上游 mod 的
 * 「标题栏样式」设置接管，与本栏无关。
 *
 * 命令授权（capabilities/titlebar.json）：tab_new / tab_switch / tab_close + 窗口的
 * minimize / toggle_maximize / close + 拖拽（data-tauri-drag-region）。
 */
(function () {
  'use strict';

  var W = typeof window !== 'undefined' ? window : globalThis;
  var D = W.document || (typeof document !== 'undefined' ? document : null);
  var STRIP_H = 32; // 与 Rust 侧 TAB_STRIP_H 一致（有跨语言断言；= Windows 11 caption 高度）

  // 系统标题栏同款字形：Segoe Fluent Icons（Win11）与 Segoe MDL2 Assets（Win10）共用
  // 这些码点，字体栈在 CSS 里逐级回落。字符就是私用区码点本身（U+E921/E922/E923/E8BB，
  // 字节已核对），文件以 UTF-8 保存。
  var GLYPH_MINIMIZE = ''; // minimize ─
  var GLYPH_MAXIMIZE = ''; // maximize □
  var GLYPH_RESTORE = ''; // restore（最大化状态的按钮字形）
  var GLYPH_CLOSE = ''; // close ×
  // 全屏按钮用用户参考图的「四角括号」图标：inline SVG，不依赖 Segoe 字形在不同
  // Windows 版本上的形状差异。四段 L 形路径，中间留空；进入 = 外角，退出 = 内角。
  var FS_PATHS_ENTER = ['M2 6V2H6', 'M10 2H14V6', 'M2 10V14H6', 'M10 14H14V10'];
  var FS_PATHS_EXIT = ['M6 2V6H2', 'M10 2V6H14', 'M6 14V10H2', 'M10 14V10H14'];

  /** 命令错误 → 用户能看懂的一句话（宿主返回的 Err(String) 通常是中文原文）。 */
  function friendlyError(err) {
    var text = String((err && (err.message || err.toString && err.toString())) || err || '');
    if (!text || text === '[object Object]') return '操作失败，请重试';
    if (text.indexOf('标签页已达上限') >= 0) return '标签页已达上限，请先关闭一些标签页';
    if (text.indexOf('没有可恢复') >= 0) return '没有可恢复的标签页';
    if (text.indexOf('标签页不存在') >= 0 || text.indexOf('标签页已关闭') >= 0) return '标签页已关闭';
    if (text.indexOf('不可关闭') >= 0) return '桌面标签不可关闭';
    if (text.indexOf('不可休眠') >= 0) return '这个标签不能休眠';
    return text.length > 120 ? text.slice(0, 117) + '…' : text;
  }

  var invoke = function (cmd, args) {
    var internals = W.__TAURI_INTERNALS__;
    if (!internals || typeof internals.invoke !== 'function') return;
    try {
      var pending = internals.invoke(cmd, args);
      // 命令失败必须让用户看见：标签上限 / 恢复历史为空 / 标签已被关掉，
      // 旧实现把 Promise 丢掉，点「+」和右键菜单项没有任何反应。
      if (pending && typeof pending.catch === 'function') {
        pending.catch(function (err) { showToast(friendlyError(err), 'error'); });
      }
      return pending;
    } catch (err) {
      showToast(friendlyError(err), 'error');
    }
  };

  /** 四角括号 SVG（16×16 viewBox；颜色/线宽由 CSS 控制）。 */
  function fullscreenIcon(paths) {
    if (!D) return null;
    var make = typeof D.createElementNS === 'function'
      ? function (tag) { return D.createElementNS('http://www.w3.org/2000/svg', tag); }
      : function (tag) { return D.createElement(tag); };
    var svg = make('svg');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('aria-hidden', 'true');
    paths.forEach(function (d) {
      var path = make('path');
      path.setAttribute('d', d);
      svg.appendChild(path);
    });
    return svg;
  }

  /** fnOS 页面标题的固定后缀（「MiniNas - 飞牛 fnOS」→ NAS 名称「MiniNas」）。 */
  var TITLE_SUFFIX = /[-–]\s*飞牛\s*fnOS\s*$/;
  var HOME_FALLBACK = 'fnOS';

  /** 从 main 标签标题里剥出 NAS 名称（剥不出后缀就原样用；空了回退 fnOS）。 */
  function nasName(title) {
    var name = String(title == null ? '' : title).replace(TITLE_SUFFIX, '').trim();
    return name || HOME_FALLBACK;
  }

  /** 渲染一次标签条。state = { tabs: [{id, title, active, canClose}] }。
   *
   * `main`（fnOS 桌面）**不渲染成普通标签**，而是合并成最左的「桌面」元素：
   * 品牌图标 + NAS 名称（修复轮 6，用户要求），点击回到桌面；外部应用标签随后。
   *
   * 用户要求（标签样式改造）：**首页标签永远固定在最左**，与宿主推送顺序无关；
   * 重复的 `main` 条目只渲染一次，且永远不渲染关闭钮（main 不可关闭）。
   */
  var renderedSig = '';
  var renderedIds = [];
  var renderedNodes = Object.create(null);

  function childByClass(el, cls) {
    if (!el || !el.children) return null;
    for (var i = 0; i < el.children.length; i++) {
      if (String(el.children[i].className || '').split(/\s+/).indexOf(cls) >= 0) {
        return el.children[i];
      }
    }
    return null;
  }

  function scrollActive(host) {
    var active = null;
    for (var i = 0; i < host.children.length; i++) {
      var cls = String(host.children[i].className || '');
      if (cls.split(/\s+/).indexOf('active') >= 0) { active = host.children[i]; break; }
    }
    if (active && typeof active.scrollIntoView === 'function') {
      try { active.scrollIntoView({ inline: 'nearest', block: 'nearest' }); } catch (_e) { /* 老内核 */ }
    }
  }

  function updateHome(node, tab) {
    var name = nasName(tab.title);
    node.className = 'home' + (tab.active ? ' active' : '');
    node.title = name;
    node.dataset.url = String(tab.url || '');
    node.setAttribute('aria-selected', tab.active ? 'true' : 'false');
    var label = childByClass(node, 'home-name');
    if (label) label.textContent = name;
  }

  function updateTab(node, tab) {
    var titleText = String(tab.title == null ? tab.id : tab.title);
    var cls = 'tab';
    if (tab.active) cls += ' active';
    if (tab.suspended) cls += ' suspended';
    if (tab.loading) cls += ' loading';
    node.className = cls;
    node.title = titleText + (tab.suspended ? '（已休眠）' : '');
    node.dataset.url = String(tab.url || '');
    node.setAttribute('aria-selected', tab.active ? 'true' : 'false');
    var label = childByClass(node, 'tab-title');
    if (label) label.textContent = titleText;
    var close = childByClass(node, 'tab-close');
    if (close) close.setAttribute('aria-label', '关闭标签页：' + titleText);
  }

  function render(state) {
    var tabs = state && Array.isArray(state.tabs) ? state.tabs : [];
    var host = D.getElementById('tabs');
    if (!host) return;
    host.setAttribute('role', 'tablist');
    syncNewTab(!!(state && state.atLimit));
    var home = null;
    var rest = [];
    tabs.forEach(function (tab) {
      if (tab.id === 'main') {
        if (!home) home = tab;
        return;
      }
      rest.push(tab);
    });
    var desiredIds = (home ? ['main'] : []).concat(rest.map(function (t) { return String(t.id); }));
    var sig = JSON.stringify({
      atLimit: !!(state && state.atLimit),
      home: home ? { title: nasName(home.title), active: !!home.active } : null,
      rest: rest.map(function (t) {
        return {
          id: String(t.id),
          title: String(t.title == null ? t.id : t.title),
          active: !!t.active,
          canClose: !!t.canClose,
          loading: !!t.loading,
          suspended: !!t.suspended,
        };
      }),
    });
    if (sig === renderedSig) return;
    // 同一组标签（顺序不变、关闭钮结构不变）→ 原地更新文本/激活态。
    // 关键是不要替换节点：用户 mousedown 之后的后台标题更新若触发重建，mouseup
    // 会落在新节点上，点击就丢了。
    var sameIds = desiredIds.length === renderedIds.length &&
      desiredIds.every(function (id, i) { return id === renderedIds[i]; });
    var canReuse = sameIds && !!renderedNodes.main &&
      rest.every(function (t) { return !!renderedNodes[String(t.id)] === !!t.canClose; });
    if (canReuse) {
      updateHome(renderedNodes.main, home);
      rest.forEach(function (t) { updateTab(renderedNodes[String(t.id)], t); });
      renderedSig = sig;
      scrollActive(host);
      return;
    }
    // 标签集合/顺序/关闭钮结构变了：重建（这类变化是用户动作，不是标题抖动）。
    host.textContent = '';
    renderedNodes = Object.create(null);
    if (home) renderedNodes.main = renderHome(host, home);
    rest.forEach(function (tab) { renderedNodes[String(tab.id)] = renderTab(host, tab); });
    renderedIds = desiredIds;
    renderedSig = sig;
    scrollActive(host);
  }

  /** 「桌面」元素：fnOS 品牌图标 + NAS 名称，固定最左、不可关闭。 */
  function renderHome(host, tab) {
    var name = nasName(tab.title);
    var home = D.createElement('div');
    home.className = 'home' + (tab.active ? ' active' : '');
    home.dataset.tabId = 'main';
    home.dataset.action = 'switch';
    home.dataset.url = String(tab.url || '');
    home.title = name;
    home.setAttribute('role', 'tab');
    home.setAttribute('aria-selected', tab.active ? 'true' : 'false');
    home.setAttribute('tabindex', '0');
    var img = D.createElement('img');
    img.src = 'icons/icon16.png';
    img.alt = 'fnOS';
    img.setAttribute('draggable', 'false');
    home.appendChild(img);
    var label = D.createElement('span');
    label.className = 'home-name';
    label.textContent = name;
    home.appendChild(label);
    host.appendChild(home);
    return home;
  }

  /** 一个外部应用标签（固定 144px；关闭钮由 canClose 决定）。 */
  function renderTab(host, tab) {
    var item = D.createElement('div');
    var titleText = String(tab.title == null ? tab.id : tab.title);
    var cls = 'tab';
    if (tab.active) cls += ' active';
    if (tab.suspended) cls += ' suspended';
    if (tab.loading) cls += ' loading';
    item.className = cls;
    item.dataset.tabId = String(tab.id);
    item.dataset.action = 'switch';
    item.dataset.url = String(tab.url || '');
    item.title = titleText + (tab.suspended ? '（已休眠）' : '');
    item.setAttribute('role', 'tab');
    item.setAttribute('aria-selected', tab.active ? 'true' : 'false');
    item.setAttribute('tabindex', '0');
    // 加载转圈：常驻节点，靠 .tab.loading 控制显示（避免加载状态变化时重建节点）。
    var spinner = D.createElement('span');
    spinner.className = 'tab-spinner';
    spinner.setAttribute('aria-hidden', 'true');
    item.appendChild(spinner);
    var title = D.createElement('span');
    title.className = 'tab-title';
    title.textContent = titleText;
    item.appendChild(title);
    // 休眠标记：常驻节点，靠 .tab.suspended 控制显示。
    var sleep = D.createElement('span');
    sleep.className = 'tab-sleep';
    sleep.textContent = '☾';
    sleep.title = '已休眠（切回时自动唤醒）';
    sleep.setAttribute('aria-hidden', 'true');
    item.appendChild(sleep);
    if (tab.canClose) {
      var close = D.createElement('button');
      close.className = 'tab-close';
      close.dataset.action = 'close';
      close.dataset.tabId = String(tab.id);
      close.textContent = GLYPH_CLOSE;
      close.title = '关闭标签页';
      close.setAttribute('aria-label', '关闭标签页：' + titleText);
      item.appendChild(close);
    }
    host.appendChild(item);
    return item;
  }

  /** minimize / maximize 按钮引用（供状态推送切换字形与禁用态）。 */
  var minBtn = null;
  var maxBtn = null;
  /** 全屏按钮引用与当前状态（宿主 __FNOS_WIN_FULLSCREEN_SET__ 推送）。 */
  var fullscreenBtn = null;
  var fullscreenOn = false;

  /**
   * 窗口控制区（**系统默认观感**，固定 windows 形态）：右对齐三个系统图标按钮。
   * 关闭走主窗口的 CloseRequested：照样服从 closeToTray（收起而不是退出）。
   */
  function renderControls() {
    var host = D.getElementById('controls');
    if (!host) return;
    host.textContent = '';
    minBtn = null;
    maxBtn = null;
    fullscreenBtn = null;
    var button = function (cls, glyph, action, title) {
      var b = D.createElement('button');
      b.className = cls;
      b.dataset.action = action;
      b.textContent = glyph;
      b.title = title;
      b.setAttribute('aria-label', title);
      host.appendChild(b);
      return b;
    };
    // 用户要求：全屏 icon 放在最小化左边；图标用四角括号 SVG（见 fullscreenIcon）。
    fullscreenBtn = button('win-btn fullscreen', '', 'fullscreen', '全屏');
    minBtn = button('win-btn', GLYPH_MINIMIZE, 'minimize', '最小化');
    maxBtn = button('win-btn maximize', GLYPH_MAXIMIZE, 'maximize', '最大化');
    button('win-btn close', GLYPH_CLOSE, 'close', '关闭');
    setFullscreenState(fullscreenOn);
  }

  /** 宿主推送的窗口最大化状态 → 切换按钮字形（系统标题栏语义）。 */
  function setMaxState(max) {
    if (!maxBtn) return;
    maxBtn.textContent = max ? GLYPH_RESTORE : GLYPH_MAXIMIZE;
    maxBtn.title = max ? '还原' : '最大化';
    maxBtn.setAttribute('aria-label', maxBtn.title);
  }

  /** 宿主推送的全屏状态 → 切换四角括号图标 / 提示，并处理窗口按钮的禁用态。 */
  function setFullscreenState(on) {
    fullscreenOn = !!on;
    if (fullscreenBtn) {
      fullscreenBtn.textContent = '';
      var icon = fullscreenIcon(fullscreenOn ? FS_PATHS_EXIT : FS_PATHS_ENTER);
      if (icon) fullscreenBtn.appendChild(icon);
      fullscreenBtn.dataset.fsState = fullscreenOn ? 'exit' : 'enter';
      fullscreenBtn.title = fullscreenOn ? '退出全屏（Esc）' : '全屏';
      fullscreenBtn.setAttribute('aria-label', fullscreenBtn.title);
    }
    // 全屏下任务栏已被藏起来：最小化会把用户困在一个没有任务栏的桌面；最大化对
    // fullscreen 窗口没有意义，还可能触发 toggle_maximize 把窗口退出全屏。两者禁用。
    if (minBtn) minBtn.disabled = fullscreenOn;
    if (maxBtn) maxBtn.disabled = fullscreenOn;
  }

  /** 点击分发：`data-action` → invoke。close/switch 带上所在标签的 id。 */
  function onClick(ev) {
    var el = ev.target;
    while (el && el !== D.body && !(el.dataset && el.dataset.action)) {
      el = el.parentElement;
    }
    if (!el || !el.dataset || !el.dataset.action) return;
    var action = el.dataset.action;
    if (action === 'home') {
      // 品牌图标：回到桌面标签（main），不新开、不重载
      invoke('tab_switch', { label: 'main' });
      return;
    }
    if (action === 'tab-new') {
      invoke('tab_new');
      return;
    }
    if (action === 'switch') {
      var tabId = el.dataset.tabId;
      if (tabId) invoke('tab_switch', { label: tabId });
      return;
    }
    if (action === 'close' && el.dataset.tabId) {
      // 标签页上的 ×：关的是那个标签
      invoke('tab_close', { label: el.dataset.tabId });
      return;
    }
    if (action === 'fullscreen') {
      // 状态由宿主 __FNOS_WIN_FULLSCREEN_SET__ 回推；这里只翻转当前已知状态。
      invoke('set_fullscreen', { value: !fullscreenOn });
      return;
    }
    if (action === 'minimize') {
      if (fullscreenOn) return; // 全屏下禁用（见 setFullscreenState）
      invoke('plugin:window|minimize');
      return;
    }
    if (action === 'maximize') {
      if (fullscreenOn) return; // 全屏下禁用（见 setFullscreenState）
      invoke('plugin:window|toggle_maximize');
      return;
    }
    if (action === 'close') {
      // 窗口 ×：走主窗口的 CloseRequested，照样服从 closeToTray
      invoke('plugin:window|close');
    }
  }

  // ---------- 标签右键菜单 / 中键关闭 ----------

  var newTabEl = null;

  /** 「+」在标签上限时禁用（宿主在每次 push_tabs 里带 atLimit）；否则点击必然失败。 */
  function syncNewTab(atLimit) {
    if (!newTabEl) return;
    newTabEl.disabled = !!atLimit;
    newTabEl.title = atLimit ? '标签页已达上限，请先关闭一些标签页' : '新建标签页';
  }

  function tabElementFrom(ev) {
    var el = ev && ev.target;
    while (el && el !== D.body && !(el.dataset && el.dataset.tabId)) {
      el = el.parentElement;
    }
    return el && el.dataset && el.dataset.tabId ? el : null;
  }

  /** 中键关闭（浏览器语义）；桌面标签（main）不关。 */
  function onAuxClick(ev) {
    if (!ev || ev.button !== 1) return;
    var el = tabElementFrom(ev);
    if (!el || el.dataset.tabId === 'main') return;
    try { ev.preventDefault(); } catch (_e) { /* 不可取消也照发 */ }
    invoke('tab_close', { label: el.dataset.tabId });
  }

  /** 右键：把「哪个标签 + 右键位置」交给宿主弹**原生**菜单。
   *
   * 为什么不在本页画 HTML 菜单：titlebar Webview 只有 32px 高，下拉菜单会被子窗口
   * 边界裁掉（实测生成成功但完全看不见）。原生菜单不受 Webview 裁剪。 */
  function onContextMenu(ev) {
    var tabsHost = D.getElementById('tabs');
    if (!tabsHost) return;
    var el = tabElementFrom(ev);
    var insideTabs = false;
    try { insideTabs = !!(tabsHost.contains && tabsHost.contains(ev.target)); } catch (_e) { insideTabs = false; }
    if (!el && !insideTabs) return; // 右键窗口按钮/空白拖拽区不弹标签菜单
    try { ev.preventDefault(); } catch (_e) { /* 忽略 */ }
    invoke('open_tab_menu', {
      label: el ? String(el.dataset.tabId || '') : null,
      x: Number(ev.clientX) || 0,
      y: Number(ev.clientY) || 0,
    });
  }

  // ---------- 标题栏短提示（命令失败 / 菜单动作结果） ----------

  var toastEl = null;
  var toastTimer = null;

  function showToast(text, tone) {
    if (!toastEl) toastEl = D.getElementById ? D.getElementById('tabToast') : null;
    if (!toastEl) return;
    toastEl.textContent = String(text == null ? '' : text);
    toastEl.className = 'tab-toast' + (tone === 'ok' ? ' ok' : '');
    toastEl.hidden = false;
    if (toastTimer !== null) W.clearTimeout(toastTimer);
    toastTimer = W.setTimeout(function () {
      toastEl.hidden = true;
      toastTimer = null;
    }, 3200);
  }

  // 宿主推送口（Rust eval；单向、必须在脚本顶层就位——首条推送可能先于 boot 到达）。
  var updateBadge = null;

  /** 宿主更新状态推送：`{available, version}` → 显示/隐藏「新版本」徽标。 */
  function setUpdateBadge(state) {
    var el = updateBadge || (D && D.getElementById ? D.getElementById('updateBadge') : null);
    if (!el) return;
    var available = !!(state && state.available);
    el.hidden = !available;
    if (!available) return;
    var version = String((state && state.version) || '');
    el.title = version
      ? `新版本 ${version} 已下载，点击打开设置`
      : '新版本已下载，点击打开设置';
    el.setAttribute('aria-label', el.title);
  }

  var injectHint = null;
  /** 待「记住」的 origin（空串 = 没在建议态）。 */
  var pendingRememberOrigin = '';

  /**
   * 宿主注入状态推送：`{show, reason, origin, canEnable}` → 显示/隐藏「未注入」徽标。
   *
   * 为什么需要它：用户从门户经 FN Connect 进到自己的 NAS、或直接访问内网 IP 时，
   * 闸门按设计不放行**未配置**的 origin（安全边界，不该自动放宽），于是页面保持原生
   * 样式——但此前没有任何地方告诉用户「为什么不生效、怎么开」。用户只能看到「美化没生效」。
   *
   * 三种 `reason` 决定文案（不是所有未注入都是用户能修的）：
   *   `unconfigured-origin` → 可以点开设置加白名单（`canEnable = true`）
   *   `inject-disabled`    → 总开关关着，点了去开开关
   *   `official-home`      → 官网根域，按设计不注入，不该提示（`show = false`）
   */
  function setInjectHint(state) {
    var el = injectHint || (D && D.getElementById ? D.getElementById('injectHint') : null);
    if (!el) return;
    var show = !!(state && state.show);
    el.hidden = !show;
    pendingRememberOrigin = '';
    if (!show) return;
    var origin = String((state && state.origin) || '');
    var reason = String((state && state.reason) || 'unconfigured-origin');
    var suggest = !!(state && state.suggestRemember);
    var tip;
    if (reason === 'inject-disabled') {
      tip = '界面美化总开关已关闭：点击打开设置 → 通用 →「注入界面美化」';
    } else if (reason === 'official-home') {
      tip = '飞牛官网门户不注入美化（设计如此）';
    } else if (suggest && origin) {
      // 看起来就是用户自己的 NAS：把动作说具体，并给一键入口（点徽标 = 记住）
      tip = `这看起来是你的 NAS（${origin}），但还没记为桌面地址，所以美化没有注入。`
          + '点这里记住它（之后启动直达，无需再配）。';
      pendingRememberOrigin = origin;
    } else if (origin) {
      tip = `当前站点 ${origin} 未注入界面美化：点击打开设置 → 通用 →「为当前站点注入」`;
    } else {
      tip = '当前站点未注入界面美化：点击打开设置 → 通用 →「为当前站点注入」';
    }
    el.title = tip;
    el.setAttribute('aria-label', tip);
    // 徽标文字保持极短（32px 高的标题栏，长文案会被裁）
    el.textContent = reason === 'inject-disabled'
      ? '未开启'
      : (suggest ? '记住地址' : '未注入');
  }

  function activeTabState() {
    var tabs = latestTabs && Array.isArray(latestTabs.tabs) ? latestTabs.tabs : [];
    for (var i = 0; i < tabs.length; i++) {
      if (tabs[i].active) return { tabs: tabs, index: i, tab: tabs[i] };
    }
    return { tabs: tabs, index: -1, tab: null };
  }

  function titlebarSwitch(delta) {
    var cur = activeTabState();
    if (!cur.tabs.length) return;
    var idx = cur.index >= 0 ? cur.index : 0;
    var next = (idx + delta + cur.tabs.length) % cur.tabs.length;
    var tab = cur.tabs[next];
    if (tab && tab.id) invoke('tab_switch', { label: tab.id });
  }

  /** 标题栏有焦点时的快捷键：与 keys.js 的语义一致（只认物理 Ctrl）。 */
  function onTitlebarKey(ev) {
    if (!ev) return;
    if (ev.key === 'Escape' && fullscreenOn) {
      try { ev.preventDefault(); } catch (_e) { /* 不可取消也照发 */ }
      invoke('set_fullscreen', { value: false });
      return;
    }
    if (!ev.ctrlKey && !ev.altKey && !ev.metaKey && !ev.shiftKey
      && (ev.key === 'Enter' || ev.key === ' ')) {
      var target = ev.target;
      if (target && target.dataset && target.dataset.action) {
        try { ev.preventDefault(); } catch (_e) { /* 忽略 */ }
        onClick(ev);
        return;
      }
    }
    if (!ev.ctrlKey || ev.altKey || ev.metaKey || ev.repeat) return;
    var key = String(ev.key || '');
    if (key === 'Tab') {
      try { ev.preventDefault(); } catch (_e) {}
      titlebarSwitch(ev.shiftKey ? -1 : 1);
      return;
    }
    var lower = key.toLowerCase();
    if (ev.shiftKey) {
      // Ctrl+Shift+T：恢复最近关闭的标签页（与内容区 keys.js 同一语义）
      if (lower === 't') {
        try { ev.preventDefault(); } catch (_e) {}
        invoke('tab_reopen');
      }
      return;
    }
    if (lower === 't') {
      try { ev.preventDefault(); } catch (_e) {}
      invoke('tab_new');
      return;
    }
    if (lower === 'w') {
      var cur = activeTabState();
      if (cur.tab && cur.tab.id && cur.tab.id !== 'main') {
        try { ev.preventDefault(); } catch (_e) {}
        invoke('tab_close', { label: cur.tab.id });
      }
    }
  }

  /** 合并高频标签状态推送：可见时每帧最多渲染一次；隐藏（全屏悬浮栏）时同步渲染，
   *  因为隐藏页面的 rAF 可能被节流/暂停，不能让标签条带着旧状态被唤出。 */
  var pendingTabs = null;
  var tabsScheduled = false;
  var latestTabs = { tabs: [] };
  function scheduleTabs(state) {
    pendingTabs = state;
    latestTabs = state || { tabs: [] };
    if (typeof W.requestAnimationFrame !== 'function' || (D && D.hidden)) {
      render(state);
      return;
    }
    if (tabsScheduled) return;
    tabsScheduled = true;
    W.requestAnimationFrame(function () {
      tabsScheduled = false;
      render(pendingTabs);
    });
  }

  window.__FNOS_TABS_SET__ = scheduleTabs;
  window.__FNOS_WIN_MAX_SET__ = setMaxState;
  window.__FNOS_WIN_FULLSCREEN_SET__ = setFullscreenState;
  window.__FNOS_UPDATE_SET__ = setUpdateBadge;
  window.__FNOS_INJECT_HINT_SET__ = setInjectHint;
  // 原生菜单动作的结果（Rust 侧 eval）；与 invoke 的失败提示共用同一块 UI。
  window.__FNOS_TOAST__ = showToast;

  function boot() {
    var bar = D.getElementById('titlebar');
    if (!bar) return; // 没有宿主结构就什么都不做（单测环境）
    bar.style.height = STRIP_H + 'px';
    renderControls();
    D.addEventListener('click', onClick);
    updateBadge = D.getElementById('updateBadge');
    if (updateBadge) {
      updateBadge.addEventListener('click', function () {
        invoke('open_settings_window');
      });
    }
    // 「未注入」徽标：建议态下点击 = 记住地址；否则打开设置窗（用户要改的就是设置里的开关/白名单）
    injectHint = D.getElementById('injectHint');
    if (injectHint) {
      injectHint.addEventListener('click', function () {
        if (pendingRememberOrigin) {
          // 一键记住：命令**不接收参数**，宿主自己读主窗口当前 URL 并再验一次
          // 私网/域名族——安全边界不放宽（详见 Rust 侧 remember_current_origin）。
          invoke('remember_current_origin').then(function () {
            showToast('已记住桌面地址，正在重新加载…', 'ok');
          }).catch(function (err) {
            showToast(friendlyError(err), 'error');
          });
          return;
        }
        invoke('open_settings_window');
      });
    }
    // 中键关闭 + 右键（右键交给宿主弹原生菜单，本页只报「哪个标签 + 坐标」）
    newTabEl = D.getElementById('newTab');
    toastEl = D.getElementById('tabToast');
    D.addEventListener('auxclick', onAuxClick);
    D.addEventListener('contextmenu', onContextMenu);
    // 焦点在标题栏时也要有 Esc / Ctrl+T/W/Tab（内容区由 keys.js 处理）。
    D.addEventListener('keydown', onTitlebarKey);
    // 标签溢出：滚轮映射到标签区的横向滚动
    var tabsEl = D.getElementById('tabs');
    if (tabsEl && typeof tabsEl.addEventListener === 'function') {
      tabsEl.addEventListener('wheel', function (ev) {
        if (Math.abs(ev.deltaY) <= Math.abs(ev.deltaX)) return;
        tabsEl.scrollLeft += ev.deltaY;
        try { ev.preventDefault(); } catch (_e) { /* 不可取消就算了 */ }
      }, { passive: false });
    }
    // 双击标签条空白区 = 最大化 / 还原（系统标题栏的标准语义）
    bar.addEventListener('dblclick', function (ev) {
      if (fullscreenOn) return; // 全屏下双击不得把窗口 toggle_maximize 出去
      if (ev.target.dataset && ev.target.dataset.action) return;
      // 双击品牌名/标签/「+」/窗口按钮都应该是它们自己的动作，不能顺带最大化窗口。
      if (ev.target.closest
        && ev.target.closest('.home, .tabs, .new-tab, .controls, .update-badge, .inject-hint, .tab-toast')) return;
      invoke('plugin:window|toggle_maximize');
    });
  }

  // 真实页面自动启动；单测只导入 render/renderControls/setMaxState（无 DOM 断言隔离）
  if (D && D.getElementById('titlebar')) {
    boot();
  }

  window.__FNOS_TITLEBAR__ = {
    render: render,
    renderControls: renderControls,
    setMaxState: setMaxState,
    setFullscreenState: setFullscreenState,
    nasName: nasName,
  };
})();
