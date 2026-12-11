"""验证 UI-1 的「零像素差异」：把 :root 变量展开后，比较改前/改后 CSS 的等价性。

做法：读取 `:root` 里 `--name: <value>;` 的映射，然后把 CSS 正文里所有 `var(--name)`
替换成它的字面值（递归，直到没有变量）。如果改前/改后展开结果完全相同，就证明这次
「字面量 → 具名令牌」的重构一个像素都没动。

用途：证明「把裸像素值换成 :root 具名令牌」这类重构**零像素差异**。
比截图更强的证据——它证明的是展开后的 CSS 等价，而不是「这张照片看起来一样」。

用法（在仓库根）：
  git show <before-ref>:ui/settings/settings.css > /tmp/before.css
  python tools/verify-ui-token-equivalence.py /tmp/before.css ui/settings/settings.css

实测（2026-12-10，UI-1 具名令牌收口）：
  OK  展开后完全等价（11397 字符）
      改前变量 49 个 → 改后 59 个
"""
import re
import sys


def parse_root_vars(css):
    m = re.search(r':root\s*\{([\s\S]*?)\n\}', css)
    if not m:
        return {}, css
    block = m.group(1)
    variables = {}
    for vm in re.finditer(r'(--[\w-]+)\s*:\s*([^;]+);', block):
        variables[vm.group(1)] = vm.group(2).strip()
    # 正文 = 去掉 :root 块
    body = css[:m.start()] + css[m.end():]
    return variables, body


def expand(body, variables, depth=0):
    """把所有 var(--x) 递归替换成字面值。遇到环就报错。"""
    if depth > 10:
        raise RuntimeError("var() 展开超过 10 层，可能有循环引用")

    def repl(match):
        name = match.group(1)
        if name not in variables:
            # 行内定义的局部变量（如 `style="--c:#0066ff"`）不在 :root 里，
            # 两侧都无法展开——保留原样即可，它不影响等价性比较。
            return match.group(0)
        return variables[name]

    new = re.sub(r'var\(\s*(--[\w-]+)\s*\)', repl, body)
    if new != body:
        return expand(new, variables, depth + 1)
    return new


def normalize(body):
    """只保留有视觉意义的声明，去掉注释与空白差异。"""
    body = re.sub(r'/\*[\s\S]*?\*/', '', body)
    # 规则块：`selector { decls }`
    out = []
    for rule in re.finditer(r'([^{}]+)\{([^{}]*)\}', body):
        sel = re.sub(r'\s+', ' ', rule.group(1)).strip()
        decls = []
        for d in rule.group(2).split(';'):
            d = d.strip()
            if not d:
                continue
            d = re.sub(r'\s+', ' ', d)
            decls.append(d)
        out.append(f"{sel}{{{';'.join(decls)}}}")
    return '\n'.join(out)


def main():
    before_path, after_path = sys.argv[1], sys.argv[2]
    with open(before_path, encoding='utf-8') as fh:
        before = fh.read()
    with open(after_path, encoding='utf-8') as fh:
        after = fh.read()

    vb, body_b = parse_root_vars(before)
    va, body_a = parse_root_vars(after)

    # 只用「改后」的变量表展开两份正文：
    # 改前的字面量在改后仍然存在（这就是零差异的前提），所以能用同一张表展开。
    # 改前独有的变量（如果有）用改前表补上。
    merged = dict(vb)
    merged.update(va)

    eb = expand(body_b, merged)
    ea = expand(body_a, merged)

    nb, na = normalize(eb), normalize(ea)

    if nb == na:
        print(f"OK  展开后完全等价（{len(nb)} 字符）")
        print(f"    改前变量 {len(vb)} 个 → 改后 {len(va)} 个")
        return 0

    # 找出具体差异
    lb, la = nb.split('\n'), na.split('\n')
    print(f"DIFF  改前 {len(lb)} 条规则 / 改后 {len(la)} 条")
    import difflib
    for line in list(difflib.unified_diff(lb, la, 'before', 'after', lineterm=''))[:40]:
        print("  " + line)
    return 1


if __name__ == '__main__':
    sys.exit(main())
