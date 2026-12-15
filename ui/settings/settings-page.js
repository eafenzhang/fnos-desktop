// 设置页（T14g，用户要求：参考图重做设置页 + 检查更新移进设置页 + 实时下载进度）。
//
// 结构：
// - 左侧分页导航（通用 / 外观 / 桌面 / 更新 / 高级 / 关于），右侧是设置卡片；
// - 每个控件带 `data-patch="<段>.<键>"`，由本文件统一「读配置 → 渲染」与「改控件 → set_config」；
// - 上游扩展的设置项**全部移植到本页**（T14g 修复轮 3：上游设置窗口退役）：外观/字体、
//   桌面/完美图标逐项、高级/自定义代码与登录壁纸都在这里，不再有第二个设置窗口。
// - 「更新」分页轮询 `get_update_state` 渲染实时下载进度（没有事件总线，也没有新增 IPC 面）。
//
// 纪律：显示的值 = 生效的值（一律采纳 `set_config` 的返回）；页面可控文本只用 textContent，
// 绝不 innerHTML。
import * as api from './bridge.js';
// 纯函数层（Rust 规则的 JS 镜像：origin 形状 / 代理预检 / URL 归一化 / 白名单大小写）。
// 这里**具名 import** 而不是只 `export *`：重导出不进本模块的作用域，而下面的 DOM/IPC
// 代码要直接调它们（`export *` 只负责让 `page.xxx` 这个公开面保持不变）。
import {
  CERT_HINT_TEXT,
  customCodeTooLarge,
  formatBytes,
  formatSpeed,
  isCustomCodePath,
  isPrivateHost,
  matchesSetting,
  nasProfileKey,
  nasProfileNameFromUrl,
  needsSelfSignedHint,
  normalizeNasUrl,
  originOf,
  originsInclude,
  patchFor,
  progressPercent,
  progressSpeed,
  progressText,
  readPath,
  shouldShowWelcome,
  stripDataUrl,
  toggleOrigin,
  updateButtons,
  updateHeadline,
  updatePollingActive,
  validWebviewProxy,
} from './settings-pure.js';
import {
  PREFECT_ICONS,
  applyIconSelection,
  appItemsBudgetMessage,
  appItemsFromReport,
  isTooLargeReport,
  pickReportSlots,
  prefectIconPath,
  selectionFromConfig,
  selectionPatch,
  tooLargeCount,
  truncationFromReport,
} from './page-items.js';

/** 分页顺序（侧边栏与面板的 `data-section` / `data-panel` 必须与它一致）。 */
export const SECTIONS = ['general', 'appearance', 'desktop', 'update', 'advanced', 'about'];

/**
 * 更新阶段的字符串——与 Rust `updater::phase` **逐字一致**（跨语言锁：
 * `tests/settings-page.test.mjs` 与 `src-tauri/src/updater.rs` 的测试读同一组字面量）。
 */
export const UPDATE_PHASES = [
  'idle', 'checking', 'upToDate', 'downloading', 'ready', 'installing', 'error',
];

/** 进度轮询间隔（只在「更新」分页可见时轮询）。 */
export const UPDATE_POLL_MS = 350;

/** 主题色预设（与参考图的圆点一致：默认蓝 + 常用强调色）。 */
export const SWATCHES = [
  '#0066ff', '#4d6bfe', '#3a3d45', '#e5484d', '#e05c9a', '#f5a524', '#22c55e',
];

/**
 * 配置键 → 生效通道（展示层镜像）。
 *
 * 唯一契约：`docs/product/配置生效通道-2026-12-09.md` §2 的 47 行，逐键照抄
 * （**不要自己归纳、不要合并同义键**：提示是按控件算的，同通道也是不同键）。
 * 后端最终以 Rust `CONFIG_KEY_CHANNELS` 为事实来源；跨语言锁在
 * `tests/settings-page.test.mjs`（逐键比对 + 通道计数）。
 *
 * 值：即时 `now` ／ 重建 `reload` ／ 需重启 `restart` ／ 下次启动 `next-launch`
 * ／ 下次文档 `next-document` ／ 仅持久化 `persisted`。
 */
export const KEY_CHANNELS = {
  // 根段（1）
  'schemaVersion': 'persisted',
  // mods 段（25）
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
  // local 段（3）
  'local.customCssCode': 'now',
  'local.customJsCode': 'now',
  'local.loginWallpaperFileName': 'reload',
  // shell 段（18）
  'shell.homeUrl': 'reload',
  'shell.nasUrl': 'reload',
  'shell.nasProfiles': 'persisted',
  'shell.injectEnabled': 'reload',
  'shell.closeToTray': 'now',
  'shell.dockAutoHide': 'now',
  'shell.keepAliveMinutes': 'now',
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

/**
 * 通道 → 行内提示（契约 §5）。`now` / `persisted` 不出徽标；只有 `restart`
 * 给「立即重启」按钮（`next-launch` / `next-document` 只给文案，不给按钮）。
 */
export const CHANNEL_HINTS = {
  now: { text: '', restart: false },
  persisted: { text: '', restart: false },
  reload: { text: '主窗口将重建', restart: false },
  restart: { text: '需重启生效', restart: true },
  'next-launch': { text: '下次启动生效', restart: false },
  'next-document': { text: '下次打开页面生效', restart: false },
};

/**
 * 某个配置键保存成功后该显示的行内提示（纯函数）。
 * 找不到通道时按**最保守**的 `restart` 处理（契约 §5.4：宁可多提示，不可谎称即时）。
 */
export function channelHint(path) {
  const hint = CHANNEL_HINTS[KEY_CHANNELS[path]];
  if (hint) return hint;
  try {
    console.warn(`[settings] 未登记的配置键通道：${path}，按需重启处理`);
  } catch (e) {
    // 没有 console 的环境（理论上的嵌入场景）不因此中断保存
  }
  return CHANNEL_HINTS.restart;
}

/** 上游扩展仓库（与 `updater::APP_REPO_SLUG` 同一组织下的界面美化资源）。 */
export const UPSTREAM_REPO_URL = 'https://github.com/aurysian-yan/fnOS_UI_Mods';

/** 应用项读取的有界等待（与上游 UI 时期的同一组预算）。 */
export const APP_ITEMS_WAIT_MS = 6000;
export const APP_ITEMS_POLL_MS = 400;

export const state = {
  config: null,
  section: 'general',
  update: null,
  error: null,
  /** 配置是否处于「读取失败、控件禁用」状态。 */
  configError: false,
  /** 主窗口当前文档的 origin（「为当前站点注入」用）；拿不到为 null。 */
  siteOrigin: null,
  /** 完美图标逐项：页面报告的应用列表（`null` = 还没读取/读取失败）。 */
  iconItems: null,
  /** 完美图标逐项：空态文案（区分「没读过」「确实 0 个」「列表过大」）。 */
  iconItemsNote: '',
  /** 完美图标逐项：上报带了截断元数据时的横幅（契约 §4 四个字段齐全才有值）。 */
  iconTruncation: null,
  /** 完美图标逐项：当前选择 `{scale, mask, redraw}`。 */
  iconSelection: null,
  /** 设置窗本地存储（`local-store.json`）：首次引导的 onboardingDone 等。 */
  localStore: null,
  /** 站点白名单的编辑草稿（`null` = 没有未保存改动）；写盘前必须先落草稿并确认重建。 */
  originsDraft: null,
};

// ---------- 纯函数（已抽出到 settings-pure.js，这里重导出保持公开面） ----------

export * from './settings-pure.js';

// ---------- DOM ----------

function dom() {
  return typeof document !== 'undefined' ? document : null;
}

let toastTimer = null;
function notice(text, isError = false) {
  const el = dom() && dom().getElementById('toast');
  if (!el) return;
  el.textContent = String(text || '');
  el.classList.toggle('error', !!isError);
  if (toastTimer !== null) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => {
    toastTimer = null;
    el.textContent = '';
    el.classList.remove('error');
  }, 3200);
}

/** 配置读取失败：常驻错误条 + 禁用所有配置控件（不能把 HTML 初始值当真实值）。 */
export const CONFIG_DISABLED_REASON = '配置读取失败，修改已禁用（点上方「重试读取」）';

/**
 * 单键的「按配置推导」禁用原因（空串 = 可用）。
 *
 * 这是后续两条功能的**唯一落点**：F-A（每列图标数跟随布局模式）与
 * F-B（自定义代码随总开关）都在这里加规则；本重构只建机制，不含任何规则，
 * 所以行为与重构前完全一致。规则由 `applyControlStates()` 在每次渲染/重试后统一重算，
 * 不会被「配置读到了就把 disabled 全开」那种恢复路径抹掉。
 */
export function derivedControlReason(path, config) {
  const key = String(path || '');
  const mods = (config && config.mods) || {};
  // F-A：每列图标数只对「固定」布局模式有意义。开关关掉时也一并禁用，
  // 原因是 `desktopIconLayoutEnabled=false` 时上游根本不走网格布局那套。
  if (key === 'mods.desktopIconPerColumn') {
    if (mods.desktopIconLayoutEnabled === false) return '桌面图标布局已关闭，仅固定模式生效';
    if (mods.desktopIconLayoutMode !== 'fixed') return '仅固定模式生效';
  }
  // F-B：自定义 CSS/JS 只在总开关打开时可编辑；关闭时禁用但不清空内容。
  if (key === 'local.customCssCode' || key === 'local.customJsCode') {
    if (mods.customCodeEnabled !== true) return '需先打开上方「自定义代码」';
  }
  return '';
}

/**
 * 单个控件最终该不该禁用：`configError` 优先级最高（配置都没读到，任何值都不可信），
 * 其次是按当前配置推导出的原因。
 */
export function controlStateFor(path, config, configError) {
  if (configError) return { disabled: true, reason: CONFIG_DISABLED_REASON };
  const reason = derivedControlReason(path, config);
  return { disabled: !!reason, reason: reason || '' };
}

/** 「为当前站点注入」开关的禁用态（无 origin / 由桌面地址·官网入口自带放行时不可用）。 */
export function siteToggleState(config, siteOrigin, configError) {
  if (configError) return { disabled: true, reason: CONFIG_DISABLED_REASON };
  if (!siteOrigin) return { disabled: true, reason: '主窗口还没有可识别的地址' };
  const forced = configForcedOrigins(config)
    .some((o) => o.toLowerCase() === String(siteOrigin).toLowerCase());
  if (forced) return { disabled: true, reason: '由「桌面地址 / 官网入口」自带放行，无需开关' };
  return { disabled: false, reason: '' };
}

