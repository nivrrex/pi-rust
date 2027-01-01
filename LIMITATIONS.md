# 与上游 pi 0.87.1 的差异与限制

本文件只描述**当前状态**：没实现什么、有意偏离什么、什么还没验证、以及平台与工具上的硬限制。

- 行为基准：`ref/pi-0.87.1/`（上游 commit `f07218c`）的实际生效路径。
- 每条尽量给出核对方式（代码位置 / 回归用例）；没有实测过的写"未验证"。
- 与上游不同但**有意为之**的归入第 2 节并写明推翻条件；没有登记的偏离视为缺陷。

当前验证基线：

- CLI（print/json/rpc）：92 可跑场景全部 `same`（`scripts/regress-cli.sh`）
- TUI 逐帧文本对拍：dark 125/125、light 27/27、truecolor 7/7 `same`（`scripts/regress-tui.sh`）
- TUI 样式逐格对拍（`STYLE_CHECK=1`）：dark 语料 81 `same` / 44 `style` / 0 `different`，
  差异格数 814（`tools/difftest/compare-style.mjs`，口径见 `docs/style-parity.md`）
- Rust 测试：`cargo nextest run --workspace --no-fail-fast` 全量 1993 项全绿（1 个用例按环境条件跳过）；`cargo test --workspace --doc` 通过


> **上游 0.87.1 自身缺陷与对比基准说明**：见 [`docs/upstream-0.87.1-known-issues.md`](docs/upstream-0.87.1-known-issues.md)。
> 其中列出的“已活体验证上游缺陷”（如 `!!` 的 `excludeFromContext` 仍计入压缩 token、短 `[paste #N]` 重编号拼出 `undefined`、Kitty 带修饰功能键解析漏项、dark/light 启动首帧竞态）均属于 pi-rs **有意修复的偏离**；另含审计中未复现的候选假说负向记录，供后续评审防止误改。
## 1. 未实现 / 不支持

### 1.1 CLI 子命令

上游把第一个原始参数为 `install` / `remove` / `uninstall` / `update` / `list` /
`config` / `auth` 时分发给包管理/认证子命令（ref `package-manager-cli.ts:375-385`）。
pi-rs 未实现这些子命令，在同一判定条件下显式拒绝并以退出码 1 结束：

```
pi-rs: 不支持的子命令：install（上游的包管理/认证子命令尚未实现；见 LIMITATIONS.md）
```

只看第一个原始参数，因此 `pi-rs -p install` 里的 `install` 仍是普通消息。
回归：`args::unsupported_subcommand_tests`、`t_f310_subcommand_reject`。

`--help` 列出的选项全部可用（`Args::unsupported` 为空，
`t3_27_args::every_help_flag_is_actually_implemented` 钉住）。`--skill` /
`--prompt-template` 走"未识别长选项 → 交扩展 flag"的通用路径：扩展没注册就报错退出。

### 1.2 OAuth 登录

`/login` 只支持 api_key 型 provider。标为 OAuth 的 provider（anthropic、
github-copilot、kimi-coding、meta、openai-codex、openrouter、openrouter-images、
radius、xai）在选择或指定时提示 `OAuth login for <name> is not supported yet.`，
不发网络请求。

### 1.3 模型兼容性 `compat` 字段

- `anthropic-messages` 已接入 `sendSessionAffinityHeaders` / `sessionAffinityFormat`、
  `supportsEagerToolInputStreaming`、`supportsLongCacheRetention`、
  `supportsCacheControlOnTools`、`allowEmptySignature`、`forceAdaptiveThinking`；
  未建模 `supportsTemperature`、`supportsStrictTools`、`supportsMidConvoEffort`、
  `supportsMidConvoSystemMessages`、`supportsMidConvoToolChanges`、`allowedFallbackModels`。
