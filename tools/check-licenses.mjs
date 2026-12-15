#!/usr/bin/env node
// 依赖许可证门禁：**任何一个依赖的许可证表达式的合法选择里出现了「不可分发」的许可，
// 就直接失败**，而不是等发版时才发现。
//
// 为什么不用 cargo-deny / cargo-license：
// - 仓库的纪律是「跑测试不需要任何第三方工具」（`package.json` 零依赖、前端契约测试
//   只用 `node:test`）。cargo-deny 要 `cargo install` 一路编译十分钟，还得锁版本；
// - 它的裁决逻辑对我们真正关心的那件事（**许可证表达式的 OR / AND 语义**）是一样的，
//   而我们只需要「表达式 → 能不能分发」这一个判断，几十行就够，还看得懂。
//
// 语义（这是本脚本的全部要害）：
// - `A OR B` = 使用者可以**任选其一** → 只要有一侧可接受就通过
//   （`MIT OR Apache-2.0 OR LGPL-2.1-or-later` 这种必须靠 OR 语义才不会误报）；
// - `A AND B` = 必须**同时满足** → 每一侧都必须可接受；
// - 未知标识符一律失败：新依赖带来新许可证时，得有人明确地说「这条可以」。
//
// 用法：
//   node tools/check-licenses.mjs                 # 跑 `cargo metadata` 后逐个判定
//   node tools/check-licenses.mjs --json <file>   # 用已导出的 metadata（离线 / 调试）
//   node tools/check-licenses.mjs --list          # 连同全部许可证分布一起打印
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { dirname, resolve } from 'node:path';

/** 可接受的基础标识符（宽松许可：无源码披露义务，或可清楚地只取宽松一侧）。 */
export const ALLOWED = new Set([
  '0BSD',
  'Apache-2.0',
  'Apache-2.0 WITH LLVM-exception',
  'BSL-1.0',
  'CC0-1.0',
  'CDLA-Permissive-2.0',
  'BSD-2-Clause',
  'BSD-3-Clause',
  'ISC',
  'MIT',
  'MIT-0',
  'MITNFA',
  'MPL-2.0', // 弱著佐权，**文件级**：不改这些文件就无需披露。改动过的文件要开源。
  'OpenSSL',
  'Unicode-3.0',
  'Unicode-DFS-2016',
  'Unlicense',
  'X11',
  'Zlib',
]);

/**
 * 明确禁止的标识符（出现即可分发性问题；只在表达式里**唯一可选**时才会真的失败，
 * 因为 `MIT OR GPL-3.0` 依然可以走 MIT —— 这正是 OR 语义存在的意义）。
 */
export const DENIED = new Set([
  'AGPL-3.0',
  'AGPL-3.0-only',
  'AGPL-3.0-or-later',
  'BUSL-1.1',
  'CC-BY-NC-4.0',
  'Commons-Clause',
  'Elastic-2.0',
  'GPL-2.0',
  'GPL-2.0-only',
  'GPL-2.0-or-later',
  'GPL-3.0',
  'GPL-3.0-only',
  'GPL-3.0-or-later',
  'JSON',
  'PolyForm-Noncommercial-1.0.0',
  'SSPL-1.0',
]);

/**
 * 把 `A OR B AND (C OR D)` 解析成树（`{op:'or'|'and', left, right}` / `{atom}`）。
 *
 * SPDX 的优先级是 **AND 高于 OR**（`A OR B AND C` = `A OR (B AND C)`），解析必须照它来，
 * 否则 `MIT OR Apache-2.0 AND MPL-2.0` 会被读成 `(MIT OR Apache-2.0) AND MPL-2.0`——
 * 结论不变但理由变了，而理由是给人看的。括号显式覆盖优先级。
 */
