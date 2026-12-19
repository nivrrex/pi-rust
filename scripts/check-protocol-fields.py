#!/usr/bin/env python3
"""协议字段一致性门禁。

两类检查（都来自真实踩过的字段误读事故，例如 F477 boundary `custom_message`
把 `content` 误读成 `data` 导致空消息 400）：

1. **扩展宿主 ↔ runner RPC 参数名**：解析 `tools/ext-host/runner.mjs` 里
   `send("host.xxx", { ... })` 的字面量顶层键，与 `crates/pi-ext-host/src/client.rs`
   中对应 `"host.xxx" =>` 分支读取的 `.get("key")` 对比；runner 发送的字面量键
   必须被 Rust 宿主读取（动态 spread 键跳过，避免误报）。
2. **boundary `custom_message` 字段**：TUI/print/ext_tools/rpc_session 中禁止
   `entry.get("data")` 这类误读（协议字段是 `content`）；并要求
   `boundary_entries_to_messages` 读取 `content`。

用法：python3 scripts/check-protocol-fields.py
"""
from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
RUNNER = ROOT / "tools" / "ext-host" / "runner.mjs"
CLIENT = ROOT / "crates" / "pi-ext-host" / "src" / "client.rs"
CLI_SRC = ROOT / "crates" / "pi-cli" / "src"


def balanced_object(text: str, open_index: int) -> str:
    """返回从 `{`（open_index）开始到配对 `}` 的内容（不含外层花括号）。"""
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
    if not m:
        return set()
    return {m.group(1)}


def runner_send_keys() -> dict[str, set[str]]:
    text = RUNNER.read_text(encoding="utf-8")
    out: dict[str, set[str]] = {}
    for m in re.finditer(r'send\(\s*"(host\.[A-Za-z0-9_.]+)"\s*,\s*\{', text):
        method = m.group(1)
        body = balanced_object(text, m.end() - 1)
        out.setdefault(method, set()).update(top_level_keys(body))
    return out


def rust_arm_keys() -> dict[str, set[str]]:
    lines = CLIENT.read_text(encoding="utf-8").splitlines()
    arm_starts = [
        i
        for i, line in enumerate(lines)
        if re.match(r'^\s+"host\.[^"]+"\s*(=>|\|)', line)
    ]
    arms: dict[str, set[str]] = {}
    for n, start in enumerate(arm_starts):
        end = arm_starts[n + 1] if n + 1 < len(arm_starts) else min(len(lines), start + 120)
        block = "\n".join(lines[start:end])
        keys = set(re.findall(r'\.get\("([A-Za-z0-9_]+)"\)', block))
        for name in re.findall(r'"(host\.[^"]+)"', lines[start]):
            arms.setdefault(name, set()).update(keys)
    return arms


def main() -> int:
    errors: list[str] = []

    sends = runner_send_keys()
    arms = rust_arm_keys()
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

    # boundary custom_message 字段守卫：协议字段是 content（不是 data）。
    for name in ("tui.rs", "print_mode.rs", "ext_tools.rs", "rpc_session.rs"):
        path = CLI_SRC / name
        text = path.read_text(encoding="utf-8")
        for m in re.finditer(r'\bentry\s*\.\s*get\(\s*"data"\s*\)', text):
            line = text[: m.start()].count("\n") + 1
            errors.append(
                f"{name}:{line}: boundary entry 误读 `data` 字段（协议字段应为 `content`）"
            )
    ext_tools = (CLI_SRC / "ext_tools.rs").read_text(encoding="utf-8")
    fn_start = ext_tools.find("pub(crate) fn boundary_entries_to_messages")
    if fn_start == -1:
        errors.append("ext_tools.rs 缺少 boundary_entries_to_messages")
    else:
        fn_end = ext_tools.find("\n}", fn_start)
        body = ext_tools[fn_start:fn_end]
        if 'get("content")' not in body:
            errors.append("boundary_entries_to_messages 未读取 content 字段")
        if 'get("data")' in body:
            errors.append("boundary_entries_to_messages 仍在读取 data 字段")

    if errors:
        print("协议字段检查失败：")
        for error in errors:
            print(f"  - {error}")
        return 1
    print(
        f"协议字段检查通过（RPC 方法 {len(sends)} 个；boundary custom_message 字段一致）"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