- `openai-completions` 已接入 compat 探测与核心覆盖，以及 `supportsFinishReason`、
  `thinkingFormat`（含 `chat-template` / `baseten` 的 `chatTemplateKwargs` / `chatTemplateArgs`
  与 `model.thinkingLevelMap` 映射）、`cacheControlFormat:"anthropic"`、消息转换相关的
  `requiresAssistantAfterToolResult` / `requiresToolResultName` / `requiresThinkingAsText` /
  `requiresReasoningContentOnAssistantMessages` / `sendSessionAffinityHeaders` /
  `sessionAffinityFormat`；未建模 `openRouterRouting`、`vercelGatewayRouting`、
  `vllmPriority`、`supportsStrictMode`、`supportsOpenAIGrammarTools`、`supportsMidConvo*`。
- `openai-responses` 已接入 `supportsDeveloperRole`、`supportsLongCacheRetention`、
  `sessionAffinityFormat`、`thinkingLevelMap`、`response_meta` 与流取消；未建模
  `supportsStrictMode`、`supportsAdditionalTools`、`supportsToolSearch`、
  `supportsExplicitPromptCacheMode`、`supportsMaxOutputTokens`。

### 1.4 扩展 API

以下成员存在但显式报告未实现（`noteNotImplemented`）：调用会记一条
`[ext-host] … 未实现，已按 no-op 处理` 到扩展日志（TUI 下写 `<agent_dir>/extensions.log`
并在退出时汇总到 stderr；print/rpc 直接转发 stderr），不会把日志插进 TUI 画面。

- `pi.registerShortcut`、`pi.registerMessageRenderer`、`pi.registerEntryRenderer`
- `pi.registerProvider`、`pi.registerNativeProvider`、`pi.unregisterProvider`（没有运行期 provider 注册表）
- `pi.sendMessage`（可用 `pi.sendUserMessage` / `pi.appendEntry` 替代）
- `ctx.ui.getTheme`、`ctx.ui.addAutocompleteProvider`、`ctx.ui.setEditorComponent`、
  `ctx.ui.getEditorComponent`

未派发的扩展事件：

- `cache_warming_decision`（ref `types.ts:1384-1386`）未派发

其它行为差异：

- `ctx.ui.custom` 的 `onHandle` 只打印警告，不交出句柄；
- `ctx.ui.custom` 传给组件的 `tui.requestRender()` 当前为 no-op：只有组件处理输入或宿主尺寸变化时
  才重渲染，定时器等异步回调主动调用 `requestRender()` 不会刷新画面（已装扩展均走输入驱动路径）；
- `ctx.sessionManager` 是只读子集：`getSessionId` / `getSessionFile` / `getSessionDir` /
  `getCwd` / `getLeafId` / `getBranch` / `getEntries` / `getSessionName`；写侧方法
  （`appendCustomEntry`、分支切换）未实现；
- `ExtensionUIDialogOptions.timeout`（自动消失 + 倒计时）未实现；`signal` 已实现；
  RPC 模式已支持 select/confirm/input/editor 的 `extension_ui_request` /
  `extension_ui_response` 往返（print 模式仍按 `noOpUIContext` 返回取消值）；
- 扩展渲染钩子（`renderCall` / `renderResult`）只支持 `Text` / `Spacer` / `Container`
  的降级帧（`SelectList` 由 shim 渲染成这些帧）；`Box` / `Markdown` / `Table` 不支持
  （已装扩展中无使用）；
- `setWidget` / `setHeader` / `setFooter` 的组件工厂只接受 `render() -> string[]` 形态；
- `Ctrl+O` 只切换 `renderResult`，不触发扩展自定义组件的重渲染；
- 扩展 `ctx.fork` 不派发 `session_before_fork`，扩展自己发起的 `ctx.switchSession` 也不派发
  `session_before_switch`：宿主 RPC 同步，扩展在 action 内再同步派发钩子会自等待死锁
  （ref 的 runner 把 emit 排队，不会自锁）；用户交互路径 `/resume` 仍会派发；
- 扩展贡献的主题目录（`themePaths`）不生效：pi-rs 没有主题加载器，只支持内置与 `--theme` 指定主题；
- `grep` / `find` 委托外部 `rg` / `fd`，不自动下载（上游会先尝试下载）；
  `fd` 探测顺序：`PI_FD_BIN` → `fd` → `fdfind`。

