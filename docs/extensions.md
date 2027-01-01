# 扩展（pi-rs）

本页描述当前实现的扩展能力、规则与限制；每条均对应代码位置或通过用例。
未验证的内容明确标"未验证"。与上游 pi 0.87.1 的其余差异见 `LIMITATIONS.md`。

## 1. 前置

- 需要本机有 `node`（实测 v24.22.2；更低版本未验证）。
- 找不到 `node` 时整个扩展宿主不加载，打印 `pi-rs: 扩展未加载：找不到 node（…）`，其余功能不受影响。
- `PI_NODE=/path/to/node` 可指定解释器。
- `.ts` 扩展需要 jiti；探测顺序见 §3。

## 2. 目录与发现规则

实现：`crates/pi-ext-host/src/client.rs` 的 `discover_extensions` /
`discover_extensions_in_order`；`crates/pi-cli/src/ext_tools.rs` 的 `start_host`。

- 发现顺序（ref `core/extensions/loader.ts:749-800`）：
  1. 项目级 `<cwd>/.pi/extensions/`
  2. 全局 `<配置目录>/extensions/`（`PI_CODING_AGENT_DIR` 或 `~/.pi/agent`）
  3. 同一个解析后路径只加载一次
- 目录内（ref `:705-744`）：
  - 直接文件 `*.ts` / `*.js`（另接受 `*.mjs`）；
  - 子目录入口 `index.ts` → `index.js` → `index.mjs`；
  - 不递归。
- `package.json` 的 `pi.extensions` 清单支持（清单里的相对路径，缺失项忽略；ref `loader.ts:667-687`）。
- `-e/--extension <path>` / `--extension=<path>` 支持（可重复；文件直接加载，目录按
  "清单 → `index.ts`/`index.js`/`index.mjs` → 目录内发现"展开；ref `cli/args.ts:176-179`、
  `loader.ts:780-795`）。用例：`crates/pi-cli/tests/p9_e3_extension_flag.rs`。
- 排序：按路径排序（ref 用目录读取顺序）。

示例：把 `tools/ext-host/fixtures/ui-ext.mjs` 以 `ui/index.js`（配 `package.json` 的
`{"type":"module"}`）放进 `<agentDir>/extensions/`，启动屏出现 `[Extensions]` + `  ui`，
`--list-tools` 能看到扩展工具。用例：`scenarios-tui/T88-ui-notify.json` 与
`golden-tui/T88-ui-notify/run-1/`（TS 录制）。

## 3. `.mjs` / `.js` 与 `.ts`

- `.mjs` / `.js`：Node 原生 ESM。
- `.ts`：需要 jiti，探测顺序（`tools/ext-host/runner.mjs` 的 `jitiCandidates()`）：
  `PI_JITI=` → 扩展目录及其上两级的 `node_modules/jiti` → 已安装 pi 的 `node_modules/jiti`。
- 加载选项与 ref `core/extensions/loader.ts:496-501` 一致（`moduleCache:false` + `virtualModules` + `tryNative:false`）。
- 缺 jiti 时 `.ts` 扩展被跳过并汇总为一条 stderr 提示与 `[Extension issues]` 条目，其余扩展照常加载。

## 4. 如何确认已加载

- 启动屏 `[Extensions]` 段：`  <名字>`（逗号+空格连接，按名字排序；ref `interactive-mode.ts:1821-1832`）。
- `pi-rs --list-tools`：扩展工具 `source=extension`。
- 失败文案：无 node / 找不到 runner / 握手失败 / 协议版本不符，各有对应 stderr 提示。

## 5. 支持的能力

