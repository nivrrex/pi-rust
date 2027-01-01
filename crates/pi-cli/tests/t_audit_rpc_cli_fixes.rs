//! 审计修复：RPC 运行时模型状态/溢出恢复/自动压缩开关/真实退出码，
//! 以及 print `--session` 恢复会话头 cwd 与缺失 cwd 报错。
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

type Responder = Arc<dyn Fn(&serde_json::Value, usize) -> (u16, String, String) + Send + Sync>;

struct MockServer {
    port: u16,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl MockServer {
    fn start(responder: Responder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let requests_in = Arc::clone(&requests);
        std::thread::spawn(move || {
            let counter = AtomicUsize::new(0);
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let reqs = Arc::clone(&requests_in);
                let responder = Arc::clone(&responder);
                let index = counter.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || handle_connection(stream, &reqs, &responder, index));
            }
        });
        Self { port, requests }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }
}

fn handle_connection(
    mut stream: TcpStream,
    requests: &Arc<Mutex<Vec<serde_json::Value>>>,
    responder: &Responder,
    index: usize,
) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let (header_end, content_length) = loop {
        let Ok(read) = stream.read(&mut chunk) else {
            return;
        };
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..position]).to_string();
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            break (position + 4, content_length);
        }
    };
    while buffer.len() < header_end + content_length {
        let Ok(read) = stream.read(&mut chunk) else {
            return;
        };
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = String::from_utf8_lossy(&buffer[header_end..]).to_string();
    let request = serde_json::from_str::<serde_json::Value>(&body)
        .unwrap_or_else(|_| serde_json::json!({"raw": body}));
    requests.lock().expect("requests").push(request.clone());
    let (status, content_type, response_body) = responder(&request, index);
    let status_line = match status {
        200 => "200 OK",
        400 => "400 Bad Request",
        500 => "500 Internal Server Error",
        _ => "500 Internal Server Error",
    };
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
        response_body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn sse_text(content: &str, prompt_tokens: u64) -> String {
    format!(
        concat!(
            "data: {{\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
            "\"model\":\"mock\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"{content}\"}},",
            "\"finish_reason\":null}}]}}\n\n",
            "data: {{\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
            "\"model\":\"mock\",\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}],",
            "\"usage\":{{\"prompt_tokens\":{prompt_tokens},\"completion_tokens\":10,\"total_tokens\":{total}}}}}\n\n",
            "data:"
        ),
        content = content,
        prompt_tokens = prompt_tokens,
        total = prompt_tokens + 10
    )
}

fn success_reply(content: &str, prompt_tokens: u64) -> (u16, String, String) {
    (
        200,
        "text/event-stream".to_string(),
        sse_text(content, prompt_tokens),
    )
}

fn node_path() -> Option<std::path::PathBuf> {
    let output = Command::new("sh")
        .arg("-c")
        .arg("command -v node")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| std::path::PathBuf::from(text))
}

struct RpcChild {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl RpcChild {
    fn spawn(agent: &Path, work: &Path, extra_args: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pi-rs"));
        command
            .current_dir(work)
            .arg("--mode")
            .arg("rpc")
            .args(extra_args)
            .env("PI_CODING_AGENT_DIR", agent)
            .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
            .env("HOME", work.join("home"))
            .env("PI_OFFLINE", "1")
            .env("PI_EXT_TEST_LOG", agent.join("settle.log"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(node) = node_path() {
            command.env("PI_NODE", node);
        }
        let mut child = command.spawn().expect("启动 rpc");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            rx,
            seen: Vec::new(),
        }
    }

    fn send(&mut self, value: serde_json::Value) {
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{value}").expect("写 stdin");
        stdin.flush().expect("flush");
    }

    fn wait_for(
        &mut self,
        description: &str,
        mut predicate: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let line = self
                .rx
                .recv_timeout(remaining)
                .unwrap_or_else(|_| panic!("等待 {description} 超时；已见：{:?}", self.seen));
            self.seen.push(line.clone());
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if predicate(&value) {
                return value;
            }
        }
    }

    fn wait_response(&mut self, id: &str) -> serde_json::Value {
        self.wait_for(&format!("response {id}"), |value| {
            value.get("id").and_then(serde_json::Value::as_str) == Some(id)
        })
    }

