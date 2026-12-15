// 设置页的**纯函数层**（零 DOM、零 IPC、零构建链）。
//
// 为什么单独一个文件：这里的多数函数是 **Rust 规则的 JS 镜像**——origin 形状
// （`Url::origin()`）、代理预检（`validate_webview_proxy`）、URL 归一化
// （`config::parse_web_url`）、白名单大小写（`normalize` 里的 `to_ascii_lowercase`）。
// 混在 2100 行的 DOM/IPC 文件里时，既不好为它们写「与 Rust 同义」的锁测试，也不容易
// 看出哪一段真的与宿主对齐。
//
// 约束（与 `ui/settings/` 其余文件一致）：
// - 不 import 任何第三方包（`ui/settings/` 就是 `frontendDist`，零构建链）；
// - 不碰 `document` / `window` / `Tauri`；
// - `settings-page.js` 原样**重导出**这些函数，公开面与拆分前完全一致
//   （`tests/settings-page.test.mjs` 全部按 `page.xxx` 调用，不感知文件边界）。

// ---------- 配置路径 ----------

/** 按 `a.b` 取配置值（取不到给 `undefined`）。 */
export function readPath(obj, path) {
  const parts = String(path || '').split('.');
  let cur = obj;
  for (const p of parts) {
    if (cur == null || typeof cur !== 'object') return undefined;
    cur = cur[p];
  }
  return cur;
}

/** `a.b` + 值 → `set_config` 的 patch（只带这一条，绝不整段覆盖）。 */
export function patchFor(path, value) {
  const parts = String(path || '').split('.');
  if (parts.length !== 2 || !parts[0] || !parts[1]) {
    throw new Error(`配置路径必须是「段.键」：${path}`);
  }
  return { [parts[0]]: { [parts[1]]: value } };
}

// ---------- 字节 / 进度 ----------

