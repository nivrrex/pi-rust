#!/usr/bin/env python3
"""协议字段一致性门禁。

1. `runner.mjs` 的 `send("host.x", { ... })` 字面量顶层键必须被 `client.rs` 对应分支 `.get` 读取；
2. boundary `custom_message` 禁止误读 `entry.get("data")`，且 `boundary_entries_to_messages` 读取 `content`。

门禁自保护（F501+ 审计实证修复）：
- Rust/JS 注释先屏蔽（等长替换，保留偏移），注释里的 `.get` / `send` 不算真实代码；
- host arm 块在遇到**任意**下一个 match arm（包括非 host 分支或 `_`）时截止，不再固定延伸 120 行，
  避免把相邻分支的 `.get("secret")` 误算成当前 host 方法已读取该参数；
- 函数体用花括号配对截取，不在内层 `}` 处提前截断。

用法：
  python3 scripts/check-protocol-fields.py
  python3 scripts/check-protocol-fields.py --self-test
"""
from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
RUNNER = ROOT / "tools" / "ext-host" / "runner.mjs"
CLIENT = ROOT / "crates" / "pi-ext-host" / "src" / "client.rs"
CLI_SRC = ROOT / "crates" / "pi-cli" / "src"
BOUNDARY_FILES = ("tui.rs", "print_mode.rs", "ext_tools.rs", "rpc_session.rs")


def _blank(mask: list[str], text: str, a: int, b: int) -> None:
    mask[a:b] = ["\n" if c == "\n" else " " for c in text[a:b]]


def strip_js_comments(text: str) -> str:
    mask = list(text)
    n = len(text)
    i = 0
    quote: str | None = None
    while i < n:
        c = text[i]
        if quote:
            if c == "\\":
                i += 2
                continue
            if c == quote:
                quote = None
            i += 1
            continue
        if c in "\"'`":
            quote = c
            i += 1
            continue
        if text.startswith("//", i):
            end = text.find("\n", i)
            end = n if end < 0 else end
            _blank(mask, text, i, end)
            i = end
            continue
        if text.startswith("/*", i):
            end = text.find("*/", i + 2)
            end = n if end < 0 else end + 2
            _blank(mask, text, i, end)
            i = end
            continue
        i += 1
    return "".join(mask)


def strip_rust_comments(text: str) -> str:
    mask = list(text)
    n = len(text)
    i = 0
    while i < n:
        if text.startswith("//", i):
            end = text.find("\n", i)
            end = n if end < 0 else end
            _blank(mask, text, i, end)
            i = end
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
            _blank(mask, text, i, j)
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
    return "".join(mask)


def balanced_object(text: str, open_index: int) -> str:
    depth = 0
    instr: str | None = None
    esc = False
    i = open_index
    while i < len(text):
        c = text[i]
        if instr:
            if esc:
                esc = False
            elif c == "\\":
                esc = True
            elif c == instr:
                instr = None
        else:
            if c in "\"'`":
                instr = c
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
                if depth == 0:
                    return text[open_index + 1 : i]
        i += 1
    return ""


def top_level_keys(body: str) -> set[str]:
    keys: set[str] = set()
    depth = 0
    instr: str | None = None
    esc = False
    token = ""
    for c in body:
        if instr:
            token += c
            if esc:
                esc = False
            elif c == "\\":
                esc = True
            elif c == instr:
                instr = None
            continue
        if c in "\"'`":
            instr = c
            token += c
        elif c in "{[(":
            depth += 1
            token += c
        elif c in "}])":
            depth -= 1
            token += c
        elif depth == 0 and c == ",":
            keys.update(parse_key(token))
            token = ""
        else:
            token += c
    keys.update(parse_key(token))
    return keys


def parse_key(token: str) -> set[str]:
    token = token.strip()
    if not token or token.startswith("..."):
        return set()
    m = re.match(r"([A-Za-z_$][\w$]*)\s*:", token)
    return {m.group(1)} if m else set()


