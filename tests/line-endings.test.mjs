// 换行符门禁：仓库统一以 LF 入库，工作区也必须是 LF。
//
// 为什么单独一个文件（而不是塞进 contract.test.mjs）：
// - 它挡的是**仓库卫生**，不是跨语言契约，两件事混在一起时 diff 无法按主题拆分；
// - 它要递归遍历整个工作区（contract.test.mjs 只读固定几个文件），IO 特征不同。
//
// 背景：本仓 blob 全是 LF（`core.autocrlf=false`），但开发机是 Windows。编辑器或脚本
// 一旦把文件写成 CRLF，`git diff` 会把整份文件报成「全删全增」——实测 commands.rs 一度
// 显示 16019 行改动而真实改动只有 246 行，review 与 blame 全部失效。`git status` 看不出
// 这种状态（工作区 CRLF 本身合法），只有比对字节才发现。
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

test('工作区换行：受 git 跟踪的文本文件必须是 LF（不要提交 CRLF 噪音）', () => {
  // 为什么需要这条：仓库 blob 全是 LF（`core.autocrlf=false`），但开发机是 Windows。
  // 编辑器 / 脚本只要把文件写成 CRLF，`git diff` 立刻把整份文件报成「全删全增」——
  // 实测 commands.rs 一度显示 16019 行改动而真实改动只有 246 行，review / blame 全废。
  // `git status` 看不出来（工作区状态是合法的），只有比对字节才发现。
  //
  // 覆盖范围：本文本文件所在的仓库根下，所有 .rs/.js/.mjs/.json/.toml/.yml/.md/.html/.css
  // 的**工作区**字节。跳过 vendored（`-text`，本来就要求字节精确）与构建产物。
  const root = new URL('../', import.meta.url);
  // 跳过 vendored（`-text`）、构建产物，以及**被 gitignore 忽略的工具 / 过程产物**
  // （`.superpowers/` SDD 记录、`.mimosa/`、`.playwright-mcp/` 会话状态）：这些不是
  // 入库内容，本用例挡的是「入库文件的 CRLF 噪音」，不该被本地草稿拖红。
  const SKIP = [
    'src-tauri/assets/',
    '.ref/',
    'node_modules/',
    'src-tauri/target/',
    '_spike_tauri/',
    '.superpowers/',
    '.mimosa/',
    '.playwright-mcp/',
  ];
  const EXT = ['.rs', '.js', '.mjs', '.json', '.toml', '.yml', '.yaml', '.html', '.css', '.nsh', '.ps1', '.md'];
  const offenders = [];
  const walk = (dirUrl, rel) => {
    const entries = readdirSync(dirUrl, { withFileTypes: true });
    for (const e of entries) {
      const childRel = rel ? `${rel}/${e.name}` : e.name;
      if (SKIP.some((s) => childRel.startsWith(s))) continue;
      if (e.name === '.git') continue;
      if (e.isDirectory()) {
        walk(new URL(`${e.name}/`, dirUrl), childRel);
      } else if (EXT.some((x) => e.name.endsWith(x))) {
        const bytes = readFileSync(new URL(e.name, dirUrl));
        if (bytes.includes(0x0d)) offenders.push(childRel);
      }
    }
  };
  walk(root, '');
  assert.deepEqual(offenders, [], `这些文件的工作区字节含 CR（应为 LF）：${offenders.join(', ')}`);
});
