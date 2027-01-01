# 上游 v0.87.1→v1.11.0 bugfix 回移对照

基线：本仓 F485（pi 0.87.1 规格，`ref/pi-0.87.1/`）。
对照输入：`pi-upstream-{ai,coding-agent,tui}-fixes-0.87.1` 三个补丁包（共 25 项上游 bugfix）。
原则：只同步 pi-rust 已有能力对应的可观察行为；pi-rust 未实现的 API/运行时不在本仓凭空新增。

## AI / Provider / Streaming（6 项）

| 上游修复 | pi-rust 处置 | 证据 / 差异 |
|---|---|---|
| Google thought signature 支持 URL-safe base64 | 不适用 | pi-rust 仅实现 `openai-completions` / `openai-responses` / `anthropic-messages`，无 Google Gemini API 适配器。 |
| lazy import 按 module URL 解析 | 不适用 | Rust 原生二进制无 TS `import()`/bundler 场景。 |
| LiteLLM `ContextWindowExceededError` 识别为 context overflow | **已同步** | `crates/pi-ai/src/overflow.rs` 增加 `context window exceeded` 模式；回归见 `t2_14_overflow.rs`。 |
| Gemini 工具 schema 的 `const` 转 `enum` | 不适用 | 同上，无 Google API 适配器。 |
| Codex 请求体复制为 `Uint8Array<ArrayBuffer>` | 不适用 | 无 `openai-codex-responses` JS fetch 路径（pi-rust 用 reqwest 序列化请求体）。 |
| Codex 允许调用方头覆盖 originator/User-Agent | 不适用（通用头顺序已等价） | 无 Codex API；`openai.rs` 头的合并顺序已是默认 UA → 模型/provider 头 → 请求级头覆盖（见 `stream_with_payload`）。 |

## Coding Agent / Session / Compaction / Tools（14 项）

| 上游修复 | pi-rust 处置 | 证据 / 差异 |
|---|---|---|
| skills 复制 name/description，避免 V8 子串保留整份 `SKILL.md` | 不适用 | Rust 的 `String` 是独立拥有内存，无 V8 sliced string 保留父串行为。 |
| `!!` 排除上下文的输出不计入 context token 估算 | **已同步** | `compaction::estimate_tokens` 对 `exclude_from_context=true` 的 `BashExecution` 返回 0；回归见 `t3_45_compaction_oracle.rs`。 |
| `/tree` 搜索行显示光标 | 不适用（功能差异） | pi-rust `TreeSelector` 尚未实现自由文本搜索输入，只支持 filter 模式/标签/折叠/分页；见 `LIMITATIONS.md` §1.7。 |
| llama.cpp 连接失败说明 server 与底层原因 | **已同步** | `LlamaClient::request_error` 输出 `Could not reach llama.cpp server at <url>: <cause>`；回归见 `llama.rs` 单测 `connection_errors_name_the_server_and_cause`。 |
| startup benchmark 后 dispose session runtime | 不适用 | pi-rust 无启动 benchmark 模式/对应 runtime 对象。 |
| branch summary 输入应用 `context_edit` | **已同步** | 新增 `crates/pi-core/src/agent/branch_summary.rs` 与 `projection::project_session_entry_with_edit`；TUI 请求改走 `<conversation>` 提示词、上下文编辑投影、文件操作清单与模型输出上限；回归见 `t_upstream_branch_summary.rs`。 |
| npm 更新后版本未变时告警 | 不适用 | pi-rust 不实现包管理 CLI 子命令（显式拒绝，见 `LIMITATIONS.md` §1.1）。 |
| 不支持架构跳过 fd/rg 自动下载 | 不适用（已记录差异） | pi-rust `grep`/`find` 从不自动下载外部 `rg`/`fd`（已有说明见 `LIMITATIONS.md` §1.4）。 |
| `grep` 工具加 `--no-config` 忽略 ripgrep 环境配置 | **已同步** | `grep::build_rg_args` 以 `--no-config` 开头；单测 `grep_args_ignore_ambient_ripgrep_config`。 |
| 自定义 UI overlay 关闭自己的 overlay | 不适用（功能差异） | pi-rust 仅支持单层宿主 overlay，`ctx.ui.custom` 的 `onHandle` 未实现（见 `LIMITATIONS.md` §1.4）；无多层 overlay 关闭错层问题。 |
| CompactionStatusIndicator 支持 colorFn 覆盖 | 已等价 | pi-rust 的上边框指示器整行按当前 thinking border 色渲染（`pi-tui` `editor_border_lines`），无需单独 colorFn 参数。 |
| OAuth selector 文案 `unconfigured` → `not configured` | 不适用 | pi-rust 尚未实现该 OAuth 选择器组件（OAuth 登录明确提示不支持，见 `LIMITATIONS.md` §1.2）。 |
| summary 请求移除固定输出上限（#11036） | **已同步** | `summarization_max_tokens` / `turn_prefix_max_tokens` 直接使用 `model_max_tokens`，`reserveTokens` 仅用于压缩触发；TUI 分支摘要同样使用模型输出上限；测试见 `t3_46_session_projection.rs`、`t_upstream_branch_summary.rs`。 |
| session `buildContextEntries` 避免 `push(...large slice)` 栈溢出（#12360） | 不适用 | Rust 实现按索引循环/`Vec::extend`，无 JS spread 参数栈溢出；既有迭代路径见 `projection.rs`。 |

