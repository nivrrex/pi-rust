# 上游 pi 0.87.1 已知/实证问题与负向验证记录

> 基准源码：`ref/pi-0.87.1/`（上游 commit `f07218c`），复核环境为 Node `v24.22.2`（tsx loader 直接加载 TypeScript 源）。
> 本文用于区分两类问题：**上游 0.87.1 自身的缺陷（pi-rs 有意修复的偏离）** 与 **审计中提出但未能复现的候选假设**，
> 防止后续维护者把上游缺陷误当成“必须退回一致”的理由，或把未验证的假说写进行为规格。
>
> 证据约定：标为“已证实”的条目均给出上游 `文件:行号`、复现命令与真实输出，以及 pi-rs 侧的防护实现与测试；
> “未复现”的条目如实列出实际探测结果与结论边界。

## 一、已活体验证的上游 0.87.1 缺陷（pi-rs 已修复并作为有意偏离）

### U-01 `!!` / `excludeFromContext` 的输出仍被压缩前 token 估算计入

- **影响**：交互界面执行 `!!` 命令的语义是“该命令输出不进入模型上下文”。但上游压缩前 token 估算和切点判断
  完全忽略 `excludeFromContext`（消息 JSON 字段名；pi-rs 内部映射为 `excluded_from_context` / `exclude_from_context`）。
  长 `!!` 输出（例如几 MB 构建日志）会让自动压缩阈值把并未发送给模型的文本算作输入占用，提前触发阈值压缩或
  让阈值估算值与真实 provider 请求偏差越来越大。
- **上游代码证据**：
  - `packages/coding-agent/src/core/compaction/compaction.ts:359-361`：
    ```ts
    case "bashExecution":
        chars = message.command.length + message.output.length;
        return Math.ceil(chars / 4);
    ```
    该分支未读取 `excludeFromContext`。
  - 同文件 `:388-401`（`isCutPointMessage` / `isTurnStartMessage` 对应 `bashExecution` 分支）同样不区分该标志。
- **活体复现输出**（使用下文“复核命令”运行 `tokens` 模式；输入 `command: "!!big"`，`output` 为 40,000 个 `'x'`）：
  ```json
  {"excluded":10002,"included":10002,"outputChars":40000}
  ```
  `excludeFromContext: true` 与 `false` 得到完全相同的 `10002` tokens（`ceil(40006 / 4)`）。
- **pi-rs 侧（有意偏离）**：
  - `crates/pi-core/src/agent/compaction.rs` 对 `BashExecution` 且 `exclude_from_context.unwrap_or(false)` 为真时
    估算返回 `0`；上下文投影（消息转换）本身也按 `!!` 不送模型的语义处理；
  - 回归测试：`crates/pi-core/tests/t3_45_compaction_oracle.rs` 中的
    `excluded_bash_output_does_not_estimate_context_tokens`（实测 PASS）。

### U-02 短粘贴标记 `[paste #N]` 删除重编号后写入字面量 `"undefined"`

- **影响**：粘贴大段文本会生成形如 `[paste #1 +123 lines]` 或 `[paste #1 123 chars]` 的占位标记；若文本里
  同时存在不带行数/字符后缀的短形式 `[paste #N]`（正则允许后缀组为空），删除序号较小的标记并触发后续标记重编号时，
  可选捕获组 `suffixGroup` 为 JS `undefined`，模板字符串直接拼出 `"[paste #2undefined]"` 一类损坏文本。
