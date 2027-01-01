//! F272：TUI 回合结束后的自动压缩（ref `agent-session.ts:2579-2598` 的 `_checkCompaction`）。
//!
//! 改前 TUI 在回合结束后直接 `emit_settled()`，不查压缩阈值 ⇒ 上下文越过窗口后
//! 每个请求都被 provider 以 `400 prompt is too long` 拒绝，且重试请求里还带着上一条
//! 失败的 assistant，estimated tokens 逐次上涨（真机现象）。
//!
//! 本用例锁住**判定**这一层（`auto_compaction_plan_for`）：
//! - 越过阈值 ⇒ 给出 `threshold` 方案；
//! - 未越过 ⇒ 不产生任何事件（`None`）；
//! - 溢出且可重试 ⇒ `overflow` + `will_retry`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::Path;

use pi_ai::provider::{Provider, ProviderError, ProviderRequest, Stream};
use pi_ai::{StopReason, Usage};
use pi_cli::session_writer::SessionWriter;
use pi_cli::tui::{auto_compaction_plan_for, AgentParts, CurrentModelState};

/// 只用来满足 `AgentParts.provider`（判定路径不会发请求）。
struct NoopProvider;

impl Provider for NoopProvider {
    fn stream<'a>(
        &'a self,
        _request: ProviderRequest,
    ) -> pi_ai::provider::BoxFuture<'a, Result<Stream, ProviderError>> {
        Box::pin(async { Err(ProviderError::stream_error("not used")) })
    }
}

fn assistant(stop_reason: StopReason, total_tokens: u64) -> pi_ai::AssistantMessage {
    pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        provider: "p".to_string(),
        model: "m".to_string(),
        response_model: None,
        api: "openai-completions".to_string(),
        content: Vec::new(),
        usage: Usage {
            input: total_tokens,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: None,
            reasoning: None,
            total_tokens,
            cost: pi_ai::Cost::default(),
        },
        stop_reason,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 1,
    }
}

