//! F474：TUI 运行中排队输入与逐条消息落盘。
//!
//! 复现用户反馈的两条：
//! 1. agent 运行期间再按 Enter 输入的消息被队列取出后 `apply(Enter)` 的
//!    `TuiAction::Submit` 被丢弃 ⇒ 输入直接消失、从未提交；
//! 2. TUI 把整轮消息拖到回合结束才写会话 ⇒ 运行中退出/被中断时最新 user
//!    消息（以及已完成的工具结果/助手消息）没有落盘，`pi -c` 还原不到最新对话。
//!
//! 判据走真实 PTY + 本地假 provider：第 2 条用 `-c` 重开屏幕里必须能看到
//! 退出前已提交的最新 user 消息。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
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
                if let Some(bell) = after.find('\u{7}') {
                    rest = &after[bell + 1..];
                } else {
                    rest = "";
                }
            }
            _other => rest = &after[1.min(after.len())..],
        }
    }
    out.push_str(rest);
    out
}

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

/// 顺序回放：第 i 个请求先等 `delays[i]`，再回 `replies[i]`。
fn spawn_mock(
    delays_ms: Vec<u64>,
    replies: Vec<&'static str>,
) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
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
            let i = index.min(delays_ms.len().saturating_sub(1));
            let delay = delays_ms.get(i).copied().unwrap_or(0);
            let reply = replies.get(index).copied().unwrap_or("REPLY");
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            let sse = format!(
                concat!(
                    "data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                    "\"model\":\"mock-model\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{}\"}},",
                    "\"finish_reason\":null}}]}}\n\n",
                    "data: {{\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                    "\"model\":\"mock-model\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],",
                    "\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}}}\n\n",
                    "data: [DONE]\n\n"
                ),
                reply
            );
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(sse.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), requests)
}

fn prepare(root: &Path, base_url: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let agent = root.join("agent");
    let sess = root.join("sess");
    let work = root.join("work");
    let home = root.join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "providers": { "openai-completions": {
                "baseUrl": base_url,
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{ "id": "mock-model", "input": ["text"], "contextWindow": 200000 }],
            }}
        }))
        .expect("序列化 models"),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"openai-completions":{"type":"api_key","key":"k"}}"#,
    )
    .expect("写 auth");
    (agent, sess, work, home)
}

fn run_pty(
    agent: &Path,
    sess: &Path,
    work: &Path,
    home: &Path,
    args: &[&str],
    script: serde_json::Value,
) -> (String, String) {
    let tmp = work.join("pty");
    std::fs::create_dir_all(&tmp).expect("pty 目录");
    let keys = tmp.join("keys.json");
    std::fs::write(&keys, serde_json::to_string(&script).expect("序列化 keys")).expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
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
        .args(args)
        .current_dir(work)
        .env("PI_CODING_AGENT_DIR", agent)
        .env("PI_CODING_AGENT_SESSION_DIR", sess)
        .env("HOME", home)
        .env("PI_SKIP_VERSION_CHECK", "1")
        .env("COLORTERM", "")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("跑 pty-helper");
    assert!(
        output.status.success(),
        "pty-helper 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = std::fs::read(&raw).unwrap_or_default();
    (
        strip_ansi(&bytes),
        std::fs::read_to_string(&code).unwrap_or_default(),
    )
}

fn session_messages(sess: &Path) -> Vec<(String, String)> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(sess)
        .expect("读 sess")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if value.get("type").and_then(|v| v.as_str()) != Some("message") {
                continue;
            }
            let Some(message) = value.get("message") else {
                continue;
            };
            let role = message
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let content = match message.get("content") {
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(serde_json::Value::Array(blocks)) => blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join(""),
                _ => String::new(),
            };
            out.push((role, content));
        }
    }
    out
}

