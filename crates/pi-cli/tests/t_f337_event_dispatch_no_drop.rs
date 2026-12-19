//! F337：运行期事件派发**不设超时、不丢事件**。
//!
//! 真机现象：扩展在 handler 里合法长等待（`pi-agent-resilience` 的退避睡眠）时，pi-rs 打印
//! `扩展事件 message_start 分发失败：timeout waiting for host actor (30s)` 并**丢掉**该事件，
//! 依赖事件记账的扩展状态随之错位。上游 `runner.ts:988-1002` 是顺序 `await handler(...)`、无超时。
//!
//! 判据（rpc 模式，真进程）：慢 handler 睡 1.5 s 期间，后续事件照常送达，且 stderr 无 "分发失败"。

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

/// 起 mock provider，返回 (guard, base_url)。
fn start_mock(log: &Path) -> (MockGuard, String) {
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S01.json")
        .arg("--port")
        .arg("0")
        .arg("--request-log")
        .arg(log)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("mock 可启动");
    let stdout = child.stdout.take().expect("mock stdout");
    let mut port = None;
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("读 mock stdout");
        if let Some(rest) = line.strip_prefix("listening ") {
            port = Some(
                rest.rsplit(':')
                    .next()
                    .expect("端口")
                    .parse::<u16>()
                    .expect("数字"),
            );
            break;
        }
    }
    let port = port.expect("mock 应打印 listening");
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

#[test]
fn a_slow_handler_does_not_cause_events_to_be_dropped() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let event_log = tmp.path().join("events.log");
    let ext_dir = agent.join("extensions/slow");
    std::fs::create_dir_all(&ext_dir).expect("建扩展目录");
    std::fs::write(
        ext_dir.join("index.mjs"),
        std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/slow-handler-ext.mjs"))
            .expect("读夹具"),
    )
    .expect("写扩展");
    std::fs::write(
        ext_dir.join("package.json"),
        r#"{"name":"slow","main":"index.mjs"}"#,
    )
    .expect("写 package.json");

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
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings.json");

    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--mode")
        .arg("rpc")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", tmp.path().join("home"))
        .env("PI_TEST_EVENT_LOG", &event_log)
        .env("PI_TEST_SLOW_HANDLER_MS", "1500")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    let stderr = child.stderr.take().expect("stderr");

    // 并行收集 stderr（告警走这里）。
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stderr_for_thread = std::sync::Arc::clone(&stderr_buf);
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if let Ok(mut guard) = stderr_for_thread.lock() {
                guard.push_str(&line);
                guard.push('\n');
            }
        }
    });
    // 等 `agent_settled`（一次 run 的收尾），设上限避免挂死。
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.contains("agent_settled") {
                let _ = tx.send(());
                break;
            }
        }
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(40));
    let _ = child.kill();
    let _ = child.wait();
    std::thread::sleep(std::time::Duration::from_millis(200));

    let stderr_text = stderr_buf
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert!(
        !stderr_text.contains("分发失败"),
        "慢 handler 不应导致事件被丢弃：{stderr_text}"
    );

    let log = std::fs::read_to_string(&event_log).expect("扩展应写出事件日志");
    let events: Vec<&str> = log.lines().filter(|line| !line.is_empty()).collect();
    assert!(
        events.contains(&"message_start"),
        "message_start 丢了：{events:?}"
    );
    assert!(
        events.contains(&"turn_end"),
        "慢 handler 之后的 turn_end 丢了：{events:?}"
    );
}
