# 变更记录

本文件记录 pi-rs 面向使用者的显著行为修复与对齐变化；内部决策与维护记录见提交历史。
上游行为基准：pi **0.87.1**（`v0.87.1` / `f07218c`）。

## 0.87.1 维护版（第二轮审计修复，F499–F502 及门禁加固）

### 扩展、工具与系统提示

- **同名扩展工具覆盖内置（对齐上游 `Map.set` 语义）**：此前同名扩展工具会被“内置优先”去重跳过，导致扩展包装的
  `bash` 等工具不会真正执行；现在扩展工具覆盖同名内置定义与执行体并保留其在注册表中的原插入位置，且同样受
  `--tools` / `--exclude-tools` 过滤。`--tools` 非空时优先于 `--no-tools`，`--no-builtin-tools` 只清内置激活集、
  保留未排除的扩展工具（`F502`）。
- **扩展工具提示声明生效**：扩展工具的 `promptSnippet`（折叠为单行）与 `promptGuidelines`（trim 去重）现在写入系统提示的
  `<tools>` 与 `<rules>` 段；可选内置工具（`grep` / `find` / `ls` / `powershell`）进入激活集时也带各自的 `promptSnippet`。
  被覆盖的内置工具若新定义未给 `promptSnippet`，不再残留旧的 `<tools>` 提示行（`F502`）。
- **扩展宿主启动时序**：TUI 首批工具行请求等待后台 `session_start` 完成后再发起，避免扩展在 `session_start` 中安装的
  `Tool.render` 原型补丁尚未就位就把工具行永久判定为“无人接管”；`/tree` 等重建后仍能重新折叠。
  修复一次 1.6s 忙等导致的折叠超时后工具行可正常重试。
- **RPC 会话初始化与命令顺序**：`session_start` 在第一条普通 RPC 命令执行前完成（与上游 `agentSession.bindExtensions`
  顺序一致），同时主线程照常响应 `session_start` 内的 `ctx.ui.select/input/confirm/editor` 对话框输入，不再死锁；
  扩展命令 `sendUserMessage` 在 `session_start` 已触发的状态下可靠启动 run。

### Anthropic 流式终态与参数/输入

- **Anthropic 流式终态对齐上游**：`pause_turn` 映射为正常 `stop`；`refusal` 优先取 `stop_details.explanation`；未知 stop
  reason 生成带 `Unhandled stop reason: ...` 的错误终态；`message_delta` 后缺 `message_stop` 的断流改报
  `Anthropic stream ended before message_stop` 而不是误发 `ToolUse`/`Length` 完成；空流 EOF 报缺少 stop reason；SSE `error`
  事件直接以原始 data 作为错误消息（`F500`）。
- **Kitty / modifyOtherKeys 可打印字符输入**：补齐 CSI-u（含 shifted key、Keypad 等价码、Shift/锁定位判定）与
  `CSI 27;<mod>;<codepoint>~` 的可打印解码；未命中键绑定的非 ASCII / Shift 可打印序列正确插入编辑器（`F501`）。
- **CLI 参数与提示词顺序**：`--thinking` 非法值记告警且不覆盖已有合法档位；`--mode` 缺值或不合法值给出明确诊断；
  `--name` 去空白后为空时报错退出 1 并在正常会话生效；`--print` 后位置参数与标准输入 trim 后的拼接顺序对齐上游（`F499`）。
- **TUI 主题缓存失效**：切换主题后 `RenderCache` 的调色板指纹变化会使缓存行与行内样式失效，不再沿用旧主题颜色；
  折叠行的缓存键哈希改为无分配的逐行内容哈希。

### 门禁与工程

- 修复 `lint-banned.sh`、`check-ctx-model-shape.sh`、`check-agent-ui-guards.py`、`check-protocol-fields.py` 可被注释/字符串或
  邻接 match 分支骗过的盲区，并为它们以及既有门禁补充 `--self-test` 自检，接入 `scripts/precommit.sh`；支持 `--self-test` 的
  脚本在真实仓库基线上同时验证“正样本通过、伪装样例拦截”。
- 全仓 shell 脚本通过 `shellcheck -S error`；修正失效的 `spec/` 代码引用锚点；移除未使用的 `clap` 依赖。
