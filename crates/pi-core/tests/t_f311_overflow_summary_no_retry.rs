//! F311：摘要请求**只重试瞬时错误**（溢出与永久性错误都不重试）。
//!
//! 真机现象：上下文已超 provider 的 preflight 上限时，pi-rs 的溢出恢复会发一次
//! 「把整段对话再发一遍」的摘要请求；它必然被同一条 400 拒绝，但此前仍按 3 次重试
//! （每次 2s 退避）⇒ 一次压缩尝试刷出 3 条相同错误，用户只能反复手动重试。
//!
//! 判据与上游 `retry.ts:237-242` 的 `isRetryableAssistantError` 一致：只认瞬时错误
//! （`overloaded`/`rate.?limit`/`429`/`5xx`/`server.?error` 等）；
//! 溢出、鉴权、配额、参数非法都不重试。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use pi_ai::provider::{Provider, ProviderError, ProviderRequest, Stream};
use pi_core::agent::compaction::{
    compact_with_provider_cancellable, CompactionSettings, Preparation, SummarizationRequest,
    SUMMARIZATION_MAX_ATTEMPTS,
};
use tokio_util::sync::CancellationToken;

/// 每次请求都返回同一个错误；记录被调用次数。
struct AlwaysFails {
    calls: Arc<AtomicUsize>,
    status: u16,
    message: String,
}

impl Provider for AlwaysFails {
    fn stream<'a>(
        &'a self,
        _request: ProviderRequest,
    ) -> futures::future::BoxFuture<'a, Result<Stream, ProviderError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (status, message) = (self.status, self.message.clone());
        Box::pin(async move {
            // `ProviderError::http(status, reason, body, retry_after)`：错误正文来自 `body`，
            // 所以要把网关原文放进 OpenAI 风格的 `{"error":{"message":…}}` 里。
            let body = serde_json::json!({ "error": { "message": message } }).to_string();
            Err(ProviderError::http(status, "Error", body, None))
        })
    }
}

fn preparation() -> Preparation {
    let user = pi_ai::message::Message::User {
        content: pi_ai::message::UserContent::Text("上一轮的问题".to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    };
    Preparation {
        first_kept_entry_id: "e1".to_string(),
        messages_to_summarize: vec![user],
        turn_prefix_messages: Vec::new(),
        is_split_turn: false,
        tokens_before: 161_846,
        previous_summary: None,
        file_ops: pi_core::agent::compaction::FileOperations::default(),
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
        },
    }
}

async fn run_with(status: u16, message: &str) -> usize {
    let calls = Arc::new(AtomicUsize::new(0));
    let provider = AlwaysFails {
        calls: Arc::clone(&calls),
        status,
        message: message.to_string(),
    };
    let request = SummarizationRequest {
        model: "m",
        model_max_tokens: 32_768,
        custom_instructions: None,
        model_reasoning: false,
        thinking_level: None,
        headers: Vec::new(),
    };
    let result = compact_with_provider_cancellable(
        &preparation(),
        &request,
        &provider,
        None,
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_err(), "摘要应失败：{result:?}");
    calls.load(Ordering::SeqCst)
}

async fn run(message: &str) -> usize {
    run_with(400, message).await
}

/// 溢出文案：只发 **1** 次请求（不重试）。
#[tokio::test]
async fn overflow_error_is_not_retried() {
    let calls = run(
        "400 preflight rejected: prompt is too long — estimated 161846 prompt tokens exceeds \
         the model's maximum safe input of 161840 tokens (context 196608, max_tokens 32768)",
    )
    .await;
    assert_eq!(calls, 1, "溢出类错误必须只请求一次");
    const _: () = assert!(SUMMARIZATION_MAX_ATTEMPTS > 1);
}

/// 对照：普通 5xx 仍然按策略重试到上限。
#[tokio::test]
async fn transient_error_is_still_retried() {
    let calls = run("500 internal server error").await;
    assert_eq!(
        calls,
        usize::try_from(SUMMARIZATION_MAX_ATTEMPTS).unwrap(),
        "瞬时错误应重试到上限"
    );
}

/// **永久性错误**同样不重试（ref `retry.ts:237-242` 只认瞬时错误）：
/// 鉴权失败、配额耗尽、参数非法，重试同样 payload 只会再失败一次。
/// 实测（改前/改后）：这三类从 3 次降到 1 次；503 仍为 3 次。
#[tokio::test]
async fn permanent_errors_are_not_retried() {
    let cases = [
        (401_u16, "invalid api key"),
        (403, "insufficient quota"),
        (400, "invalid request: bad schema"),
    ];
    for (status, message) in cases {
        let calls = run_with(status, message).await;
        assert_eq!(
            calls, 1,
            "{status} {message:?} 属永久性错误，应只请求一次（实际 {calls} 次）"
        );
    }
}
