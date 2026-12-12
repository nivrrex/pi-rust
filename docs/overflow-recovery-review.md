# 上下文溢出恢复：现状、证据与待裁决点（供外部复核）

> 目的：请外部 AI 独立判断「压缩请求不截断」与「阈值死区」两个问题是否需要修改
> AOT 宿主（当前以单文件可执行形态分发的 `pi`）。本文只给事实、证据与取舍，不给结论。
>
> 素材来源：本机实测 + 上游 0.87.1 源码快照（`ref/pi-0.87.1/`，commit `f07218c`）
> + pi-rs 侧同问题的修复记录（F272 / F311）。凡未实测的都标注「未验证」。
>
> **修订（第二轮）**：外部复核指出两处关键事实，已并入并据此改写第 3 节——
> ①`maximum safe input … 2000` 的文案**不在 Pi 源码里**（全仓 grep 仅命中会话日志），
> 它是网关侧的 preflight，Pi 感知不到这条规则；
> ②本机 `models.json` 把 deepseek 系声明成 `contextWindow=1,000,000`，与网关的 196,608 不一致，
> 使**阈值压缩**几乎不可能触发（详见 3.2）。
>
> **适用范围（用户确认）**：`196,608` 的 preflight 只存在于这台机器所用的 **OA 网关环境**；
> 其它常规环境没有这条限制，声明 `contextWindow=1,000,000` 是正常的。
> ⇒ 本文第 3 节的配置处置是**该 OA 环境的对策**，不是对 `models.json` 通用写法的批评。

## 1. 现象（用户实际看到）

同一会话连续输出多次相同错误，估算值逐次递增：

```
Error: 400 preflight rejected: prompt is too long — estimated 161846 prompt tokens
exceeds the model's maximum safe input of 161840 tokens (context 196608, max_tokens 32768)
Error: ... 161864 ...
Error: ... 161881 ... (共约 40 条，步长 17~18 token)
```

伴随一条 `pi-rs: 扩展事件 turn_start 分发失败：protocol error: timeout waiting for host actor (2s)`。

## 2. 已核实的事实

### 2.1 阈值算术

- provider 侧给的 `maximum safe input` = `161840`。
- 模型声明 `context = 196608`、`max_tokens = 32768`，且 `196608 − 32768 − 2000 = 161840`。
  ⇒ **preflight 上限 = 上下文 − max_tokens − 2000（安全余量 2000）**（算术推导，高置信）。
- 报错里的估算值只超上限 **6 个 token**（161846）。

### 2.2 估算值为何逐次递增

- 每次失败的错误文本会被写入会话（assistant 的 `errorMessage`），下一次请求把它一起带上。
- 实测步长 17~18 token，与「一条错误文本的长度」吻合（推断，中高置信；未逐条统计字符）。

### 2.3 上游（0.87.1）的相关逻辑，逐条已读源码

| 行为 | 位置 | 内容 |
|---|---|---|
| 溢出恢复只做一次 | `agent-session.ts:2665-2700` | `willRetry = stopReason !== "stop"`；`if (this._overflowRecoveryAttempted)` ⇒ 只发失败 `compaction_end` + `session_compact_failed`，文案 `Context overflow recovery failed after one compact-and-retry attempt. Try reducing context or switching to a larger-context model.` |
| 复位时机 | `:898`、`:949` | 用户消息 `message_start` 时复位；assistant 非 error/length 结束时复位 |
| 压缩前先判可压 | `:2761-2769`（自动压缩 `_runAutoCompaction`）；`:2429` 是**手动** `/compact` 的同名调用点 | `prepareCompaction(pathEntries, settings)` 返回 `undefined` ⇒ **连 `compaction_start` 都不发**；拿到方案才发 start |
| 失败文案 | `:2872-2879` | `Context overflow recovery failed: <msg>` / `Auto-compaction failed: <msg>`；`aborted` 时 `errorMessage` 为 undefined |
| 摘要重试判据 | `retry.ts:176-242` | `retryAssistantCall` 只在 `isRetryableAssistantError` 为真时重试；该判据只认瞬时错误（`overloaded`、`rate.?limit`、`429`、`5xx`、`server.?error` 等），**溢出文案不在其中** ⇒ 溢出摘要**不重试** |
| 摘要请求内容 | `compaction.ts:735-771` | `serializeConversation(llmMessages)` 后包成 `<conversation>…</conversation>` —— **不截断**，且 `createSummarizationOptions` 只限制输出长度、不限制输入长度 |

**关键点**：上游 0.87.1 自身也**不截断摘要输入**。因此「上下文已经超过 provider preflight 上限」
这一状态下，上游的压缩请求同样会被同一条 400 拒绝——它靠的是「只试一次 + 明确文案」止住，
而不是靠压缩成功。

### 2.3b 压缩触发线的实现（两处都读过）

- 上游 `shouldCompact`：`contextTokens > contextWindow - settings.reserveTokens`
  （`compaction.ts:289-292`）。
- pi-rs `should_compact`：`context_tokens > context_window.saturating_sub(settings.reserve_tokens)`
  （`compaction.rs:187-196`）——与上游同口径。
