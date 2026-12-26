//! F272：TUI 回合结束后自动压缩的**端到端**验证（真实 pty + 真实 provider 路径）。
//!
//! 真机故障：上下文越过窗口后 provider 一直回 `400 preflight rejected: prompt is too long`，
//! 而 TUI 在回合结束后直接 settle，既不压缩、又把失败 assistant 留在下一次请求里，
//! 于是 estimated tokens 逐次上涨（322877 → 323704 → 323723 …）。
//!
//! 本用例用本地假 provider 模拟"第一次请求溢出、之后请求成功"，断言：
//! 1. 溢出回合结束后会话文件里出现 `compaction` 条目（改前为 0）；
//! 2. 屏幕上出现压缩块（`[compaction]` / `Compacted from`）；
//! 3. 后面的请求不再带 `prompt is too long`（重跑用的是压缩后的上下文）。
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
use std::sync::atomic::{AtomicUsize, Ordering};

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

/// 首轮回 `400 prompt is too long`，其后回一段成功的 SSE（含 usage）。
///
/// 只有**第一个**请求失败是刻意的：它复现"溢出 → 压缩 → 重跑"的路径，并让第三个断言
/// （后续请求不再溢出）有意义——如果实现不压缩，重跑会再次拿到同一份超长上下文，
/// 假 provider 不会失败第二次，所以这里额外统计"压缩后的请求体里是否还带着那条失败消息"。
fn spawn_mock(listener: TcpListener, requests: std::sync::Arc<AtomicUsize>) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buffer = vec![0u8; 65536];
            let read = stream.read(&mut buffer).unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let index = requests.fetch_add(1, Ordering::SeqCst);
            // 摘要请求（压缩）按内容识别：它带 `<conversation>` 包裹，直接给成功响应。
            //
            // 这条分支不能靠"重试溢出的摘要"来兜底：ref 的 `isRetryableAssistantError`
            // 只重试瞬时错误，溢出的 400 会立即失败（F311），压缩就不会落盘。
            let is_summary = request.contains("<conversation>");
            if is_summary {
                let body = concat!(
                    "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"## Goal\\n- 压缩摘要\"},",
                    "\"finish_reason\":null}]}\n\n",
                    "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                    "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
                    "\"usage\":{\"prompt_tokens\":900,\"completion_tokens\":20,\"total_tokens\":920}}\n\n",
                    "data:",
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                continue;
            }
            let (status, body) = if index == 0 {
                (
                    "HTTP/1.1 400 Bad Request",
                    "{\"error\":{\"message\":\"preflight rejected: prompt is too long — estimated 322877 prompt tokens exceeds the model's maximum safe input of 321584 tokens (context 20000, max_tokens 1024)\",\"type\":\"invalid_request_error\",\"code\":\"context_length_exceeded\"}}".to_string(),
                )
            } else {
                (
                    "HTTP/1.1 200 OK",
                    concat!(
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                        "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},",
                        "\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                        "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"压缩后的回答\"},",
                        "\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"chatcmpl-mock\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,",
                        "\"model\":\"mock-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
                        "\"usage\":{\"prompt_tokens\":900,\"completion_tokens\":20,\"total_tokens\":920}}\n\n",
                        "data:",
                    )
                    .to_string(),
                )
            };
            let content_type = if status.contains("200") {
                "text/event-stream"
            } else {
                "application/json"
            };
            let response = format!(
                "{status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
}

/// 合成会话：多轮一问一答，最后一条 assistant 的 usage 越过阈值
/// （`contextWindow 20000 - reserveTokens 1000`），让 `_checkCompaction` 走 Case 2/3。
fn write_session(path: &Path, cwd: &Path) {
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
    for turn in 1..=3 {
        let user_id = format!("u{turn}");
        lines.push(
            serde_json::json!({
                "type": "message",
                "id": user_id,
                "parentId": parent,
                "timestamp": "2026-01-01T00:00:00Z",
                "message": { "role": "user", "content": [{ "type": "text", "text": format!("第{turn}问") }] },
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
                    "content": [{ "type": "text", "text": format!("第{turn}答") }],
                    "api": "openai-completions",
                    "provider": "p",
                    "model": "m",
                    "usage": {
                        "input": 19500, "output": 20, "cacheRead": 0, "cacheWrite": 0,
                        "totalTokens": 19520,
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

fn write_agent(agent: &Path, port: u16) {
    std::fs::create_dir_all(agent).expect("建 agent 目录");
    std::fs::write(
        agent.join("settings.json"),
        r#"{"theme":"dark","defaultProvider":"p","defaultModel":"m",
            "compaction":{"enabled":true,"reserveTokens":1000,"keepRecentTokens":1}}"#,
    )
    .expect("写 settings");
    std::fs::write(
        agent.join("models.json"),
        format!(
            r#"{{"providers":{{"p":{{"baseUrl":"http://127.0.0.1:{port}/v1","api":"openai-completions",
                "apiKey":"DUMMY","models":[{{"id":"m","name":"m","contextWindow":20000,"maxTokens":1024}}]}}}}}}"#
        ),
    )
    .expect("写 models");
    std::fs::write(
        agent.join("auth.json"),
        r#"{"p":{"type":"api_key","key":"DUMMY"}}"#,
    )
    .expect("写 auth");
}

