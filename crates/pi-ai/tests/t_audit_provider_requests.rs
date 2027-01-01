//! 审计修复：openai-completions / responses 思考参数、缓存控制与响应流元信息。
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use pi_ai::compat::{CacheRetention, OpenAiCompat, ResponsesCompat, ThinkingFormat};
use pi_ai::context::Context;
use pi_ai::decoder::Rates;
use pi_ai::message::Message;
use pi_ai::openai::ToolSpec;
use pi_ai::provider::ProviderRequest;
use pi_ai::responses::{build_responses_request_with_compat, ResponsesClient, ResponsesDecoder};
use pi_ai::{Provider, ProviderRequest as Request, StopReason};

fn request(context: Context) -> ProviderRequest {
    ProviderRequest {
        model: "mock-model".to_string(),
        context,
        max_completion_tokens: 1024,
        tools: Vec::new(),
        thinking: None,
        headers: Vec::new(),
        session_id: None,
        cache_retention: CacheRetention::Short,
    }
}

fn context_with(level: Option<&str>, reasoning_model: bool) -> Context {
    Context {
        reasoning_model,
        reasoning_effort: level.map(str::to_string),
        ..Context::default()
    }
}

#[test]
fn openai_thinking_is_gated_and_mapped() {
    let compat = OpenAiCompat::detect("openai", "", "");
    let off_context = context_with(Some("high"), true);
    let mut compat_map = compat.clone();
    compat_map
        .thinking_level_map
        .insert("high".to_string(), Some("xhigh".to_string()));
    compat_map
        .thinking_level_map
        .insert("off".to_string(), Some("low".to_string()));
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(off_context),
        "openai",
        "",
        &compat_map,
    );
    assert_eq!(body["reasoning_effort"], "xhigh");

    let mut off = context_with(Some("off"), true);
    off.reasoning_effort = Some("off".to_string());
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(off),
        "openai",
        "",
        &compat_map,
    );
    assert_eq!(body["reasoning_effort"], "low");

    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("high"), false)),
        "openai",
        "",
        &compat_map,
    );
    assert!(
        body.get("reasoning_effort").is_none(),
        "非推理模型不下发思考参数"
    );
}

#[test]
fn chat_template_and_baseten_resolve_values() {
    let mut compat = OpenAiCompat::detect("custom", "", "");
    compat.thinking_format = ThinkingFormat::ChatTemplate;
    compat.chat_template_kwargs.insert(
        "enable_thinking".to_string(),
        serde_json::json!({"$var": "thinking.enabled"}),
    );
    compat.chat_template_kwargs.insert(
        "level".to_string(),
        serde_json::json!({"omitWhenOff": true}),
    );
    compat
        .thinking_level_map
        .insert("high".to_string(), Some("max".to_string()));
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("high"), true)),
        "custom",
        "",
        &compat,
    );
    assert_eq!(
        body["chat_template_kwargs"],
        serde_json::json!({"enable_thinking": true, "level": "max"})
    );
    let off = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("off"), true)),
        "custom",
        "",
        &compat,
    );
    assert_eq!(
        off["chat_template_kwargs"],
        serde_json::json!({"enable_thinking": false})
    );

    let mut baseten = OpenAiCompat::detect("baseten", "", "");
    baseten.thinking_format = ThinkingFormat::Baseten;
    baseten.chat_template_args.insert(
        "enable_thinking".to_string(),
        serde_json::json!({"$var": "thinking.enabled"}),
    );
    baseten
        .thinking_level_map
        .insert("off".to_string(), Some("low".to_string()));
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("off"), true)),
        "baseten",
        "",
        &baseten,
    );
    assert_eq!(
        body["chat_template_args"],
        serde_json::json!({"enable_thinking": false})
    );
    assert_eq!(body["reasoning_effort"], "low");
}

#[test]
fn openrouter_off_null_and_effort_mapping() {
    let mut compat = OpenAiCompat::detect("openrouter", "", "");
    compat.thinking_format = ThinkingFormat::OpenRouter;
    compat
        .thinking_level_map
        .insert("high".to_string(), Some("max".to_string()));
    compat.thinking_level_map.insert("off".to_string(), None);
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("off"), true)),
        "openrouter",
        "",
        &compat,
    );
    assert!(
        body.get("reasoning").is_none(),
        "off 映射为 null 时不发 reasoning"
    );
    compat.thinking_level_map.remove("off");
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("off"), true)),
        "openrouter",
        "",
        &compat,
    );
    assert_eq!(body["reasoning"], serde_json::json!({"effort": "none"}));
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &request(context_with(Some("high"), true)),
        "openrouter",
        "",
        &compat,
    );
    assert_eq!(body["reasoning"], serde_json::json!({"effort": "max"}));
}

