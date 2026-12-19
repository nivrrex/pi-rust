//! F465 / R-1 + R-2：扩展订阅 payload/mode 选项（agent_end 无 payload 快路径、lazy context）。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic"
)]

use std::path::{Path, PathBuf};

fn node_path() -> Option<PathBuf> {
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn setup(agent: &Path, log: &Path, body: &str) {
    let dir = agent.join("extensions/probe");
    std::fs::create_dir_all(&dir).expect("建扩展目录");
    let log_json = serde_json::to_string(&log.display().to_string()).expect("路径 JSON");
    let src = body.replace("__LOG__", &log_json);
    std::fs::write(dir.join("index.mjs"), src).expect("写扩展");
}

fn start_host(agent: &Path) -> Option<()> {
    let node = node_path()?;
    std::env::set_var("PI_CODING_AGENT_DIR", agent);
    std::env::set_var("PI_NODE", node);
    let cwd = std::env::current_dir().expect("cwd");
    pi_cli::ext_tools::configure_ctx(&cwd, "print", false);
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    pi_cli::ext_tools::reload_host(agent, &cwd).expect("重启宿主");
    Some(())
}

fn user_message(text: &str) -> pi_ai::message::Message {
    pi_ai::message::Message::User {
        content: pi_ai::message::UserContent::Text(text.to_string()),
        timestamp: 0,
        extra: serde_json::Map::new(),
    }
}

fn emit_agent_end(messages: Vec<pi_ai::message::Message>) {
    pi_cli::ext_tools::forward_extension_event_waited(&pi_core::agent::AgentEvent::AgentEnd {
        messages,
        will_retry: false,
    });
}

#[test]
fn agent_end_default_payload_keeps_messages() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let log = tmp.path().join("log.txt");
    std::fs::create_dir_all(&agent).expect("agent dir");
    setup(
        &agent,
        &log,
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("agent_end", (event) => {
    fs.appendFileSync(__LOG__, `keys:${Object.keys(event).sort().join(",")}\n`);
  });
}
"#,
    );
    if start_host(&agent).is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    emit_agent_end(vec![user_message("hello")]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("keys:messages,type"),
        "默认应收到 messages：{text:?}"
    );
}

#[test]
fn agent_end_payload_none_skips_messages() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let log = tmp.path().join("log.txt");
    std::fs::create_dir_all(&agent).expect("agent dir");
    setup(
        &agent,
        &log,
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("agent_end", (event) => {
    fs.appendFileSync(__LOG__, `keys:${Object.keys(event).sort().join(",")}\n`);
  }, { payload: "none" });
}
"#,
    );
    if start_host(&agent).is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    emit_agent_end(vec![user_message("hello")]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("keys:type"),
        "payload:none 不应带 messages：{text:?}"
    );
    assert!(
        !text.contains("messages"),
        "payload:none 不应含 messages：{text:?}"
    );
}

#[test]
fn agent_end_mixed_subscribers_keep_full_payload() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let log = tmp.path().join("log.txt");
    std::fs::create_dir_all(&agent).expect("agent dir");
    setup(
        &agent,
        &log,
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("agent_end", (event) => {
    fs.appendFileSync(__LOG__, `none:${Object.keys(event).sort().join(",")}\n`);
  }, { payload: "none" });
  pi.on("agent_end", (event) => {
    fs.appendFileSync(__LOG__, `full:${Object.keys(event).sort().join(",")}\n`);
  });
}
"#,
    );
    if start_host(&agent).is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    emit_agent_end(vec![user_message("hello")]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("none:messages,type") && text.contains("full:messages,type"),
        "混合订阅者时仍须完整 payload：{text:?}"
    );
}

#[test]
fn lazy_context_sends_metadata_and_fetches_text_on_demand() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let log = tmp.path().join("log.txt");
    std::fs::create_dir_all(&agent).expect("agent dir");
    setup(
        &agent,
        &log,
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("context", async (event, ctx) => {
    const meta = event.messages[0];
    const text = await ctx.getContextMessageText(meta.index);
    fs.appendFileSync(__LOG__, `mode:${event.mode}|bytes:${meta.contentBytes}|role:${meta.role}|text:${text}\n`);
    return { replacements: [{ index: meta.index, content: "REPLACED" }] };
  }, { mode: "lazy" });
}
"#,
    );
    if start_host(&agent).is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let out = pi_cli::ext_tools::transform_context(vec![user_message("hello")]);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("mode:lazy|bytes:5|role:user|text:hello"),
        "lazy 元数据/按需文本错误：{text:?}"
    );
    assert_eq!(out.len(), 1);
    match &out[0] {
        pi_ai::message::Message::User { content, .. } => {
            assert_eq!(
                content,
                &pi_ai::message::UserContent::Text("REPLACED".to_string())
            );
        }
        other => panic!("应仍为 user 消息：{other:?}"),
    }
}

#[test]
fn input_hook_carries_streaming_behavior_only_when_queued() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let log = tmp.path().join("log.txt");
    std::fs::create_dir_all(&agent).expect("agent dir");
    setup(
        &agent,
        &log,
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("input", (event) => {
    fs.appendFileSync(__LOG__, `src:${event.source}|beh:${event.streamingBehavior ?? "none"}|text:${event.text}\n`);
    return undefined;
  });
}
"#,
    );
    if start_host(&agent).is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let _ = pi_cli::ext_tools::run_input_hooks("queued", "interactive", Some("steer"));
    let _ = pi_cli::ext_tools::run_input_hooks("idle", "interactive", None);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        text.contains("src:interactive|beh:steer|text:queued"),
        "排队输入应携带 streamingBehavior=steer：{text:?}"
    );
    assert!(
        text.contains("src:interactive|beh:none|text:idle"),
        "空闲输入不应带 streamingBehavior：{text:?}"
    );
}
