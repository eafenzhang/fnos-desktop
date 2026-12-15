// 依赖许可证门禁（`tools/check-licenses.mjs`）的判定语义锁。
//
// 为什么这些断言值得写：门禁的价值全在 **OR / AND 的语义**上。把 `MIT OR LGPL-2.1-or-later`
// 读成「也包含 LGPL」会让整个门禁变成没人看的假红（然后有人把它注释掉）；
// 读成「只要有一个宽松就永远通过」则等于没门禁。这里两头都钉住：
//   · `MIT OR GPL-3.0` 必须通过（可以选 MIT）；
//   · `MIT AND GPL-3.0` 必须失败（两者都要满足）；
//   · 未登记的标识符必须失败（新依赖得有人显式说可以）。
// 纯函数测试：不跑 cargo、不连网，`node --test` 直接跑。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const mod = await import('../tools/check-licenses.mjs');
const { licenseAllowed, parseLicenseExpression, atomsOf, checkPackages, packagesFromMetadata } = mod;

test('OR 语义：任选其一 → 只要有一侧宽松就通过', () => {
  assert.equal(licenseAllowed('MIT OR Apache-2.0'), true);
  assert.equal(licenseAllowed('Apache-2.0 OR MIT'), true);
  // 真实存在的组合（r-efi）：不得因为出现了 LGPL 字样就误报
  assert.equal(licenseAllowed('MIT OR Apache-2.0 OR LGPL-2.1-or-later'), true);
  assert.equal(licenseAllowed('MIT OR GPL-3.0'), true, '可以选 MIT 就合法');
  assert.equal(licenseAllowed('GPL-3.0 OR MIT'), true, '顺序无关');
});

test('AND 语义：必须同时满足 → 只要有一侧受限就失败', () => {
  assert.equal(licenseAllowed('BSD-3-Clause AND MIT'), true);
  assert.equal(licenseAllowed('MIT AND GPL-3.0'), false);
  assert.equal(licenseAllowed('GPL-3.0 AND MIT'), false, '顺序无关');
  // 真实的 tinystr / unicode-ident 组合
  assert.equal(licenseAllowed('(MIT OR Apache-2.0) AND Unicode-3.0'), true);
});

test('优先级：AND 高于 OR，括号可覆盖', () => {
  // `A OR B AND C` = `A OR (B AND C)` → MIT 已经足够
  assert.equal(licenseAllowed('MIT OR Apache-2.0 AND GPL-3.0'), true);
  // 括号换成 `(MIT OR Apache-2.0) AND GPL-3.0` → 必须满足 GPL
  assert.equal(licenseAllowed('(MIT OR Apache-2.0) AND GPL-3.0'), false);
});

test('旧式 `/` 写法按 OR 处理（老 crate 用，如 bitflags / walkdir）', () => {
  assert.equal(licenseAllowed('MIT/Apache-2.0'), true);
  assert.equal(licenseAllowed('Unlicense/MIT'), true);
  assert.equal(licenseAllowed('BSD-3-Clause/MIT'), true);
  assert.equal(atomsOf(parseLicenseExpression('MIT/Apache-2.0')).sort().join('|'), 'Apache-2.0|MIT');
});

test('WITH 例外条款是标识符的一部分', () => {
  assert.equal(licenseAllowed('Apache-2.0 WITH LLVM-exception'), true);
  assert.equal(
    licenseAllowed('Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT'),
    true
  );
});

test('未登记 / 空 / 只有受限的许可一律失败（否则门禁形同虚设）', () => {
  for (const bad of [
    'GPL-3.0-only',
    'AGPL-3.0-only',
    'SSPL-1.0',
    'BUSL-1.1',
    'Commons-Clause',
    'PolyForm-Noncommercial-1.0.0',
    'WTFPL', // 未登记：新依赖必须有人显式说可以
    '',
    '   ',
    '(MIT', // 残缺表达式不得被当成通过
  ]) {
    assert.equal(licenseAllowed(bad), false, `必须拒绝：${JSON.stringify(bad)}`);
  }
});

test('atomsOf 取出全部标识符（含 WITH 组合），用于失败时的理由', () => {
  const atoms = atomsOf(parseLicenseExpression('MIT OR (Apache-2.0 AND Unicode-3.0)'));
  assert.deepEqual(atoms.sort(), ['Apache-2.0', 'MIT', 'Unicode-3.0']);
});

test('checkPackages：缺许可证的依赖不能默认宽松', () => {
  const { failures } = checkPackages([
    { name: 'ok', version: '1.0.0', license: 'MIT', licenseFile: '' },
    { name: 'bare', version: '0.1.0', license: '', licenseFile: '' },
    { name: 'licensed-by-file', version: '2.0.0', license: '', licenseFile: 'LICENSE' },
  ]);
  assert.equal(failures.length, 1, `只有 bare 该失败：${failures.join(' / ')}`);
  assert.ok(failures[0].includes('bare@0.1.0'));
});

test('packagesFromMetadata：本仓自己不是依赖（它没有 license 字段，不该拖红）', () => {
  const meta = {
    workspace_members: ['own-id'],
    packages: [
      { id: 'own-id', name: 'fnos-desktop', version: '0.5.3' },
      { id: 'dep-id', name: 'serde', version: '1.0.0', license: 'MIT OR Apache-2.0' },
    ],
  };
  const pkgs = packagesFromMetadata(meta);
  assert.deepEqual(pkgs.map((p) => p.name), ['serde']);
});

test('CI 真的会跑这个门禁（脚本写对了但没人调用等于没有）', () => {
  const ci = readFileSync(new URL('../.github/workflows/release.yml', import.meta.url), 'utf8');
  assert.ok(ci.includes('node tools/check-licenses.mjs'), 'release.yml 必须调用许可证门禁');
});
