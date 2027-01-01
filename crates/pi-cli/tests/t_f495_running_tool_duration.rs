//! F495：运行中的工具行必须周期性重渲染，让扩展折叠行里的耗时动态更新
//! （ref 里每次 TUI 重绘都会调用扩展 render；pi-ai-summary 用 `Date.now() - startedAt`）。
//!
//! 同时验证 live 新工具行先等扩展结果再画，不会先闪一帧原生 `$ cmd` 块。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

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

fn handle_connection(mut stream: TcpStream, index: usize) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut buf).unwrap_or(0);
        if read == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..read]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&raw[..header_end]);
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
        let read = stream.read(&mut buf).unwrap_or(0);
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..read]);
    }
    let chunk = |value: serde_json::Value| format!("data: {value}\n\n");
    let body = if index == 0 {
        let mut body = String::new();
        body.push_str(&chunk(serde_json::json!({
            "id":"m","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]
        })));
        body.push_str(&chunk(serde_json::json!({
            "id":"m","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{"tool_calls":[{
                "index":0,"id":"call_sleep","type":"function",
                "function":{"name":"bash","arguments":"{\"command\":\"sleep 1.2\"}"}
            }]},"finish_reason":null}]
        })));
        body.push_str(&chunk(serde_json::json!({
            "id":"m","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],
            "usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}
        })));
        body.push_str("data: [DONE]\n\n");
        body
    } else {
        let mut body = String::new();
        body.push_str(&chunk(serde_json::json!({
            "id":"m","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{"role":"assistant","content":"done"},"finish_reason":null}]
        })));
        body.push_str(&chunk(serde_json::json!({
            "id":"m","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}
        })));
        body.push_str("data: [DONE]\n\n");
        body
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn start_mock() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_in = Arc::clone(&counter);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let index = counter_in.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || handle_connection(stream, index));
        }
    });
    (port, counter)
}

fn write_agent(agent: &Path, port: u16) {
    std::fs::create_dir_all(agent.join("extensions/duration-probe")).expect("建扩展目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m","compaction":{"enabled":false}}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        serde_json::json!({
            "providers": {"p": {
                "baseUrl": format!("http://127.0.0.1:{port}/v1"),
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{"id": "m", "contextWindow": 128000}]
            }}
        })
        .to_string(),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"p":{"type":"api_key","key":"k"}}"#,
    )
    .expect("写 auth");
    std::fs::write(
        agent.join("extensions/duration-probe/package.json"),
        r#"{"type":"module","name":"duration-probe"}"#,
    )
    .expect("写 package.json");
    std::fs::write(
        agent.join("extensions/duration-probe/index.mjs"),
        r#"import { ToolExecutionComponent } from "@earendil-works/pi-coding-agent";
export default function probe(pi) {
  let installed = false;
  pi.on("session_start", (_event, _ctx) => {
    if (installed) return;
    installed = true;
    const proto = ToolExecutionComponent?.prototype;
    if (!proto || typeof proto.render !== "function") return;
    const original = proto.render;
    proto.render = function render(width) {
      if (this.expanded === true || this.hideComponent === true) return original.call(this, width);
      if (this.isPartial === false) return [`  DYN:${String(this.toolName)}:DONE`];
      const started = this.rendererState?.startedAt;
      const sec = typeof started === "number" && Number.isFinite(started)
        ? ((Date.now() - started) / 1000).toFixed(1)
        : "0.0";
      return [`  DYN:${String(this.toolName)}:${sec}`];
    };
  });
}
"#,
    )
    .expect("写扩展");
}

fn strip_ansi(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut rest = text.as_ref();
    while let Some(index) = rest.find('\u{1b}') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let mut chars = after.chars();
        let _ = chars.next();
        match chars.next() {
            Some('[') => {
                let mut consumed = 2;
                for ch in after.chars().skip(2) {
                    consumed += ch.len_utf8();
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
                rest = &after[consumed.min(after.len())..];
            }
            Some(']') => {
                let end = after.find('\u{7}').map(|i| i + 1).unwrap_or_else(|| {
                    after.find("\u{1b}\\").map(|i| i + 2).unwrap_or(after.len())
                });
                rest = &after[end..];
            }
            _other => rest = &after[1.min(after.len())..],
        }
    }
    out.push_str(rest);
    out
}

#[test]
fn running_tool_row_updates_elapsed_time_without_native_flicker() {
    let Some(node) = node_path() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    let (port, requests) = start_mock();
    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sessions = tmp.path().join("sessions");
    for dir in [&agent, &home, &work, &sessions] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent, port);
    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        serde_json::json!([
            {"waitStrip": {"contains": "DYN:bash:DONE", "timeoutMs": 15000}},
            {"delayMs": 300},
            {"text": "\u{4}"},
            {"delayMs": 500}
        ])
        .to_string(),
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
        .arg("run")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("PI_OFFLINE", "1")
        .env("COLORTERM", "")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    assert_eq!(
        std::fs::read_to_string(&code).expect("读退出码").trim(),
        "0",
        "TUI 应正常退出"
    );
    assert!(
        requests.load(Ordering::SeqCst) >= 2,
        "mock provider 应收到工具回合与后续回合"
    );
    let text = strip_ansi(&std::fs::read(&raw).expect("读 raw"));
    assert!(
        text.contains("DYN:bash:DONE"),
        "工具完成后应显示 DONE 折叠行。屏幕：\n{text}"
    );
    let mut seen_ticks: Vec<String> = Vec::new();
    for tenth in 1..=11 {
        let token = format!("DYN:bash:{:.1}", tenth as f64 / 10.0);
        if text.contains(&token) {
            seen_ticks.push(token);
        }
    }
    assert!(
        seen_ticks.len() >= 3,
        "运行中的工具行耗时应持续动态更新（至少出现 3 个不同时间点，不能只闪过一次），实见 {seen_ticks:?}。屏幕：\n{text}"
    );
    assert!(
        !text.contains("$ sleep 1.2"),
        "live 新工具行不应先闪原生块。屏幕：\n{text}"
    );
}
