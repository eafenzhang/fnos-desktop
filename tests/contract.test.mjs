// 跨语言契约锁（Task 13b fix round 1；T14g 修复轮 3 更新）。
//
// 背景：本壳有两处「同一个事实被写在两种语言里」的地方，T13b 的评审各点了一条：
//   1. `MAX_WALLPAPER_BYTES` —— Rust（`config.rs` 是唯一的数值来源，`injector.rs` 只是别名）。
//      T14g 修复轮 3 起设置页自己做壁纸导入，但它**不再复制**这个上限（宿主 `import_wallpaper`
//      是唯一闸门），所以这里钉住的是「只有一个来源」这件事本身。
//   2. 「应用项列表」通道的 type 集合 —— `report.rs`（分流判据）、`page-items.js`（逐项 UI
//      认哪个 type）、`shim.js`（哪条应答值得瘦身/上报）三处。Minor 4 的成因正是两侧不一致：
//      宿主只认 ITEMS，而 UI 认 ITEMS + TITLES，于是 titles 那条应答会被塞进状态槽。
//
// 这些锁**解析源码文本**而不是调用函数：Rust 常量在测试进程里拿不到，而「读源码」恰好是
// 最直接、也最不会被重构骗过的比对方式（正则只吃固定形状的 `pub const` 声明）。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';

const read = (rel) => readFileSync(new URL(rel, import.meta.url), 'utf8');

test('NOTICE 的 SHA-256/大小表与 vendored 文件逐项一致，commit 与 injector 常量一致', () => {
  const notice = read('../src-tauri/assets/fnos-mods/NOTICE');
  const pinned = notice.match(/Pinned commit: ([0-9a-f]{40})/);
  assert.ok(pinned, 'NOTICE 必须有 Pinned commit');
  const injector = read('../src-tauri/src/injector.rs');
  const constant = injector.match(/pub const MODS_COMMIT: &str = "([0-9a-f]{40})";/);
  assert.ok(constant, 'injector.rs 必须有 MODS_COMMIT');
  assert.equal(constant[1], pinned[1], 'NOTICE 与 injector 的 vendored commit 必须一致');
  const base = new URL('../src-tauri/assets/fnos-mods/', import.meta.url);
  let count = 0;
  for (const line of notice.split(/\r?\n/)) {
    const m = /^\s+([0-9a-f]{64})\s+(\d+)\s+(\S+)$/.exec(line);
    if (!m) continue;
    const [, hash, size, rel] = m;
    const bytes = readFileSync(new URL(rel, base));
    assert.equal(bytes.length, Number(size), `${rel} 的大小与 NOTICE 不一致`);
    assert.equal(
      createHash('sha256').update(bytes).digest('hex'),
      hash,
      `${rel} 的 SHA-256 与 NOTICE 不一致`
    );
    count += 1;
  }
  assert.ok(count >= 25, 'NOTICE 哈希表不应为空');
});

test('版本号三处一致：package.json / tauri.conf.json / Cargo.toml', () => {
  // 发版靠 tag 与两处版本人工同步；任何一处漂移都会让「装完还是旧版、永远提示更新」
  // 或者让 CI 发布的安装包版本与 tag 不符。这里从源头钉住。
  const pkg = JSON.parse(read('../package.json'));
  const conf = JSON.parse(read('../src-tauri/tauri.conf.json'));
  const cargo = read('../src-tauri/Cargo.toml').match(/^version = "([^"]+)"/m);
  assert.ok(cargo, 'Cargo.toml 必须有顶层 version');
  assert.equal(pkg.version, conf.version, 'package.json 与 tauri.conf.json 版本必须一致');
  assert.equal(cargo[1], conf.version, 'Cargo.toml 与 tauri.conf.json 版本必须一致');
});

const CONFIG_RS = read('../src-tauri/src/config.rs');
const INJECTOR_RS = read('../src-tauri/src/injector.rs');
const REPORT_RS = read('../src-tauri/src/report.rs');
const PAGE_ITEMS_JS = read('../ui/settings/page-items.js');
const SHIM_JS = read('../src-tauri/inject/shim.js');
const SETTINGS_PAGE_JS = read('../ui/settings/settings-page.js');

/** 上游 `content-script.js:2853-2855` 同一个分支里的两个请求类型（这份清单是事实来源）。 */
const APP_ITEM_TYPES = [
  'FNOS_GET_LAUNCHPAD_APP_ITEMS',
  'FNOS_GET_LAUNCHPAD_APP_TITLES',
];

