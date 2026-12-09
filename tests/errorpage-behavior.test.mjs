// error.html 的**行为**契约：把页面里的内联脚本真的跑起来，断言「点下去会发生什么」。
//
// 为什么单独存在：`errorpage.test.mjs` 的 6 项全是读 HTML 文本（关键词是否出现），
// 所以「按钮在、文案在，但脚本压根没绑事件 / 写错了标题 / 退避不停止」它一条也拦不住。
// 这里用最小假 DOM + 假定时器执行真实脚本，钉住四条用户可感知行为：
//   1. 自检结论（有没有 mods）真的写进 document.title 与 #ercheck；
//   2. __FNOS_SET_ERROR__ 真的把地址/原因/退避计划画到页面上；
//   3. 倒计时真的每秒递减、到 0 停表；用尽时显示「自动重试已停止」；
//   4. 「立即重试」真的写 `FNOSRETRY:retry`（宿主唯一接受的标题），且**一次 IPC 都不碰**。
//
// 跑法：`node --test --test-isolation=none tests/errorpage-behavior.test.mjs`
// 不引 jsdom：DOM 用手写假对象；定时器用手写句柄，脚本里拿到的就是它们。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const HTML = readFileSync(new URL('../ui/settings/error.html', import.meta.url), 'utf8');

/** 取出页面里唯一一段内联脚本正文（用「真实文件里的脚本」，不是复制一份）。 */
function inlineScript() {
  const m = HTML.match(/<script>([\s\S]*?)<\/script>/);
  assert.ok(m, '错误页必须有一段内联脚本（页面自检 + 重试都靠它）');
  assert.equal(HTML.match(/<script>/g).length, 1, '错误页只允许一段内联脚本（绝对自包含）');
  return m[1];
}

/** 最小元素：textContent 置空时清子节点（render 依赖这一真实语义）。 */
function el(tag) {
  const node = {
    tagName: tag.toUpperCase(),
    className: '',
    children: [],
    _text: '',
    disabled: false,
    isConnected: true,
    _listeners: {},
    appendChild(child) { this.children.push(child); },
    addEventListener(type, fn) { this._listeners[type] = fn; },
    set textContent(v) { this.children.length = 0; this._text = String(v); },
    get textContent() { return this._text; },
  };
  return node;
}

/** 页面里真实存在的那些 id；`extraIds` 用来模拟「mods 痕迹」。 */
function makeDoc(extraIds = [], touched = { ipc: false }) {
  const els = {};
  for (const id of ['eurl', 'ereason', 'erretry', 'ertips', 'ercheck']) els[id] = el('p');
  els.erretryBtn = el('button');
  for (const id of extraIds) els[id] = el('div');
  const doc = {
    _title: '',
    els,
    _touched: touched,
    get title() { return this._title; },
    set title(v) { this._title = String(v); },
    getElementById(id) { return els[id] || null; },
    createElement(tag) { return el(tag); },
  };
  return doc;
}

/** 假定时器：包住句柄，便于断言「到点停表」「不许堆计时器」。 */
function makeTimers() {
  const intervals = [];
  const timeouts = [];
  const api = {
    intervals,
    timeouts,
    setInterval(fn, ms) { const h = { fn, ms, cleared: false }; intervals.push(h); return h; },
    clearInterval(h) { if (h) h.cleared = true; },
    setTimeout(fn, ms) { const h = { fn, ms, cleared: false }; timeouts.push(h); return h; },
    clearTimeout(h) { if (h) h.cleared = true; },
  };
  return api;
}

/**
 * 跑一遍页面脚本。
 * `winExtra` 用来预置「不该出现的 mods 痕迹」；`ipcTrap` 用来记录脚本是否碰过 Tauri 对象。
 */
