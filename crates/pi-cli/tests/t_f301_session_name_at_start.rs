//! F301：`pi.getSessionName()` 在 `session_start` 就能读到持久化的会话名。
//!
//! ref 的 `getSessionName()` 直接转调 `sessionManager.getSessionName()`
//! （`agent-session.ts:1329`），所以改名过的会话在**下一次启动**的 `session_start`
//! 里就能读到名字。pi-rs 的 ctx 是快照，此前只在改名时写入 ⇒ 启动时恒 `null`。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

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

fn write_session(path: &Path, cwd: &Path) {
    let mut lines = vec![
        serde_json::json!({
            "type": "session",
            "id": "s-name",
            "parentId": serde_json::Value::Null,
            "timestamp": "2026-01-01T00:00:00Z",
            "cwd": cwd.display().to_string(),
            "version": 3,
        }),
        serde_json::json!({
            "type": "session_info",
            "id": "n1",
            "parentId": "s-name",
            "timestamp": "2026-01-01T00:00:01Z",
            "name": "我的会话",
        }),
    ];
    // 改名之后又写了大量消息：名字条目不在文件尾部，回扫要能跨块找到。
    for index in 0..2000 {
        lines.push(serde_json::json!({
            "type": "message",
            "id": format!("m{index}"),
            "parentId": if index == 0 { "n1".to_string() } else { format!("m{}", index - 1) },
            "timestamp": "2026-01-01T00:00:02Z",
            "message": { "role": "user", "content": [{ "type": "text", "text": "x".repeat(200) }] },
        }));
    }
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

#[test]
fn session_name_is_visible_at_session_start() {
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
    std::fs::create_dir_all(tmp.path().join("home")).expect("home");
    let session = sess.join("named.jsonl");
    write_session(&session, &work);

    // 扩展在 `session_start` 里把 `pi.getSessionName()` 写到日志。
    let ext = agent.join("extensions/name-probe");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(
        ext.join("index.mjs"),
        r#"export default function (pi) {
  pi.on("session_start", async (_event, ctx) => {
    pi.appendEntry("probe", { sessionName: pi.getSessionName() ?? null });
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

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("--session")
        .arg(&session)
        .arg("hi") // 会因连不上 provider 失败，但 session_start 已经派发
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", node)
        .env("HOME", tmp.path().join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("pi-rs 可运行");
    let _ = output;

    let text = std::fs::read_to_string(&session).expect("读会话");
    let mut found = None;
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("customType").and_then(|kind| kind.as_str()) == Some("probe") {
            found = value
                .get("data")
                .and_then(|data| data.get("sessionName").cloned());
        }
    }
    assert_eq!(
        found,
        Some(serde_json::Value::String("我的会话".to_string())),
        "session_start 时应能读到持久化的会话名（ref `getSessionName()` 实时转调）"
    );
    assert!(repo_root().exists());
}
