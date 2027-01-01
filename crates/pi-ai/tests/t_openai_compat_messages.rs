//! OpenAI Chat Completions 消息转换的 compat 行为（ref `openai-completions.ts:1229-1465`）。
//! 覆盖 requiresAssistantAfterToolResult / requiresToolResultName /
//! requiresThinkingAsText / requiresReasoningContentOnAssistantMessages、
//! 工具结果空文案、连续 toolResult 图片合并与不支持图片的降级。
use pi_ai::compat::OpenAiCompat;
use pi_ai::context::Context;
use pi_ai::message::{Message, ToolResultContent, UserContent};
use pi_ai::{Content, StopReason, Usage};

fn assistant(content: Vec<Content>) -> Message {
    Message::Assistant(Box::new(pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        content,
        api: "openai-completions".to_string(),
        provider: "mock".to_string(),
        model: "mock-model".to_string(),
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

fn tool_result(id: &str, name: &str, content: Vec<ToolResultContent>) -> Message {
    Message::ToolResult {
        tool_call_id: id.to_string(),
        tool_name: name.to_string(),
        content,
        is_error: false,
        timestamp: 0,
        extra: serde_json::Map::new(),
    }
}

fn tool_text(text: &str) -> ToolResultContent {
    ToolResultContent::Text {
        text: text.to_string(),
        extra: serde_json::Map::new(),
    }
}

fn tool_image() -> ToolResultContent {
    ToolResultContent::Image {
        data: "aGVsbG8=".to_string(),
        mime_type: "image/png".to_string(),
        extra: serde_json::Map::new(),
    }
}

fn conv(messages: Vec<Message>, compat: &OpenAiCompat) -> Vec<serde_json::Value> {
    let mut context = Context::from_messages(Some("sys".to_string()), &messages);
    context.supports_images = true;
    context.to_openai_messages_with_compat("mock", compat)
}

#[test]
fn assistant_after_tool_result_inserts_bridge_and_uses_empty_content() {
    let mut compat = OpenAiCompat::default();
    compat.apply_overrides(&serde_json::json!({"requiresAssistantAfterToolResult": true}));
    let messages = vec![
        assistant(vec![Content::ToolCall {
            id: "c1".to_string(),
            name: "bash".to_string(),
            arguments: serde_json::Map::new(),
            thought_signature: None,
        }]),
        tool_result("c1", "bash", vec![tool_text("ok")]),
        user("next"),
    ];
    let out = conv(messages.clone(), &compat);
    // system, assistant, tool, synthetic assistant, user
    assert_eq!(out.len(), 5, "{out:#?}");
    assert_eq!(out[1]["role"], "assistant");
    assert_eq!(out[1]["content"], "", "flag 打开时空文本用空串而非 null");
    assert_eq!(out[2]["role"], "tool");
    assert_eq!(out[3]["role"], "assistant");
    assert_eq!(out[3]["content"], "I have processed the tool results.");
    assert_eq!(out[4]["role"], "user");
    // 默认关闭：不插桥，assistant content 为 null。
    let out = conv(messages, &OpenAiCompat::default());
    assert_eq!(out.len(), 4, "{out:#?}");
    assert!(out[1]["content"].is_null());
}

#[test]
fn tool_result_name_and_empty_placeholder_follow_compat() {
    let mut compat = OpenAiCompat::default();
    compat.apply_overrides(&serde_json::json!({"requiresToolResultName": true}));
    let out = conv(
        vec![
            tool_result("c1", "bash", vec![]),
            tool_result("c2", "read", vec![]),
        ],
        &compat,
    );
    assert_eq!(out[1]["content"], "(no tool output)");
    assert_eq!(out[1]["name"], "bash");
    assert_eq!(out[2]["name"], "read");
    let out = conv(
        vec![tool_result("c1", "bash", vec![tool_text("ok")])],
        &OpenAiCompat::default(),
    );
    assert!(out[1].get("name").is_none(), "{out:#?}");
}

#[test]
fn thinking_as_text_and_reasoning_content_follow_compat() {
    let mut compat = OpenAiCompat::default();
    compat.apply_overrides(&serde_json::json!({
        "requiresThinkingAsText": true,
        "requiresReasoningContentOnAssistantMessages": true
    }));
    let mut context = Context::from_messages(
        Some("sys".to_string()),
        &[assistant(vec![
            Content::Thinking {
                thinking: "先想".to_string(),
                thinking_signature: None,
                redacted: None,
            },
            Content::Text {
                text: "答案".to_string(),
                text_signature: None,
            },
        ])],
    );
    context.reasoning_model = true;
    let out = context.to_openai_messages_with_compat("mock", &compat);
    assert_eq!(out.len(), 2, "{out:#?}");
    let assistant_message = &out[1];
    assert_eq!(
        assistant_message["content"],
        serde_json::json!([
            {"type": "text", "text": "先想"},
            {"type": "text", "text": "答案"}
        ])
    );
    // requiresReasoningContentOnAssistantMessages 要求字段始终存在：没有 reasoning 内容时补空串。
    assert_eq!(assistant_message["reasoning_content"], "");
    let mut only_text_compat = OpenAiCompat::default();
    only_text_compat.apply_overrides(&serde_json::json!({"requiresThinkingAsText": true}));
    let out = context.to_openai_messages_with_compat("mock", &only_text_compat);
    assert_eq!(out[1]["content"][0]["text"], "先想");
    assert!(out[1].get("reasoning_content").is_none(), "{:#?}", out[1]);

    let mut plain = Context::from_messages(
        Some("sys".to_string()),
        &[assistant(vec![Content::Text {
            text: "hi".to_string(),
            text_signature: None,
        }])],
    );
    plain.reasoning_model = true;
    let out = plain.to_openai_messages_with_compat("mock", &compat);
    assert_eq!(out[1]["reasoning_content"], "");
    plain.reasoning_model = false;
    let out = plain.to_openai_messages_with_compat("mock", &compat);
    assert!(out[1].get("reasoning_content").is_none(), "{out:#?}");
}

#[test]
fn consecutive_tool_result_images_are_grouped_after_all_tool_messages() {
    let mut compat = OpenAiCompat::default();
    compat.apply_overrides(&serde_json::json!({"requiresAssistantAfterToolResult": true}));
    let messages = vec![
        tool_result("c1", "read", vec![tool_text("first"), tool_image()]),
        tool_result("c2", "read", vec![tool_image()]),
    ];
    let out = conv(messages, &compat);
    // system, tool c1, tool c2, synthetic assistant, user(images)
    assert_eq!(out.len(), 5, "{out:#?}");
    assert_eq!(out[1]["role"], "tool");
    assert_eq!(out[1]["content"], "first");
    assert_eq!(out[2]["role"], "tool");
    assert_eq!(out[2]["content"], "(see attached image)");
    assert_eq!(out[3]["role"], "assistant");
    let blocks = out[4]["content"].as_array().expect("user content 数组");
    assert_eq!(blocks[0]["text"], "Attached image(s) from tool result:");
    assert_eq!(
        blocks
            .iter()
            .filter(|block| block["type"] == "image_url")
            .count(),
        2,
        "{blocks:#?}"
    );
}

#[test]
fn unsupported_tool_image_is_downgraded_inside_tool_message_only() {
    let mut context = Context::from_messages(
        None,
        &[tool_result(
            "c1",
            "read",
            vec![tool_image(), tool_text("tail")],
        )],
    );
    context.supports_images = false;
    let out = context.to_openai_messages_with_compat("mock", &OpenAiCompat::default());
    assert_eq!(out.len(), 1, "{out:#?}");
    assert_eq!(out[0]["role"], "tool");
    assert_eq!(
        out[0]["content"],
        "(tool image omitted: model does not support images)\ntail"
    );
    assert!(!serde_json::to_string(&out)
        .expect("序列化")
        .contains("image_url"));
}
