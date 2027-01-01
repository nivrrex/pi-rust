#!/usr/bin/env python3
"""Agent UI 回归门禁（防止 F473 之后的几类真机缺陷回退）。

规则与原版逐条对应；`--self-test` 验证真实仓库通过、注释/字符串伪装调用与已知缺失被拦截。
"""
from __future__ import annotations

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
PATHS = {
    "run.rs": ROOT / "crates" / "pi-core" / "src" / "agent" / "run.rs",
    "tui.rs": ROOT / "crates" / "pi-cli" / "src" / "tui.rs",
    "tui_lib.rs": ROOT / "crates" / "pi-tui" / "src" / "lib.rs",
    "ext_tools.rs": ROOT / "crates" / "pi-cli" / "src" / "ext_tools.rs",
    "print_mode.rs": ROOT / "crates" / "pi-cli" / "src" / "print_mode.rs",
    "rpc_session.rs": ROOT / "crates" / "pi-cli" / "src" / "rpc_session.rs",
    "writer.rs": ROOT / "crates" / "pi-cli" / "src" / "session_writer.rs",
    "runner.mjs": ROOT / "tools" / "ext-host" / "runner.mjs",
    "client.rs": ROOT / "crates" / "pi-ext-host" / "src" / "client.rs",
}


def _blank(mask: list[str], text: str, a: int, b: int) -> None:
    mask[a:b] = ["\n" if c == "\n" else " " for c in text[a:b]]


def scrub_rust(text: str, blank_strings: bool) -> str:
    """屏蔽注释（可选连字符串/字符字面量一起屏蔽），保持字符偏移与换行不变。"""
    n = len(text)
    mask = list(text)
    i = 0
    while i < n:
        if text.startswith("//", i):
            end = text.find("\n", i)
            if end < 0:
                end = n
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
        # raw string: r"..." / r#"..."# / br#"..."#
        rpos = i + 1 if text.startswith("br", i) else (i if text[i] == "r" else -1)
        if rpos >= 0:
            j = rpos + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                close = text.find('"' + "#" * hashes, j + 1)
                end = len(text) if close < 0 else close + 1 + hashes
                if blank_strings:
                    _blank(mask, text, i, end)
                i = end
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
            if blank_strings:
                _blank(mask, text, i, j)
            i = j
            continue
        if text[i] == "'" and i + 2 < n:
            end = -1
            if text[i + 2] == "'":
                end = i + 3
            elif text[i + 1] == "\\":
                close = text.find("'", i + 2)
                if close != -1 and close - i < 16:
                    end = close + 1
            if end != -1:
                if blank_strings:
                    _blank(mask, text, i, end)
                i = end
                continue
        i += 1
    return "".join(mask)