/** 打上禁用语义：`aria-disabled` + 行内可见原因 + `aria-describedby` 指过去。
 *
 * UI-3：原先只写 `title`（鼠标悬停才出现），键盘用户与读屏软件都拿不到原因。
 * 现在把原因渲染成控件所在 `.row` 里的一个 `.row-hint`（复用既有样式），
 * 并用 `aria-describedby` 关联——读屏会在控件上朗读，键盘 Tab 到也能看见。
 *
 * 两条纪律：
 * - **只动我们自己插的节点**：用 `data-control-reason-for` 标记，解除时精确删除，
 *   不碰作者手写的 `.row-hint`（例如证书提示、白名单警告）。
 * - 没有 `.row` 祖先时退回 `title`，不静默丢失信息。
 */
function markConfigDisabled(el, reason = CONFIG_DISABLED_REASON) {
  el.setAttribute('aria-disabled', 'true');
  const own = el.dataset ? el.dataset.controlReason : '';
  if (!el.title || el.title === own) el.title = reason;
  if (el.dataset) el.dataset.controlReason = reason;

  const row = el.closest ? el.closest('.row') : null;
  const main = row ? row.querySelector('.row-main') : null;
  if (!main) return; // 没有行结构（或测试假 DOM 没实现 closest）：title 兜底

  let hint = main.querySelector('[data-control-reason-for]');
  if (!hint) {
    hint = el.ownerDocument.createElement('p');
    hint.className = 'row-hint';
    hint.setAttribute('data-control-reason-for', '');
    hint.setAttribute('role', 'note');
    main.appendChild(hint);
  }
  hint.textContent = reason;

  // 让读屏能关联：id 必须唯一，用控件已有的 id 或按 data-patch 生成。
  if (!hint.id) {
    const base = el.id || String(el.getAttribute('data-patch') || 'ctrl')
      .replace(/[^\w-]/g, '-');
    hint.id = `reason-${base}`;
  }
  const ids = String(el.getAttribute('aria-describedby') || '')
    .split(/\s+/).filter(Boolean);
  if (!ids.includes(hint.id)) {
    ids.push(hint.id);
    el.setAttribute('aria-describedby', ids.join(' '));
  }
}

/** 解除禁用语义（只清理我们自己写过的 aria / title / 行内提示）。 */
function unmarkConfigDisabled(el) {
  el.removeAttribute('aria-disabled');
  const own = el.dataset ? el.dataset.controlReason : '';
  if (own && el.title === own) el.removeAttribute('title');
  if (el.dataset) delete el.dataset.controlReason;

  const row = el.closest ? el.closest('.row') : null;
  const main = row ? row.querySelector('.row-main') : null;
  const hint = main ? main.querySelector('[data-control-reason-for]') : null;
  if (hint) {
    const ids = String(el.getAttribute('aria-describedby') || '')
      .split(/\s+/).filter(Boolean)
      .filter((id) => id !== hint.id);
    if (ids.length) el.setAttribute('aria-describedby', ids.join(' '));
    else el.removeAttribute('aria-describedby');
    hint.remove();
  }
}

/**
 * 全页控件状态的**唯一来源**：`disabled = configError || derived(path, config)`。
 *
 * 渲染（adoptConfig → renderConfig）、读取失败、读取成功（含「重试读取」）都走这里，
 * 所以派生禁用不会因为一次重新渲染而被放回可编辑。分段/色板把状态下发给子控件。
 */
export function applyControlStates(doc = dom()) {
  if (!doc) return;
  const configError = !!state.configError;
  for (const el of doc.querySelectorAll('[data-patch]')) {
    const path = el.getAttribute('data-patch');
    const kind = el.getAttribute('data-kind');
    const st = controlStateFor(path, state.config, configError);
    const targets = [el];
    if (kind === 'segmented' || kind === 'color') {
      for (const b of el.querySelectorAll('button')) targets.push(b);
      for (const inp of el.querySelectorAll('input')) targets.push(inp);
    }
    for (const target of targets) {
      target.disabled = st.disabled;
      if (st.disabled) markConfigDisabled(target, st.reason);
      else unmarkConfigDisabled(target);
    }
  }
  const site = doc.getElementById ? doc.getElementById('siteToggle') : null;
  if (site) {
    const st = siteToggleState(state.config, state.siteOrigin, configError);
    site.disabled = st.disabled;
    if (st.disabled) markConfigDisabled(site, st.reason);
    else unmarkConfigDisabled(site);
  }
}

/** 配置读取失败：只负责错误条，控件状态交给 `applyControlStates()`。 */
export function setConfigUnavailable(text, doc = dom()) {
  state.configError = true;
  if (!doc) return;
  const banner = doc.getElementById('configError');
  const textEl = doc.getElementById('configErrorText');
  if (textEl) textEl.textContent = text || '读取配置失败，修改已禁用';
  if (banner) banner.hidden = false;
  applyControlStates(doc);
}

/** 配置读取成功：只负责错误条；控件的禁用态按当前配置重新推导（不是一律恢复）。 */
export function setConfigAvailable(doc = dom()) {
  state.configError = false;
  if (!doc) return;
  const banner = doc.getElementById('configError');
  if (banner) banner.hidden = true;
  applyControlStates(doc);
  renderSiteToggle({ doc });
}

/**
 * 采纳一份新配置并整页重绘（显示的值 = 生效的值）。
 *
 * `opts.rerenderIcons`：配置是从「外部」换掉的（恢复默认 / 重新读取配置）——逐项列表的
 * 勾选缓存必须跟着重置并重画。普通的 `set_config` 返回值**不要**重画列表：刚勾完的那一行
 * 会被整表重建，键盘焦点直接丢到 body（这正是 `renderIconItems` 的已知代价）。
 */
export function adoptConfig(view, opts = {}) {
  if (!view || typeof view !== 'object') return;
  state.config = view;
  // 选择缓存跟着配置走；否则「恢复默认」后随手勾一项，`readIconSelection()` 会把旧缓存
  // 整份写回去，等于把刚恢复的设置又撤销了。
  state.iconSelection = selectionFromConfig(view.mods);
  renderConfig(view);
  if (opts.rerenderIcons && state.iconItems) renderIconItems();
}

