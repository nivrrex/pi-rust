//! 跨模型 thinking 转换（ref `transform-messages.ts:95-115`）。
use pi_ai::message::{transform_messages_for_model, Message, UserContent};
use pi_ai::{AssistantMessage, Content, Context, ProviderRequest, StopReason, Usage};

fn assistant(provider: &str, api: &str, model: &str, content: Vec<Content>) -> Message {
    Message::Assistant(Box::new(AssistantMessage {
        role: "assistant".to_string(),
        content,
        api: api.to_string(),
        provider: provider.to_string(),
        model: model.to_string(),
        response_model: None,
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 0,
    }))
}

fn user(text: &str) -> Message {
    Message::User {
        content: UserContent::Text(text.to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }
}

#[test]
fn same_model_keeps_thinking_and_signatures() {
    let messages = vec![
        user("q"),
        assistant(
            "anthropic",
            "anthropic-messages",
            "claude",
            vec![
                Content::Thinking {
                    thinking: "plan".to_string(),
                    thinking_signature: Some("sig".to_string()),
                    redacted: None,
                },
                Content::Text {
                    text: "answer".to_string(),
                    text_signature: Some("text-sig".to_string()),
                },
            ],
        ),
    ];
    let transformed =
        transform_messages_for_model(&messages, "anthropic", "anthropic-messages", "claude");
    assert_eq!(transformed, messages);
}

#[test]
fn cross_model_downgrades_thinking_and_clears_signatures() {
    let messages = vec![
        user("q"),
        assistant(
            "anthropic",
            "anthropic-messages",
            "claude",
            vec![
                Content::Thinking {
                    thinking: "visible plan".to_string(),
                    thinking_signature: Some("sig".to_string()),
                    redacted: None,
                },
                Content::Thinking {
                    thinking: "secret".to_string(),
                    thinking_signature: None,
                    redacted: Some(true),
                },
                Content::Thinking {
                    thinking: "   ".to_string(),
                    thinking_signature: Some("empty".to_string()),
                    redacted: None,
                },
                Content::ToolCall {
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                    arguments: serde_json::Map::new(),
                    thought_signature: Some("thought".to_string()),
                },
            ],
        ),
    ];
    let transformed =
        transform_messages_for_model(&messages, "openai", "openai-completions", "gpt");
    let Message::Assistant(assistant) = &transformed[1] else {
        panic!("应保留 assistant");
    };
    assert_eq!(
        assistant.content.len(),
        2,
        "只应保留可见 planning 文本与工具调用"
    );
    assert_eq!(
        assistant.content[0],
        Content::Text {
            text: "visible plan".to_string(),
            text_signature: None,
        }
    );
    let Content::ToolCall {
        thought_signature, ..
    } = &assistant.content[1]
    else {
        panic!("工具调用应保留");
    };
    assert_eq!(thought_signature, &None);
}

#[test]
fn anthropic_request_drops_cross_model_redacted_and_keeps_same_model() {
    let request_for = |provider: &str, model: &str| {
        let context = Context {
            messages: vec![
                user("q"),
                assistant(
                    "anthropic",
                    "anthropic-messages",
                    "claude-old",
                    vec![
                        Content::Thinking {
                            thinking: "old plan".to_string(),
                            thinking_signature: Some("old-sig".to_string()),
                            redacted: Some(true),
                        },
                        Content::Text {
                            text: "old answer".to_string(),
                            text_signature: None,
                        },
                    ],
                ),
            ],
            ..Context::default()
        };
        let compat = pi_ai::compat::AnthropicCompat::default();
        pi_ai::anthropic::build_messages_request_with_tools_and_compat_for_provider(
            &ProviderRequest {
                model: model.to_string(),
                context,
                max_completion_tokens: 1024,
                tools: Vec::new(),
                thinking: None,
                headers: Vec::new(),
                session_id: None,
                cache_retention: pi_ai::compat::CacheRetention::Short,
            },
            None,
            &compat,
            Some(provider),
        )
    };
    let other = request_for("anthropic", "claude-new");
    let assistant = &other["messages"][1];
    assert!(
        assistant["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().all(|block| block["type"] != "thinking")),
        "跨模型不应重放 redacted thinking：{assistant}"
    );
    let same = request_for("anthropic", "claude-old");
    assert!(
        same["messages"][1]["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "thinking")),
        "同模型应保留 thinking：{}",
        same["messages"][1]
    );
}