    fn wait_settled(&mut self) {
        self.wait_for("agent_settled", |value| {
            value.get("type").and_then(serde_json::Value::as_str) == Some("agent_settled")
        });
    }
}

impl Drop for RpcChild {
    fn drop(&mut self) {
        self.stdin.take();
        for _ in 0..20 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_agent(agent: &Path, work: &Path, models: serde_json::Value, settings: serde_json::Value) {
    for dir in [agent, work, &work.join("sessions"), &work.join("home")] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    std::fs::write(agent.join("models.json"), models.to_string()).expect("models.json");
    std::fs::write(agent.join("settings.json"), settings.to_string()).expect("settings.json");
}

fn write_session(path: &Path, cwd: &Path, turns: usize, answer: &str, prompt_tokens: u64) {
    let header = serde_json::json!({
        "type": "session",
        "id": "s0",
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let mut lines = vec![header.to_string()];
    let mut parent = "s0".to_string();
    for turn in 1..=turns {
        let user_id = format!("u{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": user_id,
                "parentId": parent,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": format!("第{turn}问 {}", "x".repeat(400)) }] },
            })
            .to_string(),
        );
        let assistant_id = format!("a{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": assistant_id,
                "parentId": user_id,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": format!("{answer} {turn}") }],
                    "api": "openai-completions",
                    "provider": "p",
                    "model": "m",
                    "usage": {
                        "input": prompt_tokens, "output": 20, "cacheRead": 0, "cacheWrite": 0,
                        "totalTokens": prompt_tokens + 20,
                        "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 }
                    },
                    "stopReason": "stop",
                    "timestamp": 0,
                },
            })
            .to_string(),
        );
        parent = assistant_id;
    }
    let _ = parent;
    std::fs::write(path, lines.join("\n") + "\n").expect("写会话");
}

#[test]
fn rpc_set_model_and_cycle_model_update_runtime_requests_and_state() {
    let server = MockServer::start(Arc::new(|_request, _index| success_reply("ok", 100)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {
            "p1": {
                "baseUrl": server.base_url(),
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{"id": "m1", "maxTokens": 111, "input": ["text"]}],
            },
            "p2": {
                "baseUrl": server.base_url(),
                "api": "openai-completions",
                "apiKey": "k",
                "models": [{"id": "m2", "maxTokens": 222, "reasoning": true, "input": ["text", "image"]}],
            },
        }}),
        serde_json::json!({
            "defaultProvider": "p1",
            "defaultModel": "m1",
            "defaultThinkingLevel": "low",
            "compaction": {"enabled": false},
        }),
    );
    let mut rpc = RpcChild::spawn(&agent, &work, &["--no-session"]);
    rpc.send(
        serde_json::json!({"id": "s1", "type": "set_model", "provider": "p2", "modelId": "m2"}),
    );
    let response = rpc.wait_response("s1");
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["id"], "m2");

    rpc.send(serde_json::json!({"id": "g1", "type": "get_state"}));
    let state = rpc.wait_response("g1");
    assert_eq!(state["data"]["model"]["id"], "m2");
    assert_eq!(state["data"]["model"]["maxTokens"], 222);
    assert_eq!(state["data"]["thinkingLevel"], "low");

    rpc.send(serde_json::json!({"id": "l1", "type": "get_available_thinking_levels"}));
    let levels = rpc.wait_response("l1");
    assert!(
        levels["data"]["levels"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item == "high")),
        "切换后的推理模型应提供思考档位：{levels}"
    );

    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "hello"}));
    rpc.wait_settled();
    let first = server.requests.lock().expect("requests")[0].clone();
    assert_eq!(first["model"], "m2");
    assert_eq!(first["max_completion_tokens"], 222);
    assert_eq!(first["reasoning_effort"], "low");
    assert_eq!(first["messages"][0]["role"], "developer");

    rpc.send(serde_json::json!({"id": "c1", "type": "cycle_model"}));
    let cycled = rpc.wait_response("c1");
    assert_eq!(cycled["success"], true, "{cycled}");
    assert_eq!(
        cycled["data"]["model"]["id"], "m1",
        "从当前模型 m2 循环应回到 m1：{cycled}"
    );

    rpc.send(serde_json::json!({"id": "g2", "type": "get_state"}));
    let state = rpc.wait_response("g2");
    assert_eq!(state["data"]["model"]["id"], "m1");

    rpc.send(serde_json::json!({"id": "p2", "type": "prompt", "message": "again"}));
    rpc.wait_settled();
    let requests = server.requests.lock().expect("requests");
    let second = requests.last().expect("request").clone();
    assert_eq!(second["model"], "m1");
    assert_eq!(second["max_completion_tokens"], 111);
    assert_eq!(second["messages"][0]["role"], "system");
    assert!(second.get("reasoning_effort").is_none());
}

