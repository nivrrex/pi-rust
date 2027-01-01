//! P5-3c：自动压缩的**流程层**（ref `agent-session.ts:2699-2734` 的判定 + `:2743-2790` 的执行）。
//!
//! 与 ref 的分工一致：纯逻辑（阈值、准备、摘要编排、条目字段）在 `pi-core` 的 `compaction` 里；
//! 这里只做"取会话事实 → 调 pi-core → 落条目 → 重建上下文"的接线。
//!
//! 流程（对应 ref）：`buildSessionProjection` → `_checkCompaction`（`shouldCompact`）→
//! `prepareCompaction` → `compact`（真实 provider 摘要调用）→ `appendCompaction` → 用压缩后的
//! 投影重建上下文。

use crate::session_writer::SessionWriter;
use pi_ai::message::Message;
use pi_ai::types::StopReason;
use pi_core::agent::compaction::{
    compact_with_provider, compact_with_provider_cancellable, prepare_compaction,
    threshold_outcome, CompactionSettings, ThresholdOutcome,
};
use pi_core::agent::projection::{build_session_projection, LeafSelector};
use pi_core::session::SessionEntry;
use pi_core::timefmt;

/// 一次自动压缩检查的输入（会话事实 + 模型参数，全部只读）。
pub struct CompactionInputs<'a> {
    /// 会话文件里的全部条目（压缩判定与准备都要看它们）。
    pub entries: &'a [SessionEntry],
    /// `settings.json` 的 `compaction` 段（已与默认值合并）。
    pub settings: CompactionSettings,
    /// 模型的上下文窗口（来自 models.json）。
    pub context_window: u64,
    /// 摘要请求用的模型名。
    pub model: &'a str,
    /// 模型的 `maxTokens`（摘要预算的上限）。
    pub model_max_tokens: u64,
    /// 模型所属 provider（算 `x-opencode-session` 等请求头用）。
    pub model_provider: &'a str,
    /// 模型是否支持推理（决定摘要请求是否带思考等级）。
    pub model_reasoning: bool,
    /// 当前思考等级（`off` 时摘要请求不带 reasoning）。
    pub thinking_level: Option<&'a str>,
    /// 自定义摘要指令（目前没有来源，恒 `None`；ref 由扩展传入）。
    pub custom_instructions: Option<&'a str>,
}

/// 取会话文件里**最后一条 system 消息**的原始 JSON 对象文本（保序）。
///
/// 为什么不用投影里的 `Message::System` 再序列化：`serde_json::Map` 是 `BTreeMap`，会把
/// `toolsAdded[].parameters` 的键序排序掉，而 TS 的键序参与 A 层判等；会话文件的**原始行**
/// 里就是 TS 写的原文（`session_io::extract_raw_message_object`）。
fn raw_system_message_from_session(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines().rev() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<SessionEntry>(line) else {
            continue;
        };
        if let SessionEntry::Message {
            message: Message::System { .. },
            ..
        } = &entry
        {
            return pi_core::session_io::extract_raw_message_object(line).map(str::to_string);
        }
    }
    None
}

/// 自动压缩需要的模型/设置参数（`PrintRun` 持有一份）。
#[derive(Debug, Clone)]
pub struct CompactionConfig {
    pub settings: CompactionSettings,
    pub context_window: u64,
    /// 摘要请求用的模型名。
    pub model: String,
    /// 模型所属 provider（与助手消息比对，判断"是否换了模型"）。
    pub model_provider: String,
    pub model_max_tokens: u64,
    pub model_reasoning: bool,
    pub thinking_level: Option<String>,
}

/// 摘要请求需要携带的**请求级头**（与主循环 `run.rs` 同口径）。
///
/// `opencode` / `opencode-go` 强制要求 `x-opencode-session`（ref
/// `opencode-headers.ts:11-19`）；摘要请求走的是同一条 provider 通道，
/// 少这个头就会被拒成 `400 Request is missing x-opencode-session …`
/// （真机实测：正常回合成功、一到压缩才失败）。
fn summarization_headers(provider: &str) -> Vec<(String, String)> {
    let headers = match pi_ai::provider::opencode_session_header(
        provider,
        Some(&crate::ext_tools::provider_session_id()),
        &[],
    ) {
        Some(header) => vec![header],
        None => Vec::new(),
    };
    // 摘要请求与普通请求共用上游 `transformHeaders` 链：
    // 扩展 `before_provider_headers` 可在这里注入会话路由头（例如 CommandCode）。
    crate::ext_tools::transform_provider_headers(headers)
}

