//! F477：`agent_before_settle` 的 boundary `custom_message` 必须保留 `content`。
//!
//! 旧 TUI/print 代码误读 boundary entry 的 `data` 字段（实际协议字段是 `content`），
//! 把 handoff-gate 的续跑/熔断提示写成空字符串；下一轮请求携带空 user 内容，
//! provider 返回 `400 invalid_request_error`。本用例用真实二进制 + 本地 mock provider
//! 走一遍 普通文本回复 → `agent_before_settle` 续跑（扩展夹具），断言发出的请求与落盘会话都不含空内容。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn read_request_body(stream: &mut std::net::TcpStream) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut buf).expect("读请求头");
        if n == 0 {
            return String::new();
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while raw.len() < header_end + length {
        let n = stream.read(&mut buf).expect("读请求体");
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&raw[header_end..raw.len().min(header_end + length)]).to_string()
}

fn text_sse() -> String {
    concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
        "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"FINAL\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
        "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
        "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string()
}

#[test]
fn settle_boundary_custom_message_preserves_content() {
    let tmp = tempfile::tempdir().expect("tmp");
    let agent = tmp.path().join("agent");
    let sessions = tmp.path().join("sessions");
    let work = tmp.path().join("work");
    let home = tmp.path().join("home");
    for dir in [&agent, &sessions, &work, &home] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { break };
            let body = read_request_body(&mut stream);
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) {
                if let Ok(mut guard) = seen.lock() {
                    guard.push(value);
                }
            }
            let _ = index;
            let sse = text_sse();
            let head =
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
        }
    });

    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text"] }],
            }}
        }))
        .expect("models json"),
    )
    .expect("write models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("write settings");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"openai-completions":{"type":"api_key","key":"k"}}"#,
    )
    .expect("write auth");

    let ext_dir = agent.join("extensions/settle-boundary");
    std::fs::create_dir_all(&ext_dir).expect("ext dir");
    std::fs::write(
        ext_dir.join("index.mjs"),
        r#"let continued = false;
export default function (pi) {
  pi.on("agent_before_settle", () => {
    if (continued) return undefined;
    continued = true;
    return {
      entries: [{
        type: "custom_message",
        customType: "handoff-gate",
        content: "请继续处理未完成待办",
        display: false,
      }],
      continue: true,
    };
  });
}
"#,
    )
    .expect("write ext");

    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .args(["-p", "hello"])
        .current_dir(&work)
        .env("HOME", &home)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("PI_SKIP_VERSION_CHECK", "1")
        .env("TERM", "dumb")
        .output()
        .expect("run pi-rs");
    assert!(
        output.status.success(),
        "pi-rs 应正常结束：stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let seen = requests.lock().expect("lock").clone();
    assert!(
        seen.len() >= 2,
        "should trigger settle continuation request: {}",
        seen.len()
    );
    for (index, body) in seen.iter().enumerate() {
        let messages = body
            .get("messages")
            .and_then(serde_json::Value::as_array)
            .expect("messages");
        for message in messages {
            if message.get("role").and_then(serde_json::Value::as_str) != Some("user") {
                continue;
            }
            let content = message.get("content");
            let empty = match content {
                Some(serde_json::Value::String(text)) => text.is_empty(),
                Some(serde_json::Value::Array(blocks)) => {
                    blocks.is_empty()
                        || blocks.iter().all(|block| {
                            block.get("type").and_then(serde_json::Value::as_str) == Some("text")
                                && block
                                    .get("text")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("")
                                    .is_empty()
                        })
                }
                _ => true,
            };
            assert!(
                !empty,
                "request #{index} contains empty user/custom message: {message:?}"
            );
        }
    }

    let mut files = Vec::new();
    for base in [&sessions] {
        for entry in std::fs::read_dir(base).expect("read sessions") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                files.push(path);
            }
        }
    }
    assert!(!files.is_empty(), "session log should exist");
    let mut saw_handoff_content = false;
    for path in files {
        let text = std::fs::read_to_string(&path).expect("read session");
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if value.get("type").and_then(|v| v.as_str()) != Some("custom_message") {
                continue;
            }
            if value.get("customType").and_then(|v| v.as_str()) != Some("handoff-gate") {
                continue;
            }
            let content = value.get("content").and_then(|v| v.as_str()).unwrap_or("");
            assert!(
                !content.is_empty(),
                "handoff-gate custom_message must not have empty content: {value}"
            );
            saw_handoff_content = true;
            assert_eq!(value.get("display").and_then(|v| v.as_bool()), Some(false));
        }
    }
    assert!(
        saw_handoff_content,
        "expected handoff-gate settle custom_message"
    );
    std::thread::sleep(Duration::from_millis(1));
}
