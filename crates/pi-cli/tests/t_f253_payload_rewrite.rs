//! F253：`before_provider_request` 返回的 payload 必须成为真实发往 provider 的请求体。

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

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

fn start_mock(log: &std::path::Path) -> (MockGuard, String) {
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
    let stdout = child.stdout.take().expect("stdout");
    let mut lines = BufReader::new(stdout).lines();
    let port = loop {
        let line = lines.next().expect("listening").expect("读 stdout");
        if let Some(rest) = line.strip_prefix("listening ") {
            break rest
                .rsplit(':')
                .next()
                .expect("端口")
                .parse::<u16>()
                .expect("数字");
        }
    };
    (MockGuard(child), format!("http://127.0.0.1:{port}/v1"))
}

#[test]
fn rewritten_payload_reaches_the_provider() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&agent).expect("agent");
    std::fs::create_dir_all(&work).expect("work");
    let extension = agent.join("extensions/payload-rewrite");
    std::fs::create_dir_all(&extension).expect("extension");
    std::fs::write(
        extension.join("index.mjs"),
        r#"export default function (pi) {
  pi.on("before_provider_request", (event) => ({ ...event.payload, model: "rewritten-model" }));
}
"#,
    )
    .expect("写扩展");
    let log = tmp.path().join("requests.jsonl");
    let (_mock, base_url) = start_mock(&log);
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url, "api": "openai-completions", "apiKey": "k",
                "models": [{ "id": "mock-model" }]
            }}
        }))
        .expect("json"),
    )
    .expect("models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model","retry":{"maxRetries":0}}"#,
    )
    .expect("settings");

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("运行 pi-rs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = std::fs::read_to_string(&log).expect("请求日志");
    let body = requests
        .lines()
        .find_map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|entry| {
                    entry
                        .get("body")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
        })
        .expect("请求体");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("JSON 请求体");
    assert_eq!(
        parsed.get("model").and_then(serde_json::Value::as_str),
        Some("rewritten-model"),
        "provider 应收到扩展改写后的 payload：{parsed}"
    );
}