| 能力 | 状态 | 验证 |
| --- | --- | --- |
| `registerTool` | 支持（含两轮模型调用往返） | `crates/pi-cli/tests/p9_1e1c_e2e.rs` |
| 事件派发 | 除 `cache_warming_decision` 外均有派发点（见 `LIMITATIONS.md` §1.4）；`resources_discover` 累加多个扩展贡献的资源目录 | `crates/pi-cli/tests/p9_1e1c_dispatch.rs`、`t_f334_resources_discover.rs` |
| `input`（`continue` / `transform` / `handled`） | `transform` 改写文本发给模型；`handled` 不跑 agent、不发请求；事件带 `source`，运行中排队（TUI 提交/`steer`/`followUp`/`sendUserMessage` 带 `deliverAs`）时带 `streamingBehavior` | `crates/pi-cli/tests/p9_e2_input.rs`、`t_f465_extension_payload_modes.rs` |
| `before_agent_start` | 返回的 `message` 以 `role:"custom"` 排在用户消息之后，保留 `content` 块、`display`、`details` 与真实时间戳；`systemPrompt` 覆盖在多个 handler 间链式可见；修改 `systemPromptOptions.sections` / `selectedTools` 回流到同一回合 | `crates/pi-cli/tests/p9_e3b_inject.rs`、`t_f477_before_agent_start_contract.rs` |
| `message_update` | `assistantMessageEvent` 与上游同形：`contentIndex`、`delta`/`content`/`toolCall` 及累积快照 `partial` 全部下发；`done`/`error` 带 `message`/`error` | `crates/pi-cli/tests/t_f254_message_update_payload.rs` |
| `before_provider_request` | 等待异步处理器；传入完整 provider payload，返回的任意值链式替换下一次真实请求体；取消时 abort `ctx.signal` 且不发请求 | `crates/pi-cli/tests/p9_f60_before_provider_request.rs`、`t_f253_payload_rewrite.rs`、`crates/pi-core/tests/t3_25_agent_loop.rs` |
| `turn_end` boundary | 支持 `custom_message` entries 与 `continue` 续跑；`turnIndex` 从 0 开始、每次边界后自增；无效/不支持的 entries 整批丢弃且不续跑 | `crates/pi-cli/tests/t_f252_turn_end_boundary.rs` |
| `executionMode:"sequential"` | 批次中任一工具声明 sequential 时整批串行 | `crates/pi-core/tests/t3_25_agent_loop.rs`、`crates/pi-ext-host/tests/integration_node.rs` |
| `registerFlag` 的 `number` 类型 | 保留类型声明，CLI 值按字符串交给扩展，默认值保持 number | `crates/pi-cli/tests/p9_e3b_flags.rs`、`crates/pi-ext-host/src/handshake.rs` |
| `registerFlag` / `getFlag` | 两阶段解析：`--demo-flag=v` / `--switch` 经扩展注册表校验后由 `pi.getFlag` 读取；未注册报 `Unknown option(s)` | `crates/pi-cli/tests/p9_e3b_flags.rs` |
| `ctx.ui.onTerminalInput` | Linux 转发原始终端字节；Windows 当前只转发 Esc | `crates/pi-ext-host/tests/integration_node.rs` |
| `agent_before_settle` | 支持 `entries`（`custom_message` 提交落盘并进入下一轮）、`continue:true` 再跑一轮、真实 `outcome`（completed/error/aborted）与 `canContinue` 校验；无 runnable 上下文的续跑报 `extension_error` 并 settle；各模式有防失控轮次上限 | `p9_e3b_settle.rs`、`p9_e3b_settle_entries.rs`、`t_audit_rpc_cli_fixes.rs` |
| `tool_call` 的 `block`/`reason` | 支持 | `crates/pi-cli/tests/p9_1d_e2e.rs` |
| `tool_result` 的替换 | 链式；落盘与下一轮请求体都是替换后内容 | `crates/pi-cli/tests/p9_1e1c_e2e.rs` |
| `ctx`：`cwd`/`mode`/`hasUI`/`model`/`thinkingLevel` | 支持（`model`/`thinkingLevel` 随切换更新） | `crates/pi-cli/tests/p9_1e1_ctx.rs` |
| `ctx.modelRegistry` / `ctx.scopedModels` | `session_start` 前下发可用模型快照与 scope；`pi-remote-control` 的远程模型列表可读 | `crates/pi-cli/tests/t_f258_extension_model_path.rs` |
| `pi.setModel` | 经 `host.action.call` 回 TUI 重建 provider、写 `model_change`、派发 `model_select{source:"set"}` 并回执 | `crates/pi-cli/tests/t_f258_extension_model_path.rs` |
| `pi.on(event, handler, { payload: "none" })` | 声明该订阅者不需要事件 payload（当前用于 `agent_end`；全部订阅者都声明时只传 `{type:"agent_end"}`，跳过整份 messages 序列化，默认仍完整） | `crates/pi-cli/tests/t_f465_extension_payload_modes.rs` |
| `pi.on("context", handler, { mode: "lazy" })` + `ctx.getContextMessageText(index)` | 轻量 context 协议：事件带 `{type:"context",mode:"lazy",messages:[{index,role,contentBytes,textBlockCount,toolName?,toolCallId?,isError?,details?,toolCalls?}]}`，按需取正文并返回 `{replacements:[{index,content}]}`；未声明 lazy 的扩展仍收完整 payload | `crates/pi-cli/tests/t_f465_extension_payload_modes.rs` |
| 扩展同名工具覆盖与 promptSnippet/promptGuidelines | 与 ref `Map.set` 一致：同名扩展覆盖内置定义与执行（覆盖为不传 `promptSnippet` 时不显示内置 snippet）；`--tools`/`--exclude-tools` 同样约束扩展工具；`promptSnippet` 折单行、`promptGuidelines` trim 去重后进入系统提示 `<tools>`/`<rules>` | `crates/pi-cli/tests/t_f502_tools_and_prompt_merge.rs` |
| `pi.getAllTools` / `pi.getActiveTools` / `pi.setActiveTools` | `getAllTools` 返回全部内置定义（8 个，按 `--tools`/`--exclude-tools` 过滤）+ 扩展工具；`getActiveTools` 返回当前激活集；工厂加载期调用按上游抛 `Extension runtime not initialized` | `crates/pi-cli/tests/p9_f61_before_tree.rs`、`crates/pi-ext-host/tests/p9_f165_no_silent_noop.rs` |
| `session_before_fork` | TUI `/fork`/`/clone` 与 RPC `fork` 派发；返回 `{cancel:true}` 时不建新会话（扩展 `ctx.fork` 除外，见 `LIMITATIONS.md` §1.4） | `crates/pi-cli/tests/p9_f61_slash_fork.rs` |
| `session_before_compact` | 派发 `preparation`/`branchEntries`；返回 `{cancel:true}` 取消，返回 `compaction` 时直接采用扩展摘要 | `crates/pi-cli/src/auto_compaction.rs` |
| `pi.exec` | 宿主 action 执行命令，返回 `{stdout,stderr,code,killed}`，支持 cwd/timeout | `crates/pi-cli/tests/t_f258_extension_model_path.rs` |
| `session_shutdown{reason:"reload"}` / `session_start{reason:"reload"}` | `/reload` 换宿主前派发 shutdown，重派发时 reason 为 reload | `crates/pi-cli/tests/p9_f61_reload.rs` |
| `ExtensionCommandContext.waitForIdle` / `getSystemPromptOptions` | 轮询 `ctx.isIdle`；选项含 `cwd` 与宿主下发值 | `crates/pi-cli/tests/t_f258_extension_model_path.rs` |
| `ctx.navigateTree(targetId, options)` | `host.action.call("navigateTree")` 回到 TUI，按 ref `agent-session.ts:3711-3726` 改会话链、重建会话区、回填目标用户消息并派发 `session_tree` | `crates/pi-cli/src/tui.rs`、`tools/ext-host/runner.mjs` |
| `ctx.newSession()` | `host.action.call("newSession")` 回到 TUI，与 `/new` 共用 `run_new_session`（含 `session_before_switch{reason:"new"}` 可取消与 `session_start{reason:"new"}`） | `crates/pi-cli/src/tui.rs`、`tools/ext-host/runner.mjs` |
| `ctx.fork(entryId, {position})` / `ctx.switchSession(path)` | `host.action.call` → 主循环执行（`fork` 支持 `before`/`at`，`switchSession` 与 `/resume` 共用 `switch_to_session`），经请求/回执通道把结果（含 `Invalid entry ID for forking`）带回扩展 | `crates/pi-cli/src/tui.rs`、`crates/pi-cli/src/ext_tools.rs` |
| `ctx.reload()` | `host.action.call("reload")` 回到 TUI，与 `/reload` 共用 `run_reload`（重载扩展宿主、keybindings、运行期设置），并重新派发 `session_start{reason:"reload"}` | `crates/pi-cli/src/tui.rs`、`tools/ext-host/runner.mjs` |
| `ctx.ui.notify(message, type)` | `info` → 会话区状态行；`warning`/`error` → `Warning: ` / `Error: ` 行 | `scenarios-tui/T88-ui-notify.json`（TS 逐帧 same） |
| `ctx.ui.setStatus(key, text)` | footer 下方单独一行，按 key 排序、空格连接、清洗+截断；`undefined` 清除 | 同上 |
| `ctx.ui.select/confirm/input/editor`（无 UI：print） | 按 ref `runner.ts:320-325` 的 `noOpUIContext` 返回 `undefined`/`false` | `crates/pi-cli/tests/p9_e2_ui_noui.rs` |
| `ctx.ui.select/confirm/input/editor`（RPC） | 经官方 `extension_ui_request` / `extension_ui_response` 通道与客户端往返（`timeout` 选项仍未实现） | `crates/pi-cli/tests/t_rpc_extension_ui.rs` |
| `ctx.ui.select`（TUI） | 面板版式与按键照 ref `extension-selector.ts`，与 TS 录制逐帧 `same` | `scenarios-tui/T89-ext-select.json`、`scenarios-tui-light/L-T89-ext-select.json` |
| `ctx.ui.confirm/input/editor`（TUI） | 与 select 共用同一套面板，未单独录制 golden | `crates/pi-ext-host/tests/ui_ask.rs` |
| `ctx.ui.setWidget(key, string[], {placement})` | 支持 `string[]` 形态（`aboveEditor`/`belowEditor`，按 key 升序、逐行渲染）；`undefined` 清除 | `crates/pi-tui` 单测 `extension_widget_tests` |
| `ctx.ui.setHiddenThinkingLabel` / `setWorkingMessage` / `setWorkingVisible` / `setWorkingIndicator` | 隐藏态思考标签、Working 文案/可见性/首帧；`frames: []` 隐藏整行 | `crates/pi-tui` 单测 `p76ao_thinking_tests` |
| `ctx.ui.setEditorText` / `pasteToEditor` | 替换编辑器或光标处追加 | `crates/pi-tui` 单测 `p76ao_thinking_tests` |
| `ctx.ui.getEditorText` | TUI 每帧同步 `ctx.editorText`，扩展读取当前编辑器 | `crates/pi-cli/src/tui.rs` |
| `ctx.ui.getAllThemes` / `setTheme` | 内置 + `--theme` 自定义主题列表；`setTheme` 校验后切换并返回 `{success}` | `crates/pi-cli/src/main.rs`、`tools/ext-host/runner.mjs` |
| 宿主动作帧（`createBashToolDefinition` 的 `bash`） | 执行经 `host.action.call` 交回宿主（`pi_core` 的 bash 工具） | `crates/pi-ext-host/tests/action_call.rs`、`tests/matrix.rs` |
| `ctx.sessionManager.getSessionFile()/getEntries()` | 只读：宿主给会话文件路径，扩展按需读文件解析条目 | `crates/pi-ext-host/tests/session_manager.rs` |
| `pi.getSessionName()` / `pi.setSessionName()` | 写入后 `ctx.sessionName` 与回读值即时刷新；未设过名字时返回 `undefined`（ref `types.ts:1508-1509`） | `crates/pi-ext-host/tests/session_name.rs` |
| `pi.sendUserMessage(text)` | print 路径排队的消息在下一轮注入；上限与 settle 共用 | `crates/pi-cli/tests/p9_e3b_sendmsg.rs` |
| `pi.appendEntry(customType, data)` | 写 `{type:"custom", customType, data}` 到会话文件 | `crates/pi-cli/tests/p9_e3b_append.rs` |
| `ctx.getContextUsage()` | 宿主在 ctx 里带 `usage{tokens,contextWindow,percent}`，扩展读到同一份 | `crates/pi-ext-host/tests/ctx_usage.rs` |
| `setWidget`（组件工厂）、`setHeader`/`setFooter` | 支持 `render() -> string[]` 的工厂形态；其它组件形态显式报错 | `crates/pi-ext-host/tests/footer_override.rs`、`crates/pi-tui` 单测 `extension_widget_tests` |
| `registerCommand` | `/name args` 命中扩展命令 ⇒ 调 handler、不跑 agent；未命中照常当 prompt；handler 抛错按 ref 视为已处理 | `crates/pi-cli/tests/p9_e3_commands.rs` |
| 内置 `/llama` | 目录刷新及 `load` / `unload` / `download` 子命令；RPC `get_commands` 与官方一致 | `crates/pi-cli/src/llama.rs` |
| `renderCall`（`Text`/`Spacer`/`Container`） | 工具块用扩展给的降级行替代默认摘要行；TS 录制 dark/light 逐帧 same（`T90-render-hook`） | `scenarios-tui/T90-render-hook.json` |
| `renderResult`（`Text`/`Spacer`/`Container`） | 结果区用扩展的降级行替代内置正文；TS 录制 dark/light 逐帧 same | `scenarios-tui/T90-render-hook.json` |
| 其它组件（`Box`/`Markdown`/`Table`/`SelectList`） | 不支持：整块回落内置渲染（`unsupported`） | `tests/p9_1e4a_frames.rs` |
| `user_bash` | TUI 输入 `!` / `!!` 执行前派发（ref `interactive-mode.ts:6732-6744`），扩展可返回 `{result}` 直接采用或 `{operations}` 替换执行，抛错时不回退本地执行；落盘形态 `role:"bashExecution"`，`excludeFromContext` 条目不进请求体 | `crates/pi-cli/tests/p9_f7c_resume_bash.rs` |

