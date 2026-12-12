//! F317：提示缓存请求字段与 compat 探测（ref `openai-completions.ts:1580-1720`、
//! `openai-responses.ts:58-100`、`openai-prompt-cache.ts`）。
//!
//! 这些形态 TS oracle 无法在本地捕获（`api.openai.com` 会真的联网），所以用
//! **从 ref 源码抄下来的规则**做断言，并和 `t_f317_parity_requests` 的 23 个
//! 真捕获夹具互补。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::compat::{CacheRetention, MaxTokensField, OpenAiCompat, ThinkingFormat};
use pi_ai::ProviderRequest;

mod common;

fn request(session: Option<&str>, retention: CacheRetention) -> ProviderRequest {
    ProviderRequest {
        model: "mock-model".to_string(),
        context: common::ctx_msgs(
            Some("sys".to_string()),
            vec![common::ContextMessage {
                role: common::Role::User,
                content: vec![common::Block::Text {
                    text: "hi".to_string(),
                }],
                stop_reason: None,
            }],
        ),
        max_completion_tokens: 4096,
        tools: Vec::new(),
        thinking: None,
        headers: Vec::new(),
        session_id: session.map(str::to_string),
        cache_retention: retention,
    }
}

fn body_for(base_url: &str, session: Option<&str>, retention: CacheRetention) -> serde_json::Value {
    let compat = OpenAiCompat::detect("mock", base_url, "mock-model");
    pi_ai::openai::build_chat_completions_request_with_compat(
        &request(session, retention),
        "mock",
        base_url,
        &compat,
    )
}

#[test]
fn openai_host_gets_a_prompt_cache_key_unless_cache_is_off() {
    let body = body_for(
        "https://api.openai.com/v1",
        Some("sess-1"),
        CacheRetention::Short,
    );
    assert_eq!(body["prompt_cache_key"], "sess-1");
    assert!(
        body.get("prompt_cache_retention").is_none(),
        "short 不发 retention"
    );

    let off = body_for(
        "https://api.openai.com/v1",
        Some("sess-1"),
        CacheRetention::None,
    );
    assert!(off.get("prompt_cache_key").is_none(), "none 不发 key");
}

#[test]
fn long_retention_adds_the_24_hour_field() {
    let body = body_for(
        "https://api.example.com/v1",
        Some("sess-2"),
        CacheRetention::Long,
    );
    assert_eq!(body["prompt_cache_key"], "sess-2");
    assert_eq!(body["prompt_cache_retention"], "24h");
}

#[test]
fn cache_key_is_truncated_to_64_characters() {
    let long = "x".repeat(80);
    let body = body_for(
        "https://api.openai.com/v1",
        Some(&long),
        CacheRetention::Short,
    );
    assert_eq!(
        body["prompt_cache_key"].as_str().unwrap().chars().count(),
        64
    );
}

#[test]
fn non_openai_host_without_long_retention_sends_no_cache_fields() {
    let body = body_for(
        "https://api.example.com/v1",
        Some("sess-3"),
        CacheRetention::Short,
    );
    assert!(body.get("prompt_cache_key").is_none());
    assert!(body.get("prompt_cache_retention").is_none());
}

#[test]
fn anthropic_long_retention_marks_cache_control_with_ttl() {
    let anthropic_tool = pi_ai::anthropic::ToolSpecAnthropic {
        name: "read".to_string(),
        description: "Read a file.".to_string(),
        input_schema: serde_json::json!({"type": "object"}),
        eager_input_streaming: true,
    };
    let long = pi_ai::anthropic::build_messages_request_with_thinking(
        &request(None, CacheRetention::Long),
        std::slice::from_ref(&anthropic_tool),
        None,
    );
    assert_eq!(long["system"][0]["cache_control"]["ttl"], "1h");
    assert_eq!(long["tools"][0]["cache_control"]["ttl"], "1h");

    let short = pi_ai::anthropic::build_messages_request_with_thinking(
        &request(None, CacheRetention::Short),
        std::slice::from_ref(&anthropic_tool),
        None,
    );
    assert!(
        short["system"][0]["cache_control"].get("ttl").is_none(),
        "short 不带 ttl"
    );
}

