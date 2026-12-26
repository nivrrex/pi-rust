//! F252：`turn_end` 边界返回值必须能注入 entries 并续跑。

use std::path::{Path, PathBuf};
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

fn node_path() -> Option<PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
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

#[test]
fn turn_end_boundary_can_request_another_provider_round() {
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
    let extension = agent.join("extensions/turn-boundary");
    std::fs::create_dir_all(&extension).expect("建扩展目录");
    std::fs::write(
        extension.join("index.mjs"),
        r#"import fs from "node:fs";
export default function (pi) {
  let boundaries = 0;
  pi.on("turn_end", (event) => {
    const log = process.env.PI_EXT_TEST_LOG;
    if (log) fs.appendFileSync(log, `turn:${event.turnIndex}\n`);
    boundaries += 1;
    if (boundaries === 1) {
      return {
        continue: true,
        entries: [...(event.entries ?? []), {
          type: "custom_message",
          customType: "turn-boundary-probe",
          content: [{ type: "text", text: "continue from turn_end" }],
          display: false,
          details: { source: "turn-boundary-probe" },
        }],
      };
    }
    if (boundaries === 2) {
      return {
        continue: true,
        entries: [
          {
            type: "custom_message",
            customType: "invalid-boundary-probe",
            content: "must not persist",
            display: false,
          },
          { type: "context_edit", targetId: "missing", replacement: null },
        ],
      };
    }
  });
}
"#,
    )
    .expect("写扩展");
    let request_log = tmp.path().join("requests.jsonl");
    let boundary_log = tmp.path().join("boundary.log");
    let (_mock, base_url) = start_mock(&request_log);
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

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .arg("--print")
        .arg("hi")
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_EXT_TEST_LOG", &boundary_log)
        .env("PI_NODE", &node)
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("pi-rs 可运行");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = std::fs::read_to_string(&request_log).expect("读请求日志");
    let count = requests
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    assert_eq!(count, 2, "turn_end continue 必须触发第二轮请求：{requests}");
    let second_body = requests
        .lines()
        .nth(1)
        .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .and_then(|entry| {
            entry
                .get("body")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    assert!(
        second_body.contains("continue from turn_end"),
        "边界 entries 必须进入下一轮上下文：{second_body}"
    );
    let turns = std::fs::read_to_string(&boundary_log).expect("读 boundary 日志");
    assert_eq!(
        turns.lines().collect::<Vec<_>>(),
        vec!["turn:0", "turn:1"],
        "turn_end 必须带上从 0 开始、每次边界后自增的 turnIndex：{turns}"
    );
    let session = std::fs::read_dir(&sess)
        .expect("读会话目录")
        .map(|entry| entry.expect("会话目录项").path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl"))
        .expect("会话文件");
    let persisted = std::fs::read_to_string(session).expect("读会话文件");
    assert!(
        persisted.lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .is_some_and(|entry| {
                    entry.get("type").and_then(serde_json::Value::as_str) == Some("custom_message")
                        && entry.get("customType").and_then(serde_json::Value::as_str)
                            == Some("turn-boundary-probe")
                })
        }),
        "boundary custom_message 必须按上游会话条目形态落盘：{persisted}"
    );
    assert!(
        !persisted.contains("invalid-boundary-probe"),
        "无效 boundary entries 必须整批丢弃：{persisted}"
    );
    assert!(
        persisted.contains(r#""details":{"source":"turn-boundary-probe"}"#),
        "custom_message 的 details 必须保留：{persisted}"
    );
}