/** 字节数 → 人类可读（1.0 MB / 512 KB）。 */
export function formatBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1024) return `${Math.round(n)} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

/** 速度（字节/秒）→ 可读文本；未知/为 0 时给空串（不显示「0 B/s」这种噪声）。 */
export function formatSpeed(bytesPerSec) {
  const n = Number(bytesPerSec);
  if (!Number.isFinite(n) || n <= 0) return '';
  return `${formatBytes(n)}/s`;
}

/**
 * 进度百分比：0–100 的整数；总大小未知时返回 `null`（调用方显示「已下载 X」而不是假进度）。
 * 已下载达到总大小时封顶 100（服务端多报几个字节也不显示 101%）。
 */
export function progressPercent(status) {
  const total = Number(status && status.total);
  const done = Number(status && status.downloaded);
  if (!Number.isFinite(total) || total <= 0 || !Number.isFinite(done) || done < 0) return null;
  return Math.max(0, Math.min(100, Math.floor((done / total) * 100)));
}

/** 「更新」分页主文案（阶段 → 一句话）。 */
export function updateHeadline(status) {
  const s = status && typeof status === 'object' ? status : {};
  const latest = typeof s.latest === 'string' ? s.latest : '';
  switch (s.phase) {
    case 'checking': return '正在检查更新…';
    case 'downloading': return latest ? `正在下载 ${latest}…` : '正在下载更新…';
    case 'ready': return typeof s.message === 'string' && s.message ? s.message : '新版本已下载。';
    case 'installing': return '正在安装并重启…';
    case 'error': return typeof s.message === 'string' && s.message ? s.message : '更新失败。';
    case 'upToDate': return typeof s.message === 'string' && s.message ? s.message : '已是最新版本。';
    default: return '从 GitHub Releases 检查新版本；有新版本会自动下载。';
  }
}

/** 按钮状态：检查按钮在跑的时候置灰；「安装并重启」只在就绪时出现。 */
export function updateButtons(status) {
  const phase = status && status.phase;
  return {
    checkDisabled: phase === 'checking' || phase === 'downloading' || phase === 'installing',
    installVisible: phase === 'ready',
  };
}

/**
 * 是否还需要继续 350ms 轮询更新状态。
 *
 * 只有进行中的三个阶段需要实时进度；`idle` / `upToDate` / `ready` / `error` 都是终态，
 * 停留在这个分页上没必要每秒调 3 次 IPC（旧实现会一直轮询到切走分页）。
 */
export function updatePollingActive(status) {
  const phase = status && status.phase;
  return phase === 'checking' || phase === 'downloading' || phase === 'installing';
}

/** 进度条下方左侧文本（百分比；总量未知时退回「已下载」）。 */
export function progressText(status) {
  const pct = progressPercent(status);
  const done = Number(status && status.downloaded) || 0;
  const total = Number(status && status.total);
  if (pct === null) return `已下载 ${formatBytes(done)}`;
  return `${pct}% · ${formatBytes(done)} / ${formatBytes(total)}`;
}

/** 进度条下方右侧文本（速度；未知时给空串）。 */
export function progressSpeed(status) {
  return formatSpeed(status && status.bytesPerSec);
}

// ---------- URL / origin（Rust 镜像） ----------

/**
 * 页面代理的客户端预检（与 Rust `validate_webview_proxy` 同一约束；空串合法）。
 *
 * Rust 那一侧的规则（`commands.rs::validate_webview_proxy`）：协议 ∈ {http,https,socks5}、
 * 必须有 host、不带 userinfo、path 为空或 `/`、不带 query/fragment、不含空白。
 * 两边分叉的后果是「界面说能用、宿主拒绝」或反过来。
 */
export function validWebviewProxy(raw) {
  const p = String(raw == null ? '' : raw).trim();
  if (!p) return true;
  if (/\s/.test(p)) return false;
  try {
    const u = new URL(p);
    if (!['http:', 'https:', 'socks5:'].includes(u.protocol)) return false;
    if (!u.hostname) return false;
    if (u.username || u.password) return false;
    if (u.pathname !== '/' && u.pathname !== '') return false;
    if (u.search || u.hash) return false;
    return true;
  } catch (e) {
    return false;
  }
}

/**
 * 首次引导里的 NAS 地址：只接受绝对 http(s) 且带主机名；返回规范化后的 URL（失败 `null`）。
 * 与 Rust 的 `config::parse_web_url` 同一语义（不做「补 http://」之类的猜测）。
 */
export function normalizeNasUrl(raw) {
  try {
    const u = new URL(String(raw || '').trim());
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    if (!u.hostname) return null;
    return u.toString();
  } catch (e) {
    return null;
  }
}

/**
 * 私网 / 本机 host 判定：自签证书几乎只出现在这些地址上。
 * 覆盖 192.168.x.x、10.x.x.x、172.16–31.x.x、127.x.x.x、`*.local` 与无点主机名（如 nas / localhost）。
 * 纯函数，只吃 host（不含端口）；大小写不敏感，末尾的点按 FQDN 写法忽略。
 * 非法的 IPv4 形状（如 999.1.1.1）按域名处理，不误判成私网。
 */
export function isPrivateHost(rawHost) {
  const h = String(rawHost == null ? '' : rawHost).trim().toLowerCase().replace(/\.$/, '');
  if (!h) return false;
  if (h.endsWith('.local')) return true;
  // 无点主机名：局域网机器名、localhost，以及 `[::1]` 这类 IPv6 字面量
  if (!h.includes('.')) return true;
  const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(h);
  if (!m) return false;
  const octets = m.slice(1).map(Number);
  if (octets.some((n) => n > 255)) return false;
  const [a, b] = octets;
  return a === 10 || a === 127 || (a === 192 && b === 168) || (a === 172 && b >= 16 && b <= 31);
}

/** 自签证书引导的行内提示文案（提示与单测共用这一份）。 */
export const CERT_HINT_TEXT = '自签证书需要开启此项，开启后需重启程序生效';

/**
 * 保存的地址是否该给「自签证书」引导：私网 / 本机 host，或端口 5666（fnOS 默认的 HTTPS 端口）。
 * 只看地址，不看配置——是否真的证书校验失败，用户点「测试连接」即可确认。
 */
export function needsSelfSignedHint(rawUrl) {
  let u;
  try {
    u = new URL(String(rawUrl == null ? '' : rawUrl).trim());
  } catch (e) {
    return false;
  }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') return false;
  return isPrivateHost(u.hostname) || u.port === '5666';
}

/** `https://x/` → `https://x`（解析失败给空串；与 Rust `Url::origin()` 同一形状）。 */
export function originOf(raw) {
  try {
    const u = new URL(String(raw || '').trim());
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return '';
    return u.origin;
  } catch (e) {
    return '';
  }
}