#[test]
fn responses_sends_the_session_cache_key() {
    let body = pi_ai::responses::build_responses_request_with_compat(
        &request(Some("sess-4"), CacheRetention::Short),
        "mock",
        &pi_ai::compat::ResponsesCompat::detect("mock", ""),
    );
    assert_eq!(body["prompt_cache_key"], "sess-4");
}

#[test]
fn deepseek_uses_max_tokens_and_no_store_or_developer_role() {
    let compat = OpenAiCompat::detect("deepseek", "https://api.deepseek.com/v1", "deepseek-chat");
    assert_eq!(compat.max_tokens_field, MaxTokensField::MaxTokens);
    assert!(!compat.supports_store);
    assert!(!compat.supports_developer_role);
    assert_eq!(compat.thinking_format, ThinkingFormat::DeepSeek);
    assert!(compat.requires_reasoning_content_on_assistant_messages);
}

#[test]
fn zai_and_openrouter_shapes_match_the_typescript_detection() {
    let zai = OpenAiCompat::detect("zai", "https://api.z.ai/api/paas/v4", "glm-4.6");
    assert_eq!(zai.thinking_format, ThinkingFormat::Zai);
    assert!(!zai.supports_reasoning_effort, "zai 不发 reasoning_effort");
    assert_eq!(zai.max_tokens_field, MaxTokensField::MaxTokens);

    // openrouter：只有 `anthropic/*`、`openai/*` 模型才用 `developer` 角色（ref `:1630-1632`）。
    let anthropic = OpenAiCompat::detect(
        "openrouter",
        "https://openrouter.ai/api/v1",
        "anthropic/claude",
    );
    let gemini = OpenAiCompat::detect(
        "openrouter",
        "https://openrouter.ai/api/v1",
        "google/gemini",
    );
    assert!(anthropic.supports_developer_role);
    assert!(!gemini.supports_developer_role);
    assert_eq!(gemini.thinking_format, ThinkingFormat::OpenRouter);
    assert!(gemini.supports_store, "openrouter 属于标准 provider");
}

/// `instruction_role()`：`reasoning && compat.supportsDeveloperRole`（ref `:1225`）。
#[test]
fn instruction_role_respects_provider_compat() {
    fn resolved(provider: &str, base_url: &str, reasoning: bool) -> pi_ai::config::ResolvedModel {
        pi_ai::config::ResolvedModel {
            provider_name: provider.to_string(),
            model_id: "mock-model".to_string(),
            api: "openai-completions".to_string(),
            base_url: base_url.to_string(),
            max_tokens: 4096,
            context_window: 128_000,
            rates: pi_ai::decoder::Rates {
                input: 0.0,
                output: 0.0,
                cache_read: 0.0,
                cache_write: 0.0,
            },
            reasoning,
            thinking_level_map: None,
            name: None,
            api_key: None,
            headers: Vec::new(),
            auth_header: false,
            input_supported: vec!["text".to_string()],
            input_limits: None,
            compat: None,
        }
    }

    assert_eq!(
        resolved("openai", "https://api.openai.com/v1", true).instruction_role(),
        Some("developer".to_string())
    );
    assert_eq!(
        resolved("deepseek", "https://api.deepseek.com/v1", true).instruction_role(),
        None,
        "deepseek 不支持 developer 角色（非标准 provider）"
    );
    assert_eq!(
        resolved("zai", "https://api.z.ai/api/paas/v4", true).instruction_role(),
        None,
        "zai 同样是非标准 provider"
    );
    assert_eq!(
        resolved("openai", "https://api.openai.com/v1", false).instruction_role(),
        None,
        "非推理模型一律 system"
    );
}