#[test]
fn rpc_overflow_compaction_retries_the_turn() {
    let server = MockServer::start(Arc::new(|request, index| {
        let raw = request.to_string();
        if raw.contains("<conversation>") {
            return success_reply("## Goal\\n- 压缩摘要", 900);
        }
        if index == 0 {
            return (
                400,
                "application/json".to_string(),
                "{\"error\":{\"message\":\"preflight rejected: prompt is too long — estimated 322877 prompt tokens exceeds the model's maximum safe input of 321584 tokens (context 20000, max_tokens 1024)\",\"type\":\"invalid_request_error\",\"code\":\"context_length_exceeded\"}}".to_string(),
            );
        }
        success_reply("RECOVERED", 900)
    }));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m", "contextWindow": 20000, "maxTokens": 1024}],
        }}}),
        serde_json::json!({
            "defaultProvider": "p",
            "defaultModel": "m",
            "compaction": {"enabled": true, "reserveTokens": 1000, "keepRecentTokens": 1},
        }),
    );
    let session = work.join("sessions").join("s.jsonl");
    write_session(&session, &work, 3, "答", 100);
    let mut rpc = RpcChild::spawn(&agent, &work, &["--session", session.to_str().unwrap()]);
    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "继续"}));
    rpc.wait_settled();
    let joined = rpc.seen.join("\n");
    assert!(
        joined.contains("compaction_start") && joined.contains("\"willRetry\":true"),
        "溢出压缩应发起并标记 willRetry：{joined}"
    );
    assert!(
        joined.contains("RECOVERED"),
        "压缩后应重跑回合并成功：{joined}"
    );
    let session_text = std::fs::read_to_string(&session).expect("会话");
    assert!(
        session_text.contains("\"type\":\"compaction\""),
        "应写入压缩条目"
    );
    assert!(
        session_text.contains("\"type\":\"context_edit\""),
        "压缩前应省略失败的助手条目"
    );
    {
        let requests = server.requests.lock().expect("requests");
        assert!(
            requests.len() >= 3,
            "应有一次主请求、一次摘要请求、一次重跑：{}",
            requests.len()
        );
        let last = requests.last().expect("last");
        assert!(
            last.to_string().contains("压缩摘要") || last.to_string().contains("Goal"),
            "重跑请求应带压缩摘要：{last}"
        );
        assert_eq!(last["model"], "m");
    }

    // 压缩重试成功后，后续 prompt 仍能把新消息追加进会话文件（written 基准正确）。
    rpc.send(serde_json::json!({"id": "p2", "type": "prompt", "message": "下一轮"}));
    rpc.wait_settled();
    let session_after = std::fs::read_to_string(&session).expect("会话");
    let recovered_assistants = session_after
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|entry| entry.get("type").and_then(|v| v.as_str()) == Some("message"))
        .filter(|entry| {
            entry.pointer("/message/role").and_then(|v| v.as_str()) == Some("assistant")
                && entry["message"]["content"]
                    .to_string()
                    .contains("RECOVERED")
        })
        .count();
    assert_eq!(
        recovered_assistants, 2,
        "第二轮成功回复应追加到会话：{session_after}"
    );
    let requests_after = server.requests.lock().expect("requests");
    let final_request = requests_after.last().expect("last");
    assert!(
        final_request.to_string().contains("RECOVERED"),
        "第二个 prompt 应带上一轮回复上下文：{final_request}"
    );
}

#[test]
fn rpc_auto_compaction_toggle_disables_post_turn_compaction() {
    let server = MockServer::start(Arc::new(|_request, _index| success_reply("ok", 19500)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m", "contextWindow": 20000, "maxTokens": 1024}],
        }}}),
        serde_json::json!({
            "defaultProvider": "p",
            "defaultModel": "m",
            "compaction": {"enabled": true, "reserveTokens": 1000, "keepRecentTokens": 1},
        }),
    );
    let session = work.join("sessions").join("s.jsonl");
    write_session(&session, &work, 2, "答", 100);
    let mut rpc = RpcChild::spawn(&agent, &work, &["--session", session.to_str().unwrap()]);
    rpc.send(serde_json::json!({"id": "a1", "type": "set_auto_compaction", "enabled": false}));
    rpc.wait_response("a1");
    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "hi"}));
    rpc.wait_settled();
    let joined = rpc.seen.join("\n");
    assert!(
        !joined.contains("compaction_start"),
        "关闭自动压缩后回合后不应压缩：{joined}"
    );
    let session_text = std::fs::read_to_string(&session).expect("会话");
    assert!(!session_text.contains("\"type\":\"compaction\""));
}