/** 把配置值写进所有控件。 */
export function renderConfig(view) {
  const doc = dom();
  if (!doc || !view) return;
  for (const el of doc.querySelectorAll('[data-patch]')) {
    const path = el.getAttribute('data-patch');
    const value = readPath(view, path);
    const kind = el.getAttribute('data-kind');
    if (kind === 'switch') {
      el.setAttribute('aria-checked', value === true ? 'true' : 'false');
    } else if (kind === 'segmented') {
      for (const b of el.querySelectorAll('button[data-value]')) {
        const on = String(value) === b.getAttribute('data-value');
        b.classList.toggle('on', on);
        // 读屏用户需要知道当前选的是哪一项（.on 只是视觉态）。
        b.setAttribute('aria-pressed', on ? 'true' : 'false');
      }
    } else if (kind === 'color') {
      const v = typeof value === 'string' ? value.toLowerCase() : '';
      for (const b of el.querySelectorAll('.swatch')) {
        const on = b.getAttribute('data-value').toLowerCase() === v;
        b.classList.toggle('on', on);
        b.setAttribute('aria-pressed', on ? 'true' : 'false');
      }
      const custom = el.querySelector('.swatch-custom');
      if (custom && /^#[0-9a-f]{6}$/i.test(v)) custom.value = v;
    } else if (kind === 'number' || kind === 'text' || kind === 'textarea') {
      const next = value == null ? '' : String(value);
      if (el.value !== next) el.value = next;
      // 自定义代码的两个 textarea 先把上限写进 title：用户粘贴前就能看到，而不是等被拒。
      // 数值依旧只从宿主下发处取（`config::MAX_CUSTOM_CODE_BYTES`），页面不复制常量。
      if (kind === 'textarea' && isCustomCodePath(path)) {
        const maxCode = view.meta ? view.meta.maxCustomCodeBytes : 0;
        if (Number(maxCode) > 0) el.title = `上限 ${formatBytes(maxCode)}`;
      }
    }
  }
  // 登录壁纸的当前文件名（local.loginWallpaperFileName；null = 未设置）
  const wallpaper = readPath(view, 'local.loginWallpaperFileName');
  const wallpaperEl = doc.getElementById('wallpaperName');
  if (wallpaperEl) {
    wallpaperEl.textContent = typeof wallpaper === 'string' && wallpaper
      ? wallpaper
      : '未设置';
  }
  renderSiteToggle();
  applyControlStates();
  renderOriginsList();
  renderNasProfiles();
  // meta 文本（版本 / 路径 / 上游版本）
  const meta = view.meta && typeof view.meta === 'object' ? view.meta : {};
  const text = (id, value) => {
    const el = doc.getElementById(id);
    if (el) el.textContent = value == null ? '—' : String(value);
  };
  text('aboutVersion', meta.shellVersion ? `v${meta.shellVersion}` : '—');
  text('updateCurrent', meta.shellVersion ? `v${meta.shellVersion}` : '—');
  text('aboutMods', meta.modsVersion
    ? `fnOS_UI_Mods v${meta.modsVersion}（${String(meta.modsCommit || '').slice(0, 7)}）`
    : '—');
  text('configPath', meta.configPath);
  text('aboutLicense', meta.licensePath);
  text('aboutNotice', meta.noticePath);
}

/** 渲染更新状态（进度条 / 文案 / 按钮）。 */
export function renderUpdate(status) {
  state.update = status && typeof status === 'object' ? status : null;
  const doc = dom();
  if (!doc) return;
  const s = state.update || {};
  const message = doc.getElementById('updateMessage');
  if (message) {
    const text = updateHeadline(s);
    // aria-live 区域：文本没变就不要重新赋值（避免读屏每 350ms 重播一次）。
    if (message.textContent !== text) message.textContent = text;
  }

  const progress = doc.getElementById('updateProgress');
  const fill = doc.getElementById('updateProgressFill');
  const textEl = doc.getElementById('updateProgressText');
  const speedEl = doc.getElementById('updateProgressSpeed');
  const downloading = s.phase === 'downloading';
  if (progress) progress.hidden = !downloading;
  if (downloading) {
    const pct = progressPercent(s);
    const bar = doc.getElementById('updateProgressBar');
    if (fill) {
      // 总量未知时不要画成 100% 满条（视觉上像已完成）；用不确定态的一段滑块。
      if (pct === null) {
        fill.style.width = '35%';
        fill.classList.add('indeterminate');
      } else {
        fill.style.width = `${pct}%`;
        fill.classList.remove('indeterminate');
      }
    }
    if (bar) {
      if (pct === null) bar.removeAttribute('aria-valuenow');
      else bar.setAttribute('aria-valuenow', String(pct));
    }
    if (textEl) textEl.textContent = progressText(s);
    if (speedEl) speedEl.textContent = progressSpeed(s);
  }

  const { checkDisabled, installVisible } = updateButtons(s);
  const check = doc.getElementById('updateCheck');
  const install = doc.getElementById('updateInstall');
  if (check) {
    check.disabled = checkDisabled;
    check.textContent = s.phase === 'installing' ? '安装中…' : '检查更新';
  }
  if (install) {
    install.hidden = !installVisible;
    // 安装失败后宿主把 phase 置为 error；按钮会重新隐藏，但 `disabled` 是点击时置上的，
    // 旧实现从不复位——下次下载到 ready 时按钮虽然又出现，却点不动。这里按阶段统一复位。
    install.disabled = !installVisible;
    if (installVisible) install.textContent = '立即安装并重启';
  }

  // 没有 digest 的老 release：安装按钮旁必须如实说明（不能只在日志里）
  if (installVisible && s.hasDigest === false && message) {
    message.textContent = `${updateHeadline(s)}（⚠ 该 release 没有 sha256 digest，安装包只做了体积校验）`;
  }

  // 「当前版本」那一行的说明：阶段 → 一句状态（不重复检查按钮那一行）
  const currentDesc = doc.getElementById('updateCurrentDesc');
  if (currentDesc) {
    if (s.phase === 'upToDate') currentDesc.textContent = s.message || '已是最新版本。';
    else if (s.latest && (s.phase === 'downloading' || s.phase === 'ready')) currentDesc.textContent = `发现新版本 ${s.latest}`;
    else if (s.phase === 'checking') currentDesc.textContent = '正在检查…';
    else if (s.phase === 'installing') currentDesc.textContent = '安装完成会自动重启。';
    else if (s.phase === 'error') currentDesc.textContent = '上次检查失败。';
    else currentDesc.textContent = '尚未检查更新。';
  }
}

let pollTimer = null;
async function refreshUpdate() {
  try {
    const status = await api.getUpdateState();
    state.error = null;
    renderUpdate(status);
    // 终态停表：留在「更新」分页上不应永久每 350ms 调一次 IPC。
    if (!updatePollingActive(status)) setPolling(false);
  } catch (e) {
    state.error = String((e && e.message) || e);
    // 读取失败就停表并如实提示：继续 350ms 一次只会把同一条错误刷屏。
    setPolling(false);
    notice(`读取更新状态失败：${state.error}`, true);
  }
}

function setPolling(on) {
  if (on && pollTimer === null) {
    pollTimer = setInterval(refreshUpdate, UPDATE_POLL_MS);
  } else if (!on && pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

/** 切换分页（导出供单测驱动；DOM 不存在时只更新 state）。 */
export function selectSection(id) {
  const next = SECTIONS.includes(id) ? id : 'general';
  state.section = next;
  const doc = dom();
  if (!doc) return;
  for (const item of doc.querySelectorAll('.nav-item')) {
    const on = item.getAttribute('data-section') === next;
    item.classList.toggle('active', on);
    if (on) item.setAttribute('aria-current', 'page');
    else item.removeAttribute('aria-current');
  }
  for (const panel of doc.querySelectorAll('.panel')) {
    panel.classList.toggle('active', panel.getAttribute('data-panel') === next);
  }
  if (next === 'update') {
    refreshUpdate();
    setPolling(true);
  } else {
    setPolling(false);
  }
  if (next === 'advanced') {
    // 配置可能被手改 `config.json` / 恢复默认 / 另一条保存路径换过：回到本页时重取一次，
    // 顺便重置逐项图标的选择缓存（其余分页不受影响）。
    refreshConfig();
  }
}

/** 搜索空态文案（纯函数，渲染与单测共用）。 */
export function searchEmptyMessage(query) {
  return `没有匹配「${String(query == null ? '' : query).trim()}」的设置项`;
}

/** 把命中片段包成 <mark>（纯 textNode，不拼 HTML，也不碰控件状态）。 */
function paintMatch(el, raw, q, doc) {
  el.textContent = '';
  if (!q) { el.textContent = raw; return; }
  const hay = raw.toLowerCase();
  const needle = q.toLowerCase();
  let from = 0;
  let at = hay.indexOf(needle, from);
  while (at >= 0) {
    if (at > from) el.appendChild(doc.createTextNode(raw.slice(from, at)));
    const mark = doc.createElement('mark');
    mark.className = 'hit';
    mark.textContent = raw.slice(at, at + needle.length);
    el.appendChild(mark);
    from = at + needle.length;
    at = hay.indexOf(needle, from);
  }
  if (from < raw.length) el.appendChild(doc.createTextNode(raw.slice(from)));
}

/** 只高亮行内标题/说明；原文存进 dataset.raw，清空搜索时原样还原。 */
function highlightRow(row, q, doc) {
  for (const el of row.querySelectorAll('.row-title, .row-desc')) {
    if (!el.dataset) continue;
    if (el.dataset.raw == null) el.dataset.raw = el.textContent;
    paintMatch(el, el.dataset.raw, q, doc);
  }
}

/**
 * 设置搜索：命中行保留并高亮命中片段；空 card / panel 隐藏；全都没命中时给一句空态。
 * 清空后恢复当前分页，并把高亮还原成原文。
 */
export function applySearch(query) {
  const doc = dom();
  if (!doc) return;
  const content = doc.querySelector('.content');
  const q = String(query == null ? '' : query).trim();
  if (!content) return;
  const empty = doc.getElementById('searchEmpty');
  if (!q) {
    content.classList.remove('searching');
    for (const panel of doc.querySelectorAll('.panel')) {
      panel.hidden = false;
      panel.classList.toggle('active', panel.getAttribute('data-panel') === state.section);
    }
    for (const row of doc.querySelectorAll('.row')) {
      row.hidden = false;
      highlightRow(row, '', doc);
    }
    for (const card of doc.querySelectorAll('.card')) card.hidden = false;
    if (empty) empty.hidden = true;
    return;
  }
  content.classList.add('searching');
  let hits = 0;
  for (const panel of doc.querySelectorAll('.panel')) {
    let panelHits = 0;
    for (const card of panel.querySelectorAll('.card')) {
      let cardHits = 0;
      for (const row of card.querySelectorAll('.row')) {
        const hit = matchesSetting(row.textContent, q);
        row.hidden = !hit;
        highlightRow(row, hit ? q : '', doc);
        if (hit) cardHits += 1;
      }
      card.hidden = cardHits === 0;
      panelHits += cardHits;
    }
    panel.hidden = panelHits === 0;
    hits += panelHits;
  }
  if (empty) {
    empty.hidden = hits > 0;
    empty.textContent = hits > 0 ? '' : searchEmptyMessage(q);
  }
}

async function refreshConfig() {
  try {
    adoptConfig(await api.getConfig(), { rerenderIcons: true });
    setConfigAvailable();
    return true;
  } catch (e) {
    setConfigUnavailable(`读取配置失败：${(e && e.message) || e}。修改已禁用，请重试。`);
    return false;
  }
}

/**
 * 按通道在该控件所在行写行内提示（契约 §5）。徽标按控件懒创建、同一行复用；
 * 只有 `restart` 档追加「立即重启」（复用既有的 `restart_app` 命令）。
 */
function showChannelHint(path) {
  const doc = dom();
  if (!doc) return;
  const hint = channelHint(path);
  if (!hint.text) return;
  const control = doc.querySelector(`[data-patch="${path}"]`);
  const row = control && typeof control.closest === 'function' ? control.closest('.row') : null;
  const main = row && row.querySelector('.row-main');
  if (!main) return;
  let el = main.querySelector('.row-hint.channel');
  if (!el) {
    el = doc.createElement('p');
    el.className = 'row-hint channel';
    main.appendChild(el);
  }
  el.textContent = hint.text;
  if (!hint.restart) return;
  const btn = doc.createElement('button');
  btn.type = 'button';
  btn.className = 'link-btn';
  btn.textContent = '立即重启';
  btn.addEventListener('click', async () => {
    btn.disabled = true;
    try {
      await api.restartApp();
    } catch (e) {
      notice(`重启失败：${(e && e.message) || e}`, true);
      btn.disabled = false;
    }
  });
  el.appendChild(btn);
}

/**
 * 写配置的串行队列。
 *
 * 典型时序：用户在自定义 CSS 里打字 → 点击「自定义代码」开关 → 浏览器先 `blur`
 * 触发 textarea 的 `change`（提交内容）→ 再跑开关的 `click`（提交开关）。两次
 * `set_config` 并发时，后返回的响应会覆盖先返回的配置（显示值 ≠ 磁盘值），甚至丢内容。
 * 串起来后顺序就是用户操作的顺序：先内容、后开关。
 */
let commitChain = Promise.resolve();

async function commit(path, value) {
  const run = () => commitOne(path, value);
  const next = commitChain.then(run, run);
  commitChain = next.then(() => {}, () => {});
  return next;
}

async function commitOne(path, value) {
  if (path === 'shell.webviewProxy' && !validWebviewProxy(value)) {
    notice('页面代理格式不正确：用 http://host:port 或 socks5://host:port（不含路径/账号密码）', true);
    await refreshConfig();
    return false;
  }
  const ok = await commitPatch(patchFor(path, value));
  // 生效提示统一走 KEY_CHANNELS（契约 §5）：原先硬编码的「证书 / 代理 / 快捷键 → 重启」三元 if 已删除。
  if (ok) showChannelHint(path);
  return ok;
}

/** 多键补丁的提交入口（逐项图标选择、站点白名单要一次写多条键）。 */
async function commitPatch(patch) {
  if (!state.config || state.configError) {
    notice('配置还没有读取成功，无法保存；请先点上方「重试读取」', true);
    return false;
  }
  let res;
  try {
    res = await api.setConfig(patch);
  } catch (e) {
    notice(`保存失败：${(e && e.message) || e}`, true);
    await refreshConfig(); // 回滚到真实值（显示的值 = 生效的值）
    return false;
  }
  if (res && res.config) adoptConfig(res.config);
  // 保存与重载是两个错误域：配置已经落盘并被采纳，重载失败不能说成「保存失败」，
  // 否则用户会反复重试一个已经成功的写入。
  if (res && res.needsReload) {
    try {
      await api.reloadMain(null);
    } catch (e) {
      notice(`已保存，但主窗口重载失败：${(e && e.message) || e}（可点托盘「重新加载」）`, true);
      return true;
    }
  }
  notice('已保存');
  return true;
}

// ---------- 通用：「为当前站点注入」（读主窗口当前 origin + enabledOrigins） ----------

/** 当前主窗口文档的 origin（拿不到返回 null）。 */
export async function fetchSiteOrigin() {
  try {
    const page = await api.getPageState();
    const origin = page && typeof page.origin === 'string' ? page.origin : '';
    return origin || null;
  } catch (e) {
    return null;
  }
}

async function refreshSiteState() {
  state.siteOrigin = await fetchSiteOrigin();
  renderSiteToggle();
  applyControlStates();
  renderOriginsList();
}

/**
 * 「桌面地址 / 官网入口」自带的放行：这两个 origin 不需要白名单（闸门本来就会放行，
 * `normalize` 还会把 nasUrl 的 origin 自动并进白名单）。对它们来说开关是**恒真且不可关**的，
 * 如实显示为禁用而不是让用户点了没反应。
 */
export function configForcedOrigins(config) {
  const shell = (config && config.shell) || {};
  return [originOf(shell.nasUrl), originOf(shell.homeUrl)].filter(Boolean);
}

// ---------- 通用：站点白名单（mods.enabledOrigins） ----------
//
// 写入语义：`set_config` 对对象是深合并、对数组是**整体替换**（契约 §2），所以增/删/清空
// 一律发完整数组，唯一入口是 `commitOrigins`；两个 UI 入口（列表 / #siteToggle）共用它。
// 任何改动都会改 `shell_origins` → needsReload → 重建主窗口、关闭全部标签页，所以写盘前
// 一律先落「草稿」并显示重建警告，用户确认后才提交（契约 §4）。

/** 重建代价说明（设置页首屏与确认条共用这一句）。 */
export const ORIGINS_RELOAD_WARNING = '保存后会重建主窗口，当前所有标签页会关闭。';

/** 白名单输入的拒绝原因 → 行内文案（契约 §5）。 */
export const ORIGIN_ERRORS = {
  'not-http-origin': '只接受 http(s) 地址，例如 https://nas.local:5666',
  'has-userinfo': '地址里不能带用户名/密码（凭据不会被写进配置文件）',
  duplicate: '这个站点已经在白名单里了',
};

/**
 * 白名单唯一合法入口：接受 URL 或 origin 文本，归一成 origin 或给出拒绝原因。
 * - 非 http(s) / 解析失败 → `not-http-origin`（宿主存得进去但永不命中，必须在这里拦）；
 * - 带 userinfo → `has-userinfo`（origin 会命中，但凭据会明文落盘——唯一"会生效却有害"的输入）；
 * - 带路径 / 端口 / 大小写 → 接受并归一（`originOf` 与宿主 `origin()` 同语义）。
 */
export function normalizeOriginInput(raw) {
  const text = String(raw == null ? '' : raw).trim();
  const origin = originOf(text);
  if (!origin) return { ok: false, reason: 'not-http-origin' };
  if (/^[a-z]+:\/\/[^/@]*@/i.test(text)) return { ok: false, reason: 'has-userinfo' };
  return { ok: true, origin: origin.toLowerCase() };
}

/** 去重（大小写不敏感、去空、保序）；与宿主 `normalize` 的 trim+小写+去重同语义。 */
export function dedupeOrigins(list) {
  const seen = new Set();
  const out = [];
  for (const item of Array.isArray(list) ? list : []) {
    const o = String(item == null ? '' : item).trim().toLowerCase();
    if (!o || seen.has(o)) continue;
    seen.add(o);
    out.push(o);
  }
  return out;
}

/** 删除一条（返回新数组，不改入参）。forced 项由 UI 先拦，不走到这里。 */
export function removeOrigin(list, origin) {
  const o = String(origin == null ? '' : origin).toLowerCase();
  return dedupeOrigins(list).filter((x) => x !== o);
}

/**
 * 强制放行的行（不可删）：`nasUrl` 的 origin 每次保存被宿主自动并入，
 * `homeUrl` 的 origin 不进列表但闸门放行（契约 §3）。两者相同时只出一行。
 */
export function forcedOriginRows(config) {
  const shell = (config && config.shell) || {};
  const nas = originOf(shell.nasUrl);
  const home = originOf(shell.homeUrl);
  const rows = [];
  if (nas) rows.push({ origin: nas, forced: true, source: 'nasUrl', label: '桌面地址' });
  if (home && home !== nas) rows.push({ origin: home, forced: true, source: 'homeUrl', label: '官网入口' });
  return rows;
}

/**
 * 列表渲染数据（纯函数，供 UI 与单测共用）：强制放行在前、可删项在后。
 * `draft` 非 null 时展示草稿（编辑期预览），`active` 标记主窗口当前正在访问的 origin。
 */
export function originRows(config, siteOrigin, draft) {
  const saved = (config && config.mods && config.mods.enabledOrigins) || [];
  const active = String(siteOrigin == null ? '' : siteOrigin).toLowerCase();
  const forced = forcedOriginRows(config);
  const forcedSet = new Set(forced.map((r) => r.origin));
  const rows = forced.map((r) => ({
    origin: r.origin, forced: true, source: r.source, label: r.label, removable: false, active: r.origin === active,
  }));
  for (const origin of dedupeOrigins(draft == null ? saved : draft)) {
    if (forcedSet.has(origin)) continue; // 宿主自动并入的 nasUrl origin 已按强制放行渲染
    rows.push({ origin, forced: false, source: 'user', label: '白名单', removable: true, active: origin === active });
  }
  return rows;
}

/** 编辑基线：有草稿用草稿，否则用最近一次 adopt 的白名单（单一来源，不维护第二份数组）。 */
export function originsBase(config, draft) {
  if (draft != null) return dedupeOrigins(draft);
  return dedupeOrigins((config && config.mods && config.mods.enabledOrigins) || []);
}

/**
 * 确认条文案（纯函数）：基础是重建代价；若删掉的正是当前访问的站点，再补一句后果
 * ——那站不再注入，重建后主窗口回到桌面地址（契约 §4）。
 */
export function originsPendingText(config, siteOrigin, draft) {
  const saved = originsBase(config, null);
  const site = String(siteOrigin == null ? '' : siteOrigin).toLowerCase();
  const next = dedupeOrigins(draft == null ? saved : draft);
  const removingActive = !!site && originsInclude(saved, site) && !originsInclude(next, site);
  return ORIGINS_RELOAD_WARNING
    + (removingActive ? '「当前站点」被移除后不再注入，重建后主窗口回到桌面地址。' : '');
}

/**
 * 唯一写入口（契约 §6）：整数组替换 → 采纳宿主返回值（它会去重/小写/并入 nasUrl origin）
 * → 两个 UI 一起重画 → 需要时重建主窗口。返回是否成功写盘。
 */
export async function commitOrigins(next, deps = {}) {
  if (!Array.isArray(next)) return false;
  const deduped = dedupeOrigins(next);
  const depsApi = deps.api || api;
  const notify = deps.notice || notice;
  const doc = deps.doc || dom();
  let res;
  try {
    res = await depsApi.setConfig({ mods: { enabledOrigins: deduped } });
  } catch (e) {
    notify(`保存失败：${(e && e.message) || e}`, true);
    return false;
  }
  if (res && res.config) adoptConfig(res.config);
  state.originsDraft = null;
  renderOriginsList({ doc });
  renderSiteToggle({ doc });
  if (res && res.needsReload) {
    try {
      await depsApi.reloadMain(null);
    } catch (e) {
      notify(`已保存，但主窗口重载失败：${(e && e.message) || e}（可点托盘「重新加载」）`, true);
      return true;
    }
    notify('已保存，主窗口已重建（标签页已关闭）');
    return true;
  }
  notify('已保存');
  return true;
}

/** 落草稿（只改 UI，不写盘；重建警告条随之出现）。 */
export function setOriginsDraft(next, deps = {}) {
  if (!Array.isArray(next)) return;
  state.originsDraft = dedupeOrigins(next);
  renderOriginsList(deps);
  renderSiteToggle(deps);
}

/** 取消编辑：丢掉草稿、回到磁盘上的值（全程零 IPC）。 */
export function cancelOriginsChange(deps = {}) {
  state.originsDraft = null;
  renderOriginsList(deps);
  renderSiteToggle(deps);
}

function showOriginError(reason, deps = {}) {
  const doc = deps.doc || dom();
  const el = doc && doc.getElementById('originError');
  if (!el) return;
  el.textContent = ORIGIN_ERRORS[reason] || ORIGIN_ERRORS['not-http-origin'];
  el.hidden = false;
}

function clearOriginError(deps = {}) {
  const doc = deps.doc || dom();
  const el = doc && doc.getElementById('originError');
  if (!el) return;
  el.textContent = '';
  el.hidden = true;
}

/** 把白名单画进设置页（origin/tag 全部 textContent，不拼 HTML）。 */
export function renderOriginsList(deps = {}) {
  const doc = deps.doc || dom();
  const list = doc && doc.getElementById('originsList');
  if (!list || typeof doc.createElement !== 'function') return;
  const draft = state.originsDraft;
  const rows = originRows(state.config, state.siteOrigin, draft);
  const pending = doc.getElementById('originsPending');
  const pendingText = doc.getElementById('originsPendingText');
  if (pending) pending.hidden = draft == null;
  if (pending && pendingText && draft != null) {
    // 删掉「当前正在访问的站点」时把后果说清楚：重建后回到桌面地址，该站不再注入。
    pendingText.textContent = originsPendingText(state.config, state.siteOrigin, draft);
  }
  list.textContent = '';
  for (const row of rows) {
    const item = doc.createElement('div');
    item.className = 'origin-item' + (row.active ? ' active' : '');
    const main = doc.createElement('div');
    main.className = 'origin-main';
    const url = doc.createElement('div');
    url.className = 'origin-url';
    url.textContent = row.origin;
    main.appendChild(url);
    const tag = doc.createElement('div');
    tag.className = 'origin-tag';
    const state0 = row.active ? ' · 当前站点' : '';
    tag.textContent = row.forced
      ? `自动放行（${row.label}${state0}）`
      : (row.active ? '当前站点' : '额外放行');
    main.appendChild(tag);
    item.appendChild(main);
    if (row.removable) {
      const del = doc.createElement('button');
      del.type = 'button';
      del.className = 'btn danger';
      del.textContent = '移除';
      del.addEventListener('click', () => { removeOriginFromList(row.origin); });
      item.appendChild(del);
    }
    list.appendChild(item);
  }
  if (!rows.some((r) => r.removable)) {
    const empty = doc.createElement('div');
    empty.className = 'items-empty';
    empty.textContent = '除桌面地址外没有额外放行的站点';
    list.appendChild(empty);
  }
}

function addOriginFromInput() {
  const doc = dom();
  if (!doc) return;
  const input = doc.getElementById('originInput');
  const parsed = normalizeOriginInput(input && input.value);
  if (!parsed.ok) {
    showOriginError(parsed.reason);
    return;
  }
  const base = originsBase(state.config, state.originsDraft);
  const forced = forcedOriginRows(state.config).map((r) => r.origin);
  if (base.includes(parsed.origin) || forced.includes(parsed.origin)) {
    showOriginError('duplicate');
    return;
  }
  clearOriginError();
  if (input) input.value = '';
  setOriginsDraft([...base, parsed.origin]);
}

function removeOriginFromList(origin) {
  const base = originsBase(state.config, state.originsDraft);
  if (!base.includes(origin)) return;
  clearOriginError();
  setOriginsDraft(removeOrigin(base, origin));
}

function clearOriginsDraft() {
  if (!originsBase(state.config, state.originsDraft).length) return;
  clearOriginError();
  setOriginsDraft([]);
}

function bindOrigins() {
  const doc = dom();
  if (!doc) return;
  const add = doc.getElementById('originAdd');
  if (add) add.addEventListener('click', () => { addOriginFromInput(); });
  const input = doc.getElementById('originInput');
  if (input) {
    input.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); addOriginFromInput(); }
    });
  }
  const clear = doc.getElementById('originsClear');
  if (clear) clear.addEventListener('click', () => { clearOriginsDraft(); });
  const cancel = doc.getElementById('originsCancel');
  if (cancel) cancel.addEventListener('click', () => { cancelOriginsChange(); });
  const save = doc.getElementById('originsSave');
  if (save) {
    save.addEventListener('click', async () => {
      if (state.originsDraft == null) return;
      save.disabled = true;
      try {
        await commitOrigins(state.originsDraft);
      } finally {
        save.disabled = false;
      }
    });
  }
}