#[test]
fn openrouter_anthropic_cache_control_applied() {
    let compat = OpenAiCompat::detect(
        "openrouter",
        "https://openrouter.ai/api/v1",
        "anthropic/claude",
    );
    assert!(compat.anthropic_cache_control);
    let mut ctx = context_with(None, false);
    ctx.system = Some("system prompt".to_string());
    ctx.cache_control_system = true;
    ctx.cache_control_last_user = true;
    ctx.messages = vec![Message::User {
        content: pi_ai::message::UserContent::Text("hello".to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }];
    let mut req = request(ctx);
    req.cache_retention = CacheRetention::Long;
    req.tools = vec![ToolSpec {
        name: "read".to_string(),
        description: "read".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
    }];
    let body = pi_ai::openai::build_chat_completions_request_with_compat(
        &req,
        "openrouter",
        "https://openrouter.ai/api/v1",
        &compat,
    );
    assert_eq!(
        body["tools"][0]["cache_control"],
        serde_json::json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        serde_json::json!({"type": "ephemeral", "ttl": "1h"})
    );
}

#[test]
fn responses_reasoning_gating_and_mapping() {
    let mut compat = ResponsesCompat::detect("openai", "");
    compat
        .thinking_level_map
        .insert("high".to_string(), Some("xhigh".to_string()));
    let body = build_responses_request_with_compat(
        &Request {
            model: "gpt".to_string(),
            context: context_with(Some("high"), true),
            ..request(Context::default())
        },
        "openai",
        &compat,
    );
    assert_eq!(body["reasoning"]["effort"], "xhigh");
    assert_eq!(
        body["include"],
        serde_json::json!(["reasoning.encrypted_content"])
    );

    let body = build_responses_request_with_compat(
        &Request {
            model: "gpt".to_string(),
            context: context_with(Some("high"), false),
            ..request(Context::default())
        },
        "openai",
        &compat,
    );
    assert!(body.get("reasoning").is_none());

    compat.thinking_level_map.insert("off".to_string(), None);
    let body = build_responses_request_with_compat(
        &Request {
            model: "gpt".to_string(),
            context: context_with(Some("off"), true),
            ..request(Context::default())
        },
        "openai",
        &compat,
    );
    assert!(body.get("reasoning").is_none(), "off 映射为 null 时不发");

    let body = build_responses_request_with_compat(
        &Request {
            model: "grok".to_string(),
            context: context_with(Some("off"), true),
            ..request(Context::default())
        },
        "xai",
        &compat,
    );
    assert!(body.get("reasoning").is_none());
    assert_eq!(
        body["include"],
        serde_json::json!(["reasoning.encrypted_content"])
    );
}

#[test]
fn responses_crlf_stream_and_decoder_cancel() {
    let mut decoder = ResponsesDecoder::new(
        "openai".to_string(),
        "openai-responses".to_string(),
        "gpt".to_string(),
        Rates::zero(),
    );
    let chunk = b"data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\"}}\r\n\r\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hi\"}\r\n\r\n";
    let events = decoder.push(chunk).expect("CRLF 事件应解析");
    assert!(events.iter().any(
        |event| matches!(event, pi_ai::AssistantEvent::TextDelta { delta, .. } if delta == "hi")
    ));

    let token = tokio_util::sync::CancellationToken::new();
    token.cancel();
    let mut cancelled = ResponsesDecoder::new(
        "openai".to_string(),
        "openai-responses".to_string(),
        "gpt".to_string(),
        Rates::zero(),
    )
    .with_cancel(token);
    assert!(cancelled.push(b"data: {}").is_err());
    assert!(cancelled.finish().is_empty());
    let message = cancelled.message();
    assert_eq!(message.stop_reason, StopReason::Aborted);
    assert_eq!(
        message.error_message.as_deref(),
        Some("Request was aborted")
    );
}

#[tokio::test]
async fn responses_stream_exposes_response_meta() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().expect("accept");
        let mut buffer = [0u8; 2048];
        let _ = socket.read(&mut buffer);
        let body = "event: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}\r\n\r\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nx-audit-header: yes\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = socket.write_all(response.as_bytes());
        let _ = socket.flush();
    });
    let client = ResponsesClient::new(format!("http://127.0.0.1:{port}"), Rates::zero());
    let mut stream = client
        .stream(Request {
            model: "mock-model".to_string(),
            context: Context::default(),
            ..request(Context::default())
        })
        .await
        .expect("应得到流");
    let meta = stream
        .response_meta()
        .expect("responses 流应带 response_meta");
    assert_eq!(meta.status, 200);
    assert!(meta
        .headers
        .iter()
        .any(|(name, value)| name == "x-audit-header" && value == "yes"));
    while futures::StreamExt::next(&mut stream).await.is_some() {}
    handle.join().expect("server thread");
}
