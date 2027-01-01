//! BoundaryState 的 contextEntries / messageEntryId / toolResultEntryIds 回归。
//!
//! ref `types.ts:797-856`：`contextEntries` 是 ProjectedSessionEntry（含 sourceEntry），
//! `messageEntryId`/`toolResultEntryIds` 必须指向已落盘条目；`pi-handoff-gate` 依赖
//! 从 contextEntries 最后一条 `model_change` 取模型 id。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};

fn node_path() -> Option<PathBuf> {
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn install(agent: &Path, fixture: &str) {
    let dir = agent.join("extensions/boundary-context");
    std::fs::create_dir_all(&dir).expect("建目录");
    let body = std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures").join(fixture))
        .expect("读 fixture");
    std::fs::write(dir.join("index.mjs"), body).expect("写扩展");
}

#[test]
fn boundary_events_expose_projected_entries_and_entry_ids() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let sessions = tmp.path().join("sessions");
    let cwd = tmp.path().join("work");
    for dir in [&agent, &sessions, &cwd] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    install(&agent, "boundary-context-ext.mjs");
    let log = tmp.path().join("boundary.log");
    std::env::set_var("PI_BOUNDARY_LOG", &log);
    std::env::set_var("PI_CODING_AGENT_DIR", &agent);
    std::env::set_var("PI_NODE", node);
    pi_cli::ext_tools::configure_ctx(&cwd, "print", false);
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    let _ = pi_cli::ext_tools::reload_host(&agent, &cwd);

    let mut writer =
        pi_cli::session_writer::SessionWriter::create(&sessions, &cwd, "probe", "model-A", "off")
            .expect("建会话");
    let user: pi_ai::message::Message = serde_json::from_value(serde_json::json!({
        "role": "user",
        "content": "hi",
        "timestamp": 0
    }))
    .expect("user");
    writer.append_message(&user).expect("写 user");
    let assistant: pi_ai::message::Message = serde_json::from_value(serde_json::json!({
        "role": "assistant",
        "content": [{"type": "text", "text": "ok"}],
        "api": "openai-completions",
        "provider": "probe",
        "model": "model-A",
        "usage": {
            "input": 0,
            "output": 0,
            "cacheRead": 0,
            "cacheWrite": 0,
            "totalTokens": 0,
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
        },
        "stopReason": "toolUse",
        "timestamp": 0
    }))
    .expect("assistant");
    let assistant_id = writer
        .append_message_entry_id(&assistant)
        .expect("写 assistant");
    let tool_result: pi_ai::message::Message = serde_json::from_value(serde_json::json!({
        "role": "toolResult",
        "toolCallId": "call-1",
        "toolName": "read",
        "content": [{"type": "text", "text": "tool output"}],
        "isError": false,
        "timestamp": 0
    }))
    .expect("tool result");
    let tool_result_id = writer
        .append_message_entry_id(&tool_result)
        .expect("写 tool result");
    pi_cli::ext_tools::set_session_file(writer.path());

    let turn = pi_cli::ext_tools::emit_turn_end_boundary(
        &assistant,
        std::slice::from_ref(&tool_result),
        1,
    );
    assert!(!turn.continue_run);
    let _ = pi_cli::ext_tools::emit_agent_before_settle_with_messages(
        "completed",
        &[user, assistant, tool_result],
    );
    let observed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&log).expect("读 log")).expect("JSON");
    let turn = &observed["turn"];
    assert_eq!(turn["messageEntryId"], assistant_id);
    assert_eq!(turn["toolResultEntryIds"][0], tool_result_id);
    assert_eq!(turn["model"], "model-A");
    assert!(turn["entries"].as_u64().unwrap_or(0) >= 4);
    assert!(turn["contextMessages"].as_u64().unwrap_or(0) >= 2);
    let settle = &observed["settle"];
    assert_eq!(settle["model"], "model-A");
    assert!(settle["entries"].as_u64().unwrap_or(0) >= 4);
    assert_eq!(settle["llmMessages"], 3);
}