// ---------- 通用：NAS 地址簿 ----------

function currentNasProfiles() {
  const list = state.config && state.config.shell && state.config.shell.nasProfiles;
  return Array.isArray(list)
    ? list.filter((p) => p && typeof p === 'object' && typeof p.url === 'string' && p.url)
    : [];
}

async function saveNasProfiles(profiles) {
  const res = await api.setConfig({ shell: { nasProfiles: profiles } });
  if (res && res.config) adoptConfig(res.config);
  renderNasProfiles();
}

/** 把地址簿画进设置页（名称/URL 全部用 textContent，不拼 HTML）。 */
export function renderNasProfiles() {
  const doc = dom();
  const list = doc && doc.getElementById('nasProfileList');
  if (!list) return;
  list.textContent = '';
  const profiles = currentNasProfiles();
  if (!profiles.length) {
    const empty = doc.createElement('div');
    empty.className = 'items-empty';
    empty.textContent = '还没有保存的 NAS 地址。把「桌面地址」填好后点「保存当前地址」。';
    list.appendChild(empty);
    return;
  }
  const activeKey = nasProfileKey(state.config && state.config.shell && state.config.shell.nasUrl);
  profiles.forEach((profile, index) => {
    const isActive = nasProfileKey(profile.url) === activeKey;
    const row = doc.createElement('div');
    row.className = 'nas-profile-item' + (isActive ? ' active' : '');

    const main = doc.createElement('div');
    main.className = 'nas-profile-main';
    const name = doc.createElement('div');
    name.className = 'nas-profile-name';
    name.textContent = profile.name || nasProfileNameFromUrl(profile.url) || 'NAS';
    const url = doc.createElement('div');
    url.className = 'nas-profile-url';
    url.textContent = profile.url;
    url.title = profile.url;
    main.appendChild(name);
    main.appendChild(url);
    // 上次登录的账号（只显示名字，不存密码）。没有就提示一下——不是错误，
    // 只是说明这台 NAS 还没在这个壳里登录过。
    const acct = doc.createElement('div');
    acct.className = 'nas-profile-account';
    acct.textContent = profile.account
      ? `上次登录：${profile.account}`
      : '还没登录过';
    main.appendChild(acct);
    row.appendChild(main);

    const controls = doc.createElement('div');
    controls.className = 'row-control';
    const switchBtn = doc.createElement('button');
    switchBtn.className = 'btn';
    switchBtn.type = 'button';
    switchBtn.textContent = isActive ? '当前' : '切换';
    switchBtn.disabled = isActive;
    switchBtn.addEventListener('click', () => { switchNasProfile(index); });
    // 编辑账号（只记名字；密码永远由 WebView2 自己管理）
    const acctBtn = doc.createElement('button');
    acctBtn.className = 'btn';
    acctBtn.type = 'button';
    acctBtn.textContent = '账号';
    acctBtn.title = '记下这台 NAS 上次用的账号名（不保存密码）';
    acctBtn.addEventListener('click', () => { editProfileAccount(index); });
    controls.appendChild(acctBtn);
    // 独立登录（多账号隔离）：给这条地址一个专属 WebView2 数据目录，
    // 于是同一 host 的不同账号各有一套 cookie，切换地址簿 = 切换账号。
    const isoBtn = doc.createElement('button');
    isoBtn.className = 'btn';
    isoBtn.type = 'button';
    isoBtn.textContent = profile.profileDir ? '独立登录 ✓' : '独立登录';
    isoBtn.title = profile.profileDir
      ? `已启用（目录 profiles/${profile.profileDir}）。再点一次关闭。`
      : '为这个地址单独保存一份登录态（同 host 多账号时用）';
    isoBtn.addEventListener('click', () => { toggleProfileIsolation(index); });
    controls.appendChild(isoBtn);
    const del = doc.createElement('button');
    del.className = 'btn danger';
    del.type = 'button';
    del.textContent = '删除';
    del.addEventListener('click', () => { removeNasProfile(index); });
    controls.appendChild(switchBtn);
    controls.appendChild(del);
    row.appendChild(controls);
    list.appendChild(row);
  });
}

