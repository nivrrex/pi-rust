//! F487：TUI 回合尾部的 Working(false)/队列竞态与排队提交草稿保护。
//!
//! 修复前：
//! 1. 回合在尾部工作（上下文估算 + 全量 `session_usage_totals` 重读）开始前就发
//!    `Working(false)`，尾部结束又发第二条；大 session 下第一条会启动排队消息的
//!    下一回合，第二条迟到后把新回合的 `busy` 清掉，随后输入被并发启动。
//! 2. 排队提交要求 `state.input.is_empty()`；编辑器有草稿时排队消息永远不提交。
//!
//! 这里用真实 PTY + 可控延迟 mock provider 复现，并用写入器回归验证增量用量统计。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[derive(Clone)]
struct RecordedRequest {
    seq: usize,
    at: Instant,
    raw: String,
}

fn request_complete(raw: &[u8]) -> bool {
    let text = String::from_utf8_lossy(raw);
    let Some(header_end) = text.find("\r\n\r\n") else {
        return false;
    };
    let content_length = text[..header_end]
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    raw.len() >= header_end + 4 + content_length
}

fn read_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if request_complete(&raw) {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}

fn user_prompts(raw: &str) -> Vec<String> {
    let Some((_, body)) = raw.split_once("\r\n\r\n") else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(messages) = value.get("messages").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for message in messages {
        if message.get("role").and_then(|v| v.as_str()) != Some("user") {
            continue;
        }
        let Some(content) = message.get("content") else {
            continue;
        };
        if let Some(text) = content.as_str() {
            out.push(text.to_string());
        } else if let Some(blocks) = content.as_array() {
            let text = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("");
            if !text.is_empty() {
                out.push(text);
            }
        }
    }
    out
}

fn respond(stream: &mut TcpStream, text: &str) {
    let body = format!(
        concat!(
            "data: {{\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
            "\"model\":\"mock-model\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":{text:?}}},",
            "\"finish_reason\":null}}]}}\n\n",
            "data: {{\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
            "\"model\":\"mock-model\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],",
            "\"usage\":{{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}}}\n\n",
            "data: [DONE]\n\n"
        ),
        text = text
    );
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn spawn_mock(delays: Vec<Duration>) -> (u16, Arc<Mutex<Vec<RecordedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
    let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let next_seq = Arc::new(AtomicUsize::new(1));
    let requests_for_thread = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let seq = next_seq.fetch_add(1, Ordering::SeqCst);
            let requests = Arc::clone(&requests_for_thread);
            let delay = delays
                .get(seq.saturating_sub(1))
                .copied()
                .unwrap_or(Duration::from_millis(50));
            std::thread::spawn(move || {
                let raw = read_request(&mut stream);
                if let Ok(mut guard) = requests.lock() {
                    guard.push(RecordedRequest {
                        seq,
                        at: Instant::now(),
                        raw,
                    });
                }
                std::thread::sleep(delay);
                respond(&mut stream, &format!("reply{seq}"));
            });
        }
    });
    (port, requests)
}

fn write_agent(agent: &Path, port: u16) {
    std::fs::create_dir_all(agent).expect("建 agent 目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"openai-completions","defaultModel":"mock-model"}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        format!(
            r#"{{"providers":{{"openai-completions":{{"baseUrl":"http://127.0.0.1:{port}/v1",
                "api":"openai-completions","apiKey":"k",
                "models":[{{"id":"mock-model","input":["text"],"contextWindow":200000}}]}}}}}}"#
        ),
    )
    .expect("写 models");
}

fn write_session(path: &Path, cwd: &Path, extra_line: Option<&str>) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s-f487",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let mut body = header.to_string();
    if let Some(line) = extra_line {
        body.push('\n');
        body.push_str(line);
    }
    body.push('\n');
    std::fs::write(path, body).expect("写会话");
}

