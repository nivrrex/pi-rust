//! F486：`/tree` 导航后必须继续所选分支的会话日志与上下文。
//!
//! 修复前的两个问题：
//! 1. 无摘要导航只清空 `state.transcript`，没有按新叶子重建屏幕与 `history`；
//! 2. 导航到根时共享叶子被显式设为 `None`，但 `SessionWriter::take_id_and_parent`
//!    把 `None` 当成“未初始化”回落到旧 `last_id`，下一条消息又挂回旧分支。
//!
//! 本用例通过真实 PTY + 本地 mock provider 验证：选择第二问（新叶子为第一答）后，
//! 屏幕继续显示第一轮日志，下一请求只带第一轮历史，新消息追加到同一会话文件且
//! parentId 指向第一答；另用写入器单测钉住导航到根时 parentId 必须为 null。

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "集成/单元测试允许直接 unwrap/expect/panic：失败即定位，生产代码由 lint-banned 与 workspace lints 约束"
)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn spawn_mock(listener: TcpListener, requests: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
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
            if let Ok(mut guard) = requests.lock() {
                guard.push(String::from_utf8_lossy(&raw).into_owned());
            }
            let body = concat!(
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"第三答\"},",
                "\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
                "\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}\n\n",
                "data: [DONE]\n\n",
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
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

fn message_text(value: &serde_json::Value) -> Option<&str> {
    let content = value.get("message")?.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text);
    }
    content
        .as_array()?
        .iter()
        .find_map(|block| block.get("text").and_then(|text| text.as_str()))
}

fn mark_offset(marks_path: &Path, name: &str) -> Option<usize> {
    let marks = std::fs::read_to_string(marks_path).ok()?;
    marks
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("name").and_then(serde_json::Value::as_str) == Some(name))
        .and_then(|value| value.get("offset").and_then(serde_json::Value::as_u64))
        .map(|offset| offset as usize)
}

fn screen_at_mark(bytes: &[u8], marks_path: &Path, name: &str) -> String {
    let offset = mark_offset(marks_path, name)
        .unwrap_or(bytes.len())
        .min(bytes.len());
    let mut parser = vt100::Parser::new(36, 110, 0);
    parser.process(&bytes[..offset]);
    parser.screen().contents()
}

/// 真实 TUI：`/tree` 选中第二问（新叶子为第一答）后继续发送第三问。
#[test]
fn tree_navigation_continues_the_selected_branch_log_and_context() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback");
    let port = listener.local_addr().expect("本地地址").port();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    spawn_mock(listener, Arc::clone(&requests));

    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let sess = tmp.path().join("sessions");
    let work = tmp.path().join("work");
    let home = tmp.path().join("home");
    for dir in [&agent, &sess, &work, &home] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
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
    let session = sess.join("2026-01-01T00-00-00-000Z_tree.jsonl");
    let header = format!(
        r#"{{"type":"session","id":"s-tree","parentId":null,"timestamp":"2026-01-01T00:00:00Z","cwd":"{}","version":3}}"#,
        work.display()
    );
    let lines = [
        header,
        r#"{"type":"message","id":"u1","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"第一问"}]}}"#.to_string(),
        r#"{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"第一答"}],"api":"openai-completions","provider":"openai-completions","model":"mock-model","usage":{"input":10,"output":2},"stopReason":"stop","timestamp":2}}"#.to_string(),
        r#"{"type":"message","id":"u2","parentId":"a1","timestamp":"2026-01-01T00:00:03Z","message":{"role":"user","content":[{"type":"text","text":"第二问"}]}}"#.to_string(),
        r#"{"type":"message","id":"a2","parentId":"u2","timestamp":"2026-01-01T00:00:04Z","message":{"role":"assistant","content":[{"type":"text","text":"第二答"}],"api":"openai-completions","provider":"openai-completions","model":"mock-model","usage":{"input":10,"output":2},"stopReason":"stop","timestamp":2}}"#.to_string(),
        r#"{"type":"message","id":"u3","parentId":"a1","timestamp":"2026-01-01T00:00:05Z","message":{"role":"user","content":[{"type":"text","text":"第三问"}]}}"#.to_string(),
        r#"{"type":"message","id":"a3","parentId":"u3","timestamp":"2026-01-01T00:00:06Z","message":{"role":"assistant","content":[{"type":"text","text":"第三答"}],"api":"openai-completions","provider":"openai-completions","model":"mock-model","usage":{"input":10,"output":2},"stopReason":"stop","timestamp":2}}"#.to_string(),
    ];
    std::fs::write(&session, lines.join("\n") + "\n").expect("写会话");

    let keys = tmp.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"/tree"},{"delayMs":400},{"text":"\r"},{"delayMs":1500},
            {"text":"\u001b[A"},{"delayMs":200},{"text":"\u001b[A"},{"delayMs":300},
            {"text":"\r"},{"delayMs":700},
            {"text":"\r"},{"delayMs":1200},
            {"waitStable":{"quietMs":800,"timeoutMs":10000}},
            {"mark":"after-tree"},{"delayMs":600},
            {"text":"third"},{"delayMs":100},{"text":"\r"},
            {"waitStable":{"quietMs":1500,"timeoutMs":20000}},
            {"mark":"after-send"},{"delayMs":500},
            {"text":"\u0003"},{"delayMs":300},{"text":"\u0004"},{"delayMs":1000}]"#,
    )
    .expect("写 keys");
    let raw = tmp.path().join("raw.bin");
    let code = tmp.path().join("code.txt");
    let marks = tmp.path().join("marks.jsonl");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("36")
        .arg("--exit-code-file")
        .arg(&code)
        .arg("--out")
        .arg(&raw)
        .arg("--script")
        .arg(&keys)
        .arg("--marks")
        .arg(&marks)
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("--session")
        .arg(&session)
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

    let raw_bytes = std::fs::read(&raw).unwrap_or_default();
    let after_tree = screen_at_mark(&raw_bytes, &marks, "after-tree");
    assert!(
        after_tree.contains("第一问")
            && after_tree.contains("第一答")
            && after_tree.contains("第二问")
            && after_tree.contains("第二答"),
        "`/tree` 导航后应继续显示所选分支之前的日志。屏幕：\n{after_tree}"
    );

    let requests = requests.lock().expect("请求锁").clone();
    assert_eq!(
        requests.len(),
        1,
        "应只发出一次新请求，实际 {}",
        requests.len()
    );
    let body = &requests[0];
    assert!(body.contains("third"), "请求应包含新输入。请求：\n{body}");
    assert!(
        body.contains("第一问")
            && body.contains("第一答")
            && body.contains("第二问")
            && body.contains("第二答"),
        "请求应继续所选分支的上下文"
    );
    assert!(
        !body.contains("第三问") && !body.contains("第三答"),
        "请求不应带被离开的第三轮旧分支。请求：\n{body}"
    );

    let text = std::fs::read_to_string(&session).expect("读会话");
    let values: Vec<serde_json::Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect();
    let third = values
        .iter()
        .find(|value| {
            value.get("type").and_then(|v| v.as_str()) == Some("message")
                && message_text(value) == Some("third")
        })
        .unwrap_or_else(|| panic!("会话应追加 third 消息；会话内容：\n{text}"));
    assert_eq!(
        third.get("parentId").and_then(|v| v.as_str()),
        Some("a2"),
        "新消息应挂在所选分支的新叶子 a2 下，而不是开始新文件/挂回旧叶子"
    );
}

