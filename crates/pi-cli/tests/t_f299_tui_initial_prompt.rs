//! F299：TUI 模式的位置参数与 `@file`（ref `interactive-mode.ts:1164-1183`）。
//!
//! ref 把 `initialMessage` **直接作为首条提示词发出**（不是预填编辑器），并把
//! `initialImages`（`@file` 的图片）一起附上；其余位置参数随后逐条发出。
//! 此前 pi-rs 的 TUI **完全忽略**位置参数与 `@file`。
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

fn start_mock(log: &Path) -> (MockGuard, String) {
    use std::io::{BufRead, BufReader};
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

fn prepare(agent: &Path, base_url: &str) {
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text", "image"] }],
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models.json");
    std::fs::write(
        agent.join("settings.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "defaultProvider": "openai-completions",
            "defaultModel": "mock-model"
        }))
        .expect("序列化"),
    )
    .expect("写 settings.json");
}

/// 跑一次 TUI（pty），等自动提交到达 provider 后退出。
fn run_tui(work: &Path, agent: &Path, sess: &Path, args: &[&str]) -> String {
    let keys = work.join("keys.json");
    // 等首屏稳定（自动提交在此之后发出），给它留出完成回合的时间，再 ctrl+d 退出。
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":2500,"timeoutMs":40000}},
            {"delayMs":2500},{"text":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let out = work.join("raw.bin");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(work.join("code.txt"))
        .arg("--out")
        .arg(&out)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .args(args)
        .current_dir(work)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("HOME", work.join("home"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    std::fs::read_to_string(&out).unwrap_or_default()
}

fn first_user_message(requests: &str) -> serde_json::Value {
    let first: serde_json::Value =
        serde_json::from_str(requests.lines().next().expect("有请求")).expect("请求行是 JSON");
    let body: serde_json::Value =
        serde_json::from_str(first["body"].as_str().expect("body")).expect("body 是 JSON");
    body["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "user")
        .cloned()
        .expect("有 user 消息")
}

#[test]
fn positional_message_is_sent_automatically() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    let log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&log);
    prepare(&agent, &base_url);

    let _raw = run_tui(&work, &agent, &sess, &["说出 Hi!"]);
    let requests = std::fs::read_to_string(&log).expect("读 requests.jsonl");
    let user = first_user_message(&requests);
    assert!(
        user["content"].to_string().contains("说出 Hi!"),
        "位置参数应作为首条提示词自动发出：{user}"
    );
}

#[test]
fn at_file_image_is_attached_to_the_first_prompt() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("cfg");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::create_dir_all(work.join("home")).expect("home");
    std::fs::copy(
        repo_root().join("fixtures/images/pic-4x2.jpg"),
        work.join("pic-4x2.jpg"),
    )
    .expect("复制夹具");
    let log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&log);
    prepare(&agent, &base_url);

    let _raw = run_tui(&work, &agent, &sess, &["看图", "@pic-4x2.jpg"]);
    let requests = std::fs::read_to_string(&log).expect("读 requests.jsonl");
    let user = first_user_message(&requests);
    let payload = user["content"].to_string();
    assert!(
        payload.contains("<file name="),
        "正文应含 `<file>` 引用：{payload}"
    );
    assert!(
        payload.contains("data:image/jpeg;base64,"),
        "首条提示词应带图片附件：{}",
        &payload[..payload.len().min(200)]
    );
}