## TUI / Editor / Rendering（5 项）

| 上游修复 | pi-rust 处置 | 证据 / 差异 |
|---|---|---|
| 短 paste marker（无尺寸后缀）重编号不产生 `undefined` | **已同步** | `marker_length`/`marker_syntax` 支持 `[paste #N]`；回归见 `p78c_paste_tests::short_paste_markers_renumber_without_size_suffix`。 |
| 无 `TERM_PROGRAM` 时识别 Alacritty 的 OSC 8 超链接 | **已同步** | `style.rs` 按 `TERM_PROGRAM=alacritty`、`TERM=alacritty*`、`ALACRITTY_WINDOW_ID` 识别；真彩与 hyperlinks 单测均覆盖。 |
| Kitty F1-F12 序列与 F13+ 忽略 | **已同步** | `input.rs` 支持 `P/Q/S` 功能键及 `11..24~` 带修饰映射，`is_release`/`is_repeat` 覆盖 `P/Q/S`，PUA 功能键不作为文本；回归见 `kitty_function_keys_and_release_repeat`，并同步 `fixtures/parity-keys/cases.json` 的 `ESC[1;2P` 期望。 |
| 深层嵌套 blockquote 指数级渲染 | 验证已等价 | pi-rust markdown 为 pulldown-cmark 单遍事件渲染，按 `quote_depth` 前缀排版，不递归重排每层；新增 `deeply_nested_blockquotes_do_not_explode` 回归（60 层输出 1 行）。 |
| 行首空白后仍可补全斜杠命令 | **已同步**（命令名） | `should_open_completion_with` / `completion_matches_with` / Tab/Enter 接受补全改为 `trim_start()` 并保留前导空白；回归见 `slash_completion_allows_leading_whitespace`。差异：pi-rust 尚未实现命令**参数**补全（如 `/model son` 的 provider/model 参数补全，见 `LIMITATIONS.md` §1.7）。 |

## 同时保留的既有本地行为

- `settle-ext` 等扩展夹具/边界行为不受本回移影响；`agent_before_settle` 的 `outcome`/`canContinue` 校验与 F485 保持一致。
- 现有 `PI-BR-PATCH`（Markdown `<br>` 宽容渲染）与 F482 的补全稳态高度/增量贴底逻辑保持原状。
- `fixtures/parity-keys/cases.json` 对 `ESC[1;2P` 的期望从旧版 `null` 更新为新上游的 `shift+f1`（补丁本身改变了上游行为）。
