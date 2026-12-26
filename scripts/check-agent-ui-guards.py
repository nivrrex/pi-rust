#!/usr/bin/env python3
"""Agent UI 回归门禁（防止 F473 之后的几类真机缺陷回退）。

检查的都是行为测试之外的“结构不变量”：

1. `pi-core/src/agent/run.rs`：assistant 消息（正常/失败/占位）必须在创建时写入真实
   毫秒时间戳。此前固定为 0，落盘副本才补时间；有历史 compaction 时自动压缩的
   `assistant.timestamp <= 上次 compaction` 会把后续溢出误判为旧消息而跳过。
2. `pi-cli/src/tui.rs`：扩展自定义组件（`ctx.ui.custom`）的输入转发必须经过
   `custom_component_input`，把 `TuiEvent::Paste` 还原成 bracketed paste
   （`ESC[200~…ESC[201~`）；否则 `pi-secrets` 的 MaskedInput 收不到粘贴，文本会
   漏进主编辑器并在模态关闭后回显。overlay 与普通 custom 面板两条路径都必须使用。
3. F477：`before_agent_start` 的 custom 消息转换/时间戳/链式 systemPrompt/selectedTools
   回流必须在宿主与 runner 两侧保留稳定入口，避免再次退回固定 `display:false`、
   `timestamp:0`、反序插入或忽略 handler 覆盖。
4. F478：`ctx.ui.custom` 异步 `done()` 必须由 runner 发 `host.ui.custom.close`，宿主收到后
   清理面板；`SessionWriter` 落盘必须给 0 时间戳消息补真实时间。
"""
from __future__ import annotations

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
RUN_RS = ROOT / "crates" / "pi-core" / "src" / "agent" / "run.rs"
TUI_RS = ROOT / "crates" / "pi-cli" / "src" / "tui.rs"
TUI_LIB_RS = ROOT / "crates" / "pi-tui" / "src" / "lib.rs"
EXT_TOOLS_RS = ROOT / "crates" / "pi-cli" / "src" / "ext_tools.rs"
PRINT_RS = ROOT / "crates" / "pi-cli" / "src" / "print_mode.rs"
RPC_RS = ROOT / "crates" / "pi-cli" / "src" / "rpc_session.rs"
SESSION_WRITER_RS = ROOT / "crates" / "pi-cli" / "src" / "session_writer.rs"
RUNNER_MJS = ROOT / "tools" / "ext-host" / "runner.mjs"
CLIENT_RS = ROOT / "crates" / "pi-ext-host" / "src" / "client.rs"


def main() -> int:
    errors: list[str] = []

    run = RUN_RS.read_text(encoding="utf-8")
    if "fn placeholder_assistant_with(config: &LoopConfig, timestamp: i64)" not in run:
        errors.append(
            "run.rs: placeholder_assistant_with 必须接收 timestamp（不能把 assistant 时间戳写死 0）"
        )
    if "let request_timestamp = crate::timefmt::now_unix_millis();" not in run:
        errors.append("run.rs: stream_turn 缺少请求开始时间戳 request_timestamp")
    if "timestamp: request_timestamp," not in run:
        errors.append("run.rs: provider 失败物化的 assistant 未使用 request_timestamp")
    if "if final_message.timestamp == 0" not in run:
        errors.append("run.rs: 流式最终 assistant 未补齐 0 时间戳")

    tui = TUI_RS.read_text(encoding="utf-8")
    if "fn custom_component_input(event: &pi_tui::TuiEvent) -> Option<String>" not in tui:
        errors.append("tui.rs: 缺少 custom_component_input 事件映射")
    helper_at = tui.find("fn custom_component_input(event: &pi_tui::TuiEvent)")
    helper_end = tui.find("\n}", helper_at) if helper_at != -1 else -1
    helper = tui[helper_at:helper_end] if helper_at != -1 and helper_end != -1 else ""
    if "TuiEvent::Paste" not in helper or "\\u{1b}[200~" not in helper:
        errors.append("tui.rs: custom_component_input 未把 Paste 还原为 bracketed paste 标记")
    if tui.count("custom_component_input(&event)") < 2:
        errors.append("tui.rs: overlay 与 custom 面板都必须用 custom_component_input 转发输入")
    retry_start = tui.find("let delay_ms = retry_settings.delay_ms(attempt);")
    retry_end = tui.find("// **回合结束后的自动压缩**", retry_start)
    retry_block = (
        tui[retry_start:retry_end] if retry_start != -1 and retry_end > retry_start else ""
    )
    if retry_block.count("ClearIndicator") < 2 or "IndicatorKind::Retry" not in retry_block:
        errors.append("tui.rs: 重试退避结束后必须清除 Retry 指示器（让位给 Working）")

    ext_tools = EXT_TOOLS_RS.read_text(encoding="utf-8")
    if "fn before_agent_start_custom_messages(" not in ext_tools:
        errors.append("ext_tools.rs: 缺少 before_agent_start 的 custom 消息统一转换器")
    if "pub selected_tools: Option<Vec<String>>" not in ext_tools:
        errors.append("ext_tools.rs: BeforeAgentStart 必须带回 selectedTools 修改")
    if "fn active_tool_names_snapshot()" not in ext_tools:
        errors.append("ext_tools.rs: systemPromptOptions.selectedTools 初值必须取活动工具")
    for name, path in [
        ("print_mode.rs", PRINT_RS),
        ("rpc_session.rs", RPC_RS),
        ("tui.rs", TUI_RS),
    ]:
        text = path.read_text(encoding="utf-8")
        if "before_agent_start_custom_messages(" not in text:
            errors.append(f"{name}: before_agent_start custom 消息必须走统一转换器")
        if "select_tools_by_name(&selected)" not in text:
            errors.append(f"{name}: before_agent_start 的 selectedTools 必须回流到工具集")

    runner = RUNNER_MJS.read_text(encoding="utf-8")
    if "host.ui.custom.close" not in runner:
        errors.append("runner.mjs: ctx.ui.custom 结束/取消必须通知宿主关闭面板")
    if "get systemPrompt()" not in runner or "currentSystemPrompt" not in runner:
        errors.append("runner.mjs: before_agent_start 链式 systemPrompt 必须动态更新")
    client = CLIENT_RS.read_text(encoding="utf-8")
    if '"host.ui.custom.close"' not in client or "UiFrame::CustomClose" not in client:
        errors.append("client.rs: 缺少 host.ui.custom.close 到 UiFrame::CustomClose 的处理")
    tui_lib = TUI_LIB_RS.read_text(encoding="utf-8")
    if "CustomClose" not in tui_lib:
        errors.append("pi-tui/lib.rs: 缺少 TuiEvent::CustomClose 清理路径")
    writer = SESSION_WRITER_RS.read_text(encoding="utf-8")
    if "stored_message.fill_timestamp(timestamp)" not in writer:
        errors.append("session_writer.rs: 落盘必须给 0 时间戳消息补真实时间")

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
