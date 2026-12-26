//! F459：print / json 模式不得因扩展订阅 `agent_end` 而固定等待 2 秒。
//!
//! 上游 `_handleAgentEvent` 先 `await this._emitExtensionEvent(event)` 再检查队列
//! （ref `agent-session.ts:917-919,1061-1067,1526-1528`），没有固定睡眠窗口。
//! 旧实现在 `agent_end` 之后轮询 `80 × 25ms`，只要有任何扩展订阅 `agent_end`
//! （默认加载的 `pi-ai-summary` / `pi-remote-control` 都订阅）就必现 ≈2s 收尾延迟。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位"
)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn node_path() -> Option<PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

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
        .arg("scenarios/S01.json")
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

fn setup_agent(agent: &Path, base_url: &str) {
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url, "api": "openai-completions", "apiKey": "k",
                "models": [{ "id": "mock-model" }]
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
}

fn install_ext(agent: &Path, name: &str, body: &str) {
    let target = agent.join("extensions").join(name);
    std::fs::create_dir_all(&target).expect("建扩展目录");
    std::fs::write(target.join("index.mjs"), body).expect("写扩展");
}

fn run_print(
    tmp: &Path,
    agent: &Path,
    sess: &Path,
    work: &Path,
    node: &Path,
    extra: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(work)
        .arg("--print")
        .args(extra)
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("PI_NODE", node)
        .env("HOME", tmp.join("home"))
        .output()
        .expect("pi-rs 可运行")
}

#[test]
fn empty_agent_end_handler_does_not_add_fixed_delay() {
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
    let log = tmp.path().join("end.log");
    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    setup_agent(&agent, &base_url);
    install_ext(
        &agent,
        "noop-agent-end",
        &format!(
            r#"import fs from "node:fs";
export default function (pi) {{
  pi.on("agent_end", () => {{ fs.appendFileSync({log:?}, "end\n"); }});
}}
"#
        ),
    );

    let started = Instant::now();
    let output = run_print(tmp.path(), &agent, &sess, &work, &node, &[]);
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "空 agent_end 处理器不应带来约 2 秒等待，实际 {:?}",
        elapsed
    );
    let seen = std::fs::read_to_string(&log).unwrap_or_default();
    assert_eq!(
        seen.lines().count(),
        1,
        "agent_end 应恰好派发一次：{seen:?}"
    );
}

#[test]
fn agent_end_send_user_message_is_delivered_without_fixed_delay() {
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
    let request_log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&request_log);
    setup_agent(&agent, &base_url);
    let body = std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/sendmsg-ext.mjs"))
        .expect("读 fixture");
    install_ext(&agent, "sendmsg", &body);

    let started = Instant::now();
    let output = run_print(tmp.path(), &agent, &sess, &work, &node, &[]);
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "sendUserMessage 路径不应有固定 2 秒等待，实际 {:?}",
        elapsed
    );
    let requests = std::fs::read_to_string(&request_log).expect("读 requests.jsonl");
    let lines: Vec<&str> = requests
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 2, "应有两轮请求：{requests}");
    let second: serde_json::Value = serde_json::from_str(lines[1]).expect("JSON");
    let req_body: serde_json::Value =
        serde_json::from_str(second["body"].as_str().expect("body")).expect("JSON");
    assert!(
        req_body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .any(|m| m["role"] == "user" && m["content"].to_string().contains("SECOND-TURN")),
        "第二轮请求应含扩展排入的用户消息：{req_body}"
    );
}
