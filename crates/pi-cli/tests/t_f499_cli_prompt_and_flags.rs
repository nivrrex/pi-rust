//! F499：print 多 prompt / 管道 stdin / 恢复会话 text 输出 / `--name` 与参数诊断对齐 ref。
//!
//! 对照基准（ref 0.87.1）：
//! - `cli/initial-message.ts:20-41`：stdin(trim 后非空) + fileText + 第一个位置参数组成 initialMessage，
//!   并从 `parsed.messages` shift 掉首项；空 initialMessage（空串）不发送。
//! - `modes/print-mode.ts:131-155`：initialMessage 非空则先发，随后逐个发送剩余 messages；
//!   text 输出只取 `state.messages` **最后一条** assistant 的 text 块；最后一条为 error/aborted 时退出 1。
//! - `main.ts:66-96,92,694-700`：管道 stdin 取 `data.trim() || undefined`；`--name` trim 后非空写入
//!   `session_info`，空白报 `Error: --name requires a non-empty value` 退出 1。
//! - `main.ts:607-619,857` 与 `cli/args.ts:92-108,157-166,213-221`：所有解析诊断（含 Warning）在
//!   version/help 前打印；有 error 退出 1；version 优先于 export/help。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct MockServer {
    addr: std::net::SocketAddr,
    stop: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<Value>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn last_user_text(body: &Value) -> String {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return String::new();
    };
    for msg in messages.iter().rev() {
        if msg.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        return match msg.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(items)) => items
                .iter()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(""),
            _other => String::new(),
        };
    }
    String::new()
}

fn handle_client(mut stream: TcpStream, requests: &Arc<Mutex<Vec<Value>>>) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("设置超时");
    let mut reader = BufReader::new(stream.try_clone().expect("克隆流"));
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some(value) = trimmed.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0_u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).expect("读请求体");
    }
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = format!("reply:{}", last_user_text(&value));
    if let Ok(mut guard) = requests.lock() {
        guard.push(value);
    }
    let c1 = serde_json::to_string(&json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": reply}, "finish_reason": null}]
    }))
    .expect("序列化");
    let c2 = serde_json::to_string(&json!({
        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
    .expect("序列化");
    let payload = format!("data: {c1}\n\ndata: {c2}\n\ndata: [DONE]\n\n");
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(response.as_bytes()).expect("写响应");
}

fn start_mock() -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定端口");
    listener.set_nonblocking(true).expect("非阻塞监听");
    let addr = listener.local_addr().expect("本地地址");
    let stop = Arc::new(AtomicBool::new(false));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stop_bg = Arc::clone(&stop);
    let requests_bg = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => handle_client(stream, &requests_bg),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    MockServer {
        addr,
        stop,
        requests,
        handle: Some(handle),
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    work: PathBuf,
    agent: PathBuf,
    sessions: PathBuf,
}

fn make_fixture(mock_port: u16) -> Fixture {
    let tmp = tempfile::tempdir().expect("临时目录");
    let root = tmp.path().to_path_buf();
    let work = root.join("work");
    let agent = root.join("agent");
    let sessions = root.join("sessions");
    let home = root.join("home");
    for dir in [&work, &agent, &sessions, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(
        agent.join("models.json"),
        serde_json::to_string(&json!({
            "providers": {"p": {
                "baseUrl": format!("http://127.0.0.1:{mock_port}/v1"),
                "api": "openai-completions",
                "apiKey": "K",
                "models": [{"id": "m", "contextWindow": 10000, "maxTokens": 100}]
            }}
        }))
        .expect("序列化 models"),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"defaultProvider":"p","defaultModel":"m","quietStartup":true,"compaction":{"enabled":false}}"#,
    )
    .expect("写 settings");
    Fixture {
        _tmp: tmp,
        root: root.clone(),
        work,
        agent,
        sessions,
    }
}

fn run_cli(f: &Fixture, args: &[&str], stdin_text: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .args(args)
        .current_dir(&f.work)
        .env("HOME", f.root.join("home"))
        .env("PI_CODING_AGENT_DIR", &f.agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &f.sessions)
        .env("PI_OFFLINE", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("启动 pi-rs");
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(stdin_text.as_bytes())
            .expect("写测试 stdin");
    }
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(15)) {
        Ok(result) => result.expect("等待 pi-rs 退出"),
        Err(error) => {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            panic!("pi 测试子进程超时未退出 pid={pid}: {error}");
        }
    }
}

fn seed_session(f: &Fixture) -> PathBuf {
    let path = f.sessions.join("seed.jsonl");
    let usage = json!({
        "input": 1, "output": 1, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 2,
        "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}
    });
    let lines = [
        json!({"type":"session","version":3,"id":"s1","timestamp":"2026-01-01T00:00:00Z","cwd":f.work}),
        json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":"old","timestamp":1}}),
        json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"oldreply"}],"api":"openai-completions","provider":"p","model":"m","usage":usage,"stopReason":"stop","timestamp":1}}),
    ];
    std::fs::write(
        &path,
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .expect("写种子会话");
    path
}

fn find_session_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            out.extend(find_session_files(&path));
        } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
    out
}

#[test]
fn multi_positional_prompts_are_sent_in_order() {
    let mock = start_mock();
    let f = make_fixture(mock.addr.port());
    let out = run_cli(
        &f,
        &["--no-extensions", "--no-session", "-p", "first", "second"],
        "",
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "reply:second\n");
    let requests = mock.requests.lock().expect("锁请求");
    assert_eq!(requests.len(), 2, "应分别发出 first、second 两轮请求");
    assert_eq!(last_user_text(&requests[0]), "first");
    assert_eq!(last_user_text(&requests[1]), "second");
}

