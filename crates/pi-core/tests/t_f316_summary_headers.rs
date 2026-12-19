//! F316：摘要请求必须携带**请求级头**（`opencode` 系的 `x-opencode-session`）。
//!
//! 真机现象：正常回合能成功，一到压缩就 `400 Request is missing x-opencode-session
//! and cannot be routed efficiently`。根因是 `summarize_once` 构造
//! `ProviderRequest` 时把 `headers` 写死成 `Vec::new()`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::sync::Mutex;

use pi_ai::provider::{Provider, ProviderError, ProviderRequest, Stream};
use pi_core::agent::compaction::{
    compact_with_provider_cancellable, CompactionSettings, Preparation, SummarizationRequest,
};
use tokio_util::sync::CancellationToken;

/// 记录收到请求里的头，然后返回错误（我们只关心请求形状）。
struct CaptureHeaders {
    seen: Mutex<Vec<(String, String)>>,
}

impl Provider for CaptureHeaders {
    fn stream<'a>(
        &'a self,
        request: ProviderRequest,
    ) -> futures::future::BoxFuture<'a, Result<Stream, ProviderError>> {
        if let Ok(mut guard) = self.seen.lock() {
            guard.extend(request.headers.clone());
        }
        Box::pin(async move { Err(ProviderError::stream_error("stop here")) })
    }
}

fn preparation() -> Preparation {
    Preparation {
        first_kept_entry_id: "e1".to_string(),
        messages_to_summarize: vec![pi_ai::message::Message::User {
            content: pi_ai::message::UserContent::Text("上一轮".to_string()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        }],
        turn_prefix_messages: Vec::new(),
        is_split_turn: false,
        tokens_before: 100,
        previous_summary: None,
        file_ops: pi_core::agent::compaction::FileOperations::default(),
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 1000,
            keep_recent_tokens: 1000,
        },
    }
}

#[tokio::test]
async fn summarization_request_forwards_its_headers() {
    let provider = CaptureHeaders {
        seen: Mutex::new(Vec::new()),
    };
    let request = SummarizationRequest {
        model: "m",
        model_max_tokens: 1024,
        custom_instructions: None,
        model_reasoning: false,
        thinking_level: None,
        headers: vec![("x-opencode-session".to_string(), "sess-42".to_string())],
    };
    let result = compact_with_provider_cancellable(
        &preparation(),
        &request,
        &provider,
        None,
        &CancellationToken::new(),
    )
    .await;
    assert!(result.is_err(), "假 provider 返回错误，压缩应失败");

    let seen = provider.seen.lock().expect("锁").clone();
    assert_eq!(
        seen,
        vec![("x-opencode-session".to_string(), "sess-42".to_string())],
        "摘要请求必须带上请求级头（此前被写死成空）"
    );
}
