# 与上游 pi 0.87.1 的差异与限制

本文件只记录**当前状态**：没实现什么、有意偏离什么、什么还没验证、以及平台与工具上的
硬限制。不记录历史批次与修复过程。

- 行为基准：`ref/pi-0.87.1/`（上游 commit `f07218c`）的实际生效路径。
- 每条尽量给出**核对方式**（代码位置 / 回归用例）；没有实测过的写"未验证"。
- 与上游不同但**有意为之**的，归入第 2 节并写明推翻条件；没有登记的偏离视为缺陷。

验证基线（当前代码）：

- 全量 `cargo nextest run`：1789 通过、1 skipped。
- TUI 逐帧对拍（三主题）：dark 125/125、light 27/27、truecolor 7/7 场景 `same`
  （最近一次全量回归的记录；重跑需本机装有上游 TS 包，见 `scripts/regress-tui.sh`）。
- 发布产物按被测对象跑过：4 平台二进制 + `SHA256SUMS`，附件回验 sha256 一致。

## 1. 未实现 / 不支持

### 1.1 CLI 子命令

上游把第一个原始参数是 `install` / `remove` / `uninstall` / `update` / `list` /
`config` / `auth` 时，分发给包管理/认证子命令（ref `package-manager-cli.ts:375-385`
只看 `args[0]`）。pi-rs **未实现**这些子命令，改为在同一个判定条件下**显式拒绝**：

```
pi-rs: 不支持的子命令：install（上游的包管理/认证子命令尚未实现；见 LIMITATIONS.md）
```

退出码 1。只看第一个原始参数，因此 `pi-rs -p install` 里的 `install` 仍是普通消息
（与 ref 的判定条件一致）。此前这种输入会**被当成用户消息发给模型**——静默的语义错位。
回归：`args::unsupported_subcommand_tests`、`t_f310_subcommand_reject`。

`--help` 列出的**选项**全部可用（`Args::unsupported` 为空，
`t3_27_args::every_help_flag_is_actually_implemented` 钉住）。`--skill` /
`--prompt-template` 走"未识别长选项 → 交扩展 flag"的通用路径：扩展没注册就报错退出。

### 1.2 OAuth 登录

`/login` 只支持 api_key 型 provider。标为 OAuth 的 provider（anthropic、
github-copilot、kimi-coding、meta、openai-codex、openrouter、openrouter-images、
radius、xai）在选择或指定时提示 `OAuth login for <name> is not supported yet.`，
不发任何网络请求。

### 1.3 模型与思考配置字段（anthropic 专属）

- `settings.json` 的 `thinkingBudgets`（自定义思考预算）未建模，只用内置默认表；
- `models.json` 的 `compat`（`forceAdaptiveThinking`、`supportsMidConvoEffort`）未建模，
  只落在条目的 `extra` 里。

两者都只对 anthropic 生效；当前使用（`openai-completions` / `openai-responses`）
不受影响。补齐约 30 行解析 + 传递，按需再补（ref `simple-options.ts:57-62`）。

### 1.3b RPC 命令覆盖

`rpc-types.ts` 的命令**已全部实现**（F317–F332 逐批补齐）：`set_session_name`、`set_auto_compaction`、
`set_auto_retry`、`abort_retry`、`get_session_stats`、`get_available_thinking_levels`、
`cycle_thinking_level`、`bash`、`abort_bash`、`set_steering_mode`、`set_follow_up_mode`、
`get_available_models`、`cycle_model`（运行期真正换 provider 并写 `model_change`）、
`export_html`（复用 `/export` 的静态单页渲染，与上游交互式页面有别，见 2.x）。

### 1.3c `resources_discover` 的已实现范围

`resources_discover` 已派发（F334）：启动时在**技能/模板发现之前**派发
（`reason:"startup"`，宿主先起来），`/reload` 时派发 `reason:"reload"` 并重载技能。
`skillPaths` / `promptPaths` 会并入资源发现；**`themePaths` 未接入**（pi-rs 没有
主题加载器，主题只支持内置那几套），扩展贡献主题目录不起作用。

### 1.4 扩展 API 未实现项

