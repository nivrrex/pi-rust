//! Anthropic Messages compat 开关（ref `getAnthropicCompat` / `getBetaFeatures` /
//! `convertTools` / `thinking` 构造）。
use pi_ai::anthropic::{
    beta_features_with_compat, build_messages_request_with_compat, ThinkingConfig,
    ToolSpecAnthropic,
};
use pi_ai::compat::AnthropicCompat;
use pi_ai::{Content, Context, Message, ProviderRequest};

fn request(thinking: Option<ThinkingConfig>) -> ProviderRequest {
    let mut context = Context::from_messages(
        Some("sys".to_string()),
        &[Message::Assistant(Box::new(pi_ai::AssistantMessage {
            role: "assistant".to_string(),
            content: vec![Content::Text {
                text: "hi".to_string(),
                text_signature: None,
            }],
            api: "anthropic-messages".to_string(),
            provider: "mock".to_string(),
            model: "mock-model".to_string(),
            response_model: None,
            usage: Default::default(),
            stop_reason: pi_ai::StopReason::Stop,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            response_id: None,
            timestamp: 0,
        }))],
    );
    context.cache_control_system = true;
    context.reasoning_effort = Some("high".to_string());
    ProviderRequest {
        model: "mock-model".to_string(),
        context,
        max_completion_tokens: 4096,
        tools: vec![pi_ai::openai::ToolSpec {
            name: "read".to_string(),
            description: "read".to_string(),
            parameters: serde_json::json!({"type":"object","properties":{}}),
        }],
        thinking,
        headers: Vec::new(),
        session_id: None,
        cache_retention: pi_ai::compat::CacheRetention::Short,
    }
}

fn tool() -> ToolSpecAnthropic {
    ToolSpecAnthropic {
        name: "read".to_string(),
        description: "read".to_string(),
        input_schema: serde_json::json!({"type":"object","properties":{}}),
        eager_input_streaming: true,
    }
}

#[test]
fn eager_streaming_and_tool_cache_control_follow_compat() {
    let mut compat = AnthropicCompat::default();
    let body = build_messages_request_with_compat(&request(None), &[tool()], None, &compat);
    assert_eq!(body["tools"][0]["eager_input_streaming"], true);
    assert_eq!(
        body["tools"][0]["cache_control"],
        serde_json::json!({"type": "ephemeral"})
    );
    compat.apply_overrides(&serde_json::json!({
        "supportsEagerToolInputStreaming": false,
        "supportsCacheControlOnTools": false
    }));
    let body = build_messages_request_with_compat(&request(None), &[tool()], None, &compat);
    assert!(
        body["tools"][0].get("eager_input_streaming").is_none(),
        "{body:#?}"
    );
    assert!(body["tools"][0].get("cache_control").is_none(), "{body:#?}");
    let beta = beta_features_with_compat(&request(None), &[], &compat);
    assert!(
        beta.contains(&"fine-grained-tool-streaming-2025-05-14".to_string()),
        "{beta:?}"
    );
}

#[test]
fn long_cache_retention_compat_controls_ttl() {
    let mut req = request(None);
    req.cache_retention = pi_ai::compat::CacheRetention::Long;
    let body =
        build_messages_request_with_compat(&req, &[tool()], None, &AnthropicCompat::default());
    assert_eq!(body["system"][0]["cache_control"]["ttl"], "1h");
    let mut compat = AnthropicCompat::default();
    compat.apply_overrides(&serde_json::json!({"supportsLongCacheRetention": false}));
    let body = build_messages_request_with_compat(&req, &[tool()], None, &compat);
    assert!(body["system"][0]["cache_control"].get("ttl").is_none());
    assert!(body["tools"][0]["cache_control"].get("ttl").is_none());
}

#[test]
fn allow_empty_signature_preserves_thinking_block() {
    let mut req = request(None);
    req.context.messages = vec![Message::Assistant(Box::new(pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        content: vec![Content::Thinking {
            thinking: "想法".to_string(),
            thinking_signature: None,
            redacted: None,
        }],
        api: "anthropic-messages".to_string(),
        provider: "mock".to_string(),
        model: "mock-model".to_string(),
        response_model: None,
        usage: Default::default(),
        stop_reason: pi_ai::StopReason::Stop,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 0,
    }))];
    let body = build_messages_request_with_compat(&req, &[], None, &AnthropicCompat::default());
    assert_eq!(body["messages"][0]["content"][0]["type"], "text");
    let mut compat = AnthropicCompat::default();
    compat.apply_overrides(&serde_json::json!({"allowEmptySignature": true}));
    let body = build_messages_request_with_compat(&req, &[], None, &compat);
    assert_eq!(
        body["messages"][0]["content"][0],
        serde_json::json!({"type":"thinking","thinking":"想法","signature":""})
    );
}

#[test]
fn force_adaptive_thinking_switches_shape_and_suppresses_interleaved_beta() {
    let mut compat = AnthropicCompat::default();
    compat.apply_overrides(&serde_json::json!({"forceAdaptiveThinking": true}));
    let req = request(Some(ThinkingConfig::Enabled {
        budget_tokens: Some(1024),
        display: Some("summarized"),
    }));
    let body = build_messages_request_with_compat(&req, &[], req.thinking, &compat);
    assert_eq!(body["thinking"]["type"], "adaptive");
    assert_eq!(body["thinking"]["display"], "summarized");
    assert_eq!(body["output_config"]["effort"], "high");
    assert!(body["thinking"].get("budget_tokens").is_none());
    let beta = beta_features_with_compat(&req, &[], &compat);
    assert!(!beta.contains(&"interleaved-thinking-2025-05-14".to_string()));
}