/// 建一个会话：写入足够多的 user 消息，返回值与 `AgentParts`。
fn setup(dir: &Path, context_window: u64, tokens: u64) -> AgentParts {
    let sessions = dir.join("sessions");
    std::fs::create_dir_all(&sessions).expect("建目录");
    let mut writer = SessionWriter::create(&sessions, dir, "p", "m", "medium").expect("建会话");
    for index in 0..200 {
        writer
            .append_message(&pi_ai::message::Message::User {
                content: pi_ai::UserContent::Text(format!("第 {index} 条：{}", "x".repeat(2000))),
                timestamp: 1,
                extra: serde_json::Map::new(),
            })
            .expect("写消息");
    }
    let message = assistant(StopReason::Stop, tokens);
    writer
        .append_message(&pi_ai::message::Message::Assistant(Box::new(message)))
        .expect("写 assistant");
    let provider: std::sync::Arc<dyn Provider> = std::sync::Arc::new(NoopProvider);
    AgentParts {
        initial_prompt: None,
        initial_images: Vec::new(),
        queued_prompts: Vec::new(),
        provider: std::sync::Arc::clone(&provider),
        compaction_count: 0,
        tools: Vec::new(),
        skills: Vec::new(),
        config: pi_core::agent::LoopConfig {
            model: "m".to_string(),
            api: "openai-completions".to_string(),
            provider: "p".to_string(),
            ..pi_core::agent::LoopConfig::default()
        },
        context_window,
        system_message: pi_ai::message::Message::System {
            content: pi_ai::UserContent::Text(String::new()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        },
        cwd: dir.display().to_string(),
        branch_summary_reserve_tokens: 16_384,
        resumed_path: None,
        resumed_entries: None,
        initial_messages: Vec::new(),
        startup_warnings: Vec::new(),
        available_models: Vec::new(),
        all_available_models: Vec::new(),
        scoped_models: std::sync::Arc::new(std::sync::Mutex::new(None)),
        scoped_models_configured: false,
        provider_names: vec!["p".to_string()],
        login_providers: vec!["p".to_string()],
        initial_thinking_level: None,
        supports_thinking: false,
        model_state: std::sync::Arc::new(std::sync::Mutex::new(CurrentModelState {
            model_id: "m".to_string(),
            provider_name: "p".to_string(),
            provider,
            context_window,
            api: "openai-completions".to_string(),
            max_tokens: 1000,
            reasoning: false,
            supports_images: false,
            instruction_role: None,
        })),
        session_dir: sessions,
        agent_dir: dir.to_path_buf(),
        writer: Some(std::sync::Arc::new(std::sync::Mutex::new(writer))),
        compaction: pi_cli::auto_compaction::CompactionConfig {
            settings: pi_core::agent::compaction::DEFAULT_COMPACTION_SETTINGS,
            context_window,
            model: "m".to_string(),
            model_provider: "p".to_string(),
            model_max_tokens: 1000,
            model_reasoning: false,
            thinking_level: None,
        },
    }
}

/// 越过阈值（`context_window - reserve_tokens`）⇒ 给出 `threshold` 方案。
#[test]
fn threshold_is_detected_after_the_turn() {
    let dir = tempfile::tempdir().expect("临时目录");
    let parts = setup(dir.path(), 100_000, 90_000);
    // 记号：确认会话确实写到了盘上（判定依赖它）。
    let path = parts
        .writer
        .as_ref()
        .and_then(|writer| writer.lock().ok().map(|guard| guard.path().to_path_buf()))
        .expect("有会话文件");
    assert!(path.is_file(), "会话文件应已存在");
    let plan = auto_compaction_plan_for(&parts, &assistant(StopReason::Stop, 90_000), true)
        .expect("越过阈值应给出方案");
    assert_eq!(plan.reason, "threshold");
    assert!(!plan.will_retry, "阈值压缩不重跑回合");
    assert!(plan.failure.is_none());
}

/// 未越过阈值 ⇒ `None`（ref 此时一个事件都不发）。
#[test]
fn below_threshold_yields_no_plan() {
    let dir = tempfile::tempdir().expect("临时目录");
    let parts = setup(dir.path(), 100_000, 100);
    assert!(
        auto_compaction_plan_for(&parts, &assistant(StopReason::Stop, 100), true).is_none(),
        "远低于阈值时不应压缩"
    );
}

/// 上下文溢出且可重试 ⇒ `overflow` + `will_retry`（Case 1）。
#[test]
fn overflow_with_retry_is_detected() {
    let dir = tempfile::tempdir().expect("临时目录");
    let parts = setup(dir.path(), 100_000, 0);
    let mut message = assistant(StopReason::Error, 0);
    message.error_message = Some(
        "400 preflight rejected: prompt is too long — estimated 322877 prompt tokens exceeds the \
         model's maximum safe input of 321584 tokens"
            .to_string(),
    );
    let plan = auto_compaction_plan_for(&parts, &message, true).expect("溢出应给出方案");
    assert_eq!(plan.reason, "overflow");
    assert!(plan.will_retry, "失败的响应需要压缩后重跑一次");
}

/// 提示词**之前**的检查用 `skip_aborted_check = false`（ref `agent-session.ts:1693-1698`）：
/// 被中止的回合走不到回合后的检查，只能在发下一条提示词前接住它。
///
/// 这里的观测量就是判定本身：`aborted` 的 assistant 在 `true` 下被跳过、在 `false` 下会给出方案。
#[test]
fn pre_prompt_check_catches_aborted_turns() {
    let dir = tempfile::tempdir().expect("临时目录");
    let parts = setup(dir.path(), 100_000, 90_000);
    // 先确认基线：同样的 usage、正常收尾 ⇒ 两种口径都给方案。
    let stopped = assistant(StopReason::Stop, 90_000);
    assert!(auto_compaction_plan_for(&parts, &stopped, true).is_some());
    assert!(auto_compaction_plan_for(&parts, &stopped, false).is_some());

    // 被中止的回合：回合后检查跳过它，提示词前的检查必须接住。
    let aborted = assistant(StopReason::Aborted, 90_000);
    assert!(
        auto_compaction_plan_for(&parts, &aborted, true).is_none(),
        "回合后检查应跳过 aborted（ref `_checkCompaction` 的 skipAbortedCheck 默认 true）"
    );
    assert!(
        auto_compaction_plan_for(&parts, &aborted, false).is_some(),
        "提示词前的检查必须接住 aborted（否则中止后的超长上下文会一路带到下一次请求）"
    );
}