以下成员存在但**显式报告未实现**（`noteNotImplemented`），不静默成功：调用会记一条
`[ext-host] … 未实现（本批），已按 no-op 处理`，落到扩展日志（TUI 下写
`<agent_dir>/extensions.log` 并在退出时汇总到 stderr；print/rpc 直接转发 stderr），
不会把日志插进 TUI 画面。

- `pi.registerShortcut`、`pi.registerMessageRenderer`、`pi.registerEntryRenderer`；
- `pi.registerProvider`、`pi.registerNativeProvider`、`pi.unregisterProvider`
  （没有运行期 provider 注册表）；
- `pi.sendMessage`（用 `pi.sendUserMessage` / `pi.appendEntry` 替代）；
- `ctx.ui.getTheme`（无完整 Theme 对象）、`ctx.ui.addAutocompleteProvider`、
  `ctx.ui.setEditorComponent`、`ctx.ui.getEditorComponent`。

未派发的扩展事件（2 个，均无已装扩展使用）：

- `resources_discover`（ref `types.ts:550-560`）：允许扩展在 `session_start` 之后追加
  skill/prompt/theme 路径；
- `cache_warming_decision`（ref `types.ts:1384-1386`）：缓存预热决策。

其余未实现的行为差异：

- `ctx.ui.custom` 的 `onHandle`：只打印一条警告，不交出句柄；
- `ctx.sessionManager` 只有只读子集；写侧方法（`appendCustomEntry`、分支切换）未实现。
  已实现：`getSessionId`/`getSessionFile`/`getSessionDir`/`getCwd`/`getLeafId`/
  `getBranch`/`getEntries`/`getSessionName`；
- `ExtensionUIDialogOptions.timeout`（对话框自动消失 + 倒计时）未实现；`signal` 已实现；
- 扩展渲染钩子（`renderCall`/`renderResult`）只支持 `Text`/`Spacer`/`Container`
  的降级帧（`SelectList` 由 shim 渲染成这些帧）；`Box`/`Markdown`/`Table` 不支持
  （已装扩展中无使用）；
- `setWidget`/`setHeader`/`setFooter` 的组件工厂只接受 `render() -> string[]` 形态；
- `Ctrl+O` 只切换 `renderResult`，不触发扩展自定义组件的重渲染。

### 1.5 宿主动作帧

`host.action.call` 的动作目前只实现 `bash`（`createBashToolDefinition`）与 `exec`
（`pi.exec`）。其它动作名返回 `unknown host action`，不静默成功。

### 1.6 `llama.cpp`

内置 `/llama` 子命令只做"刷新 router 目录写 `models.json`"与 `load|unload|download`；
没有上游完整 TUI 管理器，也没有启动期自动刷新。

### 1.7 其他

- `/bug` 提示行未实现：上游在特定错误下会提示一行 `/bug` 引导上报；
- `--list-models` 的清单来自 `models.json` 与**二进制内置目录快照**的并集，
  内置部分可能与用户本机安装的上游版本目录不同步（输出格式逐字一致）。

## 2. 有意偏离（含推翻条件）

### 2.0b 扩展事件派发：覆盖与顺序（F338–F341）

对照 ref `agent-session.ts:1060-1138` 逐一核对 43 个事件（并用"注册全部事件、按到达顺序写日志"
的夹具在 print/rpc 真进程实测）后的现状：

- **派发点**：全部事件都有派发点；`print`/`json`/`rpc`/`tui` 四条 sink 共用
  `ext_tools::forward_extension_event`，不再有"某个模式漏一类事件"。
- **顺序**：钩子（`tool_call`/`tool_result`/`context`/`before_provider_*`）与通知
  （`message_*`/`tool_execution_*`/`agent_*`）走**同一条串行队列**（`emit_event_sync` +
  `EmitItem` 回执），顺序 = 入队顺序。实测每个工具调用为
  `tool_execution_start → tool_call → tool_result → tool_execution_end →
  message_start(toolResult) → message_end(toolResult)`，与 ref `agent-loop.ts:538-570`
  和 `agent-session.ts:551-563`（`afterToolCall` 在 finalize 内、`emitToolExecutionEnd` 之前）一致。