async function switchNasProfile(index) {
  const profiles = currentNasProfiles();
  const profile = profiles[index];
  if (!profile) return;
  const activeKey = nasProfileKey(state.config && state.config.shell && state.config.shell.nasUrl);
  if (nasProfileKey(profile.url) === activeKey) return;
  const ok = await commitPatch({ shell: { nasUrl: profile.url } });
  if (ok) {
    notice(`已切换到 ${profile.name || nasProfileNameFromUrl(profile.url)}`);
    renderNasProfiles();
  }
}

async function removeNasProfile(index) {
  const profiles = currentNasProfiles();
  if (!profiles[index]) return;
  profiles.splice(index, 1);
  await saveNasProfiles(profiles);
}

/**
 * 编辑某个地址的「上次登录账号」（只记名字）。
 *
 * 为什么用 window.prompt 而不是自建对话框：设置页刻意保持零依赖、无弹层框架；
 * 一个纯文本的单字段编辑不值得引入一套模态框（还要处理焦点陷阱/Esc/遮罩）。
 * 输入会经 config.rs 的 sanitize（去控制字符、截断 64 字符），落盘前不再额外处理。
 */
/**
 * 切换某条地址的「独立登录」（多账号隔离）。
 *
 * 开启时自动生成目录名（host + 序号），用户不用自己起名——这个名字会拼进文件系统路径，
 * 让用户填等于把路径校验责任交给他。关闭时清空，回到共享默认目录。
 * 两种改动都需要重建主窗口才生效（dataDirectory 只能在建 Webview 时指定）。
 */
async function toggleProfileIsolation(index) {
  const profiles = currentNasProfiles();
  const profile = profiles[index];
  if (!profile) return;
  let next;
  if (profile.profileDir) {
    next = '';
  } else {
    // 目录名只允许 [A-Za-z0-9_-]（与 config.rs 的过滤一致），用 host + 序号保证唯一。
    const host = String(nasProfileNameFromUrl(profile.url) || 'nas')
      .replace(/[^A-Za-z0-9_-]/g, '').slice(0, 24) || 'nas';
    let n = 1;
    const used = new Set(profiles.map((p) => p.profileDir).filter(Boolean));
    let name = `${host}-${n}`;
    while (used.has(name)) {
      n += 1;
      name = `${host}-${n}`;
    }
    next = name;
  }
  profiles[index] = { ...profile, profileDir: next };
  await saveNasProfiles(profiles);
  notice(next
    ? '已启用独立登录：重启后这个地址会使用单独的数据目录（各账号 cookie 互不覆盖）'
    : '已关闭独立登录：重启后回到共享数据目录');
}

async function editProfileAccount(index) {
  const profiles = currentNasProfiles();
  const profile = profiles[index];
  if (!profile) return;
  // 没有 prompt（单测环境 / 极简宿主）就直接放弃，不猜用户想填什么
  const ask = typeof window !== 'undefined' && typeof window.prompt === 'function'
    ? window.prompt
    : null;
  if (!ask) {
    notice('当前环境不支持输入框，无法编辑账号名', true);
    return;
  }
  const next = ask(
    `这台 NAS（${profile.name || profile.url}）上次用的账号名：
只保存名字，不保存密码。`,
    profile.account || ''
  );
  if (next === null) return; // 取消
  profiles[index] = { ...profile, account: String(next).trim().slice(0, 64) };
  await saveNasProfiles(profiles);
  notice(profiles[index].account ? '已记下账号名' : '已清空账号名');
}

async function addNasProfile() {
  const doc = dom();
  if (!doc) return;
  const nameInput = doc.getElementById('nasProfileName');
  const urlInput = doc.getElementById('nasProfileUrl');
  const url = normalizeNasUrl(urlInput && urlInput.value);
  if (!url) {
    notice('请输入完整的 http(s) NAS 地址', true);
    if (urlInput) urlInput.focus();
    return;
  }
  const profiles = currentNasProfiles();
  if (profiles.some((p) => nasProfileKey(p.url) === nasProfileKey(url))) {
    notice('这个地址已经在地址簿里了', true);
    return;
  }
  const name = String((nameInput && nameInput.value) || '').trim().slice(0, 32)
    || nasProfileNameFromUrl(url);
  profiles.push({ name, url, account: '' });
  await saveNasProfiles(profiles);
  if (nameInput) nameInput.value = '';
  if (urlInput) urlInput.value = '';
  notice('已添加到 NAS 地址簿');
}

