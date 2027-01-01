//! F318：rpc 模式也要有会话级 auto-retry（ref `agent-session.ts:3380-3410`）。
//!
//! 判据：首次请求返回 500、第二次成功时，stdout 里出现
//! `auto_retry_start`（attempt 1、delayMs = baseDelayMs）与 `auto_retry_end{success:true}`，
//! 且最终 prompt 响应成功。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader, Write};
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

fn start_mock(log: &Path) -> (MockGuard, String) {
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/F318.json")
        .arg("--port")
        .arg("0")
        .arg("--request-log")
        .arg(log)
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

#[test]
fn rpc_retries_a_transient_failure() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text"] }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models.json");
    // 退避基数调小，避免测试等 2 秒；同时验证 `baseDelayMs` 真的生效。
    std::fs::write(
        agent.join("settings.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "defaultProvider": "openai-completions",
            "defaultModel": "mock-model",
            "retry": { "baseDelayMs": 10 }
        }))
        .expect("序列化"),
    )
    .expect("写 settings.json");

    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--mode")
        .arg("rpc")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 rpc");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"{\"id\":1,\"type\":\"prompt\",\"message\":\"hi\"}\n")
            .expect("写请求");
        stdin.flush().expect("flush");
    }
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut lines = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(line) => {
                let settled = line.contains("agent_settled");
                lines.push(line);
                if settled {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();

    let joined = lines.join("\n");
    let start = lines
        .iter()
        .find(|line| line.contains("auto_retry_start"))
        .unwrap_or_else(|| panic!("没有 auto_retry_start：{joined}"));
    let value: serde_json::Value = serde_json::from_str(start).expect("JSON");
    assert_eq!(value["attempt"], 1);
    assert_eq!(
        value["maxAttempts"], 3,
        "默认 3 次（settings.retry.maxRetries）"
    );
    assert_eq!(value["delayMs"], 10, "退避取 settings.retry.baseDelayMs");
    assert!(
        joined.contains("\"auto_retry_end\"") && joined.contains("\"success\":true"),
        "重试成功后应有 auto_retry_end success:true：{joined}"
    );
    // 真的发了两次请求（一次 500、一次成功）。
    let requests = std::fs::read_to_string(&request_log).expect("读 requests.jsonl");
    assert!(
        requests.lines().count() >= 2,
        "应至少两次请求，实际 {}",
        requests.lines().count()
    );
}