- 默认 `reserveTokens = 16384`、`keepRecentTokens = 20000`（上游 `compaction.ts:148-152`）；
  取值顺序见 `settings-manager.ts:859-889`（模型级 override → 设置 → 默认）。

### 2.4 实测：pi-rs（对照实现，已修）与 AOT 宿主的差异

pi-rs 侧用 mock 注入同一条 400 复现（`scenarios/S_prompt_too_long.json`，会话 400 条 × 3KB）：

| 版本 | 请求序列 | 事件 | 用户可见结果 |
|---|---|---|---|
| 修复前 | 主请求 1 + **摘要 3 次**（同一 payload） | `compaction_start` 2 / `compaction_end` 1（悬挂） | 每轮 4 条相同 400，无指引 |
| 修复后 | 主请求 1 + 摘要 1 | start 2 / end 2，`errorMessage` 带前缀 | 每轮 2 条，并给出「减少上下文或换更大窗口模型」 |

修复内容（F311，提交 `21dabd39a`、`d6ac83d6c`）：
1. 摘要请求只重试瞬时错误（对齐 `isRetryableAssistantError` 口径）；
2. 同一回合只做一次溢出恢复（对齐 `_overflowRecoveryAttempted`），第二次直接给上游那句文案；
3. 压缩事件成对（`prepareCompaction` 有方案才发 start；失败发 end 并带前缀文案）。

### 2.5 尚未在本机确认的两件事

1. **AOT 宿主是否也复现「摘要重试 3 次 + 无指引」**：本次只验证了 pi-rs。AOT 的
   `retryAssistantCall` 按源码应只重试瞬时错误（2.3 表最后一行），所以**理论上不会**重试溢出的摘要；
   未对其进行实测（需要把 AOT 指向一个恒返回该 400 的本地 mock，成本约 10 分钟）。
2. **那 40 条错误究竟来自单个回合还是多次重试回合**：pi-rs 修复前的形状是「每轮 4 条」，
   40 条约等于 10 轮；AOT 的形状未测。若 AOT 每轮 1 条，则 40 条更可能来自
   `pi-handoff-gate` 的自动续跑或用户手动重试。

## 3. 两个问题的准确定义

### 问题 A：压缩请求不截断

- 事实：`compaction.ts:748-751` 把**整段对话**序列化进摘要提示，没有输入长度上限。
- 后果：当历史本身已超 provider 的 preflight 上限时，压缩**必然失败**
  ⇒ 唯一的恢复路径（压缩）在最需要它的时候不可用。
- 与上游一致性：上游同样如此 ⇒ 修它属于**对上游的改进**，不是 parity 缺陷。
- 位置关系：配置正确时压缩发生在超限**之前**，问题 A 不会触发 ⇒ 它是「元数据错位之后的
  次生问题」，应优先修配置（见 3.2）。
- 需要裁决：是否值得为「超出 preflight 上限」这一状态做特殊处理？三个候选：
  - A1 不截断，只做「一次尝试 + 明确失败文案」（= 上游现状，成本 0）；
  - A2 摘要输入按 `keepRecentTokens` 之类的预算截断（保住尾部窗口），代价是摘要有损、与上游摘要内容不再可比；
  - A3 分层：先尝试全量；失败且判为溢出时，用截断后的输入再试一次（折中，但会让「摘要来自哪一段」不确定）。

### 问题 B：阈值死区（真问题；根因是元数据不一致，可用配置消除）

> **前提**：以下元数据漂移只在 OA 网关环境下构成问题（该网关按 196,608 拦请求）。
> 常规环境 `contextWindow=1,000,000` 与实际能力一致，本文的「死区」在那边不成立。

**先看本机真实配置**（`~/.pi/agent/models.json`，本轮实测）：

| provider/model | 声明 `contextWindow` | 声明 `maxTokens` | 网关实际上限 |
|---|---:|---:|---:|
| `command-code/deepseek/deepseek-v4.1-flash` | 1,000,000 | 32,768 | 161,840 |
| `openkodo/deepseek-v4.1-flash-1017` | 1,000,000 | 65,536 | 161,840 |
| `open-design/deepseek-v4.1-flash` | 1,048,000 | 128,000 | 161,840 |

**阈值口径**（两处实现同口径，已读源码）：

- `should_compact`：`context_tokens > context_window − reserveTokens`
  （上游 `compaction.ts:289-292`；pi-rs `compaction.rs:187-196`）。
- `reserveTokens` 取值顺序（`settings-manager.ts:859-889`）：模型级
  `compaction.modelOverrides["<provider>/<id>"].reserveTokens` → `compaction.reserveTokens`
  → 默认 **16384**（`settings-manager.ts:18-21` 与 `compaction.ts:148-152` 都是这个值）。

**按声明值代入（这才是本机实际情况）**：

- 触发线 = `1,000,000 − 16,384 = 983,616`；网关上限 161,840
  ⇒ **阈值压缩在 98 万 token 才会被考虑，而请求从 16.2 万起就被拒**。
  也就是说：阈值路径（上游 Case 3）在这个会话里**几乎永远走不到**。