/// 判定结果：走哪条路、事件里的 `reason`、以及是否需要重试回合。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoCompactionPlan {
    pub reason: &'static str,
    pub will_retry: bool,
    /// 只发失败事件、**不压缩**的情形（ref `agent-session.ts:2671-2690`：溢出恢复已试过一次）。
    /// 值为 `compaction_end` 的 `errorMessage`。
    pub failure: Option<&'static str>,
}

/// 压缩跑完后的产物。
pub struct CompactionRun {
    pub messages: Vec<Message>,
    /// `compaction_end` 事件里的 `result` 字段。
    pub result_event: serde_json::Value,
}

/// 纯判定（不发事件、不改文件）：`overflow_outcome` 之后必要时再走 `threshold_outcome`。
///
/// `reason` 的取值与 ref 一致：溢出路径 `"overflow"`、阈值路径 `"threshold"`（`"manual"` 属
/// 手动压缩，由 P5-4 的 rpc `compact` 用）。
#[must_use]
pub fn auto_compaction_plan(
    entries: &[SessionEntry],
    config: &CompactionConfig,
    assistant: &pi_ai::AssistantMessage,
    skip_aborted_check: bool,
) -> Option<AutoCompactionPlan> {
    // ref `:2762-2764`：`prepareCompaction` 给不出方案时**连 `compaction_start` 都不发**，
    // 所以这里先把它挡掉（否则会出现"只有 start 没有 end"的事件对）。
    // **不能无条件前置**：Case 1（溢出且 `willRetry`）里 ref 是**先** `_omitRecoveryAttempt`
    // （写 `context_edit` 省略失败助手，`agent-session.ts:2695`）**再** `_runAutoCompaction`——
    // 单回合会话只有省略后才有切点（golden/S13e 实测）。所以下面按分支决定是否提前挡掉。
    let projection = build_session_projection(entries, LeafSelector::Unspecified).ok()?;
    let last_compaction_timestamp = entries.iter().rev().find_map(|entry| {
        if let SessionEntry::Compaction { timestamp, .. } = entry {
            Some(timestamp.as_str())
        } else {
            None
        }
    });
    let decision =
        pi_core::agent::compaction::overflow_outcome(&pi_core::agent::compaction::OverflowInputs {
            assistant,
            model_provider: &config.model_provider,
            model_id: &config.model,
            context_window: config.context_window,
            model_max_tokens: config.model_max_tokens,
            projection: &projection,
            path_entries: entries,
            settings: &config.settings,
            last_compaction_timestamp,
            skip_aborted_check,
            overflow_recovery_attempted: false,
        });
    use pi_core::agent::compaction::AutoCompactionDecision as Decision;
    if decision != Decision::OverflowRetry {
        // ref `:2762-2764`：给不出方案时**连 `compaction_start` 都不发**（Case 1 除外，见上）。
        prepare_compaction(entries, &config.settings)
            .ok()
            .flatten()?;
    }
    match decision {
        Decision::Skip => None,
        Decision::OverflowNoRetry => Some(AutoCompactionPlan {
            reason: "overflow",
            will_retry: false,
            failure: None,
        }),
        Decision::OverflowRetry => Some(AutoCompactionPlan {
            reason: "overflow",
            will_retry: true,
            failure: None,
        }),
        // 已经试过一次恢复：ref 只发失败事件、不再压缩（`agent-session.ts:2671-2691`）。
        //
        // **已实现**（不是"未实现"——此前的注释写错了）：本分支返回带 `failure`
        // 文案的 plan，调用方据此只发 `compaction_end`（失败）+ `session_compact_failed`，
        // 不再发起摘要请求。文案与 ref 逐字一致。
        // 由 `crates/pi-cli/tests/t4_18_append_compaction.rs` 的"反证锚点"钉住
        // （把 `failure` 改回 `None` 该用例即失败）。
        // **真正缺的是场景覆盖**：现有 53 个 CLI 场景都走不到这条（需要"压缩重试一次后
        // 再次溢出"的连续状态），所以它靠单测而非端到端对拍保证。
        Decision::OverflowExhausted => Some(AutoCompactionPlan {
            reason: "overflow",
            will_retry: false,
            failure: Some(
                "Context overflow recovery failed after one compact-and-retry attempt. \
                 Try reducing context or switching to a larger-context model.",
            ),
        }),
        Decision::Threshold => {
            let last_assistant = projection.messages.iter().rev().find_map(|message| {
                if let Message::Assistant(assistant) = message {
                    Some((
                        assistant.usage,
                        assistant.stop_reason == StopReason::Error,
                        assistant.timestamp,
                    ))
                } else {
                    None
                }
            });
            let outcome = threshold_outcome(
                &projection,
                entries,
                last_assistant.as_ref().map(|(usage, _, _)| usage),
                last_assistant
                    .as_ref()
                    .is_some_and(|(_, is_error, _)| *is_error),
                config.context_window,
                &config.settings,
                last_compaction_timestamp.and_then(timefmt::iso8601_to_unix_millis),
                last_assistant.as_ref().map(|(_, _, timestamp)| *timestamp),
            );
            match outcome {
                ThresholdOutcome::Skip => None,
                ThresholdOutcome::Compact => Some(AutoCompactionPlan {
                    reason: "threshold",
                    will_retry: false,
                    failure: None,
                }),
            }
        }
    }
}

