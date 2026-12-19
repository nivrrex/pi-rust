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

## 已知限制

完整清单见仓库 `LIMITATIONS.md`。摘要：

- `/share` 与 `/bug` 未实现（依赖上游自有服务）；`/export` 支持 `.jsonl` 与单文件 HTML
- 扩展事件 2 个未派发（`resources_discover`、`cache_warming_decision`）；
  `pi.registerShortcut`/`registerProvider`/`sendMessage` 等成员未实现；
  扩展 `ctx.fork` 不派发 `session_before_fork`
- `/login` 只支持 api_key 型 provider，OAuth 型 provider 明确提示不支持
- `grep`/`find` 委托外部 `rg`/`fd`，不自动下载
- Windows 为实验性：输入法候选框、经典 conhost 粘贴等边界未覆盖；
  `bash` 工具与上游一致，要求系统里有 bash（如 Git Bash）
- 大会话 `-c` 首屏耗时受跨进程 Node/jiti 扩展宿主启动与全历史渲染影响，随硬件与扩展集
  变化，不构成固定性能承诺

## 许可

MIT（派生自 pi 0.87.1，MIT © 2025 Mario Zechner）。派生说明见 `NOTICE`。
