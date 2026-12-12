//! F267：纯文本模型不能收到 image_url / image 块。
//!
//! 真机：`deepseek-v4-flash is not a multimodal model` 400，来自
//! `context.rs` 对 toolResult/用户图片无条件生成图片块。模型能力来自
//! `ResolvedModel.input_supported`，必须传进 `Context.supports_images`。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::context::Context;
use pi_ai::message::{Message, ToolResultContent, UserContent};
use pi_ai::types::Content;

fn image() -> Content {
    Content::Image {
        data: "aGVsbG8=".to_string(),
        mime_type: "image/png".to_string(),
        extra: serde_json::Map::new(),
    }
}

fn text_only_context() -> Context {
    let mut context = Context::from_messages(
        None,
        &[Message::User {
            content: UserContent::Blocks(vec![image()]),
            timestamp: 0,
            extra: serde_json::Map::new(),
        }],
    );
    context.supports_images = false;
    context
}

#[test]
fn text_only_model_gets_no_openai_image_url() {
    let messages = text_only_context().to_openai_messages();
    let text = serde_json::to_string(&messages).expect("序列化");
    assert!(!text.contains("image_url"), "{text}");
    // 字面量照 ref `transform-messages.ts:12`（旧文案是 pi-rs 自己编的，已纠正）。
    assert!(
        text.contains("(image omitted: model does not support images)"),
        "{text}"
    );
}

#[test]
fn text_only_model_gets_no_anthropic_image() {
    let messages = text_only_context().to_anthropic_messages();
    let text = serde_json::to_string(&messages).expect("序列化");
    assert!(!text.contains("\"image\""), "{text}");
    assert!(
        text.contains("(image omitted: model does not support images)"),
        "{text}"
    );
}

#[test]
fn text_only_model_omits_tool_result_image() {
    let mut context = Context::from_messages(
        None,
        &[Message::ToolResult {
            tool_call_id: "call_1".to_string(),
            tool_name: "read".to_string(),
            content: vec![ToolResultContent::Image {
                data: "aGVsbG8=".to_string(),
                mime_type: "image/png".to_string(),
                extra: serde_json::Map::new(),
            }],
            is_error: false,
            timestamp: 0,
            extra: serde_json::Map::new(),
        }],
    );
    context.supports_images = false;
    let openai = serde_json::to_string(&context.to_openai_messages()).expect("序列化");
    assert!(!openai.contains("image_url"), "{openai}");
    // 工具结果里的图片用**另一句**占位（ref `transform-messages.ts:13`）。
    assert!(
        openai.contains("(tool image omitted: model does not support images)"),
        "{openai}"
    );
    let anthropic = serde_json::to_string(&context.to_anthropic_messages()).expect("序列化");
    assert!(!anthropic.contains("\"image\""), "{anthropic}");
    assert!(
        anthropic.contains("(tool image omitted: model does not support images)"),
        "{anthropic}"
    );
}

#[test]
fn image_capable_model_still_gets_images() {
    let mut context = text_only_context();
    context.supports_images = true;
    let openai = serde_json::to_string(&context.to_openai_messages()).expect("序列化");
    assert!(openai.contains("image_url"), "{openai}");
    let anthropic = serde_json::to_string(&context.to_anthropic_messages()).expect("序列化");
    assert!(anthropic.contains("\"image\""), "{anthropic}");
}