## 6. 与上游的差异

- **overlay**：`ctx.ui.custom(..., { overlay: true })` 由 `pi-cli` 在 frame 之上合成
  （垂直居中、盒宽 80 列、盒内清空写文字、盒外保留）；TS 录制 `T95-overlay` /
  `L-T95-overlay` dark/light 逐帧 same。`overlayOptions` 的 anchor/具体尺寸未实现、
  `onHandle` 仅提示未实现。
- **并发**：工具调用可并行；同一文件的 edit/write 通过 per-path 队列串行，不同文件仍并行。
  UI 按键/渲染钩子可在 invoke 期间并发（`Wire` 直连，`in_flight>0` 时）。
- **发现规则**：支持 `-e/--extension`、`package.json` 的 `pi.extensions`、`index.ts/js/mjs`；
  排序按路径（上游按目录读取顺序）。
- 其余未实现/不支持项见 `LIMITATIONS.md` §1.4。

## 7. 已装扩展兼容性现状

当前 11 个扩展（`context-gateway`、`pi-agent-resilience`、`pi-ai-summary`、`pi-bash-guard`、
`pi-handoff-gate`、`pi-interact`、`pi-remote-control`、`pi-secrets`、`pi-subagent`、`web-read`、
`web-search`）在隔离环境实测全部加载，`--list-tools` 输出 4 builtin + 11 extension。
它们用到的 `ctx.ui.*`、`ctx.isProjectTrusted`、`ctx.getContextUsage`、
`pi.registerMarkdownTransformer`、`pi.events`、`pi.appendEntry`、`pi.getFlag` 等均在 runner 实现。

与这些扩展相关、由宿主保证的行为：

- `pi.getAllTools()` 返回全部内置定义（8 个：read/bash/powershell/edit/write/grep/find/ls，
  按 `--tools`/`--exclude-tools` 过滤）+ 已注册扩展工具；`pi.getActiveTools()` 返回当前激活集。
  扩展工厂加载期间调用 `pi.getAllTools()` 会抛 `Extension runtime not initialized`（同 ref `loader.ts`）。
- `pi-subagent` 的子进程定位：该扩展的 `resolvePiCommand()` 读 `process.execPath` + `argv[1]`；
  pi-rs 宿主是 `node …/runner.mjs`，扩展支持 `PI_SUBAGENT_PI_BIN` 覆盖。宿主在用户未显式设置时
  注入该变量为当前 pi-rs 可执行文件路径（用例：`crates/pi-cli/tests/t_f455_subagent_pi_bin.rs`）。
  已验证注入与子进程参数解析；真实模型回合端到端未验证。
- `web-read` / `web-search` 只使用 `pi.on` / `pi.registerTool`，外部依赖（chromium/python）在扩展进程内运行。