- **上游代码证据**：`packages/tui/src/components/editor.ts:31` 与 `:1410-1415`：
  ```ts
  // 第 31 行：第二个捕获组 (suffixGroup) 整体可选
  const PASTE_MARKER_REGEX = /\[paste #(\d+)( (\+\d+ lines|\d+ chars))?\]/g;
  // 第 1411-1415 行：suffixGroup 缺省时直接拼进模板
  line.replace(PASTE_MARKER_REGEX, (fullMatch, idGroup, suffixGroup) => {
      const x = Number(idGroup);
      if (x <= targetId) return fullMatch;
      return `[paste #${x - 1}${suffixGroup}]`;
  })
  ```
  此处缺少 `suffixGroup ?? ""` 兜底。
- **活体复现输出**（`Editor` 初始文本为 `[paste #1] [paste #2]`，光标置于 `[paste #1]` 末尾，调用 `handleBackspace()`）：
  ```json
  {"lines":[" [paste #1undefined]"],"remainingIds":[1]}
  ```
  实际产出了含 `undefined` 的标记，且 `remainingIds` 因重排映射只剩 `[1]`。
- **pi-rs 侧**：pi-rs 编辑器对粘贴占位删除与重编号做了对应防护，不产生 `"undefined"` 拼接；单测
  `crates/pi-tui/src/lib.rs` 中的 `short_paste_markers_renumber_without_size_suffix` 实测 PASS。

### U-03 Kitty / modifyOtherKeys 带修饰功能键（F1–F12）解析漏项返回 `null`

- **影响**：启用终端键盘协议/Kitty 或部分终端发送带修饰的功能键序列时，`parseKey` 返回 `null`（`undefined`），
  使依赖 `parseKey` 的功能键快捷键（如 `shift+f4`、`ctrl+f5`、`alt+f12`、`ctrl+f1`）在上游 0.87.1 的
  `parseKey` 入口无法识别。源码注释声称支持 `\x1b[<num>;<mod>~`，实际映射表漏了 F 键码。
- **上游代码证据**：`packages/tui/src/keys.ts:619-650`：
  - `const funcMatch = data.match(/^\x1b\[(\d+)(?:;(\d+))?(?::(\d+))?~$/)` 能匹配 `\x1b[15;2~`；
  - 但 `const funcCodes: Record<number, number> = { 2, 3, 5, 6, 7, 8 }`（`keys.ts:625-632`）只列了
    insert/delete/pageUp/pageDown/home/end 的编号，没有 F1–F12 对应的 `11..24`；
  - 取不到 `codepoint` 后落到 `keys.ts:650 return null`；
  - 标准功能键形式 `ESC [ P/Q/S`（F1/F2/F4，可带 `1;<mod>`）在 `parseKittySequence` 中同样没有匹配分支；
  - 不带修饰的 legacy `ESC[15~` 能走 legacy 序列映射返回 `"f5"`，加上修饰参数后反而解析失败。
- **活体复现输出**（`K.parseKey(seq)`，运行前无需切换 kitty 标志位，开启后结果相同）：
  ```json
  [
    {"seq":"\u001b[15;2~","parseKey":null},
    {"seq":"\u001b[15;5~","parseKey":null},
    {"seq":"\u001b[24;3~","parseKey":null},
    {"seq":"\u001b[1;5P","parseKey":null},
    {"seq":"\u001b[1;2S","parseKey":null},
    {"seq":"\u001b[15~","parseKey":"f5"}
  ]
  ```
- **pi-rs 侧（有意补全）**：
  - `crates/pi-tui/src/input.rs` 的 `parse_functional_with_modifier` 映射 `11..24`（F1–F12 跳过非 F 码 16/22），
    `parse_f_key_symbol` 覆盖 `ESC[P`/`ESC[Q`/`ESC[S` 及 `ESC[1;<mod>P/Q/S`（F3 的 `ESC[1;<mod>R` 与光标位置报告冲突，仅取 `ESC[13~`）；
  - 单测 `kitty_function_keys_and_release_repeat`（`crates/pi-tui/src/input.rs`）覆盖 `ctrl+f1`、`shift+f4`、`ctrl+f5`、`alt+f12`、`shift+f10`。

### U-04 TUI 启动首帧渲染存在时序竞态（dark 与 light 首屏不一致）

- **影响**：上游 `interactive-mode` 的启动首帧依赖内部渲染定时器与启动资源填充顺序；观测到的首个同步帧
  （DEC 2026 synchronized output 帧）在 dark 与 light 主题下内容不一致：dark 首帧只有编辑器边框与页脚，
  light 首帧已包含完整的欢迎提示和 `[Context]` / `[Extensions]` 资源列表。依赖首帧截图或“等画面静止”的
  脚本在两种主题下会采到不同阶段的画面。
- **上游证据**：`packages/coding-agent/src/modes/interactive/interactive-mode.ts` 启动装配与 `packages/tui/src/tui.ts`
  的渲染节流/定时器交互；`pitfalls` 见仓库 `golden/` 与 `golden-*/` 中 `T80-model-scope-invalid/run-1/` 录制。
- **官方 golden 实物核对**：直接统计首个 `\x1b[?2026h … \x1b[?2026l` 同步帧内的非空、非纯边框文本行：
  - 仓库 `golden-tui` 语料中 dark 主题 `T80-model-scope-invalid`（`golden-tui/T80-model-scope-invalid/run-1/raw.bin`）：
    非空非纯边框行 **2 行**，仅 cwd 与页脚（`0.0%/128k (auto) … mock-model`）；
  - 同场景 light 主题（`golden-tui-light/T80-model-scope-invalid/run-1/raw.bin`）：非空非纯边框行 **8 行**，
    含 `pi v0.87.1`、快捷键提示、启动说明及 `[Context]` / `AGENTS.md`。
- **pi-rs 侧（已登记偏离，见 `LIMITATIONS.md`）**：启动首帧直接绘制完整静态会话区，不额外输出“只有编辑器+页脚”的
  中间竞态帧（`F497`）。

## 二、审计中提出但未复现 / 环境相关的候选项（**不计入已证实缺陷**）

以下候选假设本轮均做了主动探测，结果**没有复现原假说**；保留记录是为了防止后续维护者误把它们当成已知 bug 修改：

| 编号 | 原候选假设 | 实际探测输入与结果 | 复核结论 |
|---|---|---|---|
| N-01 | 深层嵌套 blockquote 导致 `Markdown` 渲染耗时指数增长 | `markdown.ts` 用 `render(60)` 测 `"> ".repeat(8..18) + "hello"` 单段与 4 段多段嵌套：行数恒为 1 或 7，单段耗时 0.4–3.4 ms（首轮冷启动 13 ms），多段耗时 0.9–4.3 ms | **未复现指数增长**；深层单段输出行数为 1 是折行宽度结果，非性能异常 |
| N-02 | `session-manager.ts:510` 的 `contextEntries.push(...path.slice(compactionIdx + 1))` 在大分支下必然 `Maximum call stack size exceeded` | Node v24.22.2（默认栈）下构造 200,000 与 1,500,000 个连续 message entry 调用 `buildContextEntries`：分别返回长度 `200001` 与 `1500001`，`ok: true` | **本机当前 V8 栈参数下未复现**。`.push(...slice)` 展开百万级参数仍属高参数规模下的脆弱写法，列为“环境敏感写法”而非已发生故障 |
| N-03 | `buildContextEntries` 返回长度比预期多 1，是保留了重复的 compaction 项 | 探针构造 `1 个 session 根条目 + 1000 个 message`，返回 `length = 1001` | **原推断口径有误，撤回**：`buildContextEntries` 结果含 session 根条目，`1 + 1000 = 1001` 与源码一致 |
| N-04 | `ESC[15;2~` 解析失败只是未开启 kitty 协议标志（`_kittyProtocolActive = false`） | 显式 `setKittyProtocolActive(true)` 后重测，同样 5 个带修饰序列仍全部返回 `null` | 真正根因是 U-03 中 `funcCodes` 表缺项；pi-rs `input.rs` 中对应解析同样不依赖 kitty 开关 |

## 三、复核命令（可复跑）

仓库内已提供探针脚本：`tools/audit-probes/upstream-0.87.1-check.mjs`。

由于 `ref/pi-0.87.1/packages` 快照本身不包含 `node_modules`（`marked`、`cross-spawn` 等第三方包），运行时需用一个
**含依赖安装（`npm install`）的上游 0.87.1 检出目录**做模块解析入口。以下命令中的 `$REPO_ROOT` 为本仓库根目录、
`$TS_CHECKOUT` 为该上游检出目录（已验证其中 `packages/` 与本仓 `ref/pi-0.87.1/packages` 对应文件 sha256 一致）：

```bash
# 变量示例（按各自环境设置；不要写死他人机器路径）：
export REPO_ROOT=/path/to/pi-rust
export TS_CHECKOUT=/path/to/pi-0.87.1-with-node-modules

ln -sfn "$REPO_ROOT/ref/pi-0.87.1/packages" "$TS_CHECKOUT/ref-pkgs"
cd "$TS_CHECKOUT"
export PI_REF_PACKAGES="$TS_CHECKOUT/ref-pkgs"
for mode in tokens paste keys context blocks; do
  echo "=== $mode"
  node --preserve-symlinks --import ./node_modules/tsx/dist/loader.mjs \
    "$REPO_ROOT/tools/audit-probes/upstream-0.87.1-check.mjs" "$mode"
done
```

注意：**必须保留 `--preserve-symlinks`**，这样 Node 在解析软链内部文件的裸包导入时，会沿链接所在目录
（`$TS_CHECKOUT/ref-pkgs`）找到 `$TS_CHECKOUT/node_modules`；若去掉该参数，Node 会按真实路径回到不含
`node_modules` 的目录并报 `ERR_MODULE_NOT_FOUND`。

pi-rs 侧对应用例（实测全部 PASS）：

```bash
cargo nextest run -p pi-core --test t3_45_compaction_oracle excluded_bash_output_does_not_estimate_context_tokens
cargo nextest run -p pi-tui --lib short_paste_markers_renumber_without_size_suffix
cargo nextest run -p pi-tui --lib kitty_function_keys_and_release_repeat
cargo nextest run -p pi-tui --test t_render_cache_keys
cargo nextest run -p pi-cli --test t_f502_tools_and_prompt_merge
```
