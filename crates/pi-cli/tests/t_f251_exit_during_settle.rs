//! F251：慢 `agent_before_settle` 期间 Ctrl+D 必须及时退出，且本轮消息已落盘。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Instant;

struct MockGuard(Child);

impl Drop for MockGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn node_path() -> Option<PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

fn start_mock() -> (MockGuard, String) {
    use std::io::{BufRead, BufReader};
    let binary = repo_root().join("target/debug/mock-provider");
    assert!(binary.exists(), "先构建 mock-provider");
    let mut child = Command::new(binary)
        .current_dir(repo_root())
        .arg("scenarios/S01.json")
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

fn session_messages(dir: &Path) -> Vec<serde_json::Value> {
    let mut files = std::fs::read_dir(dir)
        .expect("读会话目录")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect::<Vec<_>>();
    files.sort();
    let path = files.pop().expect("慢 settle 退出前会话文件必须已存在");
    std::fs::read_to_string(path)
        .expect("读会话文件")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("type").and_then(serde_json::Value::as_str) == Some("message"))
        .filter_map(|entry| entry.get("message").cloned())
        .collect()
}

#[test]
fn ctrl_d_during_slow_settle_exits_and_preserves_the_round() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    for dir in [&agent, &sess, &work] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let extension = agent.join("extensions/settle");
    std::fs::create_dir_all(&extension).expect("建扩展目录");
    std::fs::copy(
        repo_root().join("tools/ext-host/fixtures/settle-ext.mjs"),
        extension.join("index.mjs"),
    )
    .expect("拷扩展");
    let (_mock, base_url) = start_mock();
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
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model","retry":{"maxRetries":0}}"#,
    )
    .expect("写 settings.json");

    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[
          {"waitStrip":{"contains":"ctrl+o more","timeoutMs":30000}},
          {"text":"hi\r"},
          {"waitStrip":{"contains":"Hello world","timeoutMs":30000}},
          {"raw":"\u0004"}
        ]"#,
    )
    .expect("写按键脚本");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let started = Instant::now();
    let output = Command::new("python3")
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
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("PI_TEST_SETTLE_DELAY_MS", "15000")
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("运行 pty-helper");
    let elapsed = started.elapsed();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let messages = session_messages(&sess);
    assert!(
        messages.iter().any(|message| {
            message.get("role").and_then(serde_json::Value::as_str) == Some("user")
                && message
                    .get("content")
                    .is_some_and(|content| content.to_string().contains("hi"))
        }),
        "本轮 user 内容必须已落盘：{messages:?}"
    );
    assert!(
        messages.iter().any(|message| {
            message.get("role").and_then(serde_json::Value::as_str) == Some("assistant")
                && message
                    .get("content")
                    .is_some_and(|content| content.to_string().contains("Hello world"))
        }),
        "本轮 assistant 内容必须已落盘：{messages:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "Ctrl+D 退出耗时过长：{elapsed:?}"
    );
}