- **`message_end` 只有一个派发点**：`EventSink::message_end`（含替换语义）。此前 TUI 的
  assistant 会派发两次、`print`/rpc 下工具结果一次都没有；现在 system/user/assistant/
  toolResult 全部各一对 `message_start`/`message_end`（`t_f339` 断言两者数量相等）。
- **可能由扩展 RPC 触发的通知不阻塞**：`model_select`/`thinking_level_select`/
  `session_info_changed`/`session_compact`/`session_compact_failed` 用非阻塞入队
  （`emit_event`）。原因是这类事件可能由扩展命令 handler 触发（`await pi.setModel(...)`），
  此时宿主正在等 handler 返回，若 pi-rs 同步等 handler 处理新事件就会互等死锁
  （实测 300 s 超时）。它们都是纯通知，调用方不读返回值。

### 2.0a 运行期事件派发不设上限（F337）

`pi-rs` 原先给事件派发设上限（边界事件 30 s），超时后**丢弃**该事件并打印
`timeout waiting for host actor`。上游 `runner.ts:988-1002` 是顺序 `await handler(...)`、
无超时：扩展可以合法地在 handler 里长等待（`pi-agent-resilience` 在
`before_provider_request` 里按退避策略睡到 30 分钟），此时上游只会排队、不会丢。

现在运行期事件（排队派发 + `message_end`/`context`/`before_provider_*`/`session_*` 等）
一律**不设上限**等待 handler 完成；仅两处保留有界等待：
- `input`（10 s）：跑在 TUI 输入线程上，卡死会让按键无响应；
- `user_bash`（30 s）与 `session_shutdown`（1 s）：交互/退出路径，宁可放弃也不能挂住界面。
这两处是有意的工程权衡，不是遗漏。

### 2.0 唯一一处 `unsafe`：复位 `SIGPIPE`

各 crate 原本一律 `#![forbid(unsafe_code)]`。为了修 EPIPE panic
（`pi-rs --version | head -1` 会 `failed printing to stdout: Broken pipe` 并 panic），
`crates/pi-cli/src/main.rs` 的 crate 级属性改为 `deny`，并在**一个函数**里加了
`libc::signal(SIGPIPE, SIG_DFL)`：该函数带 `// SAFETY:`、`#[allow(unsafe_code, reason = "…")]`
与 `// lint-banned: allow-unsafe` 标记，`scripts/lint-banned.sh --self-test` 钉住
"只有带标记的行才放行"。

为什么必须 `unsafe`：Rust 运行时把 `SIGPIPE` 设为忽略，std 没有安全 API 能改回默认处置。
推翻条件：std 提供安全的信号 API，或上游改为在每条输出路径显式处理 `EPIPE`
（那时可改回 `forbid` 并删掉这处调用）。

1. **`settings.json` 的加载期校验**（用户要求）：ref 只报 JSON 语法/读写错误，
   pi-rs 额外校验 `defaultThinkingLevel` / `defaultProjectTrust` 枚举、
   `defaultProvider+defaultModel` 是否在注册表、`defaultTools` 名称是否已知。
   **只产生 warning、不阻断启动、不改文件**。推翻条件：用户要求严格对齐 ref 时移除。
2. **扩展加载失败容错**：ref 对 import 失败/factory 抛错在交互模式 `process.exit(1)`；
   pi-rs 一律容错，把每条问题显示在启动屏 `[Extension issues]`。
   推翻条件：要求与 ref 完全一致时改为 fatal。
3. **请求体 JSON 对象的键序**：provider payload 由 `serde_json::json!` 构造，其 `Map`
   默认是 `BTreeMap` ⇒ 键按**字典序**输出（文本块落成 `{"text","type"}`）；TS 用插入序
   （`{"type","text"}`）。语义相同；会话文件/事件走 serde 派生序列化，是 `type` 在前
   （与 TS 一致，golden 逐字节钉住）。推翻条件：某 provider 或对拍要求请求体字节一致时
   打开 `serde_json` 的 `preserve_order` 或改用手写序列化，再全量回归。