### 1.5 宿主动作帧

`host.action.call` 实现的动作是 `bash`（`createBashToolDefinition`）与 `exec`（`pi.exec`）。
其它动作名返回 `unknown host action`，不静默成功。

### 1.6 `llama.cpp`

内置 `/llama` 子命令做"刷新 router 目录写 `models.json`"与 `load|unload|download`；
没有上游完整 TUI 管理器，也没有启动期自动刷新。

### 1.7 其它

- **`/share` 与 `/bug` 子命令未实现**（输入后给一行 `Command /share is not implemented yet.`）：
  两者都依赖上游自有服务，本仓没有对等端点：
  - `/share`（`modes/interactive/session-share.ts:1-217`）：先试 `radius` provider 上传，
    再回落到 `gh gist create --public=false`，成功后给出 `pi.share` 查看器链接；
  - `/bug`（`modes/interactive/bug-report.ts`）：交互式选项 + 用当前模型写摘要 +
    打包 zip + 上传到上游 bug 接收端，失败才回落到导出 zip。
  推翻条件：出现可用的查看器/接收端，或只需 `gh gist` 那半段。
- `/bug` 提示行未实现：上游在特定错误下会提示一行 `/bug` 引导上报；
- 全屏搜索按单行匹配（剥离 ANSI 后按 Unicode 大小写折叠、可见列定位），未实现 ref
  `alt-screen-search.ts` 的跨行语料与空白归一；`fullscreenScrollbar="always"` 时滚动条直接
  覆盖最右列，未像 ref `ScrollView.getContentWidth` 那样预留 1 列缩窄 transcript 折行宽度；
- `--list-models` 的清单来自 `models.json` 与二进制内置目录快照的并集，内置部分可能与
  本机安装的上游版本目录不同步（输出格式逐字一致）。
- `/tree` 选择器尚未实现自由文本搜索输入（只支持 filter 模式、标签、折叠与分页），因此上游
  “搜索行光标”修复在 pi-rust 无对应路径（见 `docs/upstream-backport-parity.md`）。
- 斜杠命令补全只支持命令名（含行首空白后的命令名补全），不支持上游的命令参数补全
  （例如 `/model son` 的模型参数候选）。
- 模型分支摘要请求已使用上游的条目准备/提示词/上下文编辑/文件清单，但尚未接入
  summarization retry 与 Esc 取消（TUI 分支摘要线程保持单次请求）。
- 交互模式恢复 `--session` 时会话头 `cwd` 不存在时弹出上游 `session-cwd` 的 `Continue` / `Cancel` 选择器（`Continue` 回落到进程 cwd，`Cancel` 放弃恢复；`F491`，`src/startup_selector.rs`）；非交互 `print/json/rpc` 模式按上游报 `Stored session working directory does not exist` 并退出 1；
  print/json/rpc 非交互模式按上游报 `Stored session working directory does not exist` 并退出 1。
- 上游 v0.87.1→v1.11.0 bugfix 回移的逐项处置见 `docs/upstream-backport-parity.md`
  （Google/Bedrock/Codex API、V8 字符串、npm 包管理等在 pi-rust 无对应实现）。
- `agent_before_settle` 的 `plugin` UI/`pi.sendMessage` 排在 `agent_end` 的 pending custom
  消息尚未实现（扩展 API 限制见 §1.4）；已支持 `entries`/`continue`、`outcome` 与
  `canContinue` 校验（无 entries 且上下文以 assistant 结尾的 `continue:true` 会报
  `extension_error` 并 settle）。

## 2. 唯一一处 `unsafe`

### 2.1 本轮对齐与有意的行为修正摘要（核对入口）