function runPage({ modsIds = [], winExtra = {}, ipcTrap } = {}) {
  const timers = makeTimers();
  const doc = makeDoc(modsIds);
  const win = { ...winExtra };
  if (ipcTrap) {
    // 错误页不该有任何 IPC 能力；只要脚本读了这两个对象，就说明它想走 IPC
    Object.defineProperty(win, '__TAURI__', {
      configurable: true,
      get() { ipcTrap.tainted = true; return { core: { invoke() { ipcTrap.tainted = true; } } }; },
    });
    Object.defineProperty(win, '__TAURI_INTERNALS__', {
      configurable: true,
      get() { ipcTrap.tainted = true; return { invoke() { ipcTrap.tainted = true; } }; },
    });
  }
  const fn = new Function(
    'window', 'document', 'setInterval', 'clearInterval', 'setTimeout',
    inlineScript()
  );
  fn(win, doc, timers.setInterval, timers.clearInterval, timers.setTimeout);
  return { win, doc, timers };
}

test('加载即自检：没有 mods 痕迹时，title 与 #ercheck 都如实说「未注入」', () => {
  const { doc } = runPage();
  assert.equal(doc.title, 'fnOS — 页面加载失败（未注入 mods）');
  assert.match(doc.els.ercheck.textContent, /未加载任何 mods 载荷/);
  assert.match(doc.els.ercheck.textContent, /符合预期/);
  assert.equal(doc.els.eurl.textContent, '', '还没收到宿主信息，地址栏不得自己编内容');
});

test('加载即自检：页面上出现 mods 痕迹（样式/脚本/壳对象）时，title 与 #ercheck 都报警', () => {
  for (const extra of [
    { modsIds: ['fnos-ui-mods-basic-style'] },
    { modsIds: ['fnos-ui-mods-script'] },
    { winExtra: { __FNOS_SHELL__: {} } },
    { winExtra: { __FNOS_BOOTSTRAP__: {} } },
  ]) {
    const { doc } = runPage(extra);
    assert.match(doc.title, /异常：检测到 mods 载荷/, JSON.stringify(extra));
    assert.match(doc.els.ercheck.textContent, /检测到 mods 注入痕迹/);
    assert.match(doc.els.ercheck.textContent, /不符合预期/);
  }
});

test('__FNOS_SET_ERROR__：地址拆成「标签 + code」、原因带前缀、退避计划逐秒画出来', () => {
  const { win, doc, timers } = runPage();
  win.__FNOS_SET_ERROR__({
    url: 'https://192.168.1.10:5666/',
    reason: 'ERR_CONNECTION_REFUSED',
    nextRetrySeconds: 30,
    retrySchedule: [15, 30, 60, 120],
    failures: 1,
  });
  const kids = doc.els.eurl.children;
  assert.equal(kids.length, 2, '地址必须由 span.k + code 两个节点组成');
  assert.equal(kids[0].className, 'k');
  assert.equal(kids[0].textContent, '地址：');
  assert.equal(kids[1].tagName, 'CODE');
  assert.equal(kids[1].textContent, 'https://192.168.1.10:5666/');
  assert.equal(doc.els.ereason.textContent, '原因：ERR_CONNECTION_REFUSED');
  assert.equal(
    doc.els.erretry.textContent,
    '将在 30 秒后自动重试（退避：15s → 30s → 60s → 120s，最多 4 次）'
  );
  assert.equal(timers.intervals.length, 1);
  assert.equal(timers.intervals[0].ms, 1000, '倒计时必须是 1 秒一跳');
});

test('倒计时真的递减：30→29，走到 0 时显示「正在自动重试…」并停表（不空转）', () => {
  const { win, doc, timers } = runPage();
  win.__FNOS_SET_ERROR__({ url: 'x', nextRetrySeconds: 2, retrySchedule: [15, 30] });
  assert.match(doc.els.erretry.textContent, /将在 2 秒后自动重试/);
  const tick = () => timers.intervals[0].fn();
  tick();
  assert.match(doc.els.erretry.textContent, /将在 1 秒后自动重试/);
  tick();
  assert.equal(doc.els.erretry.textContent, '正在自动重试…');
  assert.equal(timers.intervals[0].cleared, true, '到 0 必须 clearInterval，否则每秒白跳一辈子');
  assert.equal(timers.intervals.length, 1, '不得再新开一个计时器');
});