4. **kitty 键盘协议 flags 取 5 而非 7**：关闭位 2（上报事件类型），因为抬起事件是
   "退出后 shell 回显 `0;5:3u`"的唯一来源。代价是拿不到 release 事件。
   依据与推翻条件见 `notes/decisions.md`「F4/S4 改（定案）」；
   夹具偏离由 `gen-term.mjs` 的 `applyKnownDeviation` 映射记录，不手改期望值。
5. **序列化请求时剔除空名工具调用及其 tool 结果**：provider 对空名工具调用会整体报错，
   剔除可保住对话。推翻条件：目标 provider 都接受空名调用，或上游改在别处处理。
6. **会话文件原子写**：首次落盘/整文件重写走"同目录临时文件 → 同步 → 原子发布"，
   之后逐条追加；ref 直接 append。推翻条件：上游改为原子发布，或 tempfile 在支持平台
   不能保证同目录替换。
7. **`<br>` 渲染补丁 v3（PI-BR-PATCH）**：只放宽精确 `<br>` 变体——块级 `<br>` 视作
   `\n\n`（1 空行），内联被单换行夹住时视作 2 空行。上游没有等价放宽。
   推翻条件：上游自己支持 HTML 换行。
8. **扩展发起的 `ctx.fork` 跳过 `session_before_fork`**：本仓 host RPC 同步，扩展在
   `ctx.fork` 里再同步派发该钩子会自等待死锁（ref 的 runner 把 emit 排队）。
   推翻条件：宿主改成异步派发钩子后补上。
9. **缺 jiti 时的提示合并**：ref 没有"jiti 缺失"场景；pi-rs 把 stderr 与启动屏
   `[Extension issues]` 各合并成一条汇总（受影响扩展数 + 名单），避免刷屏。
10. **fullscreen 的实现方式**：ref 用组件树（`ScrollView`/`VStack`）布局；pi-rs 用
    "整帧生成 + 行切片"。可观察行为（滚动范围、首尾跳转、搜索高亮与计数、滚动条、
    选择手势、链接点击）按 ref 对齐，实现路径不同。

## 3. 未验证（缺环境或缺可复现输入）

- **真实 Kitty/iTerm2 终端的图片呈现**：编码层（Kitty/iTerm2 序列、4096 分片、
  尺寸/裁剪/删除）、静态帧与 pty 端到端都已覆盖；但本机 `TERM=xterm-256color`、
  无图形协议，**像素级目视效果未验证**。
- **Windows 真机行为**：产物是交叉编译 + 有限真机验证，整体标为**实验性**（见第 4 节）。
- **`request_secret`（pi-secrets）在真实用户目录下的密钥存储与跨会话复用**：
  掩码渲染、结果只报名字与长度、隔离 `HOME` 下临时目录全量扫描 0 命中已验证。
- **真实扩展的逐行样式对拍**：`ask_user`/`cg_recall`/`web_read` 的 `renderCall`
  已验证序列化与所用色名 SGR 一致；但缺可复现输入（分别需要 `ui.custom`、网关 id、
  联网），没有整帧逐行 SGR 比对。
- **`/resume` 的 `shutdown{resume}` → `start{resume}` 顺序断言**：真实运行成立
  （手工验证），但 pty 驱动会话选择器在负载下不稳定，未纳入自动化；
  startup / new / quit 三个 reason 已有用例。
- **扩展 `ctx.ui.confirm` / `ctx.ui.input` 面板**：与 `select` 共用面板，
  `select` 有逐帧 golden，`confirm`/`input` 未单独录制。
- **`thinking_level_select` 的 `previousLevel` 口径**：取自写入器记录的"最近一次档位"
  （续写会话时读文件里最后一条），ref 用内存态；文件被外部改动时可能不一致。
- **偶发并行丢条目**（F10 记录的 `p9_e3b_append`）：当前代码上 8/16 路并行各压
  80/120/240 次均未复现，因此无可重复复现手段，那部分代码未改。

## 4. 平台与工具限制

### 通用

- `ctrl+z`（挂起到后台）依赖作业控制：孤儿进程组里 `SIGTSTP` 被内核丢弃，
  此时只能观察到"恢复终端 + 重画"。
- `grep`/`find` 委托外部 `rg`/`fd`，**不自动下载**（上游会先尝试下载）。
  `fd` 探测顺序：`PI_FD_BIN` → `fd` → `fdfind`。