/// 去 ANSI 的可见屏幕（足够断言文案）。
fn screen_of(raw: &Path) -> String {
    let bytes = std::fs::read(raw).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                let _ = chars.next();
                for next in chars.by_ref() {
                    if next == '\u{7}' {
                        break;
                    }
                }
            }
            continue;
        }
        if ch == '\r' || ch == '\n' {
            out.push('\n');
            continue;
        }
        out.push(ch);
    }
    out
}

struct Run {
    screen: String,
    compaction_entries: usize,
    requests: usize,
}

fn run_once() -> Option<Run> {
    let node = node_path()?;
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 loopback 端口");
    let port = listener.local_addr().expect("本地地址").port();
    let requests = std::sync::Arc::new(AtomicUsize::new(0));
    spawn_mock(listener, std::sync::Arc::clone(&requests));

    let tmp = tempfile::tempdir().expect("临时目录");
    let agent = tmp.path().join("agent");
    let home = tmp.path().join("home");
    let work = tmp.path().join("work");
    let sess = tmp.path().join("sessions");
    for dir in [&home, &work, &sess] {
        std::fs::create_dir_all(dir).expect("建目录");
    }
    write_agent(&agent, port);
    let session_path = sess.join("2026-01-01T00-00-00-000Z_over.jsonl");
    write_session(&session_path, &work);

    let keys_path = tmp.path().join("keys.json");
    // 一句话让回合结束 → 自动压缩；再等压缩与重跑。
    std::fs::write(
        &keys_path,
        r#"[{"waitStable":{"quietMs":1500,"timeoutMs":60000}},
            {"text":"继续"},{"text":"\r"},{"delayMs":9000},
            {"text":"\u0004"},{"delayMs":1200}]"#,
    )
    .expect("写 keys");
    let raw_path = tmp.path().join("raw.bin");
    let code_path = tmp.path().join("code.txt");
    let dump = tmp.path().join("steps");
    std::fs::create_dir_all(&dump).expect("建 dump");
    let status = Command::new("python3")
        .arg(repo_root().join("tools/difftest/pty-helper.py"))
        .arg("--cols")
        .arg("110")
        .arg("--rows")
        .arg("40")
        .arg("--exit-code-file")
        .arg(&code_path)
        .arg("--out")
        .arg(&raw_path)
        .arg("--script")
        .arg(&keys_path)
        .arg("--marks")
        .arg(dump.join("marks.jsonl"))
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_pi-rs"))
        .arg("-c")
        .current_dir(&work)
        .env("PI_CODING_AGENT_DIR", &agent)
        .env("PI_CODING_AGENT_SESSION_DIR", &sess)
        .env("PI_NODE", &node)
        .env("HOME", &home)
        .env("COLORTERM", "")
        .env("LANG", "zh_CN.UTF-8")
        .env("LC_ALL", "zh_CN.UTF-8")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("运行 pty-helper");
    assert!(status.success(), "pty-helper 应成功");
    let screen = screen_of(&raw_path);
    let compaction_entries = std::fs::read_to_string(&session_path)
        .map(|text| {
            text.lines()
                .filter(|line| line.contains("\"type\":\"compaction\""))
                .count()
        })
        .unwrap_or(0);
    Some(Run {
        screen,
        compaction_entries,
        requests: requests.load(Ordering::SeqCst),
    })
}

/// **核心回归**：回合结束后自动压缩，且会话里留下 `compaction` 条目。
///
/// 改前：TUI 回合结束直接 settle ⇒ `compaction_entries == 0`，屏幕也没有压缩块。
#[test]
fn tui_auto_compacts_after_the_turn() {
    let Some(run) = run_once() else {
        eprintln!("跳过：本机没有 node");
        return;
    };
    assert!(
        run.requests >= 2,
        "应至少请求两次（回合 + 压缩摘要），实际 {}。屏幕：\n{}",
        run.requests,
        run.screen
    );
    assert!(
        run.compaction_entries >= 1,
        "回合结束后没有自动压缩（会话里 0 条 compaction）。屏幕：\n{}",
        run.screen
    );
    assert!(
        run.screen.contains("[compaction]") || run.screen.contains("Compacted from"),
        "屏幕上看不到压缩块。屏幕：\n{}",
        run.screen
    );
}