async function saveCurrentNasProfile() {
  const url = normalizeNasUrl(state.config && state.config.shell && state.config.shell.nasUrl);
  if (!url) {
    notice('当前「桌面地址」还是空的，请先填写', true);
    return;
  }
  const profiles = currentNasProfiles();
  if (profiles.some((p) => nasProfileKey(p.url) === nasProfileKey(url))) {
    notice('当前地址已经在地址簿里了');
    return;
  }
  // 同一 host 之前记过账号的，把账号名带过来（换地址但同一台 NAS 时很有用）
  const prev = profiles.find((p) => nasProfileKey(p.url) === nasProfileKey(url));
  profiles.push({
    name: nasProfileNameFromUrl(url),
    url,
    account: (prev && prev.account) || '',
  });
  await saveNasProfiles(profiles);
  notice('已保存当前 NAS 地址');
}

function renderSiteToggle(deps = {}) {
  const doc = deps.doc || dom();
  if (!doc) return;
  const toggle = doc.getElementById('siteToggle');
  const desc = doc.getElementById('siteOriginDesc');
  const origin = state.siteOrigin;
  const origins = originsBase(state.config, state.originsDraft);
  const forced = origin
    ? configForcedOrigins(state.config).some((o) => o.toLowerCase() === origin.toLowerCase())
    : false;
  if (desc) {
    if (!origin) desc.textContent = '当前站点：—（主窗口还没有可识别的地址）';
    else if (forced) desc.textContent = `当前站点：${origin}（由「桌面地址 / 官网入口」自带放行，无需开关）`;
    else desc.textContent = `当前站点：${origin}`;
  }
  if (toggle) {
    // disabled 由 `applyControlStates()` 统一算（唯一来源），这里只管开关视觉态。
    const on = forced || originsInclude(origins, origin);
    toggle.setAttribute('aria-checked', on ? 'true' : 'false');
  }
}

/**
 * 「为当前站点注入」开关：只落草稿，不直接写盘——与列表编辑共用同一条
 * 「保存并重建主窗口」确认（契约 §4/§6：白名单任何改动前都要有明确提示）。
 */
async function toggleSiteInjection() {
  const doc = dom();
  const toggle = doc && doc.getElementById('siteToggle');
  if (!toggle || !state.siteOrigin) return;
  const base = originsBase(state.config, state.originsDraft);
  const on = !originsInclude(base, state.siteOrigin);
  clearOriginError();
  setOriginsDraft(toggleOrigin(base, state.siteOrigin, on));
}

// ---------- 桌面：完美图标逐项 ----------

function readIconSelection() {
  if (!state.iconSelection) {
    state.iconSelection = selectionFromConfig(state.config && state.config.mods);
  }
  return state.iconSelection;
}

/**
 * 整表重建后把键盘焦点还给刚才操作的控件（否则每勾一项焦点都掉回 body，
 * 键盘用户要重新 Tab 穿过整页）。
 */
function refocusIconControl(key, selector) {
  const doc = dom();
  if (!doc) return;
  const list = doc.getElementById('iconItemsList');
  if (!list || typeof list.querySelectorAll !== 'function') return;
  const rows = list.querySelectorAll('.item-row');
  for (const row of rows) {
    if (row.dataset && row.dataset.key === key) {
      const target = typeof row.querySelector === 'function' ? row.querySelector(selector) : null;
      if (target && typeof target.focus === 'function') target.focus();
      return;
    }
  }
}

/** 把应用列表画进 #iconItemsList（页面可控文本只用 textContent）。 */
export function renderIconItems() {
  const doc = dom();
  if (!doc) return;
  const list = doc.getElementById('iconItemsList');
  if (!list) return;
  const banner = doc.getElementById('iconItemsBanner');
  if (banner) {
    // 契约 §4：只有宿主带上 truncated/totalCount/shownCount/reason 四个字段才显示横幅。
    banner.hidden = !state.iconTruncation;
    banner.textContent = state.iconTruncation
      ? `仅加载前 ${state.iconTruncation.shownCount} 项，共 ${state.iconTruncation.totalCount} 项`
        + `（${state.iconTruncation.reason}）；已加载的条目仍可选择，未加载的条目不在列表里。`
      : '';
  }
  if (!state.iconItems) return; // 还没读取：保留提示语
  const sel = readIconSelection();
  list.textContent = '';
  if (state.iconItems.length === 0) {
    const empty = doc.createElement('div');
    empty.className = 'items-empty';
    // 空态原因由 loadIconItems 写入：没开过启动台 / 读不到 / 确实 0 个 / 列表过大，提示不能一样。
    empty.textContent = state.iconItemsNote
      || '没有读到应用。先打开一次启动台，再点「读取应用列表」。';
    list.appendChild(empty);
    return;
  }
  for (const item of state.iconItems) {
    const row = doc.createElement('div');
    row.className = 'item-row';
    row.dataset.key = item.key;

    const main = doc.createElement('div');
    main.className = 'item-title';
    main.textContent = item.title || item.key;
    main.title = item.key;
    if (item.title && item.title !== item.key) {
      const keyEl = doc.createElement('div');
      keyEl.className = 'item-key';
      keyEl.textContent = item.key;
      main.appendChild(keyEl);
    }
    row.appendChild(main);

    const controls = doc.createElement('div');
    controls.className = 'item-controls';

    const scale = doc.createElement('label');
    scale.className = 'check item-scale';
    const scaleInput = doc.createElement('input');
    scaleInput.type = 'checkbox';
    scaleInput.checked = sel.scale.includes(item.key);
    scaleInput.addEventListener('change', () => {
      state.iconSelection = applyIconSelection(readIconSelection(), item.key, { scale: scaleInput.checked });
      renderIconItems();
      refocusIconControl(item.key, '.item-scale input');
      commitPatch(selectionPatch(state.iconSelection));
    });
    scale.appendChild(scaleInput);
    scale.appendChild(doc.createTextNode('统一形状'));
    controls.appendChild(scale);

    const mask = doc.createElement('label');
    mask.className = 'check item-mask';
    const maskInput = doc.createElement('input');
    maskInput.type = 'checkbox';
    maskInput.checked = sel.mask.includes(item.key);
    maskInput.addEventListener('change', () => {
      state.iconSelection = applyIconSelection(readIconSelection(), item.key, { mask: maskInput.checked });
      renderIconItems();
      refocusIconControl(item.key, '.item-mask input');
      commitPatch(selectionPatch(state.iconSelection));
    });
    mask.appendChild(maskInput);
    mask.appendChild(doc.createTextNode('仅遮罩'));
    controls.appendChild(mask);

    const select = doc.createElement('select');
    select.className = 'select-sm item-redraw';
    select.setAttribute('aria-label', `重绘图标：${item.title || item.key}`);
    const none = doc.createElement('option');
    none.value = '';
    none.textContent = '不重绘';
    select.appendChild(none);
    for (const icon of PREFECT_ICONS) {
      const opt = doc.createElement('option');
      opt.value = prefectIconPath(icon);
      opt.textContent = icon;
      select.appendChild(opt);
    }
    select.value = sel.redraw[item.key] || '';
    select.addEventListener('change', () => {
      state.iconSelection = applyIconSelection(readIconSelection(), item.key, { redraw: select.value });
      renderIconItems();
      refocusIconControl(item.key, '.item-redraw');
      commitPatch(selectionPatch(state.iconSelection));
    });
    controls.appendChild(select);

    row.appendChild(controls);
    list.appendChild(row);
  }
}

/**
 * 从主窗口页面读启动台应用列表：请页面重新汇报（`request_app_items`），再在有界窗口里
 * 轮询 `get_page_report` 的信封。拿不到就如实说明（不编假列表）。
 *
 * 三种「空」必须分开：没打开过启动台 / 页面回报 0 个 / 列表超出通道预算。
 */
export async function loadIconItems(deps = {}) {
  const doc = dom();
  const hint = doc && doc.getElementById('iconItemsHint');
  const sleep = deps.sleep || ((ms) => new Promise((r) => setTimeout(r, ms)));
  const now = deps.now || (() => Date.now());
  const getReport = deps.getReport || api.getPageReport;
  const request = deps.request || api.requestAppItems;
  const waitMs = deps.waitMs || APP_ITEMS_WAIT_MS;
  const pollMs = deps.pollMs || APP_ITEMS_POLL_MS;
  const setRefreshLabel = (text) => {
    const btn = doc && doc.getElementById('iconItemsRefresh');
    if (btn) btn.textContent = text;
  };
  // 空态统一入口：列表清空 + 原因写进去 + 按钮保持可点（改成「重试读取」）。
  const showEmpty = (note) => {
    state.iconItems = [];
    state.iconTruncation = null;
    state.iconItemsNote = note;
    if (hint) hint.textContent = note;
    setRefreshLabel('重试读取');
    renderIconItems();
    return state.iconItems;
  };

  if (hint) hint.textContent = '正在读取应用列表…';
  try {
    await request();
  } catch (e) {
    return showEmpty(`读取失败：${(e && e.message) || e}（主窗口没打开？）。打开主窗口后再点「重试读取」。`);
  }
  const deadline = now() + waitMs;
  do {
    await sleep(pollMs);
    let envelope = null;
    try {
      envelope = await getReport();
    } catch (e) {
      envelope = null;
    }
    const slots = pickReportSlots(envelope);
    if (isTooLargeReport(slots.appItems)) {
      // 契约 §3：超预算「诚实失败」——不截断、不显示「前 N 项」让用户勾选。
      const budget = appItemsBudgetMessage({ itemCount: tooLargeCount(slots.appItems) });
      return showEmpty(budget.text);
    }
    const items = appItemsFromReport(slots.appItems);
    if (items && items.length >= 0) {
      state.iconItems = items;
      state.iconTruncation = truncationFromReport(slots.appItems);
      state.iconItemsNote = items.length ? '' : '页面回报了 0 个应用（启动台为空？）。';
      state.iconSelection = selectionFromConfig(state.config && state.config.mods);
      setRefreshLabel('读取应用列表');
      if (hint) {
        hint.textContent = items.length
          ? `共 ${items.length} 个应用；勾选后立即生效（需先开启上方「完美图标」）。`
          : state.iconItemsNote;
      }
      renderIconItems();
      return state.iconItems;
    }
  } while (now() < deadline);
  // 最常见的原因：还没打开过启动台——页面侧收集不到应用，自然没有上报。
  return showEmpty('还没有读到启动台应用。请先打开一次启动台（桌面应用列表），再点「重试读取」。');
}

// ---------- 高级：登录壁纸 ----------