// ---------- 白名单 / 地址簿 ----------

/** 白名单里是否已有这个 origin（大小写不敏感；Rust 落在配置里的是小写）。 */
export function originsInclude(origins, origin) {
  const o = String(origin || '').toLowerCase();
  if (!o) return false;
  return Array.isArray(origins) && origins.some((x) => String(x).toLowerCase() === o);
}

/** 切换后的新白名单（去掉大小写重复项；空 origin 原样返回）。 */
export function toggleOrigin(origins, origin, on) {
  const list = Array.isArray(origins) ? origins.filter((x) => typeof x === 'string' && x) : [];
  const o = String(origin || '').toLowerCase();
  if (!o) return list;
  const without = list.filter((x) => x.toLowerCase() !== o);
  return on ? [...without, o] : without;
}

/** 地址簿比较键：规范化 URL（解析失败退回 trim 原文）。 */
export function nasProfileKey(raw) {
  return normalizeNasUrl(raw) || String(raw == null ? '' : raw).trim();
}

/** NAS 地址簿的默认名称：URL 的 host（解析失败给空串）。 */
export function nasProfileNameFromUrl(raw) {
  try {
    return new URL(String(raw || '').trim()).hostname || '';
  } catch (e) {
    return '';
  }
}

// ---------- 首启引导 / 搜索 ----------

/**
 * 首次引导是否展示：全新安装（`meta.firstRun`）且本地存储还没记过 `onboardingDone`。
 * 纯函数，供单测与启动路径共用。
 */
export function shouldShowWelcome(meta, localStore) {
  const done = localStore && typeof localStore === 'object'
    ? String(localStore.onboardingDone || '')
    : '';
  return !!(meta && meta.firstRun) && done !== 'true';
}

/** 设置搜索：空白查询匹配一切；否则大小写不敏感子串。 */
export function matchesSetting(text, query) {
  const q = String(query == null ? '' : query).trim().toLowerCase();
  if (!q) return true;
  return String(text == null ? '' : text).toLowerCase().includes(q);
}

// ---------- 壁纸 ----------

/** data URL → 纯 base64（`import_wallpaper` 只收 base64）。 */
export function stripDataUrl(dataUrl) {
  const s = String(dataUrl || '');
  const comma = s.indexOf(',');
  if (comma < 0 || !s.slice(0, comma).includes(';base64')) return null;
  return s.slice(comma + 1);
}

// ---------- 自定义代码上限 ----------

/** 自定义 CSS / JS 的配置路径（宿主对这两个键有单键字节上限）。 */
export const CUSTOM_CODE_PATHS = ['local.customCssCode', 'local.customJsCode'];

/** 是否是需要查上限的自定义代码键。 */
export function isCustomCodePath(path) {
  return CUSTOM_CODE_PATHS.includes(String(path || ''));
}

/**
 * 字符串的 UTF-8 字节数。
 *
 * **不能用 `String.length`**：那是 UTF-16 码元数。上限是 Rust 侧按 `str::len()`（UTF-8
 * 字节）判的，中文注释一多，`length` 会比字节数小近 3 倍——设置页放行、`set_config`
 * 拒绝，用户看到的是「改了没保存」而不是「超了」。按码点遍历，代理对算一个码点。
 */
export function utf8ByteLength(text) {
  const s = String(text == null ? '' : text);
  let bytes = 0;
  for (const ch of s) {
    const cp = ch.codePointAt(0);
    if (cp < 0x80) bytes += 1;
    else if (cp < 0x800) bytes += 2;
    else if (cp < 0x10000) bytes += 3;
    else bytes += 4;
  }
  return bytes;
}

/**
 * 自定义代码是否超限。
 *
 * `maxBytes <= 0`（宿主没下发 / 老版本宿主）时一律放行——真正收口的是 Rust 的
 * `set_config`，这里只是省掉一趟「传几百 KB 过去再被拒」的 IPC。
 */
export function customCodeTooLarge(text, maxBytes) {
  const max = Number(maxBytes);
  if (!Number.isFinite(max) || max <= 0) return false;
  return utf8ByteLength(text) > max;
}
