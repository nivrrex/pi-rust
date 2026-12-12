# pi-rs

`pi-rs` 是 [pi](https://github.com/badlogic/pi-mono) **v0.87.1** 的 Rust 重写：
单二进制 coding agent，提供 TUI / print / json / rpc 四种模式，
与原版的 **session 文件、`settings.json`、`models.json`、`auth.json` 互通**
（可以拿原版的会话与配置直接继续用）。

主体不依赖 Node/Bun；仅**扩展**功能需要本机有 `node`（不装也能用其余全部功能）。
不需要 OpenSSL（TLS 走 rustls，根证书内置，不读系统 `/etc/ssl`）。

## 当前状态

| 平台 | 产物 | 状态 |
|---|---|---|
| Linux x86_64 | `pi-rs-linux-amd64`（glibc） | 已验证 |
| Linux x86_64 | `pi-rs-linux-amd64-musl`（static-pie） | 已验证 |
| Linux aarch64 | `pi-rs-linux-arm64`（static-pie） | 已验证 |
| Windows x86_64 | `pi-rs-windows-amd64.exe` | **实验性**，交叉编译 + 有限真机验证 |

Linux 侧的验证方式是与上游 `pi` 0.87.1 做**逐字节差分**：同一批场景分别喂给两侧
（provider 为本地 mock，全程不联网、不动真实凭据），比对原始输出流、
终端终态与请求内容。

当前全量实测（`scripts/regress-cli.sh` / `scripts/regress-tui.sh`）：

| 维度 | 场景数 | 结果 |
|---|---|---|
| CLI（print/json/rpc） | 92 可跑 | 92 same / 0 different / 0 runfail |
| TUI dark | 125 | 125 same / 0 different |
| TUI light | 27 | 27 same / 0 different |
| TUI truecolor | 7 | 7 same / 0 different |

（`regress-tui.sh` 默认每个场景跑 3 次；dark 另有 23 个无 golden 场景，计为 nogolden，
不计入上表。所有有 golden 的场景均 3/3 same。）

CLI 已全量 same；TUI 文本/帧回归也全部 same。逐条说明见 [`LIMITATIONS.md`](LIMITATIONS.md)。

未实现的部分、与上游的行为差异、Windows 侧的已知问题见 [`LIMITATIONS.md`](LIMITATIONS.md)。

## 安装

从 Releases 下载与平台对应的二进制，放到 `PATH` 里即可（musl 产物是静态链接，
可直接拷到任意 x86_64 Linux）：

```bash
chmod +x pi-rs-linux-amd64-musl
mv pi-rs-linux-amd64-musl ~/.local/bin/pi-rs
pi-rs                 # TUI
```

## 构建

工具链固定在 `rust-toolchain.toml`（stable）。

```bash
# glibc（开发用）
cargo build --release -p pi-cli          # 产物：target/release/pi-rs

# musl 静态（部署用）
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl -p pi-cli

# Windows 交叉编译
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu -p pi-cli
```

## 运行

```bash
pi-rs                 # TUI（默认）
pi-rs -p "问题"        # print 模式（一次性回答）
pi-rs --json          # json 事件流
pi-rs --rpc           # rpc 模式（stdin/stdout JSON）
pi-rs -c              # 续写最近的会话
```

会话相关的几个入口：

```bash
pi-rs -c                              # 续写当前目录最近的会话
pi-rs --session <path|id>             # 指定会话文件或部分 UUID
pi-rs --session-id <id>               # 精确 ID，不存在则新建
pi-rs --fork <path|id>                # 把该会话**全部分支**复制到当前目录再启动
pi-rs --export <session.jsonl> [out]  # 导出当前分支 JSONL 后退出
pi-rs --export <session.html> [out]  # 导出单文件 HTML 后退出
```

外观与信任：

```bash
pi-rs --use-theme light               # 本次运行用指定主题（不写 settings.json）
pi-rs --theme <目录>                  # 追加自定义主题目录（目录里放 <名字>.json）
pi-rs --approve / --no-approve        # 本次运行信任 / 不信任项目级资源（.pi/skills 等）
```

自定义主题是上游格式的 JSON，只写想改的颜色即可，缺的键回落到内置 `dark`：

```json
{"name": "solar", "colors": {"accent": "#ff8800", "text": "#eeeeee"}}
```

配置目录：`PI_CODING_AGENT_DIR`（缺省 `~/.pi/agent`）；
会话目录：`PI_CODING_AGENT_SESSION_DIR`（缺省 `<配置目录>/sessions`）。

## 主要功能

- 四种模式：TUI（默认）、`-p` print、`--json` 事件流、`--rpc`；
- **无可用模型也能进 TUI**：启动只打印 `Warning: No models available. Use /login …`，
  用 `/login` 配置（支持 api_key 型 provider），成功后**当次会话即可对话**；
- `/login`、`/logout`：写/删 `<配置目录>/auth.json`（原子写，Unix `0600`，保留未知键）；
- 主题 `dark`/`light`（`settings.json` 的 `theme`，`/settings` 里可切换并立即重绘）；
- 思考档位 off/minimal/low/medium/high/xhigh/max（`/thinking`、`ctrl+s` 保存）；
- 模型回落与 `enabledModels` 范围过滤（无效项启动时告警，不会卡住）；
- apiKey 支持字面量、`$VAR`/`${VAR}` 与 `!command`；
- 工具结果按 `tool_call_id` 绑定；`grep`/`find` 委托 `rg`/`fd`；
- 自动压缩、`/tree`、`/resume`、`/fork`、`/copy` 等会话命令。
- **扩展（需要本机有 `node`）**：支持项目级/全局目录、直接文件、`index.ts/js/mjs`
  入口与 `package.json` 的 `pi.extensions` 清单；`registerTool` 注册的工具会并入工具表
  （`--list-tools` 可见、模型可调用）。`.ts` 扩展需要 jiti（`PI_JITI` 指向其包目录）。
  找不到 node/jiti 时跳过扩展并提示，其余功能不受影响。用法、发现规则、已支持/未支持清单见
  **`docs/extensions.md`**，已知差异见 `LIMITATIONS.md` 的"1.4 扩展 API 未实现项"。

## 测试

```bash
# 部分 provider 回归用本地 mock 二进制，先编出来
cargo build -p mock-provider
cargo nextest run --workspace
cargo test --doc --workspace
```

> 不先构建 `mock-provider` 时，`crates/pi-ai/tests/golden_provider.rs` 这类
> "经本地 mock 回放"的用例会以"先构建 mock-provider"失败（缺二进制，不是断言失败）。

### 差分测试（需要同时装有上游 pi 0.87.1）

`tools/difftest/` 下的运行器把同一个场景分别喂给 `pi-rs` 与上游 `pi`，
逐帧/逐字节比较：

```bash
export TS_PI_ENTRY=/path/to/pi-coding-agent/dist/bundle/cli.js
unshare -n sh -c 'ip link set lo up; env PATH="$PATH" DIFTEST_IMPL=pi-rs \
  node tools/difftest/run-tui.mjs --scenario scenarios-tui/T01.json --out /tmp/out'
```

- `scenarios/`：print/json/rpc 场景；`scenarios-tui/`、`scenarios-tui-light/`：TUI 场景；
- `golden/`、`golden-tui*/`：上游录制结果（本仓库自行录制，不含上游源码）；
  `golden-tui/*/meta.json` 里的本机路径已替换为占位符；
- `tools/mock-provider/`：本地假 provider（可脚本化 SSE、闸门、断连、错误码），
  所有差分场景都在 `unshare -n` 网络命名空间里跑，不会触碰真实 provider。

## Windows 使用说明

- `bash` 工具要求 PATH 里有 `bash`（Git Bash / MSYS2 / Cygwin，与上游一致）；
- 另有 `powershell` 工具，**不在默认工具集**里，需要时 `pi-rs --tools powershell -p "Get-ChildItem"`；
- 输入法候选框跟随终端光标位置。默认与上游一致**隐藏**硬件光标；部分终端在光标隐藏时
  不更新坐标，候选框可能不跟随编辑位置。可设 `settings.json` 的
  `"showHardwareCursor": true`（或环境变量 `PI_HARDWARE_CURSOR=1`）显示硬件光标；
- 经典 conhost（`cmd.exe` 窗口）的粘贴会被拆成一串按键，按到达速率合并；
  Windows Terminal / WezTerm 走正常粘贴路径。细节见 `LIMITATIONS.md`。

## 在远端主机安装

`tools/deploy/install-remote.sh` 把发布产物装到目标机（表驱动，新增机器只加一行）：

```sh
bash tools/deploy/install-remote.sh --list      # 看目标表
bash tools/deploy/install-remote.sh             # 装全部
bash tools/deploy/install-remote.sh home-pi     # 只装一台
bash tools/deploy/install-remote.sh --tag v0.87.1 --force home-pi
bash tools/deploy/install-remote.sh --via scp home-pi   # 远端无外网时从本机传
```

行为：远端 `uname -m` 与目标表核对架构；用发布页的 `SHA256SUMS` 校验；先落
`<dest>.new` 再 `mv` 原子替换；已装二进制的 sha256 与清单一致则跳过（`--force` 强制）。
`known_hosts` 按端口隔离（同一 IP 后是多台机器，共用会报 Host key verification failed）。

## 与上游的关系

> **改行为前先读上游源码**：任何行为改动都要先到 `ref/pi-0.87.1/` 找到该行为的
> 实际生效路径（注意排除无调用方的死代码），照抄可观察行为再动手。
> 完整要求见 [`AGENTS.md`](AGENTS.md) 第 0 节——那一节里列的四个缺陷都是跳过这一步造成的。

- 基线：pi **0.87.1**（`v0.87.1` / `f07218c`），行为以该版本源码为准；
- 本仓库**不分发**上游源码，也不分发上游的二进制/npm 包；
- 许可：MIT（见 [`LICENSE`](LICENSE)）。上游 pi 同为 MIT（Copyright (c) 2025 Mario Zechner），
  派生说明见 [`NOTICE`](NOTICE)。
