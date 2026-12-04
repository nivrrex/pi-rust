//! F256：正文 XML 工具调用恢复（上游 0.87.1 未实现，审计补丁的 Rust 移植）。
//!
//! 上游只在 `openai-completions` 的 `stop` 且无原生 `toolCall` 时恢复**完整**的
//! `<invoke name="...">`；代码块、未知工具、畸形参数、截断标签一律保持原文（fail-closed）。

use pi_ai::decoder::StreamDecoder;
use pi_ai::openai::ToolSpec;
use pi_ai::{Content, Rates, StopReason};

fn sse(chunks: &[&str]) -> String {
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(chunk);
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    body
}

fn text_chunk(text: &str) -> String {
    serde_json::json!({
        "id": "xml-1",
        "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
    })
    .to_string()
}

fn stop_chunk() -> String {
    serde_json::json!({
        "id": "xml-1",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
    })
    .to_string()
}

fn bash_tool() -> ToolSpec {
    ToolSpec {
        name: "bash".to_string(),
        description: "run".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "required": ["command"],
            "properties": {"command": {"type": "string"}}
        }),
    }
}

fn decode_with_tools(text: &str, tools: Vec<ToolSpec>) -> pi_ai::AssistantMessage {
    let body = sse(&[&text_chunk(text), &stop_chunk()]);
    let mut decoder = StreamDecoder::new("openai-completions", "mock", "mock-model", Rates::zero())
        .expect("解码器可创建")
        .with_tools(tools);
    for event in body.split("\n\n") {
        let event = event.trim();
        if !event.is_empty() {
            decoder
                .push(format!("{event}\n\n").as_bytes())
                .expect("解码");
        }
    }
    decoder.finish().expect("收尾");
    decoder.final_message()
}

#[test]
fn complete_invoke_becomes_a_tool_call() {
    let message = decode_with_tools(
        r#"<invoke name="bash"><parameter name="command">echo XML_TOOL_OK</parameter></invoke>"#,
        vec![bash_tool()],
    );
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    let call = message
        .content
        .iter()
        .find_map(|block| match block {
            Content::ToolCall {
                name, arguments, ..
            } => Some((name, arguments)),
            _ => None,
        })
        .expect("应恢复出 toolCall");
    assert_eq!(call.0, "bash");
    assert_eq!(call.1["command"], serde_json::json!("echo XML_TOOL_OK"));
}

#[test]
fn invoke_inside_a_code_fence_stays_text() {
    let message = decode_with_tools(
        "```xml\n<invoke name=\"bash\"><parameter name=\"command\">echo BAD</parameter></invoke>\n```",
        vec![bash_tool()],
    );
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert!(!message
        .content
        .iter()
        .any(|block| matches!(block, Content::ToolCall { .. })));
}

#[test]
fn unknown_tool_stays_text() {
    let message = decode_with_tools(
        r#"<invoke name="rm_rf"><parameter name="path">/</parameter></invoke>"#,
        vec![bash_tool()],
    );
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert!(!message
        .content
        .iter()
        .any(|block| matches!(block, Content::ToolCall { .. })));
}

#[test]
fn malformed_json_object_parameter_stays_text() {
    let tool = ToolSpec {
        name: "write".to_string(),
        description: "write".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"payload": {"type": "object"}}
        }),
    };
    let message = decode_with_tools(
        r#"<invoke name="write"><parameter name="payload">{not json}</parameter></invoke>"#,
        vec![tool],
    );
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert!(!message
        .content
        .iter()
        .any(|block| matches!(block, Content::ToolCall { .. })));
}

#[test]
fn native_tool_call_is_never_rewritten() {
    let tool_call = serde_json::json!({
        "id": "xml-1",
        "choices": [{
            "index": 0,
            "delta": {"tool_calls": [{"index": 0, "id": "call_native", "function": {"name": "bash", "arguments": "{\"command\":\"echo native\"}"}}]},
            "finish_reason": null
        }]
    })
    .to_string();
    let body = sse(&[&tool_call, &stop_chunk()]);
    let mut decoder = StreamDecoder::new("openai-completions", "mock", "mock-model", Rates::zero())
        .expect("解码器可创建")
        .with_tools(vec![bash_tool()]);
    for event in body.split("\n\n") {
        let event = event.trim();
        if !event.is_empty() {
            decoder
                .push(format!("{event}\n\n").as_bytes())
                .expect("解码");
        }
    }
    decoder.finish().expect("收尾");
    let message = decoder.final_message();
    let calls: Vec<_> = message
        .content
        .iter()
        .filter_map(|block| match block {
            Content::ToolCall { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(calls, vec!["call_native"]);
}

#[test]
fn dsml_prefixed_tags_are_recovered() {
    let marker = "\u{FF5C}DSML\u{FF5C}";
    let text = format!(
        "<{marker}invoke name=\"bash\"><{marker}parameter name=\"command\">echo DSML_OK</{marker}parameter></{marker}invoke>"
    );
    let message = decode_with_tools(&text, vec![bash_tool()]);
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    let command = message.content.iter().find_map(|block| match block {
        Content::ToolCall { arguments, .. } => arguments.get("command").cloned(),
        _ => None,
    });
    assert_eq!(command, Some(serde_json::json!("echo DSML_OK")));
}

#[test]
fn truncated_invoke_stays_text() {
    let message = decode_with_tools(
        r#"<invoke name="bash"><parameter name="command">echo CUT"#,
        vec![bash_tool()],
    );
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert!(!message
        .content
        .iter()
        .any(|block| matches!(block, Content::ToolCall { .. })));
}

#[test]
fn surrounding_text_is_preserved_around_the_call() {
    let message = decode_with_tools(
        "先执行：<invoke name=\"bash\"><parameter name=\"command\">echo A</parameter></invoke>\n完成",
        vec![bash_tool()],
    );
    let texts: Vec<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let joined = texts.join("\n");
    assert!(joined.contains("先执行："), "{joined}");
    assert!(joined.contains("完成"), "{joined}");
    assert!(!joined.contains("<invoke"), "{joined}");
}