#[test]
fn queued_input_during_run_is_submitted_and_persisted() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let (base_url, requests) = spawn_mock(
        vec![1200, 0, 0],
        vec!["FIRST_REPLY", "SECOND_REPLY", "THIRD_REPLY"],
    );
    let (agent, sess, work, home) = prepare(tmp.path(), &base_url);
    let script = serde_json::json!([
        {"waitStable":{"quietMs":1500,"timeoutMs":60000}},
        {"text":"first"},{"text":"\r"},
        {"delayMs":500},
        {"text":"second"},{"text":"\r"},
        {"delayMs":300},
        {"text":"third"},{"text":"\r"},
        {"delayMs":4500},
        {"text":"\u{0004}"},{"delayMs":800}
    ]);
    let (screen, code) = run_pty(&agent, &sess, &work, &home, &["--no-extensions"], script);
    assert_eq!(code.trim(), "0", "TUI 应正常退出；屏幕：\n{screen}");

    let seen = requests.lock().expect("锁").clone();
    assert!(
        seen.len() >= 3,
        "运行中排队的 second/third 必须各触发一次请求，实际请求数 {}；屏幕：\n{screen}",
        seen.len()
    );
    assert!(
        seen.iter().any(|body| body.to_string().contains("second")),
        "后续请求里应包含排队的 second：{seen:?}"
    );
    assert!(
        seen.iter().any(|body| body.to_string().contains("third")),
        "后续请求里应包含排队的 third：{seen:?}"
    );
    let messages = session_messages(&sess);
    let texts: Vec<&str> = messages.iter().map(|(_, text)| text.as_str()).collect();
    assert!(
        texts.iter().any(|text| text.contains("first")),
        "会话应有第一条 user：{messages:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("FIRST_REPLY")),
        "会话应有第一条 assistant：{messages:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("second")),
        "会话应有排队的第二条 user：{messages:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("SECOND_REPLY")),
        "会话应有第二条 assistant：{messages:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("third")),
        "会话应有排队的第三条 user：{messages:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("THIRD_REPLY")),
        "会话应有第三条 assistant：{messages:?}"
    );
}

#[test]
fn latest_user_message_survives_exit_mid_run_and_resumes_with_continue() {
    let tmp = tempfile::tempdir().expect("临时目录");
    let (base_url, _requests) = spawn_mock(vec![0, 1800], vec!["FIRST_REPLY", "SECOND_REPLY"]);
    let (agent, sess, work, home) = prepare(tmp.path(), &base_url);
    let first_script = serde_json::json!([
        {"waitStable":{"quietMs":1500,"timeoutMs":60000}},
        {"text":"first"},{"text":"\r"},
        {"delayMs":1200},
        {"text":"second"},{"text":"\r"},
        {"delayMs":500},
        {"text":"\u{0004}"},{"delayMs":800}
    ]);
    let (screen, code) = run_pty(
        &agent,
        &sess,
        &work,
        &home,
        &["--no-extensions"],
        first_script,
    );
    assert_eq!(code.trim(), "0", "TUI 应正常退出；屏幕：\n{screen}");
    let messages = session_messages(&sess);
    assert!(
        messages
            .iter()
            .any(|(role, text)| role == "user" && text.contains("second")),
        "运行中退出时，已提交的最新 user 必须已经落盘：{messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|(_, text)| text.contains("SECOND_REPLY")),
        "第二条 assistant 尚未完成，不应出现：{messages:?}"
    );

    let resume_script = serde_json::json!([
        {"waitStable":{"quietMs":1500,"timeoutMs":60000}},
        {"text":"\u{0004}"},{"delayMs":800}
    ]);
    let (resume_screen, resume_code) = run_pty(
        &agent,
        &sess,
        &work,
        &home,
        &["--no-extensions", "-c"],
        resume_script,
    );
    assert_eq!(
        resume_code.trim(),
        "0",
        "`-c` 应正常退出；屏幕：\n{resume_screen}"
    );
    assert!(
        resume_screen.contains("second"),
        "`pi -c` 必须还原退出前的最新 user 消息；屏幕：\n{resume_screen}"
    );
    assert!(
        resume_screen.contains("FIRST_REPLY"),
        "`pi -c` 应同时保留上一轮回复；屏幕：\n{resume_screen}"
    );
}