test('退避用尽：显示「已连续失败 N 次，自动重试已停止」，且不起计时器', () => {
  const { win, doc, timers } = runPage();
  win.__FNOS_SET_ERROR__({ url: 'x', retryStopped: true, failures: 5 });
  assert.equal(
    doc.els.erretry.textContent,
    '已连续失败 5 次，自动重试已停止（退避用尽）。请用上面的手动方式重试。'
  );
  assert.equal(timers.intervals.length, 0, '停止状态不得继续倒计时');
});

test('没有下一次退避（nextRetrySeconds<=0）：清空提示，不留陈旧文案', () => {
  const { win, doc, timers } = runPage();
  win.__FNOS_SET_ERROR__({ url: 'x', nextRetrySeconds: 5, retrySchedule: [15] });
  assert.equal(timers.intervals.length, 1);
  win.__FNOS_SET_ERROR__({ url: 'x', nextRetrySeconds: 0 });
  assert.equal(doc.els.erretry.textContent, '');
  assert.equal(timers.intervals[0].cleared, true, '换一轮时必须先停掉旧计时器');
});

test('重复 SET_ERROR 不堆计时器：旧句柄被 clear，新的只有一个在跑', () => {
  const { win, timers } = runPage();
  win.__FNOS_SET_ERROR__({ url: 'a', nextRetrySeconds: 5, retrySchedule: [15] });
  win.__FNOS_SET_ERROR__({ url: 'b', nextRetrySeconds: 3, retrySchedule: [15] });
  assert.equal(timers.intervals.length, 2, '每轮各起一个');
  assert.equal(timers.intervals[0].cleared, true, '第一轮的必须被清掉');
  assert.equal(timers.intervals[1].cleared, false, '第二轮的必须在跑');
});

test('「立即重试」：写宿主唯一接受的控制标题 FNOSRETRY:retry，并当场置灰防连点', () => {
  const { doc, timers } = runPage();
  const btn = doc.els.erretryBtn;
  assert.equal(typeof btn._listeners.click, 'function', '按钮必须真的绑了 click（不是只有 HTML）');
  assert.equal(btn.disabled, false);
  btn._listeners.click();
  assert.equal(doc.title, 'FNOSRETRY:retry', '这是 commands.rs::RETRY_TITLE，宿主只认这一个串');
  assert.equal(btn.disabled, true, '重试期间必须禁用，避免连点触发多次重建');
  assert.equal(btn.textContent, '正在重试…');
  assert.equal(timers.timeouts.length, 1);
  assert.equal(timers.timeouts[0].ms, 4000);
  timers.timeouts[0].fn();
  assert.equal(btn.disabled, false, '4 秒后必须恢复可点（宿主没接住时用户还能再试）');
  assert.equal(btn.textContent, '立即重试');
});

test('按钮已被移除（页面被换掉）：4 秒回调不得复活它', () => {
  const { doc, timers } = runPage();
  const btn = doc.els.erretryBtn;
  btn._listeners.click();
  btn.isConnected = false;
  timers.timeouts[0].fn();
  assert.equal(btn.disabled, true, '已断开的节点不得被改回可用态');
  assert.equal(btn.textContent, '正在重试…');
});

test('零 IPC：从加载到点按钮，一次都没碰 __TAURI__ / __TAURI_INTERNALS__', () => {
  const trap = { tainted: false };
  const { win, doc } = runPage({ ipcTrap: trap });
  assert.equal(trap.tainted, false, '加载期不得读 Tauri 对象');
  win.__FNOS_SET_ERROR__({ url: 'x', nextRetrySeconds: 2, retrySchedule: [15] });
  doc.els.erretryBtn._listeners.click();
  assert.equal(trap.tainted, false, '「立即重试」必须只写标题，不开 IPC（主窗口没有任何命令授权）');
  assert.equal(doc.title, 'FNOSRETRY:retry');
});