/// rpc 侧的事件出口：把 `AgentEvent` 投影成一行 JSON 写到共享 stdout。
///
/// 存在的原因：摘要重试事件（`summarization_retry_*`）需要一个 `EventSink`，而 rpc 路径此前
/// 三处 `perform_auto_compaction` 都传 `None`。**不引入新机制**——`RpcShared` 本来就有
/// `write_line`，`AgentEvent` 本来就有 `to_json_event_line` 投影。
pub struct LineSink(pub std::sync::Arc<crate::rpc_session::RpcShared>);

impl pi_core::agent::EventSink for LineSink {
    fn emit(&self, event: pi_core::agent::AgentEvent) {
        self.0
            .write_line(&crate::print_mode::to_json_event_line(&event));
    }
}

/// 摘要请求重试的可观测出口：把 pi-core 的回调翻译成 `AgentEvent`（ref
/// `agent-session.ts:3339-3360`）。`reason` 只在 `source: "compaction"` 时出现。
struct RetryEvents<'a> {
    sink: &'a dyn pi_core::agent::EventSink,
    reason: Option<&'a str>,
}

impl pi_core::agent::compaction::SummarizationRetryObserver for RetryEvents<'_> {
    fn scheduled(&self, attempt: u32, max_attempts: u32, delay_ms: u64, error_message: &str) {
        self.sink
            .emit(pi_core::agent::AgentEvent::SummarizationRetryScheduled {
                attempt,
                max_attempts,
                delay_ms,
                error_message: error_message.to_string(),
            });
    }
    fn attempt_start(&self) {
        self.sink
            .emit(pi_core::agent::AgentEvent::SummarizationRetryAttemptStart {
                source: "compaction".to_string(),
                reason: self.reason.map(str::to_string),
            });
    }
    fn finished(&self) {
        self.sink
            .emit(pi_core::agent::AgentEvent::SummarizationRetryFinished);
    }
}

/// 执行压缩：`prepare_compaction` → `compact_with_provider` → `append_compaction` → 重建上下文。
#[expect(
    clippy::too_many_arguments,
    reason = "ref 的对应函数就是多参数（预算/事件/取消令牌各自独立），拆结构体会让与上游逐参数核对变难"
)]
pub async fn perform_auto_compaction(
    entries: &[SessionEntry],
    config: &CompactionConfig,
    custom_instructions: Option<&str>,
    reason: Option<&str>,
    will_retry: bool,
    sink: Option<&dyn pi_core::agent::EventSink>,
    provider: &dyn pi_ai::Provider,
    writer: &mut SessionWriter,
) -> Result<Option<CompactionRun>, String> {
    // 自动压缩路径没有"用户 esc 中止"这一层（ref 的手动压缩才有
    // `_compactionAbortController`），因此传一个永不取消的令牌。
    let never = tokio_util::sync::CancellationToken::new();
    perform_auto_compaction_cancellable(
        entries,
        config,
        custom_instructions,
        reason,
        will_retry,
        sink,
        provider,
        writer,
        &never,
    )
    .await
}

