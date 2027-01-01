//! `session_before_switch` 载荷契约与 `/resume` 取消语义：
//! ref `agent-session-runtime.ts:135-149` 的载荷是 `{type, reason, targetSessionFile?}`，
//! 不是 `previousSessionFile`；`switchSession` 在读取目标文件前派发并尊重 `{cancel:true}`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位"
)]

use std::path::Path;

const FIXTURE: &str = r#"
export default function probe(pi) {
  pi.on("session_before_switch", (event) => {
    if (event.reason !== "resume") return { cancel: false };
    if ("previousSessionFile" in event) {
      throw new Error("unexpected previousSessionFile in session_before_switch");
    }
    if (typeof event.targetSessionFile !== "string" || !event.targetSessionFile.endsWith("/target.jsonl")) {
      throw new Error("missing targetSessionFile: " + JSON.stringify(event));
    }
    return { cancel: true };
  });
}
"#;

#[test]
fn before_switch_carries_target_file_and_resume_can_cancel() {
    let node = {
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg("command -v node")
            .output()
            .ok();
        output.and_then(|o| {
            let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
            (!text.is_empty()).then(|| std::path::PathBuf::from(text))
        })
    };
    let Some(node) = node else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let agent = tempfile::tempdir().expect("agent");
    let ext = agent.path().join("extensions/switch-probe");
    std::fs::create_dir_all(&ext).expect("mkdir");
    std::fs::write(ext.join("index.mjs"), FIXTURE).expect("write");
    std::env::set_var("PI_CODING_AGENT_DIR", agent.path());
    std::env::set_var("PI_NODE", node);
    let cwd = std::env::current_dir().expect("cwd");
    pi_cli::ext_tools::configure_ctx(&cwd, "tui", true);
    let _tools = pi_cli::print_mode::default_tools(&pi_cli::args::Args::default());
    pi_cli::ext_tools::reload_host(agent.path(), &cwd).expect("重启宿主");

    assert!(
        !pi_cli::ext_tools::emit_session_before_switch("new", None),
        "new 不带 target 且探针不取消"
    );
    assert!(
        pi_cli::ext_tools::emit_session_before_switch(
            "resume",
            Some(Path::new("/tmp/target.jsonl"))
        ),
        "resume 带 targetSessionFile 且扩展 cancel"
    );
    let mut state = pi_tui::TuiState::new("0.87.1", "/tmp/w", "0.0%/128k (auto)");
    assert_eq!(
        pi_cli::tui::switch_to_session_outcome(
            &mut state,
            None,
            Path::new("/definitely/not/exists/target.jsonl")
        ),
        pi_cli::tui::SwitchSessionOutcome::Cancelled,
        "/resume 必须在打开会话前派发 session_before_switch 并响应取消"
    );
}