/// 导航到根（显式 `None`）后，写入器不能把 None 当成“未初始化”回落到旧 last_id。
#[test]
fn writer_honors_explicit_root_leaf_after_tree_navigation() {
    let dir = tempfile::tempdir().expect("临时目录");
    let sessions = dir.path().join("sessions");
    std::fs::create_dir_all(&sessions).expect("建目录");
    let mut writer =
        pi_cli::session_writer::SessionWriter::create(&sessions, dir.path(), "p", "m", "off")
            .expect("建会话");
    let chain = Arc::new(Mutex::new(None));
    writer.set_chain(Arc::clone(&chain));
    writer
        .append_message(&pi_ai::message::Message::User {
            content: pi_ai::UserContent::Text("第一问".to_string()),
            timestamp: 1,
            extra: serde_json::Map::new(),
        })
        .expect("写 user");
    writer
        .append_message(&pi_ai::message::Message::Assistant(Box::new(
            pi_ai::types::AssistantMessage {
                role: "assistant".to_string(),
                content: vec![pi_ai::types::Content::Text {
                    text: "第一答".to_string(),
                    text_signature: None,
                }],
                api: "openai-completions".to_string(),
                provider: "p".to_string(),
                model: "m".to_string(),
                response_model: None,
                usage: pi_ai::types::Usage::default(),
                stop_reason: pi_ai::types::StopReason::Stop,
                error_message: None,
                raw_stop_reason: None,
                end_turn: None,
                response_id: None,
                timestamp: 2,
            },
        )))
        .expect("写 assistant 触发落盘");
    // `/tree` 导航到根：共享叶子显式为 None。
    *chain.lock().expect("锁") = None;
    writer
        .append_message(&pi_ai::message::Message::User {
            content: pi_ai::UserContent::Text("新分支第一问".to_string()),
            timestamp: 3,
            extra: serde_json::Map::new(),
        })
        .expect("写新分支 user");
    let text = std::fs::read_to_string(writer.path()).expect("读会话");
    let new_user = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| message_text(value) == Some("新分支第一问"))
        .expect("应找到新分支消息");
    assert!(
        new_user
            .get("parentId")
            .is_some_and(serde_json::Value::is_null),
        "导航到根后的首条消息 parentId 必须为 null，实际 {:?}",
        new_user.get("parentId")
    );
}