/// 与 [`perform_auto_compaction`] 相同，但摘要请求**可被取消**（手动 `/compact` 用）。
///
/// ref 的区别只在 `agent-session.ts:2412` 建了 `_compactionAbortController`：
/// 取消后不写 `compaction` 条目、`compaction_end` 带 `aborted: true`。
/// 这里取消点有两处：①摘要请求本身（`compact_with_provider` 内部按令牌中断）；
/// ②摘要成功后、写条目之前（避免"已取消却仍落盘"）。
#[expect(
    clippy::too_many_arguments,
    reason = "ref 的对应函数就是多参数（预算/事件/取消令牌各自独立），拆结构体会让与上游逐参数核对变难"
)]
pub async fn perform_auto_compaction_cancellable(
    entries: &[SessionEntry],
    config: &CompactionConfig,
    custom_instructions: Option<&str>,
    reason: Option<&str>,
    will_retry: bool,
    sink: Option<&dyn pi_core::agent::EventSink>,
    provider: &dyn pi_ai::Provider,
    writer: &mut SessionWriter,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<Option<CompactionRun>, String> {
    // 生效的 `reason`（ref `:615-616` 的三值）；`perform_auto_compaction` 缺省走阈值路径。
    let effective_reason = reason.unwrap_or("threshold");
    let Some(preparation) =
        prepare_compaction(entries, &config.settings).map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let before = crate::ext_tools::emit_session_before_compact(
        &preparation,
        entries,
        custom_instructions,
        effective_reason,
        will_retry,
    );
    if before.cancel {
        // ref `agent-session.ts:2550-2556` / `:2890-2896`：失败事件里的 `willRetry`
        // 恒为 false（是否重试由成功路径决定；取消时回合不会重跑）。
        crate::ext_tools::emit_session_compact_failed(effective_reason, None, true, false, false);
        return Err("Compaction cancelled".to_string());
    }
    let from_extension = before.compaction.is_some();
    let result = if let Some(compaction) = before.compaction {
        let parse = || -> Result<pi_core::agent::compaction::CompactionResult, String> {
            let summary = compaction
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "session_before_compact: missing summary".to_string())?;
            let first_kept_entry_id = compaction
                .get("firstKeptEntryId")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| "session_before_compact: missing firstKeptEntryId".to_string())?;
            let tokens_before = compaction
                .get("tokensBefore")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(preparation.tokens_before);
            let details_value = compaction.get("details");
            let strings = |key: &str| -> Vec<String> {
                details_value
                    .and_then(|details| details.get(key))
                    .and_then(serde_json::Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let usage: pi_ai::Usage = compaction
                .get("usage")
                .cloned()
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default();
            Ok(pi_core::agent::compaction::CompactionResult {
                summary: summary.to_string(),
                first_kept_entry_id: first_kept_entry_id.to_string(),
                tokens_before,
                details: pi_core::agent::compaction::CompactionDetails {
                    read_files: strings("readFiles"),
                    modified_files: strings("modifiedFiles"),
                },
                usage,
            })
        };
        parse()
    } else {
        compact_with_provider_cancellable(
            &preparation,
            &pi_core::agent::compaction::SummarizationRequest {
                model: &config.model,
                model_max_tokens: config.model_max_tokens,
                custom_instructions,
                model_reasoning: config.model_reasoning,
                thinking_level: config.thinking_level.as_deref(),
                headers: summarization_headers(&config.model_provider),
            },
            provider,
            sink.map(|sink| RetryEvents {
                sink,
                reason: reason.or(Some("threshold")),
            })
            .as_ref()
            .map(|observer| {
                observer as &dyn pi_core::agent::compaction::SummarizationRetryObserver
            }),
            cancel,
        )
        .await
    };
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            // ref `types.ts:622-632`：`session_compact_failed` 要区分"被取消"
            // 与"真失败"（后者才带 `errorMessage`）。
            let aborted = cancel.is_cancelled();
            crate::ext_tools::emit_session_compact_failed(
                effective_reason,
                if aborted { None } else { Some(&error) },
                aborted,
                false,
                from_extension,
            );
            return Err(error);
        }
    };
    if cancel.is_cancelled() {
        crate::ext_tools::emit_session_compact_failed(
            effective_reason,
            None,
            true,
            false,
            from_extension,
        );
        return Err("Compaction cancelled".to_string());
    }
    // `systemMessage` 用**会话文件原始行**里的那条 system 消息（保序；见本文件顶部的说明）。
    // ref `session-manager.ts:1262-1274` 取的是当前投影的最后一条 system。
    let system_message = raw_system_message_from_session(writer.path());
    let details = serde_json::json!({
        "readFiles": result.details.read_files,
        "modifiedFiles": result.details.modified_files,
    });
    let usage = serde_json::to_value(result.usage).map_err(|error| error.to_string())?;
    let written = writer.append_compaction(
        &result.summary,
        Some(&result.first_kept_entry_id),
        result.tokens_before,
        Some(details.clone()),
        Some(usage.clone()),
        system_message.as_deref(),
        from_extension,
    )?;
    let appended: SessionEntry =
        serde_json::from_value(written).map_err(|error| error.to_string())?;
    // ref `:1373` 的 `session_compact`：**条目刚落盘**时派发。
    // `willRetry` 只在溢出恢复路径为真，由调用方通过 `reason` 判定。
    crate::ext_tools::emit_session_compact(
        &appended,
        from_extension,
        effective_reason,
        // ref `agent-session.ts:2663`：`willRetry = stopReason !== "stop"`，
        // 由 `auto_compaction_plan` 的 `OverflowRetry`/`OverflowNoRetry` 决定。
        // 此前这里硬算 `reason == "overflow"`：溢出但停因为 `stop` 时会错报 `true`。
        will_retry,
    );
    let mut rebuilt = entries.to_vec();
    rebuilt.push(appended);
    let after = build_session_projection(&rebuilt, LeafSelector::Unspecified)
        .map_err(|error| error.to_string())?;
    // ref `:2841`：`estimatedTokensAfter = estimateMessagesTokens(projection.messages)`，
    // 即**对投影后的消息逐条 `estimateTokens` 求和**（不是 projected 变体）。
    let estimated_tokens_after: u64 = after
        .messages
        .iter()
        .map(pi_core::agent::compaction::estimate_tokens)
        .sum();
    Ok(Some(CompactionRun {
        messages: after.messages,
        result_event: serde_json::json!({
            "summary": result.summary,
            "firstKeptEntryId": result.first_kept_entry_id,
            "tokensBefore": result.tokens_before,
            "estimatedTokensAfter": estimated_tokens_after,
            "usage": usage,
            "details": details,
        }),
    }))
}