- **Anthropic 流式终态（`F500`）**：按 `anthropic-messages.ts` 的 `mapStopReason` 与 EOF 检查对齐——支持 `pause`、`refusal`（优先 `stop_details.explanation`）与未知 stop reason（转 `stopReason` 为 `error` 的 Error 事件）；`message_delta` 之后若无 `message_stop` 就 EOF，按错误结束（`Anthropic stream ended before ...`）而不当作正常 `toolUse`/`length` 完成；`event: error` 的 `message` 取原始 `sse.data`。`crates/pi-ai/tests/t_f500_anthropic_stream_terminal.rs`。
- **Kitty 可打印键解码补全（`F501`）**：在 `decode_printable_key` 中实现 ref `decodeKittyPrintable` 与 `decodeModifyOtherKeysPrintable`（仅允许 shift/lock 位，优先 shifted codepoint）；当命名键未命中键绑定时插入可打印字符，补齐上游 CSI-u 下非 ASCII/Shift 字母输入路径。`crates/pi-cli/tests/t_f501_kitty_printable.rs`。
- **工具注册表与系统提示（`F502`）**：按 ref `agent-session.ts:3171-3209` 改为同名扩展工具覆盖内置（`Map.set` 语义），扩展工具同样受 `--tools`/`--exclude-tools` 过滤，`--tools` 优先于 `--no-tools`；可选内置与扩展的 `promptSnippet`/`promptGuidelines` 进入 `<tools>`/`<rules>`。`crates/pi-cli/tests/t_f502_tools_and_prompt_merge.rs`。
- **本轮验证边界**：已跑全量 nextest、doctest、clippy、S01 差分（A/B/C/fs/exit 全 same）与项目门禁自检；未重新录制 92/125/27/7 全量 golden 差分，也未在 Windows 虚拟机重测最新 Windows 二进制。

`crates/pi-cli/src/main.rs` 的 `restore_default_sigpipe()`：把 `SIGPIPE` 复位为默认处置
（Rust 运行时默认忽略它，`println!` 在管道关闭时会 panic，例如 `pi-rs --version | head -1`）。
这是全仓唯一允许的 `unsafe`（`#[allow(unsafe_code, reason = ...)]` + `// SAFETY:` 注释），
其余代码由 `scripts/lint-banned.sh` 禁止 `unsafe`/`unwrap`/`expect`/`panic!`（测试除外）。

## 3. 未验证（缺环境或缺可复现输入）

- **真实 Kitty/iTerm2 终端的图片呈现**：编码层（Kitty/iTerm2 序列、4096 分片、尺寸/裁剪/删除）、
  静态帧与 pty 端到端都已覆盖；本机无图形协议，像素级目视效果未验证。
- **Windows 真机行为**：产物是交叉编译 + 有限真机验证，整体标为实验性（见第 4 节）。
- **`request_secret`（pi-secrets）在真实用户目录下的密钥存储与跨会话复用**：
  掩码渲染、结果只报名字与长度、隔离 `HOME` 下临时目录全量扫描 0 命中已验证。
- **真实扩展的逐行样式对拍**：`ask_user` / `cg_recall` / `web_read` 的 `renderCall`
  已验证序列化与所用色名 SGR 一致；缺可复现输入（分别需要 `ui.custom`、网关 id、
  联网），没有整帧逐行 SGR 比对。
- **`/resume` 的 `shutdown{resume}` → `start{resume}` 顺序断言**：真实运行成立，
  pty 驱动会话选择器在负载下不稳定，未纳入自动化；startup / new / quit 三个 reason 已有用例。
- **扩展 `ctx.ui.confirm` / `ctx.ui.input` 面板**：与 `select` 共用面板，
  `select` 有逐帧 golden，`confirm` / `input` 未单独录制。
- **`thinking_level_select` 的 `previousLevel` 口径**：取自写入器记录的最近档位
  （续写会话时读文件里最后一条），ref 用内存态；文件被外部改动时可能不一致。
- **`pi-subagent` 真实模型回合端到端**：子进程定位（`PI_SUBAGENT_PI_BIN` 注入）与子进程参数
  解析（`--mode json`、`--session-dir/--session-id`、`--fork`、`--tools`、`--system-prompt`）
  已验证；无凭据，未跑真实模型回合。

## 4. 平台与工具限制

### 通用

