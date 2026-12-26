//! F311（第二阶段）：压缩事件的**成对性**与失败文案。
//!
//! ref `_runAutoCompaction`（`agent-session.ts:2747-2880`）：
//! - `compaction_start` 只在 `prepareCompaction` 拿到方案之后发（`:2762-2769`），
//!   给不出方案时一个事件都不发；
//! - 失败时的 `compaction_end.errorMessage` 按 reason 加前缀
//!   （`Context overflow recovery failed: …` / `Auto-compaction failed: …`，`:2872-2879`）。
//!
//! 改前 `--mode json` 实测 `compaction_start=2 / compaction_end=1`（悬挂的 start），
//! 且 `errorMessage` 是原始 400 文案。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct MockGuard(Child);
impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_mock() -> (MockGuard, String) {
    use std::io::{BufRead, BufReader};
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S_prompt_too_long.json")
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let port = {
        let stdout = child.stdout.take().expect("stdout");
        let mut lines = BufReader::new(stdout).lines();
        let mut found = None;
        for line in lines.by_ref() {
            let line = line.expect("读 stdout");
            if let Some(rest) = line.strip_prefix("listening ") {
                found = Some(
                    rest.rsplit(':')
                        .next()
                        .expect("端口")
                        .parse::<u16>()
                        .expect("数字"),
                );
                break;
            }
        }
        found.expect("listening")
    };
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

fn write_big_session(path: &Path, cwd: &Path) {
    let big = "x".repeat(3000);
    let mut lines = vec![serde_json::json!({
        "type": "session", "id": "s-big", "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z", "cwd": cwd.display().to_string(), "version": 3,
    })];
    let mut prev = "s-big".to_string();
    for index in 0..400 {
        let id = format!("m{index}");
        let role = if index % 2 == 0 { "user" } else { "assistant" };
        let mut message = serde_json::json!({
            "role": role, "content": [{ "type": "text", "text": big }],
        });
        if role == "assistant" {
            message["api"] = serde_json::json!("openai-completions");
            message["provider"] = serde_json::json!("p");
            message["model"] = serde_json::json!("m");
            message["usage"] = serde_json::json!({
                "input": 100, "output": 10, "cacheRead": 0, "cacheWrite": 0,
                "totalTokens": 110,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0},
            });
            message["stopReason"] = serde_json::json!("stop");
            message["timestamp"] = serde_json::json!(0);
        }
        lines.push(serde_json::json!({
            "type": "message", "id": id, "parentId": prev,
            "timestamp": "2026-01-01T00:00:01Z", "message": message,
        }));
        prev = id;
    }
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(path, text + "\n").expect("写会话");
}

#[test]
fn compaction_events_are_paired_and_failures_are_prefixed() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    let (_mock, base_url) = start_mock();
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "p": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "m", "contextWindow": 196608, "maxTokens": 32768 }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m"}"#,
    )
    .expect("写 settings");
    let session = sess.join("big.jsonl");
    write_big_session(&session, &work);

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--mode")
        .arg("json")
        .arg("--session")
        .arg(&session)
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_OFFLINE", "1")
        .env("HOME", work.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .expect("pi-rs 可运行");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let mut starts = 0_usize;
    let mut ends: Vec<serde_json::Value> = Vec::new();
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value.get("type").and_then(|kind| kind.as_str()) {
            Some("compaction_start") => starts += 1,
            Some("compaction_end") => ends.push(value),
            _other => {}
        }
    }
    assert!(starts > 0, "应至少发起过一次压缩：{stdout}");
    assert_eq!(
        starts,
        ends.len(),
        "compaction_start / compaction_end 必须成对（剩余悬挂 start {}）",
        starts.saturating_sub(ends.len())
    );
    for end in &ends {
        let message = end
            .get("errorMessage")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        assert!(
            message.starts_with("Context overflow recovery failed:")
                || message.starts_with("Auto-compaction failed:"),
            "失败文案要按 reason 加前缀（ref `:2872-2879`），实际 {message:?}"
        );
        assert_eq!(
            end.get("willRetry").and_then(serde_json::Value::as_bool),
            Some(false),
            "失败时 willRetry 必须是 false"
        );
    }
}