async function importWallpaperFile(file) {
  if (!file) return;
  // 先卡大小：FileReader 会把任意大文件整份读进内存并 base64 化（≈1.37 倍），
  // 宿主的检查发生在 IPC 收到全部数据之后——几十 MB 的照片会让设置窗先卡一下才收到
  // 「超过上限」。上限值由宿主随 `get_config` 的 meta 下发（唯一来源是 Rust 常量）。
  const maxBytes = Number(state.config && state.config.meta && state.config.meta.maxWallpaperBytes);
  if (maxBytes > 0 && Number(file.size) > maxBytes) {
    notice(`图片超过 ${Math.round(maxBytes / 1024 / 1024)} MiB 上限`, true);
    return;
  }
  try {
    const dataUrl = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result || ''));
      reader.onerror = () => reject(reader.error || new Error('读取文件失败'));
      reader.readAsDataURL(file);
    });
    const base64 = stripDataUrl(dataUrl);
    if (!base64) {
      notice('只支持 png / jpg / jpeg / webp 图片', true);
      return;
    }
    const stored = await api.importWallpaper(file.name, base64);
    const res = await api.setConfig({ local: { loginWallpaperFileName: stored } });
    if (res && res.config) adoptConfig(res.config);
    if (res && res.needsReload) await api.reloadMain(null);
    notice('登录壁纸已导入');
  } catch (e) {
    notice(`导入壁纸失败：${(e && e.message) || e}`, true);
  }
}

async function clearWallpaper() {
  try {
    const res = await api.setConfig({ local: { loginWallpaperFileName: null } });
    if (res && res.config) adoptConfig(res.config);
    if (res && res.needsReload) await api.reloadMain(null);
    notice('已清除登录壁纸');
  } catch (e) {
    notice(`清除失败：${(e && e.message) || e}`, true);
  }
}

function bindControls() {
  const doc = dom();
  if (!doc) return;
  for (const el of doc.querySelectorAll('[data-patch]')) {
    const path = el.getAttribute('data-patch');
    const kind = el.getAttribute('data-kind');
    if (kind === 'switch') {
      el.addEventListener('click', () => {
        const next = el.getAttribute('aria-checked') !== 'true';
        el.setAttribute('aria-checked', next ? 'true' : 'false');
        commit(path, next);
      });
    } else if (kind === 'segmented') {
      el.addEventListener('click', (ev) => {
        const btn = ev.target.closest('button[data-value]');
        if (!btn) return;
        for (const b of el.querySelectorAll('button[data-value]')) {
          b.classList.remove('on');
          b.setAttribute('aria-pressed', 'false');
        }
        btn.classList.add('on');
        btn.setAttribute('aria-pressed', 'true');
        commit(path, btn.getAttribute('data-value'));
      });
    } else if (kind === 'color') {
      el.addEventListener('click', (ev) => {
        const btn = ev.target.closest('.swatch');
        if (!btn) return;
        for (const b of el.querySelectorAll('.swatch')) {
          b.classList.remove('on');
          b.setAttribute('aria-pressed', 'false');
        }
        btn.classList.add('on');
        btn.setAttribute('aria-pressed', 'true');
        commit(path, btn.getAttribute('data-value'));
      });
      const custom = el.querySelector('.swatch-custom');
      if (custom) custom.addEventListener('change', () => commit(path, custom.value));
    } else if (kind === 'number' || kind === 'text' || kind === 'textarea') {
      el.addEventListener('change', () => {
        let value = el.value;
        if (kind === 'number') {
          const n = Number(value);
          if (!Number.isFinite(n)) {
            renderConfig(state.config); // 非法输入 → 回显真实值
            return;
          }
          const min = Number(el.getAttribute('min'));
          const max = Number(el.getAttribute('max'));
          let v = Math.round(n);
          if (Number.isFinite(min)) v = Math.max(min, v);
          if (Number.isFinite(max)) v = Math.min(max, v);
          value = v;
        }
        // 自定义 CSS / JS：先自查字节上限再走 IPC。上限的唯一来源是宿主的
        // `config::MAX_CUSTOM_CODE_BYTES`（随 `meta` 下发）；超出时**不保存**并回显已存值，
        // 与宿主的拒绝语义一致（宿主拒绝时也是“什么都没变”）。
        if (isCustomCodePath(path)) {
          const maxCode = state.config && state.config.meta
            ? state.config.meta.maxCustomCodeBytes
            : 0;
          if (customCodeTooLarge(value, maxCode)) {
            notice(`自定义代码超过 ${formatBytes(maxCode)} 上限，未保存`, true);
            renderConfig(state.config);
            return;
          }
        }
        commit(path, value);
      });
    }
  }
}

function bindActions() {
  const doc = dom();
  if (!doc) return;
  for (const el of doc.querySelectorAll('[data-action]')) {
    el.addEventListener('click', async () => {
      const action = el.getAttribute('data-action');
      try {
        if (action === 'open-config-dir') await api.openConfigDir();
        else if (action === 'open-log') await api.openLog();
        else if (action === 'restart-app') await api.restartApp();
        else if (action === 'export-diagnostics') {
          const path = await api.exportDiagnostics();
          notice(`诊断信息已导出：${path}`);
        }
        else if (action === 'open-repo') await api.openUrl(UPSTREAM_REPO_URL);
      } catch (e) {
        notice(`操作失败：${(e && e.message) || e}`, true);
      }
    });
  }

  const check = doc.getElementById('updateCheck');
  if (check) {
    check.addEventListener('click', async () => {
      check.disabled = true;
      try {
        renderUpdate(await api.startUpdateCheck());
        setPolling(true);
      } catch (e) {
        notice(`检查更新失败：${(e && e.message) || e}`, true);
        check.disabled = false;
      }
    });
  }
  const install = doc.getElementById('updateInstall');
  if (install) {
    install.addEventListener('click', async () => {
      install.disabled = true;
      try {
        await api.installUpdate();
        renderUpdate({ ...(state.update || {}), phase: 'installing' });
        setPolling(true);
      } catch (e) {
        install.disabled = false;
        notice(`安装失败：${(e && e.message) || e}`, true);
      }
    });
  }

  // 分区「恢复默认」：两次点击确认（与底部「恢复默认」同一交互语义）。
  for (const el of doc.querySelectorAll('[data-reset-scope]')) {
    let armed = false;
    let timer = null;
    const disarm = () => {
      armed = false;
      el.classList.remove('armed');
      el.textContent = el.dataset.label || '恢复本页默认';
      if (timer !== null) clearTimeout(timer);
      timer = null;
    };
    el.dataset.label = el.textContent;
    el.addEventListener('click', async () => {
      if (!armed) {
        armed = true;
        el.classList.add('armed');
        el.textContent = '再次点击确认';
        timer = setTimeout(disarm, 4000);
        return;
      }
      disarm();
      try {
        const view = await api.resetConfig(el.getAttribute('data-reset-scope'));
        adoptConfig(view, { rerenderIcons: true });
        notice('已恢复本页默认设置');
      } catch (e) {
        notice(`恢复默认失败：${(e && e.message) || e}`, true);
      }
    });
  }

  // 「关于」页的合规件「查看」：只传 kind（license / notice），路径由宿主解析
  for (const el of doc.querySelectorAll('[data-compliance]')) {
    el.addEventListener('click', async () => {
      try {
        await api.openCompliance(el.getAttribute('data-compliance'));
      } catch (e) {
        notice(`打开失败：${(e && e.message) || e}`, true);
      }
    });
  }

  // 恢复默认：两次点击确认（不依赖原生 confirm——WebView2 里它会阻塞整条 UI 线程）
  const reset = doc.getElementById('resetAll');
  if (reset) {
    let armed = false;
    let timer = null;
    const disarm = () => {
      armed = false;
      reset.classList.remove('armed');
      reset.textContent = '恢复默认';
      if (timer !== null) clearTimeout(timer);
      timer = null;
    };
    reset.addEventListener('click', async () => {
      if (!armed) {
        armed = true;
        reset.classList.add('armed');
        reset.textContent = '再次点击确认';
        timer = setTimeout(disarm, 4000);
        return;
      }
      disarm();
      try {
        // `reset_config` 自己会在载荷变化时重建主窗口（与 `set_config` 的
        // `needsReload` 语义不同），这里不再额外调 `reload_main`。
        adoptConfig(await api.resetConfig('all'), { rerenderIcons: true });
        notice('已恢复默认设置');
      } catch (e) {
        notice(`恢复默认失败：${(e && e.message) || e}`, true);
      }
    });
  }

  // 「为当前站点注入」：白名单开关（origin 来自主窗口当前文档）
  const siteToggle = doc.getElementById('siteToggle');
  if (siteToggle) siteToggle.addEventListener('click', () => { toggleSiteInjection(); });

  // 完美图标逐项：读取应用列表
  const iconRefresh = doc.getElementById('iconItemsRefresh');
  if (iconRefresh) {
    iconRefresh.addEventListener('click', async () => {
      iconRefresh.disabled = true;
      try {
        await loadIconItems();
      } finally {
        iconRefresh.disabled = false;
      }
    });
  }

  // 登录壁纸：选择 / 清除
  const pick = doc.getElementById('wallpaperPick');
  const fileInput = doc.getElementById('wallpaperFile');
  if (pick && fileInput) {
    pick.addEventListener('click', () => fileInput.click());
    fileInput.addEventListener('change', async () => {
      const file = fileInput.files && fileInput.files[0];
      fileInput.value = '';
      if (file) await importWallpaperFile(file);
    });
  }
  const clear = doc.getElementById('wallpaperClear');
  if (clear) clear.addEventListener('click', () => { clearWallpaper(); });
}

/** 首次引导：标记已引导（本地存储），隐藏欢迎层。 */
async function dismissWelcome(deps = {}) {
  const doc = deps.doc || dom();
  const layer = doc && doc.getElementById('welcome');
  if (layer) layer.hidden = true;
  try {
    const store = await (deps.api || api).setLocalStore({ onboardingDone: 'true' });
    state.localStore = store && typeof store === 'object' ? store : state.localStore;
  } catch (e) {
    // 本地存储写失败不阻断：下次启动 firstRun 已经是 false（config.json 已存在），
    // 欢迎层不会再弹。
  }
}

/** 证书行的节点 id（`settings.html` 与单测共用；`certRow` 是整行，`certHint` 是行内提示）。 */
export const CERT_ROW_ID = 'certRow';
export const CERT_HINT_ID = 'certHint';

/**
 * 首次引导的自签证书分支：切到「通用」→ 高亮「忽略 HTTPS 证书错误」那一行 → 行内提示。
 *
 * **不写任何配置**：`ignoreCertificateErrors` 是 WebView2 全局关证书，必须由用户自己点；
 * 这里只负责把他带到正确的位置，并把「开启后需重启」说清楚。
 * 返回是否真的显示了提示（公网 / 非法地址不打扰用户）。
 */