#[test]
fn rpc_bash_reports_real_exit_code() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": "http://127.0.0.1:9/v1",
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "p", "defaultModel": "m"}),
    );
    let mut rpc = RpcChild::spawn(&agent, &work, &["--no-session"]);
    rpc.send(serde_json::json!({"id": "b1", "type": "bash", "command": "exit 7"}));
    let response = rpc.wait_response("b1");
    assert_eq!(response["success"], true, "{response}");
    assert_eq!(response["data"]["exitCode"], 7, "{response}");
    assert_eq!(response["data"]["cancelled"], false);
}

#[test]
fn print_session_uses_header_cwd_and_rejects_missing_header_cwd() {
    let server = MockServer::start(Arc::new(|_request, _index| success_reply("ok", 100)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    let recorded = tmp.path().join("recorded");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "p", "defaultModel": "m", "compaction": {"enabled": false}}),
    );
    std::fs::create_dir_all(&recorded).expect("recorded");
    let session = tmp.path().join("s.jsonl");
    write_session(&session, &recorded, 1, "答", 100);
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .args(["-p", "hi", "--session", session.to_str().unwrap()])
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
        .env("HOME", work.join("home"))
        .env("PI_OFFLINE", "1")
        .stdin(Stdio::null())
        .output()
        .expect("运行 print");
    assert!(
        output.status.success(),
        "print 应成功：stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let captured = server.requests.lock().expect("requests")[0].clone();
    let system = captured["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(
        system.contains(&format!("<cwd>\n{}\n</cwd>", recorded.display())),
        "系统提示应使用会话头 cwd：{system}"
    );

    let broken = tmp.path().join("broken.jsonl");
    write_session(
        &broken,
        Path::new("/nonexistent/pi-rust-audit-cwd"),
        1,
        "答",
        100,
    );
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .args(["-p", "hi", "--session", broken.to_str().unwrap()])
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
        .env("HOME", work.join("home"))
        .env("PI_OFFLINE", "1")
        .stdin(Stdio::null())
        .output()
        .expect("运行 print");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "Stored session working directory does not exist: /nonexistent/pi-rust-audit-cwd"
        ),
        "stderr={stderr}"
    );
}

#[test]
fn rpc_settle_continue_persists_entries_and_runs_once_more() {
    if node_path().is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let server = MockServer::start(Arc::new(|_request, index| {
        if index == 0 {
            success_reply("FIRST", 10)
        } else {
            success_reply("SECOND", 10)
        }
    }));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "p", "defaultModel": "m", "compaction": {"enabled": false}}),
    );
    let ext = agent.join("extensions/settle");
    std::fs::create_dir_all(&ext).expect("ext dir");
    std::fs::write(
        ext.join("index.mjs"),
        r#"import fs from "node:fs";
let continued = false;
export default function (pi) {
  pi.on("agent_before_settle", (event) => {
    fs.appendFileSync(process.env.PI_EXT_TEST_LOG, `settle:${event.outcome}\n`);
    if (continued) return undefined;
    continued = true;
    return {
      entries: [{ type: "custom_message", customType: "handoff-gate", content: "NUDGE_CONTINUE", display: false }],
      continue: true,
    };
  });
}
"#,
    )
    .expect("write ext");
    let log = agent.join("settle.log");
    let session = work.join("sessions").join("s.jsonl");
    write_session(&session, &work, 1, "答", 100);
    let mut rpc = RpcChild::spawn(&agent, &work, &["--session", session.to_str().unwrap()]);
    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "hi"}));
    rpc.wait_settled();
    rpc.send(serde_json::json!({"id": "g1", "type": "get_state"}));
    rpc.wait_response("g1");
    let settled_count = rpc
        .seen
        .iter()
        .filter(|line| line.contains("\"type\":\"agent_settled\""))
        .count();
    assert_eq!(
        settled_count, 1,
        "整轮只应发一次 agent_settled：{:?}",
        rpc.seen
    );
    let requests = server.requests.lock().expect("requests");
    assert_eq!(requests.len(), 2, "settle 续跑应触发第二轮请求");
    assert!(
        requests[1].to_string().contains("NUDGE_CONTINUE"),
        "第二轮请求应包含 settle custom_message：{}",
        requests[1]
    );
    let session_text = std::fs::read_to_string(&session).expect("会话");
    assert!(
        session_text.contains("NUDGE_CONTINUE") && session_text.contains("custom_message"),
        "settle custom_message 应持久化到会话：{session_text}"
    );
    let log_text = std::fs::read_to_string(&log).expect("ext log");
    assert_eq!(
        log_text.matches("settle:").count(),
        2,
        "边界应派发两次：{log_text}"
    );
}