def _fn_block(clean: str, code: str, signature: str) -> str:
    start = code.find(signature)
    if start < 0:
        return ""
    brace = code.find("{", start + len(signature))
    if brace < 0:
        return ""
    depth = 0
    for i in range(brace, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return clean[start : i + 1]
    return ""


def check_sources(files: dict[str, str]) -> list[str]:
    """纯判定：files 以 PATHS 键名映射到文件内容，返回违规说明列表。"""
    errors: list[str] = []

    run_code = scrub_rust(files["run.rs"], blank_strings=True)
    sig_placeholder = "fn " + "placeholder_assistant_with(config: &LoopConfig, timestamp: i64)"
    if sig_placeholder not in run_code:
        errors.append("run.rs: placeholder_assistant_with 必须接收 timestamp（不能把 assistant 时间戳写死 0）")
    if "let request_timestamp = crate::timefmt::now_unix_millis();" not in run_code:
        errors.append("run.rs: stream_turn 缺少请求开始时间戳 request_timestamp")
    if "timestamp: request_timestamp," not in run_code:
        errors.append("run.rs: provider 失败物化的 assistant 未使用 request_timestamp")
    if "if final_message.timestamp == 0" not in run_code:
        errors.append("run.rs: 流式最终 assistant 未补齐 0 时间戳")

    tui_clean = scrub_rust(files["tui.rs"], blank_strings=False)
    tui_code = scrub_rust(files["tui.rs"], blank_strings=True)
    tui_sig = "fn " + "custom_component_input(event: &pi_tui::TuiEvent) -> Option<String>"
    if tui_sig not in tui_code:
        errors.append("tui.rs: 缺少 custom_component_input 事件映射")
    helper_block = _fn_block(tui_clean, tui_code, "fn " + "custom_component_input(")
    if "TuiEvent::Paste" not in helper_block or "\\u{1b}[200~" not in helper_block:
        errors.append("tui.rs: custom_component_input 未把 Paste 还原为 bracketed paste 标记")
    call_count = tui_code.count("custom_component_input(&event)")
    if call_count < 2:
        errors.append("tui.rs: overlay 与 custom 面板都必须用 custom_component_input 转发输入")
    # scrub_rust 保持字符串长度不变：在原串里找注释边界，再切到屏蔽了字符串的代码视图。
    raw_tui = files["tui.rs"]
    rs_raw = raw_tui.find("let delay_ms = retry_settings.delay_ms(attempt);")
    re_raw = raw_tui.find("// **回合结束后的自动压缩**", rs_raw) if rs_raw >= 0 else -1
    retry_block = tui_code[rs_raw:re_raw] if rs_raw >= 0 and re_raw > rs_raw else ""
    if retry_block.count("ClearIndicator") < 2 or "IndicatorKind::Retry" not in retry_block:
        errors.append("tui.rs: 重试退避结束后必须清除 Retry 指示器（让位给 Working）")

    ext_code = scrub_rust(files["ext_tools.rs"], blank_strings=True)
    if "fn before_agent_start_custom_messages(" not in ext_code:
        errors.append("ext_tools.rs: 缺少 before_agent_start 的 custom 消息统一转换器")
    if "pub selected_tools: Option<Vec<String>>" not in ext_code:
        errors.append("ext_tools.rs: BeforeAgentStart 必须带回 selectedTools 修改")
    if "fn active_tool_names_snapshot()" not in ext_code:
        errors.append("ext_tools.rs: systemPromptOptions.selectedTools 初值必须取活动工具")
    for name in ("print_mode.rs", "rpc_session.rs", "tui.rs"):
        code = scrub_rust(files[name], blank_strings=True)
        if "before_agent_start_custom_messages(" not in code:
            errors.append(f"{name}: before_agent_start custom 消息必须走统一转换器")
        if "select_tools_by_name(&selected)" not in code:
            errors.append(f"{name}: before_agent_start 的 selectedTools 必须回流到工具集")

    # runner.mjs：剥掉 JS 注释后检查字符串字面量，防注释伪造字符串。
    runner_clean = _scrub_js_comments(files["runner.mjs"])
    if "host.ui.custom.close" not in runner_clean:
        errors.append("runner.mjs: ctx.ui.custom 结束/取消必须通知宿主关闭面板")
    if "get systemPrompt()" not in runner_clean or "currentSystemPrompt" not in runner_clean:
        errors.append("runner.mjs: before_agent_start 链式 systemPrompt 必须动态更新")
    client_clean = scrub_rust(files["client.rs"], blank_strings=False)
    client_code = scrub_rust(files["client.rs"], blank_strings=True)
    if '"host.ui.custom.close"' not in client_clean or "UiFrame::CustomClose" not in client_code:
        errors.append("client.rs: 缺少 host.ui.custom.close 到 UiFrame::CustomClose 的处理")
    if "CustomClose" not in scrub_rust(files["tui_lib.rs"], blank_strings=True):
        errors.append("pi-tui/lib.rs: 缺少 TuiEvent::CustomClose 清理路径")
    writer_code = scrub_rust(files["writer.rs"], blank_strings=True)
    if "stored_message.fill_timestamp(timestamp)" not in writer_code:
        errors.append("session_writer.rs: 落盘必须给 0 时间戳消息补真实时间")
    return errors


def _scrub_js_comments(text: str) -> str:
    """屏蔽 JS 注释（支持引号字符串与模板字符串内的 // 不误删），保持长度不变。"""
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


def load_sources() -> dict[str, str]:
    return {key: path.read_text(encoding="utf-8") for key, path in PATHS.items()}


def self_test() -> int:
    base = load_sources()
    failures: list[str] = []
    base_errors = check_sources(base)
    if base_errors:
        failures.append(f"真实仓库基线应通过，实得错误：{base_errors[:3]}")

    # 已知错误 1：真实两处转发调用改名，只在注释和字符串里伪造同名文本。
    tui = base["tui.rs"]
    if tui.count("custom_component_input(&event)") >= 2:
        spoofed_tui = tui.replace("custom_component_input(&event)", "send_without_paste_fix(&event)")
        spoofed_tui += '\n// custom_component_input(&event)\n// custom_component_input(&event)\nconst FAKE: &str = "custom_component_input(&event)";\n'
        if not any("custom_component_input" in e for e in check_sources({**base, "tui.rs": spoofed_tui})):
            failures.append("注释/字符串伪造 custom_component_input(&event) 未被拦截")

    # 已知错误 2：SessionWriter 补时间调用删去、只在注释保留。
    writer_bad = base["writer.rs"].replace("stored_message.fill_timestamp(timestamp)", "stored_message.keep_zero_timestamp()") + "\n// stored_message.fill_timestamp(timestamp)\n"
    if not check_sources({**base, "writer.rs": writer_bad}):
        failures.append("注释伪造 stored_message.fill_timestamp 未被拦截")

    # 已知错误 3：runner 中 host.ui.custom.close 只出现在注释里。
    runner_bad = base["runner.mjs"].replace("host.ui.custom.close", "host.ui.custom.unrelated") + "\n// host.ui.custom.close\n"
    if not check_sources({**base, "runner.mjs": runner_bad}):
        failures.append("注释伪造 host.ui.custom.close 未被拦截")

    # 已知错误 4：request_timestamp 赋值改回 0，字符串里伪造字面量。
    run_bad = base["run.rs"].replace("timestamp: request_timestamp,", "timestamp: 0,")
    if not check_sources({**base, "run.rs": run_bad}):
        failures.append("provider 失败物化 timestamp 改回 0 未被拦截")

    if failures:
        print("agent UI 门禁自检失败：")
        for f in failures:
            print(f"  - {f}")
        return 1
    print("agent UI 门禁自检通过（基线通过 + 4 组注释/字段伪装样例全部拦截）")
    return 0


def main() -> int:
    args = sys.argv[1:]
    if args == ["--self-test"]:
        return self_test()
    if args:
        print("用法: check-agent-ui-guards.py [--self-test]", file=sys.stderr)
        return 2
    errors = check_sources(load_sources())
    if errors:
        print("agent UI 回归门禁失败：")
        for error in errors:
            print(f"  - {error}")
        return 1
    print(
        "agent UI 回归门禁通过（assistant 时间戳 / 自定义组件粘贴与关闭 / 重试指示器回落 / "
        "before_agent_start 契约 / 会话时间戳）"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
