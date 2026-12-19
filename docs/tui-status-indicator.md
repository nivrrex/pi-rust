# TUI 状态指示器（Working / Retry / Compaction / BranchSummary）

**这是关键回归点。** 改动 `crates/pi-tui/src/lib.rs` 的 `render_all` / `editor_top_border` /
`indicator_status_text` / `marker_apply`，或改动 `crates/pi-cli/src/tui.rs` 里压缩、重试、
`/tree` 分支摘要的事件发送时，必须重跑本文末尾列出的用例；回退会立刻被它们抓住。

## 上游语义（`ref/pi-0.87.1/`）

| 行为 | 上游位置 |
| --- | --- |
| 指示器画在**编辑器上边框**里，形如 `── ⠋ Compacting context... ──…` | `modes/interactive/components/custom-editor.ts:36-79`（`renderTopBorder`） |
| 指示器继承 `Loader`，`setInterval` 轮换 spinner 帧（动画） | `components/status-indicator.ts:13-100` |
| 四种指示器：`working` / `retry` / `compaction` / `branchSummary` | `components/status-indicator.ts:9, 42-111` |
| 压缩期间挂 `CompactionStatusIndicator`，`compaction_end` 里撤掉 | `interactive-mode.ts:3553-3600` |
| 重试期间挂 `RetryStatusIndicator`（带逐秒倒计时） | `interactive-mode.ts:3620-3635`、`status-indicator.ts:52-66` |
| `/tree` 摘要期间挂 `BranchSummaryStatusIndicator` | `interactive-mode.ts:3662-3673`、`status-indicator.ts:102-112` |
| 压缩完成后 `footer.invalidate()`；压缩之后到下一次助手回复前上下文占比是 `null` ⇒ 页脚 `?/<window>` | `interactive-mode.ts:3590`、`agent-session.ts:3871-3899`（`getContextUsage`） |

**不变量（全部来自上游，不要按"看起来更好"改）：**

1. 指示器**不占**编辑器输入行：上边框带 spinner，下面仍是可输入、可显示光标的输入行
   （golden `golden-tui/T05/run-1`：`── ⠋ Working ──…` → 反显光标的输入行 → 下边框）。
2. 指示器存在时**必须逐帧重绘**（`SPINNER_INTERVAL`），否则动画静止。
3. 同一时刻只有一个指示器（`indicator` 压过 `working`）。
4. 压缩 / 重试 / 分支摘要结束后指示器立即撤掉；压缩结束同时把页脚百分比改成未知 `?`。

## 实现位置（pi-rs）

- `crates/pi-tui/src/lib.rs`
  - `IndicatorKind` / `Indicator` / `TuiState::indicator`
  - `TuiEvent::Indicator` / `TuiEvent::ClearIndicator` / `TuiEvent::ContextUsage`
  - `indicator_status_text()`（`indicator` 优先于 `working`）
  - `editor_top_border()`（照 `renderTopBorder`：状态在左、`↑ N more` 居中、放不下只画 spinner）
  - `CompactionFinished` 分支：清指示器 + `rewrite_status_percent(&state.status, None)`
  - `marker_apply()`：指示器存在时仍插入光标（不得因指示器存在跳过光标）
- `crates/pi-cli/src/tui.rs`
  - 主循环：`state.working || state.indicator.is_some()` 时缩短等待并在超时时 `tick_spinner()`
  - 手动/自动压缩、重试倒计时、`/tree` 分支摘要发 `TuiEvent::Indicator{..}`，
    结束发 `TuiEvent::ClearIndicator{..}`

## 守卫用例（改动后必须全绿）

| 用例 | 覆盖 |
| --- | --- |
| `crates/pi-tui` `p76ao_thinking_tests::indicator_renders_in_the_top_border_and_keeps_the_input_line` | 上边框带指示器、输入行保留、`indicator` 压过 `working`、按 kind 清除 |
| `crates/pi-tui` `p76ao_thinking_tests::context_usage_unknown_rewrites_the_footer_percent` | 页脚 `4.5%/200k` → `?/200k` |
| `crates/pi-tui` `p76ao_thinking_tests::working_indicator_keeps_the_editor_cursor` | 运行中光标仍可见 |
| `crates/pi-cli/tests/p9_f60_slash_compact.rs::compaction_indicator_animates_in_the_editor_border` | 真 pty：压缩期间 spinner **逐帧变化** |
| `crates/pi-cli/tests/p9_f60_slash_compact.rs::footer_context_percent_is_unknown_after_compaction` | 真 pty：压缩落盘后页脚变 `?` |
| `crates/pi-cli/tests/t_f348_retry_indicator.rs::retry_indicator_animates_in_the_editor_border` | 真 pty：429 → 退避期间上边框 spinner 逐帧变化、带倒计时；成功后指示器撤掉 |
| `crates/pi-cli/tests/t_f349_branch_summary_indicator.rs::branch_summary_indicator_animates_in_the_editor_border` | 真 pty：`/tree → Summarize` 期间上边框 `Summarizing branch... (esc to cancel)` 逐帧变化，完成后撤掉 |

## 未覆盖 / 已知限制

- 四种指示器都有真 pty 用例：working / compaction（`p9_f60_slash_compact`）、
  retry（`t_f348_retry_indicator`）、branchSummary（`t_f349_branch_summary_indicator`）。
- 极端窄终端（`cols < 状态宽度 + 5`）只画 spinner（照 `custom-editor.ts:64-79`），没有 pty 用例。