/** 取 `pub const NAME: &str = "…";` 的字面量值。 */
function rustStrConst(src, name) {
  const m = src.match(new RegExp(`pub const ${name}: &str = "([^"]+)";`));
  assert.ok(m, `${name} 必须是一条字面量 pub const`);
  return m[1];
}

/** 把 `[A, B]` 这种「常量名列表」解析成常量值列表。 */
function rustConstList(src, listRaw) {
  return listRaw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .map((name) => rustStrConst(src, name));
}

test('壁纸大小上限只有一个来源：config.rs 常量，injector 别用别名，设置页不复制数值', () => {
  const m = CONFIG_RS.match(/pub const MAX_WALLPAPER_BYTES: usize = ([^;]+);/);
  assert.ok(m, 'config.rs 必须有 `pub const MAX_WALLPAPER_BYTES: usize = …;`');
  const expr = m[1].trim().replace(/_/g, '');
  // 只允许字面量乘法：不要为了「能求值」而把整段 Rust 丢进 eval
  assert.match(expr, /^[0-9*\s]+$/, `只接受字面量乘法表达式，实为 ${expr}`);
  const rustValue = Function(`"use strict";return (${expr});`)();
  assert.equal(rustValue, 8 * 1024 * 1024, 'Rust 常量本身必须是 8 MiB');
  // injector.rs 不许再写一个独立的数值：它只能是 config 常量的别名（同一份事实只有一个来源）
  assert.match(
    INJECTOR_RS,
    /pub const MAX_WALLPAPER_BYTES: usize = config::MAX_WALLPAPER_BYTES;/,
    'injector.rs 的上限必须是 config::MAX_WALLPAPER_BYTES 的别名，不得复制字面量'
  );
  // T14g 修复轮 3：设置页自己导入壁纸，但闸门只在宿主（`import_wallpaper` 的
  // `store_wallpaper`）。设置页#import 若再写一份上限，就会出现「界面说超限、宿主照收」。
  assert.ok(
    !SETTINGS_PAGE_JS.includes('MAX_WALLPAPER_BYTES'),
    '设置页不得复制壁纸上限（唯一来源是 config.rs / store_wallpaper）'
  );
});

test('跨语言：应用项通道的 type 集合（report.rs == app.js == shim.js）', () => {
  // ---- report.rs：两个 type 常量 + 分流集合
  const items = rustStrConst(REPORT_RS, 'APP_ITEMS_TYPE');
  const titles = rustStrConst(REPORT_RS, 'APP_ITEMS_TITLES_TYPE');
  const arr = REPORT_RS.match(/pub const APP_ITEMS_TYPES: \[&str; (\d+)\] = \[([^\]]+)\];/);
  assert.ok(arr, 'report.rs 必须有 `pub const APP_ITEMS_TYPES: [&str; N] = […];`');
  const declaredLen = Number(arr[1]);
  const rustList = rustConstList(REPORT_RS, arr[2]);
  assert.equal(rustList.length, declaredLen, '声明的长度必须与元素个数一致（防漏写一个）');
  assert.deepEqual(
    [...rustList].sort(),
    [...APP_ITEM_TYPES].sort(),
    '宿主的分流集合必须恰好是上游同一个 if 里的那两个 type'
  );
  assert.deepEqual([items, titles].sort(), [...APP_ITEM_TYPES].sort());

  // ---- page-items.js：设置页认哪些 type（逐项 UI 的数据来源）
  const jsArr = PAGE_ITEMS_JS.match(/const APP_ITEM_REPORT_TYPES = \[([^\]]+)\];/);
  assert.ok(jsArr, 'app.js 必须有 `const APP_ITEM_REPORT_TYPES = […];`');
  const jsList = [...jsArr[1].matchAll(/'([^']+)'/g)].map((m) => m[1]);
  assert.deepEqual(
    [...jsList].sort(),
    [...rustList].sort(),
    '设置窗与宿主的分流集合必须相等（Minor 4：titles 曾经只在一侧）'
  );

  // ---- shim.js：`isAppItemsType` 的判据（瘦身 / 上报 / 「空列表不回传」都用它）
  const fn = SHIM_JS.match(/function isAppItemsType\(type\) \{([\s\S]*?)\n {2}\}/);
  assert.ok(fn, 'shim.js 必须有 isAppItemsType');
  const shimList = [...fn[1].matchAll(/'([^']+)'/g)].map((m) => m[1]);
  assert.deepEqual(
    [...shimList].sort(),
    [...rustList].sort(),
    'shim 的判据必须与宿主/设置窗一致（否则一条应答在两侧有两种解释）'
  );
  // `TITLES` 这个 type 本壳**从不主动请求**（shim 只发 ITEMS，见 `requestAppItems`）：它出现在
  // 判据里唯一的理由是「上游会用同一个形状应答它」。所以 TITLES 的字面量只允许出现在
  // `isAppItemsType` 与 `REPORT_TYPES`（宿主允许表的页面侧镜像）这两处。
  const titlesLines = SHIM_JS
    .split('\n')
    .map((line, i) => [i + 1, line.trim()])
    .filter(([, line]) => line.includes('FNOS_GET_LAUNCHPAD_APP_TITLES'))
    .filter(([, line]) => !/^FNOS_GET_LAUNCHPAD_APP_TITLES: 1,$/.test(line))
    .filter(([, line]) => !/^return type === 'FNOS_GET_LAUNCHPAD_APP_ITEMS'/.test(line));
  assert.deepEqual(
    titlesLines,
    [],
    `TITLES 只允许出现在 isAppItemsType 与 REPORT_TYPES 里：${JSON.stringify(titlesLines)}`
  );