fn run_tui(
    tmp: &Path,
    port: u16,
    session: &Path,
    keys: &str,
    cols: u16,
    rows: u16,
) -> (PathBuf, PathBuf) {
    let agent = tmp.join("agent");
    let sess = tmp.join("sessions");
    let work = tmp.join("work");
    let home = tmp.join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent, port);
    let keys_path = tmp.join("keys.json");
    std::fs::write(&keys_path, keys).expect("写 keys");
    let raw = tmp.join("raw.bin");
    let code = tmp.join("code.txt");
    let marks = tmp.join("marks.jsonl");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg(cols.to_string())
        .arg("--rows")
        .arg(rows.to_string())
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys_path)
        .arg("--marks")
        .arg(&marks)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(session)
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    (raw, marks)
}

fn screen_at_mark(bytes: &[u8], marks_path: &Path, name: &str, cols: u16, rows: u16) -> String {
    let marks = std::fs::read_to_string(marks_path).unwrap_or_default();
    let offset = marks
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("name").and_then(serde_json::Value::as_str) == Some(name))
        .and_then(|value| value.get("offset").and_then(serde_json::Value::as_u64))
        .map_or(bytes.len(), |offset| offset as usize)
        .min(bytes.len());
    let mut parser = vt100::Parser::new(rows, cols, 0);
    parser.process(&bytes[..offset]);
    parser.screen().contents()
}

/// 尾部工作期间旧 Working(false) 不得清掉下一回合的 busy，第三条输入必须排队。
#[test]
fn stale_working_false_does_not_clear_the_next_turn() {
    let (port, requests) = spawn_mock(vec![
        Duration::from_millis(800),
        Duration::from_millis(3000),
        Duration::from_millis(50),
    ]);
    let tmp = tempfile::tempdir().expect("临时目录");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).expect("建 work");
    let session = tmp.path().join("large.jsonl");
    // 24 MiB 的 session_info 行：旧实现每回合尾部全量重读，拉长 settle 窗口。
    let big = "x".repeat(24 * 1024 * 1024);
    let info = format!(
        r#"{{"type":"session_info","id":"info1","parentId":null,"timestamp":"2026-01-01T00:00:01Z","name":"{big}"}}"#
    );
    write_session(&session, &work, Some(&info));
    let keys = r#"[{"waitFor":{"contains":"Pi can explain","timeoutMs":60000}},
        {"waitStable":{"quietMs":500,"timeoutMs":10000}},
        {"text":"first"},{"delayMs":100},{"text":"\r"},
        {"delayMs":250},{"text":"second"},{"delayMs":100},{"text":"\r"},
        {"delayMs":1800},
        {"text":"third"},{"delayMs":100},{"text":"\r"},
        {"delayMs":900},
        {"text":"\u0003"},{"delayMs":100},{"text":"\u0003"},{"delayMs":500}]"#;
    let (_raw, _marks) = run_tui(tmp.path(), port, &session, keys, 100, 30);

    let requests = requests.lock().expect("请求锁").clone();
    assert_eq!(
        requests.len(),
        2,
        "第三条输入在第二回合仍在等待时必须排队，不能并发发出；实际请求：{:?}",
        requests
            .iter()
            .map(|request| (request.seq, request.at, user_prompts(&request.raw)))
            .collect::<Vec<_>>()
    );
    assert_eq!(user_prompts(&requests[0].raw), vec!["first".to_string()]);
    assert_eq!(
        user_prompts(&requests[1].raw),
        vec!["first".to_string(), "second".to_string()]
    );
}