#[test]
fn extra_empty_prompt_runs_without_emitting_empty_user_block() {
    let mock = start_mock();
    let f = make_fixture(mock.addr.port());
    let out = run_cli(
        &f,
        &["--no-extensions", "--no-session", "-p", "first", ""],
        "",
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "reply:first\n");
    let requests = mock.requests.lock().expect("锁请求");
    assert_eq!(requests.len(), 2);
    let roles: Vec<&str> = requests[1]
        .get("messages")
        .and_then(Value::as_array)
        .expect("messages")
        .iter()
        .filter_map(|m| m.get("role").and_then(Value::as_str))
        .collect();
    assert_eq!(
        roles.last(),
        Some(&"assistant"),
        "空 text user 应从请求中省略，角色为 {roles:?}"
    );
}

#[test]
fn resume_text_prints_only_last_assistant_and_no_prompt_sends_nothing() {
    let mock = start_mock();
    let f = make_fixture(mock.addr.port());
    let seed = seed_session(&f);
    let seed_str = seed.to_string_lossy().to_string();

    let out = run_cli(
        &f,
        &["--no-extensions", "--session", &seed_str, "-p", "hi"],
        "",
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "reply:hi\n");
    assert_eq!(mock.requests.lock().expect("锁请求").len(), 1);

    mock.requests.lock().expect("锁请求").clear();
    let _ = seed_session(&f); // 重新写回未追加过的种子，测试“恢复后无 prompt”
    let no_prompt = run_cli(&f, &["--no-extensions", "--session", &seed_str], "");
    assert!(
        no_prompt.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&no_prompt.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&no_prompt.stdout), "oldreply\n");
    assert!(
        mock.requests.lock().expect("锁请求").is_empty(),
        "无 prompt 不应发模型请求"
    );
}

#[test]
fn piped_stdin_is_trimmed_concatenated_and_empty_stdin_sends_nothing() {
    let mock = start_mock();
    let f = make_fixture(mock.addr.port());
    let out = run_cli(
        &f,
        &["--no-extensions", "--no-session", "-p", "ARG"],
        "  PIPED  \n",
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "reply:PIPEDARG\n");

    mock.requests.lock().expect("锁请求").clear();
    let empty = run_cli(&f, &["--no-extensions", "--no-session", "-p"], "");
    assert!(empty.status.success());
    assert_eq!(String::from_utf8_lossy(&empty.stdout), "");
    assert!(
        mock.requests.lock().expect("锁请求").is_empty(),
        "空白 stdin 且无参数不应发请求"
    );

    let pipe_only = run_cli(&f, &["--no-extensions", "--no-session"], "  STDIN_ONLY\n");
    assert!(pipe_only.status.success());
    assert_eq!(
        last_user_text(&mock.requests.lock().expect("锁请求")[0]),
        "STDIN_ONLY"
    );
}

#[test]
fn session_name_written_trimmed_and_blank_rejected() {
    let mock = start_mock();
    let f = make_fixture(mock.addr.port());
    let named = run_cli(
        &f,
        &["--no-extensions", "--name", "  名字甲  ", "-p", "hi"],
        "",
    );
    assert!(
        named.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&named.stderr)
    );
    let files = find_session_files(&f.sessions);
    let mut names = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(path).expect("读会话文件");
        for line in text.lines() {
            let value: Value = serde_json::from_str(line).expect("解析会话行");
            if value.get("type").and_then(Value::as_str) == Some("session_info") {
                names.push(
                    value
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                );
            }
        }
    }
    assert!(
        names.contains(&"名字甲".to_string()),
        "应写入 trim 后的 session_info，实得 {names:?}"
    );

    mock.requests.lock().expect("锁请求").clear();
    let blank = run_cli(&f, &["--no-extensions", "--name", "   ", "-p", "hi"], "");
    assert_eq!(blank.status.code(), Some(1));
    assert_eq!(blank.stdout.len(), 0);
    assert!(
        String::from_utf8_lossy(&blank.stderr).contains("Error: --name requires a non-empty value")
    );
    assert!(mock.requests.lock().expect("锁请求").is_empty());
}

#[test]
fn diagnostics_and_version_help_order_match_ref() {
    let f = make_fixture(9);

    let thinking = run_cli(&f, &["--thinking", "bogus", "--help"], "");
    assert!(thinking.status.success());
    assert!(String::from_utf8_lossy(&thinking.stderr)
        .contains("Warning: Invalid thinking level \"bogus\". Valid values: off, minimal, low, medium, high, xhigh, max"));
    assert!(String::from_utf8_lossy(&thinking.stdout).contains("Usage:"));

    let tui = run_cli(&f, &["--tui-mode", "bogus", "--help"], "");
    assert_eq!(tui.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&tui.stderr),
        "Error: Invalid TUI mode \"bogus\". Valid values: regular, fullscreen\n"
    );
    assert!(tui.stdout.is_empty());

    let mode = run_cli(&f, &["--mode", "--help"], "");
    assert_eq!(mode.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&mode.stderr),
        "Error: --mode requires text, json, or rpc\n"
    );

    let version = run_cli(&f, &["--version", "--help"], "");
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("pi-rs 0.87.1\n"));
    assert!(!String::from_utf8_lossy(&version.stdout).contains("Usage:"));
}
