//! F254：TUI 派发 `message_update` 时，`assistantMessageEvent` 必须是**完整**上游事件。
//!
//! ref `types.ts:652-662`：`text_delta` 带 `contentIndex`、`delta`、`partial`；
//! `text_start` / `text_end` / `thinking_*` / `toolcall_*` 也都带 `partial`。
//! ref `agent-session.ts:1084-1091` 把该事件原样交给扩展。
//!
//! 回归背景：pi-rs 曾只发 `{type}`，`pi-agent-resilience` 的
//! `streamedTextLen += deltaEvent.delta.length` 每帧抛
//! `Cannot read properties of undefined (reading 'length')`。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader};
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
fn message_update_carries_the_full_assistant_event_to_extensions() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let sess = tmp.path().join("sess");
    let work = tmp.path().join("work");
    let home = tmp.path().join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    let extension = agent.join("extensions/message-update-probe");
    std::fs::create_dir_all(&extension).expect("建扩展目录");
    std::fs::write(
        extension.join("index.mjs"),
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("message_update", (event) => {
    const log = process.env.PI_EXT_TEST_LOG;
    if (!log) return;
    try {
      const stream = event.assistantMessageEvent;
      const type = stream?.type;
      if (type === "text_delta" || type === "thinking_delta") {
        const n = stream.delta.length;
        fs.appendFileSync(log, JSON.stringify({
          type,
          deltaLength: n,
          contentIndex: stream.contentIndex,
          partialRole: stream.partial?.role ?? null,
          messageContentIsArray: Array.isArray(event.message?.content),
        }) + "\n");
        return;
      }
      if (type === "text_start" || type === "text_end" || type === "thinking_start" ||
          type === "thinking_end" || type === "toolcall_start" ||
          type === "toolcall_delta" || type === "toolcall_end" || type === "start") {
        fs.appendFileSync(log, JSON.stringify({
          type,
          contentIndex: stream.contentIndex,
          partialRole: stream.partial?.role ?? null,
        }) + "\n");
      }
    } catch (error) {
      fs.appendFileSync(log, `ERR:${error.message}\n`);
    }
  });
}
"#,
    )
    .expect("写扩展");
    let request_log = tmp.path().join("requests.jsonl");
    let event_log = tmp.path().join("events.jsonl");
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
        r#"{"theme":"dark","defaultProvider":"openai-completions","defaultModel":"mock-model","retry":{"maxRetries":0}}"#,
    )
    .expect("写 settings.json");

    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        serde_json::to_string(&serde_json::json!([
            {"waitStable": {"quietMs": 1500, "timeoutMs": 60000}},
            {"text": "hi"},
            {"delayMs": 200},
            {"text": "\r"},
            {"waitFor": {"contains": "Hello world", "timeoutMs": 60000}},
            {"delayMs": 800},
            {"text": "\u{4}"},
            {"delayMs": 1500}
        ]))
        .expect("序列化"),
    )
    .expect("写按键脚本");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let output = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("32")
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
        .env("PI_EXT_TEST_LOG", &event_log)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("运行 pty-helper");
    assert!(
        output.status.success(),
        "pty-helper 应成功（stderr：{}）",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = std::fs::read_to_string(&event_log).expect("扩展应收到 message_update");
    assert!(
        !events.contains("ERR:"),
        "handler 不得因缺失字段抛错：{events}"
    );
    let parsed: Vec<serde_json::Value> = events
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let deltas: Vec<&serde_json::Value> = parsed
        .iter()
        .filter(|value| value["type"] == "text_delta")
        .collect();
    assert!(!deltas.is_empty(), "应收到 text_delta：{events}");
    assert!(
        deltas.iter().any(|value| value["deltaLength"] == 5)
            && deltas.iter().any(|value| value["deltaLength"] == 6),
        "delta 必须是真实增量文本长度（Hello=5、 world=6）：{events}"
    );
    assert!(
        deltas.iter().all(|value| value["contentIndex"] == 0),
        "text_delta 必须带 contentIndex：{events}"
    );
    assert!(
        deltas
            .iter()
            .all(|value| value["partialRole"] == "assistant"),
        "每个流事件都必须带累积快照 partial：{events}"
    );
    assert!(
        deltas
            .iter()
            .all(|value| value["messageContentIsArray"] == true),
        "message 必须是带 content 数组的累积快照：{events}"
    );
    assert!(
        parsed
            .iter()
            .any(|value| value["type"] == "text_end" && value["partialRole"] == "assistant"),
        "text_end 也必须带 partial：{events}"
    );
    // 每个增量事件只派发**一次**（ref `agent-session.ts:1084-1091` 单点 emit）。
    // 此前 TUI 的 `emit` 先调 `forward_extension_event`，随后映射分支又发了一遍 ⇒
    // 扩展收到双份 message_update（每块流式内容被计两次，也翻倍了序列化开销）。
    for len in [5_i64, 6_i64] {
        let count = parsed
            .iter()
            .filter(|value| value["type"] == "text_delta" && value["deltaLength"] == len)
            .count();
        assert_eq!(
            count, 1,
            "text_delta(len={len}) 应恰好派发一次，实际 {count} 次：{events}"
        );
    }
}
