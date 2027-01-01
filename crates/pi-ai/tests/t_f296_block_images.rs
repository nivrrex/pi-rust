//! F296：`settings.images.blockImages`（ref `sdk.ts:266-300` 的
//! `convertToLlmWithBlockImages`）——user / toolResult 里的图片换成文本占位，
//! 相邻占位去重；assistant 等其它角色不受影响。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::message::{block_images_in_llm, Content, Message, ToolResultContent, UserContent};

fn image_content() -> Content {
    Content::Image {
        data: "AAAA".to_string(),
        mime_type: "image/png".to_string(),
        extra: serde_json::Map::new(),
    }
}

fn text_content(text: &str) -> Content {
    Content::Text {
        text: text.to_string(),
        text_signature: None,
    }
}

#[test]
fn user_images_become_a_single_placeholder_text() {
    let messages = vec![Message::User {
        content: UserContent::Blocks(vec![
            image_content(),
            image_content(),
            text_content("后面还有字"),
        ]),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }];
    let blocked = block_images_in_llm(messages);
    let Message::User {
        content: UserContent::Blocks(blocks),
        ..
    } = &blocked[0]
    else {
        panic!("应仍是块形态的 user 消息");
    };
    assert_eq!(blocks.len(), 2, "相邻占位只留一个：{blocks:?}");
    assert!(
        matches!(&blocks[0], Content::Text { text, .. } if text == "Image reading is disabled.")
    );
    assert!(matches!(&blocks[1], Content::Text { text, .. } if text == "后面还有字"));
}

#[test]
fn tool_result_images_are_replaced_too() {
    let messages = vec![Message::ToolResult {
        tool_call_id: "t1".to_string(),
        tool_name: "read".to_string(),
        content: vec![
            ToolResultContent::Text {
                text: "Read image file [image/png]".to_string(),
                extra: serde_json::Map::new(),
            },
            ToolResultContent::Image {
                data: "AAAA".to_string(),
                mime_type: "image/png".to_string(),
                extra: serde_json::Map::new(),
            },
        ],
        is_error: false,
        timestamp: 0,
        extra: serde_json::Map::new(),
    }];
    let blocked = block_images_in_llm(messages);
    let Message::ToolResult { content, .. } = &blocked[0] else {
        panic!("应仍是 toolResult");
    };
    assert_eq!(content.len(), 2);
    assert!(matches!(
        &content[1],
        ToolResultContent::Text { text, .. } if text == "Image reading is disabled."
    ));
}

#[test]
fn assistant_messages_are_untouched() {
    let assistant = pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        content: vec![image_content()],
        api: "openai-completions".to_string(),
        provider: "mock".to_string(),
        model: "mock-model".to_string(),
        response_model: None,
        usage: pi_ai::Usage {
            input: 0,
            output: 0,
            cache_read: 0,
            cache_write: 0,
            cache_write_1h: None,
            reasoning: None,
            total_tokens: 0,
            cost: pi_ai::Cost {
                input: 0.0,
                output: 0.0,
                cache_read: 0.0,
                cache_write: 0.0,
                total: 0.0,
            },
        },
        stop_reason: pi_ai::StopReason::Stop,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 0,
    };
    let messages = vec![Message::Assistant(Box::new(assistant.clone()))];
    let blocked = block_images_in_llm(messages);
    assert_eq!(blocked.len(), 1);
    let Message::Assistant(message) = &blocked[0] else {
        panic!("应仍是 assistant");
    };
    assert_eq!(message.content.len(), 1, "assistant 的图片块不该被替换");
    assert!(matches!(message.content[0], Content::Image { .. }));
}

#[test]
fn messages_without_images_are_returned_as_is() {
    let messages = vec![Message::User {
        content: UserContent::Text("纯文本".to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }];
    let blocked = block_images_in_llm(messages.clone());
    assert_eq!(blocked, messages);
}
