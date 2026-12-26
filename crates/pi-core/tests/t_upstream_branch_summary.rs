//! 上游 v1.11 回移：分支摘要条目准备（context_edit 生效、预算、文件清单）。
use pi_core::agent::branch_summary::{
    build_branch_summary_prompt, format_branch_summary, prepare_branch_entries,
};
use pi_core::session::SessionEntry;

fn entry(value: serde_json::Value) -> SessionEntry {
    serde_json::from_value(value).expect("entry")
}

fn user(id: &str, parent: Option<&str>, text: &str) -> SessionEntry {
    entry(serde_json::json!({
        "type": "message", "id": id, "parentId": parent, "timestamp": "t",
        "message": {"role": "user", "timestamp": 0, "content": text}
    }))
}

fn assistant(id: &str, parent: Option<&str>, text: &str) -> SessionEntry {
    entry(serde_json::json!({
        "type": "message", "id": id, "parentId": parent, "timestamp": "t",
        "message": {
            "role": "assistant", "timestamp": 0, "api": "openai-completions",
            "provider": "p", "model": "m",
            "content": [{"type": "text", "text": text}],
            "usage": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop"
        }
    }))
}

fn edit_null(id: &str, parent: Option<&str>, target: &str) -> SessionEntry {
    entry(serde_json::json!({
        "type": "context_edit", "id": id, "parentId": parent, "timestamp": "t",
        "targetId": target, "replacement": null
    }))
}

fn edit_replace(id: &str, parent: Option<&str>, target: &str, text: &str) -> SessionEntry {
    entry(serde_json::json!({
        "type": "context_edit", "id": id, "parentId": parent, "timestamp": "t",
        "targetId": target, "replacement": {"content": text}
    }))
}

#[test]
fn context_edits_apply_to_branch_summary_input() {
    let entries = vec![
        user("u1", None, "secret old text"),
        assistant("a1", Some("u1"), "answer"),
        edit_null("e1", Some("a1"), "u1"),
        user("u2", Some("e1"), "kept text"),
        edit_replace("e2", Some("u2"), "u2", "replacement text"),
    ];
    let prepared = prepare_branch_entries(&entries, 0).expect("prepare");
    let texts: Vec<String> = prepared
        .messages
        .iter()
        .map(|message| match message {
            pi_ai::message::Message::User { content, .. } => format!("{content:?}"),
            pi_ai::message::Message::Assistant(assistant) => format!("{:?}", assistant.content),
            other => format!("{other:?}"),
        })
        .collect();
    let joined = texts.join("\n");
    assert!(
        !joined.contains("secret old text"),
        "删除的条目不应进入摘要：{joined}"
    );
    assert!(
        joined.contains("replacement text"),
        "替换内容应进入摘要：{joined}"
    );
    assert!(joined.contains("answer"), "未编辑条目应保留：{joined}");

    let prompt = build_branch_summary_prompt(&entries, 0, None, false).expect("prompt");
    let prompt_text = prompt.prompt_text.expect("非空分支应有 prompt");
    assert!(prompt_text.starts_with("<conversation>\n"));
    assert!(!prompt_text.contains("secret old text"));
    assert!(prompt_text.contains("replacement text"));
}

#[test]
fn branch_summary_respects_token_budget_and_custom_instructions() {
    let entries = vec![
        user("u1", None, "first old message"),
        assistant("a1", Some("u1"), &"x".repeat(400)),
        user("u2", Some("a1"), "newest message"),
    ];
    let full = prepare_branch_entries(&entries, 0).expect("full");
    assert_eq!(full.messages.len(), 3);
    let small = prepare_branch_entries(&entries, 20).expect("small");
    assert!(
        small.messages.len() < full.messages.len(),
        "预算应裁剪旧消息：{} vs {}",
        small.messages.len(),
        full.messages.len()
    );
    assert!(
        format!("{:?}", small.messages.last()).contains("newest message"),
        "应保留最新消息"
    );

    let prompt =
        build_branch_summary_prompt(&entries, 0, Some("focus on files"), false).expect("prompt");
    let text = prompt.prompt_text.expect("prompt");
    assert!(text.contains("Additional focus: focus on files"));
    let replaced =
        build_branch_summary_prompt(&entries, 0, Some("custom only"), true).expect("prompt");
    let text = replaced.prompt_text.expect("prompt");
    assert!(text.ends_with("custom only"));
    assert!(!text.contains("Create a structured summary"));
}

#[test]
fn branch_summary_format_prepends_preamble_and_file_operations() {
    let summary = format_branch_summary("body", &["a.rs".to_string()], &["b.rs".to_string()]);
    assert!(summary.starts_with("The user explored a different conversation branch"));
    assert!(summary.contains("body"));
    assert!(summary.contains("<read-files>\na.rs\n</read-files>"));
    assert!(summary.contains("<modified-files>\nb.rs\n</modified-files>"));
}