/// 检查并按需压缩。返回 `Some(压缩后的消息列表)` 表示**真的压缩了**——调用方必须换用它作为
/// 后续回合的上下文；`Ok(None)` 表示不需要（或无法）压缩，沿用原上下文。
pub async fn maybe_compact(
    inputs: &CompactionInputs<'_>,
    provider: &dyn pi_ai::Provider,
    writer: &mut SessionWriter,
) -> Result<Option<Vec<Message>>, String> {
    if !inputs.settings.enabled {
        return Ok(None);
    }
    // 投影（= 当前叶子路径 + 各条目的投影规则），阈值判定与上下文重建都基于它。
    let projection = build_session_projection(inputs.entries, LeafSelector::Unspecified)
        .map_err(|error| error.to_string())?;
    // 阈值参数一：路径上**最后一条**助手消息的 usage 与它是否以 error 结束。
    let last_assistant = projection.messages.iter().rev().find_map(|message| {
        if let Message::Assistant(assistant) = message {
            Some((
                assistant.usage,
                assistant.stop_reason == StopReason::Error,
                assistant.timestamp,
            ))
        } else {
            None
        }
    });
    // 阈值参数二：最后一条 `compaction` 条目的时间（用它识别"usage 是压缩之前的陈旧值"）。
    let last_compaction_ms = inputs.entries.iter().rev().find_map(|entry| {
        if let SessionEntry::Compaction { timestamp, .. } = entry {
            timefmt::iso8601_to_unix_millis(timestamp)
        } else {
            None
        }
    });
    let outcome = threshold_outcome(
        &projection,
        inputs.entries,
        last_assistant.as_ref().map(|(usage, _, _)| usage),
        last_assistant
            .as_ref()
            .is_some_and(|(_, is_error, _)| *is_error),
        inputs.context_window,
        &inputs.settings,
        last_compaction_ms,
        last_assistant.as_ref().map(|(_, _, timestamp)| *timestamp),
    );
    if outcome == ThresholdOutcome::Skip {
        return Ok(None);
    }
    let Some(preparation) =
        prepare_compaction(inputs.entries, &inputs.settings).map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let result = compact_with_provider(
        &preparation,
        &pi_core::agent::compaction::SummarizationRequest {
            model: inputs.model,
            model_max_tokens: inputs.model_max_tokens,
            custom_instructions: inputs.custom_instructions,
            model_reasoning: inputs.model_reasoning,
            thinking_level: inputs.thinking_level,
            headers: summarization_headers(inputs.model_provider),
        },
        provider,
        None,
    )
    .await?;
    // `systemMessage`：投影里最后一条 system（ref `:1262` 的 `getCurrentSystemMessage(...)`），
    // 并把 `timestamp` 覆盖成**压缩条目的时间**（毫秒，ref `:1272-1274`）。
    // `systemMessage` 用**会话文件原始行**里的那条 system 消息（保序；见本文件顶部的说明）。
    // ref `session-manager.ts:1262-1274` 取的是当前投影的最后一条 system。
    let system_message = raw_system_message_from_session(writer.path());
    let details = serde_json::json!({
        "readFiles": result.details.read_files,
        "modifiedFiles": result.details.modified_files,
    });
    let usage = serde_json::to_value(result.usage).map_err(|error| error.to_string())?;
    let written = writer.append_compaction(
        &result.summary,
        Some(&result.first_kept_entry_id),
        result.tokens_before,
        Some(details),
        Some(usage),
        system_message.as_deref(),
        false,
    )?;
    // 重建上下文：把刚落库的条目接在原有条目之后，再投影一次（ref 压缩后即用投影重建上下文）。
    let appended: SessionEntry =
        serde_json::from_value(written).map_err(|error| error.to_string())?;
    let mut rebuilt = inputs.entries.to_vec();
    rebuilt.push(appended);
    let after = build_session_projection(&rebuilt, LeafSelector::Unspecified)
        .map_err(|error| error.to_string())?;
    Ok(Some(after.messages))
}

