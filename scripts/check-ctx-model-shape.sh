#!/bin/sh
# F234：`ctx.model` 必须是**模型对象**（ref `extensions/types.ts:327`
# `model: Model<any> | undefined`），不能是模型 id 字符串。
#
# 为什么用静态检查而不是只靠用例：出问题的是**调用点选错了函数**——
# `update_ctx_model(Some("<id>"), …)` 会把 ctx.model 写成字符串，
# 于是扩展里 `ctx.model.provider`/`ctx.model.id` 全是 undefined。
# 真机症状：`Ctrl+P` 切模型后扩展页脚变成 `(undefined) no-model`。
#
# 允许传 `None`（只改档位、不动模型）；只禁 `Some(...)` 那一半。
# 参数允许跨行/额外空白/中间注释（`update_ctx_model( Some(...))` 等同形都必须拦）。
set -eu
root="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$root"

python3 - "$@" <<'PYEOF'
import re
import sys
import tempfile
from pathlib import Path

CALL_RE = re.compile(r"\bupdate_ctx_model\s*\(\s*Some\s*\(")


def blank_comments(text: str) -> str:
    """Replace Rust comments with spaces (keeping newlines/offsets), ignoring comment markers in strings."""
    n = len(text)
    out = list(text)
    i = 0
    while i < n:
        if text.startswith("//", i):
            j = text.find("\n", i)
            if j < 0:
                j = n
            for k in range(i, j):
                out[k] = " "
            i = j
            continue
        if text.startswith("/*", i):
            depth = 1
            j = i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth += 1
                    j += 2
                elif text.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            for k in range(i, j):
                if text[k] != "\n":
                    out[k] = " "
            i = j
            continue
        if text[i] == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j = min(n, j + 2)
                elif text[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            i = j
            continue
        i += 1
    return "".join(out)


def scan_root(root: Path) -> list[str]:
    findings: list[str] = []
    for path in sorted(root.glob("crates/*/src/**/*.rs")):
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8")
        clean = blank_comments(text)
        for match in CALL_RE.finditer(clean):
            line = clean.count("\n", 0, match.start()) + 1
            findings.append(f"{path}:{line}: update_ctx_model(Some(...))")
    return findings


def self_test() -> int:
    rc = 0
    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp) / "crates" / "demo" / "src"
        base.mkdir(parents=True)
        bad = {
            "spaced.rs": "fn f() { update_ctx_model( Some(\"m\".into()), None ); }",
            "multiline.rs": "fn f() {\n    update_ctx_model(\n        Some(\"m\".into()),\n        None,\n    );\n}",
            "comment_gap.rs": "fn f() { update_ctx_model(/* model */ Some(\"m\"), None); }",
        }
        good = {
            "none.rs": "fn f() { update_ctx_model(None, None); set_ctx_model_object(\"m\"); }",
            "comment_only.rs": "// update_ctx_model(Some(\"m\"))\nfn f() { /* example */ }",
        }
        for name, body in bad.items():
            (base / name).write_text(body)
        found = scan_root(Path(tmp))
        if len(found) == len(bad):
            print("  [自检通过] 空白/换行/注释隔离的 Some(...) 均被拦截")
        else:
            print(f"  [自检失败] 期望拦截 {len(bad)} 处，实得 {found}")
            rc = 1
        for name, body in good.items():
            (base / name).write_text(body)
        clean_hits = [h for h in scan_root(Path(tmp)) if any(name in h for name in good)]
        if not clean_hits:
            print("  [自检通过] None/其他函数/纯注释均未误报")
        else:
            print(f"  [自检失败] 正常输入被误报: {clean_hits}")
            rc = 1
    return 0 if rc == 0 else 1


if __name__ == "__main__":
    args = sys.argv[1:]
    if args == ["--self-test"]:
        sys.exit(self_test())
    if args:
        print("用法: check-ctx-model-shape.sh [--self-test]", file=sys.stderr)
        sys.exit(2)
    hits = scan_root(Path("."))
    if hits:
        for hit in hits:
            print(hit, file=sys.stderr)
        print("check-ctx-model-shape: 非测试代码把模型写成了字符串（应改用 set_ctx_model_object）", file=sys.stderr)
        sys.exit(1)
    print("check-ctx-model-shape: OK")
PYEOF