- `ctrl+z`（挂起到后台）依赖作业控制：孤儿进程组里 `SIGTSTP` 被内核丢弃，
  此时只能观察到"恢复终端 + 重画"。
- 真彩判定与 ref 一致：`COLORTERM` 为 `truecolor` / `24bit` 时输出真彩，否则 256 色。
- 扩展需要本机有 `node`；`.ts` 扩展需要 jiti（`PI_JITI`）。

### Windows（实验性）

- **关闭 DYNAMICBASE 固定映像基址**：`x86_64-pc-windows-gnu` 默认带 ASLR；实测在
  Windows 10 LTSC 2019（17763）上，映像被重定位后 Rust `std` 启动阶段访问
  `#[thread_local]` 读到空 TLS 槽，进程在输出任何内容前以 `0xC0000005` 崩溃
  （`--version` / `-c` 等全部入口都表现为“执行后没有反应”）。`crates/pi-cli/build.rs`
  对 `windows-gnu` 可执行文件追加 `-Wl,--disable-dynamicbase`（固定 ImageBase
  `0x140000000`）；VM 实测 `--version` / `--help` 正常返回 0。代价是 Windows 产物
  不参与 ASLR。推翻条件：工具链/链接器侧修复该 TLS+重定位问题并在真机复验后可移除。
- **输入来源**：用终端库的事件（`KeyCode` / `KeyModifiers`），不请求 DA1/kitty 协议，
  因此无法区分 `ctrl+shift+字母` 一类组合。
- **粘贴**：经典 conhost 不发括号粘贴标记，只能按到达速率推断（间隔 ≤ 30ms 视为同一段，
  回车先挂起 60ms）。误判来源：输入法一次上屏长整句可能被当成粘贴；极慢链路
  （串口、多跳 ssh、远程桌面）块间隔 > 60ms 时折叠计数会偏多。
  conhost 里 `Ctrl+V` 不是粘贴键（用 Shift+Insert 或右键）。
- **输入法光标位置**：候选框跟随终端光标；部分终端在隐藏硬件光标时不更新坐标，
  可设 `"showHardwareCursor": true`（或 `PI_HARDWARE_CURSOR=1`）显示硬件光标。
- **GBK 控制台**把 `↑` / `↓` 按双宽渲染，footer 尾部可能折 2 字符到下一行。
- **`ctrl+x` 复制**在 Windows 上退化为 OSC 52（上游用系统 `clip`）。
- **在 Windows 上跑 `cargo test --workspace`** 会有十来个用例因平台假设失败
  （mock-provider 是 Linux ELF、`/tmp` 路径、`COLORTERM` 等），与代码缺陷无关；
  等价验证在 Linux 侧完成。

## 5. 已知数值差异

- **无 usage 时的上下文百分比 ±0.1pp**：footer 的 `x%/Nk (auto)` 在没有 assistant usage
  的帧上是估算值。两边公式一致，但系统提示字符数的口径不同（pi-rs 按 `sections` 拼装
  长度 + 紧凑 JSON 计），同一场景约差 150 token（128k 窗口下 1.2% vs 1.1%）。
  出现真实 usage 后两边完全一致。`golden-tui/T10`、`T52-tree-summarize` 记录该差异。
- **无模型提示里的文档路径不同**：上游用安装包的 `docs` 目录；pi-rs 是单二进制，
  按 `PI_DOCS_DIR` → 可执行文件旁 `docs/` → 公开仓库地址回落。80 列终端下上游长路径会折行、
  短地址不折行，整屏行数可能差几行（纯路径长度所致）。
- **大会话首屏耗时**受跨进程 Node/jiti 扩展宿主启动与全历史渲染影响，随硬件与会话规模变化；
  不作为固定性能承诺。
