//! F306：`ctx.sessionManager.getSessionName()`（ref `session-manager.ts:1316-1325`）。
//!
//! 真实使用方是已装的 `pi-ai-summary`：页脚把会话名拼在 cwd 后面
//! （`footer-cny.ts:292-293` 的 `pwd • <sessionName>`）。此前 `sessionManager`
//! 没有这个方法（可选链吞掉）⇒ 页脚永远不显示会话名。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn node_path() -> Option<PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn write_session(path: &Path, cwd: &Path, name: Option<&str>) {
    let mut lines = vec![serde_json::json!({
        "type": "session",
        "id": "s-name",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    })];
    if let Some(name) = name {
        lines.push(serde_json::json!({
            "type": "session_info",
            "id": "n1",
            "parentId": "s-name",
            "timestamp": "2026-01-01T00:00:01Z",
            "name": name,
        }));
    }
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

fn prepare(agent: &Path) {
    let ext = agent.join("extensions/name-probe");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(
        ext.join("index.mjs"),
        r#"export default function (pi) {
  pi.on("session_start", async (_event, ctx) => {
    pi.appendEntry("probe", {
      managerName: ctx.sessionManager.getSessionName() ?? null,
      hasMethod: typeof ctx.sessionManager.getSessionName === "function",
    });
  });
}
"#,
    )
    .expect("写扩展");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        r#"{"providers":{"p":{"baseUrl":"http://127.0.0.1:1/v1","api":"openai-completions","apiKey":"k","models":[{"id":"m"}]}}}"#,
    )
    .expect("写 models");
}

fn run(agent: &Path, sess: &Path, work: &Path, session: &Path, node: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(work)
        .arg("--print")
        .arg("--session")
        .arg(session)
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("PI_NODE", node)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("pi-rs 可运行");
    let _ = output;
}

fn probe_name(session: &Path) -> serde_json::Value {
    let text = std::fs::read_to_string(session).unwrap_or_default();
    let mut found = serde_json::Value::Null;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("customType").and_then(|kind| kind.as_str()) == Some("probe") {
            found = value
                .get("data")
                .and_then(|data| data.get("managerName"))
                .cloned()
                .unwrap_or(serde_json::Value::Null);
        }
    }
    found
}

#[test]
fn session_manager_exposes_the_persisted_name() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    prepare(&agent);

    // 有名字：能读到。
    let named = sess.join("named.jsonl");
    write_session(&named, &work, Some("项目会议"));
    run(&agent, &sess, &work, &named, &node);
    assert_eq!(
        probe_name(&named),
        serde_json::Value::String("项目会议".to_string()),
        "sessionManager.getSessionName() 应返回持久化的会话名"
    );

    // 没有名字：`undefined`（JSON 里落成 null）。
    let unnamed = sess.join("unnamed.jsonl");
    write_session(&unnamed, &work, None);
    run(&agent, &sess, &work, &unnamed, &node);
    assert_eq!(
        probe_name(&unnamed),
        serde_json::Value::Null,
        "没有 session_info 时应是 undefined"
    );
}
