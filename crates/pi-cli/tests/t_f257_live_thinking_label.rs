//! F257：流式思考块也必须向扩展取折叠标签。
//!
//! 真实 `pi-ai-summary` 给隐藏态思考块写 `+ Thought: <预览>`；回放路径一直有标签，
//! 但流式路径只建 `label: None` ⇒ 同一会话在运行中显示 `Thinking...`、重启后显示
//! `+ Thought: …`。本用例用最小替身扩展 + 真实 SSE 流断言运行中的标签。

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

struct MockGuard(Child);
impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_mock(scenario: &Path) -> (MockGuard, String) {
    use std::io::{BufRead, BufReader};
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg(scenario)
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

#[test]
fn live_stream_uses_extension_thinking_label() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    for dir in [&agent, &home, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let ext = agent.join("extensions/label");
    std::fs::create_dir_all(&ext).expect("建扩展目录");
    std::fs::write(
        ext.join("index.mjs"),
        std::fs::read_to_string(repo_root().join("tools/ext-host/fixtures/thinking-label-ext.mjs"))
            .expect("读夹具"),
    )
    .expect("写扩展");

    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"mock-model","hideThinkingBlock":true}"#,
    )
    .expect("写 settings");
    let scenario = tmp.path().join("scenario.json");
    std::fs::write(
        &scenario,
        serde_json::to_string(&serde_json::json!({
            "provider": "openai-completions",
            "model": "mock-model",
            "mode": "tui",
            "responses": [{
                "file": repo_root().join("fixtures/sse/openai/reasoning.sse")
            }]
        }))
        .expect("序列化"),
    )
    .expect("写 scenario");
    let (_mock, base_url) = start_mock(&scenario);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "p": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "contextWindow": 200000, "maxTokens": 1024 }]
            }}
        }))
        .expect("序列化"),
    )
    .expect("写 models");
    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"delayMs":1200},{"text":"hi"},{"raw":"\r"},{"delayMs":4500},{"raw":"\u0004"},{"delayMs":800}]"#,
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("100")
        .arg("--rows")
        .arg("30")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", agent.join("sessions"))
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let text = String::from_utf8_lossy(&std::fs::read(&raw).expect("读 raw")).to_string();
    assert!(
        text.contains("+ Thought: 合成预览"),
        "流式思考块应使用扩展标签；实际屏幕：{text}"
    );
}