#[test]
fn rpc_settle_invalid_continuation_reports_error_and_stops() {
    if node_path().is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let server = MockServer::start(Arc::new(|_request, _index| success_reply("ONLY", 10)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "p", "defaultModel": "m", "compaction": {"enabled": false}}),
    );
    let ext = agent.join("extensions/settle-invalid");
    std::fs::create_dir_all(&ext).expect("ext dir");
    std::fs::write(
        ext.join("index.mjs"),
        r#"export default function (pi) {
  pi.on("agent_before_settle", () => ({ entries: [], continue: true }));
}
"#,
    )
    .expect("write ext");
    let mut rpc = RpcChild::spawn(&agent, &work, &["--no-session"]);
    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "hi"}));
    rpc.wait_settled();
    let joined = rpc.seen.join("\n");
    assert!(
        joined.contains("without runnable model context"),
        "非法续跑应报告 extension_error：{joined}"
    );
    assert_eq!(
        server.requests.lock().expect("requests").len(),
        1,
        "非法续跑不应再发请求"
    );
}

#[test]
fn settle_outcome_reports_error_stop_reason() {
    if node_path().is_none() {
        eprintln!("跳过：本机没有 node");
        return;
    }
    let server = MockServer::start(Arc::new(|_request, _index| {
        (
            400,
            "application/json".to_string(),
            "{\"error\":{\"message\":\"invalid request\"}}".to_string(),
        )
    }));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({
            "defaultProvider": "p",
            "defaultModel": "m",
            "compaction": {"enabled": false},
            "retry": {"enabled": false},
        }),
    );
    let ext = agent.join("extensions/settle-outcome");
    std::fs::create_dir_all(&ext).expect("ext dir");
    std::fs::write(
        ext.join("index.mjs"),
        r#"import fs from "node:fs";
export default function (pi) {
  pi.on("agent_before_settle", (event) => {
    fs.appendFileSync(process.env.PI_EXT_TEST_LOG, `outcome:${event.outcome}\n`);
  });
}
"#,
    )
    .expect("write ext");
    let log = agent.join("settle.log");
    let mut rpc = RpcChild::spawn(&agent, &work, &["--no-session"]);
    rpc.send(serde_json::json!({"id": "p1", "type": "prompt", "message": "hi"}));
    rpc.wait_settled();
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        log_text.contains("outcome:error"),
        "错误收尾时 outcome 应为 error：{log_text}"
    );
}

fn write_session_with_id(path: &Path, id: &str, cwd: &Path, answer: &str) {
    let header = serde_json::json!({
        "type": "session",
        "id": id,
        "parentId": serde_json::Value::Null,
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": cwd.display().to_string(),
        "version": 3,
    });
    let user = serde_json::json!({
        "type": "message",
        "id": "u1",
        "parentId": id,
        "timestamp": "2026-01-01T00:00:00Z",
        "message": { "role": "user", "content": [{ "type": "text", "text": "旧问题" }] },
    });
    let assistant = serde_json::json!({
        "type": "message",
        "id": "a1",
        "parentId": "u1",
        "timestamp": "2026-01-01T00:00:01Z",
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": answer }],
            "api": "openai-completions",
            "provider": "p",
            "model": "m",
            "usage": {
                "input": 10, "output": 2, "cacheRead": 0, "cacheWrite": 0,
                "totalTokens": 12,
                "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0 }
            },
            "stopReason": "stop",
            "timestamp": 0,
        },
    });
    std::fs::write(path, format!("{}\n{}\n{}\n", header, user, assistant)).expect("写会话");
}