#[cfg(test)]
mod tests {
    use super::CompactionInputs;
    use pi_core::agent::compaction::{CompactionSettings, DEFAULT_COMPACTION_SETTINGS};

    /// 样本自检：关闭压缩时输入本身就不满足触发（避免把"没触发"误当成"接线通了"）。
    #[test]
    fn disabled_settings_are_a_precondition_not_a_result() {
        let entries: Vec<pi_core::session::SessionEntry> = Vec::new();
        let inputs = CompactionInputs {
            entries: &entries,
            settings: CompactionSettings {
                enabled: false,
                ..DEFAULT_COMPACTION_SETTINGS
            },
            context_window: 1,
            model: "mock-model",
            model_max_tokens: 1,
            model_provider: "p",
            model_reasoning: false,
            thinking_level: None,
            custom_instructions: None,
        };
        assert!(!inputs.settings.enabled, "本用例的前提就是 enabled=false");
        assert_eq!(inputs.entries.len(), 0, "空会话");
    }
}

#[cfg(test)]
mod summarization_header_tests {
    use super::summarization_headers;

    /// `opencode` 系必须带 `x-opencode-session`（否则压缩请求会被拒）。
    #[test]
    fn opencode_providers_get_the_session_header() {
        for provider in ["opencode", "opencode-go"] {
            let headers = summarization_headers(provider);
            assert_eq!(headers.len(), 1, "{provider} 应恰好一个头：{headers:?}");
            assert_eq!(headers[0].0, "x-opencode-session");
            assert!(!headers[0].1.is_empty(), "会话 id 不应为空");
        }
    }

    /// 其它 provider 不加这个头（照 ref：只有这两个 provider 套 wrapper）。
    #[test]
    fn other_providers_get_no_extra_headers() {
        for provider in ["anthropic", "openai", "command-code", "open-design"] {
            assert!(
                summarization_headers(provider).is_empty(),
                "{provider} 不应带 x-opencode-session"
            );
        }
    }
}