- **粗体属性在局部重绘帧的差异（未复刻）**：上游主屏写回器在增量重绘单行时会丢掉
  `\x1b[1m`，同一条源码在不同场景输出不一致：`golden-tui/T67-resume-named` 的 `/resume`
  标题行 `Resume Session (All)` 是 `bold=true`，而 `golden-tui/T63-resume-threaded` 同一行
  是 `bold=false`；`pi v0.87.1` 的 `pi` 在 `T04`/`T33` 是 `bold=true`、在
  `T26`/`T29`/`T41`/`T63` 是 `bold=false`。pi-rs 的行写回器是整行发射（总是带属性），
  要逐格归零需复刻上游"按格比较属性"的写回算法，当前不复刻（`compare-style` 将这类格
  记为 `bold` 差异）。推翻条件：上游修掉该写回行为，或改为逐格写回时再对齐。
- **样式层剩余逐格差异（`STYLE_CHECK=1` 共 814 格）**：除上述 bold 偏离外，分散在
  路径/年龄/UUID 等易变文本与少量行内分段细节（`docs/style-parity.md` 列有分类口径）。
- **大活跃会话的 TUI 首帧**：按上游行为首帧逐行渲染并写出整个 transcript（不裁剪到视口），
  输出量与内存随会话大小增长；超长未压缩会话首帧会明显变慢并产生较大终端输出。
  当前保持与上游对拍一致，不做视口裁剪。
- **启动期不输出仅编辑器+页脚的中间帧（有意偏离 T80 dark golden 的竞态帧）**：F493 曾按
  `ui.start()` 先于 `renderInitialMessages()` 的代码顺序同步先画一帧编辑器+页脚；大 session
  实际启动时该帧会停留约 1 秒成为肉眼可见的空框架。上游正常启动在首个渲染定时器前完成
  初始消息装载，只先输出 `Model scope:` 控制台模型行再输出完整首帧（T80 dark golden 的
  中间帧是定时器竞态产物）；pi-rs 现跳过该早帧，首个同步帧即包含 header/资源/正文/页脚。
  推翻条件：上游在正常启动路径稳定输出该中间帧且要求逐帧复刻。

- **内容缩短时默认把底部贴回终端底行（有意偏离上游）**：上游 `pi-tui` 主屏差分在内容
  变短但仍有满屏历史时（多行工具/输入模态关闭、面板收起、widget 行数减少等），只清掉多出
  的底部行，不调整 `viewport_top`，于是 footer 上移 N 行、下方留白，直到后续新行再把它
  滚回底部（真机表现为"数据刷新时最下方跳跃"）。上游 `terminal.clearOnShrink` 默认
  `false`，不处理该情形。pi-rs 在设置与环境变量都未显式指定时默认打开等价的
  `pin_bottom_on_shrink`：仅当缩短后内容仍 ≥ 终端高度时，在可见视口内以相对光标移动 +
  `ESC[2K` 增量重画并把视口钉底（默认不输出 `ESC[2J`/`ESC[3J`、不清 scrollback；视口含
  Kitty 图像时回退安全整屏路径）；显式 `terminal.clearOnShrink` 或
  `PI_CLEAR_ON_SHRINK`（`1`/`0`）保持上游语义。
  偏离原因：用户反馈在 leantty 等终端中底部输入/状态层跳动；推翻条件：上游修复该差分
  行为，或用户显式关闭 `clearOnShrink`/设置 `PI_CLEAR_ON_SHRINK=0`。

## 6. 输入层与渲染层的不变量

- **字节偏移必须落在字符边界**：任何按字节切片的地方（渲染 span、截断、着色分段）
  都先收敛到 `char_indices` 给出的边界；多字节字符（`·`、`…`、中文、emoji）不得被切半。
- **输入缓冲不得丢字节**：`RespFilter`、`BracketPaste`、`PasteBurst`、`InputState`
  在超时/拆包时只能重放已吞字节或原样放行；被判为杂散的前缀要么补全后被吞，要么原样交回。

## 7. 相关文件

- `LIMITATIONS.md`（本文件）：与上游的差异与限制
- `docs/extensions.md`：扩展发现、支持矩阵与差异
- `docs/style-parity.md`：样式层逐格对拍口径与工具
- `docs/tui-status-indicator.md`：TUI 状态指示器的语义与回归守卫
- `spec/`：上游行为规格抽取