#[test]
fn session_prefix_resolves_and_fork_validates_conflicts_and_target_id() {
    let server = MockServer::start(Arc::new(|_request, _index| success_reply("ok", 100)));
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"p": {
            "baseUrl": server.base_url(),
            "api": "openai-completions",
            "apiKey": "k",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "p", "defaultModel": "m", "compaction": {"enabled": false}}),
    );
    let session = work
        .join("sessions")
        .join("2026-01-01T00-00-00-000Z_abcdef12-3456-7890-abcd-ef1234567890.jsonl");
    write_session_with_id(
        &session,
        "abcdef12-3456-7890-abcd-ef1234567890",
        &work,
        "旧回答",
    );
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_pi-rs"))
            .current_dir(&work)
            .args(args)
            .env("PI_CODING_AGENT_DIR", &agent)
            .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
            .env("HOME", work.join("home"))
            .env("PI_OFFLINE", "1")
            .stdin(Stdio::null())
            .output()
            .expect("运行 pi-rs")
    };
    let output = run(&["-p", "hi", "--session", "abcdef12"]);
    assert!(
        output.status.success(),
        "前缀应解析到会话文件：stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let captured = server.requests.lock().expect("requests")[0].clone();
    assert!(
        captured.to_string().contains("旧回答"),
        "恢复的会话上下文应进入请求：{captured}"
    );

    let output = run(&["-p", "hi", "--session", "no-such-id"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("No session found matching 'no-such-id'")
    );

    let output = run(&[
        "--fork",
        "abcdef12",
        "--session",
        session.to_str().unwrap(),
        "-p",
        "hi",
    ]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("Error: --fork cannot be combined with --session"));

    let target_id = "forked-target-id-0001";
    let before: Vec<_> = std::fs::read_dir(work.join("sessions"))
        .expect("sessions")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    let output = run(&["--fork", "abcdef12", "--session-id", target_id, "-p", "hi"]);
    assert!(
        output.status.success(),
        "按前缀 fork 应成功：stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after: Vec<_> = std::fs::read_dir(work.join("sessions"))
        .expect("sessions")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| !before.contains(path))
        .collect();
    assert_eq!(after.len(), 1, "应生成一个 fork 会话：{after:?}");
    let text = std::fs::read_to_string(&after[0]).expect("读 fork 会话");
    assert!(text.contains(&format!("\"id\":\"{target_id}\"")));
    assert!(text.contains("旧回答"), "fork 应复制源条目：{text}");
    assert!(
        text.contains(&session.display().to_string()),
        "parentSession 指向源：{text}"
    );

    let output = run(&["--fork", "abcdef12", "--session-id", target_id, "-p", "hi"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains(&format!("Session already exists with id '{target_id}'")));
}

#[test]
fn list_models_uses_provider_specific_env_credentials() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    std::fs::create_dir_all(&agent).expect("agent");
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(tmp.path())
        .args(["--list-models"])
        .env_clear()
        .env("HOME", tmp.path().join("home"))
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("OPENROUTER_API_KEY", "or-key")
        .stdin(Stdio::null())
        .output()
        .expect("运行 list-models");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.to_lowercase().contains("openrouter"),
        "OPENROUTER_API_KEY 应让内置 openrouter 模型可用：{text}"
    );
}

#[tokio::test]
async fn anthropic_auth_token_env_sends_bearer_not_x_api_key() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let captured = Arc::new(Mutex::new(String::new()));
    let capture = Arc::clone(&captured);
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let read = stream.read(&mut chunk).expect("read");
            assert!(read > 0);
            buf.extend_from_slice(&chunk[..read]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        *capture.lock().expect("lock") = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"m\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    let tmp = tempfile::tempdir().expect("tempdir");
    let agent = tmp.path().join("agent");
    let work = tmp.path().join("work");
    write_agent(
        &agent,
        &work,
        serde_json::json!({"providers": {"anthropic": {
            "baseUrl": format!("http://127.0.0.1:{port}"),
            "api": "anthropic-messages",
            "models": [{"id": "m"}],
        }}}),
        serde_json::json!({"defaultProvider": "anthropic", "defaultModel": "m", "compaction": {"enabled": false}}),
    );
    let output = Command::new(env!("CARGO_BIN_EXE_pi-rs"))
        .current_dir(&work)
        .args(["-p", "hi"])
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", work.join("sessions"))
        .env("HOME", work.join("home"))
        .env("PI_OFFLINE", "1")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN")
        .env("ANTHROPIC_AUTH_TOKEN", "tok-123")
        .stdin(Stdio::null())
        .output()
        .expect("运行 print");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let headers = captured.lock().expect("lock").clone();
    assert!(
        headers
            .to_ascii_lowercase()
            .contains("authorization: bearer tok-123"),
        "应发送 Authorization Bearer：{headers}"
    );
    assert!(
        !headers.to_ascii_lowercase().contains("x-api-key"),
        "auth token 不应同时发 x-api-key：{headers}"
    );
}
