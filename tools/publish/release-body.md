pi **0.87.1** 的 Rust 重写：单二进制 coding agent（TUI / print / json / rpc），
与上游 pi v0.87.1 的会话文件、`settings.json`、`models.json`、`auth.json` **双向互通**。

## 下载

| 平台 | 文件 |
|---|---|
| Linux x86_64（glibc） | `pi-rs-linux-amd64` |
| Linux x86_64（musl，static-pie） | `pi-rs-linux-amd64-musl` |
| Linux aarch64（musl，static-pie） | `pi-rs-linux-arm64` |
| Windows x86_64（实验性） | `pi-rs-windows-amd64.exe` |

校验：`sha256sum -c SHA256SUMS`。musl 产物静态链接、无动态依赖，也不依赖 OpenSSL
（TLS 走 rustls，根证书内置）。安装即把二进制放进 `PATH`：

```sh
chmod +x pi-rs-linux-amd64-musl
mv pi-rs-linux-amd64-musl ~/.local/bin/pi-rs
pi-rs
```

## 主要功能

- 四种模式：TUI（默认）、`-p/--print`、`--mode json`、`--mode rpc`；`-c` 续写会话
- api：`openai-completions`、`openai-responses`、`anthropic-messages`
- TUI：差分渲染、编辑器（行编辑、补全、大段粘贴折叠）、`/model` `/settings` `/tree`
  `/resume` `/thinking` `/scoped-models` `/session` `/hotkeys` `/trust` `/reload`
  `/changelog` `/compact` `/copy` `/name` `/clone` `/fork` `/import` `/export` `/new`
- 思考档位 off…max（`shift+tab` 切换、`ctrl+s` 保存）；主题 dark/light 与自定义主题
- 会话条目完整：消息、`session_info`、`branch_summary`、`compaction`、`context_edit` 等，
  未知类型原样往返
- 扩展（需要本机有 `node`）：工具/命令/事件注册、`ctx.ui`、Markdown 变换器、`pi.events`；
  pi 模块 shim 已随程序内嵌，`.ts` 扩展需 jiti（`PI_JITI` 指向其包目录）
- `keybindings.json` 生效（含旧键名迁移与冲突检测）
- Windows 额外提供 `powershell` 工具（不在默认工具集，用 `--tools powershell` 启用）

## 兼容与回退

本版**不覆盖、不修改**已安装的上游 `pi`：两者可并存，读写同一份配置与会话目录，
格式一致。想切回上游时直接运行 `pi`；删除本版只需删掉二进制（不写系统目录、不装服务）。

## 本轮（基于 0.87.1 维护版）重点修复

- 扩展工具注册与调用：同名扩展按上游 `Map.set` 语义覆盖内置工具并保留在注册表中的原位置，`--tools` / `--exclude-tools` / `--no-builtin-tools` 正确作用于扩展工具；扩展工具的 `promptSnippet` 与 `promptGuidelines` 写入系统提示。
- RPC 启动时序：`session_start` 在首条用户命令前完成，同时 `session_start` 内的 `ctx.ui.select/input/confirm/editor` 对话框可正常与客户端往返，不再出现命令先于会话初始化或对话框死锁。
- Anthropic 流式终态对齐上游 `mapStopReason` 与 EOF 检查；Kitty CSI-u 下非 ASCII / Shift 可打印字符正确进入编辑器。
- 工具行在扩展 `session_start` 安装原型补丁后再请求折叠，避免首次渲染偶发退回原生块；TUI 主题切换后工具行/Markdown 样式缓存同步失效。
- CLI 启动与参数：`--thinking` 非法值按告警处理、`--mode` 缺值校验、`--name` 非空校验与设置生效。

## 已知限制

完整清单见仓库 `LIMITATIONS.md`。摘要：

- `/share` 与 `/bug` 未实现（依赖上游自有服务）；`/export` 支持 `.jsonl` 与单文件 HTML
- 扩展事件 1 个未派发（`cache_warming_decision`）；
  `pi.registerShortcut`/`registerProvider`/`sendMessage` 等成员未实现；
  扩展在 `ctx.fork` 内同步触发时不嵌套派发 `session_before_fork`（防同步宿主死锁；用户 `/fork` 与 RPC `fork` 正常派发）
- `/login` 支持 api_key 型 provider，OAuth 型 provider 明确提示不支持
- `grep`/`find` 委托外部 `rg`/`fd`，不自动下载
- Windows 为实验性：输入法候选框、经典 conhost 粘贴等边界未覆盖；
  `bash` 工具与上游一致，要求系统里有 bash（如 Git Bash）
- 大会话 `-c` 首屏耗时受跨进程 Node/jiti 扩展宿主启动与全历史渲染影响，随硬件与扩展集
  变化，不构成固定性能承诺

## 许可

MIT（派生自 pi 0.87.1，MIT © 2025 Mario Zechner）。派生说明见 `NOTICE`。
