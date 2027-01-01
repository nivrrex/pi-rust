# spec/00-index.md — 规格索引

本目录记录上游 pi 0.87.1 的行为规格与验证结果，条目见 a–i 各文件。

## 基线

| 项 | 值 |
|---|---|
| 仓库 | `https://github.com/earendil-works/pi.git`（monorepo，`packages/*`） |
| 参考快照 | `ref/pi-0.87.1/`（上游 tag `v0.87.1` 源码快照，只读） |
| tag | `v0.87.1` |
| HEAD | `f07218c4d4bbc12bef056a7058c3dd49dfe41abe`（短 `f07218c`） |
| HEAD 提交信息 | `Release v0.87.1` |

相关包版本均为 `0.87.1`：`coding-agent`、`ai`、`agent`、`tui`、`chord`、`protocol`。

npm 包 `@earendil-works/pi-coding-agent@0.87.1` 与 tag 源码一致：`version`/`bin`/`engines`
相同，`CHANGELOG.md`、`README.md` md5 相同，`docs/` 42 个文件内容一致；npm 包
`dist/**/*.js.map` 中的 216 个唯一 `src/**` 文件与 `ref/pi-0.87.1/packages/coding-agent/src/**`
逐文件 md5 相同（216/216 相同，0 不同，0 缺失）。因此 npm 包可作为 TS 侧行为的对照基准。
`src/test/**`、`src/bun/**` 与 `packages/{ai,agent,tui,chord,protocol}` 的源码不在该 216
个文件范围内（各独立包版本已核对为 `0.87.1`）。

## 规格来源映射

路径均相对 `ref/pi-0.87.1/packages/`。docs 列在 `coding-agent/docs/`，是散文说明，**以 src 为准**，docs 只作交叉验证。

| 文件 | 主题 | 主要来源（src） | 辅助来源（docs / 测试） |
|---|---|---|---|
| a | 消息与内容类型、StopReason、Usage | `ai/src/`（`api/`、`types*`、`compat*`）、`agent/src/types.ts`、`coding-agent/src/core/messages.ts` | `coding-agent/docs/message-types.md` |
| b | agent loop 与事件序（steering / follow-up / finishTurn / agent_before_settle） | `agent/src/agent-loop.ts`、`agent/src/agent.ts`、`coding-agent/src/core/agent-session.ts`、`coding-agent/src/core/event-bus.ts`、`coding-agent/src/modes/json-event.ts` | `coding-agent/docs/rpc.md`、`coding-agent/test/` |
| c | session 格式（header、全部 entry 类型、parentId、`context_edit`、版本与迁移） | `coding-agent/src/core/session-manager.ts`、`coding-agent/src/migrations.ts`、`coding-agent/src/core/session-cwd.ts` | `coding-agent/docs/session-format.md`、`docs/sessions.md` |
| d | compaction（阈值、cut point、split-turn、retain-none、per-model 覆盖） | `coding-agent/src/core/compaction/{compaction,branch-summarization,utils,index}.ts` | `coding-agent/docs/compaction.md` |
| e | 内置工具（read/write/edit/bash/ls/grep/find/powershell）的入参 schema、截断常量、错误文本 | `coding-agent/src/core/tools/{read,write,edit,bash,grep,find,ls,powershell,truncate,output-accumulator,path-utils}.ts`、`core/tools/index.ts`、`core/tools/renderers/` | `coding-agent/docs/`（工具说明段落） |
| f | settings / models / auth 的字段 | `coding-agent/src/core/{settings-manager,model-config,model-registry,models-store,auth-storage,runtime-credentials,resolve-config-value}.ts`、`coding-agent/src/config.ts`、`ai/src/{models,models-store,model-catalog,env-api-keys,auth/}.ts` | `docs/settings.md`、`docs/models.md`、`docs/configuration.md` |
| g | 系统提示模板（逐字抽取） | `coding-agent/src/core/system-prompt.ts`（及 `core/defaults.ts`、`core/agent-session*.ts` 中的拼装处） | `docs/how-pi-works.md` |
| h | rpc 协议 | `coding-agent/src/modes/rpc/{rpc-mode,rpc-types,rpc-client,jsonl}.ts` | `docs/rpc.md`、`docs/rpc-commands.md`、`docs/rpc-extension-ui.md` |
| i | CLI 参数 | `coding-agent/src/cli/args.ts`、`coding-agent/src/main.ts`、`coding-agent/src/cli/{initial-message,file-processor,setup,startup-ui,auth-check,session-picker}.ts` | `docs/cli.md`、`docs/usage.md` |

规格约定：每条带 `文件:行号`，行号以上述基线快照为准；系统提示（文件 g）逐字复制。
