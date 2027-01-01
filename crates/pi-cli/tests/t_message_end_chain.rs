//! `message_end` 多处理器必须链式替换（ref `runner.ts:1043-1080`）：
//! 后一个 handler 看到前一个返回的 `message`；role 不匹配的替换被忽略。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位"
)]

const FIXTURE: &str = r#"
export default function probe(pi) {
  pi.on("message_end", (event) => {
    if (event.message.role !== "assistant") return undefined;
    return { message: { ...event.message, errorMessage: "first" } };
  });
  pi.on("message_end", (event) => {
    if (event.message.role !== "assistant") return undefined;
    return { message: { ...event.message, errorMessage: (event.message.errorMessage ?? "") + "-second" } };
  });
  pi.on("message_end", (event) => {
    // role 改变必须被拒绝，不能覆盖掉前面的 assistant 消息。
    return { message: { role: "user", content: "bad", timestamp: 0 } };
  });
  pi.on("before_provider_request", (event) => {
    return { ...event.payload, stage: (event.payload.stage ?? 0) + 1 };
  });
  pi.on("before_provider_request", (event) => {
    return { ...event.payload, stage: event.payload.stage * 10 };
  });
  pi.on("before_provider_request", () => undefined);
}
"#;

#[test]
fn message_end_handlers_chain_and_reject_role_change() {
    let node = std::process::Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!text.is_empty()).then(|| std::path::PathBuf::from(text))
        });
    let Some(node) = node else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let agent = tempfile::tempdir().expect("agent");
    let ext = agent.path().join("extensions/message-end-chain");
    std::fs::create_dir_all(&ext).expect("mkdir");
    std::fs::write(ext.join("index.mjs"), FIXTURE).expect("write");
    std::env::set_var("PI_CODING_AGENT_DIR", agent.path());
    std::env::set_var("PI_NODE", node);
    let cwd = std::env::current_dir().expect("cwd");
    pi_cli::ext_tools::configure_ctx(&cwd, "tui", true);
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    pi_cli::ext_tools::reload_host(agent.path(), &cwd).expect("重启宿主");

    let input = pi_ai::message::Message::Assistant(Box::new(pi_ai::AssistantMessage {
        role: "assistant".to_string(),
        content: Vec::new(),
        api: "openai-completions".to_string(),
        provider: "mock".to_string(),
        model: "mock-model".to_string(),
        response_model: None,
        usage: Default::default(),
        stop_reason: pi_ai::StopReason::Error,
        error_message: Some("boom".to_string()),
        raw_stop_reason: None,
        end_turn: None,
        response_id: None,
        timestamp: 0,
    }));
    let replaced = pi_cli::ext_tools::emit_message_end_replace(&input).expect("应有替换消息");
    let pi_ai::message::Message::Assistant(assistant) = replaced else {
        panic!("role 不应改变");
    };
    assert_eq!(
        assistant.error_message.as_deref(),
        Some("first-second"),
        "第二个 handler 必须看到第一个的替换结果"
    );

    let (tx, _rx) = std::sync::mpsc::channel();
    let sink = pi_cli::tui::TuiEventSink::new(
        tx,
        200_000,
        pi_ai::message::Message::System {
            content: pi_ai::UserContent::Text(String::new()),
            timestamp: 0,
            extra: serde_json::Map::new(),
        },
    );
    let transformed = pi_core::agent::EventSink::before_provider_request(
        &sink,
        serde_json::json!({"stage": 1}),
        &tokio_util::sync::CancellationToken::new(),
    )
    .expect("应有改写后的 payload");
    assert_eq!(
        transformed["stage"], 20,
        "before_provider_request 也必须按 handler 顺序链式替换：{transformed}"
    );
}