/// 编辑器有草稿时排队消息仍须提交，并保留草稿不丢。
#[test]
fn queued_message_submits_even_with_editor_draft() {
    let (port, requests) = spawn_mock(vec![
        Duration::from_millis(600),
        Duration::from_millis(2500),
        Duration::from_millis(50),
    ]);
    let tmp = tempfile::tempdir().expect("临时目录");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).expect("建 work");
    let session = tmp.path().join("draft.jsonl");
    write_session(&session, &work, None);
    let keys = r#"[{"waitFor":{"contains":"Pi can explain","timeoutMs":60000}},
        {"waitStable":{"quietMs":500,"timeoutMs":10000}},
        {"text":"first"},{"delayMs":100},{"text":"\r"},
        {"delayMs":250},{"text":"second"},{"delayMs":100},{"text":"\r"},
        {"delayMs":100},{"text":"draft"},{"delayMs":1500},
        {"mark":"after-queue"},{"delayMs":200},
        {"text":"\u0003"},{"delayMs":100},{"text":"\u0003"},{"delayMs":500}]"#;
    let (raw, marks) = run_tui(tmp.path(), port, &session, keys, 100, 30);

    let requests = requests.lock().expect("请求锁").clone();
    assert_eq!(
        requests.len(),
        2,
        "草稿存在时第二条排队消息仍应提交；实际请求：{:?}",
        requests
            .iter()
            .map(|request| (request.seq, request.at))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        user_prompts(&requests[1].raw),
        vec!["first".to_string(), "second".to_string()]
    );
    let raw_bytes = std::fs::read(&raw).unwrap_or_default();
    let screen = screen_at_mark(&raw_bytes, &marks, "after-queue", 100, 30);
    assert!(
        screen.contains("draft"),
        "排队消息提交后编辑器草稿必须保留。屏幕：\n{screen}"
    );
}

/// 增量用量统计在追加与文件重写后仍给出正确结果。
#[test]
fn usage_totals_cache_tracks_appends_and_rewrites() {
    use pi_ai::message::Message;
    let dir = tempfile::tempdir().expect("临时目录");
    let sessions = dir.path().join("sessions");
    std::fs::create_dir_all(&sessions).expect("建目录");
    let mut writer =
        pi_cli::session_writer::SessionWriter::create(&sessions, dir.path(), "p", "m", "off")
            .expect("建会话");
    let assistant = |input: u64, output: u64| {
        Message::Assistant(Box::new(pi_ai::types::AssistantMessage {
            role: "assistant".to_string(),
            content: vec![pi_ai::types::Content::Text {
                text: "ok".to_string(),
                text_signature: None,
            }],
            api: "openai-completions".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            response_model: None,
            usage: pi_ai::types::Usage {
                input,
                output,
                cache_read: 0,
                cache_write: 0,
                cache_write_1h: None,
                reasoning: None,
                total_tokens: input + output,
                cost: pi_ai::types::Cost::default(),
            },
            stop_reason: pi_ai::types::StopReason::Stop,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            response_id: None,
            timestamp: 2,
        }))
    };
    writer.append_message(&assistant(10, 2)).expect("写第一条");
    let path = writer.path().to_path_buf();
    let first = pi_cli::session_writer::session_usage_totals(&path);
    assert_eq!((first.input, first.output), (10, 2));
    writer.append_message(&assistant(20, 3)).expect("写第二条");
    let second = pi_cli::session_writer::session_usage_totals(&path);
    assert_eq!((second.input, second.output), (30, 5));

    let header = serde_json::json!({
        "type": "session", "id": "s-rewrite", "parentId": null,
        "timestamp": "2026-01-01T00:00:00Z", "cwd": dir.path().display().to_string(), "version": 3,
    });
    let rewritten = serde_json::json!({
        "type": "message", "id": "a9", "parentId": null, "timestamp": "2026-01-01T00:00:01Z",
        "message": {
            "role": "assistant", "content": [{"type": "text", "text": "new"}],
            "api": "openai-completions", "provider": "p", "model": "m",
            "usage": {"input": 7, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 8,
                      "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}},
            "stopReason": "stop", "timestamp": 2,
        }
    });
    std::fs::write(&path, format!("{header}\n{rewritten}\n")).expect("重写会话");
    let third = pi_cli::session_writer::session_usage_totals(&path);
    assert_eq!((third.input, third.output), (7, 1));
}