export function parseLicenseExpression(expr) {
  const tokens = [];
  // 旧式写法用 `/` 表示双许（`MIT/Apache-2.0`、`Unlicense/MIT`）——语义就是 OR。
  // SPDX 标识符里不存在 `/`（对照 https://spdx.org/licenses 的 id 字符集），所以直接替换安全。
  const src = String(expr == null ? '' : expr).replace(/\//g, ' OR ');
  let i = 0;
  while (i < src.length) {
    const ch = src[i];
    if (ch === ' ' || ch === '\t') {
      i += 1;
      continue;
    }
    if (ch === '(' || ch === ')') {
      tokens.push({ type: ch });
      i += 1;
      continue;
    }
    // 标识符：读到空白 / 括号为止；`WITH` 作为运算符（例外条款跟在后一个标识符上）
    const start = i;
    while (i < src.length && !' \t()'.includes(src[i])) i += 1;
    const word = src.slice(start, i);
    if (word === 'AND' || word === 'OR') tokens.push({ type: word.toLowerCase() });
    else if (word === 'WITH') tokens.push({ type: 'with' });
    else tokens.push({ type: 'atom', value: word });
  }

  let pos = 0;
  // 括号不配对 / 结尾有多余记号 → 表达式残缺。**必须当成失败**：把 `(MIT` 读成 `MIT`
  // 会让门禁对畸形数据放行，而畸形数据恰恰是不该被信任的那类。
  let broken = false;
  const peek = () => tokens[pos];
  const eat = (type) => {
    if (!peek() || peek().type !== type) return false;
    pos += 1;
    return true;
  };

  // primary := atom [WITH atom] | '(' or ')'
  const parsePrimary = () => {
    if (eat('(')) {
      const inner = parseOr();
      if (!eat(')')) broken = true;
      return inner;
    }
    const tok = peek();
    if (!tok || tok.type !== 'atom') return { atom: '' };
    pos += 1;
    let value = tok.value;
    // `Apache-2.0 WITH LLVM-exception` 是一个整体标识符（许可 + 例外条款）
    if (eat('with')) {
      const exc = peek();
      if (exc && exc.type === 'atom') {
        pos += 1;
        value = `${value} WITH ${exc.value}`;
      }
    }
    return { atom: value };
  };
  const parseAnd = () => {
    let left = parsePrimary();
    while (eat('and')) left = { op: 'and', left, right: parsePrimary() };
    return left;
  };
  const parseOr = () => {
    let left = parseAnd();
    while (eat('or')) left = { op: 'or', left, right: parseAnd() };
    return left;
  };

  if (!tokens.length) return { atom: '' };
  const tree = parseOr();
  if (pos !== tokens.length) broken = true;
  return broken ? { atom: '' } : tree;
}

/** 表达式里出现的所有基础标识符（去重、保序）——用于报告「有哪些许可被依赖」。 */
export function atomsOf(node, out = []) {
  if (!node) return out;
  if (node.atom !== undefined) {
    if (!out.includes(node.atom)) out.push(node.atom);
    return out;
  }  atomsOf(node.left, out);
  atomsOf(node.right, out);
  return out;
}

/**
 * 判定：这个许可证表达式的**合法选择**里，是否存在全部可接受的一组？
 *
 * - `OR`：任一侧可接受即可（使用者可以选）；
 * - `AND`：两侧都必须可接受；
 * - 未知标识符 → 不可接受（必须有人显式登记，否则门禁形同虚设）。
 */
export function licenseAllowed(expr) {
  const tree = typeof expr === 'string' ? parseLicenseExpression(expr) : expr;
  return evaluate(tree);
}

function evaluate(node) {
  if (!node) return false;
  if (node.atom !== undefined) {
    const atom = String(node.atom).trim();
    if (!atom) return false;
    if (DENIED.has(atom)) return false;
    return ALLOWED.has(atom);
  }
  if (node.op === 'or') return evaluate(node.left) || evaluate(node.right);
  if (node.op === 'and') return evaluate(node.left) && evaluate(node.right);
  return false;
}

/** 从 `cargo metadata` 的输出里挑出需要判定的包（本仓自己不算依赖）。 */
export function packagesFromMetadata(meta) {
  const pkgs = Array.isArray(meta && meta.packages) ? meta.packages : [];
  const own = new Set(
    (Array.isArray(meta && meta.workspace_members) ? meta.workspace_members : []).map(String)
  );
  return pkgs.filter((p) => !own.has(String(p.id))).map((p) => ({
    name: String(p.name),
    version: String(p.version),
    license: typeof p.license === 'string' ? p.license : '',
    licenseFile: typeof p.license_file === 'string' ? p.license_file : '',
  }));
}

/** 纯判定（不碰文件系统）：返回 `{ failures, distributions }`。 */
export function checkPackages(pkgs) {
  const failures = [];
  const distributions = new Map();
  for (const p of pkgs) {
    const label = `${p.name}@${p.version}`;
    // 没写许可证的依赖：不能默认它宽松。必须显式处理（本仓自己已在上面被排除）。
    if (!p.license && !p.licenseFile) {
      failures.push(`${label}：没有 license 字段（也无法从 LICENSE 文件推断），需人工确认`);
      continue;
    }
    if (!p.license) continue; // 只有 LICENSE 文件：cargo 没给表达式，人工登记过即可
    const expr = p.license;
    distributions.set(expr, (distributions.get(expr) || 0) + 1);
    if (!licenseAllowed(expr)) {
      const tree = parseLicenseExpression(expr);
      const atoms = atomsOf(tree);
      const denied = atoms.filter((a) => DENIED.has(a));
      const unknown = atoms.filter((a) => !ALLOWED.has(a) && !DENIED.has(a));
      const why = [];
      if (!atoms.length) why.push('许可证表达式无法解析');
      if (denied.length) why.push(`禁止的许可：${denied.join(', ')}`);
      if (unknown.length) why.push(`未登记的许可：${unknown.join(', ')}`);
      failures.push(`${label}：${expr}${why.length ? `（${why.join('；')}）` : ''}`);
    }
  }
  return { failures, distributions };
}

function main(argv) {
  const args = argv.slice(2);
  const jsonAt = args.indexOf('--json');
  const list = args.includes('--list');

  let meta;
  if (jsonAt >= 0) {
    meta = JSON.parse(readFileSync(args[jsonAt + 1], 'utf8'));
  } else {
    const here = dirname(fileURLToPath(import.meta.url));
    const manifest = resolve(here, '..', 'src-tauri', 'Cargo.toml');
    // `--locked`：Cargo.lock 与 Cargo.toml 不一致时立刻失败，而不是悄悄换版本
    const raw = execFileSync(
      'cargo',
      ['metadata', '--format-version', '1', '--locked', '--manifest-path', manifest],
      { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 }
    );
    meta = JSON.parse(raw);
  }

  const pkgs = packagesFromMetadata(meta);
  const { failures, distributions } = checkPackages(pkgs);

  if (list) {
    console.log(`依赖包：${pkgs.length}`);
    for (const expr of [...distributions.keys()].sort()) {
      const mark = licenseAllowed(expr) ? '  ' : '✗ ';
      console.log(`${mark}${String(distributions.get(expr)).padStart(3)}  ${expr}`);
    }
  }

  if (failures.length) {
    console.error(`\n✗ 许可证门禁失败（${failures.length} 个依赖）：`);
    for (const line of failures) console.error(`  - ${line}`);
    console.error(
      '\n处置：换成宽松许可的替代依赖；或确认为误判后在 tools/check-licenses.mjs 的\n' +
        'ALLOWED 里登记（并在 commit message 里写清依据）。'
    );
    return 1;
  }
  console.log(`✓ 许可证门禁通过：${pkgs.length} 个依赖，全部落在已登记的宽松许可里`);
  return 0;
}

// 直接运行时才连 cargo（被测试 import 时只拿纯函数，零副作用、零子进程）。
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = main(process.argv);
}