def runner_send_keys_from_text(text: str) -> dict[str, set[str]]:
    clean = strip_js_comments(text)
    out: dict[str, set[str]] = {}
    for m in re.finditer(r'send\(\s*"(host\.[A-Za-z0-9_.]+)"\s*,\s*\{', clean):
        body = balanced_object(clean, m.end() - 1)
        out.setdefault(m.group(1), set()).update(top_level_keys(body))
    return out


ARM_LINE_RE = re.compile(
    r'^[ \t]*(?:"[^"]+"(?:[ \t]*\|[ \t]*"[^"]+")*|_[A-Za-z0-9_]*|[A-Za-z_][A-Za-z0-9_:]*)[ \t]*=>',
    re.M,
)
HOST_ARM_LINE_RE = re.compile(r'^[ \t]+"host\.[^"]+"[ \t]*(?:=>|\|)', re.M)


def _line_indent(clean: str, pos: int) -> int:
    line_start = clean.rfind("\n", 0, pos) + 1
    i = line_start
    while i < len(clean) and clean[i] in " \t":
        i += 1
    return i - line_start


def rust_arm_keys_from_text(text: str) -> dict[str, set[str]]:
    clean = strip_rust_comments(text)
    all_arms = [(m.start(), _line_indent(clean, m.start())) for m in ARM_LINE_RE.finditer(clean)]
    arms: dict[str, set[str]] = {}
    for m in HOST_ARM_LINE_RE.finditer(clean):
        start = m.start()
        indent = _line_indent(clean, start)
        end: int | None = None
        for pos, other_indent in all_arms:
            if pos > start and other_indent == indent:
                end = pos
                break
        if end is None:
            # 同层级最后一个 arm：截到下一个顶格/同层闭合行，且设 120 行上限。
            close = clean.find("\n}", start)
            end = close if close > start else min(len(clean), start + 120)
        block = clean[start:end]
        first_line_end = clean.find("\n", start)
        first_line = clean[start: first_line_end if first_line_end > 0 else len(clean)]
        keys = set(re.findall(r'\.get\("([A-Za-z0-9_]+)"\)', block))
        for name in re.findall(r'"(host\.[^"]+)"', first_line):
            arms.setdefault(name, set()).update(keys)
    return arms