- 这不是「18k 边缘死区」，而是「约 82 万 token 的错位」——文档第一版按
  「Pi 声明 196608」估算成 18.4k，那个数字只有在元数据被改正之后才成立。

**但这不等于「压缩从不发生」**（此处修正第一版的表述）：溢出路径（上游 Case 1，
`stopReason === "error"` 且文案命中溢出正则）不依赖阈值，仍会触发压缩；本会话 12-09
确有 compaction 条目落盘可证。问题在于：一旦历史本身已超网关上限，**压缩请求自己也超限**
（问题 A：摘要输入不截断），所以「触发过、但必然失败」，于是每轮 400 → 压缩失败 → 再 400。

**组合根因**（三条同时成立才复现用户看到的那一屏）：

1. 元数据声明 `contextWindow=1,000,000` 而网关只给 196,608 ⇒ 阈值压缩形同不存在；
2. 网关 preflight 上限比模型声明更严（`− max_tokens − 2000`），Pi 无法感知；
3. 摘要请求把整段对话原样再发（问题 A，上游同款）⇒ 超限后压缩必然失败。

### 问题 B 的处置：配置即可，零代码

```jsonc
// ~/.pi/agent/models.json —— 把声明改成网关的真实能力
{
  "providers": {
    "command-code": {
      "models": [
        { "id": "deepseek/deepseek-v4.1-flash", "contextWindow": 196608, "maxTokens": 32768 }
      ]
    }
  }
}
```

```jsonc
// ~/.pi/agent/settings.json —— 让阈值压在网关上限之下
{
  "compaction": {
    "modelOverrides": {
      "command-code/deepseek/deepseek-v4.1-flash": { "reserveTokens": 40000 }
    }
  }
}
```

验算：触发线 = `196608 − 40000 = 156608`，网关上限 161,840
⇒ 压缩在 **156.6k 触发**，早于被拒约 5.2k（约 3.2% 余量，用于吸收两边估算口径差异）。
通式：`reserveTokens ≥ maxTokens + 2000 + 余量`；本例 `40000 ≥ 32768 + 2000 + 5000`。

> 注：`models.json` 的 provider 键名与模型 id 需按本机实际写（本机是
> `command-code` + `deepseek/deepseek-v4.1-flash`）。改这两处**不涉及** AOT 产物。

### 需要裁决（更新后）

- B1 配置处置（推荐，零代码）：如上两段；代价是压缩更频繁、摘要更频繁；
- B2 改 `shouldCompact` 默认口径为 `min(context − reserve, context − max_tokens − 余量)`：
  只有「配置方案被证明不够用」时才值得动核心路径（要重建 AOT、回归 TUI/rpc/print 三模式）；
- B3 维持现状：只在失败文案里提示手动 `/compact`。

## 4. 对 AOT 的修改面（若判定需要改）

- 位置：`agent-session.ts` 的 `_runAutoCompaction`（重试判据/一次尝试/文案）、
  `shouldCompact` 的阈值口径（`compaction.ts`）、可选 `compaction.ts:748` 的输入截断。
- 影响面：这三处都在宿主核心路径，会同时影响 TUI / rpc / print 三种模式与所有 provider；
  需要回归「正常压缩成功」「阈值压缩」「溢出恢复」三类场景。
- AOT 是 Bun 编译产物：改动需回到上游 TS 源码重建，不能在二进制上打补丁（未验证是否有
  sourcemap 级 patch 手段）。

## 5. 复核希望得到的结论

1. 问题 A（摘要输入不截断）：维持上游行为（A1）是否可接受？若判定必须修，A2/A3 选哪个？
2. 问题 B（阈值与网关上限错位）：认可以下判断吗——**在 OA 网关环境下**，根因是
   `models.json` 声明值（1,000,000）与该网关实际能力（196,608）不一致，属**该环境**的
   配置问题；用 `contextWindow` + `modelOverrides.reserveTokens` 即可消除，
   不需要改 `shouldCompact`，也不需要改 AOT？（常规环境无此限制，不需任何处置。）
3. 若认为仍需改代码：`shouldCompact` 取 `min(context − reserve, context − max_tokens − 余量)`
   是否能覆盖「网关上限比模型声明更严」这类外部约束？有没有更小的改法？

## 6. 复现材料（本机可重复）

- 场景：`scenarios/S_prompt_too_long.json`（mock 对该请求恒返回上述 400，可自定义 `body`）。
- 固定条件：会话 400 条 × 3KB；模型 `contextWindow 196608`、`maxTokens 32768`；
  运行 `--mode json --session <big.jsonl> "hi"`，观察 `compaction_start/end` 与请求次数。
- 判据：请求次数、start/end 是否成对、`errorMessage` 前缀；均在 `--mode json` 的事件流里可见。

## 7. 明确未做的事

- 未修改 AOT 宿主；未对 AOT 做同样的 mock 实测（见 2.5）。
- 未验证「截断摘要输入」在上游语义下是否可接受（摘要内容会与 ref 不再逐字可比）。
- 未评估 B1 提前压缩对 token 成本/延迟的实际影响（需要真实会话采样）。