export function showCertHint(rawUrl, deps = {}) {
  if (!needsSelfSignedHint(rawUrl)) return false;
  const doc = deps.doc || dom();
  if (!doc) return false;
  (deps.selectSection || selectSection)('general');
  const row = doc.getElementById(CERT_ROW_ID);
  const hint = doc.getElementById(CERT_HINT_ID);
  if (row && row.classList) row.classList.add('needs-cert');
  if (hint) {
    hint.textContent = CERT_HINT_TEXT;
    hint.hidden = false;
  }
  if (row && typeof row.scrollIntoView === 'function') {
    // 证书行在「通用」分页偏下：只高亮但看不见等于没做。
    row.scrollIntoView({ block: 'nearest' });
  }
  return !!(row || hint);
}

/**
 * 欢迎层「保存并进入桌面」的收尾（保存本身在调用方完成，本函数可单测）：
 * 采纳配置 → 标记已引导 → 私网地址给自签证书引导 → 需要时重载主窗口。
 * 这里**不写任何配置**（证书开关必须用户自己点）。
 */
export async function finishWelcomeSave(url, res, deps = {}) {
  const depsApi = deps.api || api;
  const doc = deps.doc || dom();
  const notify = deps.notice || notice;
  if (res && res.config) adoptConfig(res.config);
  await dismissWelcome({ api: depsApi, doc });
  const hintShown = showCertHint(url, { doc, selectSection: deps.selectSection });
  if (res && res.needsReload) {
    try {
      await depsApi.reloadMain(null);
    } catch (e) {
      // 保存与重载是两个错误域（同 `commitPatch`）：落盘成功就别说成「保存失败」。
      notify(`已保存，但主窗口重载失败：${(e && e.message) || e}（可点托盘「重新加载」）`, true);
      return { ok: true, reloadFailed: true, hintShown };
    }
  }
  notify('已保存 NAS 地址，正在加载桌面…');
  return { ok: true, reloadFailed: false, hintShown };
}

// ---------- 通用：连接测试四阶段 ----------

/** 四阶段顺序（DNS → TCP → TLS → HTTP），与 Rust `test_connection` 的 stage 对应。 */
export const CONN_STAGES = [
  { key: 'dns', label: 'DNS' },
  { key: 'tcp', label: 'TCP' },
  { key: 'tls', label: 'TLS' },
  { key: 'http', label: 'HTTP' },
];

/** 四态文案：通过 / 通过（隐含）/ 失败 / 未执行。 */
export const CONN_STATE_LABELS = {
  pass: '通过',
  implied: '通过（隐含）',
  fail: '失败',
  skipped: '未执行',
};

/** 失败阶段 → 下一步该做什么。 */
export const CONN_NEXT_STEPS = {
  dns: '检查地址拼写，以及 DNS 是否可达',
  tcp: '确认端口开放、未被防火墙拦截',
  tls: '自签证书：在「通用」打开「忽略 HTTPS 证书错误」后重启再试',
  http: '检查反向代理与服务器返回的状态码',
};

/**
 * 把 `test_connection` 的单字段 `stage` 展开成四行状态（纯函数，不碰 DOM）。
 *
 * 真实数据只有「失败发生在哪一阶段」+ 总耗时 `latency_ms`，所以：
 * - 失败之前的阶段标「通过（隐含）」——没有单独探测，但能进到下一阶段说明它成立；
 * - 失败之后的阶段标「未执行」；
 * - `timeout` / `curl`（无法归因）时四行都标「未执行」并保留原始 message，
 *   不猜是哪一阶段挂的，也不编造分阶段耗时。
 */
export function connectionStages(result) {
  const r = result && typeof result === 'object' ? result : {};
  if (r.ok === true) {
    return CONN_STAGES.map((s) => ({ key: s.key, label: s.label, state: 'pass', note: '' }));
  }
  const failAt = CONN_STAGES.findIndex((s) => s.key === r.stage);
  return CONN_STAGES.map((s, i) => {
    if (failAt < 0) return { key: s.key, label: s.label, state: 'skipped', note: '未执行' };
    if (i < failAt) return { key: s.key, label: s.label, state: 'implied', note: '未单独探测' };
    if (i === failAt) return { key: s.key, label: s.label, state: 'fail', note: CONN_NEXT_STEPS[s.key] || '' };
    return { key: s.key, label: s.label, state: 'skipped', note: '未执行' };
  });
}

/** 把结果画进所有 `[data-conn-panel]`（「通用」页与欢迎层各一份，样式一致）。 */
export function renderConnectionTest(result, doc = dom()) {
  if (!doc) return;
  const r = result && typeof result === 'object' ? result : {};
  const rows = connectionStages(r);
  for (const panel of doc.querySelectorAll('[data-conn-panel]')) {
    panel.hidden = false;
    const latency = panel.querySelector('[data-conn-latency]');
    if (latency) latency.textContent = typeof r.latencyMs === 'number' ? `总耗时 ${r.latencyMs} ms` : '总耗时 —';
    for (const row of rows) {
      const el = panel.querySelector(`[data-stage="${row.key}"]`);
      if (!el) continue;
      el.classList.remove('is-pass', 'is-implied', 'is-fail', 'is-skipped');
      el.classList.add(`is-${row.state}`);
      const state = el.querySelector('[data-conn-state]');
      if (state) state.textContent = CONN_STATE_LABELS[row.state];
      const note = el.querySelector('[data-conn-note]');
      if (note) note.textContent = row.note;
    }
    const msg = panel.querySelector('[data-conn-message]');
    if (msg) msg.textContent = r.message || (r.ok === true ? '' : '连接失败');
  }
}

/** 连接测试的共用按钮状态与结果提示（结果写进常驻面板，不再用 3 秒 toast）。 */
async function runConnectionTest(button, rawUrl) {
  const url = String(rawUrl || '').trim();
  if (!url) {
    notice('请先填写 NAS 地址', true);
    return;
  }
  const oldText = button ? button.textContent : '';
  if (button) {
    button.disabled = true;
    button.textContent = '测试中…';
  }
  try {
    const res = await api.testConnection(url);
    renderConnectionTest(res);
  } catch (e) {
    renderConnectionTest({ ok: false, stage: 'error', message: `测试失败：${(e && e.message) || e}` });
  } finally {
    if (button) {
      button.disabled = false;
      button.textContent = oldText;
    }
  }
}

function bindWelcome() {
  const doc = dom();
  if (!doc) return;
  const layer = doc.getElementById('welcome');
  if (!layer) return;
  const input = doc.getElementById('welcomeNasUrl');
  const save = doc.getElementById('welcomeSave');
  const portal = doc.getElementById('welcomePortal');
  const test = doc.getElementById('welcomeTest');
  if (portal) portal.addEventListener('click', () => { dismissWelcome(); });
  if (test) {
    test.addEventListener('click', () => runConnectionTest(test, input && input.value));
  }
  if (save) {
    save.addEventListener('click', async () => {
      const url = normalizeNasUrl(input && input.value);
      if (!url) {
        notice('请输入完整的 http(s) NAS 地址，例如 https://192.168.1.10:5666', true);
        if (input) input.focus();
        return;
      }
      save.disabled = true;
      let res;
      try {
        res = await api.setConfig({ shell: { nasUrl: url } });
      } catch (e) {
        save.disabled = false;
        notice(`保存失败：${(e && e.message) || e}`, true);
        return;
      }
      // 采纳配置 / 标记已引导 / 自签证书提示 / 必要时重载，都在 finishWelcomeSave 里（可单测）。
      const out = await finishWelcomeSave(url, res);
      if (out.reloadFailed) save.disabled = false;
    });
    if (input) {
      input.addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter') save.click();
      });
    }
  }
}

/** 启动：取配置 + 本地状态 → 渲染 → 绑事件 → 首次引导；「更新」分页只在可见时轮询。 */
export async function boot() {
  const doc = dom();
  if (!doc) return;
  try {
    adoptConfig(await api.getConfig());
    setConfigAvailable();
  } catch (e) {
    setConfigUnavailable(`读取配置失败：${(e && e.message) || e}。修改已禁用，请重试。`);
  }
  try {
    state.localStore = await api.getLocalStore();
  } catch (e) {
    state.localStore = null;
  }
  bindControls();
  bindActions();
  bindOrigins();
  bindWelcome();
  const nasTest = doc.getElementById('nasUrlTest');
  if (nasTest) {
    nasTest.addEventListener('click', () => {
      const input = doc.querySelector('[data-patch="shell.nasUrl"]');
      runConnectionTest(nasTest, input && input.value);
    });
  }
  const profileAdd = doc.getElementById('nasProfileAdd');
  if (profileAdd) profileAdd.addEventListener('click', () => { addNasProfile(); });
  const profileSaveCurrent = doc.getElementById('nasProfileSaveCurrent');
  if (profileSaveCurrent) {
    profileSaveCurrent.addEventListener('click', () => { saveCurrentNasProfile(); });
  }
  const profileUrl = doc.getElementById('nasProfileUrl');
  if (profileUrl) {
    profileUrl.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); addNasProfile(); }
    });
  }
  const configRetry = doc.getElementById('configErrorRetry');
  if (configRetry) {
    configRetry.addEventListener('click', async () => {
      configRetry.disabled = true;
      await refreshConfig();
      configRetry.disabled = false;
    });
  }
  if (shouldShowWelcome(state.config && state.config.meta, state.localStore)) {
    const layer = doc.getElementById('welcome');
    if (layer) {
      layer.hidden = false;
      const input = doc.getElementById('welcomeNasUrl');
      if (input) {
        input.value = (state.config && state.config.shell && state.config.shell.nasUrl) || '';
        input.focus();
      }
    }
  }
  const search = doc.getElementById('settingsSearch');
  if (search) {
    search.addEventListener('input', () => applySearch(search.value));
    search.addEventListener('search', () => applySearch(search.value));
  }
  for (const item of doc.querySelectorAll('.nav-item')) {
    item.addEventListener('click', () => {
      if (search) search.value = '';
      applySearch('');
      selectSection(item.getAttribute('data-section'));
    });
  }
  await refreshSiteState();
  await refreshUpdate();
  // 配置也可能被手工编辑改动：窗口重新获得焦点时刷新一次（站点 origin 也会变）
  window.addEventListener('focus', () => {
    refreshConfig();
    refreshSiteState();
    if (state.section === 'update') refreshUpdate();
  });
}

// 只有真实页面才自动启动：Node 单测 import 本模块时没有这些节点。
const hasPage = typeof document !== 'undefined' && !!document.getElementById('nav');
if (hasPage) boot();