def _extract_fn_body(clean: str, signature: str) -> str:
    start = clean.find(signature)
    if start < 0:
        return ""
    brace = clean.find("{", start + len(signature))
    if brace < 0:
        return ""
    # 用字符串屏蔽视图计算大括号配对，再在 clean 里切片（长度一致）。
    mask = list(clean)
    i = 0
    while i < len(clean):
        if clean[i] == '"':
            j = i + 1
            while j < len(clean) and clean[j] != '"':
                j += 2 if clean[j] == "\\" else 1
            _blank(mask, clean, i, min(len(clean), j + 1))
            i = min(len(clean), j + 1)
        else:
            i += 1
    code = "".join(mask)
    depth = 0
    for i in range(brace, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return clean[start : i + 1]
    return ""


def protocol_errors(
    sends: dict[str, set[str]],
    arms: dict[str, set[str]],
    boundary_texts: dict[str, str],
    ext_tools_text: str,
) -> list[str]:
    errors: list[str] = []
    for method in sorted(sends):
        sent = {k for k in sends[method] if k}
        if not sent:
            continue
        read = arms.get(method, set())
        missing = sorted(sent - read)
        if missing:
            errors.append(
                f"RPC 参数名不一致：runner 发送 {method} 的 {missing}，"
                f"但 client.rs 未读取（已读取 {sorted(read)}）"
            )
    for name in BOUNDARY_FILES:
        clean = strip_rust_comments(boundary_texts[name])
        for m in re.finditer(r'\bentry\s*\.\s*get\(\s*"data"\s*\)', clean):
            line = clean[: m.start()].count("\n") + 1
            errors.append(f"{name}:{line}: boundary entry 误读 `data` 字段（协议字段应为 `content`）")
    ext_clean = strip_rust_comments(ext_tools_text)
    body = _extract_fn_body(ext_clean, "pub(crate) fn boundary_entries_to_messages")
    if not body:
        errors.append("ext_tools.rs 缺少 boundary_entries_to_messages")
    else:
        if not re.search(r'\.get\(\s*"content"\s*\)', body):
            errors.append("boundary_entries_to_messages 未读取 content 字段")
        if re.search(r'\.get\(\s*"data"\s*\)', body):
            errors.append("boundary_entries_to_messages 仍在读取 data 字段")
    return errors


def check_real_files() -> tuple[list[str], int]:
    sends = runner_send_keys_from_text(RUNNER.read_text(encoding="utf-8"))
    arms = rust_arm_keys_from_text(CLIENT.read_text(encoding="utf-8"))
    boundary = {name: (CLI_SRC / name).read_text(encoding="utf-8") for name in BOUNDARY_FILES}
    ext = (CLI_SRC / "ext_tools.rs").read_text(encoding="utf-8")
    return protocol_errors(sends, arms, boundary, ext), len(sends)


def self_test() -> int:
    failures: list[str] = []
    base_errors, _ = check_real_files()
    if base_errors:
        failures.append(f"真实仓库基线应通过，实得错误：{base_errors[:3]}")

    fake_rs = (
        'fn f(params: &V, method: &str) { match method {\n'
        '    "host.a" => {\n        let _id = params.get("id");\n    }\n'
        '    "other_arm" => {\n        let _s = params.get("secret_field");\n    }\n'
        '    _ => { let _x = params.get("wild_field"); }\n} }\n'
    )
    arms = rust_arm_keys_from_text(fake_rs)
    ok_ext = "pub(crate) fn boundary_entries_to_messages() {\n let _c = x.get(\"content\");\n}\n"
    ok_bound = {name: "x.get(\"content\")" for name in BOUNDARY_FILES}
    bad = protocol_errors({"host.a": {"id", "secret_field", "wild_field"}}, arms, ok_bound, ok_ext)
    if "secret_field" not in arms.get("host.a", set()) and any("secret_field" in e for e in bad):
        pass
    else:
        failures.append(f"相邻分支 .get 泄漏进 host.a 未检出：arms={arms}, errors={bad}")

    sends = runner_send_keys_from_text('// send("host.fake", { ghost: 1 });\n/* send("host.alsok", { x: 1 }) */\nsend("host.real", { id: 1 });')
    if set(sends) != {"host.real"}:
        failures.append(f"注释中的假 send 被当成真实发送：{sends}")

    # 评论里的 entry.get("data") 不误报；代码里的必须报；嵌套内层 } 后读取 content 不应被早截。
    clean_boundary = "pub(crate) fn boundary_entries_to_messages() {\n if x { }\n let c = e.get(\"content\");\n}\n"
    ok_err = protocol_errors({}, {}, {name: "// entry.get(\"data\")\n" for name in BOUNDARY_FILES}, clean_boundary)
    if ok_err:
        failures.append(f"正常嵌套 content 实现被误报：{ok_err}")
    bad_boundary = {name: "entry.get(\"data\")" for name in BOUNDARY_FILES}
    if not protocol_errors({}, {}, bad_boundary, clean_boundary):
        failures.append("代码里误读 entry.get(data) 未被拦截")

    if failures:
        print("协议字段门禁自检失败：")
        for f in failures:
            print(f"  - {f}")
        return 1
    print("协议字段门禁自检通过（基线通过 + 邻臂字段串扰/注释假 send/data 误读全被正确判定）")
    return 0


def main() -> int:
    args = sys.argv[1:]
    if args == ["--self-test"]:
        return self_test()
    if args:
        print("用法: check-protocol-fields.py [--self-test]", file=sys.stderr)
        return 2
    errors, count = check_real_files()
    if errors:
        print("协议字段检查失败：")
        for error in errors:
            print(f"  - {error}")
        return 1
    print(f"协议字段检查通过（RPC 方法 {count} 个；boundary custom_message 字段一致）")
    return 0


if __name__ == "__main__":
    sys.exit(main())