- 真彩判定与 ref 一致：`COLORTERM` 为 `truecolor`/`24bit` 时输出真彩，否则 256 色。

### Windows（实验性）

- **输入来源**：用终端库的事件（`KeyCode`/`KeyModifiers`），不请求 DA1/kitty 协议，
  因此无法区分 `ctrl+shift+字母` 一类组合。
- **粘贴**：经典 conhost 不发括号粘贴标记，只能按到达速率推断（间隔 ≤ 30ms 视为同一段，
  回车先挂起 60ms）。合批只影响编辑框里的折叠呈现，不会自动提交。
  误判来源：输入法一次上屏长整句可能被当成粘贴；极慢链路（串口、多跳 ssh、远程桌面）
  块间隔 > 60ms 时折叠计数会偏多。conhost 里 `Ctrl+V` 不是粘贴键（用 Shift+Insert 或右键）。
- **输入法光标位置**：候选框跟随终端光标；部分终端在隐藏硬件光标时不更新坐标，
  可设 `"showHardwareCursor": true`（或 `PI_HARDWARE_CURSOR=1`）显示硬件光标。
- **GBK 控制台**把 `↑`/`↓` 按双宽渲染，footer 尾部可能折 2 字符到下一行。
- **`ctrl+x` 复制**在 Windows 上退化为 OSC 52（上游用系统 `clip`）。
- **在 Windows 上跑 `cargo test --workspace`** 会有十来个用例因平台假设失败
  （mock-provider 是 Linux ELF、`/tmp` 路径、`COLORTERM` 等），与代码缺陷无关；
  等价验证在 Linux 侧完成。

## 5. 已知数值差异

- **无 usage 时的上下文百分比 ±0.1pp**：footer 的 `x%/Nk (auto)` 在没有 assistant
  usage 的帧上是估算值。两边公式一致，但"系统提示有多少字符"的口径不同
  （pi-rs 按 `sections` 拼装长度 + 紧凑 JSON 计），实测同一场景约差 150 token
  （128k 窗口下 1.2% vs 1.1%）。一旦出现真实 usage，两边完全一致。
  `golden-tui/T10`、`T52-tree-summarize` 记的就是这个差异。
- **无模型提示里的文档路径不同**：上游用安装包的 `docs` 目录；pi-rs 是单二进制，
  按 `PI_DOCS_DIR` → 可执行文件旁 `docs/` → 公开仓库地址回落。
  80 列终端下上游长路径会折行、这里的短地址不折行，整屏行数可能差几行（纯路径长度所致）。
- **大会话首屏耗时**受跨进程 Node/jiti 扩展宿主启动影响，119MB 会话慢于上游 AOT；
  23MB 会话已快于上游。数字随硬件与扩展集变化，**不是通用性能承诺**。

## 6. 输入层与渲染层的不变量

两条硬约束（源码与测试都按它写）：

- **字节偏移必须落在字符边界**：任何按字节切片的地方（渲染 span、截断、着色分段）
  都先收敛到 `char_indices` 给出的边界；多字节字符（`·`、`…`、中文、emoji）不得被切半。
- **输入缓冲不得丢字节**：`RespFilter`、`BracketPaste`、`PasteBurst`、`InputState`
  在超时/拆包时只能"重放已吞字节"或"原样放行"；被判为杂散的前缀要么补全后被吞，
  要么原样交回。

## 7. 相关文件

- `LIMITATIONS.md`（本文件）：与上游的差异与限制。
- `notes/decisions.md`：需要推翻条件的决策记录（kitty flags、扩展 fork、E4h 等）。
- `notes/local/`：本地排查与验证过程（不入库的部分见 `.gitignore`）。
- 上下文溢出恢复：行为已与 ref 一致（同一回合只做一次溢出恢复、摘要只重试瞬时错误、
  压缩事件成对），回归 `t_f311_overflow_summary_no_retry`、`t_f311_overflow_recovery_stops`、
  `t_f311_overflow_events`。曾评估两个候选改动——「摘要输入截断」与「阈值对齐 max_tokens」——
  结论是**都不做**：前者上游同款，后者属网关侧上限与模型声明不一致，由环境配置解决。
