//! F319：消息转换与 ref `ai/src/api/transform-messages.ts` 逐字段一致。
//!
//! 期望由 `tools/oracle/parity/ts-messages.mjs` 用 node 直接跑 ref 的 TS 生成
//! （`fixtures/parity-messages/cases.json`）。
//!
//! 只比"与模型无关"的那一半：pi-rs 的 `transform_messages` 不接收 model，
//! 非视觉模型的图片降级由 `block_images_in_llm` 单独负责（已有独立用例）。
//! 合成出来的 toolResult（`No result provided`）带 `Date.now()`，比较时把 timestamp 归一。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use pi_ai::message::Message;
use serde_json::Value;

mod common;

fn text(value: &str) -> common::Block {
    common::Block::Text {
        text: value.to_string(),
    }
}

fn cases() -> Vec<Value> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/parity-messages/cases.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("有夹具")).expect("JSON")
}

/// 与模型相关的用例（pi-rs 在别处处理：图片降级 / 换模型后的 thinking 转文本）。
const MODEL_DEPENDENT: &[&str] = &[
    "non-vision-user-image",
    "non-vision-tool-image",
    "thinking-replay-other-model",
];

fn normalize(mut value: Value) -> Value {
    let items = value.as_array_mut().expect("数组");
    for item in items.iter_mut() {
        let is_synthetic_result =
            item["role"] == "toolResult" && item["content"][0]["text"] == "No result provided";
        if is_synthetic_result {
            item["timestamp"] = Value::from(0);
        }
    }
    value
}

#[test]
fn transform_messages_matches_the_typescript_oracle() {
    let all = cases();
    assert!(all.len() >= 13, "夹具数量应 >= 13，实际 {}", all.len());
    let mut checked = 0usize;
    let mut mismatched: Vec<String> = Vec::new();
    for case in all {
        let name = case["name"].as_str().expect("name");
        if MODEL_DEPENDENT.contains(&name) {
            continue;
        }
        let input: Vec<Message> =
            serde_json::from_value(case["input"].clone()).expect("输入可反序列化");
        let actual = pi_ai::message::transform_messages(&input);
        let actual_value = serde_json::to_value(&actual).expect("可序列化");
        let expected = normalize(case["output"].clone());
        let observed = normalize(actual_value);
        checked += 1;
        if observed != expected {
            mismatched.push(format!(
                "--- {name}\n  TS: {}\n  RS: {}",
                serde_json::to_string(&expected).expect("JSON"),
                serde_json::to_string(&observed).expect("JSON")
            ));
        }
    }
    assert!(checked >= 10, "至少比对 10 个用例，实际 {checked}");
    assert!(
        mismatched.is_empty(),
        "{} / {checked} 个消息转换用例不一致：\n{}",
        mismatched.len(),
        mismatched.join("\n")
    );
}

/// 非视觉模型的图片占位文案与去重（ref `transform-messages.ts:12-33`）。
///
/// 这些形态由 `Context` 的请求体构造负责（pi-rs 的 `transform_messages` 不接 model），
/// 所以在这里直接断言产出的请求体。
#[test]
fn unsupported_images_use_the_typescript_placeholders() {
    let mut context = common::ctx_msgs(
        Some("sys".to_string()),
        vec![common::ContextMessage {
            role: common::Role::User,
            content: vec![
                text("look"),
                common::Block::Image {
                    media_type: "image/png".to_string(),
                    data: "AAA".to_string(),
                },
                common::Block::Image {
                    media_type: "image/png".to_string(),
                    data: "BBB".to_string(),
                },
            ],
            stop_reason: None,
        }],
    );
    context.supports_images = false;
    let messages = context.to_openai_messages();
    // `messages[0]` 是 system（字符串 content），user 在第二条。
    let blocks = messages[1]["content"].as_array().expect("数组");
    let placeholders: Vec<&str> = blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .filter(|text| text.contains("image omitted"))
        .collect();
    assert_eq!(
        placeholders,
        vec!["(image omitted: model does not support images)"],
        "两张相邻图片只留一份占位文本（ref replaceImagesWithPlaceholder）"
    );
}