test('跨语言：飞牛域名族清单（injector::FNOS_FAMILY_DOMAINS == content-script 的签名正则）', () => {
  // 这是本仓**最后一处**没有机器校验的镜像判据（架构基线 P0-1 第 3 份）：
  // - 页面侧闸门用 `injector::FNOS_FAMILY_DOMAINS` 生成正则（**放行**载荷）；
  // - 上游 `content-script.js` 的 `hasFnOSSignature` 用另一份字面量正则（**决定自己装不装**）。
  // 两份清单一旦分叉，表现是「闸门放行了，上游自己不注入」或反过来——都极难查
  // （状态条说已识别、页面却是原生样式）。这里把两份清单钉成集合相等。
  const rm = INJECTOR_RS.match(
    /pub const FNOS_FAMILY_DOMAINS: \[&str; (\d+)\] = \[([^\]]+)\];/
  );
  assert.ok(
    rm,
    'injector.rs 必须有 `pub const FNOS_FAMILY_DOMAINS: [&str; N] = […];`（清单只有一处）'
  );
  const declared = Number(rm[1]);
  const rustDomains = [...rm[2].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  assert.equal(rustDomains.length, declared, '声明的长度必须与元素个数一致（防漏写一个）');
  assert.equal(declared, 4, '域名族恰好 4 个（上游同一份清单）');

  // 上游那一侧：从 hasFnOSSignature 里读出 `(\.fnnas\.cn)$|…` 这串正则。
  const snip = read('../src-tauri/assets/fnos-mods/content-script.js');
  const fn = snip.match(/function hasFnOSSignature\(\) \{([\s\S]*?)\n {2}\}/);
  assert.ok(fn, 'content-script.js 必须有 hasFnOSSignature');
  const re = fn[1].match(/const domainRegex = \/(.+?)\/i;/);
  assert.ok(re, 'hasFnOSSignature 必须有 `/…/i` 形式的 domainRegex');
  // 只要 `(\.domain\.tld)$` 这种固定形状：去掉分组与锚点，再把 `\.` 还原成 `.`
  // （正则源码里的反斜杠要按字面量匹配，所以源码里两个反斜杠 = 测试正则里的一个）。
  const upstreamDomains = [...re[1].matchAll(/\(\\\.([a-z0-9.\\-]+)\)\$?/g)].map((m) =>
    m[1].replace(/\\/g, '')
  );
  assert.ok(upstreamDomains.length > 0, '上游正则里必须能解析出域名（形状变了就更新本锁）');

  assert.deepEqual(
    [...rustDomains].sort(),
    [...upstreamDomains].sort(),
    '闸门放行集合必须与上游签名判据逐项相等：任一侧增删域名都会让两处判据分叉'
  );
  // 裸域不得出现在闸门清单里（上游正则也要求前导点，两边同义）
  for (const d of rustDomains) {
    assert.ok(!d.startsWith('.'), `FNOS_FAMILY_DOMAINS 里的域名不得带前导点：${d}`);
  }
});

});
